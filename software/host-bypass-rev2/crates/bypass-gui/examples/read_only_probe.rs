//! Read-only bench probe for the bypass board's 24-byte uplink frame.
//!
//! Run (bench host, COM6 already enumerated):
//!
//! ```text
//! cargo run -p bypass-gui --example read_only_probe -- COM6 10
//! cargo run -p bypass-gui --example read_only_probe -- --via-core COM6 10
//! ```
//!
//! The port defaults to `COM6` and the window to 10 s. Without `--via-core` the probe opens the
//! port itself and raises DTR through a raw `GetCommState`/`SetCommState` pair (the independent
//! bench control). With `--via-core` it calls the shipping `SerialTransceiver::open` and polls
//! `get_telemetry()` / `stats()` instead, so the shipping path can be measured in the same
//! session. Both modes are read-only.
//!
//! ## What this program is allowed to do
//!
//! * Open the named port with the parameters rev2's contract states instead of guessed ones:
//!   115200 8N1, no flow control, 1 ms read timeout (`control.rs::DEFAULT_BAUD` and
//!   `docs/M2-CONTRACT.md` §2.1, which mirror `SerialTransceiver::open`).
//! * Raise DTR once. The board publishes telemetry only while `tud_cdc_connected()` holds, and
//!   that predicate is DTR-only (`main.c::host_present`), so a port opened with DTR low shows an
//!   empty stream - `serialport-rs` disables DTR in the DCB it applies on open. DTR is a
//!   modem-control line: no byte is queued for the driver.
//!
//!   The raise goes through `GetCommState`/`SetCommState` (`fDtrControl = DTR_CONTROL_ENABLE`),
//!   the bench's documented-good path. `serialport-rs`'s DTR setter is exactly
//!   `EscapeCommFunction(SETDTR)`; an earlier bench run measured that escape as
//!   success-but-zero-bytes, while a 2026-10-22 re-run from a forced DTR-low state did not
//!   reproduce the empty stream. The raw path stays the independent control; `--via-core`
//!   exercises the shipping `SerialTransceiver::open`, which now writes the same DCB field before
//!   its reader starts.
//! * Read. Framing and decoding are `bypass_core`'s own `TelemetryFramer` +
//!   `TelemetryPacket::decode`, i.e. the shipping decode path, so the tally below is what the GUI
//!   itself would see.
//!
//! ## What it cannot do
//!
//! There is no outbound data path anywhere in this file: no control frame, no heartbeat, no
//! latch clear, no engine and no sidecar. In the default raw mode the driver calls are `read`
//! (bytes in), `GetCommState` and `SetCommState` (line control). `--via-core` adds the library's
//! own open path - the same DCB write plus one RTS modem-control call - and its reader thread only
//! reads; neither mode calls a write API. Opening is one attempt - no retry, no forced share
//! change - so a busy, missing or denied port ends the run with exit code 2.

fn main() {
    #[cfg(windows)]
    probe::run();

    #[cfg(not(windows))]
    {
        eprintln!(
            "read_only_probe: this bench probe drives a Windows COM port (DTR line control via \
             kernel32); run it on the bench host."
        );
        std::process::exit(2);
    }
}

#[cfg(windows)]
mod probe {
    use std::collections::BTreeMap;
    use std::io::Read;
    use std::time::{Duration, Instant};

    // `TELEM_CHECKSUM_INDEX` is not in the crate root's re-export list, so it comes from the
    // module that derives it from `TELEM_FRAME_LEN` (`protocol.rs`, owner ruling F).
    use bypass_core::protocol::TELEM_CHECKSUM_INDEX;
    use bypass_core::{
        parse_state_line, FramerItem, ProtocolError, SerialTransceiver, StateLine, TelemetryFramer,
        TelemetryPacket, TELEM_FRAME_LEN, TELEM_SYNC0, TELEM_SYNC1, WIRE_RING_CAPACITY,
    };
    use serialport::{DataBits, FlowControl, Parity, StopBits};

    /// `control.rs::DEFAULT_BAUD` / `docs/M2-CONTRACT.md` §2.1. The board's CDC ignores the
    /// number; the probe still agrees with the shipping engine so the two open the port alike.
    const BAUD: u32 = 115_200;
    /// §2.1's "读超时 1 ms" - the same timeout `SerialTransceiver::open` asks for.
    const READ_TIMEOUT_MS: u64 = 1;
    const DEFAULT_PORT: &str = "COM6";
    const DEFAULT_WINDOW_S: f64 = 10.0;
    /// Raw stream bytes retained for the end-of-run wire check.
    const RAW_TAIL: usize = 4096;

    mod line_control {
        use std::ffi::c_void;
        use std::os::windows::io::AsRawHandle;

        /// The 28-byte `DCB` of winbase.h. Only the bitfield word matters here: `fDtrControl`
        /// occupies bits 4..=5 and `fRtsControl` bits 12..=13; every other field is handed back
        /// exactly as `GetCommState` filled it.
        #[repr(C)]
        #[derive(Clone, Copy)]
        struct Dcb {
            dcblength: u32,
            baud_rate: u32,
            flags: u32,
            w_reserved: u16,
            xon_lim: u16,
            xoff_lim: u16,
            byte_size: u8,
            parity: u8,
            stop_bits: u8,
            xon_char: u8,
            xoff_char: u8,
            error_char: u8,
            eof_char: u8,
            evt_char: u8,
            w_reserved1: u16,
        }

        const _: () = assert!(std::mem::size_of::<Dcb>() == 28);

        /// `DTR_CONTROL_MASK` / `DTR_CONTROL_ENABLE` from winbase.h, as bit positions in the
        /// flag word (`fDtrControl` is a 2-bit field at bit 4).
        const DTR_CONTROL_MASK: u32 = 0b11 << 4;
        const DTR_CONTROL_ENABLE: u32 = 0b01 << 4;

        #[link(name = "kernel32")]
        extern "system" {
            fn GetCommState(h_file: *mut c_void, dcb: *mut Dcb) -> i32;
            fn SetCommState(h_file: *mut c_void, dcb: *const Dcb) -> i32;
        }

        /// Enable DTR on the open handle. `Err` carries the Win32 message when the driver refuses;
        /// nothing here touches the data path.
        pub fn enable_dtr(port: &serialport::COMPort) -> Result<(), String> {
            let handle = port.as_raw_handle() as *mut c_void;
            // SAFETY: `Dcb` is a plain scalar struct matching winbase.h's 28-byte DCB, zeroed so
            // the length field can be populated before the driver is asked to fill it.
            let mut dcb: Dcb = unsafe { std::mem::zeroed() };
            dcb.dcblength = std::mem::size_of::<Dcb>() as u32;
            if unsafe { GetCommState(handle, &mut dcb) } == 0 {
                return Err(std::io::Error::last_os_error().to_string());
            }
            dcb.flags = (dcb.flags & !DTR_CONTROL_MASK) | DTR_CONTROL_ENABLE;
            if unsafe { SetCommState(handle, &dcb) } == 0 {
                return Err(std::io::Error::last_os_error().to_string());
            }
            Ok(())
        }
    }

    #[derive(Default)]
    struct RangeI16 {
        min: Option<i16>,
        max: Option<i16>,
    }

    impl RangeI16 {
        fn push(&mut self, value: i16) {
            self.min = Some(self.min.map_or(value, |m| m.min(value)));
            self.max = Some(self.max.map_or(value, |m| m.max(value)));
        }

        fn show(&self, unit: &str, scale: f64) -> String {
            match (self.min, self.max) {
                (Some(lo), Some(hi)) => {
                    format!("{:.1}..{:.1} {unit}", lo as f64 / scale, hi as f64 / scale)
                }
                _ => "n/a".to_string(),
            }
        }

        fn show_raw(&self) -> String {
            match (self.min, self.max) {
                (Some(lo), Some(hi)) => format!("{lo}..{hi}"),
                _ => "n/a".to_string(),
            }
        }
    }

    #[derive(Default)]
    struct RangeU16 {
        min: Option<u16>,
        max: Option<u16>,
    }

    impl RangeU16 {
        fn push(&mut self, value: u16) {
            self.min = Some(self.min.map_or(value, |m| m.min(value)));
            self.max = Some(self.max.map_or(value, |m| m.max(value)));
        }

        fn show_raw(&self) -> String {
            match (self.min, self.max) {
                (Some(lo), Some(hi)) => format!("{lo}..{hi}"),
                _ => "n/a".to_string(),
            }
        }
    }

    /// Everything the run records. `absorb` is the only place a framer item becomes a number.
    #[derive(Default)]
    struct Tally {
        bytes: u64,
        data_reads: u64,
        empty_reads: u64,
        read_timeouts: u64,
        read_errors: u64,
        frames: u64,
        checksum_errors: u64,
        length_errors: u64,
        sync_errors: u64,
        debug_frames: u64,
        debug_dropped: u64,
        debug_line_violations: u64,
        st_lines: u64,
        st_parse_failures: u64,
        owners: BTreeMap<u8, u64>,
        applied: BTreeMap<(u8, u8, u8), u64>,
        outside_domain_frames: u64,
        undefined_owner_frames: u64,
        unknown_status_frames: u64,
        water_in: RangeI16,
        water_out: RangeI16,
        ambient: RangeI16,
        current_ma: RangeI16,
        rpm_pump_a: RangeU16,
        rpm_pump_b: RangeU16,
        rpm_fan: RangeU16,
        flow_lpm: RangeU16,
        last: Option<TelemetryPacket>,
        last_state: Option<StateLine>,
        debug_samples: Vec<String>,
    }

    impl Tally {
        fn absorb(&mut self, item: FramerItem) {
            match item {
                FramerItem::Telemetry(Ok(packet)) => {
                    self.frames += 1;
                    *self.owners.entry(packet.owner).or_insert(0) += 1;
                    let key = (
                        packet.applied_pump_a_duty,
                        packet.applied_pump_b_duty,
                        packet.applied_fan_duty,
                    );
                    *self.applied.entry(key).or_insert(0) += 1;
                    if !packet.applied_duties_in_domain() {
                        self.outside_domain_frames += 1;
                    }
                    if !packet.is_known_owner() {
                        self.undefined_owner_frames += 1;
                    }
                    if packet.is_unknown_status_generation() {
                        self.unknown_status_frames += 1;
                    }
                    self.water_in.push(packet.t_water_in);
                    self.water_out.push(packet.t_water_out);
                    self.ambient.push(packet.t_ambient);
                    self.current_ma.push(packet.current_ma);
                    self.rpm_pump_a.push(packet.rpm_pump_a);
                    self.rpm_pump_b.push(packet.rpm_pump_b);
                    self.rpm_fan.push(packet.rpm_fan);
                    self.flow_lpm.push(packet.flow_lpm);
                    self.last = Some(packet);
                }
                FramerItem::Telemetry(Err(error)) => match error {
                    ProtocolError::ChecksumMismatch { .. } => self.checksum_errors += 1,
                    ProtocolError::IncompleteFrame => self.length_errors += 1,
                    ProtocolError::BadSync(..) => self.sync_errors += 1,
                },
                FramerItem::Debug(frame) => {
                    self.debug_frames += 1;
                    if !frame.is_single_line() {
                        self.debug_line_violations += 1;
                    }
                    let line = frame.text().trim_end_matches(['\n', '\r']).to_string();
                    if line.starts_with("st ") {
                        self.st_lines += 1;
                        match parse_state_line(&line) {
                            Some(state) => self.last_state = Some(state),
                            None => self.st_parse_failures += 1,
                        }
                    }
                    if self.debug_samples.len() < 4 {
                        self.debug_samples.push(line);
                    }
                }
                FramerItem::Dropped => self.debug_dropped += 1,
            }
        }
    }

    pub fn run() {
        let mut via_core = false;
        let mut positional = Vec::new();
        for arg in std::env::args().skip(1) {
            if arg == "--via-core" {
                via_core = true;
            } else {
                positional.push(arg);
            }
        }
        let port_name = positional
            .first()
            .cloned()
            .unwrap_or_else(|| DEFAULT_PORT.to_string());
        let window_s = positional
            .get(1)
            .and_then(|raw| raw.parse::<f64>().ok())
            .filter(|value| *value > 0.0)
            .unwrap_or(DEFAULT_WINDOW_S);

        if via_core {
            run_via_core(&port_name, window_s);
            return;
        }

        println!("read-only bench probe (bypass-core uplink decoder)");
        println!(
            "  port={port_name} baud={BAUD} framing=8N1 flow=none read_timeout={READ_TIMEOUT_MS}ms \
             window={window_s:.1}s"
        );
        println!(
            "  frame_len={TELEM_FRAME_LEN}B checksum_index={TELEM_CHECKSUM_INDEX} \
             sync={TELEM_SYNC0:02X}{TELEM_SYNC1:02X} (bypass_core constants, not re-typed here)"
        );

        let builder = serialport::new(&port_name, BAUD)
            .data_bits(DataBits::Eight)
            .parity(Parity::None)
            .stop_bits(StopBits::One)
            .flow_control(FlowControl::None)
            .timeout(Duration::from_millis(READ_TIMEOUT_MS));

        let mut port = match builder.open_native() {
            Ok(port) => port,
            Err(error) => {
                eprintln!("cannot open {port_name}: {error}");
                eprintln!(
                    "stopping: single attempt, no retry and no forced share change (the port may \
                     be in use, absent, or denied)"
                );
                std::process::exit(2);
            }
        };
        println!("  opened {port_name}");

        match line_control::enable_dtr(&port) {
            Ok(()) => println!(
                "  DTR enabled via SetCommState (fDtrControl=DTR_CONTROL_ENABLE); modem-control \
                 line only, the board's telemetry gate is DTR"
            ),
            Err(error) => {
                eprintln!("cannot enable DTR on {port_name}: {error}");
                eprintln!("stopping: without DTR the board emits nothing, so a run would be a false empty");
                std::process::exit(2);
            }
        }

        let mut tally = Tally::default();
        let mut framer = TelemetryFramer::new();
        let mut buf = [0u8; 256];
        let mut raw_tail: Vec<u8> = Vec::with_capacity(RAW_TAIL);
        let started = Instant::now();
        let window = Duration::from_secs_f64(window_s);

        while started.elapsed() < window {
            match port.read(&mut buf) {
                Ok(0) => {
                    tally.empty_reads += 1;
                    std::thread::sleep(Duration::from_millis(2));
                }
                Ok(n) => {
                    tally.data_reads += 1;
                    tally.bytes += n as u64;
                    raw_tail.extend_from_slice(&buf[..n]);
                    if raw_tail.len() > RAW_TAIL {
                        let cut = raw_tail.len() - RAW_TAIL;
                        raw_tail.drain(..cut);
                    }
                    framer.push(&buf[..n]);
                    while let Some(item) = framer.next_item() {
                        tally.absorb(item);
                    }
                }
                Err(ref error) if error.kind() == std::io::ErrorKind::TimedOut => {
                    tally.read_timeouts += 1;
                }
                Err(ref error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => {
                    tally.read_errors += 1;
                    eprintln!("read error, window ends early: {error}");
                    break;
                }
            }
        }
        let elapsed = started.elapsed();

        report(&tally, &raw_tail, elapsed);

        std::process::exit(if tally.frames == 0 { 3 } else { 0 });
    }

    /// The shipping path: `SerialTransceiver::open` (the library's own DTR step) plus
    /// snapshot polling. No write API is reachable from here - the transceiver is only read and
    /// then shut down, and the report fails if any TX counter or wire unit is non-zero.
    fn run_via_core(port_name: &str, window_s: f64) {
        println!("read-only bench probe --via-core (shipping SerialTransceiver::open)");
        println!(
            "  port={port_name} baud={BAUD} framing=8N1 flow=none read_timeout={READ_TIMEOUT_MS}ms \
             window={window_s:.1}s"
        );
        println!(
            "  frame_len={TELEM_FRAME_LEN}B checksum_index={TELEM_CHECKSUM_INDEX} \
             sync={TELEM_SYNC0:02X}{TELEM_SYNC1:02X} (bypass_core constants, not re-typed here)"
        );

        let mut link = match SerialTransceiver::open(port_name, BAUD) {
            Ok(link) => link,
            Err(error) => {
                eprintln!("SerialTransceiver::open({port_name}, {BAUD}) failed: {error}");
                eprintln!(
                    "stopping: single attempt, no retry (the port may be in use, absent, or denied)"
                );
                std::process::exit(2);
            }
        };
        println!("  opened {port_name} through SerialTransceiver::open (library sets DTR/RTS)");

        let started = Instant::now();
        let window = Duration::from_secs_f64(window_s);
        let mut owners: BTreeMap<u8, u64> = BTreeMap::new();
        let mut applied: BTreeMap<(u8, u8, u8), u64> = BTreeMap::new();
        let mut polls = 0u64;
        let mut observed_frames = 0u64;
        let mut first_frame_at: Option<Duration> = None;
        let mut last: Option<TelemetryPacket> = None;

        while started.elapsed() < window {
            polls += 1;
            if let Some(snapshot) = link.get_telemetry() {
                first_frame_at.get_or_insert_with(|| started.elapsed());
                if snapshot.frame_index > observed_frames {
                    let delta = snapshot.frame_index - observed_frames;
                    *owners.entry(snapshot.packet.owner).or_insert(0) += delta;
                    let key = (
                        snapshot.packet.applied_pump_a_duty,
                        snapshot.packet.applied_pump_b_duty,
                        snapshot.packet.applied_fan_duty,
                    );
                    *applied.entry(key).or_insert(0) += delta;
                    observed_frames = snapshot.frame_index;
                }
                last = Some(snapshot.packet);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let elapsed = started.elapsed();
        link.shutdown();

        report_via_core(
            &link,
            elapsed,
            polls,
            observed_frames,
            first_frame_at,
            &owners,
            &applied,
            last,
        );

        std::process::exit(if observed_frames == 0 { 3 } else { 0 });
    }

    #[allow(clippy::too_many_arguments)]
    fn report_via_core(
        link: &SerialTransceiver,
        elapsed: Duration,
        polls: u64,
        observed_frames: u64,
        first_frame_at: Option<Duration>,
        owners: &BTreeMap<u8, u64>,
        applied: &BTreeMap<(u8, u8, u8), u64>,
        last: Option<TelemetryPacket>,
    ) {
        let seconds = elapsed.as_secs_f64();
        let stats = link.stats();
        let tail = link.wire_tail(WIRE_RING_CAPACITY);
        let tx_units = tail.entries.iter().filter(|entry| entry.tx).count();
        let mut raw: Vec<u8> = Vec::new();
        for entry in tail.entries.iter().filter(|entry| !entry.tx) {
            raw.extend_from_slice(&entry.bytes);
        }
        if raw.len() > RAW_TAIL {
            let cut = raw.len() - RAW_TAIL;
            raw.drain(..cut);
        }

        let debug_lines = link.drain_debug(200);
        let st_lines = debug_lines
            .iter()
            .filter(|line| line.starts_with("st "))
            .count();
        let st_parse_failures = debug_lines
            .iter()
            .filter(|line| line.starts_with("st ") && parse_state_line(line).is_none())
            .count();

        println!();
        println!("--- {seconds:.2} s window (shipping path, snapshot polled every 1 ms) ---");
        println!(
            "first frame: {}",
            match first_frame_at {
                Some(at) => format!("{:.0} ms after open", at.as_secs_f64() * 1000.0),
                None => "none".to_string(),
            }
        );
        println!(
            "rx frames: {} ({:.1} Hz)   checksum errors: {}   rx bytes: {}",
            stats.rx_frames,
            stats.rx_frames as f64 / seconds,
            stats.rx_checksum_errors,
            stats.rx_bytes
        );
        println!(
            "snapshot polls: {polls}   frames counted through frame_index deltas: {observed_frames}"
        );
        println!(
            "debug frames: {} (framer-dropped: {}, line-invariant violations: {})",
            stats.rx_debug_frames, stats.rx_debug_dropped, stats.rx_debug_line_violations
        );
        println!(
            "debug lines drained at end: {} (st lines: {}, st parse failures: {})",
            debug_lines.len(),
            st_lines,
            st_parse_failures
        );
        println!(
            "owner byte (19): {}",
            owners
                .iter()
                .map(|(byte, count)| format!("{byte}({}) x{count}", owner_token(*byte)))
                .collect::<Vec<_>>()
                .join(", ")
        );
        println!(
            "applied pa/pb/fn (bytes 20/21/22): {}",
            applied
                .iter()
                .map(|((pa, pb, fan), count)| format!("{pa}/{pb}/{fan} x{count}"))
                .collect::<Vec<_>>()
                .join(", ")
        );

        match last {
            Some(packet) => println!(
                "last frame: owner={} ({})  applied={}/{}/{}  status=0x{:02X}  \
                 water_in={:.1} °C  water_out={:.1} °C  ambient={:.1} °C  \
                 rpm_a={}  rpm_b={}  rpm_fan={}  flow={:.2} L/min  current={} mA",
                packet.owner,
                packet.owner_name(),
                packet.applied_pump_a_duty,
                packet.applied_pump_b_duty,
                packet.applied_fan_duty,
                packet.status_flags,
                packet.water_in_c(),
                packet.water_out_c(),
                packet.ambient_c(),
                packet.rpm_pump_a,
                packet.rpm_pump_b,
                packet.rpm_fan,
                packet.flow_rate_lpm(),
                packet.current_ma
            ),
            None => println!("last frame: none"),
        }

        print_wire_check(&raw, &format!("last {RAW_TAIL} B at most, wire_tail rx units"));
        println!(
            "host->board: none (tx_frames={}, tx_bytes={}, tx wire units={tx_units})",
            stats.tx_frames, stats.tx_bytes
        );

        let mut warnings: Vec<String> = Vec::new();
        if observed_frames == 0 {
            warnings.push("no 24 B frame decoded".to_string());
        }
        if observed_frames != stats.rx_frames {
            warnings.push(format!(
                "snapshot polling counted {observed_frames} of {} frames",
                stats.rx_frames
            ));
        }
        if stats.rx_checksum_errors > 0 {
            warnings.push(format!("{} checksum errors", stats.rx_checksum_errors));
        }
        if stats.rx_debug_line_violations > 0 {
            warnings.push(format!(
                "{} debug-line invariant violations",
                stats.rx_debug_line_violations
            ));
        }
        if st_parse_failures > 0 {
            warnings.push(format!("{st_parse_failures} unparseable st lines"));
        }
        if stats.tx_frames > 0 || stats.tx_bytes > 0 || tx_units > 0 {
            warnings.push("probe wrote to the port (TX counters/wire units non-zero)".to_string());
        }

        if warnings.is_empty() {
            println!("verdict: OK");
        } else {
            println!("verdict: WARN - {}", warnings.join("; "));
        }
        for line in debug_lines.iter().take(4) {
            println!("debug sample: {line}");
        }
    }

    fn report(tally: &Tally, raw_tail: &[u8], elapsed: Duration) {
        let seconds = elapsed.as_secs_f64();
        println!();
        println!("--- {seconds:.2} s window ---");
        println!(
            "bytes in: {} in {} reads ({} empty reads, {} read timeouts, {} read errors)",
            tally.bytes,
            tally.data_reads,
            tally.empty_reads,
            tally.read_timeouts,
            tally.read_errors
        );
        println!(
            "24 B frames: {} ({:.1} Hz)   checksum errors: {}   frame-length errors: {}   \
             sync errors: {}",
            tally.frames,
            tally.frames as f64 / seconds,
            tally.checksum_errors,
            tally.length_errors,
            tally.sync_errors
        );
        println!(
            "debug frames: {} (dropped by the framer: {}, line-invariant violations: {})",
            tally.debug_frames, tally.debug_dropped, tally.debug_line_violations
        );
        println!(
            "st lines: {} (parse failures: {})",
            tally.st_lines, tally.st_parse_failures
        );
        println!(
            "owner byte (19): {}",
            tally
                .owners
                .iter()
                .map(|(byte, count)| format!("{byte}({}) x{count}", owner_token(*byte)))
                .collect::<Vec<_>>()
                .join(", ")
        );
        println!(
            "applied pa/pb/fn (bytes 20/21/22): {}",
            tally
                .applied
                .iter()
                .map(|((pa, pb, fan), count)| format!("{pa}/{pb}/{fan} x{count}"))
                .collect::<Vec<_>>()
                .join(", ")
        );

        match tally.last {
            Some(packet) => {
                println!(
                    "last frame: t_water_in={:.1} °C  t_water_out={:.1} °C  t_ambient={:.1} °C",
                    packet.water_in_c(),
                    packet.water_out_c(),
                    packet.ambient_c()
                );
                println!(
                    "            rpm_pump_a={}  rpm_pump_b={}  rpm_fan={}  flow={:.2} L/min  \
                     current={} mA",
                    packet.rpm_pump_a,
                    packet.rpm_pump_b,
                    packet.rpm_fan,
                    packet.flow_rate_lpm(),
                    packet.current_ma
                );
                println!(
                    "            status_flags=0x{:02X} (aht_ok={} ina_ok={} adc_ok={} sw_a={} \
                     sw_b={} sw_fan={} oc_latched={}) unknown=0x{:02X}",
                    packet.status_flags,
                    packet.is_aht_ok(),
                    packet.is_ina_ok(),
                    packet.is_adc_ok(),
                    packet.switch_echo_a(),
                    packet.switch_echo_b(),
                    packet.switch_echo_fan(),
                    packet.is_oc_latched(),
                    packet.unknown_status_bits()
                );
                println!(
                    "            owner={} ({})  applied={}/{}/{}",
                    packet.owner,
                    packet.owner_name(),
                    packet.applied_pump_a_duty,
                    packet.applied_pump_b_duty,
                    packet.applied_fan_duty
                );
                for note in [
                    packet.undefined_owner_note(),
                    packet.unknown_status_note(),
                ]
                .into_iter()
                .flatten()
                {
                    println!("            note: {note}");
                }
                for issue in packet.applied_duties_outside_domain() {
                    println!("            domain note: {issue}");
                }
            }
            None => println!("last frame: none"),
        }

        println!(
            "ranges: water_in={}  water_out={}  ambient={}  current={} mA",
            tally.water_in.show("°C", 10.0),
            tally.water_out.show("°C", 10.0),
            tally.ambient.show("°C", 10.0),
            tally.current_ma.show_raw()
        );
        println!(
            "        rpm_a={}  rpm_b={}  rpm_fan={}  flow={} (0.01 L/min)",
            tally.rpm_pump_a.show_raw(),
            tally.rpm_pump_b.show_raw(),
            tally.rpm_fan.show_raw(),
            tally.flow_lpm.show_raw()
        );

        match &tally.last_state {
            Some(state) => println!(
                "last st line: own={} ocp={} arm={} pa={} pb={} fn={} sw={} cur={}",
                state.owner,
                state.ocp,
                state.arm,
                state.pa,
                state.pb,
                state.fn_duty,
                state.sw,
                state.cur
            ),
            None => println!("last st line: none parsed"),
        }
        for line in &tally.debug_samples {
            println!("debug sample: {line}");
        }

        print_wire_check(raw_tail, &format!("last {RAW_TAIL} B at most, retained raw"));

        let mut warnings: Vec<String> = Vec::new();
        if tally.frames == 0 {
            warnings.push("no 24 B frame decoded".to_string());
        }
        if tally.checksum_errors > 0 {
            warnings.push(format!("{} checksum errors", tally.checksum_errors));
        }
        if tally.length_errors > 0 {
            warnings.push(format!("{} frame-length errors", tally.length_errors));
        }
        if tally.sync_errors > 0 {
            warnings.push(format!("{} sync errors", tally.sync_errors));
        }
        if tally.undefined_owner_frames > 0 {
            warnings.push(format!(
                "{} frames with an undefined owner byte",
                tally.undefined_owner_frames
            ));
        }
        if tally.unknown_status_frames > 0 {
            warnings.push(format!(
                "{} frames with an unknown status bit (bit6)",
                tally.unknown_status_frames
            ));
        }
        if tally.outside_domain_frames > 0 {
            warnings.push(format!(
                "{} frames with an applied duty above 100",
                tally.outside_domain_frames
            ));
        }
        if tally.debug_line_violations > 0 {
            warnings.push(format!(
                "{} debug-line invariant violations",
                tally.debug_line_violations
            ));
        }
        if tally.st_parse_failures > 0 {
            warnings.push(format!(
                "{} unparseable st lines",
                tally.st_parse_failures
            ));
        }

        println!("host->board: none (this example has no outbound data path)");
        if warnings.is_empty() {
            println!("verdict: OK");
        } else {
            println!("verdict: WARN - {}", warnings.join("; "));
        }
    }

    fn print_wire_check(raw: &[u8], source: &str) {
        println!("wire check ({source}):");
        match last_whole_frame(raw) {
            Some(frame) => {
                let span = frame[..TELEM_CHECKSUM_INDEX]
                    .iter()
                    .fold(0u8, |acc, &byte| acc ^ byte);
                println!("  frame: {}", hex(&frame));
                println!(
                    "  byte19(owner)={:02X} byte20(pa)={:02X} byte21(pb)={:02X} byte22(fn)={:02X} \
                     byte23(chksum)={:02X} xor(0..={})={:02X} [match]",
                    frame[19],
                    frame[20],
                    frame[21],
                    frame[22],
                    frame[TELEM_CHECKSUM_INDEX],
                    TELEM_CHECKSUM_INDEX - 1,
                    span
                );
            }
            None => println!("  no whole {TELEM_FRAME_LEN} B window with a matching XOR in the tail"),
        }
    }

    fn owner_token(byte: u8) -> &'static str {
        match byte {
            0 => "idle",
            1 => "host",
            2 => "failsafe",
            _ => "undefined",
        }
    }

    /// The newest whole 24 B window in the retained raw stream whose XOR over the payload
    /// matches its last byte. Scanned from the newest end backwards, so a partly received frame
    /// at the tail cannot hide the last complete one before it.
    fn last_whole_frame(raw: &[u8]) -> Option<[u8; TELEM_FRAME_LEN]> {
        if raw.len() < TELEM_FRAME_LEN {
            return None;
        }
        let mut start = raw.len() - TELEM_FRAME_LEN;
        loop {
            let window = &raw[start..start + TELEM_FRAME_LEN];
            if window[0] == TELEM_SYNC0 && window[1] == TELEM_SYNC1 {
                let expected = window[..TELEM_CHECKSUM_INDEX]
                    .iter()
                    .fold(0u8, |acc, &byte| acc ^ byte);
                if window[TELEM_CHECKSUM_INDEX] == expected {
                    let mut frame = [0u8; TELEM_FRAME_LEN];
                    frame.copy_from_slice(window);
                    return Some(frame);
                }
            }
            if start == 0 {
                return None;
            }
            start -= 1;
        }
    }

    fn hex(bytes: &[u8]) -> String {
        bytes
            .iter()
            .map(|byte| format!("{byte:02X}"))
            .collect::<Vec<_>>()
            .join(" ")
    }
}
