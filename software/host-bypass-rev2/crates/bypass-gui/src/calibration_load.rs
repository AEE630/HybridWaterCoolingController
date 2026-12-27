//! Bundled load worker. Commands are leases, and every stage is acknowledged only after
//! the CPU workers and the selected GPU have applied that exact command.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

pub const WORKLOAD_FLAG: &str = "--clearflow-calibration-worker";
pub const ADAPTER_VERSION: &str = "clearflow-cpu-gpu-3";
pub const PROTOCOL_VERSION: u32 = 1;
const WATCHDOG: Duration = Duration::from_secs(2);
const ACK_TIMEOUT: Duration = Duration::from_millis(1_500);

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct LoadPlan {
    pub cpu_enabled: bool,
    pub gpu_adapter_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CommandStage {
    seq: u64,
    phase: String,
    cpu_percent: u8,
    gpu_percent: u8,
}

impl CommandStage {
    fn to_json(&self) -> Value {
        json!({
            "kind": "command",
            "protocol": PROTOCOL_VERSION,
            "seq": self.seq,
            "phase": self.phase,
            "cpu_percent": self.cpu_percent,
            "gpu_percent": self.gpu_percent,
        })
    }
}

fn valid_plan(plan: &LoadPlan) -> bool {
    plan.cpu_enabled
        || plan
            .gpu_adapter_id
            .as_ref()
            .is_some_and(|id| !id.trim().is_empty())
}

fn run_worker(plan: LoadPlan) -> Result<(), String> {
    if !valid_plan(&plan) {
        return Err("load_plan_has_no_device".into());
    }

    // Adapter creation only establishes the selected physical device. GpuLoad::new does not
    // dispatch work. The GPU worker starts stepping only after receiving an explicit stage.
    let gpu = plan
        .gpu_adapter_id
        .as_deref()
        .map(crate::calibration_gpu::GpuLoad::new)
        .transpose()?;
    // Give a parent that disappears before its first command the same bounded lifetime.
    let lease_ms = Arc::new(AtomicU64::new(1));
    let start = Instant::now();
    let cpu_threads = if plan.cpu_enabled {
        std::thread::available_parallelism().map_or(1, usize::from)
    } else {
        0
    };
    let cpu_target = Arc::new(AtomicU8::new(0));
    let requested_seq = Arc::new(AtomicU64::new(0));
    let cpu_applied = (0..cpu_threads)
        .map(|_| Arc::new(AtomicU64::new(0)))
        .collect::<Vec<_>>();
    let gpu_applied = Arc::new(AtomicU64::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let cpu_errors = Arc::new(AtomicBool::new(false));

    // This supervisor exists even for GPU-only plans, so a blocked command reader can never
    // leave a GPU stage active after the parent disappears.
    {
        let lease_ms = Arc::clone(&lease_ms);
        let stop = Arc::clone(&stop);
        let start = start;
        std::thread::spawn(move || {
            loop {
                if stop.load(Ordering::Acquire) {
                    return;
                }
                let lease = lease_ms.load(Ordering::Acquire);
                if lease != 0
                    && start.elapsed() > Duration::from_millis(lease).saturating_add(WATCHDOG)
                {
                    std::process::exit(3);
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        });
    }

    for applied_seq in &cpu_applied {
        let cpu_target = Arc::clone(&cpu_target);
        let requested_seq = Arc::clone(&requested_seq);
        let applied_seq = Arc::clone(applied_seq);
        let cpu_errors = Arc::clone(&cpu_errors);
        let lease_ms = Arc::clone(&lease_ms);
        let start = start;
        std::thread::spawn(move || {
            loop {
                let cycle_start = Instant::now();
                let cycle_seq = requested_seq.load(Ordering::Acquire);
                let duty = cpu_target.load(Ordering::Acquire);
                let busy = Duration::from_millis(u64::from(duty));
                let mut number = 1.000001f64;
                while cycle_start.elapsed() < busy {
                    for _ in 0..128 {
                        number = std::hint::black_box(number.mul_add(1.0000001, 0.0000001).sqrt());
                    }
                }
                std::hint::black_box(number);
                let remaining = Duration::from_millis(100).saturating_sub(cycle_start.elapsed());
                if !remaining.is_zero() {
                    std::thread::sleep(remaining);
                }
                let latest_seq = requested_seq.load(Ordering::Acquire);
                if latest_seq != cycle_seq {
                    // The cycle overlapped a newer command. Do one complete cycle with the new
                    // value before claiming it as applied.
                    continue;
                }
                applied_seq.store(cycle_seq, Ordering::Release);
                let lease = lease_ms.load(Ordering::Acquire);
                if lease != 0
                    && start.elapsed() > Duration::from_millis(lease).saturating_add(WATCHDOG)
                {
                    cpu_errors.store(true, Ordering::Release);
                    return;
                }
            }
        });
    }

    println!(
        "{}",
        json!({
            "kind": "ready",
            "adapter": ADAPTER_VERSION,
            "protocol": PROTOCOL_VERSION,
            "cpu_device": if plan.cpu_enabled { Some("local-cpu") } else { None::<&str> },
            "gpu_adapter_id": plan.gpu_adapter_id,
        })
    );
    std::io::stdout()
        .flush()
        .map_err(|error| format!("load_ready_flush:{error}"))?;

    let (gpu_sender, gpu_receiver) = mpsc::channel::<CommandStage>();
    let gpu_result = Arc::new(AtomicBool::new(true));
    if let Some(mut gpu) = gpu {
        let gpu_result = Arc::clone(&gpu_result);
        let stop = Arc::clone(&stop);
        let applied_seq = Arc::clone(&gpu_applied);
        std::thread::spawn(move || {
            let mut current_stage = loop {
                if stop.load(Ordering::Acquire) {
                    return;
                }
                match gpu_receiver.recv_timeout(Duration::from_millis(50)) {
                    Ok(stage) => break stage,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            };
            while !stop.load(Ordering::Acquire) {
                if let Some(latest) = gpu_receiver.try_iter().last() {
                    current_stage = latest;
                }
                if let Err(_error) = gpu.step(current_stage.gpu_percent) {
                    gpu_result.store(false, Ordering::Release);
                    std::process::exit(4);
                }
                // GpuLoad::step completes one full 100ms duty cycle. The latest stage is
                // acknowledged only after that exact cycle has completed.
                if current_stage.seq != 0 && !current_stage.phase.is_empty() {
                    applied_seq.store(current_stage.seq, Ordering::Release);
                }
            }
        });
    }

    let stdin = std::io::stdin();
    let mut last_seq = 0u64;
    for line in stdin.lock().lines() {
        let line = line.map_err(|error| format!("load_stdin:{error}"))?;
        let command: Value =
            serde_json::from_str(&line).map_err(|error| format!("load_command_json:{error}"))?;
        if command["kind"] != "command"
            || command["protocol"].as_u64() != Some(u64::from(PROTOCOL_VERSION))
        {
            return Err("load_command_protocol".into());
        }
        let seq = command["seq"]
            .as_u64()
            .filter(|seq| *seq != 0)
            .ok_or("load_command_seq")?;
        if seq != last_seq.checked_add(1).ok_or("load_command_seq_overflow")? {
            return Err("load_command_seq_order".into());
        }
        last_seq = seq;
        let phase = command["phase"]
            .as_str()
            .filter(|phase| !phase.trim().is_empty())
            .ok_or("load_command_phase")?;
        let cpu_percent = command["cpu_percent"]
            .as_u64()
            .filter(|value| *value <= 100)
            .ok_or("load_command_cpu_percent")? as u8;
        let gpu_percent = command["gpu_percent"]
            .as_u64()
            .filter(|value| *value <= 100)
            .ok_or("load_command_gpu_percent")? as u8;
        if cpu_percent > 0 && !plan.cpu_enabled || gpu_percent > 0 && plan.gpu_adapter_id.is_none()
        {
            return Err("load_command_device_not_in_plan".into());
        }
        let stage = CommandStage {
            seq,
            phase: phase.to_owned(),
            cpu_percent,
            gpu_percent,
        };
        let now_ms = (start.elapsed().as_millis() as u64).max(1);
        lease_ms.store(now_ms, Ordering::Release);
        cpu_target.store(cpu_percent, Ordering::Release);
        requested_seq.store(seq, Ordering::Release);
        if gpu_sender.send(stage.clone()).is_err() && plan.gpu_adapter_id.is_some() {
            return Err("load_gpu_worker_unavailable".into());
        }

        let deadline = Instant::now() + ACK_TIMEOUT;
        loop {
            if cpu_errors.load(Ordering::Acquire) || !gpu_result.load(Ordering::Acquire) {
                return Err("load_worker_stage_failed".into());
            }
            let cpu_ready = cpu_applied
                .iter()
                .all(|applied| applied.load(Ordering::Acquire) >= seq);
            let gpu_ready =
                !plan.gpu_adapter_id.is_some() || gpu_applied.load(Ordering::Acquire) >= seq;
            if cpu_ready && gpu_ready {
                break;
            }
            if Instant::now() >= deadline {
                return Err("load_stage_apply_timeout".into());
            }
            std::thread::sleep(Duration::from_millis(2));
        }

        println!(
            "{}",
            json!({
                "kind": "applied",
                "adapter": ADAPTER_VERSION,
                "protocol": PROTOCOL_VERSION,
                "seq": seq,
                "phase": phase,
                "cpu_percent": cpu_percent,
                "gpu_percent": gpu_percent,
                "cpu_device": if plan.cpu_enabled { Some("local-cpu") } else { None::<&str> },
                "gpu_adapter_id": plan.gpu_adapter_id,
            })
        );
        std::io::stdout()
            .flush()
            .map_err(|error| format!("load_ack_flush:{error}"))?;
    }
    cpu_target.store(0, Ordering::Release);
    stop.store(true, Ordering::Release);
    Ok(())
}

pub fn run_worker_if_requested() -> bool {
    let args = std::env::args().collect::<Vec<_>>();
    let Some(index) = args.iter().position(|arg| arg == WORKLOAD_FLAG) else {
        return false;
    };
    let Some(plan) = args
        .get(index + 1)
        .and_then(|value| serde_json::from_str::<LoadPlan>(value).ok())
    else {
        std::process::exit(2);
    };
    if run_worker(plan).is_err() {
        std::process::exit(2);
    }
    std::process::exit(0);
}

pub struct LoadProcess {
    child: Child,
    stdin: ChildStdin,
    acknowledgements: mpsc::Receiver<Result<Value, String>>,
    plan: LoadPlan,
    next_seq: u64,
    #[cfg(windows)]
    job: windows_job::Job,
}

impl LoadProcess {
    pub fn start(plan: &LoadPlan) -> Result<Self, String> {
        if !valid_plan(plan) {
            return Err("load_plan_has_no_device".into());
        }
        let mut command = Command::new(std::env::current_exe().map_err(|error| error.to_string())?);
        command
            .arg(WORKLOAD_FLAG)
            .arg(serde_json::to_string(plan).map_err(|error| error.to_string())?)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
        }
        let mut child = command
            .spawn()
            .map_err(|error| format!("load_spawn:{error}"))?;
        #[cfg(windows)]
        let job = match windows_job::Job::new().and_then(|job| {
            job.assign(&child)?;
            Ok(job)
        }) {
            Ok(job) => job,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        };
        let stdin = child.stdin.take().ok_or("load_stdin")?;
        let stdout = child.stdout.take().ok_or("load_stdout")?;
        let (sender, acknowledgements) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let parsed = line
                    .map_err(|error| format!("load_ack_read:{error}"))
                    .and_then(|line| {
                        serde_json::from_str(&line)
                            .map_err(|error| format!("load_ack_json:{error}"))
                    });
                if sender.send(parsed).is_err() {
                    break;
                }
            }
            let _ = sender.send(Err("load_ack_stream_closed".into()));
        });
        let mut process = Self {
            child,
            stdin,
            acknowledgements,
            plan: plan.clone(),
            next_seq: 1,
            #[cfg(windows)]
            job,
        };
        let ready = process.receive_ack(ACK_TIMEOUT)?;
        validate_ready(&ready, plan)?;
        Ok(process)
    }

    pub fn pulse(
        &mut self,
        cpu_percent: u8,
        gpu_percent: u8,
        phase: &str,
    ) -> Result<Vec<Value>, String> {
        if cpu_percent > 100 || gpu_percent > 100 || phase.trim().is_empty() {
            return Err("load_stage_invalid".into());
        }
        if cpu_percent > 0 && !self.plan.cpu_enabled
            || gpu_percent > 0 && self.plan.gpu_adapter_id.is_none()
        {
            return Err("load_stage_device_not_in_plan".into());
        }
        if self
            .child
            .try_wait()
            .map_err(|error| error.to_string())?
            .is_some()
        {
            return Err("load_process_exited".into());
        }
        let stage = CommandStage {
            seq: self.next_seq,
            phase: phase.to_owned(),
            cpu_percent,
            gpu_percent,
        };
        writeln!(self.stdin, "{}", stage.to_json())
            .map_err(|error| format!("load_command:{error}"))?;
        self.stdin
            .flush()
            .map_err(|error| format!("load_command_flush:{error}"))?;
        let ack = self.receive_ack(ACK_TIMEOUT)?;
        validate_applied(&ack, &stage, &self.plan)?;
        self.next_seq = self
            .next_seq
            .checked_add(1)
            .ok_or("load_command_seq_overflow")?;
        Ok(vec![ack])
    }

    fn receive_ack(&mut self, timeout: Duration) -> Result<Value, String> {
        match self.acknowledgements.recv_timeout(timeout) {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(error)) => Err(error),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let _ = self.child.kill();
                Err("load_ack_timeout".into())
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err("load_ack_stream_closed".into()),
        }
    }

    pub fn stop(&mut self) {
        #[cfg(windows)]
        self.job.terminate();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for LoadProcess {
    fn drop(&mut self) {
        self.stop();
    }
}

fn validate_ready(ack: &Value, plan: &LoadPlan) -> Result<(), String> {
    let expected_cpu = if plan.cpu_enabled {
        Some("local-cpu")
    } else {
        None
    };
    if ack["kind"] != "ready"
        || ack["adapter"] != ADAPTER_VERSION
        || ack["protocol"].as_u64() != Some(u64::from(PROTOCOL_VERSION))
        || ack["cpu_device"].as_str() != expected_cpu
        || ack["gpu_adapter_id"].as_str() != plan.gpu_adapter_id.as_deref()
    {
        return Err("load_ready_identity_mismatch".into());
    }
    Ok(())
}

fn validate_applied(ack: &Value, stage: &CommandStage, plan: &LoadPlan) -> Result<(), String> {
    let expected_cpu = if plan.cpu_enabled {
        Some("local-cpu")
    } else {
        None
    };
    if ack["kind"] != "applied"
        || ack["adapter"] != ADAPTER_VERSION
        || ack["protocol"].as_u64() != Some(u64::from(PROTOCOL_VERSION))
        || ack["seq"].as_u64() != Some(stage.seq)
        || ack["phase"].as_str() != Some(stage.phase.as_str())
        || ack["cpu_percent"].as_u64() != Some(u64::from(stage.cpu_percent))
        || ack["gpu_percent"].as_u64() != Some(u64::from(stage.gpu_percent))
        || ack["cpu_device"].as_str() != expected_cpu
        || ack["gpu_adapter_id"].as_str() != plan.gpu_adapter_id.as_deref()
    {
        return Err("load_ack_mismatch".into());
    }
    Ok(())
}

#[cfg(windows)]
mod windows_job {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject,
    };

    pub struct Job(HANDLE);
    // The handle is owned here. Job handles are safe to move with their supervised process.
    unsafe impl Send for Job {}

    impl Job {
        pub fn new() -> Result<Self, String> {
            let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if handle.is_null() {
                return Err(format!(
                    "load_job_create:{}",
                    std::io::Error::last_os_error()
                ));
            }
            let job = Self(handle);
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let success = unsafe {
                SetInformationJobObject(
                    job.0,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as _,
                    std::mem::size_of_val(&info) as u32,
                )
            };
            if success == 0 {
                return Err(format!(
                    "load_job_limits:{}",
                    std::io::Error::last_os_error()
                ));
            }
            Ok(job)
        }

        pub fn assign(&self, child: &std::process::Child) -> Result<(), String> {
            let success = unsafe { AssignProcessToJobObject(self.0, child.as_raw_handle() as _) };
            if success == 0 {
                return Err(format!(
                    "load_job_assign:{}",
                    std::io::Error::last_os_error()
                ));
            }
            Ok(())
        }

        pub fn terminate(&self) {
            unsafe { TerminateJobObject(self.0, 1) };
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_exact_ready_and_applied_identity_and_stage() {
        let plan = LoadPlan {
            cpu_enabled: true,
            gpu_adapter_id: Some("PCI\\VEN_10DE&DEV_28A0\\4&1".into()),
        };
        let ready = json!({ "kind":"ready", "adapter":ADAPTER_VERSION, "protocol":PROTOCOL_VERSION,
            "cpu_device":"local-cpu", "gpu_adapter_id":plan.gpu_adapter_id });
        assert!(validate_ready(&ready, &plan).is_ok());
        let stage = CommandStage {
            seq: 8,
            phase: "gpu-ramp".into(),
            cpu_percent: 0,
            gpu_percent: 0,
        };
        let ack = json!({ "kind":"applied", "adapter":ADAPTER_VERSION, "protocol":PROTOCOL_VERSION,
            "seq":8, "phase":"gpu-ramp", "cpu_percent":0, "gpu_percent":0,
            "cpu_device":"local-cpu", "gpu_adapter_id":plan.gpu_adapter_id });
        assert!(validate_applied(&ack, &stage, &plan).is_ok());
        for mutation in [
            json!({ "seq":7 }),
            json!({ "phase":"other" }),
            json!({ "cpu_percent":1 }),
            json!({ "gpu_percent":1 }),
            json!({ "adapter":"old" }),
            json!({ "gpu_adapter_id":"PCI\\VEN_10DE&DEV_28A0\\4&2" }),
        ] {
            let mut wrong = ack.clone();
            for (key, value) in mutation.as_object().unwrap() {
                wrong[key] = value.clone();
            }
            assert!(
                validate_applied(&wrong, &stage, &plan).is_err(),
                "accepted {mutation}"
            );
        }
        let mut wrong_ready = ready;
        wrong_ready["gpu_adapter_id"] = json!("another-adapter");
        assert!(validate_ready(&wrong_ready, &plan).is_err());
    }

    #[test]
    fn refuses_a_stage_for_a_device_outside_the_plan() {
        let plan = LoadPlan {
            cpu_enabled: false,
            gpu_adapter_id: None,
        };
        assert!(!valid_plan(&plan));
        assert!(LoadProcess::start(&plan).is_err());
    }
}
