/**
 * @file main.c
 * @brief RP2040 Direct Bypass Firmware - Core Entry & 50 Hz Control Loop
 *
 * Implements ultra-lean, low-latency direct control:
 * - Sub-millisecond direct register write upon receiving 8-byte control frame.
 * - 50 Hz sensor sampling and 24-byte telemetry frame transmission via USB CDC.
 * - Host-loss fallback to idle circulation, and a latched overcurrent guard.
 * - Zero CAN, zero dual-core lock, zero onboard PI loop, zero slew rate ramp. The only state
 *   the firmware holds on its own initiative is the safety ownership in bypass_safety_update().
 */

#include "pins.h"
#include "bypass_proto.h"
#include "bypass_dbg.h"
#include "hw_actuators.h"
#include "hw_sensors.h"
#include "usb_recovery_rp2040.h"

#ifndef BYPASS_NATIVE_TEST
#include <pico/stdlib.h>
#include <hardware/timer.h>
#include <hardware/gpio.h>
#include <hardware/pwm.h>
#include <hardware/structs/sio.h>
#include <hardware/sync.h>
#include <hardware/watchdog.h>
#include <tusb.h>
#endif

#include <stdint.h>
#include <stdbool.h>
#include <string.h>

/* Downlink parser state */

/* The span between the two PROBE-REGION markers is the whole actuator decision path: parser,
   checksum gate, latch handling, overcurrent trip and host-loss ownership. scratch/safety_policy_probe/
   run.sh extracts it verbatim and runs it on a host against scripted link/current traces, so the
   traces exercise the shipped code rather than a retyped copy of it. Keep both markers wrapped
   around this region if the policy moves or grows, or the probe silently stops testing anything. */
/* PROBE-REGION-BEGIN */
typedef struct {
    uint8_t buf[BYPASS_CTRL_FRAME_LEN];
    uint8_t idx;
    bool link_up;
    uint32_t offline_bytes;
} rx_parser_t;

static rx_parser_t s_usb_parser;
static bool s_usb_tx_blocked;
static uint32_t     s_last_telem_ms = 0;

/* =============================================================================
 * Safety policy: host-loss fallback and a latched overcurrent guard
 * ============================================================================= */

/* Fallback actuator state for when no host program holds the CDC port. This is a liquid
   cooling loop, so losing circulation is a worse outcome than circulating slowly: the
   fallback is an idle flow, not a shutdown. The switch bits have to be closed as well as
   the duty raised - PWM into a load whose SWDRV is still low does nothing at all. */
#define BYPASS_FAILSAFE_MS        1000u
#define BYPASS_FAILSAFE_DUTY_PUMP 20u
#define BYPASS_FAILSAFE_DUTY_FAN  10u
#define BYPASS_FAILSAFE_SWITCHES  (BYPASS_SW_PUMP_A | BYPASS_SW_PUMP_B | BYPASS_SW_FAN)

/* A second, independent host-loss criterion. tud_cdc_connected() is DTR only, so a host process
   that hangs while still holding the CDC handle leaves the link nominally up and the outputs frozen
   wherever that process last left them - the gap host_present() documents and cannot close itself.
   This closes it with a receive timeout on the 8-byte control frames the host already sends: no new
   frame type, no keepalive field, no new status bit. The action is the same idle-circulation state
   as the DTR path (the four BYPASS_FAILSAFE_* values above), reached from the same single entry
   point below, so neither criterion replaces or alters the other.
   Where this number may NOT come from: the receive path. A queued frame becomes visible within one
   1 ms USB pump tick, so the firmware's own latency is milliseconds and cannot set a threshold -
   the threshold is the host's control-frame resend period times a margin, and nothing else. The
   host's period is HEARTBEAT_MS = 500 (bypass_client.py, bypass-gui/src/serial_link.rs, mirrored
   in hil_contract.py, tied by quality.rs's compile assert 4 * HEARTBEAT_MS); the margin is 4, so 2000 = 4
   x 500. Four beats, not one: a lone dropped heartbeat must not kill a live host's lease. Below
   the host's own period, the board takes over from a healthy host in every gap and the operator
   sees the duty snap to 20/20/10 and back. Anyone changing HEARTBEAT_MS re-derives this number.
   Consequence once a host goes silent: this fires two seconds after the last frame - the price
   of "进程卡住也要进兜底", and the host side carries the other half (its own heartbeat).
   Only XOR-legal frames renew the lease (see the stamp in process_rx_byte_ctx()), so a link degraded
   to unparseable garbage is treated as silence and times out. Deliberate: a stream nobody can decode
   commands nothing either. */
#define BYPASS_CTRL_TIMEOUT_MS    2000u

/* Trip level for the load-rail current. The INA219 shunt sits upstream of all three load
   switches, so the reading is the sum of all three paths and a trip cannot localise which
   one shorted - it opens all three. 5000 mA sits above the only documented legitimate
   current, which is 3.67 A for pumps + fan starting at full duty and 2.2-2.5 A steady, so
   the guard cannot false-trip inside that envelope. The mainline's 3900 mA is a range alarm
   that never trips anything, so it is not a usable trip point.
   This is not a fuse: a hard 12 V short is far above 5 A and the ~4 ms this takes to react
   still passes real energy. Keep a fuse in the load rail. */
#define BYPASS_OCP_TRIP_MA        5000
#define BYPASS_OCP_DEBOUNCE       2u
/* BYPASS_OCP_UNARMED_MS, the armed window, lives in hw_sensors.h: the predicate it belongs to is
   owned by the sampler, and the warning here and the state line both ask that one predicate. */

/* The current a bit3 selftest frame makes the guard believe it is reading. Fixed by the interface
   contract as BYPASS_OCP_TRIP_MA + 1000, i.e. 6000 mA here: comfortably over the trip point, and
   still nowhere near the tens of amps a real 12 V short would show, so "peak=6000" in the
   OVERCURRENT line always identifies a synthetic trip rather than a fault the bench missed.
   Same unit as the sensor reading: the INA219 Current register is 1 mA/LSB at CAL=4096, which is
   what hw_sensors_ocp_sample() returns unscaled (see firmware/rp2040/src/hwcc_ina219.c:194). */
#define BYPASS_OCP_SELFTEST_MA    (BYPASS_OCP_TRIP_MA + 1000)

/* The trip has to be INSIDE the range the sensor can report, or the guard is arithmetic on a number
 * that can never arrive. BYPASS_OCP_SENSOR_MAX_MA is the largest current the INA219 path in
 * hw_sensors.c can hand back at all: shunt register pinned at the PGA full scale, run through
 * Equation 4, times current_LSB. At the 40 mV range that constant evaluated to 4000 mA while this
 * trip point was 5000 mA, which is how the bench protection became unable to fire: a real short read
 * a steady pinned 4000, every selftest passed because the selftest injects its number past the
 * sampler, and the guard looked healthy. The CONFIG word is now the 80 mV range (0x099F), so the
 * ceiling is 8000 mA and both the trip and the synthetic level sit inside it with room to spare.
 *
 * This is the tie that keeps that class of bug from ever being silent again: it is a compile error,
 * not a test case, so nobody has to remember to re-run anything. Anchor the HIL on the literal line
 * below (and on INA219_CONFIG_VAL / INA219_PGA_CODE / BYPASS_OCP_SENSOR_MAX_MA in hw_sensors.h).
 * Do NOT relax this by lowering BYPASS_OCP_TRIP_MA: 5000 mA is an owner decision sized against the
 * documented 3.67 A legitimate inrush, and the range belongs to the sensor, not to the trip.
 */
_Static_assert(BYPASS_OCP_SENSOR_MAX_MA > BYPASS_OCP_TRIP_MA,
               "bypass_ocp_trip_must_stay_below_the_reportable_ceiling: BYPASS_OCP_TRIP_MA sits at or above the largest current the INA219 can report, so the guard could never latch on a real short");
_Static_assert(BYPASS_OCP_SENSOR_MAX_MA >= BYPASS_OCP_SELFTEST_MA,
               "bypass_ocp_selftest_level_must_be_reportable: the synthetic level has to be a current the sensor path could in principle produce, or a real over-range event and a selftest are not comparable");

/* Who is allowed to drive the actuators right now. */
typedef enum {
    OWNER_IDLE = 0,   /* boot: nothing asserted yet */
    OWNER_HOST,       /* a host program holds the port and owns the outputs */
    OWNER_FAILSAFE    /* no host: the firmware is holding idle circulation */
} link_owner_t;

/* link_owner_t is the internal name of the fact the uplink owner byte (Byte 19) reports, so the three
   BYPASS_OWNER_* tokens in bypass_proto.h are a second spelling of these three enumerators and the two
   lists can never drift apart silently. Pin them here, at the enum, because the enum is not visible in
   the header. WHY THE VALUES ARE ASSERTED AND NOT MERELY DOCUMENTED: the byte is read by a host that
   maps it straight back to words - if 2 decoded as "host", a board sitting in its own host-loss fallback
   (20/20/10, switches 0x07) would be reported to the operator as obeying them, which is the exact
   inversion this field was added to make visible. Inserting or reordering an enumerator is therefore a
   compile error, on the same reasoning that keeps BYPASS_TELEM_FRAME_LEN asserted. */
_Static_assert(OWNER_IDLE == BYPASS_OWNER_IDLE,
               "bypass_owner_idle_token_must_match_enum: telemetry owner=0 must mean boot/idle before any host attached");
_Static_assert(OWNER_HOST == BYPASS_OWNER_HOST,
               "bypass_owner_host_token_must_match_enum: telemetry owner=1 must mean the board is obeying the host");
_Static_assert(OWNER_FAILSAFE == BYPASS_OWNER_FAILSAFE,
               "bypass_owner_failsafe_token_must_match_enum: telemetry owner=2 must mean the board is running its own host-loss fallback, so a host that decoded it as 1 would report a fallback board as obeying it");
_Static_assert(OWNER_FAILSAFE - OWNER_IDLE == 2,
               "bypass_owner_enum_must_stay_three_values: an inserted fourth enumerator would make the owner byte report a state the host has no word for");

static link_owner_t s_owner         = OWNER_IDLE;
static uint32_t     s_host_gone_ms  = 0u;
static uint32_t     s_last_ctrl_ms  = 0u;  /* the BYPASS_CTRL_TIMEOUT_MS lease, see below */
static bool         s_oc_latched    = false;
static uint8_t      s_oc_over_count = 0u;
static int32_t      s_oc_peak_ma    = 0;
static uint32_t     s_oc_reject_ms  = 0u;
static uint32_t     s_oc_reject_n   = 0u;
static uint32_t     s_unarm_ms      = 0u;
static bool         s_oc_selftest   = false;
static uint32_t     s_oc_selftest_ms = 0u;  /* when the pending bit3 request was armed */
static uint32_t     s_state_ms      = 0u;
static uint32_t     s_pwr_state     = 0xFFFFFFFFu;  /* last emitted (OE,OUT,sw) pack; sentinel = never */
static uint32_t     s_pwr_ms        = 0u;           /* when that pwr line was last emitted */

/* s_oc_selftest: a handshake, not two writers of one fact. The RX path sets it and stamps
 * s_oc_selftest_ms when a frame carries bit3, the guard consumes it when the trip completes, and
 * bypass_safety_update() expires the stamp if BYPASS_OCP_UNARMED_MS passes without a trip - the
 * only path that can spend it without tripping is a guard that cannot see the rail. Both the set
 * and the read run in main context inside the same bypass_step() iteration (poll_serial_inputs,
 * then bypass_safety_update), so the set strictly precedes the read and no ISR touches either.
 * s_oc_selftest_ms is written only at the arm site and read only by that expiry, so it is the
 * request's own timestamp and not a second copy of any sensor fact.
 *
 * The rail current is not a second such variable: hw_sensors.c owns the only copy and the state
 * line asks it through hw_sensors_ocp_current_ma(). The selftest injection overwrites the local
 * `ma` inside bypass_safety_update() and never reaches the sensor, so nothing here has to
 * remember the last genuine reading in order to keep the injection off the wire.
 *
 * After init, s_last_ctrl_ms advances on accepted traffic, including online
 * commands refused by the latch. Link and control expiry use the same clock
 * snapshot as the receive path to keep unsigned elapsed times wrap-safe. */

/**
 * @brief A deliberate all-stop command: the only way out of the overcurrent latch.
 *
 * Requiring a frame that already commands everything off means clearing the latch can never
 * itself re-energise a shorted load - the host has to state the safe condition before it can
 * ask for any other one.
 *
 * The switches byte is compared as a whole byte, so bit3 and the reserved bit4..7 take part too.
 * Reason: clearing the latch is the terminating action of a fault record, and no frame carrying a
 * selftest request or a reserved bit may have that capability.
 *
 * This is stricter than the mask used everywhere else, and deliberately so: BYPASS_SW_HOST_MASK
 * still governs what reaches the GPIO driver, so a reserved-bit frame keeps behaving as an
 * ordinary command while the link is healthy, it just no longer reads as an all-stop. The same
 * byte cannot mean "ignore those bits" on one path and "those bits are not there" on the other.
 * Consequence while latched: duties 0 + switches 0x08 - the frame a host selftest button sends -
 * and duties 0 + any reserved bit set are refused like every other frame, the latch holds, and the
 * selftest request is never armed because the latched branch never reaches that code.
 */
static inline bool frame_is_all_stop(const bypass_ctrl_frame_t *ctrl) {
    return ctrl->pump_a_duty == 0u && ctrl->pump_b_duty == 0u &&
           ctrl->fan_duty       == 0u &&
           ctrl->switches == 0u;
}

/**
 * @brief Whether a host program currently holds the port.
 *
 * tud_cdc_connected() is tud_mounted() && !tud_suspended() && DTR, and line_state is a single
 * uint8_t written by the control handler that runs in the core's 1 ms USB pump - a byte read is
 * atomic on the M0+, so no mask is needed here (unlike the CDC FIFO calls). This inherits both
 * DTR-loss and suspend, so a host that sleeps counts as gone. What it cannot see is a host
 * process that hangs while still holding the handle open: DTR stays asserted and the outputs
 * stay wherever that process last left them. That half is closed by the control-frame lease in
 * bypass_safety_update(), not here - this predicate stays a port state and reads no traffic, and
 * the two criteria together are what "the host is gone" means.
 */
static inline bool host_present(void) {
    return tud_cdc_connected();
}

static void oc_reset_streak(void) {
    s_oc_over_count = 0u;
    s_oc_peak_ma = 0;
}

static void oc_trip(int16_t ma) {
    s_oc_latched    = true;
    s_oc_over_count = 0u;
    s_oc_reject_n   = 0u;
    /* The selftest request is spent once the path has completed a trip, so a single bit3 frame
       needs no follow-up to undo it. Clearing it here also covers a trip that arrived from real
       current while a selftest was still pending, which must not leave a request behind to fire
       again after some future latch clearance. */
    s_oc_selftest   = false;
    s_oc_reject_ms  = to_ms_since_boot(get_absolute_time());
    hw_actuators_apply(0u, 0u, 0u, 0u);
    bypass_dbg_printf("OVERCURRENT %dMA>=%d latch peak=%d: ALL OFF",
                      (int)ma, (int)BYPASS_OCP_TRIP_MA, (int)s_oc_peak_ma);
}

/**
 * @brief Sample the rail current, then decide who owns the actuators.
 *
 * Called on every main-loop iteration, not on the 20 ms telemetry tick: the whole point of the
 * guard is to react in milliseconds. The sampler rate-limits itself to 2 ms, so the extra calls
 * cost one millisecond comparison.
 */
static void bypass_safety_update(uint32_t now_ms, bool link_up) {
    /* A new reading refreshes the sampler's timestamp. Check the old sample
       before that happens, and distinguish a failed read from a skipped poll. */
    const bool previous_fresh = hw_sensors_ocp_armed(now_ms);
    int16_t ma = 0;
    bool    sampled = hw_sensors_ocp_sample(now_ms, &ma);
    const bool armed = hw_sensors_ocp_armed(now_ms);
    if (s_oc_over_count && (!previous_fresh || !armed)) {
        oc_reset_streak();
    }

    /* A bit3 request is good for one bounded window, not indefinitely.
     *
       The request can only be spent by a trip, and a trip needs a sample: the injection below is
       gated on `sampled`, because with no valid reading there is no reading to override and the
       honest answer is arm=0 plus the OCP UNARMED warning. That gating had a consequence nobody
       intended - with a dead INA219 the flag was never consumed and never expired, so an armed
       selftest sat there across the outage and fired a synthetic 6000 mA trip at an arbitrary,
       unattended moment whenever the sensor came back. That is a latched all-off event with no
       fault behind it, which contradicts the interface's own "once" contract for bit3
       (bypass_proto.h:76-79) and would send an operator looking for a short the bench never had.
       Expire it on the same window the guard already uses for "this feed is too old to protect
       anything", so the request either completes while the guard can see the rail or is dropped
       where the operator can read that it was.
       A healthy sensor cannot reach this branch: the request rides the 2 ms sample cadence and
       trips within ~4 ms of the arming frame, long before the window closes, and oc_trip() spends
       the flag itself - which is also why the expiry below never has to distinguish the two. */
    if (s_oc_selftest &&
        (uint32_t)(now_ms - s_oc_selftest_ms) >= BYPASS_OCP_UNARMED_MS) {
        s_oc_selftest = false;
        oc_reset_streak();
        bypass_dbg_printf("oc selftest expired: not spent within %ums of arming, request dropped",
                          (unsigned)BYPASS_OCP_UNARMED_MS);
    }

    /* A pending bit3 selftest replaces the reading the sampler just produced, so the synthetic
       trip rides the very same 2 ms sample cadence as a real short: two consecutive samples,
       ~4 ms, then the same debounce arithmetic, peak, oc_trip() and frame rejection. Nothing is
       shortcut here - it is the normal path with one different number in it.
       It therefore needs a live sensor: with no valid sample there is no sample to override, and
       the operator gets arm=0 on the state line plus the OCP UNARMED warning instead of a trip,
       which is the honest answer rather than a pass for a guard that cannot see anything.
       Either way the armed timestamp is untouched, because only the sampler writes it, so a
       selftest can never make a dead INA219 look like a protected rail. */
    if (sampled && s_oc_selftest && !s_oc_latched) {
        ma = (int16_t)BYPASS_OCP_SELFTEST_MA;
    }

    if (sampled && !s_oc_latched) {
        int32_t magnitude = (ma < 0) ? -(int32_t)ma : (int32_t)ma;
        if (magnitude >= (int32_t)BYPASS_OCP_TRIP_MA) {
            if (magnitude > s_oc_peak_ma) {
                s_oc_peak_ma = magnitude;
            }
            /* Consecutive-sample debounce: absorbs an I2C bit error and any single spurious
               read without adding measurable latency to a genuine short. */
            if (++s_oc_over_count >= BYPASS_OCP_DEBOUNCE) {
                oc_trip(ma);
            }
        } else {
            oc_reset_streak();
        }
    }

    /* Protection must not vanish quietly. The host sees it as INA_OK=0, but an operator at the
       bench with no screen attached needs the line, and a load that is energised with the guard
       unarmed is exactly the situation they would otherwise not know about. Asks the same
       predicate the state line reports, so the two can never disagree. */
    if (!s_oc_latched && hw_actuators_get_switches() != 0u &&
        !armed &&
        (uint32_t)(now_ms - s_unarm_ms) >= BYPASS_OCP_UNARMED_MS) {
        s_unarm_ms = now_ms;
        bypass_dbg_printf("OCP UNARMED: no valid current sample %ums", (unsigned)BYPASS_OCP_UNARMED_MS);
    }

    /* Keep tracking the actual link while latched. A stop already in the FIFO
       may be read just after DTR drops, long after the trip itself. */
    if (link_up) {
        s_host_gone_ms = now_ms;
    }

    /* The latch outranks the fallback, on BOTH host-loss criteria. Handing over to idle circulation
       would re-close the very switches the trip opened, so a hung host plus a latched guard must
       NOT become 20/20/10: the outputs stay 0/0/0 exactly as the DTR case already leaves them. This
       return sits above the lease test on purpose - a lease expiry is a reason to hand the loads to
       idle circulation, and there is nothing to hand over while the guard holds them open. */
    if (s_oc_latched) {
        return;
    }

    /* Link loss and control silence race independently. A live port alone
       cannot release fallback. Only applying a host frame can do that. */
    const bool link_expired = !link_up && (uint32_t)(now_ms - s_host_gone_ms) >= BYPASS_FAILSAFE_MS;
    const bool ctrl_expired = (uint32_t)(now_ms - s_last_ctrl_ms) >= BYPASS_CTRL_TIMEOUT_MS;
    if (!link_expired && !ctrl_expired) {
        return;
    }

    if (s_owner == OWNER_FAILSAFE) {
        return;   /* one apply per entry, either criterion - NOT standing 20/20/10: oc_trip() or an all-stop latch clear can leave 0/0/0, and neither may be overridden here */
    }

    s_owner = OWNER_FAILSAFE;
    hw_actuators_apply(BYPASS_FAILSAFE_DUTY_PUMP, BYPASS_FAILSAFE_DUTY_PUMP,
                       BYPASS_FAILSAFE_DUTY_FAN, BYPASS_FAILSAFE_SWITCHES);

    if (!link_expired) {
        /* The line for criterion 2, kept inside the producer's worst-case line budget instead of
           next to criterion 1's longer one: fixed text "FAILSAFE ctrl >" + "ms no frame" is 26
           characters; %u on a uint32_t threshold is at most ten digits (4294967295), and
           bypass_dbg_printf() forces one more for the newline, so 26 + 10 + 1 = 37 bytes at the
           widest and 31 at the shipped 2000 ms, both under BYPASS_DBG_MAXLINE = 80. It names the
           criterion and its window only: the four BYPASS_FAILSAFE_* duties it applied are reported
           by own=fs/pa=/pb=/fn=/sw= on the 1 Hz state line, read back from the driver. */
        bypass_dbg_printf("FAILSAFE ctrl >%ums no frame", (unsigned)BYPASS_CTRL_TIMEOUT_MS);
    } else {
        /* Four conversions for the four values applied above: ms, pump A, pump B, fan. The line is
           checked at compile time by bypass_dbg_printf()'s format attribute, because it previously
           passed three arguments to four conversions and printed "fan 536878700%" off the stack. */
        bypass_dbg_printf("FAILSAFE no host >%ums: pump %u/%u%% fan %u%% sw=7",
                          (unsigned)BYPASS_FAILSAFE_MS,
                          (unsigned)BYPASS_FAILSAFE_DUTY_PUMP,
                          (unsigned)BYPASS_FAILSAFE_DUTY_PUMP,
                          (unsigned)BYPASS_FAILSAFE_DUTY_FAN);
    }
}

/**
 * @brief One line per second stating what the board is actually doing, not what it was told to.
 *
 * The 24-byte telemetry frame carries the owner byte (Byte 19: 0 idle, 1 host, 2 failsafe), so "the
 * board is running its own host-loss fallback" is separable from "a host holds the outputs" on the
 * wire, and since this cut its Bytes 20..22 repeat the applied duties this line prints - a
 * duplication the owner accepted instead of retiring the text fields, the line keeping nine tokens.
 * Owner says who is in charge, pa/pb/fn/sw say what that owner actually got written. It is the liveness
 * probe for the main context: telemetry keeps flowing from the 20 ms tick while
 * st lines go missing only if the debug ring is saturated or the loop stopped reaching the tick.
 *
 * Fields, in order, single-space separated - the host parsers depend on this exact text:
 *   own  idle|host|fs   who owns the outputs right now (s_owner)
 *   ocp  0|1            the latched-overcurrent trip (s_oc_latched)
 *   arm  0|1            hw_sensors_ocp_armed(), the same predicate as the OCP UNARMED warning
 *   pa/pb/fn            applied duty, percent 0..100, the same unit as the downlink control frame
 *                       (hw_actuators writes the compare inverted, (100 - duty) * 50u, because the
 *                       PWM lines are active low), read back
 *                       from the driver rather than echoed from the last command
 *   sw                  bits actually written to the SWDRV GPIOs, from the driver
 *   cur                 last genuine current reading in mA (never the selftest injection)
 *
 * ocp and arm are bare decimals because the host reads them with %d.
 *
 * Duty unit, stated once because the host parsers encode against it: pa/pb/fn are percentages in
 * 0..100, the same unit as downlink Byte 2..4, not the PWM compare-register counts. They come from
 * hw_actuators_get_duties(), which returns the percent hw_actuators_apply() stored after clamping
 * anything above 100 down to 100. What that driver then writes is the inverted (100 - duty) * 50u
 * compare of its active-low carrier, its period being ACTUATOR_PWM_WRAP 4999; the 0 % end of that
 * scale is ACTUATOR_PWM_LEVEL_OFF (5000 counts, always high), which is also what init and every
 * zero-duty write land on.
 *
 * cur= comes from hw_sensors_ocp_current_ma(), the sampler's own variable, so there is no second
 * copy of the reading in this file to go stale. arm= comes from hw_sensors_ocp_armed(now_ms), the
 * sampler's timestamp. Both getters read the sampler's own state, and the selftest injection
 * reaches neither - it overwrites only bypass_safety_update()'s local `ma` - so cur= and arm= are
 * derived from that state and can never disagree.
 *
 * Throttled exactly like the XOR-failure report: called on every 20 ms telemetry tick, it costs a
 * subtraction and a branch on the 49 of 50 ticks that do not emit, and nothing else. The line is
 * queued into the debug ring and never flushed from here, so a host that stops draining costs ring
 * capacity (dbg_put() drops the tail rather than stalling) instead of slowing the control loop.
 * Worst case is
 * "st own=host ocp=1 arm=1 pa=100 pb=100 fn=100 sw=7 cur=-32768" = 60 characters plus the forced
 * newline, inside bypass_dbg_printf()'s buffer, which the build sizes from BYPASS_DBG_MAXLINE - the
 * debug frame's own data width, not a separate number - so the line is queued whole and leaves the
 * ring as one frame: one of the BYPASS_DBG_MAXFRAMES debug frames a tick may spend.
 */
static void bypass_emit_state_line(uint32_t now_ms) {
    if ((uint32_t)(now_ms - s_state_ms) < 1000u) {
        return;
    }
    s_state_ms = now_ms;

    uint8_t pa = 0u;
    uint8_t pb = 0u;
    uint8_t fn = 0u;
    hw_actuators_get_duties(&pa, &pb, &fn);

    bypass_dbg_printf(BYPASS_DBG_STATE_PREFIX "own=%s ocp=%d arm=%d pa=%u pb=%u fn=%u sw=%u cur=%d",
                      (s_owner == OWNER_HOST) ? "host" : ((s_owner == OWNER_FAILSAFE) ? "fs" : "idle"),
                      s_oc_latched ? 1 : 0,
                      hw_sensors_ocp_armed(now_ms) ? 1 : 0,
                      (unsigned)pa, (unsigned)pb, (unsigned)fn,
                      (unsigned)hw_actuators_get_switches(),
                      (int)hw_sensors_ocp_current_ma());
}

/* -----------------------------------------------------------------------------
 * Power-switch pad readback: SIO OE / OUT of the three PMOS gate drivers
 * -----------------------------------------------------------------------------
 * The `st` line's sw= and the uplink's status bits 3..5 report the byte the driver ACCEPTED; they
 * cannot say whether the SIO pad is still enabled as an output or what level it is holding. That is
 * the same gap the `pads` boot line closes for the three PWM pads, and it is answered from the two
 * unbuffered SIO registers the GPIO driver itself writes:
 *
 *   oe  = sio_hw->gpio_oe   bits GP28/GP22/GP9  -- expect 111 (all three drivers are outputs;
 *                                                  every gpio_set_dir(..., GPIO_OUT) is an OE_SET)
 *   out = sio_hw->gpio_out  bits GP28/GP22/GP9  -- expect to equal sw bit0/bit1/bit2 (each
 *                                                  gpio_put() in hw_actuators_apply() is one masked
 *                                                  SIO OUT_SET/OUT_CLR with the same bit test)
 *
 * Pin numbers come from pins.h and nowhere else (pump A GP28, pump B GP22, fan GP9). The digit order
 * in both fields is A/B/F, the same order the `pads` line uses for oe=. sw= is
 * hw_actuators_get_switches(), the last byte the driver accepted after masking to 0..7 - including
 * the failsafe (0x07) and trip (0x00) paths, which go through the same apply.
 *
 * Throttled: one line on CHANGE of (oe, out, sw) or once per second, whichever comes first, and
 * sampled from the 50 Hz telemetry tick so it costs a handful of register reads on the ticks that
 * do not emit. The first call always emits (sentinel state), so the boot state is on the wire before
 * any host frame. Text only: the frame path above is untouched and this adds no state to any
 * decision. */
static void bypass_emit_power_line(uint32_t now_ms) {
    uint32_t oe  = sio_hw->gpio_oe;
    uint32_t out = sio_hw->gpio_out;

    unsigned oe_a  = (unsigned)((oe  >> PIN_RP_PUMP_A_SWDRV) & 1u);
    unsigned oe_b  = (unsigned)((oe  >> PIN_RP_PUMP_B_SWDRV) & 1u);
    unsigned oe_f  = (unsigned)((oe  >> PIN_RP_FAN_SWDRV)    & 1u);
    unsigned out_a = (unsigned)((out >> PIN_RP_PUMP_A_SWDRV) & 1u);
    unsigned out_b = (unsigned)((out >> PIN_RP_PUMP_B_SWDRV) & 1u);
    unsigned out_f = (unsigned)((out >> PIN_RP_FAN_SWDRV)    & 1u);
    unsigned sw    = (unsigned)hw_actuators_get_switches();

    uint32_t state = (oe_a << 5) | (oe_b << 4) | (oe_f << 3)
                   | (out_a << 2) | (out_b << 1) | out_f | (sw << 6);
    if (state == s_pwr_state && (uint32_t)(now_ms - s_pwr_ms) < 1000u) {
        return;
    }
    s_pwr_state = state;
    s_pwr_ms    = now_ms;

    bypass_dbg_printf("pwr oe=%u%u%u out=%u%u%u sw=%u",
                      oe_a, oe_b, oe_f, out_a, out_b, out_f, sw);
}

/* The CDC FIFO survives a DTR drop. Drain it, but only an exact all-stop
   may take effect without a live link. In particular a queued run command
   must never touch the outputs, even briefly, or renew the control lease. */
static void handle_control(const bypass_ctrl_frame_t *ctrl, uint32_t now_ms, bool link_up) {
    const bool stop = frame_is_all_stop(ctrl);
    if (!link_up && !stop) {
        return;
    }

    /* An online sender is still alive when the latch refuses its command. */
    s_last_ctrl_ms = now_ms;
    if (s_oc_latched) {
        if (!stop) {
            ++s_oc_reject_n;
            if ((uint32_t)(now_ms - s_oc_reject_ms) >= 1000u) {
                s_oc_reject_ms = now_ms;
                bypass_dbg_printf("OC latch ACTIVE: frame rejected sw=%02X n=%u",
                                  (unsigned)ctrl->switches, (unsigned)s_oc_reject_n);
            }
            return;
        }
        s_oc_latched = false;
        oc_reset_streak();
        bypass_dbg_printf("OC latch cleared by all-stop seq=%02X", (unsigned)ctrl->seq);
    } else {
        if ((ctrl->switches & BYPASS_SW_OC_SELFTEST) != 0u) {
            s_oc_selftest = true;
            s_oc_selftest_ms = now_ms;
            bypass_dbg_printf("oc selftest arm %dMA not a real fault seq=%02X",
                              (int)BYPASS_OCP_SELFTEST_MA, (unsigned)ctrl->seq);
        }
        hw_actuators_apply(ctrl->pump_a_duty, ctrl->pump_b_duty, ctrl->fan_duty,
                           (uint8_t)(ctrl->switches & BYPASS_SW_HOST_MASK));
    }

    if (!link_up) {
        /* Only a stop can reach here offline. If the link already timed
           out under the latch, consume that handoff with all outputs off. */
        if (now_ms - s_host_gone_ms >= BYPASS_FAILSAFE_MS) {
            s_owner = OWNER_FAILSAFE;
        }
    } else if (s_owner != OWNER_HOST) {
        s_owner = OWNER_HOST;
        bypass_dbg_printf("host link up: outputs released to host");
    }
}

/* Keep the oldest possible next header on a bad XOR, even when only A5
   has arrived. Never split a valid frame on an A5 5A sequence/checksum. */
static void process_rx_byte_ctx(rx_parser_t *p, uint8_t byte, uint32_t now_ms) {
    if (p->idx == 0 && byte != BYPASS_CTRL_SYNC0) {
        return;
    }
    if (p->idx == 1 && byte != BYPASS_CTRL_SYNC1) {
        p->idx = byte == BYPASS_CTRL_SYNC0 ? 1u : 0u;
        return;
    }
    /* A5 cannot be a legal duty. The legacy switches byte may contain
       reserved bits, so a header there must wait for the XOR check. */
    if (p->idx > 2u && p->idx < offsetof(bypass_ctrl_frame_t, seq) &&
        p->buf[p->idx - 1u] == BYPASS_CTRL_SYNC0 && byte == BYPASS_CTRL_SYNC1) {
        p->idx = 2u;
        return;
    }
    /* A zero checksum after this reserved mask and sequence is ambiguous
       with the first byte of STOP after a truncated command. Prefer STOP. */
    if (p->idx == BYPASS_CTRL_FRAME_LEN - 1u && byte == 0 &&
        p->buf[offsetof(bypass_ctrl_frame_t, switches)] == BYPASS_CTRL_SYNC0 &&
        p->buf[offsetof(bypass_ctrl_frame_t, seq)] == BYPASS_CTRL_SYNC1) {
        p->idx = 2u;
    }
    p->buf[p->idx++] = byte;
    if (p->idx < BYPASS_CTRL_FRAME_LEN) {
        return;
    }

    const uint8_t expected = bypass_calc_xor_checksum(p->buf, BYPASS_CTRL_FRAME_LEN - 1u);
    if (expected == byte) {
        bypass_ctrl_frame_t ctrl;
        memcpy(&ctrl, p->buf, sizeof(ctrl));
        p->idx = 0;
        handle_control(&ctrl, now_ms, p->link_up);
        return;
    }

    static uint32_t s_chk_fail;
    static uint32_t s_chk_report_ms;
    ++s_chk_fail;
    if ((uint32_t)(now_ms - s_chk_report_ms) >= 1000u) {
        s_chk_report_ms = now_ms;
        bypass_dbg_printf("ctrl XOR fail exp=%02X got=%02X seq=%02X n=%u",
                          (unsigned)expected, (unsigned)byte, (unsigned)p->buf[6],
                          (unsigned)s_chk_fail);
    }

    p->idx = 0;
    for (unsigned i = 2; i < BYPASS_CTRL_FRAME_LEN; ++i) {
        if (p->buf[i] == BYPASS_CTRL_SYNC0 &&
            (i + 1 == BYPASS_CTRL_FRAME_LEN || p->buf[i + 1] == BYPASS_CTRL_SYNC1)) {
            p->idx = BYPASS_CTRL_FRAME_LEN - i;
            memmove(p->buf, p->buf + i, p->idx);
            break;
        }
    }
}
/* PROBE-REGION-END */

/**
 * @brief Read incoming control frames from the USB CDC interface.
 *
 * The core drives TinyUSB from a claimed user IRQ every 1 ms (USB.cpp:516-519 -> usbIRQ ->
 * tud_task()), gated by mutex_try_enter(&USB.mutex, nullptr) (USB.cpp:435), which bars only the
 * core's own USB.mutex holders. tud_cdc_read, tud_cdc_write, tud_cdc_write_flush and tud_task() re-enter the stack under
 * main: a real deadlock, not a skipped tick, because TinyUSB's internal _usbd_mutex (usbd.c:351)
 * is taken with an unbounded wait in tu_edpt_claim() (tusb.c:176; OSAL_TIMEOUT_WAIT_FOREVER =
 * UINT32_MAX, osal.h:41 -> mutex_enter_timeout_ms, osal_pico.h:91-93; OSAL_MUTEX_REQUIRED is 1
 * here: CFG_TUSB_OS OPT_OS_PICO, tusb_config.h:42). The IRQ reaches it via cdcd_xfer_cb
 * (cdc_device.c:498), main via tud_cdc_read -> _prep_out_transaction (cdc_device.c:159,104),
 * both through usbd.c:1307. So the mask keeps main out of that window and the shared CDC FIFOs
 * intact (tu_fifo_set_overwritable(&p_cdc->tx_ff, !dtr), cdc_device.c:418). Main-context core
 * entries all hold USB.mutex except HIDReady() (USB.cpp:524-533, unlocked tud_task at :529;
 * not called here). USB.mutex is C++-only and yield() is empty without USE_TINYUSB, so the mask is its equivalent here. ISR inventory: this pump + hw_sensors' flow IRQ; a frame is visible in 1 tick.
 */
static inline bool poll_serial_inputs(uint32_t now_ms) {
    if (!hwcc_usb_io_ready()) return false;
    /* Drain up to one control frame plus slack per iteration; the main loop is unthrottled */
    uint8_t chunk[16];
    uint32_t save = save_and_disable_interrupts();
    uint32_t n = tud_cdc_read(chunk, sizeof(chunk));
    const bool link_up = host_present();
    /* Preserve the exact FIFO boundary while the USB IRQ is masked. */
    if (!link_up) s_usb_parser.offline_bytes = n + tud_cdc_available();
    restore_interrupts(save);
    hwcc_usb_rx_progress(n);

    /* Finish draining already queued stops under the offline rules. Discard
       any incomplete frame before accepting bytes from the new connection. */
    if (!link_up) s_usb_parser.link_up = false;
    for (uint32_t i = 0u; i < n; i++) {
        if (s_usb_parser.offline_bytes) {
            --s_usb_parser.offline_bytes;
        } else if (!s_usb_parser.link_up) {
            s_usb_parser.idx = 0;
            s_usb_parser.link_up = true;
        }
        process_rx_byte_ctx(&s_usb_parser, chunk[i], now_ms);
    }
    return link_up;
}

/* The duty domain the wire promises and the ceiling the driver actually enforces are two constants in
   two headers, and the applied-duty bytes are only honest while they are the same number. Both are
   visible here, so this is a compile error rather than a note: widening ACTUATOR_DUTY_MAX_PERCENT
   without widening BYPASS_TELEM_DUTY_MAX_PERCENT would publish a clamped duty while the frame still
   claimed 0..100, and the other way round would let a duty the driver can hold overflow a byte. */
_Static_assert(ACTUATOR_DUTY_MAX_PERCENT == BYPASS_TELEM_DUTY_MAX_PERCENT,
               "bypass_duty_domain_must_match_between_driver_and_wire: the applied-duty bytes carry the driver's percent ceiling, so the two constants may not drift apart");

/**
 * @brief Emit 50 Hz periodic telemetry frame (every 20 ms).
 */
static inline void send_telemetry_50hz(uint32_t now_ms) {
    if ((now_ms - s_last_telem_ms) < 20u) {
        return;
    }
    s_last_telem_ms = now_ms;

    /* 1. Poll hardware sensors */
    hw_sensors_poll(now_ms);

    /* 2. Assemble 24-byte fixed telemetry frame */
    bypass_telemetry_frame_t frame;
    frame.sync0 = BYPASS_TELEM_SYNC0;
    frame.sync1 = BYPASS_TELEM_SYNC1;
    hw_sensors_fill_telemetry(&frame);

    /* Embed PMOS switch driver states into status_flags */
    uint8_t sw = hw_actuators_get_switches();
    if (sw & BYPASS_SW_PUMP_A) frame.status_flags |= BYPASS_STATUS_SW_PUMP_A;
    if (sw & BYPASS_SW_PUMP_B) frame.status_flags |= BYPASS_STATUS_SW_PUMP_B;
    if (sw & BYPASS_SW_FAN)    frame.status_flags |= BYPASS_STATUS_SW_FAN;

    /* The latch's only real-time channel. A trip while a host is connected is the case this is
       for: telemetry keeps flowing and every frame is being silently refused, which otherwise
       looks exactly like a healthy link. A trip during failsafe has no listener at all - there
       is no host to report to, and the bit only becomes visible when one reconnects. */
    if (s_oc_latched) frame.status_flags |= BYPASS_STATUS_OC_LATCHED;

    /* Owner token, Byte 19: an explicit STORE, never an OR. `frame` above is declared uninitialised and
       hw_sensors_fill_telemetry() writes only the fields the sampler owns (its one status_flags writer),
       so anything of the form `frame.owner |= ...` here would OR stack garbage into the wire.
       Read from s_owner - the single variable that says who holds the outputs - and deliberately NOT
       from tud_cdc_connected() and NOT from "a control frame arrived this tick": a board that has gone
       to its own host-loss fallback can have a live DTR and a last-command history, and either shortcut
       would then tell the operator it is obeying them. The mapping is total: any value that is neither
       host nor failsafe reads as boot/idle, and the _Static_asserts beside link_owner_t pin all three
       tokens, so no branch here can silently become the wrong number. */
    frame.owner = (s_owner == OWNER_HOST) ? (uint8_t)BYPASS_OWNER_HOST
              : (s_owner == OWNER_FAILSAFE) ? (uint8_t)BYPASS_OWNER_FAILSAFE
                                            : (uint8_t)BYPASS_OWNER_IDLE;

    /* Applied duties, Bytes 20..22: the READBACK, taken from the driver and from nothing else.
       hw_actuators_get_duties() hands back the percent hw_actuators_apply() stored after its own
       clamp to ACTUATOR_DUTY_MAX_PERCENT (100), so the domain here is percent 0..100 exactly like the
       state line's pa=/pb=/fn= and like downlink Byte 2..4 - never the PWM compare count, and never a
       copy of the command echo. Which is which, since both are on this frame: status_flags bit3..5 is
       the switch mask the driver last accepted (an echo of a COMMAND, one bit per load, no duty in
       it), and these three bytes are what the loads are being driven at right now. They can disagree
       with what the host believes it asked for, and that gap is the whole point of the widening: a
       board in host-loss fallback publishes 20/20/10 here while the host's own last command was
       something else, a latched board publishes 0/0/0 while the latch refuses every frame it
       receives, and a command above the driver's ceiling arrives here clamped rather than wrapped.
       Same store-not-OR discipline as frame.owner: these are explicit stores into a struct declared
       uninitialised, because hw_sensors_fill_telemetry() writes only the sampler's own fields. */
    uint8_t applied_pa = 0u;
    uint8_t applied_pb = 0u;
    uint8_t applied_fn = 0u;
    hw_actuators_get_duties(&applied_pa, &applied_pb, &applied_fn);
    frame.applied_pump_a_duty = applied_pa;
    frame.applied_pump_b_duty = applied_pb;
    frame.applied_fan_duty    = applied_fn;

    /* Calculate XOR checksum of Bytes 0..22 (the span is FRAME_LEN - 1, so it grew with the frame) */
    frame.chksum = bypass_calc_xor_checksum((const uint8_t *)&frame, BYPASS_TELEM_FRAME_LEN - 1);

    /* 3. Transmit via Native USB CDC.
     *    Masked for the same re-entrancy reason as the RX path; the IN transfer is armed
     *    here and its completion IRQ is simply serviced once PRIMASK is cleared. */
    uint32_t save = save_and_disable_interrupts();
    const bool connected = hwcc_usb_io_ready() && tud_cdc_connected();
    s_usb_tx_blocked = connected && tud_cdc_write_available() < BYPASS_TELEM_FRAME_LEN;
    if (connected && !s_usb_tx_blocked) {
        tud_cdc_write(&frame, BYPASS_TELEM_FRAME_LEN);
        tud_cdc_write_flush();
    }
    restore_interrupts(save);

    /* The 1 Hz bench state line, throttled inside its own emitter. Queued from this tick rather
       than from the unthrottled main loop so its rate does not depend on loop speed, and drained
       by the pump immediately below in the same tick. */
    bypass_emit_state_line(now_ms);

    /* SIO OE/OUT of the three power-switch pads, on change or 1 Hz (throttled inside). Same tick
       and same debug framing as the state line, after the telemetry frame. */
    bypass_emit_power_line(now_ms);

    /* Debug lines follow the telemetry frame in the same tick, so telemetry never waits behind
       a burst of text and each tick keeps a fixed 24-byte cadence on the wire. */
    if (hwcc_usb_io_ready()) bypass_dbg_pump();
}

/* =============================================================================
 * Hardware watchdog: the only recovery for a main context that stopped iterating
 * ============================================================================= */
/* Every host-loss criterion in this file is evaluated INSIDE the main loop, so a loop that stops
   reaching bypass_step() stops the 1 s link window, the 2 s control lease, the 2 ms OCP sample and
   the 1 Hz state line all at once - while the core's claimed 1 ms USB pump keeps running tud_task()
   from the IRQ (see poll_serial_inputs()'s header comment). The port stays enumerated, DTR stays
   asserted, the PWM compare registers and the three SWDRV GPIOs hold their last values, and the host
   reports a healthy link. Nothing in the protocol can express that state; only the silicon can end
   it. Guard only: one arm site, one feed site, no task, no thread, no ISR of its own, no second layer.
   THE ARITHMETIC, worst normal iteration of bypass_step() summed branch by branch (a tick that
   lands together with another is counted in full, nothing assumed away):
     hw_sensors_ocp_sample() at its OCP_SAMPLE_MS cadence (1 per 2 ms, its own define in
       hw_sensors.c). Its widest branch is the 1 s re-program branch of that function:
       ina219_configure() writes CONFIG+CAL then reads both back (two writes, two readbacks)
       = 6 transactions, then the CURRENT register read = 2 more; each transaction
       is bounded by I2C_TIMEOUT_US 500 through i2c_write_timeout_us() /
       i2c_read_timeout_us() (hardware/i2c.h:312,331) -> 8 x 500 = 4000 us. The 500 ms
       CONFIG+CAL re-verification (INA219_CAL_CHECK_MS; its two readbacks in the re-check branch) is
       4 + 2 = 6; the branches are exclusive (re-program / re-check) so 4000 us is widest.
     hw_sensors_poll() on the same iteration when the 20 ms telemetry tick also lands
       (send_telemetry_50hz() calls hw_sensors_poll()):
         MCP3204 3 x 3 bytes at SPI_ADC_HZ 1 MHz, spi_write_read_blocking()
           (mcp3204_read_raw(); hardware/spi.h:378 - NO timeout in the signature,
           which is precisely why the countdown exists)                3 x 26 us ~   80 us
         AHT21 at most one transaction per tick (poll_aht21())                      ~  500 us
         tach + flow, both 200 ms gated, register reads and one divide each         ~    2 us
     poll_serial_inputs(): 16-byte capped CDC read under PRIMASK + 16 parser bytes  ~   10 us
     telemetry assembly + XOR over 23 bytes, 24-byte write/flush, 1 Hz state line,
       bypass_dbg_pump() at BYPASS_DBG_MAXFRAMES 4 x 80 bytes                       ~   20 us
   Total ~ 4.6 ms, rounded up to 5 ms.
   50 ms is 10x that, so no legitimate iteration can bite - not even one where every slow branch
   above lands together. On the other side it is 20x below BYPASS_FAILSAFE_MS and 40x below
   BYPASS_CTRL_TIMEOUT_MS, so a reset lands before either acts. Two outcomes, no reset count or
   backoff, by design, host not told: (a) only feeding stops -> bypass_init() re-runs, control back,
   20/20/10 after its own 1 s; (b) stall re-hit after arming -> all-LOW reboot loop, never 20/20/10.
   pause_on_debug = true: a bench debugger halting the core must not be punished with a reset
   (hardware/watchdog.h:92). 50 ms is under the RP2040's 8388 ms ceiling (hardware/watchdog.h:78). */
#define BYPASS_WATCHDOG_TIMEOUT_MS  50u

/* -----------------------------------------------------------------------------
 * One-shot actuator pad readback (replaces the argument, not a behaviour)
 * -----------------------------------------------------------------------------
 * The 1 Hz state line and the uplink's applied bytes report what the driver STORES (pa/pb/fn/sw);
 * none of them can say what the pad is electrically doing. A pad left in SIO, a slice left stopped
 * and a later driver that re-muxed the pin all read exactly like a healthy command, which is the
 * gap the bench fell into: three actuator pins measured ~0.5 V - the signature of a floating pad -
 * in the same run where the frame that moved pump A had already reached all six writes in
 * hw_actuators_apply(). This line is printed ONCE, from init, after hw_sensors_init() has run, so
 * "did the firmware configure this pad, or did the board not carry it" is answered by the debug
 * stream instead of by a reading of the code:
 *   pa/pb/fn = <FUNCSEL>/<slice CSR.EN>   expect 4/1 (4 = GPIO_FUNC_PWM, 1 = counter running)
 *   oe       = <GPIO_OUT of GP28><GP22><GP9>   expect 111 (the three PMOS gate drivers driven)
 * FUNCSEL and CSR.EN are unbuffered registers - unlike CC/TOP, which latch at the next wrap - so
 * both report the value the driver actually left on the pin. Text only: no protocol byte moves, no
 * new state exists, and nothing here is read back into a decision.
 */
static inline unsigned pwm_slice_running(uint pin) {
    return (pwm_hw->slice[pwm_gpio_to_slice_num(pin)].csr & PWM_CH0_CSR_EN_BITS) ? 1u : 0u;
}

/**
 * @brief Initialize all hardware subsystems.
 */
static void bypass_init(void) {
    /* 1. Early shutdown of actuators (R7 early safe default) */
    hw_actuators_early_init();

    /* 2. Debug channel must exist before any driver reports a fault */
    bypass_dbg_init();

    /* Read the reset cause BEFORE arming, so this line can only ever describe the previous reset.
       Both predicates together, exactly as the core's own wdt helper pairs them: watchdog_caused_reboot()
       (hardware/watchdog.h:109) is any watchdog-driven reset - including the bootrom's watchdog_reboot()
       entry when a UF2 is dragged onto RPI-RP2 - and watchdog_enable_caused_reboot()
       (hardware/watchdog.h:128) adds the scratch[4] marker only watchdog_enable() leaves, so what this
       reports is "the loop stopped feeding". Debug TEXT only: no protocol bit is claimed - status
       bit6 keeps its spare-and-unwritten name in bypass_proto.h, and this line adds no write point
       anywhere - the 24-byte uplink and 8-byte downlink are untouched, and the line is 36 characters
       plus the forced newline, inside the 78-byte producer clamp. */
    if (watchdog_caused_reboot() && watchdog_enable_caused_reboot()) {
        bypass_dbg_printf("wdt reset: main loop stopped feeding");
    }

    /* Armed here, after the safe state exists and before the first bus transaction of init. Init's
       own worst case is bounded and small: ina219_configure() is 6 i2c transactions and
       aht21_init_sensor() up to 5 more, 11 x I2C_TIMEOUT_US 500 =
       5.5 ms, so arming above it cannot bite before the first feed at the tail of bypass_step() -
       which is reached microseconds after bypass_init() returns, the loop being unthrottled. */
    watchdog_enable(BYPASS_WATCHDOG_TIMEOUT_MS, true);

    /* 3. Initialize actuators and sensors */
    hw_actuators_init();
    hw_sensors_init();

    /* Printed here, after the last driver has run, because the claim is "no later peripheral took
       these six pads back" - a check inside hw_actuators_init() would only repeat what it just did.
       Expected text on a healthy board is exactly "pads pa=4/1 pb=4/1 fn=4/1 oe=111". */
    bypass_dbg_printf("pads pa=%u/%u pb=%u/%u fn=%u/%u oe=%u%u%u",
                      (unsigned)gpio_get_function(PIN_RP_PUMP_A_PWM), pwm_slice_running(PIN_RP_PUMP_A_PWM),
                      (unsigned)gpio_get_function(PIN_RP_PUMP_B_PWM), pwm_slice_running(PIN_RP_PUMP_B_PWM),
                      (unsigned)gpio_get_function(PIN_RP_FAN_PWM),    pwm_slice_running(PIN_RP_FAN_PWM),
                      gpio_get_dir(PIN_RP_PUMP_A_SWDRV),
                      gpio_get_dir(PIN_RP_PUMP_B_SWDRV),
                      gpio_get_dir(PIN_RP_FAN_SWDRV));

    bypass_dbg_printf("bypass up: CDC only, no uart, 25kHz pwm, 50Hz telem");

    uint32_t now = to_ms_since_boot(get_absolute_time());
    s_usb_parser       = (rx_parser_t){0};
    s_last_telem_ms    = now;

    /* The fallback window and the 1 Hz state line both start here rather than at t=0, so the
       failsafe engages a fixed 1 s after init whatever the boot-time clock looked like while the
       bootrom and stage2 were running, and the first state line is one second after that rather
       than immediately at enumeration. The armed-guard window does not appear here at all:
       hw_sensors.c owns that timestamp and is its only writer (hw_sensors_ocp_armed()). */
    s_host_gone_ms  = now;
    s_last_ctrl_ms  = now;
    s_state_ms      = now;
    s_unarm_ms      = now;
    s_oc_reject_ms  = now;
}

/**
 * @brief Single iteration of direct bypass control loop.
 */
static void bypass_step(void) {
    uint32_t now_ms = to_ms_since_boot(get_absolute_time());

    /* Direct low-latency serial reception, stamped with this same snapshot */
    const bool link_up = poll_serial_inputs(now_ms);

    /* Current sampling + failsafe, every iteration - not gated by the telemetry tick */
    bypass_safety_update(now_ms, link_up);

    /* 50 Hz telemetry sampling and broadcast */
    send_telemetry_50hz(now_ms);

    const hwcc_usb_recovery_action_t recovery = hwcc_usb_service_recovery(now_ms,
        s_owner == OWNER_FAILSAFE, s_usb_tx_blocked);
    if (recovery == HWCC_USB_DETACH) {
        s_usb_parser = (rx_parser_t){0};
        bypass_dbg_printf("usb stalled attempt=%u", (unsigned)hwcc_usb_attempts());
    } else if (recovery == HWCC_USB_RESTORED || recovery == HWCC_USB_EXHAUSTED) {
        bypass_dbg_printf("usb %s", recovery == HWCC_USB_RESTORED ? "tx restored" : "recovery exhausted");
    }

    /* The one and only feed site, at the tail of a COMPLETED iteration: reaching it is the whole
       claim, "poll_serial_inputs + bypass_safety_update + the telemetry tick all came back".
       watchdog_update() (hardware/watchdog.h:68) reloads the counter with the value watchdog_enable
       stored (hardware_watchdog/watchdog.c:26-28) - one register write, no branch, no timing role:
       this is a guard, not a timer, and nothing here waits on it. */
    watchdog_update();
}

#if defined(ARDUINO)
void setup(void) {
    bypass_init();
}

void loop(void) {
    bypass_step();
}
#else
int main(void) {
    bypass_init();
    while (1) {
        bypass_step();
    }
    return 0;
}
#endif
