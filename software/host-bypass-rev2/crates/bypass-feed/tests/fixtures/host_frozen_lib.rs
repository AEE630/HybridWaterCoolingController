#![allow(non_upper_case_globals)]

//! Temporary, centrally managed values used by the host crates.
//!
//! This crate deliberately has no dependencies or I/O.  The values are kept in
//! one place so a calibration review can update them without changing protocol
//! or control logic.  Set `temp_calibration` to false when the host must refuse
//! to use values that have not been revalidated.

pub const temp_calibration: bool = true;
pub const TEMP_CALIBRATION: bool = temp_calibration;

// CTRL_CMD and CAN identifier values.
pub const CTRL_PRIORITY: u8 = 0x10;
pub const CTRL_SOURCE_PC: u8 = 3;
pub const CTRL_DEST_RP2040: u8 = 1;
pub const CTRL_MSG_TYPE: u8 = 0x01;
pub const CTRL_PAYLOAD_LEN: usize = 8;
pub const SEQ_MIN: u8 = 1;
pub const SEQ_MAX: u8 = 127;

// CRC-8 parameters for bytes 0 through 6 of CTRL_CMD.
pub const CRC8_POLY: u8 = 0x07;
pub const CRC8_INIT: u8 = 0x00;
pub const CRC8_REFLECT_INPUT: bool = false;
pub const CRC8_REFLECT_OUTPUT: bool = false;
pub const CRC8_XOR_OUT: u8 = 0x00;

// Control-loop defaults.
pub const KP_DEFAULT: f64 = 2.0;
pub const KI_DEFAULT_PER_SECOND: f64 = 0.05;
pub const KD_DEFAULT: f64 = 0.0;
pub const APPROACH_TARGET_DEFAULT_C: f64 = 8.0;
pub const DELTA_RAD_TARGET_DEFAULT_C: f64 = 3.0;
pub const FAN_MEASUREMENT_TAU_S: f64 = 2.0;
pub const PUMP_MEASUREMENT_TAU_S: f64 = 8.0;
pub const FEED_FORWARD_MAX_POWER_W: f64 = 700.0;
pub const FAN_FEED_FORWARD_SHARE: f64 = 0.40;
pub const PUMP_FEED_FORWARD_SHARE: f64 = 0.15;
pub const FEED_FORWARD_TAU_S: f64 = 2.0;
pub const FEED_FORWARD_ALPHA_100MS: f64 = 0.05;
pub const FAN_DEADBAND_C: f64 = 0.3;
pub const PUMP_DEADBAND_C: f64 = 0.5;
/// **Device-side floor only** — the pump never runs below this.  The PC must
/// neither clamp against it nor display it: 03 §5.5 (the pump_min pitfall) and
/// §8 safety red line 5 forbid showing the number, and §9 lists local clamping
/// as a negative case.  It lives here so the *semantics* of the floor are
/// available to explanations, not so any crate can re-apply it to a command.
pub const PUMP_MIN_DEVICE_PERCENT: f64 = 30.0;
// Short aliases used by the control crate.
pub const DEADZONE_FAN_C: f64 = FAN_DEADBAND_C;
pub const DEADZONE_PUMP_C: f64 = PUMP_DEADBAND_C;
pub const MAX_POWER_W: f64 = FEED_FORWARD_MAX_POWER_W;
pub const FAN_FF_GAIN: f64 = FAN_FEED_FORWARD_SHARE;
pub const PUMP_FF_GAIN: f64 = PUMP_FEED_FORWARD_SHARE;
pub const FF_FILTER_ALPHA: f64 = FEED_FORWARD_ALPHA_100MS;

// Temperature and timing defaults.
pub const T_NOTICE_C: f64 = 50.0;
pub const T_WARN_C: f64 = 55.0;
pub const T_DERATE_C: f64 = 60.0;
pub const T_TRIP_C: f64 = 70.0;
pub const CONTROL_PERIOD_MS: u64 = 100;
pub const CONTROL_HZ: u32 = 10;
pub const HEARTBEAT_PERIOD_MS: u64 = 1000;
pub const COMMAND_WATCHDOG_MS: u64 = 500;
pub const MANUAL_EXIT_TIMEOUT_S: Option<u64> = Some(30);
pub const MANUAL_NOTIFY_MIN: u64 = 5;
pub const MANUAL_ALERT_MIN: u64 = 30;
pub const MANUAL_REPEAT_MIN: u64 = 5;

// BLE and fallback transport values.
pub const GATT_SERVICE_UUID: &str = "0000FFE0-0000-1000-8000-00805F9B34FB";
pub const GATT_WRITE_UUID: &str = "0000FFE1-0000-1000-8000-00805F9B34FB";
pub const GATT_NOTIFY_UUID: &str = "0000FFE2-0000-1000-8000-00805F9B34FB";
pub const BLE_MTU_MIN: u16 = 247;
pub const BLE_HEARTBEAT_NODE_ID: u8 = CTRL_SOURCE_PC;
pub const SERIAL_BAUD: u32 = 115_200;
pub const SERIAL_DATA_BITS: u8 = 8;
pub const SERIAL_STOP_BITS: u8 = 1;
pub const SERIAL_SLIP_END: u8 = 0x7e;
pub const SERIAL_SLIP_ESC: u8 = 0x7d;
pub const SERIAL_SLIP_ESC_XOR: u8 = 0x20;

// LHM HTTP path and capability bits.
pub const LHM_HTTP_URL: &str = "http://127.0.0.1:8085/data.json";
pub const LHM_POLL_HZ: u32 = 5;
pub const LHM_HTTP_TIMEOUT_MS: u64 = 300;
/// LD-23.6 R-3: the budget of the **diagnostic probe only** — one TCP connect to
/// the configured endpoint (and the probe's own `GET`), never a control-path
/// refresh.  Source: this host answers a loopback connect to a closed port only
/// after **2031–2055 ms** (13 trials, `host-lhm/tests` + S1 evidence), so T10's
/// 300 ms production budget legitimately reads "未判定" there; 2 500 ms leaves
/// headroom above that measured refusal latency, so `host_lhm::probe()`'s
/// `port_listening` can become a determined `Some(false)` (LHM not running).
///
/// **Red line**: this value must not be used where `LHM_HTTP_TIMEOUT_MS` governs.
/// `LhmSource::update` (the 5 Hz refresh on the control path) stays at 300 ms.
pub const LHM_PROBE_TIMEOUT_MS: u64 = 2_500;

/// LD-23.6 R-3, enforced at **compile time**: the diagnostic probe's budget must
/// stay longer than the control path's.  If it did not, a refused connect could
/// never be determined and the ruling's whole point (`port_listening = Some(false)`
/// when LHM is not running) would be gone — so no test has to carry this rule.
const _: () = assert!(
    LHM_PROBE_TIMEOUT_MS > LHM_HTTP_TIMEOUT_MS,
    "the LHM probe budget must be longer than the control-path budget (LD-23.6 R-3)"
);
pub const LHM_CAP_CPU_POWER_OK: u32 = 1 << 0;
pub const LHM_CAP_GPU_POWER_OK: u32 = 1 << 1;
pub const LHM_CAP_CPU_TEMP_OK: u32 = 1 << 2;
pub const LHM_CAP_GPU_TEMP_OK: u32 = 1 << 3;
pub const LHM_CAP_DRIVER_PRESENT: u32 = 1 << 4;
pub const LHM_CAP_ADMIN_OK: u32 = 1 << 5;
pub const LHM_CAP_SENSOR_ENUM_ANY: u32 = 1 << 6;
pub const LHM_CAP_WMI_STRIPPED: u32 = 1 << 7;
pub const LHM_CAP_PATH_IS_AOT: u32 = 1 << 8;

// UI freshness thresholds and calibration table shape.
pub const REPORT_FRESH_YELLOW_MS: u64 = 600;
pub const REPORT_FRESH_RED_MS: u64 = 1500;
pub const CALIBRATION_CHANNELS: usize = 4;
pub const CALIBRATION_POINTS_PER_CHANNEL: usize = 11;

// ---------------------------------------------------------------------------
// Values pinned by 开发文档/03-PC上位机端开发文档.md §11.1 (T01..T28) that were
// still missing here.  Keep every temporary value in this crate only.
// ---------------------------------------------------------------------------

/// T08: each feed-forward branch is hard-capped at 50 % of duty.
/// (host-control consumes this as `FEED_FORWARD_BRANCH_MAX`.)
pub const FEED_FORWARD_BRANCH_MAX: f64 = 0.50;

/// §5.2 / §6.1: with `max(t_ch0, t_ch1) >= T_WARN_C` and a radiator delta below
/// this margin the pump branch must not decelerate.  The value is the 1 °C noise
/// floor of `[D03 §3.2]`, not a setpoint; T06 refers to it when re-calibrating.
pub const PUMP_NO_DECELERATION_MARGIN_C: f64 = 1.0;

/// T10: three consecutive LHM failures map to `LhmError::Transport`.
/// (host-lhm consumes this as `LHM_FAILURE_THRESHOLD`; type is u32 for the
/// consecutive-failure counter.)
pub const LHM_FAILURE_THRESHOLD: u32 = 3;

/// T10: capability bits 9..31 must stay zero.
pub const LHM_CAP_FORBIDDEN_MASK: u32 = !0b1_1111_1111u32;

/// T14: uplink Notify PDU is 11 B: [can_type, can_id_seq, 0x00, payload 8 B].
pub const NOTIFY_PDU_LEN: usize = 11;
/// T14: ACK is 3 B: [0x00, acked_seq & 0x7F, 0x01].
pub const ACK_PDU_LEN: usize = 3;
/// T24: heartbeat payload is 4 B: [node_id, counter24 little-endian].
pub const HEARTBEAT_PAYLOAD_LEN: usize = 4;
pub const HEARTBEAT_COUNTER_BITS: u32 = 24;

/// T17: the un-acked warning may only run after the first ACK of the session.
pub const ACK_MISS_LIMIT: u8 = 10;
/// T17: reconnect backoff 0.5 s → 1 s → 2 s → 4 s → 8 s → 10 s, then hold.
pub const RECONNECT_BACKOFF_MS: [u64; 6] = [500, 1_000, 2_000, 4_000, 8_000, 10_000];
pub const RECONNECT_BACKOFF_MAX_MS: u64 = 10_000;

/// T14: advertised device name used when scanning for the peripheral.
pub const BLE_DEVICE_NAME: &str = "HWCC-ESP32";

// --- BLE scan/connect budgets and the serial frame ceiling -------------------
//
// Requested by `host-ble` (scratch/plan/requests-host-ble.md R4/R5) and ruled in
// LD-17.1.  **Provenance differs from the constants above**: T14 (`03:976`) pins
// the advertisement (`0xFFE0` + `HWCC-ESP32`) and T22 (`03:984`) pins the SLIP
// framing, but **neither pins any of these four numbers**.  They are Lead-ruled
// engineering defaults, marked as such on purpose so nobody later mistakes them
// for document-pinned values.

/// How long to look for the advertised peripheral before giving up with
/// `NoDevice` [ms] — Lead default (LD-17.1), long enough to outlast a full
/// advertising cycle.
pub const BLE_SCAN_WINDOW_MS: u64 = 5_000;
/// Upper bound for one connect + service discovery + subscribe [ms] — Lead
/// default (LD-17.1).
pub const BLE_CONNECT_TIMEOUT_MS: u64 = 10_000;
/// Polling period while waiting for the peripheral to appear [ms] — Lead default
/// (LD-17.1).
pub const BLE_SCAN_POLL_MS: u64 = 250;
/// Largest SLIP-framed record the serial fallback accepts [B].  *Derived*, not
/// pinned: T22 reuses the 11 B PDU and gives no buffer size, while T21
/// (`03:983`) bounds a parameter frame at `total_len = 177 ≤ 255` and
/// `total_len` is a single byte — so 255 is the protocol ceiling (LD-17.1).
pub const SERIAL_SLIP_MAX_FRAME_BYTES: usize = 255;

/// §7.1: read a reported `ctrl_owner = 2` for a full second before acting.
pub const OWNER2_OBSERVE_MS: u64 = 1_000;
/// 开发指导 §11 / D9: local reconciliation window for target vs `duty_actual`.
pub const TARGET_ACTUAL_MISMATCH_MS: u64 = 2_000;
/// D9 local reconciliation tolerance, in duty percentage points.
///
/// Lead ruling (§11.3 R-class: to be re-confirmed on hardware).  The window and
/// the "not a communication fault" framing come from D9/§9; the tolerance itself
/// is not pinned by the document.  15 pp sits below a real takeover divergence
/// and above the pump floor the device may apply on its own (the PC must neither
/// clamp to nor display `pump_min`, §8 red line 5 / §9), so a legitimate
/// `pump_min` offset does not by itself raise the notice.
pub const DUTY_RECONCILE_TOLERANCE_PCT: f64 = 15.0;

/// T21: local calibration table covers 0..100 °C in 11 steps of 10 °C.
pub const CALIBRATION_MIN_C: f64 = 0.0;
pub const CALIBRATION_MAX_C: f64 = 100.0;

/// T19: the main monitor shows nine fixed items on two charts.
pub const MONITOR_ITEM_COUNT: usize = 9;
pub const MONITOR_CHART_COUNT: usize = 2;

// ---------------------------------------------------------------------------
// Fixed-point scales and the 29-bit identifier layout.
//
// Requested by `host-codec` (scratch/plan/requests-host-codec.md R1) and ruled by
// the Lead in scratch/plan/lead-decisions.md LD-13: every one of these values is
// pinned by the document, so it belongs here rather than in a business crate.
// ---------------------------------------------------------------------------

/// 附录 A (`:1076`) / `[D02 §4.1]`: `pump_target` and `fan_target` are fixed point
/// at 0.01 %/LSB, so 100.00 % — full scale — is `10_000` (wire bytes `0x10 0x27`).
pub const DUTY_FIXED_MAX: u16 = 10_000;
/// Divisor of the 0.01 %/LSB duty scale: `DUTY_FIXED_MAX / DUTY_FIXED_SCALE == 100 %`.
pub const DUTY_FIXED_SCALE: f64 = 100.0;
/// Divisor of the ×100 fixed-point uplink fields (temperatures, flows):
/// `[D02 §6.1]`, `[D02 §6.3]`, `[D02 §6.7]`, byte order pinned by T04.
pub const REPORT_FIXED_SCALE: f64 = 100.0;
/// T21 / `[D02 §3]`: `PARAM_ACK` payload is 4 B — `[status, total, pid_sel, version]`.
pub const PARAM_ACK_PAYLOAD_LEN: usize = 4;
/// T02: BLE downlink envelope `[type_code, seq, 0x00] + 8 B payload` = 11 B.
pub const CTRL_CMD_ENVELOPE_LEN: usize = 11;
/// `[D02 §6.4]`: `STATUS_WORD` byte 7 counts 20 ms units.  **Do not display it** —
/// T26/D11: the device packs a constant `25u` there today, so the value carries
/// no information and the UI shows report freshness instead.
pub const WDT_MARGIN_UNIT_MS: u16 = 20;

// 29-bit extended identifier bit layout (`[D02 §2]`): priority 28..21,
// source 20..18, destination 17..15, type 14..7, sequence 6..0.
pub const ID_PRIORITY_SHIFT: u32 = 21;
pub const ID_SOURCE_SHIFT: u32 = 18;
pub const ID_DST_SHIFT: u32 = 15;
pub const ID_TYPE_SHIFT: u32 = 7;
/// Source and destination are 3-bit node numbers.
pub const ID_NODE_MASK: u32 = 0x07;
/// The sequence occupies the low 7 bits; `0` stays reserved (T01).
pub const ID_SEQ_MASK: u32 = 0x7F;

// ---------------------------------------------------------------------------
// Device-side limiting / soft-start / stagger constants.
//
// Requested by `host-ui` (scratch/plan/requests-host-ui.md) and ruled by the Lead
// in scratch/plan/lead-decisions.md LD-15.  Every value is read off the device
// firmware (`Firmware.rp2040/include/hwcc/config.h`, line numbers below) and each
// slew figure is a 0.01 %/s fixed-point constant there, hence `/ 100` here.
//
// The PC **does not** control any of this: 03 `:138` keeps slew out of
// `host-control`, and 03 `:54` puts the `clamp → slew → soft_start → interlock`
// pipeline on the device.  These constants exist so the control-parameter screen
// can *display* them (03 `:579` requires 爬升率 and 双泵错峰参数 on that screen)
// without any business crate inventing a literal (03 §2.5 / §9).
// ---------------------------------------------------------------------------

/// Pump A ramp-up limit [%/s] — `config.h:219` `HWCC_SLEW_PUMP_A_UP 4000u`.
pub const SLEW_RATE_PUMP_A_UP_PERCENT_PER_S: f64 = 40.0;
/// Pump B ramp-up limit [%/s] — `config.h:222` `HWCC_SLEW_PUMP_B_UP 2000u`.
/// Must stay strictly below pump A; the device asserts this at compile time
/// (`config.h:413` `_Static_assert`), and `tests::pump_b_ramps_up_slower_than_a`
/// mirrors the assertion here.
pub const SLEW_RATE_PUMP_B_UP_PERCENT_PER_S: f64 = 20.0;
/// Pump ramp-down limit [%/s] — `config.h:225` `HWCC_SLEW_PUMP_DOWN 6000u`.
pub const SLEW_RATE_PUMP_DOWN_PERCENT_PER_S: f64 = 60.0;
/// Fan ramp-up limit [%/s] — `config.h:228` `HWCC_SLEW_FAN_UP 10000u`.
pub const SLEW_RATE_FAN_UP_PERCENT_PER_S: f64 = 100.0;
/// Fan ramp-down limit [%/s] — `config.h:231` `HWCC_SLEW_FAN_DOWN 15000u`.
pub const SLEW_RATE_FAN_DOWN_PERCENT_PER_S: f64 = 150.0;
/// Pump soft-start duration [ms] — `config.h:234` `HWCC_SOFT_START_PUMP_MS 3000u`.
/// Soft start and the slew rate are **two different mechanisms** (CONTEXT §4);
/// never fold them into one `ramp_limit` field.
pub const SOFT_START_PUMP_MS: u32 = 3000;
/// Fan soft-start duration [ms] — `config.h:237` `HWCC_SOFT_START_FAN_MS 2000u`.
pub const SOFT_START_FAN_MS: u32 = 2000;
/// Staggered pump *start* [ms] — `config.h:240` `HWCC_D1_STAGGER_START_MS 1500u`:
/// pump A spins up first and pump B follows this much later (CONTEXT §1).
pub const STAGGER_START_MS: u32 = 1500;
/// Staggered pump *stop* [ms] — `config.h:243` `HWCC_D2_STAGGER_STOP_MS 500u`:
/// pump B stops first (CONTEXT §7).
pub const STAGGER_STOP_MS: u32 = 500;
/// Default pump B / pump A ratio — `config.h:98` `HWCC_PUMP_RATIO_DEFAULT 1000u`
/// (same 0.01 fixed point ⇒ 1.00).  Field use only: bleeding air (CONTEXT §6).
pub const PUMP_RATIO_DEFAULT: f64 = 1.0;
/// Nominal temperature grid of the 11 NTC calibration points [°C] — T21 (03
/// `:983`): 11 points × 4 channels at `0/10/20/…/100 °C`, restated in the
/// parameter table at 03 `:1092`.
///
/// Use it as the **row labels** of the calibration table only.  The measured
/// cells must stay empty until someone fills them in: T21 (03 `:983`) allows
/// local editing plus a JSON export while the channel is closed and forbids
/// inventing frames, and a pre-filled table would read as measured data.
pub const CALIBRATION_POINT_TEMPERATURES_C: [f64; CALIBRATION_POINTS_PER_CHANNEL] = [
    0.0, 10.0, 20.0, 30.0, 40.0, 50.0, 60.0, 70.0, 80.0, 90.0, 100.0,
];

#[cfg(test)]
mod slew_tests {
    use super::*;

    /// Mirrors `config.h:413`: pump B must ramp up strictly slower than pump A.
    /// A reversed pair would let the second pump outrun the first on a cold start.
    ///
    /// Checked **at compile time**: both operands are `f64` constants, so the
    /// comparison is decidable by `const` evaluation and a reversed pair now fails
    /// the build instead of a test run.
    const _: () = assert!(SLEW_RATE_PUMP_B_UP_PERCENT_PER_S < SLEW_RATE_PUMP_A_UP_PERCENT_PER_S);

    /// The same invariant, spelled as a named test.  The operands are read through
    /// locals so this stays a runtime assertion (the compile-time half is the
    /// `const _` item above); the constant pair itself is never re-typed here.
    #[test]
    fn pump_b_ramps_up_slower_than_a() {
        let pump_a_up = SLEW_RATE_PUMP_A_UP_PERCENT_PER_S;
        let pump_b_up = SLEW_RATE_PUMP_B_UP_PERCENT_PER_S;
        assert!(
            pump_b_up < pump_a_up,
            "pump B must ramp up strictly slower than pump A (config.h:413)"
        );
    }

    /// T21: 11 nominal points, ascending, spanning 0…100 °C.
    #[test]
    fn calibration_grid_is_the_t21_grid() {
        assert_eq!(CALIBRATION_POINT_TEMPERATURES_C.len(), 11);
        assert_eq!(CALIBRATION_POINT_TEMPERATURES_C[0], 0.0);
        assert_eq!(CALIBRATION_POINT_TEMPERATURES_C[10], 100.0);
        for pair in CALIBRATION_POINT_TEMPERATURES_C.windows(2) {
            assert!(pair[0] < pair[1], "grid must ascend: {pair:?}");
        }
    }
}

/// **AC-FRZ-01** — 逐条对照 `开发文档/03-PC上位机端开发文档.md` 的
/// **附录 A 常量与默认参数表**（表头 `:1065`，表体 `:1067`–`:1112`）。
///
/// 口径（LD-22.4，不得含糊）：
/// * 每行 = `(附录 A 行号, 本 crate 常量名, 实际值, 附录 A 原文值)`；值按原文抄写，
///   不做加工，单位换算逐条注明（例：附录 A 的 `1 Hz` ⇒ 本 crate 的 `1000 ms`）。
/// * **只列"附录 A 给了值、且本 crate 有对应常量"的条目**——这些才是"能对上的"。
/// * 附录 A **未给值**、或附录 A 有值但本 crate **没有对应常量**的条目，一律登记在
///   [`appendix_a_tests::APPENDIX_A_UNMATCHED`] 与 `APPENDIX_A_ONLY`，并明写
///   **"附录 A 未给值 / 不可对照"**——**不得**计入"通过"。
#[cfg(test)]
mod appendix_a_tests {
    use super::*;

    /// 附录 A 表体的行标签（`:1067`–`:1112`，按原文抄写）。用来断言登记表里引用的
    /// 行名**真的存在**（不许编行名），也用来钉住表的规模。
    const APPENDIX_A_ROWS: &[&str] = &[
        "控制帧周期",
        "本端控制周期",
        "CAN 波特率",
        "命令看门狗",
        "下行源字段（PC）",
        "下行优先级（控制帧）",
        "CTRL_CMD 类型码",
        "CTRL_CMD 长度",
        "seq 范围",
        "pump_target/fan_target 定点",
        "flags 保留位",
        "CRC-8 多项式 / 初值 / 覆盖",
        "CRC-8 变体三项",
        "ID bit 6–0 序号",
        "上报字节序",
        "Kp / Ki / Kd",
        "approach_target / delta_rad_target",
        "风扇环 / 泵环滤波 τ",
        "前馈归一化基准 max_power_w",
        "前馈份额 风扇 / 泵（单路上限 50%）",
        "前馈滤波 τ / α",
        "GATT 服务 / 写 / 通知",
        "未 ACK 判定 N",
        "重连退避",
        "上报新鲜度阈值（黄 / 红）",
        "标定点数 / 通道",
        "LHM 轮询频率",
        "LHM HTTP 端点",
        "串口降级",
        "依赖版本",
        "T_NOTICE / T_WARN / T_DERATE / T_TRIP",
        "风扇环死区",
        "泵环死区",
        "Kd（试验阶段）",
        "pump_min（设备端默认，UI 不显示）",
        "手动超控自动退出",
        "T_notify / T_alert / T_repeat",
        "电流量程 / 分辨率",
        "电流超量程阈值",
        "PWM 频率",
        "HEARTBEAT 周期 / 长度 / 载荷",
        "端到端延迟 P95",
        "控制帧丢帧率",
        "LHM 库基线版本",
        "BLE MTU 下限",
        "BLE 连接间隔（设备端请求）",
    ];

    /// **不可对照**登记表：`(本 crate 条目, 原因)`。
    ///
    /// "附录 A 无此行" = 该值出自文档其它节 / 设备端代码 / Lead 裁定，附录 A 根本没给它
    /// 数值；写了行标签的 = 附录 A 有这一行，但该行**没有**钉这个常量。两种都**不可对照**。
    const APPENDIX_A_UNMATCHED: &[(&str, &str)] = &[
        ("CTRL_DEST_RP2040", "附录 A 无此行（[D02 §2.2]）"),
        (
            "REPORT_FIXED_SCALE",
            "附录 A 无此行（[D02 §6.1/§6.3/§6.7] 的 ×100 定点）",
        ),
        (
            "ID_PRIORITY_SHIFT / ID_SOURCE_SHIFT / ID_DST_SHIFT / ID_TYPE_SHIFT / ID_NODE_MASK",
            "附录 A 无此行（29 位 ID 位域在 [D02 §2]）",
        ),
        (
            "WDT_MARGIN_UNIT_MS",
            "附录 A 无此行（[D02 §6.4] 的 20 ms 单位）",
        ),
        (
            "NOTIFY_PDU_LEN / ACK_PDU_LEN / PARAM_ACK_PAYLOAD_LEN / CTRL_CMD_ENVELOPE_LEN",
            "附录 A 无此行（T14/T02/T21 正文的帧长）",
        ),
        (
            "LHM_CAP_*（bit 定义）/ LHM_CAP_FORBIDDEN_MASK",
            "附录 A 无此行（T10 正文的位定义）",
        ),
        (
            "LHM_HTTP_TIMEOUT_MS / LHM_FAILURE_THRESHOLD",
            "附录 A 无此行（T10 正文：300 ms 超时、连续 3 次失败）",
        ),
        (
            "LHM_PROBE_TIMEOUT_MS",
            "附录 A 无此行（LD-23.6 R-3 裁定：诊断探测专用预算 = 本机实测拒连延时 2.05 s + 余量；控制路径仍用 300 ms）",
        ),
        (
            "PUMP_NO_DECELERATION_MARGIN_C",
            "附录 A 无此行（[D03 §3.2] 的 1 °C 噪声下限）",
        ),
        (
            "SLEW_RATE_* / SOFT_START_* / STAGGER_* / PUMP_RATIO_DEFAULT",
            "附录 A 无此行（LD-15：值取自设备端 config.h，属显示用）",
        ),
        (
            "CALIBRATION_MIN_C / CALIBRATION_MAX_C / CALIBRATION_POINT_TEMPERATURES_C",
            "「标定点数 / 通道」只给点数（11）与通道数（4），没给 0…100 °C 的网格数值 ⇒ 不可对照",
        ),
        (
            "MONITOR_ITEM_COUNT / MONITOR_CHART_COUNT",
            "附录 A 无此行（T19 正文：9 项、两张图）",
        ),
        ("BLE_DEVICE_NAME", "附录 A 无此行（T14 正文的设备名）"),
        (
            "BLE_HEARTBEAT_NODE_ID",
            "附录 A 无此行（T24：PC 的 node_id = 3）",
        ),
        ("OWNER2_OBSERVE_MS", "附录 A 无此行（03 §7.1 的 1 s）"),
        (
            "TARGET_ACTUAL_MISMATCH_MS",
            "附录 A 无此行（D9/§11.2 的 2 s 持续窗）",
        ),
        (
            "DUTY_RECONCILE_TOLERANCE_PCT",
            "附录 A 无此行（LD-9.1 / LD-22.1 裁定 15 pp：系统提示「未在文档钉值」）",
        ),
        (
            "temp_calibration / TEMP_CALIBRATION",
            "附录 A 无此行（03 §11 的编译期开关）",
        ),
    ];

    /// 附录 A **有值**、但本 crate **没有对应常量**的条目 ⇒ 同样**不可对照**
    /// （PC 侧未落常量；这些值目前只存在于文档/其它 crate）。
    const APPENDIX_A_ONLY: &[(&str, &str)] = &[
        (
            ":1069 CAN 波特率 500 kbit/s",
            "设备端/协议层，host-frozen 无对应常量",
        ),
        (
            ":1077 flags 保留位 bit5–7 必须为 0",
            "对照点在 host-codec 的保留位掩码，不在本 crate",
        ),
        (
            ":1081 上报字节序 全 LE",
            "解码侧的行为约定，host-frozen 无对应常量",
        ),
        (
            ":1096 依赖版本 Tauri 2 / btleplug 0.11 / serialport 4.6 / edition 2021",
            "落在 Cargo.toml 与 Cargo.lock，不在本 crate",
        ),
        (
            ":1104 电流量程 ±4 A / 分辨率 1 mA",
            "host-frozen 无对应常量",
        ),
        (":1105 电流超量程阈值 3.9 A", "host-frozen 无对应常量"),
        (
            ":1106 PWM 频率 25 kHz",
            "设备端常量，host-frozen 无对应常量",
        ),
        (
            ":1108 端到端延迟 P95 ≤ 300 ms",
            "装配侧 payload 的 h33_budget_ms（现为 null：真机未验证）",
        ),
        (
            ":1109 控制帧丢帧率 ≤ 1 %",
            "判定待真机，host-frozen 无对应常量",
        ),
        (
            ":1110 LHM 库基线版本 0.9.6",
            "由 LHM 侧版本固定，本 crate 无常量",
        ),
        (
            ":1112 BLE 连接间隔 itvl 15–30 / latency 0 / timeout 2000 ms",
            "S2 未实测，host-frozen 无对应常量",
        ),
    ];

    /// **AC-FRZ-01（能对上的部分）**：附录 A 的表驱动逐条对照。
    #[test]
    fn constants_match_appendix_a() {
        // --- 整数 / 计数类 -----------------------------------------------------
        for (line, name, actual, expected) in [
            (1067u32, "CONTROL_HZ", CONTROL_HZ as u64, 10u64),
            (1068, "CONTROL_PERIOD_MS", CONTROL_PERIOD_MS, 100),
            (1070, "COMMAND_WATCHDOG_MS", COMMAND_WATCHDOG_MS, 500),
            (1071, "CTRL_SOURCE_PC", CTRL_SOURCE_PC as u64, 3),
            (1072, "CTRL_PRIORITY", CTRL_PRIORITY as u64, 0x10),
            (1073, "CTRL_MSG_TYPE", CTRL_MSG_TYPE as u64, 0x01),
            (1074, "CTRL_PAYLOAD_LEN", CTRL_PAYLOAD_LEN as u64, 8),
            (1075, "SEQ_MIN", SEQ_MIN as u64, 1),
            (1075, "SEQ_MAX", SEQ_MAX as u64, 127),
            (1076, "DUTY_FIXED_MAX", DUTY_FIXED_MAX as u64, 10_000),
            (1078, "CRC8_POLY", CRC8_POLY as u64, 0x07),
            (1078, "CRC8_INIT", CRC8_INIT as u64, 0x00),
            (1079, "CRC8_XOR_OUT", CRC8_XOR_OUT as u64, 0x00),
            (1080, "ID_SEQ_MASK", ID_SEQ_MASK as u64, 0x7f),
            (1089, "ACK_MISS_LIMIT", ACK_MISS_LIMIT as u64, 10),
            (
                1090,
                "RECONNECT_BACKOFF_MAX_MS",
                RECONNECT_BACKOFF_MAX_MS,
                10_000,
            ),
            (1091, "REPORT_FRESH_YELLOW_MS", REPORT_FRESH_YELLOW_MS, 600),
            (1091, "REPORT_FRESH_RED_MS", REPORT_FRESH_RED_MS, 1_500),
            (1092, "CALIBRATION_CHANNELS", CALIBRATION_CHANNELS as u64, 4),
            (
                1092,
                "CALIBRATION_POINTS_PER_CHANNEL",
                CALIBRATION_POINTS_PER_CHANNEL as u64,
                11,
            ),
            (1093, "LHM_POLL_HZ", LHM_POLL_HZ as u64, 5),
            (1095, "SERIAL_BAUD", SERIAL_BAUD as u64, 115_200),
            (1095, "SERIAL_DATA_BITS", SERIAL_DATA_BITS as u64, 8),
            (1095, "SERIAL_STOP_BITS", SERIAL_STOP_BITS as u64, 1),
            (
                1102,
                "MANUAL_EXIT_TIMEOUT_S(30 s)",
                MANUAL_EXIT_TIMEOUT_S.expect("30 s"),
                30,
            ),
            (1103, "MANUAL_NOTIFY_MIN", MANUAL_NOTIFY_MIN, 5),
            (1103, "MANUAL_ALERT_MIN", MANUAL_ALERT_MIN, 30),
            (1103, "MANUAL_REPEAT_MIN", MANUAL_REPEAT_MIN, 5),
            (
                1107,
                "HEARTBEAT_PERIOD_MS（附录 A 写 1 Hz ⇒ 1000 ms）",
                HEARTBEAT_PERIOD_MS,
                1_000,
            ),
            (
                1107,
                "HEARTBEAT_PAYLOAD_LEN",
                HEARTBEAT_PAYLOAD_LEN as u64,
                4,
            ),
            (
                1107,
                "HEARTBEAT_COUNTER_BITS（附录 A：counter24）",
                HEARTBEAT_COUNTER_BITS as u64,
                24,
            ),
            (1111, "BLE_MTU_MIN", BLE_MTU_MIN as u64, 247),
        ] {
            assert_eq!(
                actual, expected,
                "03 附录 A:{line}「{name}」与 host-frozen 不一致"
            );
        }

        // 重连退避（`03:1090`）是一条**序列**，逐项核对。
        assert_eq!(
            RECONNECT_BACKOFF_MS,
            [500u64, 1_000, 2_000, 4_000, 8_000, 10_000],
            "03 附录 A:1090 重连退避 0.5→1→2→4→8→10 s"
        );

        // --- 浮点类（小数位按附录 A 原文） --------------------------------------
        for (line, name, actual, expected) in [
            (
                1076u32,
                "DUTY_FIXED_SCALE（0.01 %/LSB）",
                DUTY_FIXED_SCALE,
                100.0,
            ),
            (1082, "KP_DEFAULT", KP_DEFAULT, 2.0),
            (1082, "KI_DEFAULT_PER_SECOND", KI_DEFAULT_PER_SECOND, 0.05),
            (
                1083,
                "APPROACH_TARGET_DEFAULT_C",
                APPROACH_TARGET_DEFAULT_C,
                8.0,
            ),
            (
                1083,
                "DELTA_RAD_TARGET_DEFAULT_C",
                DELTA_RAD_TARGET_DEFAULT_C,
                3.0,
            ),
            (1084, "FAN_MEASUREMENT_TAU_S", FAN_MEASUREMENT_TAU_S, 2.0),
            (1084, "PUMP_MEASUREMENT_TAU_S", PUMP_MEASUREMENT_TAU_S, 8.0),
            (
                1085,
                "FEED_FORWARD_MAX_POWER_W",
                FEED_FORWARD_MAX_POWER_W,
                700.0,
            ),
            (1086, "FAN_FEED_FORWARD_SHARE", FAN_FEED_FORWARD_SHARE, 0.40),
            (
                1086,
                "PUMP_FEED_FORWARD_SHARE",
                PUMP_FEED_FORWARD_SHARE,
                0.15,
            ),
            (
                1086,
                "FEED_FORWARD_BRANCH_MAX（单路上限 50%）",
                FEED_FORWARD_BRANCH_MAX,
                0.50,
            ),
            (1087, "FEED_FORWARD_TAU_S", FEED_FORWARD_TAU_S, 2.0),
            (
                1087,
                "FEED_FORWARD_ALPHA_100MS",
                FEED_FORWARD_ALPHA_100MS,
                0.05,
            ),
            (1097, "T_NOTICE_C", T_NOTICE_C, 50.0),
            (1097, "T_WARN_C", T_WARN_C, 55.0),
            (1097, "T_DERATE_C", T_DERATE_C, 60.0),
            (1097, "T_TRIP_C", T_TRIP_C, 70.0),
            (1098, "FAN_DEADBAND_C", FAN_DEADBAND_C, 0.3),
            (1099, "PUMP_DEADBAND_C", PUMP_DEADBAND_C, 0.5),
            (1100, "KD_DEFAULT", KD_DEFAULT, 0.0),
            (
                1101,
                "PUMP_MIN_DEVICE_PERCENT（设备端默认，UI 不显示）",
                PUMP_MIN_DEVICE_PERCENT,
                30.0,
            ),
        ] {
            assert_eq!(
                actual, expected,
                "03 附录 A:{line}「{name}」与 host-frozen 不一致"
            );
        }

        // --- 布尔 / 字符串类 ---------------------------------------------------
        // 03 附录 A:1079 CRC-8 变体：refin = refout = false（读进局部量，保持运行期断言）。
        let reflect_input = CRC8_REFLECT_INPUT;
        let reflect_output = CRC8_REFLECT_OUTPUT;
        assert!(
            !reflect_input && !reflect_output,
            "03 附录 A:1079 CRC-8 变体：refin = refout = false"
        );
        for (line, name, actual, expected) in [
            (
                1088u32,
                "GATT_SERVICE_UUID",
                GATT_SERVICE_UUID,
                "0000FFE0-0000-1000-8000-00805F9B34FB",
            ),
            (
                1088,
                "GATT_WRITE_UUID",
                GATT_WRITE_UUID,
                "0000FFE1-0000-1000-8000-00805F9B34FB",
            ),
            (
                1088,
                "GATT_NOTIFY_UUID",
                GATT_NOTIFY_UUID,
                "0000FFE2-0000-1000-8000-00805F9B34FB",
            ),
            (
                1094,
                "LHM_HTTP_URL",
                LHM_HTTP_URL,
                "http://127.0.0.1:8085/data.json",
            ),
        ] {
            assert_eq!(actual, expected, "03 附录 A:{line}「{name}」不一致");
        }

        // 别名组必须与主常量同值（同一冻结值的两种写法，不得分叉）。
        assert_eq!(DEADZONE_FAN_C, FAN_DEADBAND_C);
        assert_eq!(DEADZONE_PUMP_C, PUMP_DEADBAND_C);
        assert_eq!(MAX_POWER_W, FEED_FORWARD_MAX_POWER_W);
        assert_eq!(FAN_FF_GAIN, FAN_FEED_FORWARD_SHARE);
        assert_eq!(PUMP_FF_GAIN, PUMP_FEED_FORWARD_SHARE);
        assert_eq!(FF_FILTER_ALPHA, FEED_FORWARD_ALPHA_100MS);
    }

    /// **AC-FRZ-01（对不上的部分）**：缺口登记**必须存在**，且登记里引用的附录 A 行名
    /// 必须是真的行名——**"不可对照"不得被写成"通过"**。
    #[test]
    fn appendix_a_gaps_are_registered_and_not_claimed() {
        assert!(
            APPENDIX_A_UNMATCHED.len() >= 15,
            "缺口登记表过短：把「对不上」写成「全通过」是明令禁止的（LD-22.4）"
        );
        for (name, reason) in APPENDIX_A_UNMATCHED {
            assert!(
                !name.is_empty() && !reason.is_empty(),
                "「{name}」必须写明「附录 A 未给值 / 不可对照」的原因"
            );
            let quoted: Vec<&str> = APPENDIX_A_ROWS
                .iter()
                .copied()
                .filter(|row| reason.contains(row))
                .collect();
            if reason.starts_with("附录 A 无此行") {
                assert!(
                    quoted.is_empty(),
                    "「{name}」自称附录 A 无此行，却对上了行「{quoted:?}」——口径冲突"
                );
            } else {
                assert!(
                    !quoted.is_empty(),
                    "「{name}」引用了附录 A 行名，但该行名不在 APPENDIX_A_ROWS 里"
                );
            }
        }
        assert!(
            !APPENDIX_A_ONLY.is_empty(),
            "附录 A 有值、本 crate 无常量的条目同样要登记"
        );
        let mut rows: Vec<&str> = APPENDIX_A_ROWS.to_vec();
        rows.sort_unstable();
        rows.dedup();
        assert_eq!(rows.len(), APPENDIX_A_ROWS.len(), "行标签表不得重复");
        assert_eq!(APPENDIX_A_ROWS.len(), 46, "附录 A 表体行数（:1067-:1112）");
        // 抽查三条行名确实在表里（防止整表被替换成别的文本）。
        for row in [
            "前馈份额 风扇 / 泵（单路上限 50%）",
            "pump_min（设备端默认，UI 不显示）",
            "HEARTBEAT 周期 / 长度 / 载荷",
        ] {
            assert!(APPENDIX_A_ROWS.contains(&row), "缺少附录 A 行「{row}」");
        }
    }

    /// **AC-FRZ-01（附录 A 之外、但必须钉住的 Lead 裁定值）**：这些值**不在**附录 A 里
    /// （=不可对照），单独钉住以免被静默改动；它们**不计入**上面的对照结果。
    #[test]
    fn lead_ruled_values_outside_appendix_a_are_pinned_separately() {
        assert_eq!(
            DUTY_RECONCILE_TOLERANCE_PCT, 15.0,
            "LD-9.1 / LD-22.1 裁定值（**附录 A 未给值、不可对照**）：改它必须同步裁定"
        );
        assert_eq!(
            TARGET_ACTUAL_MISMATCH_MS, 2_000,
            "D9 的 2 s 持续窗（**附录 A 未给值、不可对照**）"
        );
        assert_eq!(
            OWNER2_OBSERVE_MS, 1_000,
            "03 §7.1 的 1 s 观察窗（**附录 A 未给值、不可对照**）"
        );
        assert_eq!(
            MONITOR_ITEM_COUNT, 9,
            "T19 的九项（**附录 A 未给值、不可对照**）"
        );
        assert_eq!(MONITOR_CHART_COUNT, 2, "T19 的两张图（附录 A 未给值）");
        assert_eq!(
            PUMP_NO_DECELERATION_MARGIN_C, 1.0,
            "[D03 §3.2]（附录 A 未给值）"
        );
        assert_eq!(
            BLE_SCAN_WINDOW_MS, 5_000,
            "LD-17.1 的 Lead 工程默认值（**附录 A 未给值、不可对照**）"
        );
        assert_eq!(BLE_CONNECT_TIMEOUT_MS, 10_000, "LD-17.1");
        assert_eq!(BLE_SCAN_POLL_MS, 250, "LD-17.1");
        assert_eq!(SERIAL_SLIP_MAX_FRAME_BYTES, 255, "LD-17.1（推导值）");
        assert_eq!(
            LHM_PROBE_TIMEOUT_MS, 2_500,
            "LD-23.6 R-3（**附录 A 未给值、不可对照**）：只用于诊断探测；改它必须同步裁定"
        );
    }
}
