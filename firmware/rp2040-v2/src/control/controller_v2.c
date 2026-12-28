#include "controller_v2_internal.h"
#include "firmware_version.h"

#include <limits.h>
#include <string.h>

/* Software profile 2. Timing, gains and output levels require a board profile
 * with independent permission to drive the physical actuators. */
#define START_OBSERVE_MS 5000u
#define CHANNEL_SPINUP_MS 2000u
#define START_SPACING_MS 2000u
/* 20 steps from full duty to zero in two seconds. */
#define STOP_STEP_MS 100u
#define STOP_STEP_DUTY 5u
#define PUMP_SPINUP_MS 3000u
#define SPIN_WINDOW_MS 200u
/* Provisional load steps, in mA above the pre-enable total. Verify on each
 * board with its pumps and fan before using current as evidence of motion. */
#define PUMP_DELTA_MIN_MA 30
#define PUMP_DELTA_MAX_MA 500
#define FAN_DELTA_MIN_MA 20
#define FAN_DELTA_MAX_MA 300
#define AMBIENT_RECOVERY_MS 1000u
#define COOLING_RECOVERY_MS 5000u
#define COOLING_EXIT_STEP_MS 100u
#define COOLING_EXIT_STEP_DUTY 5u
#define COOLING_EXIT_WINDOW_MS (100u / COOLING_EXIT_STEP_DUTY * COOLING_EXIT_STEP_MS)
#define OVERHEAT_CENTI_C 5500
#define RECOVER_CENTI_C 5000
#define OCP_TRIP_MA 5000
#define REQUIRED_SAMPLES 2u
#define FAN_TARGET_CENTI_C 700
#define PUMP_START_DUTY 35u
#define FAN_START_DUTY 20u
#define PUMP_FALLBACK_DUTY 40u
#define FAN_FALLBACK_DUTY 35u
#define V2_TUNING_LEASE_MS 2500u

#define PUMP_SWITCHES 3u
#define FAN_SWITCH 4u
#define ALL_SWITCHES (PUMP_SWITCHES | FAN_SWITCH)
#define RECORD_MASK (V2_RECORD_STOPPED | V2_RECORD_OCP | V2_RECORD_WAIT |       \
                     V2_RECORD_RUNNING | V2_RECORD_CURRENT_LOST | V2_RECORD_UNCERTAIN)

enum { FAN_OFF, FAN_WATCH, FAN_SPINUP, FAN_RETRY_WAIT, FAN_FAILED, FAN_RECOVERING };
enum { FAN_CAL_IDLE, FAN_CAL_SPIN, FAN_CAL_LOWER, FAN_CAL_WAIT_STOP, FAN_CAL_RAISE, FAN_CAL_READY, FAN_CAL_ABORTED };
enum { FAN_CAL_RUNS = 3 };

static bool fan_cal_active(const controller_v2_t *c)
{
    return c->fan_calibration.phase >= FAN_CAL_SPIN && c->fan_calibration.phase <= FAN_CAL_RAISE;
}

static void cancel_fan_calibration(controller_v2_t *c)
{
    if (fan_cal_active(c)) {
        c->fan_calibration.phase = FAN_CAL_ABORTED;
        c->fan_attempts = 0;
        c->fan_phase = FAN_OFF;
        c->fan_pi.recovery_samples = 0;
        c->slew_started = false;
    }
}

static const v2_tuning_t default_tuning = {
    .gains = {2000, 400, 2500, 500},
    .fan_target_centi_c = FAN_TARGET_CENTI_C,
    .maximum = {100, 100},
};

const v2_tuning_t *v2_saved_tuning(const controller_v2_t *c)
{
    return c->record.tuning_saved ? &c->record.tuning : &default_tuning;
}

const v2_tuning_t *controller_v2_tuning(const controller_v2_t *c)
{
    return c->tuning_active ? &c->trial_tuning : v2_saved_tuning(c);
}

static bool flow_window_valid(const v2_config_t *config, uint16_t stop_ms)
{
    /* One pulse at the target must arrive within the configured stop window.
     * The measured control range can be narrower than this theoretical bound. */
    const uint32_t window_ms = stop_ms ? stop_ms : V2_FLOW_MAX_AGE_MS;
    return (uint64_t)config->flow_target_ml_min * config->flow_k_ppl * window_ms > 60000000u;
}

static bool tuning_valid(const v2_tuning_t *t)
{
    if (t->fan_target_centi_c > 10000 ||
        (t->flow_stop_ms && (t->flow_stop_ms < 400 || t->flow_stop_ms > 3000)) ||
        t->water_count > V2_WATER_POINTS || t->fan_start_duty > 100 || t->fan_fault_duty > 100 ||
        (t->fan_retries != 0 && (t->minimum[1] == 0 || t->fan_start_duty < t->minimum[1] ||
                               t->fan_fault_duty < t->minimum[1] || t->fan_spinup_ms < 400 ||
                               t->fan_retry_ms < 200))) {
        return false;
    }
    for (unsigned loop = 0; loop < 2; ++loop) {
        if (t->minimum[loop] > t->maximum[loop] || t->maximum[loop] > 100 ||
            (t->fan_retries && loop == 1 && (t->fan_start_duty > t->maximum[1] ||
                                              t->fan_fault_duty > t->maximum[1]))) {
            return false;
        }
    }
    for (unsigned i = 0; i < t->water_count; ++i) {
        if (t->water[i].temperature_centi_c > 10000 ||
            t->water[i].floor[0] > t->maximum[0] || t->water[i].floor[1] > t->maximum[1] ||
            (i && (t->water[i].temperature_centi_c <= t->water[i - 1].temperature_centi_c ||
                   t->water[i].floor[0] < t->water[i - 1].floor[0] ||
                   t->water[i].floor[1] < t->water[i - 1].floor[1]))) {
            return false;
        }
    }
    return true;
}

static bool zero_rom(const uint8_t rom[8])
{
    static const uint8_t zero[8];
    return memcmp(rom, zero, sizeof(zero)) == 0;
}

static bool valid_rom(const uint8_t rom[8])
{
    uint8_t crc = 0;
    for (size_t i = 0; i < 7; ++i) {
        crc ^= rom[i];
        for (unsigned bit = 0; bit < 8; ++bit) {
            crc = (crc >> 1) ^ ((crc & 1u) ? 0x8Cu : 0u);
        }
    }
    return rom[0] == 0x28u && crc == rom[7];
}

bool v2_config_valid(const v2_config_t *config)
{
    if (config->flow_target_ml_min == 0 || config->flow_target_ml_min > 30000 ||
        config->flow_k_ppl == 0 || config->flow_k_ppl > 100000 ||
        (config->ambient_preferred != V2_AMBIENT_AHT21 &&
         config->ambient_preferred != V2_AMBIENT_DS18B20)) {
        return false;
    }
    for (size_t i = 0; i < V2_TEMPERATURE_COUNT; ++i) {
        if (config->temperature_offset_centi_c[i] < -2000 ||
            config->temperature_offset_centi_c[i] > 2000) {
            return false;
        }
    }
    for (size_t i = 0; i < 4; ++i) {
        if (zero_rom(config->probe_rom[i])) {
            continue;
        }
        if (!valid_rom(config->probe_rom[i])) {
            return false;
        }
        for (size_t j = 0; j < i; ++j) {
            if (memcmp(config->probe_rom[i], config->probe_rom[j], 8) == 0) {
                return false;
            }
        }
    }
    return true;
}

bool v2_record_valid(const v2_record_t *record)
{
    if (record->standby_id && (record->flags != V2_RECORD_STOPPED || !record->config.revision)) {
        return false;
    }
    if ((record->flags & ~RECORD_MASK) ||
        ((record->flags & V2_RECORD_RUNNING) && record->flags != V2_RECORD_RUNNING) ||
        ((record->flags & V2_RECORD_CURRENT_LOST) && !(record->flags & V2_RECORD_WAIT)) ||
        !v2_temperature_curves_valid(record) ||
        (record->tuning_saved && (!record->config.revision || !tuning_valid(&record->tuning)))) {
        return false;
    }
    if (record->config.revision != 0) {
        return v2_config_valid(&record->config);
    }
    /* Revision zero may have a durable safety state before first configuration. */
    return !(record->flags & V2_RECORD_RUNNING);
}

bool v2_persist_record(controller_v2_t *c, const v2_record_t *record)
{
    c->storage_error = !c->ops.commit || !c->ops.commit(c->ops.context, record);
    if (c->storage_error) {
        c->status.flags |= V2_FLAG_STORAGE_ERROR;
        return false;
    }
    c->record = *record;
    c->status.flags &= (uint16_t)~V2_FLAG_STORAGE_ERROR;
    return true;
}

static void drive(controller_v2_t *c, const v2_output_t *output)
{
    if (c->ops.apply) {
        c->ops.apply(c->ops.context, output);
    }
    c->status.applied = *output;
}

static bool outputs_off(const v2_output_t *output)
{
    return !output->switches && !output->duty[0] && !output->duty[1] && !output->duty[2];
}

static void cut_power(controller_v2_t *c)
{
    static const v2_output_t off;
    drive(c, &off);
    c->ramping_off = 0;
    c->stopping = false;
    c->status.pump_loop = V2_LOOP_OFF;
    c->status.fan_loop = V2_LOOP_OFF;
    c->cooling_exiting = false;
    c->fan_phase = FAN_OFF;
    c->fan_attempts = 0;
    c->fan_tach_lost = false;
    c->status.water_floor_valid = false;
    cancel_fan_calibration(c);
}

static bool current_valid(const controller_v2_t *c)
{
    return c->inputs.current.quality == V2_VALID && c->inputs.current.seq != 0;
}

static bool current_over_limit(int32_t raw_ma)
{
    return raw_ma <= -OCP_TRIP_MA || raw_ma >= OCP_TRIP_MA;
}

static bool current_safe(const controller_v2_t *c)
{
    return current_valid(c) && !current_over_limit(c->inputs.current.raw_ma) && c->ocp_samples == 0;
}

static bool water_ready(const controller_v2_t *c, unsigned index)
{
    return c->status.temperature[index].quality == V2_VALID;
}

static bool flow_ready(const controller_v2_t *c)
{
    return c->inputs.flow.quality == V2_VALID && c->inputs.flow.ml_min != 0;
}

static void report_state(controller_v2_t *c)
{
    const uint8_t record = c->record.flags;
    if (record & V2_RECORD_OCP) {
        c->status.output_state = V2_OUTPUT_OCP;
    } else if (record & V2_RECORD_STOPPED) {
        c->status.output_state = V2_OUTPUT_STOPPED;
    } else if ((record & V2_RECORD_WAIT) || !c->output_enabled || c->storage_error) {
        c->status.output_state = V2_OUTPUT_WAITING;
    } else if (c->launched && !c->waiting_first_sample && c->power.stage == CHECK_COMPLETE) {
        c->status.output_state = V2_OUTPUT_RUNNING;
    } else {
        c->status.output_state = V2_OUTPUT_CHECKING;
    }

    c->status.flags = 0;
    if (current_valid(c)) {
        c->status.flags |= V2_FLAG_CURRENT_READY;
    }
    if (record & V2_RECORD_OCP) {
        c->status.flags |= V2_FLAG_OCP;
    }
    if (record & V2_RECORD_CURRENT_LOST) {
        c->status.flags |= V2_FLAG_CURRENT_LOST;
    }
    if (c->cooling) {
        c->status.flags |= V2_FLAG_FORCE_COOLING;
    }
    if (c->launched && (!c->observing_startup || c->pump_pi.settled) &&
        (c->status.applied.switches & PUMP_SWITCHES) && !flow_ready(c)) {
        c->status.flags |= V2_FLAG_NO_FLOW;
    }
    if (!water_ready(c, V2_TEMP_WATER_IN) || !water_ready(c, V2_TEMP_WATER_OUT)) {
        c->status.flags |= V2_FLAG_WATER_INCOMPLETE;
    }
    if (c->storage_error) {
        c->status.flags |= V2_FLAG_STORAGE_ERROR;
    }
    if (record & V2_RECORD_STOPPED) {
        c->status.flags |= V2_FLAG_STOPPED;
    }
    if (c->fan_phase == FAN_FAILED) c->status.flags |= V2_FLAG_FAN_STALL;
    if (c->fan_tach_lost) c->status.flags |= V2_FLAG_FAN_TACH_LOST;
}

static void reset_loops(controller_v2_t *c)
{
    /* A mode change resets the integral, not this run's loss-of-flow history. */
    c->pump_pi = (v2_pi_state_t){.settled = c->launched && c->pump_pi.settled};
    c->fan_pi = (v2_pi_state_t){0};
    c->automatic_ambient = V2_AMBIENT_NONE;
    c->slew_started = false;
}

void v2_cancel_tuning(controller_v2_t *c)
{
    if (c->tuning_active) {
        c->tuning_active = false;
        reset_loops(c);
    }
}

void v2_revoke(controller_v2_t *c)
{
    v2_cancel_tuning(c);
    cancel_fan_calibration(c);
    if (c->grant_id != 0) {
        c->status.mode = V2_BOARD_AUTO;
        reset_loops(c);
    }
    c->grant_id = 0;
    c->host_has_target = false;
    c->host_target = (v2_output_t){0};
}

static uint64_t standby_build(void)
{
    return ((uint64_t)V2_FIRMWARE_MAJOR << 48) | ((uint64_t)V2_FIRMWARE_MINOR << 32) |
           ((uint64_t)V2_FIRMWARE_PATCH << 16) | V2_FIRMWARE_VARIANT;
}

static bool park(controller_v2_t *c, uint8_t flags)
{
    /* A trip during an operator stop must retain both reasons. */
    if (c->stopping && c->power.state != POWER_PREPARED) flags |= V2_RECORD_STOPPED;
    if (c->ops.mark_stop) c->ops.mark_stop(flags);
    cut_power(c);
    c->launched = false;
    c->observing_startup = false;
    c->waiting_first_sample = false;
    v2_revoke(c);
    c->status.mode = V2_BOARD_AUTO;
    reset_loops(c);
    c->local_target = (v2_output_t){0};
    c->power.stage = CHECK_IDLE;
    c->record.standby_id = 0;
    if (flags == V2_RECORD_STOPPED && c->power.state == POWER_STANDBY) {
        c->record.standby_id = c->power.shutdown_id;
        c->record.standby_device = c->device_id;
        c->record.standby_build = standby_build();
        c->power.stop_reason = STOP_PC;
    } else {
        c->power.state = POWER_NORMAL;
        c->power.shutdown_id = 0;
        if (flags & V2_RECORD_OCP) c->power.stop_reason = STOP_OVERCURRENT;
        else if (flags & V2_RECORD_CURRENT_LOST) c->power.stop_reason = STOP_CURRENT_LOST;
    }
    if (c->ops.start_attempts) c->ops.start_attempts(false);
    /* Keep the stop in RAM even when committing fails. */
    c->record.flags = flags;
    const v2_record_t candidate = c->record;
    const bool saved = v2_persist_record(c, &candidate);
    report_state(c);
    return saved;
}

static bool arm(controller_v2_t *c)
{
    v2_record_t candidate = c->record;
    if (c->ops.start_attempts && c->ops.start_attempts(true) >= 3u) {
        c->power.stop_reason = STOP_RESET_LIMIT;
        (void)park(c, V2_RECORD_WAIT);
        return false;
    }
    candidate.flags = V2_RECORD_RUNNING;
    candidate.standby_id = 0;
    if (!v2_persist_record(c, &candidate)) {
        c->power.stop_reason = STOP_STORAGE;
        report_state(c);
        return false;
    }
    memset(c->power.delta_ma, 0, sizeof(c->power.delta_ma));
    c->power.awaiting_safe_current = c->cooling;
    c->power.unsafe_since_ms = c->now_ms;
    c->power.passed = 0;
    c->power.stalled = 0;
    c->power.invalid = 0;
    c->power.stage = CHECK_PUMP_A;
    c->power.current_seq = c->inputs.current.seq;
    c->power.flow_seq = c->inputs.flow.seq;
    c->launched = true;
    c->observing_startup = true;
    c->waiting_first_sample = true;
    c->launch_ms = c->now_ms;
    c->status.mode = V2_BOARD_AUTO;
    reset_loops(c);
    report_state(c);
    /* The next foreground sample refreshes the current after flash sync. */
    return true;
}

static uint8_t normalize_quality(uint8_t quality, uint32_t age, uint32_t seq, uint32_t max_age)
{
    if (quality > V2_DISPLAY_ESTIMATE) {
        return V2_INVALID;
    }
    if (quality == V2_VALID) {
        if (seq == 0) {
            return V2_WAITING;
        }
        if (age > max_age) {
            return V2_EXPIRED;
        }
    }
    return quality;
}

static void read_samples(controller_v2_t *c, const v2_inputs_t *inputs)
{
    c->inputs = *inputs;
    c->inputs.current.quality = normalize_quality(inputs->current.quality, inputs->current.age_ms,
                                                   inputs->current.seq, V2_CURRENT_MAX_AGE_MS);
    const uint16_t flow_stop_ms = controller_v2_tuning(c)->flow_stop_ms;
    c->inputs.flow.quality = normalize_quality(inputs->flow.quality, inputs->flow.age_ms,
        inputs->flow.seq, flow_stop_ms ? flow_stop_ms : V2_FLOW_MAX_AGE_MS);
    if (inputs->current.seq == 0) {
        c->inputs.current.age_ms = UINT32_MAX;
    }
    /* The GPIO interrupt and the output callback share the same wrapping clock.
     * Only compare in the short startup window, before half a timer period. */
    const uint32_t since_enable = inputs->flow.edge_us - c->power.launch_us;
    const bool pre_enable = c->ops.now_us
        ? since_enable == 0 || since_enable > INT32_MAX
        : inputs->flow.age_ms >= c->now_ms - c->launch_ms;
    if (inputs->flow.seq == 0) {
        c->inputs.flow.age_ms = UINT32_MAX;
    } else if (c->launched && (inputs->flow.seq == c->power.flow_seq ||
               (c->observing_startup && pre_enable))) {
        /* A long configured freshness window must not carry pre-start flow
         * into the new control run. */
        c->power.flow_seq = inputs->flow.seq;
        if (c->inputs.flow.quality == V2_VALID) c->inputs.flow.quality = V2_EXPIRED;
    } else if (c->launched) {
        c->power.flow_seq = 0;
    }
    for (size_t i = 0; i < V2_TEMPERATURE_COUNT; ++i) {
        v2_temp_t sample = inputs->temperature[i];
        sample.quality = normalize_quality(sample.quality, sample.age_ms, sample.seq,
                                           V2_TEMP_MAX_AGE_MS);
        if (sample.seq == 0) {
            sample.age_ms = UINT32_MAX;
        } else {
            const int32_t adjusted = i < V2_WATER_PROBE_COUNT && c->record.water_curve[i].raw_max
                ? v2_water_temperature(&c->record.water_curve[i], sample.value)
                : (int32_t)sample.value + c->record.config.temperature_offset_centi_c[i];
            if (adjusted < INT16_MIN || adjusted > INT16_MAX) {
                sample.quality = V2_INVALID;
            } else {
                sample.value = (int16_t)adjusted;
            }
        }
        c->status.temperature[i] = sample;
    }
}

static void update_current_protection(controller_v2_t *c)
{
    const bool valid = current_valid(c);
    const bool new_sample = valid && c->inputs.current.seq != c->last_current_seq;
    /* Check the gap before a recovered sample replaces the last valid timestamp. */
    const uint32_t checked_ms = new_sample ? c->now_ms - c->inputs.current.age_ms : c->now_ms;
    const bool timed_out = !c->saw_current ||
                           checked_ms - c->last_healthy_current_ms > V2_CURRENT_MAX_AGE_MS;
    if (!valid || timed_out) {
        c->ocp_samples = 0;
    }
    if (c->launched && timed_out) {
        (void)park(c, V2_RECORD_WAIT | V2_RECORD_CURRENT_LOST);
    }
    if (new_sample) {
        c->last_current_seq = c->inputs.current.seq;
        c->saw_current = true;
        c->last_healthy_current_ms = checked_ms;
        if (current_over_limit(c->inputs.current.raw_ma)) {
            if (c->ocp_samples < REQUIRED_SAMPLES) ++c->ocp_samples;
        } else {
            c->ocp_samples = 0;
        }
        if (c->ocp_samples >= REQUIRED_SAMPLES && !(c->record.flags & V2_RECORD_OCP)) {
            const uint8_t reasons = c->record.flags & (V2_RECORD_STOPPED | V2_RECORD_WAIT |
                                                      V2_RECORD_CURRENT_LOST);
            (void)park(c, reasons | V2_RECORD_OCP);
        }
    }
}

static int32_t safety_temperature(const controller_v2_t *c, unsigned index)
{
    const int16_t calibrated = c->status.temperature[index].value;
    const int16_t raw = c->inputs.temperature[index].value;
    return raw > calibrated ? raw : calibrated;
}

static bool control_available(const controller_v2_t *c)
{
    return !c->stopping && c->status.output_state == V2_OUTPUT_RUNNING;
}

static bool fan_cal_safe(const controller_v2_t *c, const v2_fan_cal_spec_t *spec)
{
    return !c->power.stalled && !c->power.invalid && c->power.state != POWER_PREPARED &&
        c->status.mode == V2_BOARD_AUTO && control_available(c) &&
        current_safe(c) && !c->cooling && flow_ready(c) && (c->inputs.rpm_valid & FAN_SWITCH) &&
        water_ready(c, 0) && water_ready(c, 1) && safety_temperature(c, 0) < spec->max_water_centi_c &&
        safety_temperature(c, 1) < spec->max_water_centi_c;
}

static void step_fan_calibration(controller_v2_t *c)
{
    if (!fan_cal_active(c)) return;
    v2_fan_cal_t *cal = &c->fan_calibration;
    if (!fan_cal_safe(c, &cal->spec) || c->now_ms - cal->renewed_ms >= V2_TUNING_LEASE_MS) {
        cancel_fan_calibration(c);
        return;
    }
    const uint32_t elapsed = c->now_ms - cal->phase_ms;
    if (elapsed < cal->spec.dwell_ms) return;
    const bool rotating = c->inputs.rpm[2] != 0;
    switch (cal->phase) {
    case FAN_CAL_SPIN:
        if (!rotating) { cancel_fan_calibration(c); return; }
        cal->lowest_rotating = cal->duty;
        cal->duty -= cal->spec.step;
        cal->phase = FAN_CAL_LOWER;
        break;
    case FAN_CAL_LOWER:
        if (rotating && cal->duty != 0) {
            cal->lowest_rotating = cal->duty;
            cal->duty = cal->duty > cal->spec.step ? cal->duty - cal->spec.step : 0;
        } else {
            if (cal->lowest_rotating > cal->sustaining) cal->sustaining = cal->lowest_rotating;
            cal->duty = 0;
            cal->phase = FAN_CAL_WAIT_STOP;
        }
        break;
    case FAN_CAL_WAIT_STOP:
        if (rotating) {
            if (elapsed >= 3u * cal->spec.dwell_ms) cancel_fan_calibration(c);
            return;
        }
        cal->duty = cal->spec.step;
        cal->phase = FAN_CAL_RAISE;
        break;
    case FAN_CAL_RAISE:
        if (!rotating) {
            if (cal->duty == cal->spec.ceiling) { cancel_fan_calibration(c); return; }
            const unsigned next = (unsigned)cal->duty + cal->spec.step;
            cal->duty = next < cal->spec.ceiling ? (uint8_t)next : cal->spec.ceiling;
        } else {
            if (cal->duty > cal->starting) cal->starting = cal->duty;
            if (++cal->runs >= FAN_CAL_RUNS) {
                if (cal->starting < cal->sustaining) cal->starting = cal->sustaining;
                cal->phase = FAN_CAL_READY;
                c->fan_pi.recovery_samples = 0;
                c->slew_started = false;
            } else {
                cal->duty = cal->spec.ceiling;
                cal->phase = FAN_CAL_SPIN;
            }
        }
        break;
    default: return;
    }
    cal->phase_ms = c->now_ms;
}

static void update_cooling(controller_v2_t *c)
{
    const bool inlet = water_ready(c, V2_TEMP_WATER_IN);
    const bool outlet = water_ready(c, V2_TEMP_WATER_OUT);
    const int32_t a = safety_temperature(c, V2_TEMP_WATER_IN);
    const int32_t b = safety_temperature(c, V2_TEMP_WATER_OUT);
    if ((inlet && a > OVERHEAT_CENTI_C) || (outlet && b > OVERHEAT_CENTI_C)) {
        v2_cancel_tuning(c);
        c->cooling = true;
        c->cooling_exiting = false;
    }
    if (!c->cooling || !inlet || !outlet || a >= RECOVER_CENTI_C || b >= RECOVER_CENTI_C) {
        c->cooling_recovery = false;
    } else if (!c->cooling_recovery) {
        c->cooling_recovery = true;
        c->cooling_recovery_since_ms = c->now_ms;
    } else if (c->now_ms - c->cooling_recovery_since_ms >= COOLING_RECOVERY_MS) {
        c->cooling = false;
        c->cooling_recovery = false;
        c->cooling_exiting = c->launched && c->status.applied.switches != 0;
        c->cooling_exit_since_ms = c->now_ms;
        c->cooling_exit_step_ms = c->now_ms;
        reset_loops(c);
    }
}

static unsigned ambient_index(uint8_t source)
{
    return source == V2_AMBIENT_DS18B20 ? V2_TEMP_AMBIENT_PROBE : V2_TEMP_AHT21;
}

static void select_ambient(controller_v2_t *c)
{
    const uint8_t primary = c->record.config.ambient_preferred == V2_AMBIENT_DS18B20
                                ? V2_AMBIENT_DS18B20 : V2_AMBIENT_AHT21;
    const uint8_t backup = primary == V2_AMBIENT_AHT21 ? V2_AMBIENT_DS18B20 : V2_AMBIENT_AHT21;
    const v2_temp_t *preferred = &c->status.temperature[ambient_index(primary)];
    const bool backup_valid = c->status.temperature[ambient_index(backup)].quality == V2_VALID;
    c->status.ambient_preferred = primary;

    if (preferred->quality != V2_VALID) {
        c->ambient_recovering |= backup_valid || c->status.ambient_active == primary;
        c->ambient_recovery_samples = 0;
        c->ambient_last_seq = preferred->seq;
    } else if (c->ambient_recovering) {
        if (preferred->seq != c->ambient_last_seq) {
            c->ambient_last_seq = preferred->seq;
            if (c->ambient_recovery_samples == 0) {
                c->ambient_recovery_since_ms = c->now_ms;
            }
            if (c->ambient_recovery_samples < REQUIRED_SAMPLES) {
                ++c->ambient_recovery_samples;
            }
        }
        if (c->ambient_recovery_samples >= REQUIRED_SAMPLES &&
            c->now_ms - c->ambient_recovery_since_ms >= AMBIENT_RECOVERY_MS) {
            c->ambient_recovering = false;
        }
    }
    if (preferred->quality == V2_VALID && !c->ambient_recovering) {
        c->status.ambient_active = primary;
    } else {
        c->status.ambient_active = backup_valid ? backup : V2_AMBIENT_NONE;
    }
}

static float clamp_duty(float duty)
{
    if (duty < 0.0f) {
        return 0.0f;
    }
    return duty > 100.0f ? 100.0f : duty;
}

typedef struct {
    float kp;
    float ki;
    uint8_t startup;
    uint8_t fallback;
    uint8_t floor;
    uint8_t ceiling;
} loop_profile_t;

static uint8_t update_loop(v2_pi_state_t *loop, const loop_profile_t *profile,
                           float error, uint32_t now, bool starting, bool valid,
                           uint32_t first_seq, uint32_t second_seq, uint8_t applied,
                           bool applied_enabled, uint8_t previous_rate_limits, uint8_t *state)
{
    const bool changed = first_seq != loop->first_seq || second_seq != loop->second_seq;
    const bool use_startup = starting && !loop->settled;
    const uint8_t default_duty = use_startup ? profile->startup : profile->fallback;
    if (!valid) {
        loop->first_seq = first_seq;
        loop->second_seq = second_seq;
        loop->recovery_samples = 0;
        *state = use_startup ? V2_LOOP_STARTUP : V2_LOOP_FALLBACK;
        return default_duty;
    }
    if (changed) {
        loop->first_seq = first_seq;
        loop->second_seq = second_seq;
        if (loop->recovery_samples < REQUIRED_SAMPLES) {
            ++loop->recovery_samples;
            if (loop->recovery_samples == REQUIRED_SAMPLES) {
                loop->duty = applied_enabled ? applied : default_duty;
                loop->integral = (float)loop->duty - profile->kp * error;
                loop->updated_ms = now;
                loop->recovered_ms = now;
                loop->settled = true;
                *state = V2_LOOP_RECOVERY;
                return loop->duty;
            }
        } else {
            const uint32_t elapsed = now - loop->updated_ms;
            const float sec = (float)(elapsed < 2000u ? elapsed : 2000u) / 1000.0f;
            const float proportional = profile->kp * error;
            const float before_integration = proportional + loop->integral;
            /* Use the available headroom. A proportional jump past a limit leaves no
             * headroom for integration in that direction. */
            const float low_headroom = profile->floor - before_integration;
            const float high_headroom = profile->ceiling - before_integration;
            const float lower_increment = low_headroom < 0.0f ? low_headroom : 0.0f;
            const float upper_increment = high_headroom > 0.0f ? high_headroom : 0.0f;
            float increment = profile->ki * error * sec;
            if ((increment > 0.0f && (previous_rate_limits & 1u)) ||
                (increment < 0.0f && (previous_rate_limits & 2u))) increment = 0.0f;
            if (increment < lower_increment) increment = lower_increment;
            if (increment > upper_increment) increment = upper_increment;
            loop->integral += increment;
            loop->duty = (uint8_t)(clamp_duty(proportional + loop->integral) + 0.5f);
            loop->updated_ms = now;
        }
    }
    if (loop->recovery_samples < REQUIRED_SAMPLES) {
        *state = use_startup ? V2_LOOP_STARTUP : V2_LOOP_FALLBACK;
        return applied_enabled ? applied : default_duty;
    }
    *state = loop->updated_ms == loop->recovered_ms ? V2_LOOP_RECOVERY : V2_LOOP_CLOSED;
    return loop->duty;
}

static uint8_t water_floor(const v2_tuning_t *t, int32_t water, unsigned loop)
{
    if (!t->water_count) return 0;
    const v2_water_point_t *lower = &t->water[0];
    if (water <= lower->temperature_centi_c) return lower->floor[loop];
    for (unsigned i = 1; i < t->water_count; ++i) {
        const v2_water_point_t *upper = &t->water[i];
        if (water <= upper->temperature_centi_c) {
            const int32_t range = upper->temperature_centi_c - lower->temperature_centi_c;
            const int32_t offset = water - lower->temperature_centi_c;
            const int32_t change = upper->floor[loop] - lower->floor[loop];
            return (uint8_t)(lower->floor[loop] + (offset * change + range / 2) / range);
        }
        lower = upper;
    }
    return lower->floor[loop];
}

static uint8_t fan_recovery_floor(controller_v2_t *c, const v2_tuning_t *t)
{
    if (!(c->inputs.rpm_valid & FAN_SWITCH)) {
        c->fan_tach_lost = true;
        if (c->fan_phase == FAN_SPINUP) {
            c->fan_phase = FAN_RETRY_WAIT;
            c->fan_phase_ms = c->now_ms;
        }
        return c->fan_phase == FAN_FAILED ? t->fan_fault_duty : 0;
    }
    c->fan_tach_lost = false;
    if (c->inputs.rpm[2] != 0) {
        if (c->fan_attempts) {
            /* Resume the normal demand from the actual start or fault duty. */
            c->fan_phase = FAN_RECOVERING;
            c->slew_duty[1] = c->status.applied.duty[2];
        } else if (c->fan_phase != FAN_RECOVERING) {
            c->fan_phase = FAN_WATCH;
        }
        c->fan_attempts = 0;
        return 0;
    }
    const uint32_t elapsed = c->now_ms - c->fan_phase_ms;
    if (c->fan_phase == FAN_OFF ||
        (c->fan_phase == FAN_RETRY_WAIT && elapsed >= t->fan_retry_ms && c->fan_attempts < t->fan_retries)) {
        ++c->fan_attempts;
        c->fan_phase = FAN_SPINUP;
        c->fan_phase_ms = c->now_ms;
    } else if (c->fan_phase == FAN_WATCH || c->fan_phase == FAN_RECOVERING ||
               (c->fan_phase == FAN_SPINUP && elapsed >= t->fan_spinup_ms)) {
        c->fan_phase = c->fan_attempts >= t->fan_retries ? FAN_FAILED : FAN_RETRY_WAIT;
        c->fan_phase_ms = c->now_ms;
    } else if (c->fan_phase == FAN_RETRY_WAIT && c->fan_attempts >= t->fan_retries) {
        c->fan_phase = FAN_FAILED;
    }
    if (c->fan_phase == FAN_SPINUP) return t->fan_start_duty;
    if (c->fan_phase == FAN_FAILED) return t->fan_fault_duty;
    return 0;
}

static uint8_t automatic_duty(controller_v2_t *c, const v2_tuning_t *t, unsigned loop,
                              const loop_profile_t *profile, uint8_t target, bool feedback,
                              uint8_t applied, uint32_t elapsed_ms)
{
    if (feedback && target > profile->ceiling) target = profile->ceiling;
    if (target < profile->floor) target = profile->floor;
    const float previous = c->slew_started ? c->slew_duty[loop] : applied;
    float duty = target;
    if (feedback) {
        const float up = (float)t->rise_pct_s[loop] * elapsed_ms / 1000.0f;
        if (t->rise_pct_s[loop] && duty > previous + up) {
            duty = previous + up;
            c->status.rate_limits |= (uint8_t)(1u << (2u * loop));
        }
    }
    const bool recovering_fan = loop == 1 && c->fan_phase == FAN_RECOVERING;
    if (feedback || recovering_fan) {
        const float down = (float)t->fall_pct_s[loop] * elapsed_ms / 1000.0f;
        if (t->fall_pct_s[loop] && duty < previous - down) {
            duty = previous - down;
            c->status.rate_limits |= (uint8_t)(2u << (2u * loop));
        } else if (recovering_fan) {
            c->fan_phase = FAN_WATCH;
        }
    }
    if (duty < profile->floor) duty = profile->floor;
    c->slew_duty[loop] = duty;
    return (uint8_t)(duty + 0.5f);
}

static v2_output_t automatic_output(controller_v2_t *c, uint8_t previous_rate_limits)
{
    const v2_tuning_t *t = controller_v2_tuning(c);
    loop_profile_t pump = {t->gains[0] / 100000.0f, t->gains[1] / 100000.0f,
        PUMP_START_DUTY, PUMP_FALLBACK_DUTY, t->minimum[0], t->maximum[0]};
    loop_profile_t fan = {t->gains[2] / 100000.0f, t->gains[3] / 100000.0f,
        FAN_START_DUTY, FAN_FALLBACK_DUTY, t->minimum[1], t->maximum[1]};
    int32_t hottest = INT32_MIN;
    for (unsigned i = 0; i < V2_WATER_PROBE_COUNT; ++i) {
        if (water_ready(c, i) && safety_temperature(c, i) > hottest) hottest = safety_temperature(c, i);
    }
    if (hottest != INT32_MIN) {
        const uint8_t pump_floor = water_floor(t, hottest, 0);
        const uint8_t fan_floor = water_floor(t, hottest, 1);
        c->status.water_floor[0] = pump_floor;
        c->status.water_floor[1] = fan_floor;
        if (pump.floor < pump_floor) pump.floor = pump_floor;
        if (fan.floor < fan_floor) fan.floor = fan_floor;
    }
    c->status.water_floor_valid = hottest != INT32_MIN && t->water_count != 0;
    const bool starting = c->observing_startup;
    const bool host_auto = c->status.mode == V2_HOST_AUTO;
    const bool use_host = host_auto && c->host_has_target;
    const v2_temp_t *water = &c->status.temperature[V2_TEMP_WATER_OUT];
    const uint8_t source = c->status.ambient_active;
    const v2_temp_t *ambient = &c->status.temperature[ambient_index(source)];
    if (c->automatic_ambient != source) {
        c->automatic_ambient = source;
        c->fan_pi = (v2_pi_state_t){.settled = c->fan_pi.settled};
    }

    const int64_t pump_error = (int64_t)c->record.config.flow_target_ml_min - c->inputs.flow.ml_min;
    const int32_t fan_error = (int32_t)water->value - ambient->value - t->fan_target_centi_c;
    const uint8_t a = c->status.applied.duty[0];
    const uint8_t b = c->status.applied.duty[1];
    const uint8_t switches = c->status.applied.switches;
    const uint8_t pump_duty = update_loop(&c->pump_pi, &pump, (float)pump_error, c->now_ms,
                                          starting, flow_ready(c), c->inputs.flow.seq, 0,
                                          a > b ? a : b, (switches & PUMP_SWITCHES) != 0, previous_rate_limits & 3u,
                                          &c->status.pump_loop);
    const uint8_t fan_duty = update_loop(&c->fan_pi, &fan, (float)fan_error, c->now_ms, starting,
                                         source != V2_AMBIENT_NONE && water->quality == V2_VALID,
                                         water->seq, ambient->seq, c->status.applied.duty[2],
                                         (switches & FAN_SWITCH) != 0, previous_rate_limits >> 2, &c->status.fan_loop);
    c->status.automatic_feedback[0] = pump_duty;
    c->status.automatic_feedback[1] = fan_duty;
    c->status.automatic_feedback_valid = true;
    v2_output_t target = {{pump_duty, pump_duty, fan_duty}, ALL_SWITCHES};
    if (use_host && c->pump_pi.recovery_samples >= REQUIRED_SAMPLES &&
        c->now_ms - c->host_seen_ms <= c->now_ms - c->pump_pi.recovered_ms) {
        target.duty[0] = c->host_target.duty[0];
        target.duty[1] = c->host_target.duty[1];
        target.switches = (target.switches & FAN_SWITCH) | (c->host_target.switches & PUMP_SWITCHES);
        c->status.pump_loop = target.switches & PUMP_SWITCHES ? V2_LOOP_CLOSED : V2_LOOP_OFF;
    } else if (host_auto && c->status.pump_loop == V2_LOOP_CLOSED) {
        c->status.pump_loop = V2_LOOP_RECOVERY;
    }
    if (use_host && c->fan_pi.recovery_samples >= REQUIRED_SAMPLES &&
        c->now_ms - c->host_seen_ms <= c->now_ms - c->fan_pi.recovered_ms) {
        target.duty[2] = c->host_target.duty[2];
        target.switches = (target.switches & PUMP_SWITCHES) | (c->host_target.switches & FAN_SWITCH);
        c->status.fan_loop = target.switches & FAN_SWITCH ? V2_LOOP_CLOSED : V2_LOOP_OFF;
    } else if (host_auto && c->status.fan_loop == V2_LOOP_CLOSED) {
        c->status.fan_loop = V2_LOOP_RECOVERY;
    }
    const uint32_t elapsed_ms = c->slew_started ? c->now_ms - c->slew_ms : 0;
    const bool pump_regulating = c->status.pump_loop == V2_LOOP_CLOSED || c->status.pump_loop == V2_LOOP_RECOVERY;
    const bool fan_regulating = c->status.fan_loop == V2_LOOP_CLOSED || c->status.fan_loop == V2_LOOP_RECOVERY;
    if (target.switches & PUMP_SWITCHES) {
        target.duty[0] = automatic_duty(c, t, 0, &pump, target.duty[0], pump_regulating, a, elapsed_ms);
        target.duty[1] = target.duty[0];
    }
    uint8_t recovery_floor = 0;
    if (!fan_cal_active(c) && t->fan_retries) {
        target.switches |= FAN_SWITCH;
        recovery_floor = fan_recovery_floor(c, t);
    }
    if (target.switches & FAN_SWITCH) {
        target.duty[2] = automatic_duty(c, t, 1, &fan, target.duty[2], fan_regulating,
                                       c->status.applied.duty[2], elapsed_ms);
        /* An unsuccessful start must not extend the pulse into the retry interval. */
        if (target.duty[2] < recovery_floor) target.duty[2] = recovery_floor;
    }
    c->slew_ms = c->now_ms;
    c->slew_started = true;
    if (fan_cal_active(c)) {
        target.duty[2] = c->fan_calibration.duty;
        target.switches |= FAN_SWITCH;
    }
    return target;
}

static void limit_cooling_exit(controller_v2_t *c, v2_output_t *target, bool manual)
{
    const bool step_due = c->now_ms - c->cooling_exit_step_ms >= COOLING_EXIT_STEP_MS;
    const uint8_t max_drop = step_due ? COOLING_EXIT_STEP_DUTY : 0;
    const uint8_t still_enabled = target->switches & c->status.applied.switches;
    uint8_t limited = 0;
    for (unsigned channel = 0; channel < 3; ++channel) {
        const uint8_t mask = (uint8_t)(1u << channel);
        /* Explicit off requests and safety trips keep their immediate path. */
        if (!(still_enabled & mask) || (manual && target->duty[channel] == 0)) {
            continue;
        }
        const uint8_t previous = c->status.applied.duty[channel];
        const uint8_t floor = previous > max_drop ? previous - max_drop : 0;
        if (target->duty[channel] < floor) {
            target->duty[channel] = floor;
            limited |= mask;
        }
    }
    if (step_due) {
        c->cooling_exit_step_ms = c->now_ms;
    }
    /* An automatic loop can hold the applied duty while it gathers feedback.
     * Keep limiting the handoff when its first effective target arrives later. */
    c->cooling_exiting = limited != 0 ||
        (!manual && c->now_ms - c->cooling_exit_since_ms < COOLING_EXIT_WINDOW_MS);
    if ((limited & PUMP_SWITCHES) && c->status.pump_loop == V2_LOOP_CLOSED) {
        c->status.pump_loop = V2_LOOP_RECOVERY;
    }
    if ((limited & FAN_SWITCH) && c->status.fan_loop == V2_LOOP_CLOSED) {
        c->status.fan_loop = V2_LOOP_RECOVERY;
    }
}

/* Only energized channels can coast down. A late poll takes one step,
 * and repeating the same target cannot advance or restart the timer. */
static void limit_stop(controller_v2_t *c, v2_output_t *target, bool manual)
{
    const v2_output_t *applied = &c->status.applied;
    for (unsigned i = 0; i < 3; ++i) {
        const uint8_t bit = (uint8_t)(1u << i);
        const bool enabled = (target->switches & bit) != 0;
        const uint8_t previous = applied->duty[i];
        /* Automatic regulation with the switch on has its own slew limits.
         * Manual PWM zero ramps while a direct switch-off is immediate. */
        const bool stop = manual ? enabled && !target->duty[i] : !enabled;
        if (!manual && !enabled) target->duty[i] = 0;
        if (!stop || !(applied->switches & bit) || !previous) {
            c->ramping_off &= (uint8_t)~bit;
            continue;
        }
        if (!(c->ramping_off & bit)) {
            c->ramping_off |= bit;
            c->stop_step_ms[i] = c->now_ms;
        }
        uint8_t duty = previous;
        if (c->now_ms - c->stop_step_ms[i] >= STOP_STEP_MS) {
            c->stop_step_ms[i] = c->now_ms;
            duty = previous > STOP_STEP_DUTY ? previous - STOP_STEP_DUTY : 0;
        }
        if (duty) {
            target->switches |= bit;
            target->duty[i] = duty;
        } else {
            c->ramping_off &= (uint8_t)~bit;
            target->duty[i] = 0;
        }
    }
}

static void apply_control(controller_v2_t *c)
{
    const uint8_t previous_rate_limits = c->status.rate_limits;
    c->status.rate_limits = 0;
    c->status.automatic_feedback_valid = false;
    if (!c->launched || !control_available(c)) {
        return;
    }
    const bool manual = c->status.mode == V2_LOCAL_MANUAL ||
                        (c->status.mode == V2_HOST_MANUAL && c->host_has_target);
    v2_output_t target;
    if (c->cooling) {
        target = (v2_output_t){{100u, 100u, 100u}, ALL_SWITCHES};
        c->status.pump_loop = V2_LOOP_OFF;
        c->status.fan_loop = V2_LOOP_OFF;
    } else if (c->status.mode == V2_LOCAL_MANUAL) {
        target = c->local_target;
        c->status.pump_loop = V2_LOOP_OFF;
        c->status.fan_loop = V2_LOOP_OFF;
    } else if (c->status.mode == V2_HOST_MANUAL && c->host_has_target) {
        target = c->host_target;
        c->status.pump_loop = V2_LOOP_OFF;
        c->status.fan_loop = V2_LOOP_OFF;
    } else {
        target = automatic_output(c, previous_rate_limits);
    }
    if (manual || c->cooling) {
        c->fan_phase = FAN_OFF;
        c->fan_attempts = 0;
        c->fan_tach_lost = false;
        c->slew_started = false;
        c->status.water_floor_valid = false;
    }
    if (c->cooling_exiting) {
        limit_cooling_exit(c, &target, manual);
    }
    limit_stop(c, &target, manual);
    /* Last arbitration step, including manual targets and forced cooling. */
    const uint8_t isolated = c->power.stalled | c->power.invalid;
    target.switches &= (uint8_t)~isolated;
    for (unsigned i = 0; i < 3; ++i) {
        if (isolated & (1u << i)) target.duty[i] = 0;
    }
    if (memcmp(&target, &c->status.applied, sizeof(target)) != 0) {
        drive(c, &target);
    }
}

void controller_v2_init(controller_v2_t *c, const v2_ops_t *ops, uint64_t device_id,
                        bool output_enabled, const v2_record_t *loaded, bool storage_error)
{
    *c = (controller_v2_t){0};
    c->ops = *ops;
    c->device_id = device_id;
    c->output_enabled = output_enabled;
    c->storage_error = storage_error;
    c->status.mode = V2_BOARD_AUTO;
    c->record.config.ambient_preferred = V2_AMBIENT_AHT21;
    bool discard_standby = false;
    if (loaded && v2_record_valid(loaded)) {
        c->record = *loaded;
        if (c->record.standby_id && (!device_id || c->record.standby_device != device_id ||
            c->record.standby_build != standby_build())) {
            discard_standby = true;
            c->record.standby_id = 0;
            c->record.standby_device = 0;
            c->record.standby_build = 0;
            if (c->ops.mark_stop) c->ops.mark_stop(V2_RECORD_STOPPED);
        }
    } else if (loaded) {
        c->storage_error = true;
    }
    if (!loaded && !storage_error) {
        c->record.config = (v2_config_t){.revision = 1, .flow_target_ml_min = 1500,
            .flow_k_ppl = 450, .ambient_preferred = V2_AMBIENT_AHT21};
        c->power.boot_reason = BOOT_FACTORY;
    }
    c->record.flags &= (uint8_t)~V2_RECORD_UNCERTAIN;
    const uint8_t flags = c->record.flags;
    if (flags & V2_RECORD_RUNNING) c->power.boot_reason = BOOT_INTERRUPTED;
    if (c->storage_error || (!c->record.config.revision && !flags)) {
        c->storage_error = true;
        c->power.stop_reason = STOP_STORAGE;
    } else if (flags & V2_RECORD_OCP) c->power.stop_reason = STOP_OVERCURRENT;
    else if (flags & V2_RECORD_CURRENT_LOST) c->power.stop_reason = STOP_CURRENT_LOST;
    else if (flags & V2_RECORD_WAIT) c->power.stop_reason = STOP_WAIT;
    else if (c->record.standby_id) {
        c->power.state = POWER_STANDBY;
        c->power.shutdown_id = c->record.standby_id;
        c->power.stop_reason = STOP_PC;
    } else if (flags & V2_RECORD_STOPPED) c->power.stop_reason = STOP_OPERATOR;
    c->status.ambient_preferred = c->record.config.ambient_preferred;
    v2_inputs_t waiting = {0};
    read_samples(c, &waiting);
    cut_power(c);
    if ((discard_standby || c->power.boot_reason == BOOT_FACTORY) && !v2_persist_record(c, &c->record)) {
        c->power.stop_reason = STOP_STORAGE;
    }
    report_state(c);
}

/* The preparation survives CDC disconnect. A low VBUS alone must never stop a pump. */
v2_result_t v2_power_control(controller_v2_t *c, uint8_t action, uint64_t id,
                             uint32_t revision, uint8_t mode, uint32_t grant)
{
    v2_power_t *p = &c->power;
    if (revision != c->record.config.revision) return V2_CONFIG_CONFLICT;
    if (!id || action > 1) return V2_BAD_PAYLOAD;
    if (c->stopping) return V2_STATE_BLOCKED;
    if (!action) {
        if (p->state != POWER_PREPARED || id != p->shutdown_id || !p->high) return V2_STATE_BLOCKED;
        /* Warm reboot: the host matched our ticket without a power interruption. */
        p->state = POWER_RESUMED;
        return V2_OK;
    }
    if (!p->available || !p->high || c->now_ms - p->edge_ms < 200u ||
        !control_available(c) || c->status.mode != mode ||
        c->grant_id != grant || p->state == POWER_PREPARED) return V2_STATE_BLOCKED;
    v2_revoke(c);
    c->status.mode = V2_BOARD_AUTO;
    c->local_target = (v2_output_t){0};
    reset_loops(c);
    p->shutdown_id = id;
    p->prepared_ms = c->now_ms;
    p->state = POWER_PREPARED;
    p->unexpected_loss = false;
    apply_control(c);
    return V2_OK;
}

static void begin_stop(controller_v2_t *c)
{
    if (c->stopping) return;
    /* A watchdog reset during the ramp must not restart the controller. */
    if (c->ops.mark_stop) c->ops.mark_stop(V2_RECORD_STOPPED);
    c->stopping = true;
    v2_revoke(c);
    c->status.mode = V2_BOARD_AUTO;
    c->status.pump_loop = c->status.fan_loop = V2_LOOP_OFF;
    c->status.automatic_feedback_valid = false;
    c->status.water_floor_valid = false;
    c->status.rate_limits = 0;
}

static bool step_stop(controller_v2_t *c)
{
    v2_output_t target = {0};
    limit_stop(c, &target, false);
    if (outputs_off(&target)) {
        if (c->power.state == POWER_PREPARED) c->power.state = POWER_STANDBY;
        const bool saved = park(c, V2_RECORD_STOPPED);
        if (!saved) c->power.stop_reason = STOP_STORAGE;
        return saved;
    }
    if (memcmp(&target, &c->status.applied, sizeof(target)) != 0) drive(c, &target);
    return true;
}

static void power_step(controller_v2_t *c)
{
    v2_power_t *p = &c->power;
    if (p->available != c->inputs.vbus_available || p->high != c->inputs.vbus_high) {
        if (p->available && !p->high && c->inputs.vbus_high) {
            p->last_low_ms = c->now_ms - p->edge_ms;
        }
        p->edge_ms = c->now_ms;
        if (p->available && p->high && !c->inputs.vbus_high && p->state != POWER_PREPARED) {
            p->unexpected_loss = true;
        }
        p->available = c->inputs.vbus_available;
        p->high = c->inputs.vbus_high;
    }
    if (c->stopping) return;
    if (p->state == POWER_PREPARED) {
        /* A single poll can cross both deadlines. Expiry wins an exact tie. */
        const uint32_t validity_ms = 120000u, low_ms = 3000u;
        if (p->available && !p->high && c->now_ms - p->edge_ms >= low_ms &&
            p->edge_ms - p->prepared_ms < validity_ms - low_ms) {
            begin_stop(c);
        } else if (c->now_ms - p->prepared_ms >= validity_ms) {
            p->state = POWER_EXPIRED;
            p->shutdown_id = 0;
        }
    } else if (p->state == POWER_STANDBY && p->available && p->high &&
               c->now_ms - p->edge_ms >= 200u && c->output_enabled && !c->storage_error &&
               c->record.flags == V2_RECORD_STOPPED && c->record.standby_id && current_safe(c)) {
        p->boot_reason = BOOT_USB;
        if (arm(c)) p->state = POWER_RESUMED;
    }
}

static void reset_delta_windows(v2_power_t *p, uint32_t now, uint32_t seq)
{
    p->delta_window_ms = now;
    p->delta_seq = seq;
    p->delta_sum_ma = 0;
    p->delta_samples = 0;
    p->delta_windows = 0;
}

static void begin_channel(controller_v2_t *c, uint8_t stage, bool keep_baseline)
{
    v2_power_t *p = &c->power;
    if (stage == CHECK_PUMP_A) {
        /* Only a pulse captured after physical pump enable can confirm circulation. */
        c->launch_ms = c->now_ms;
        c->observing_startup = true;
        p->flow_seq = c->inputs.flow.seq;
    }
    p->stage = stage;
    p->stage_ms = c->now_ms;
    /* After cutting a failed channel in this same step, the shunt still
     * includes its draw. The preceding baseline excludes that channel. */
    if (!keep_baseline) {
        p->baseline_ma = c->inputs.current.raw_ma;
        p->baseline_valid = c->inputs.current.age_ms < SPIN_WINDOW_MS;
    }
    reset_delta_windows(p, c->now_ms, c->inputs.current.seq);
    p->rpm_window_ms = c->inputs.rpm_window_ms;
    p->current_seq = c->inputs.current.seq;
    p->rpm_windows = 0;
    p->saw_valid_rpm = false;
}

/* A slow pump can keep the sequence active beyond the flow or cooling timer.
 * Re-evaluate only the permitted channels, after isolation, on every safe step. */
static void apply_startup_output(controller_v2_t *c)
{
    const v2_power_t *p = &c->power;
    const v2_tuning_t *t = v2_saved_tuning(c);
    uint8_t fan = t->fan_start_duty > FAN_START_DUTY ? t->fan_start_duty : FAN_START_DUTY;
    uint8_t pump = t->minimum[0] > PUMP_START_DUTY ? t->minimum[0] : PUMP_START_DUTY;
    if (pump > t->maximum[0]) pump = t->maximum[0];
    if (fan < t->minimum[1]) fan = t->minimum[1];
    if (fan > t->maximum[1]) fan = t->maximum[1];
    uint8_t enabled = p->passed;
    if (p->stage >= CHECK_PUMP_A && p->stage <= CHECK_FAN) {
        enabled |= (uint8_t)(1u << (p->stage - 1u));
    }
    enabled &= (uint8_t)~(p->invalid | p->stalled);
    const bool no_flow = !c->observing_startup && !flow_ready(c);
    v2_output_t target = {.switches = enabled};
    for (unsigned i = 0; i < 3; ++i) {
        const uint8_t bit = (uint8_t)(1u << i);
        if (!(enabled & bit)) continue;
        uint8_t duty = i == 2 ? fan : pump;
        if (no_flow && (bit & p->passed & PUMP_SWITCHES) && duty < PUMP_FALLBACK_DUTY) {
            duty = PUMP_FALLBACK_DUTY;
        }
        target.duty[i] = c->cooling ? 100u : duty;
    }
    if (c->cooling_exiting) limit_cooling_exit(c, &target, false);
    if (memcmp(&target, &c->status.applied, sizeof(target)) != 0) {
        /* Changes on an already running motor contaminate the shared shunt
         * for the rest of this stage. Tach evidence remains independent. */
        for (unsigned i = 0; i < 3; ++i) {
            if ((p->passed & (1u << i)) && target.duty[i] != c->status.applied.duty[i]) {
                c->power.baseline_valid = false;
            }
        }
        const bool first_enable = p->stage == CHECK_PUMP_A && !(c->status.applied.switches & PUMP_SWITCHES);
        drive(c, &target);
        if (first_enable && c->ops.now_us) c->power.launch_us = c->ops.now_us();
    }
}

static void check_current_window(controller_v2_t *c, unsigned channel)
{
    v2_power_t *p = &c->power;
    const v2_current_t *sample = &c->inputs.current;
    if (sample->seq == p->delta_seq || sample->age_ms >= SPIN_WINDOW_MS ||
        sample->age_ms >= c->now_ms - p->delta_window_ms) return;
    p->delta_seq = sample->seq;
    const uint32_t sample_ms = c->now_ms - sample->age_ms;
    const uint32_t interval = sample_ms - p->delta_window_ms;
    if (interval >= 2u * SPIN_WINDOW_MS) {
        /* A missed window cannot be recovered by replaying a single sample. */
        reset_delta_windows(p, sample_ms, sample->seq);
    }
    const int32_t delta = sample->raw_ma - p->baseline_ma;
    p->delta_sum_ma += delta;
    ++p->delta_samples;
    if (interval < SPIN_WINDOW_MS) return;

    const int32_t mean = p->delta_sum_ma / p->delta_samples;
    p->delta_ma[channel] = (int16_t)mean;
    const int32_t minimum = channel == 2 ? FAN_DELTA_MIN_MA : PUMP_DELTA_MIN_MA;
    const int32_t maximum = channel == 2 ? FAN_DELTA_MAX_MA : PUMP_DELTA_MAX_MA;
    /* A transient that has ended by the window boundary cannot qualify. */
    if (p->baseline_valid && p->delta_sum_ma >= minimum * p->delta_samples &&
        p->delta_sum_ma <= maximum * p->delta_samples &&
        delta >= minimum && delta <= maximum) {
        ++p->delta_windows;
    } else {
        p->delta_windows = 0;
    }
    p->delta_window_ms = sample_ms;
    p->delta_sum_ma = 0;
    p->delta_samples = 0;
}

static void check_startup(controller_v2_t *c)
{
    v2_power_t *p = &c->power;
    const bool safe = current_safe(c) &&
                      (!c->waiting_first_sample || c->inputs.current.seq != p->current_seq);
    /* Check the outstanding wait before a new safe sample can clear it,
     * including the wait for a fresh conversion after the flash write. */
    if (c->cooling && p->awaiting_safe_current &&
        c->now_ms - p->unsafe_since_ms > V2_CURRENT_MAX_AGE_MS) {
        (void)park(c, V2_RECORD_WAIT | V2_RECORD_CURRENT_LOST);
        return;
    }
    if (safe || !c->cooling) {
        p->awaiting_safe_current = false;
    } else if (!p->awaiting_safe_current) {
        p->awaiting_safe_current = true;
        p->unsafe_since_ms = c->now_ms;
    }
    if (c->waiting_first_sample) {
        if (!safe) return;
        c->waiting_first_sample = false;
        begin_channel(c, CHECK_PUMP_A, false);
        return;
    }
    if (p->stage == CHECK_FLOW) {
        if (!safe) return;
        const bool fresh = flow_ready(c) && c->inputs.flow.seq != p->flow_seq;
        if (!fresh && c->observing_startup) return;
        p->stage = CHECK_COMPLETE;
        if (c->ops.start_attempts) c->ops.start_attempts(false);
        report_state(c);
        apply_control(c);
        return;
    }
    const unsigned channel = p->stage - 1u;
    const uint8_t bit = (uint8_t)(1u << channel);
    const uint32_t window = c->inputs.rpm_window_ms;
    const bool isolated = ((p->invalid | p->stalled) & bit) != 0;
    const bool checking = !isolated && !(p->passed & bit);
    /* Only a pump with safe current may use the extra spin-up time. */
    const bool pump = p->stage == CHECK_PUMP_A || p->stage == CHECK_PUMP_B;
    const uint32_t timeout = pump && safe ? PUMP_SPINUP_MS : CHANNEL_SPINUP_MS;
    const uint32_t elapsed = c->now_ms - p->stage_ms;
    if (!safe) {
        p->rpm_windows = 0;
        reset_delta_windows(p, c->now_ms, c->inputs.current.seq);
    } else if (checking && elapsed <= timeout) {
        check_current_window(c, channel);
    }
    /* A first over-limit sample forbids passing, but the latest complete
     * tach window still determines why the motor was isolated. */
    if (checking) {
        const uint32_t interval = window - p->rpm_window_ms;
        /* A delayed poll can close a window that began before this motor was enabled. */
        const uint32_t duration = c->inputs.rpm_window_duration_ms;
        if (interval >= SPIN_WINDOW_MS && c->now_ms - window <= SPIN_WINDOW_MS &&
            window - p->stage_ms >= duration &&
            window - p->stage_ms >= SPIN_WINDOW_MS && window - p->stage_ms <= elapsed) {
            if (interval >= 2u * SPIN_WINDOW_MS) p->rpm_windows = 0;
            p->rpm_window_ms = window;
            p->saw_valid_rpm = (c->inputs.rpm_valid & bit) != 0;
            if (safe && elapsed <= timeout && p->saw_valid_rpm && c->inputs.rpm[channel] > 0 &&
                c->inputs.current.seq != p->current_seq) ++p->rpm_windows;
            else p->rpm_windows = 0;
            p->current_seq = c->inputs.current.seq;
        }
        /* A deliberate reduction in drive cannot qualify a new motor. */
        if (!c->stopping && (p->rpm_windows >= REQUIRED_SAMPLES || p->delta_windows >= REQUIRED_SAMPLES)) {
            p->passed |= bit;
        } else {
            if (elapsed < timeout) return;
            if (p->saw_valid_rpm && c->now_ms - p->rpm_window_ms <= 400u) p->stalled |= bit;
            else p->invalid |= bit;
            /* Isolation has a deadline even if the next channel must wait. */
            v2_output_t remaining = c->status.applied;
            remaining.switches &= (uint8_t)~bit;
            remaining.duty[channel] = 0;
            drive(c, &remaining);
            p->current_seq = c->inputs.current.seq;
        }
    }
    if (p->stage == CHECK_PUMP_B && !(p->passed & PUMP_SWITCHES)) {
        p->stop_reason = STOP_NO_PUMP;
        (void)park(c, V2_RECORD_WAIT);
    } else if (c->stopping) {
        return;
    } else if (p->stage == CHECK_PUMP_B) {
        p->stage = CHECK_FLOW;
    } else if (safe && elapsed >= START_SPACING_MS) {
        const bool just_cut = !isolated && !(p->passed & bit);
        /* A duty change on a healthy pump invalidates the pre-cut baseline.
         * Wait for the first conversion without the isolated load. */
        if ((isolated || (just_cut && !p->baseline_valid)) &&
            c->inputs.current.seq == p->current_seq) return;
        /* Stage numbers and channel bits are wire identifiers, not the start order. */
        begin_channel(c, p->stage == CHECK_PUMP_A ? CHECK_FAN : CHECK_PUMP_B, just_cut);
    }
}

void controller_v2_step(controller_v2_t *c, uint32_t now_ms, const v2_inputs_t *inputs)
{
    c->now_ms = now_ms;
    if (c->bootsel_pending) {
        v2_usb_service(c);
        return;
    }
    if (c->tuning_active && now_ms - c->trial_refreshed_ms >= V2_TUNING_LEASE_MS) {
        v2_cancel_tuning(c);
    }
    /* Only arming can reopen this window, even after a full uptime wrap. */
    if (c->observing_startup && now_ms - c->launch_ms >= START_OBSERVE_MS) {
        c->observing_startup = false;
    }
    read_samples(c, inputs);
    update_current_protection(c);
    update_cooling(c);
    select_ambient(c);
    if (c->grant_id && now_ms - c->leased_ms >= V2_LEASE_MS) {
        v2_revoke(c);
    }

    power_step(c);
    report_state(c);
    step_fan_calibration(c);
    if (c->stopping) {
        /* A stop cancels new starts, but cannot defer isolation or a safety trip. */
        if (c->power.stage >= CHECK_PUMP_A && c->power.stage <= CHECK_FAN) check_startup(c);
        if (c->stopping) (void)step_stop(c);
    } else if (!c->launched && c->status.output_state == V2_OUTPUT_CHECKING && current_safe(c)) {
        (void)arm(c);
    } else if (c->launched && c->power.stage != CHECK_COMPLETE) {
        check_startup(c);
        if (c->launched && !c->waiting_first_sample && current_safe(c) && c->power.stage != CHECK_COMPLETE) {
            apply_startup_output(c);
        }
    } else {
        apply_control(c);
    }
    report_state(c);
    v2_calibration_sample(c);
    v2_usb_service(c);
}

v2_result_t controller_v2_stop(controller_v2_t *c)
{
    c->power.state = POWER_NORMAL;
    c->power.shutdown_id = 0;
    c->power.stop_reason = STOP_OPERATOR;
    if (c->launched && !outputs_off(&c->status.applied)) {
        begin_stop(c);
        return step_stop(c) ? V2_OK : V2_SAVE_FAILED;
    }
    const uint8_t reasons = c->record.flags & (V2_RECORD_OCP | V2_RECORD_WAIT | V2_RECORD_CURRENT_LOST);
    return park(c, reasons | V2_RECORD_STOPPED) ? V2_OK : V2_SAVE_FAILED;
}

v2_result_t controller_v2_clear_ocp(controller_v2_t *c)
{
    if (!(c->record.flags & V2_RECORD_OCP) || !current_safe(c)) {
        return V2_STATE_BLOCKED;
    }
    v2_record_t candidate = c->record;
    candidate.flags = V2_RECORD_WAIT;
    cut_power(c);
    if (!v2_persist_record(c, &candidate)) {
        return V2_SAVE_FAILED;
    }
    report_state(c);
    return V2_OK;
}

v2_result_t controller_v2_start(controller_v2_t *c, bool confirm_uncertain)
{
    (void)confirm_uncertain; /* v2.0 compatibility byte */
    if (c->bootsel_pending || c->temperature_calibration.collecting ||
        !c->output_enabled || c->launched || c->record.config.revision == 0 ||
        (c->record.flags & V2_RECORD_OCP) || c->storage_error || !current_safe(c)) {
        return V2_STATE_BLOCKED;
    }
    c->power.boot_reason = BOOT_OPERATOR;
    c->power.state = POWER_NORMAL;
    c->power.shutdown_id = 0;
    return arm(c) ? V2_OK : V2_SAVE_FAILED;
}

v2_result_t controller_v2_request_bootsel(controller_v2_t *c)
{
    /* A saved stop can coexist with a latched overcurrent condition. */
    if (c->bootsel_pending || c->record.standby_id || !(c->record.flags & V2_RECORD_STOPPED) ||
        c->storage_error || c->launched || !outputs_off(&c->status.applied)) {
        return V2_STATE_BLOCKED;
    }
    c->bootsel_since_ms = c->now_ms;
    c->bootsel_pending = true;
    return V2_OK;
}

v2_result_t controller_v2_local_mode(controller_v2_t *c, bool enabled)
{
    if (!enabled) {
        if (c->status.mode != V2_LOCAL_MANUAL) {
            return V2_STATE_BLOCKED;
        }
        c->status.mode = V2_BOARD_AUTO;
        reset_loops(c);
    } else if (!control_available(c)) {
        return V2_STATE_BLOCKED;
    } else if (c->status.mode != V2_LOCAL_MANUAL) {
        v2_revoke(c);
        c->power.state = POWER_NORMAL;
        c->power.shutdown_id = 0;
        c->status.mode = V2_LOCAL_MANUAL;
        const uint8_t a = c->status.applied.duty[0];
        const uint8_t b = c->status.applied.duty[1];
        const uint8_t pump = a > b ? a : b;
        c->local_target = (v2_output_t){{pump, pump, c->status.applied.duty[2]},
                                        c->status.applied.switches};
    }
    apply_control(c);
    return V2_OK;
}

v2_result_t controller_v2_local_duty(controller_v2_t *c, bool fan, uint8_t duty)
{
    if (duty > 100) {
        return V2_BAD_PAYLOAD;
    }
    if (c->status.mode != V2_LOCAL_MANUAL || !control_available(c)) {
        return V2_STATE_BLOCKED;
    }
    const uint8_t switches = fan ? FAN_SWITCH : PUMP_SWITCHES;
    if (fan) {
        c->local_target.duty[2] = duty;
    } else {
        c->local_target.duty[0] = duty;
        c->local_target.duty[1] = duty;
    }
    c->local_target.switches &= (uint8_t)~switches;
    if (duty != 0) {
        c->local_target.switches |= switches;
    }
    apply_control(c);
    return V2_OK;
}

v2_result_t v2_acquire(controller_v2_t *c, uint8_t mode)
{
    if (mode != V2_HOST_MANUAL && mode != V2_HOST_AUTO) {
        return V2_BAD_PAYLOAD;
    }
    if (!control_available(c) || c->status.mode == V2_LOCAL_MANUAL ||
        c->power.state == POWER_PREPARED ||
        (mode == V2_HOST_AUTO && (c->power.stalled || c->power.invalid ||
                                  !flow_ready(c))) ||
        !current_valid(c) || c->grant_counter == UINT32_MAX) {
        return V2_STATE_BLOCKED;
    }
    v2_revoke(c);
    c->grant_id = ++c->grant_counter;
    c->status.mode = mode;
    c->leased_ms = c->now_ms;
    return V2_OK;
}

v2_result_t v2_release(controller_v2_t *c, uint32_t grant_id)
{
    if (grant_id == 0 || grant_id != c->grant_id) {
        return V2_WRONG_GRANT;
    }
    v2_revoke(c);
    apply_control(c);
    return V2_OK;
}

v2_result_t v2_targets(controller_v2_t *c, uint32_t grant_id, uint32_t revision,
                       uint32_t seen_seq, const v2_output_t *target)
{
    if (!grant_id || grant_id != c->grant_id || c->now_ms - c->leased_ms >= V2_LEASE_MS) {
        return V2_WRONG_GRANT;
    }
    if (!control_available(c) || !current_valid(c)) {
        return V2_STATE_BLOCKED;
    }
    if (revision != c->record.config.revision) {
        return V2_CONFIG_CONFLICT;
    }
    if (c->status.mode == V2_HOST_AUTO && target->duty[0] != target->duty[1]) {
        return V2_BAD_PAYLOAD;
    }
    if (seen_seq != 0 || c->status.mode == V2_HOST_AUTO) {
        bool fresh = false;
        for (size_t i = 0; seen_seq != 0 && i < V2_TELEMETRY_HISTORY; ++i) {
            const v2_telemetry_ref_t *entry = &c->telemetry[i];
            if (entry->seq == seen_seq && entry->sent &&
                c->now_ms - entry->captured_ms <= V2_REFERENCE_MAX_AGE_MS) {
                if (c->status.mode == V2_HOST_AUTO && entry->config_revision != revision) {
                    return V2_CONFIG_CONFLICT;
                }
                fresh = true;
                c->host_seen_ms = entry->captured_ms;
                break;
            }
        }
        if (!fresh) {
            return V2_STALE_DATA;
        }
    }
    c->host_target = *target;
    c->host_has_target = true;
    c->leased_ms = c->now_ms;
    apply_control(c);
    return V2_OK;
}

bool v2_maintenance_stopped(const controller_v2_t *c)
{
    return !c->record.standby_id && (c->record.flags & V2_RECORD_STOPPED) && outputs_off(&c->status.applied);
}

v2_result_t v2_set_tuning(controller_v2_t *c, uint8_t action, uint32_t revision, const v2_tuning_t *settings)
{
    if (!revision || revision != c->record.config.revision) return V2_CONFIG_CONFLICT;
    if (action == 2u) {
        v2_cancel_tuning(c);
        return V2_OK;
    }
    if (fan_cal_active(c)) return V2_STATE_BLOCKED;
    if (!tuning_valid(settings) || !flow_window_valid(&c->record.config, settings->flow_stop_ms)) {
        return V2_BAD_PAYLOAD;
    }
    if (action == 1u) {
        const v2_tuning_t *saved = v2_saved_tuning(c);
        if (settings->flow_stop_ms != saved->flow_stop_ms || settings->minimum[1] != saved->minimum[1] ||
            settings->fan_start_duty != saved->fan_start_duty || settings->fan_fault_duty != saved->fan_fault_duty ||
            settings->fan_retries != saved->fan_retries || settings->fan_spinup_ms != saved->fan_spinup_ms ||
            settings->fan_retry_ms != saved->fan_retry_ms) return V2_STATE_BLOCKED;
        if (c->status.mode != V2_BOARD_AUTO || !control_available(c) ||
            c->power.state == POWER_PREPARED || c->cooling || c->temperature_calibration.collecting) return V2_STATE_BLOCKED;
        uint8_t before[V2_TUNING_SIZE], proposed[V2_TUNING_SIZE];
        v2_tuning_encode(controller_v2_tuning(c), before);
        v2_tuning_encode(settings, proposed);
        if (memcmp(before, proposed, sizeof(before)) != 0) {
            /* Live tuning cannot change the fan restart policy or replenish its attempts. */
            reset_loops(c);
        }
        c->trial_tuning = *settings;
        c->trial_refreshed_ms = c->now_ms;
        c->tuning_active = true;
        return V2_OK;
    }
    if (action != 3u) return V2_BAD_PAYLOAD;
    if (revision == UINT32_MAX) return V2_CONFIG_CONFLICT;
    if (!v2_maintenance_stopped(c) || c->temperature_calibration.collecting) return V2_STATE_BLOCKED;
    v2_record_t candidate = c->record;
    candidate.tuning = *settings;
    candidate.tuning_saved = true;
    ++candidate.config.revision;
    return v2_persist_record(c, &candidate) ? V2_OK : V2_SAVE_FAILED;
}

v2_result_t v2_fan_calibration(controller_v2_t *c, uint32_t revision, const v2_fan_cal_spec_t *spec)
{
    if (!revision || revision != c->record.config.revision) return V2_CONFIG_CONFLICT;
    if (!spec) {
        cancel_fan_calibration(c);
        c->fan_calibration.phase = FAN_CAL_IDLE;
        return V2_OK;
    }
    if (!spec->step || spec->ceiling <= spec->step || spec->ceiling > controller_v2_tuning(c)->maximum[1] ||
        spec->dwell_ms < 400 || !spec->max_water_centi_c || spec->max_water_centi_c > RECOVER_CENTI_C) {
        return V2_BAD_PAYLOAD;
    }
    if (!fan_cal_safe(c, spec) || c->tuning_active || c->temperature_calibration.collecting) {
        return V2_STATE_BLOCKED;
    }
    if (fan_cal_active(c)) {
        const v2_fan_cal_spec_t *active = &c->fan_calibration.spec;
        if (spec->ceiling != active->ceiling || spec->step != active->step ||
            spec->dwell_ms != active->dwell_ms || spec->max_water_centi_c != active->max_water_centi_c) {
            return V2_STATE_BLOCKED;
        }
        c->fan_calibration.renewed_ms = c->now_ms;
    } else if (c->fan_calibration.phase != FAN_CAL_READY && c->fan_calibration.phase != FAN_CAL_ABORTED) {
        c->fan_calibration = (v2_fan_cal_t){
            .spec = *spec, .duty = spec->ceiling, .phase_ms = c->now_ms,
            .renewed_ms = c->now_ms, .phase = FAN_CAL_SPIN,
        };
        c->fan_phase = FAN_OFF;
        c->fan_attempts = 0;
        c->fan_tach_lost = false;
    }
    return V2_OK;
}

v2_result_t v2_write_config(controller_v2_t *c, v2_config_t *config)
{
    if (!v2_maintenance_stopped(c) || c->temperature_calibration.collecting) {
        return V2_STATE_BLOCKED;
    }
    if (config->revision != c->record.config.revision || config->revision == UINT32_MAX) {
        return V2_CONFIG_CONFLICT;
    }
    if (!v2_config_valid(config) || !flow_window_valid(config, v2_saved_tuning(c)->flow_stop_ms)) {
        return V2_BAD_PAYLOAD;
    }
    v2_record_t candidate = c->record;
    candidate.config = *config;
    ++candidate.config.revision;
    /* The pair is tied to its three probe identities and reference offset.
     * Editing either manual water offset explicitly returns to manual correction. */
    const v2_config_t *previous = &c->record.config;
    if (memcmp(config->probe_rom, previous->probe_rom,
               V2_CALIBRATION_PROBE_COUNT * sizeof(config->probe_rom[0])) != 0 ||
        memcmp(config->temperature_offset_centi_c, previous->temperature_offset_centi_c,
               V2_CALIBRATION_PROBE_COUNT * sizeof(config->temperature_offset_centi_c[0])) != 0) {
        memset(candidate.water_curve, 0, sizeof(candidate.water_curve));
    }
    if (!v2_persist_record(c, &candidate)) {
        return V2_SAVE_FAILED;
    }
    c->status.ambient_active = V2_AMBIENT_NONE;
    c->ambient_recovering = false;
    c->ambient_recovery_samples = 0;
    select_ambient(c);
    report_state(c);
    return V2_OK;
}
