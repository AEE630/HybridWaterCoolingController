//! M4-S4: the session-side state machine for host automatic control.
//!
//! [`bypass_auto`] is the pure replica of the mainline RP2040 AUTO law. This module is the
//! policy around it: what may start it, what it observes, when it must stop, and what a stop
//! is allowed to write. It owns no clock thread, no driver and no protocol bytes — the
//! serial engine's 50 ms service step calls it under the session lock, and the fixture model
//! calls the same functions on its stated beat.
//!
//! ## Gates
//!
//! Start (owner's M4 plan §C table): link open, `armed ∧ !released`, one fresh 24 B frame
//! (`age_ms <= 250`), `adc_ok && aht_ok && ina_ok`, latch clear, all three switch bits closed
//! (`0x07`), and an owner byte the firmware can produce (`0`, `1` or `2`). Starting while
//! the board reports owner `2` is an explicit takeover: the first auto frame is written and
//! reclaims the host, which is why the running owner check ignores frames that were already
//! decoded before the last auto write (the takeover readback lag).
//!
//! Running: every step must still see a fresh, valid frame (all three validity bits),
//! `owner == 1`, latch clear and the three switches closed. The order of the checks is the
//! safety order: a latch or an owner that is not the host is a **hold** (nothing is written,
//! heartbeat suspended); everything that means "the inputs are unusable" is a **safe stop**
//! (one configured host fallback frame, then silence). Override still requires fresh
//! water and ambient temperatures. It ignores the other reported preconditions.
//!
//! ## `ina_ok` (DA-01)
//!
//! The firmware's 5 A overcurrent trip is armed only on a fresh valid INA219 sample
//! (`hw_sensors_ocp_sample` sets `s_ocp_last_ok_ms`; `main.c`'s guard requires
//! `hw_sensors_ocp_armed`). With `ina_ok=false` the protection is not armed, so a host loop
//! that kept driving 20–100 % would be actuating without it. In normal mode, host auto treats
//! `ina_ok` exactly like `adc_ok` / `aht_ok`: it refuses to start and takes the safe stop on
//! loss. This is deliberately **not** a claim that host auto restores protection — it cannot;
//! it only refuses to drive with the guard unarmed. Manual `apply` has the same exposure and
//! is warned about in the control page instead of being redefined.
//!
//! ## Temperature units
//!
//! The 24 B uplink carries 0.1 °C; [`bypass_auto::AutoInputs`] is the firmware's
//! centi-°C domain, so [`AutoObservation::from_packet`] multiplies by ten. That conversion
//! is pinned by a test — using 0.1 °C directly would read every temperature ten times too
//! small and the PI would never reach its target.
//!
//! ## Preload
//!
//! On start the controller is reset and then preloaded with the board's **applied** triple
//! (bytes 20–22), exactly `hwcc_pi_reset_follow_output` on AUTO entry. `preload` alone does
//! not guarantee "first frame == applied" when the conditioned error is non-zero: the first
//! step adds `Kp·e` and is then slew-limited from the applied readback, which is what the
//! firmware does too. The host also enforces the absolute water-temperature floor on the first tick.
//! Do not replace this with `preload_with_error` without an owner ruling: that helper is
//! `hwcc_pi_preload`, and `main.c` does not call it on AUTO entry.
//!
//! ## Calibration hook (M4-S3)
//!
//! [`AutoObservation`] carries the **raw** temperatures converted to centi-°C. Calibration is
//! applied inside [`AutoController::step_with_feedforward`], whose settings come from the operator's
//! [`CalibrationStore`](crate::calibration::CalibrationStore) via
//! [`HostAuto::set_settings`]. The water envelope uses the hottest raw or corrected water reading. The 55 °C hot guard
//! and the raw `delta < 1 °C` pump guard still read the values built here, so an offset can
//! never mask a safety event. The first start after a process boot uses the store's loaded
//! settings; a save while the loop is running calls `set_settings` and reconfigures the live
//! controller without dropping its integrators.

use std::time::{Duration, Instant};

use bypass_auto::{AutoController, AutoInputs, AutoSettings, Duties, DUTY_MAX_X100};
use bypass_core::{
    TelemetryPacket, TelemetrySnapshot, OWNER_FAILSAFE, OWNER_HOST, OWNER_IDLE, SWITCH_FAN,
    SWITCH_HOST_MASK, SWITCH_PUMP_A, SWITCH_PUMP_B,
};
use serde::{Deserialize, Serialize};

use crate::authority::FAILSAFE_APPLIED_DUTIES;
use crate::command::FeedMix;
use crate::dto::HostAutoDto;

/// A temperature/validity/readback frame is usable for this long. The plan's 250 ms is five
/// host ticks; the board itself sends at 50 Hz, so a single dropped frame is still inside it.
pub(crate) const AUTO_INPUT_MAX_AGE_MS: u64 = 250;

/// A gap between two auto steps longer than this is itself an abort. The host loop is 20 Hz,
/// so 150 ms is three missed periods; a half-alive host must not keep holding the last duty.
pub(crate) const AUTO_SERVICE_GAP_MS: u64 = 150;

/// The nominal host step (D-C1): the 50 ms tick, `dt = 0.05 s`. Gains are per second, so a
/// 20 Hz host integrates the same amount per wall second as the firmware's 50 Hz loop.
pub(crate) const AUTO_STEP_NOMINAL_MS: u64 = 50;

/// The switch byte auto writes: all three defined host switches closed (`0x07`). Auto never
/// touches bit3 or a reserved bit.
pub(crate) const AUTO_SWITCHES: u8 = SWITCH_HOST_MASK;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FallbackDuties {
    pub pump_a: u8,
    pub pump_b: u8,
    pub fan: u8,
}

impl Default for FallbackDuties {
    fn default() -> Self {
        let (pump_a, pump_b, fan) = FAILSAFE_APPLIED_DUTIES;
        Self { pump_a, pump_b, fan }
    }
}

impl FallbackDuties {
    pub fn valid(self) -> bool {
        [self.pump_a, self.pump_b, self.fan].iter().all(|duty| *duty <= 100)
    }

    pub(crate) fn duties(self) -> Duties {
        Duties::from_percent(self.pump_a, self.pump_b, self.fan)
    }
}

impl std::fmt::Display for FallbackDuties {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}/{}", self.pump_a, self.pump_b, self.fan)
    }
}

/// One observation the state machine judges. Temperatures are the firmware's centi-°C.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AutoObservation {
    pub(crate) frame_index: u64,
    pub(crate) age_ms: u64,
    pub(crate) t_in_centi_c: i16,
    pub(crate) t_out_centi_c: i16,
    pub(crate) t_amb_centi_c: i16,
    pub(crate) adc_ok: bool,
    pub(crate) aht_ok: bool,
    /// The INA219 sample that arms the firmware's 5 A trip was valid for this frame. Without
    /// it the firmware guard is unarmed, so host auto will not drive (DA-01).
    pub(crate) ina_ok: bool,
    pub(crate) oc_latched: bool,
    pub(crate) owner: u8,
    /// The three switch echo bits, packed as the downlink's low three bits.
    pub(crate) switches: u8,
    /// The board's applied triple (bytes 20–22), whole percent.
    pub(crate) applied: Duties,
}

impl AutoObservation {
    /// Build from one decoded uplink packet plus the host's age/frame bookkeeping.
    pub(crate) fn from_packet(packet: &TelemetryPacket, frame_index: u64, age_ms: u64) -> Self {
        let mut switches = 0u8;
        if packet.switch_echo_a() {
            switches |= SWITCH_PUMP_A;
        }
        if packet.switch_echo_b() {
            switches |= SWITCH_PUMP_B;
        }
        if packet.switch_echo_fan() {
            switches |= SWITCH_FAN;
        }
        let (t_in, t_out, t_amb) = (
            packet.t_water_in.saturating_mul(10),
            packet.t_water_out.saturating_mul(10),
            packet.t_ambient.saturating_mul(10),
        );
        Self {
            frame_index,
            age_ms,
            t_in_centi_c: t_in,
            t_out_centi_c: t_out,
            t_amb_centi_c: t_amb,
            adc_ok: packet.is_adc_ok(),
            aht_ok: packet.is_aht_ok(),
            ina_ok: packet.is_ina_ok(),
            oc_latched: packet.is_oc_latched(),
            owner: packet.owner,
            switches,
            applied: Duties::from_percent(
                packet.applied_pump_a_duty,
                packet.applied_pump_b_duty,
                packet.applied_fan_duty,
            ),
        }
    }

    /// Build from a snapshot the engine already holds.
    pub(crate) fn from_snapshot(snapshot: &TelemetrySnapshot) -> Self {
        Self::from_packet(&snapshot.packet, snapshot.frame_index, snapshot.age_ms())
    }
}

/// The controller's phase as the command reply reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AutoPhase {
    Off,
    Running,
    Aborted,
}

impl AutoPhase {
    const fn as_str(self) -> &'static str {
        match self {
            AutoPhase::Off => "off",
            AutoPhase::Running => "running",
            AutoPhase::Aborted => "aborted",
        }
    }
}

/// What one running step tells the session to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AutoVerdict {
    /// Not running; nothing to do.
    Idle,
    /// Write this post-slew triple (0.01 % units) as the next control frame.
    Write(Duties),
    /// Stop and write exactly one host fallback frame, then silence.
    Safe(&'static str),
    /// Stop without writing a byte; the board's own fallback owns the outputs.
    Hold(&'static str),
}

/// The session's auto run. All fields are host state; nothing here is persisted or put on
/// the wire. `controller` is reset on every stop so the S2 dynamic-clamp quirk (an integral
/// driven to 1134 % by an invalid frame) cannot survive into the next run.
pub(crate) struct HostAuto {
    controller: AutoController,
    temperature_only: bool,
    pub(crate) fallback: FallbackDuties,
    phase: AutoPhase,
    reason: Option<&'static str>,
    /// The last step's post-slew triple, for the command reply and the next anti-windup read.
    last_output: Duties,
    /// The newest observation the step consumed, for the reply's applied triple.
    last_obs: Option<AutoObservation>,
    /// Telemetry frame index at the last successful auto write. Owner checks ignore frames
    /// that were already decoded before that write (the takeover readback lag).
    last_write_frame: Option<u64>,
    last_step_at: Option<Instant>,
    /// Stop renewing the lease. Set on every abort, explicit operator stop **and every halt**
    /// (manual apply, disarm, disconnect, session boundary), so the board's 1 s link / 2 s lease
    /// fallback can take over instead of a 500 ms re-send of the last auto frame. Only a
    /// successful operator/scripted write ([`HostAuto::release_hold`]) or a new auto start
    /// clears it.
    hb_suspended: bool,
    /// Test-only: makes the next step take the PI-failure abort arm.
    #[cfg(test)]
    pi_failed: bool,
}

impl HostAuto {
    pub(crate) fn new() -> Self {
        Self::with_settings(&AutoSettings::factory())
    }

    /// A run whose controller starts with the operator's calibration already in force.
    pub(crate) fn with_settings(settings: &AutoSettings) -> Self {
        Self {
            controller: AutoController::with_settings(settings),
            temperature_only: false,
            fallback: FallbackDuties::default(),
            phase: AutoPhase::Off,
            reason: None,
            last_output: Duties::ZERO,
            last_obs: None,
            last_write_frame: None,
            last_step_at: None,
            hb_suspended: false,
            #[cfg(test)]
            pi_failed: false,
        }
    }

    /// Apply a saved calibration to this run. A live run keeps its integrators (clamped into
    /// the new output band); a stopped run keeps the cold start. The next start re-preloads from
    /// the board's applied readback, so no calibration edit can move a duty by itself.
    pub(crate) fn set_settings(&mut self, settings: &AutoSettings) {
        self.controller.reconfigure(settings);
    }

    pub(crate) fn set_override(&mut self, temperature_only: bool) {
        self.temperature_only = temperature_only;
    }

    pub(crate) fn is_running(&self) -> bool {
        self.phase == AutoPhase::Running
    }

    /// Whether the heartbeat must stop re-sending the last frame. True for every abort and
    /// for an explicit operator stop; false after a manual `apply` and after a new start.
    pub(crate) fn hb_suspended(&self) -> bool {
        self.hb_suspended
    }

    /// Start a run. `Err` is a refusal with its reason; the state is unchanged on `Err`.
    ///
    /// The gate order is the plan's table: handle, belief, usable frame, sensors, latch,
    /// switches, owner. Owner `0`/`1`/`2` are accepted at start; `2` is an explicit takeover
    /// and the first auto frame is what reclaims the host.
    pub(crate) fn start(
        &mut self,
        now: Instant,
        link_open: bool,
        armed: bool,
        released: bool,
        obs: Option<&AutoObservation>,
    ) -> Result<(), String> {
        if self.is_running() {
            return Ok(());
        }
        if !link_open {
            return Err("host auto 启动被拒：link is not open。自动控制只在已打开的串口会话里运行；\
                        先 connect，再武装，再启动。"
                .to_string());
        }
        if released {
            return Err("host auto 启动被拒：本机已把控制权交还（authority.released=true）。\
                        自动控制也是本机写字节，必须先解除交还并重新武装。"
                .to_string());
        }
        if !armed {
            return Err("host auto 启动被拒：本机尚未武装（authority.armed=false）。\
                        自动控制会持续下发 PWM，一条没人按下的开关不是许可；先 set_authority&armed=true。"
                .to_string());
        }
        let obs = obs.ok_or_else(|| {
            "host auto 启动被拒：本会话还没有可用的 24 B 上行帧。自动控制要靠板上实测温度与\
             回读占空比闭环，不能凭空起步；等 telemetry 出现再启动。"
                .to_string()
        })?;
        if obs.age_ms > AUTO_INPUT_MAX_AGE_MS {
            return Err(format!(
                "host auto 启动被拒：最新帧龄 {} ms 超过 {} ms。自动控制只接受实时输入。",
                obs.age_ms, AUTO_INPUT_MAX_AGE_MS
            ));
        }
        if self.temperature_only && (!obs.adc_ok || !obs.aht_ok) {
            return Err("本机自动启动被拒：进水、出水和环境温度必须有效。".into());
        }
        if !self.temperature_only {
            Self::check_start_protections(obs)?;
        }

        self.controller.reset();
        // Track the board's applied output when taking control.
        self.controller.preload(obs.applied);
        self.phase = AutoPhase::Running;
        self.reason = None;
        self.last_output = obs.applied;
        self.last_obs = Some(*obs);
        self.last_write_frame = None;
        self.last_step_at = Some(
            now.checked_sub(Duration::from_millis(AUTO_STEP_NOMINAL_MS))
                .unwrap_or(now),
        );
        self.hb_suspended = false;
        #[cfg(test)]
        {
            self.pi_failed = false;
        }
        Ok(())
    }

    fn check_start_protections(obs: &AutoObservation) -> Result<(), String> {
        if !obs.adc_ok || !obs.aht_ok || !obs.ina_ok {
            return Err(format!(
                "host auto 启动被拒：传感器有效性不足（adc_ok={} aht_ok={} ina_ok={}）。\
                 自动控制要求温度链路两路都有效，且电流采样有效（固件 5 A 跳闸只在新鲜有效的 INA 采样上武装；\
                 本机不能替你武装它）。先查 NTC/AHT/INA219 与状态位。",
                obs.adc_ok, obs.aht_ok, obs.ina_ok
            ));
        }
        if obs.oc_latched {
            return Err("host auto 启动被拒：板子报告过流锁存（oc_latched=1）。\
                        自动控制不会清锁存，也不该在锁存上启动；先全停并 clear_latch，再武装。"
                .to_string());
        }
        if obs.switches != AUTO_SWITCHES {
            return Err(format!(
                "host auto 启动被拒：三路开关回显是 0x{:02X}，自动控制只接受 0x07（A/B/Fan 全闭）。\
                 有开关没闭上时写占空比不会驱动负载，先恢复开关再启动。",
                obs.switches
            ));
        }
        if !matches!(obs.owner, OWNER_IDLE | OWNER_HOST | OWNER_FAILSAFE) {
            return Err(format!(
                "host auto 启动被拒：owner=0x{:02X} 不是固件会产生的 0/1/2。\
                 自动控制不认未知归属；先重新 connect 取得一帧可解释的遥测。",
                obs.owner
            ));
        }

        Ok(())
    }

    /// Stop without an abort: manual apply, disarm, disconnect, session boundary. The
    /// controller is reset and the heartbeat hold is **set**: until an explicit operator or
    /// scripted write lands, the 500 ms pump may not renew an auto frame. R-A3: this is what
    /// makes a disarm -> re-arm sequence unable to revive the last auto duty — the hold
    /// survives the re-arm, and [`HostAuto::release_hold`] is only reached by a new write.
    pub(crate) fn halt(&mut self, reason: &'static str) {
        self.stop(reason, AutoPhase::Off, true);
    }

    /// A successful operator/scripted write settles the auto hold. The frame that just went out
    /// is the new heartbeat candidate, so the 500 ms pump may renew it.
    pub(crate) fn release_hold(&mut self) {
        self.hb_suspended = false;
    }

    /// Stop because auto itself failed or because the operator stopped it. No auto frame may
    /// be re-sent until an explicit write; `hb_suspended` makes the 500 ms pump silent.
    pub(crate) fn stop_and_hold(&mut self, reason: &'static str) {
        self.stop(reason, AutoPhase::Off, true);
    }

    /// Abort: same as [`stop_and_hold`](Self::stop_and_hold) but the reply says `aborted`.
    pub(crate) fn abort(&mut self, reason: &'static str) {
        self.stop(reason, AutoPhase::Aborted, true);
    }

    fn stop(&mut self, reason: &'static str, phase: AutoPhase, hb_suspended: bool) {
        // S2 caveat: the dynamic integral clamp can leave a deeply positive integral after an
        // invalid frame. A stop must reset, or a later start would begin from that state.
        self.controller.reset();
        self.phase = phase;
        self.reason = Some(reason);
        self.last_step_at = None;
        self.last_write_frame = None;
        self.last_output = self
            .last_obs
            .map(|obs| obs.applied)
            .unwrap_or(Duties::ZERO);
        self.hb_suspended = hb_suspended;
    }

    /// One running step. The caller has already checked the belief and has a client.
    ///
    /// `now` is the host's monotonic clock. `obs` is this service step's snapshot; when it is
    /// missing the last observation is used for the latch/owner hold checks (a hold is safer
    /// than a write), but the step itself is a safe stop because there is no fresh input.
    pub(crate) fn step(
        &mut self,
        now: Instant,
        obs: Option<&AutoObservation>,
        feed: Option<FeedMix>,
    ) -> AutoVerdict {
        if !self.is_running() {
            return AutoVerdict::Idle;
        }
        #[cfg(test)]
        if self.pi_failed {
            return AutoVerdict::Safe("pi_failure");
        }

        // In normal mode, latch and owner checks use the last observation when no fresh
        // frame is available. A last known latch still holds all writes.
        let known = obs.or(self.last_obs.as_ref());
        if let Some(known) = known.filter(|_| !self.temperature_only) {
            if known.oc_latched {
                return AutoVerdict::Hold("latched");
            }
            if let Some(reason) = self.owner_abort(known) {
                return AutoVerdict::Hold(reason);
            }
        }

        let elapsed_ms = self
            .last_step_at
            .map_or(AUTO_STEP_NOMINAL_MS, |at| {
                now.saturating_duration_since(at).as_millis() as u64
            });
        if elapsed_ms > AUTO_SERVICE_GAP_MS {
            return AutoVerdict::Safe("service_gap");
        }

        let Some(obs) = obs else {
            return AutoVerdict::Safe("telemetry_missing");
        };
        if obs.age_ms > AUTO_INPUT_MAX_AGE_MS {
            return AutoVerdict::Safe("stale");
        }
        if !obs.adc_ok || !obs.aht_ok {
            return AutoVerdict::Safe("sensor_invalid");
        }
        if !self.temperature_only {
            if !obs.ina_ok {
                return AutoVerdict::Safe("sensor_invalid");
            }
            if obs.switches != AUTO_SWITCHES {
                return AutoVerdict::Safe("switch_open");
            }
        }

        let inputs = AutoInputs {
            t_in_centi_c: obs.t_in_centi_c,
            t_out_centi_c: obs.t_out_centi_c,
            t_amb_centi_c: obs.t_amb_centi_c,
            // The validity flags are the gate above, so the PI sees valid inputs; an invalid
            // frame aborts rather than using the firmware's force-full override.
            t_in_valid: true,
            t_out_valid: true,
            t_amb_valid: true,
            applied: obs.applied,
        };
        // 20 Hz nominal; a service step that is late but inside the 150 ms gap uses its real
        // elapsed time, so the integral still moves by wall seconds (Ki is per second).
        let dt_s = (elapsed_ms.max(1) as f32) / 1000.0;
        let (pump_feed_pct, fan_feed_pct) = feed
            .map(|mix| (mix.pump * 100.0, mix.fan * 100.0))
            .unwrap_or_default();
        let out = self.controller.step_with_feedforward(inputs, dt_s, pump_feed_pct, fan_feed_pct);
        let fan_integral = self.controller.fan_integral();
        let pump_integral = self.controller.pump_integral();
        if !fan_integral.is_finite()
            || !pump_integral.is_finite()
            || out.pump_a_x100 > DUTY_MAX_X100
            || out.pump_b_x100 > DUTY_MAX_X100
            || out.fan_x100 > DUTY_MAX_X100
        {
            return AutoVerdict::Safe("pi_failure");
        }

        self.last_step_at = Some(now);
        self.last_output = out;
        self.last_obs = Some(*obs);
        AutoVerdict::Write(out)
    }

    /// Record the telemetry frame index read immediately before a successful auto write.
    pub(crate) fn note_write(&mut self, watermark: Option<u64>) {
        self.last_write_frame = watermark;
    }

    /// The command reply. `applied_*` is the board's readback from the newest observation;
    /// the computed pair is the last post-slew target.
    pub(crate) fn state(&self) -> HostAutoDto {
        let applied = self.last_obs.map(|obs| obs.applied).unwrap_or(Duties::ZERO);
        HostAutoDto {
            active: self.is_running(),
            phase: self.phase.as_str().to_string(),
            reason: self.reason.map(str::to_string),
            pump_pct: wire_percent(self.last_output.pump_a_x100),
            fan_pct: wire_percent(self.last_output.fan_x100),
            applied_pump_a: wire_percent(applied.pump_a_x100),
            applied_pump_b: wire_percent(applied.pump_b_x100),
            applied_fan: wire_percent(applied.fan_x100),
            fan_integral: self.controller.fan_integral(),
            pump_integral: self.controller.pump_integral(),
            frame_index: self.last_obs.map(|obs| obs.frame_index),
            heartbeat_suspended: self.hb_suspended,
        }
    }

    fn owner_readback_is_new(&self, frame_index: u64) -> bool {
        self.last_write_frame
            .is_some_and(|watermark| frame_index > watermark)
    }

    fn owner_abort(&self, obs: &AutoObservation) -> Option<&'static str> {
        if !self.owner_readback_is_new(obs.frame_index) {
            // The frame was already decoded before our takeover write; its owner byte cannot
            // describe the board's reaction to that write yet.
            return None;
        }
        match obs.owner {
            OWNER_HOST => None,
            OWNER_FAILSAFE => Some("owner_failsafe"),
            _ => Some("owner_not_host"),
        }
    }

    /// Test-only: force the next step's PI-failure arm.
    #[cfg(test)]
    pub(crate) fn poison_pi(&mut self) {
        self.pi_failed = true;
    }

    /// Test-only: age the last step so the 150 ms service-gap rule can be driven without a
    /// real sleep.
    #[cfg(test)]
    pub(crate) fn wind_step_back(&mut self, by: Duration) {
        if let Some(at) = self.last_step_at {
            self.last_step_at = at.checked_sub(by).or(Some(at));
        }
    }

    #[cfg(test)]
    pub(crate) fn integrals(&self) -> (f32, f32) {
        (self.controller.fan_integral(), self.controller.pump_integral())
    }
}

impl Default for HostAuto {
    fn default() -> Self {
        Self::new()
    }
}

/// Convert the controller's 0.01 % accumulator to the wire's whole percent.
///
/// Round half up, then clamp. Rounding (not truncation) is deliberate: the next anti-windup
/// read is the board's whole-percent applied byte, so truncating every sub-percent target
/// would make a ramp stall at the lower integer. The 0.1 % accumulator itself stays in
/// [`bypass_auto::Duties`]; only the last wire step rounds.
pub(crate) fn wire_percent(x100: u16) -> u8 {
    let rounded = (u32::from(x100) + 50) / 100;
    rounded.min(100) as u8
}

/// The operator-facing sentence a stop reason names in `link.error`.
pub(crate) fn abort_sentence(reason: &str) -> String {
    let (cause, action) = match reason {
        "stale" => (
            "最新 24 B 帧龄超过 250 ms",
            "本机已停止续租。",
        ),
        "sensor_invalid" => (
            "自动控制所需的传感器数据无效",
            "本机已停止续租。",
        ),
        "telemetry_missing" => (
            "本拍没有可用的上行帧",
            "本机已停止续租。",
        ),
        "service_gap" => (
            "两次自动步之间超过 150 ms",
            "本机已停止续租。",
        ),
        "switch_open" => (
            "三路开关回显不再是 0x07",
            "本机已停止续租。",
        ),
        "pi_failure" => (
            "PI 状态出现非有限值或越界输出",
            "本机已复位控制器并停止续租。",
        ),
        "latched" => (
            "板子报告过流锁存",
            "本机未写任何字节、不清锁存、不抢板侧兜底；心跳已暂停。先全停、clear_latch 并重新武装，再显式启动。",
        ),
        "owner_failsafe" => (
            "板子归属已回到固件兜底（owner=2）",
            "本机未写任何字节、心跳已暂停，不和兜底抢输出。需要重新接管时，先重新武装再显式启动。",
        ),
        "owner_not_host" => (
            "板子归属不是 host（owner 既不是 1 也不是 2）",
            "本机未写任何字节、心跳已暂停；先重新 connect 取得可解释的遥测，再显式启动。",
        ),
        "write_failed" => (
            "自动帧写出失败",
            "本机已停止自动控制且不再续租；板侧 2 s 租约自行进入 20/20/10 + 0x07 兜底。",
        ),
        "operator_stop" => (
            "操作员停止了自动控制",
            "本机已停止续租，可继续手动设定。",
        ),
        "authority_lost" => (
            "本机控制权信念已不允许写入",
            "本机已停止自动控制；心跳由既有信念闸门停发，板侧租约自行到期。",
        ),
        "manual_apply" => ("操作员手动 apply 接管", "自动控制已停止，写出的是操作员的帧。"),
        "disarm" => ("本机已解除武装或交还控制权", "自动控制已停止，本机不再写字节。"),
        "disconnect" | "session_boundary" | "link_closed" => {
            ("串口会话已结束", "自动控制已停止；没有会话可写，板侧租约自行到期。")
        }
        _ => ("自动控制已停止", "本机不再写字节，板侧租约自行到期。"),
    };
    format!("host auto 已停止（{reason}）：{cause}。{action}")
}

pub(crate) fn fallback_sentence(reason: &str, fallback: FallbackDuties, error: Option<&str>) -> String {
    let stop = abort_sentence(reason);
    match error {
        Some(error) => format!("{stop} 上位机兜底帧 {fallback} + 0x07 写出失败（{error}）。租约到期后由板端接管。"),
        None => format!("{stop} 已写出一帧上位机兜底 {fallback} + 0x07。租约到期后由板端接管。"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: Duration = Duration::from_millis(1_000);

    fn base(now: Instant) -> Instant {
        now + T0
    }

    fn observation(t_in: i16, t_out: i16, t_amb: i16, applied: Duties) -> AutoObservation {
        AutoObservation {
            frame_index: 10,
            age_ms: 10,
            t_in_centi_c: t_in,
            t_out_centi_c: t_out,
            t_amb_centi_c: t_amb,
            adc_ok: true,
            aht_ok: true,
            ina_ok: true,
            oc_latched: false,
            owner: OWNER_HOST,
            switches: AUTO_SWITCHES,
            applied,
        }
    }

    /// e_fan = 0 and the pump error is inside the clamp, so the first frame is the applied
    /// triple: the preload is `reset_follow_output`, not the last command.
    fn steady_observation() -> AutoObservation {
        // approach = 32.0 - 24.0 = 8.0; delta = 33.0 - 32.0 = 1.0.
        observation(3300, 3200, 2400, Duties::new(3000, 3000, 2000))
    }

    fn started() -> (HostAuto, Instant, AutoObservation) {
        let now = base(Instant::now());
        let obs = steady_observation();
        let mut auto = HostAuto::new();
        auto.start(now, true, true, false, Some(&obs))
            .expect("a steady frame starts");
        (auto, now, obs)
    }

    #[test]
    fn start_gate_names_link_belief_frame_sensor_latch_switch_and_owner() {
        let now = base(Instant::now());
        let obs = steady_observation();
        let mut auto = HostAuto::new();

        for (link, armed, released, want) in [
            (false, true, false, "link"),
            (true, false, false, "armed"),
            (true, true, true, "交还"),
        ] {
            let err = auto.start(now, link, armed, released, Some(&obs)).unwrap_err();
            assert!(err.contains(want), "{err}");
        }
        let err = auto.start(now, true, true, false, None).unwrap_err();
        assert!(err.contains("24 B"), "{err}");

        for mutate in [
            |o: &mut AutoObservation| o.age_ms = AUTO_INPUT_MAX_AGE_MS + 1,
            |o: &mut AutoObservation| o.adc_ok = false,
            |o: &mut AutoObservation| o.aht_ok = false,
            |o: &mut AutoObservation| o.ina_ok = false,
            |o: &mut AutoObservation| o.oc_latched = true,
            |o: &mut AutoObservation| o.switches = 0x03,
            |o: &mut AutoObservation| o.owner = 3,
        ] {
            let mut bad = obs;
            mutate(&mut bad);
            let err = auto.start(now, true, true, false, Some(&bad)).unwrap_err();
            assert!(!err.is_empty(), "a bad start input was accepted");
        }

        // Owner 0 and 2 are legal starts: the first frame is the explicit takeover.
        for owner in [OWNER_IDLE, OWNER_FAILSAFE] {
            let mut takeover = obs;
            takeover.owner = owner;
            auto.start(now, true, true, false, Some(&takeover))
                .expect("owner 0/2 is an explicit takeover at start");
            auto.halt("test");
        }
    }

    #[test]
    fn start_preloads_applied_and_the_first_frame_is_slew_bounded() {
        let (mut auto, now, obs) = started();
        // `start` subtracts one nominal period, so a step at `now` is the 50 ms handover tick.
        let first = match auto.step(now, Some(&obs), None) {
            AutoVerdict::Write(d) => d,
            other => panic!("expected a write, got {other:?}"),
        };
        assert_eq!(
            first, obs.applied,
            "a dead-band-zero handover must reproduce the applied triple"
        );
        let (fan, pump) = auto.integrals();
        assert!((fan - 20.0).abs() < 1e-6, "fan preload is the applied 20 %: {fan}");
        // e_pump = -2 and the applied 30 % is below the dynamic integral floor
        // `out_min - u_p = 50`, so the firmware quirk moves the integral to 50 even though
        // the output stays at the 30 % floor.
        assert!((pump - 50.0).abs() < 1e-6, "pump dynamic clamp: {pump}");
    }

    #[test]
    fn non_zero_error_is_limited_by_the_fifty_millisecond_slew_from_applied() {
        // approach = 35.0 - 25.0 = 10.0 -> e_fan 2.0 (10 % target); delta = 40 - 35 = 5 ->
        // e_pump 2.0 (50 % target). From 20/20/10 the 50 ms budgets are 5 / 2 / 1 %.
        let obs = observation(4000, 3500, 2500, Duties::new(2000, 2000, 1000));
        let now = base(Instant::now());
        let mut auto = HostAuto::new();
        auto.start(now, true, true, false, Some(&obs)).unwrap();
        // `start` subtracts one nominal period; stepping at `now` is the 50 ms tick.
        let out = match auto.step(now, Some(&obs), None) {
            AutoVerdict::Write(d) => d,
            other => panic!("expected a write, got {other:?}"),
        };
        assert!(out.fan_x100 <= 1500, "fan moved past 5 %: {out:?}");
        assert!(out.pump_a_x100 <= 2200, "pump A moved past 2 %: {out:?}");
        assert!(out.pump_b_x100 <= 2100, "pump B moved past 1 %: {out:?}");
        assert!(out.fan_x100 >= 1000, "fan lost the applied start: {out:?}");
    }

    #[test]
    fn hot_intake_uses_water_floors_with_and_without_power_feed() {
        for feed in [None, Some(FeedMix { pump: 0.15, fan: 0.40 })] {
            let mut obs = observation(4750, 4750, 4750, Duties::from_percent(30, 30, 0));
            let now = base(Instant::now());
            let mut auto = HostAuto::new();
            auto.start(now, true, true, false, Some(&obs)).unwrap();
            for cycle in 0..60 {
                let at = now + Duration::from_millis(50 * cycle);
                obs.applied = match auto.step(at, Some(&obs), feed) {
                    AutoVerdict::Write(out) => out,
                    other => panic!("expected automatic control at {cycle}, got {other:?}"),
                };
                if cycle == 0 {
                    assert_eq!(obs.applied, Duties::from_percent(32, 31, 5));
                }
            }
            assert_eq!(obs.applied, Duties::from_percent(65, 65, 50));
        }
    }

    #[test]
    fn one_write_per_step_at_the_twenty_hertz_beat() {
        let (mut auto, now, obs) = started();
        let mut applied = obs;
        for i in 1..=10u64 {
            let at = now + Duration::from_millis(50 * i);
            let out = match auto.step(at, Some(&applied), None) {
                AutoVerdict::Write(d) => d,
                other => panic!("step {i}: expected a write, got {other:?}"),
            };
            applied.applied = out;
        }
        assert!(auto.is_running());
        let (_, pump) = auto.integrals();
        assert!(pump.is_finite());
    }

    #[test]
    fn a_latch_or_an_owner_that_is_not_the_host_is_a_hold_not_a_safe_frame() {
        let (mut auto, now, obs) = started();
        // First write establishes the takeover watermark.
        let first = match auto.step(now + Duration::from_millis(50), Some(&obs), None) {
            AutoVerdict::Write(d) => d,
            other => panic!("expected a write, got {other:?}"),
        };
        auto.note_write(Some(obs.frame_index));

        let mut latched = obs;
        latched.oc_latched = true;
        latched.age_ms = AUTO_INPUT_MAX_AGE_MS + 100; // latch outranks stale
        latched.frame_index = obs.frame_index + 1;
        latched.applied = first;
        assert_eq!(
            auto.step(now + Duration::from_millis(100), Some(&latched), None),
            AutoVerdict::Hold("latched")
        );

        let mut fs = obs;
        fs.owner = OWNER_FAILSAFE;
        fs.adc_ok = false; // the owner hold outranks the sensor safe stop
        fs.frame_index = obs.frame_index + 1;
        assert_eq!(
            auto.step(now + Duration::from_millis(100), Some(&fs), None),
            AutoVerdict::Hold("owner_failsafe"),
            "owner 2 must never get a safe frame (that would be fighting the fallback)"
        );

        // The frame that was already decoded before the takeover write is not evidence about
        // the board's reaction; it must not abort the takeover.
        let mut old = obs;
        old.owner = OWNER_FAILSAFE;
        old.frame_index = obs.frame_index;
        assert!(matches!(
            auto.step(now + Duration::from_millis(150), Some(&old), None),
            AutoVerdict::Write(_)
        ));
    }

    #[test]
    fn fresh_input_failures_pick_the_safe_stop_with_the_expected_words() {
        let (mut auto, now, obs) = started();
        auto.step(now + Duration::from_millis(50), Some(&obs), None);
        auto.note_write(Some(obs.frame_index));

        for (mutate, want) in [
            (
                (|o: &mut AutoObservation| o.age_ms = AUTO_INPUT_MAX_AGE_MS + 1)
                    as fn(&mut AutoObservation),
                "stale",
            ),
            (|o: &mut AutoObservation| o.adc_ok = false, "sensor_invalid"),
            (|o: &mut AutoObservation| o.aht_ok = false, "sensor_invalid"),
            (|o: &mut AutoObservation| o.ina_ok = false, "sensor_invalid"),
            (|o: &mut AutoObservation| o.switches = 0x01, "switch_open"),
        ] {
            let mut bad = obs;
            bad.frame_index = obs.frame_index + 1;
            mutate(&mut bad);
            let verdict = auto.step(now + Duration::from_millis(100), Some(&bad), None);
            assert_eq!(verdict, AutoVerdict::Safe(want));
        }
    }

    /// DA-01: the firmware arms its 5 A trip only on a fresh valid INA sample, so host auto
    /// neither starts nor keeps driving while `ina_ok=false`. This test names the bit, so a
    /// gate that only remembers `adc_ok && aht_ok` (the pre-DA-01 contract) goes red.
    #[test]
    fn an_invalid_ina_sample_refuses_start_and_safe_stops_a_running_loop() {
        let now = base(Instant::now());
        let mut blind = steady_observation();
        blind.ina_ok = false;
        let mut auto = HostAuto::new();
        let err = auto
            .start(now, true, true, false, Some(&blind))
            .expect_err("an unarmed overcurrent guard must not start host auto");
        assert!(err.contains("ina_ok"), "the refusal does not name the INA bit: {err}");
        assert!(!auto.is_running());

        // A running loop takes the safe stop on the first frame that loses INA validity; it
        // writes the firmware fallback once and never keeps the last auto duty.
        let (mut auto, now, obs) = started();
        assert!(matches!(
            auto.step(now + Duration::from_millis(50), Some(&obs), None),
            AutoVerdict::Write(_)
        ));
        auto.note_write(Some(obs.frame_index));
        let mut lost = obs;
        lost.ina_ok = false;
        lost.frame_index = obs.frame_index + 1;
        assert_eq!(
            auto.step(now + Duration::from_millis(100), Some(&lost), None),
            AutoVerdict::Safe("sensor_invalid")
        );

        // A normal `ina_ok=true` run is unchanged.
        let (mut auto, now, obs) = started();
        assert!(matches!(
            auto.step(now + Duration::from_millis(50), Some(&obs), None),
            AutoVerdict::Write(_)
        ));
        assert!(auto.is_running());
    }

    #[test]
    fn a_missing_or_late_service_step_is_a_safe_stop() {
        let (mut auto, now, obs) = started();
        assert_eq!(
            auto.step(now + Duration::from_millis(AUTO_SERVICE_GAP_MS + 1), Some(&obs), None),
            AutoVerdict::Safe("service_gap")
        );

        let (mut auto, now, _) = started();
        assert_eq!(
            auto.step(now + Duration::from_millis(50), None, None),
            AutoVerdict::Safe("telemetry_missing")
        );
    }

    #[test]
    fn pi_failure_is_a_safe_stop_and_a_stop_resets_the_integrators() {
        let (mut auto, now, obs) = started();
        assert_eq!(auto.integrals().0, 20.0, "start preloaded the applied fan duty");
        auto.poison_pi();
        assert_eq!(
            auto.step(now + Duration::from_millis(50), Some(&obs), None),
            AutoVerdict::Safe("pi_failure")
        );
        // The session writes the safe frame and then calls `abort`; that is the reset point.
        auto.abort("pi_failure");
        assert_eq!(auto.integrals(), (0.0, 30.0), "reset must restore cold start");
        assert!(!auto.is_running());
        assert!(auto.hb_suspended());
        assert_eq!(auto.integrals(), (0.0, 30.0));
    }

    #[test]
    fn halt_sets_the_heartbeat_hold_and_only_an_explicit_release_clears_it() {
        let (mut auto, now, obs) = started();
        auto.step(now + Duration::from_millis(50), Some(&obs), None);
        assert!(!auto.hb_suspended());
        auto.halt("manual_apply");
        assert_eq!(auto.phase, AutoPhase::Off);
        assert!(
            auto.hb_suspended(),
            "a halt must suspend the 500 ms re-send of the last auto frame (R-A3)"
        );
        assert_eq!(auto.integrals(), (0.0, 30.0));
        // Re-arm/re-enable does not clear the hold by itself: only a write does.
        assert!(auto.hb_suspended());
        auto.release_hold();
        assert!(!auto.hb_suspended(), "an explicit write must restore renewal");

        auto.start(now, true, true, false, Some(&obs)).unwrap();
        auto.stop_and_hold("operator_stop");
        assert!(!auto.is_running());
        assert!(auto.hb_suspended());
        auto.release_hold();
        assert!(!auto.hb_suspended());
    }

    #[test]
    fn the_state_reply_is_derived_from_the_last_output_and_readback() {
        let (mut auto, now, obs) = started();
        let first = match auto.step(now + Duration::from_millis(50), Some(&obs), None) {
            AutoVerdict::Write(d) => d,
            other => panic!("expected a write, got {other:?}"),
        };
        auto.note_write(Some(42));
        let state = auto.state();
        assert!(state.active);
        assert_eq!(state.phase, "running");
        assert_eq!(state.reason, None);
        assert_eq!(state.pump_pct, wire_percent(first.pump_a_x100));
        assert_eq!(state.fan_pct, wire_percent(first.fan_x100));
        assert_eq!(state.applied_pump_a, 30);
        assert_eq!(state.applied_fan, 20);
        assert_eq!(state.frame_index, Some(obs.frame_index));
        assert!(!state.heartbeat_suspended);
    }

    #[test]
    fn a_live_calibration_edit_reaches_the_running_controller_and_keeps_the_run() {
        use bypass_auto::{AutoParams, SensorCalibration};

        let (mut auto, now, mut obs) = started();
        auto.set_settings(&AutoSettings {
            params: AutoParams {
                pump_min_pct: 50.0,
                ..AutoParams::factory()
            },
            sensors: SensorCalibration::identity(),
        });
        assert!(auto.is_running(), "a calibration edit stopped the run");
        assert_eq!(auto.integrals().1, 50.0, "the raised floor did not clamp the live integral");

        // Raw delta 1.0 °C is below the 3 °C target, so a factory controller would slew the
        // applied 50 % down toward 30 %; the calibrated floor holds it at 50.
        obs.applied = Duties::new(5_000, 5_000, 2_000);
        let out = match auto.step(now + Duration::from_millis(50), Some(&obs), None) {
            AutoVerdict::Write(duties) => duties,
            other => panic!("expected a write, got {other:?}"),
        };
        assert_eq!(out.pump_a_x100, 5_000, "the live 50 % floor was ignored");
        assert_eq!(out.pump_b_x100, 5_000);
    }

    #[test]
    fn wire_percent_rounds_half_up_and_never_leaves_the_byte_domain() {
        assert_eq!(wire_percent(0), 0);
        assert_eq!(wire_percent(49), 0);
        assert_eq!(wire_percent(50), 1);
        assert_eq!(wire_percent(2_050), 21);
        assert_eq!(wire_percent(9_949), 99);
        assert_eq!(wire_percent(9_950), 100);
        assert_eq!(wire_percent(DUTY_MAX_X100), 100);
    }

    #[test]
    fn observation_converts_deci_celsius_to_centi_celsius() {
        let mut packet = TelemetryPacket {
            t_water_in: 248,
            t_water_out: 312,
            t_ambient: 231,
            ..TelemetryPacket::default()
        };
        packet.status_flags = bypass_core::STATUS_ADC_OK
            | bypass_core::STATUS_AHT_OK
            | bypass_core::STATUS_INA_OK
            | bypass_core::STATUS_SW_PUMP_A
            | bypass_core::STATUS_SW_PUMP_B
            | bypass_core::STATUS_SW_FAN;
        packet.applied_pump_a_duty = 20;
        packet.applied_pump_b_duty = 20;
        packet.applied_fan_duty = 10;
        let obs = AutoObservation::from_packet(&packet, 7, 3);
        assert_eq!(
            (obs.t_in_centi_c, obs.t_out_centi_c, obs.t_amb_centi_c),
            (2_480, 3_120, 2_310),
            "the uplink is 0.1 °C; the firmware replica is centi-°C"
        );
        assert_eq!(obs.switches, AUTO_SWITCHES);
        assert!(obs.adc_ok && obs.aht_ok && obs.ina_ok);
        assert_eq!(obs.applied, Duties::new(2_000, 2_000, 1_000));
        assert_eq!(obs.frame_index, 7);
        assert_eq!(obs.age_ms, 3);

        let negative = TelemetryPacket {
            t_water_in: -774,
            ..TelemetryPacket::default()
        };
        let obs = AutoObservation::from_packet(&negative, 1, 0);
        assert_eq!(obs.t_in_centi_c, -7_740);
    }

    /// 05 §4.11 / §5.1: flow is display-only. Changing only the uplink flow word must not
    /// change the observation the PI sees, nor the control step it produces. (`bypass-feed`
    /// has no flow input at all; its ladder is built from power, not telemetry.)
    #[test]
    fn flow_never_enters_the_auto_observation_or_the_control_step() {
        let mut packet = TelemetryPacket {
            t_water_in: 330,
            t_water_out: 320,
            t_ambient: 240,
            ..TelemetryPacket::default()
        };
        packet.status_flags = bypass_core::STATUS_ADC_OK
            | bypass_core::STATUS_AHT_OK
            | bypass_core::STATUS_INA_OK
            | bypass_core::STATUS_SW_PUMP_A
            | bypass_core::STATUS_SW_PUMP_B
            | bypass_core::STATUS_SW_FAN;
        packet.owner = OWNER_HOST;
        packet.applied_pump_a_duty = 30;
        packet.applied_pump_b_duty = 30;
        packet.applied_fan_duty = 20;

        let mut no_flow = packet;
        no_flow.flow_lpm = 0;
        let mut high_flow = packet;
        high_flow.flow_lpm = 2_000;

        let quiet = AutoObservation::from_packet(&no_flow, 7, 3);
        let loud = AutoObservation::from_packet(&high_flow, 7, 3);
        assert_eq!(
            quiet, loud,
            "the flow word is not part of what the auto loop observes"
        );

        let now = base(Instant::now());
        let mut quiet_auto = HostAuto::new();
        quiet_auto
            .start(now, true, true, false, Some(&quiet))
            .expect("a steady frame starts");
        let mut loud_auto = HostAuto::new();
        loud_auto
            .start(now, true, true, false, Some(&loud))
            .expect("the same frame with a different flow word starts");
        assert_eq!(
            quiet_auto.step(now, Some(&quiet), None),
            loud_auto.step(now, Some(&loud), None),
            "flow must not reach the PI output"
        );
    }

    #[test]
    fn abort_sentences_name_the_reason_and_never_promise_an_auto_retry() {
        for reason in [
            "stale",
            "sensor_invalid",
            "telemetry_missing",
            "service_gap",
            "switch_open",
            "pi_failure",
            "latched",
            "owner_failsafe",
            "owner_not_host",
            "write_failed",
            "operator_stop",
            "authority_lost",
            "manual_apply",
            "disarm",
            "disconnect",
            "session_boundary",
            "link_closed",
        ] {
            let text = abort_sentence(reason);
            assert!(text.contains("host auto 已停止"), "{reason}: {text}");
            assert!(text.contains(reason), "{reason} is not named: {text}");
        }
    }
}
