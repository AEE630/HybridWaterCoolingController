#ifndef CONTROLLER_V2_H
#define CONTROLLER_V2_H

#include "usb_cdc_codec.h"

#include <stdbool.h>

#ifdef __cplusplus
extern "C" {
#endif

#define V2_CONTROL_PROFILE 2u
#define V2_FLOW_MAX_AGE_MS 2000u
#define V2_TEMP_MAX_AGE_MS 2500u
#define V2_CURRENT_MAX_AGE_MS 1000u
#define V2_CONFIG_SIZE 55u
#define V2_TUNING_SIZE 48u
#define V2_WATER_POINTS 4u
#define V2_MAX_PROBES 16u
#define V2_TEMPERATURE_COUNT 5u
#define V2_CALIBRATION_PROBE_COUNT 3u
#define V2_WATER_PROBE_COUNT 2u
#define V2_TEMPERATURE_CALIBRATION_BINS 86u
#define V2_CALIBRATION_RATE_POINTS 7u
#define V2_TELEMETRY_HISTORY 32u
#define V2_MAX_REPLY_SIZE (5u + 10u * V2_MAX_PROBES)

enum {
    V2_HELLO = 0x01,
    V2_OPEN_SESSION = 0x02,
    V2_TELEMETRY = 0x03,
    V2_ACK = 0x04,
    V2_DIAGNOSTIC = 0x05,
    V2_REOPEN_SESSION = 0x06,
    V2_SET_WRITE_PERMISSION = 0x10,
    V2_ACQUIRE_CONTROL = 0x11,
    V2_RELEASE_CONTROL = 0x12,
    V2_SET_TARGETS = 0x13,
    V2_STOP = 0x14,
    V2_CLEAR_OCP = 0x15,
    V2_START = 0x16,
    V2_GET_CONFIG = 0x20,
    V2_CONFIG = 0x21,
    V2_WRITE_CONFIG = 0x22,
    V2_LIST_PROBES = 0x23,
    V2_PROBES = 0x24,
    V2_GET_FIRMWARE = 0x25,
    V2_FIRMWARE = 0x26,
    V2_ENTER_BOOTSEL = 0x27,
    V2_GET_TEMPERATURE_CALIBRATION = 0x28,
    V2_TEMPERATURE_CALIBRATION = 0x29,
    V2_SET_TEMPERATURE_CALIBRATION = 0x2A,
    V2_GET_PROBE_TEMPERATURES = 0x2B,
    V2_PROBE_TEMPERATURES = 0x2C,
    V2_GET_TUNING = 0x30,
    V2_TUNING = 0x31,
    V2_SET_TUNING = 0x32,
    V2_FAN_CALIBRATION = 0x33,
    V2_GET_POWER = 0x34,
    V2_POWER = 0x35,
    V2_POWER_CONTROL = 0x36,
};

enum {
    V2_TEMP_WATER_IN,
    V2_TEMP_WATER_OUT,
    V2_TEMP_AMBIENT_PROBE,
    V2_TEMP_COLD_PLATE,
    V2_TEMP_AHT21,
};

enum {
    V2_AMBIENT_NONE,
    V2_AMBIENT_AHT21,
    V2_AMBIENT_DS18B20,
};

enum {
    V2_WAITING,
    V2_VALID,
    V2_UNBOUND,
    V2_UNAVAILABLE,
    V2_INVALID,
    V2_EXPIRED,
    V2_DISPLAY_ESTIMATE,
};

enum {
    V2_BOARD_AUTO,
    V2_LOCAL_MANUAL,
    V2_HOST_MANUAL,
    V2_HOST_AUTO,
};

enum {
    V2_OUTPUT_CHECKING,
    V2_OUTPUT_RUNNING,
    V2_OUTPUT_STOPPED,
    V2_OUTPUT_OCP,
    V2_OUTPUT_WAITING,
    V2_OUTPUT_UNCERTAIN,
};

enum {
    V2_FLAG_CURRENT_READY = 1u << 0,
    V2_FLAG_OCP = 1u << 1,
    V2_FLAG_CURRENT_LOST = 1u << 2,
    V2_FLAG_FORCE_COOLING = 1u << 3,
    V2_FLAG_NO_FLOW = 1u << 4,
    V2_FLAG_WATER_INCOMPLETE = 1u << 5,
    V2_FLAG_STORAGE_ERROR = 1u << 6,
    V2_FLAG_STOPPED = 1u << 7,
    V2_FLAG_FAN_STALL = 1u << 8,
    V2_FLAG_FAN_TACH_LOST = 1u << 9,
};

enum {
    V2_LOOP_OFF,
    V2_LOOP_STARTUP,
    V2_LOOP_CLOSED,
    V2_LOOP_FALLBACK,
    V2_LOOP_RECOVERY,
};

typedef enum {
    V2_OK,
    V2_BAD_PAYLOAD,
    V2_NO_PERMISSION,
    V2_WRONG_GRANT,
    V2_STATE_BLOCKED,
    V2_STALE_DATA,
    V2_CONFIG_CONFLICT,
    V2_SAVE_FAILED,
    V2_UNDEFINED_ACTION,
    V2_CALIBRATION_NEEDS_SAMPLES,
    V2_CALIBRATION_BAD_FIT,
} v2_result_t;

enum {
    V2_CALIBRATION_BEGIN = 1,
    V2_CALIBRATION_SAVE,
    V2_CALIBRATION_CANCEL,
    V2_CALIBRATION_RESET,
};

enum {
    V2_CALIBRATION_BOUND = 1u << 0,
    V2_CALIBRATION_COLLECTING = 1u << 1,
    V2_CALIBRATION_READY = 1u << 2,
    V2_CALIBRATION_SAVED = 1u << 3,
    V2_CALIBRATION_SETTLING = 1u << 4,
    V2_CALIBRATION_WAITING_FOR_SLOW_COOLING = 1u << 5,
};

typedef struct {
    uint32_t revision;
    uint32_t flow_target_ml_min;
    uint32_t flow_k_ppl;
    uint8_t ambient_preferred;
    int16_t temperature_offset_centi_c[V2_TEMPERATURE_COUNT];
    uint8_t probe_rom[4][8];
} v2_config_t;

typedef struct {
    int16_t raw_min;
    int16_t raw_max;
    int32_t coefficient[3]; /* hundredths of 0.01 C, in ascending power order */
    uint16_t rmse_centi_c;
} v2_temperature_curve_t;

typedef struct {
    uint16_t temperature_centi_c;
    uint8_t floor[2]; /* pump group, fan */
} v2_water_point_t;

typedef struct {
    uint16_t gains[4]; /* pump Kp, Ki, fan Kp, Ki in 0.00001 percent per input unit */
    uint16_t fan_target_centi_c;
    uint8_t minimum[2];
    uint8_t maximum[2];
    uint16_t rise_pct_s[2];
    uint16_t fall_pct_s[2];
    uint16_t flow_stop_ms; /* zero retains the existing validity policy */
    uint8_t water_count;
    v2_water_point_t water[V2_WATER_POINTS];
    uint8_t fan_start_duty;
    uint8_t fan_fault_duty;
    uint8_t fan_retries; /* zero disables recovery */
    uint16_t fan_spinup_ms;
    uint16_t fan_retry_ms;
} v2_tuning_t;

typedef struct {
    uint16_t dwell_ms;
    uint16_t max_water_centi_c;
    uint8_t ceiling;
    uint8_t step;
} v2_fan_cal_spec_t;

typedef struct {
    v2_fan_cal_spec_t spec;
    uint32_t phase_ms;
    uint32_t renewed_ms;
    uint8_t phase;
    uint8_t runs;
    uint8_t duty;
    uint8_t lowest_rotating;
    uint8_t starting;
    uint8_t sustaining;
} v2_fan_cal_t;

typedef struct {
    int64_t check_power[4];
    int64_t check_cross[2];
    uint32_t check_delta_squared;
    int32_t check_delta;
    int32_t train_raw;
    int32_t train_delta;
    int16_t raw_min;
    int16_t raw_max;
} v2_temperature_bin_channel_t;

typedef struct {
    v2_temperature_bin_channel_t channel[V2_WATER_PROBE_COUNT];
    uint16_t count;
    int16_t reference_min;
} v2_temperature_bin_t;

typedef struct {
    uint32_t at_ms;
    int16_t reference;
} v2_cooling_rate_point_t;

typedef struct {
    v2_temperature_bin_t bins[V2_TEMPERATURE_CALIBRATION_BINS];
    v2_cooling_rate_point_t rate_points[V2_CALIBRATION_RATE_POINTS];
    uint32_t started_ms;
    uint32_t last_batch;
    uint32_t last_observed_ms;
    uint16_t samples;
    uint16_t cold_target;
    int16_t coldest_reference;
    uint8_t rate_count;
    uint8_t next_rate_point;
    bool collecting;
    bool slow_cooling;
} v2_temperature_calibration_t;

/* RUNNING arms the next boot self-test. UNCERTAIN is read only for migration.
 * A normal PC standby is a STOPPED record with a validated shutdown ID. */
enum {
    V2_RECORD_STOPPED = 1u << 0,
    V2_RECORD_OCP = 1u << 1,
    V2_RECORD_WAIT = 1u << 2,
    V2_RECORD_RUNNING = 1u << 3,
    V2_RECORD_CURRENT_LOST = 1u << 4,
    V2_RECORD_UNCERTAIN = 1u << 5,
};

typedef struct {
    v2_config_t config;
    v2_temperature_curve_t water_curve[V2_WATER_PROBE_COUNT];
    v2_tuning_t tuning;
    uint8_t flags;
    bool tuning_saved;
    uint64_t standby_id;
    uint64_t standby_device;
    uint64_t standby_build;
} v2_record_t;

typedef struct {
    uint8_t duty[3];
    uint8_t switches;
} v2_output_t;

typedef struct {
    int16_t value;
    uint8_t quality;
    uint32_t age_ms;
    uint32_t seq;
} v2_temp_t;

typedef struct {
    uint32_t ml_min;
    uint8_t quality;
    uint32_t age_ms;
    uint32_t seq;
    uint32_t edge_us;
} v2_flow_t;

typedef struct {
    int32_t ma;
    int32_t raw_ma;
    uint8_t quality;
    uint32_t age_ms;
    uint32_t seq;
} v2_current_t;

typedef struct {
    /* Platform applies flow K and supplies raw temperature readings. */
    v2_temp_t temperature[V2_TEMPERATURE_COUNT];
    uint32_t temperature_batch[V2_CALIBRATION_PROBE_COUNT];
    v2_flow_t flow;
    v2_current_t current;
    uint16_t rpm[3];
    uint8_t rpm_valid;
    uint32_t rpm_window_ms;
    uint32_t rpm_window_duration_ms;
    bool vbus_available;
    bool vbus_high;
    uint8_t probe_count;
    uint8_t probes[V2_MAX_PROBES][8];
    int16_t probe_centi_c[V2_MAX_PROBES]; /* INT16_MIN when no valid raw sample */
} v2_inputs_t;

typedef struct {
    uint8_t mode;
    uint8_t output_state;
    uint16_t flags;
    v2_output_t applied;
    uint8_t ambient_preferred;
    uint8_t ambient_active;
    uint8_t pump_loop;
    uint8_t fan_loop;
    uint8_t water_floor[2];
    bool water_floor_valid;
    /* Pairs of direction bits per loop (rise, fall). */
    uint8_t rate_limits;
    bool automatic_feedback_valid;
    uint8_t automatic_feedback[2];
    v2_temp_t temperature[V2_TEMPERATURE_COUNT];
} v2_status_t;

typedef struct {
    void *context;
    /* Apply all channels synchronously. Init, STOP and trips call with zero. */
    void (*apply)(void *context, const v2_output_t *output);
    /* Return true only after atomic commit and readback verify. */
    bool (*commit)(void *context, const v2_record_t *record);
    uint32_t (*now_us)(void);
    void (*mark_stop)(uint8_t flags);
    /* Watchdog scratch survives a reset during the start sequence. */
    uint32_t (*start_attempts)(bool begin);
    /* Return a fresh nonzero value, including across resets. */
    uint64_t (*nonce)(void *context);
    /* Return true after copying the complete frame to the transmit buffer. */
    bool (*send)(void *context, const usb_cdc_frame_t *frame);
} v2_ops_t;

typedef struct {
    uint32_t seq;
    uint32_t captured_ms;
    uint32_t config_revision;
    bool sent;
} v2_telemetry_ref_t;

typedef struct {
    uint32_t first_seq;
    uint32_t second_seq;
    uint32_t updated_ms;
    uint32_t recovered_ms;
    float integral;
    uint8_t duty;
    uint8_t recovery_samples;
    bool settled;
} v2_pi_state_t;

enum { POWER_NORMAL, POWER_PREPARED, POWER_STANDBY, POWER_RESUMED, POWER_EXPIRED };
enum { CHECK_IDLE, CHECK_PUMP_A, CHECK_PUMP_B, CHECK_FAN, CHECK_FLOW, CHECK_COMPLETE };
enum { BOOT_POWER, BOOT_FACTORY, BOOT_INTERRUPTED, BOOT_USB, BOOT_OPERATOR };
enum { STOP_NONE, STOP_OPERATOR, STOP_PC, STOP_OVERCURRENT, STOP_CURRENT_LOST,
       STOP_NO_PUMP, STOP_STORAGE, STOP_RESET_LIMIT, STOP_WAIT };

typedef struct {
    uint64_t shutdown_id;
    uint32_t prepared_ms, edge_ms, last_low_ms;
    int32_t baseline_ma;
    int16_t delta_ma[3];
    uint32_t launch_us;
    uint32_t unsafe_since_ms;
    bool awaiting_safe_current;
    uint32_t stage_ms, rpm_window_ms, flow_seq, current_seq;
    uint32_t delta_window_ms, delta_seq;
    int32_t delta_sum_ma;
    uint16_t delta_samples;
    uint8_t rpm_windows, delta_windows;
    bool baseline_valid;
    uint8_t state, stage, passed, stalled, invalid;
    uint8_t boot_reason, stop_reason;
    bool available, high, unexpected_loss, saw_valid_rpm;
} v2_power_t;

typedef struct {
    v2_power_t power;
    v2_ops_t ops;
    v2_record_t record;
    v2_status_t status;
    v2_inputs_t inputs;
    v2_temperature_calibration_t temperature_calibration;
    v2_tuning_t trial_tuning;
    v2_fan_cal_t fan_calibration;
    uint32_t trial_refreshed_ms;
    bool tuning_active;
    float slew_duty[2];
    uint32_t slew_ms;
    bool slew_started;
    uint32_t fan_phase_ms;
    uint8_t fan_attempts;
    uint8_t fan_phase;
    bool fan_tach_lost;
    v2_output_t local_target;
    v2_output_t host_target;
    uint32_t now_ms;
    uint32_t launch_ms;
    uint32_t bootsel_since_ms;
    bool bootsel_pending;
    uint32_t last_current_seq;
    uint32_t last_healthy_current_ms;
    uint32_t ambient_last_seq;
    uint32_t ambient_recovery_since_ms;
    uint32_t cooling_recovery_since_ms;
    uint32_t cooling_exit_since_ms;
    uint32_t cooling_exit_step_ms;
    uint32_t stop_step_ms[3];
    uint8_t ramping_off;
    bool stopping;
    uint8_t ocp_samples;
    uint8_t ambient_recovery_samples;
    bool output_enabled;
    bool storage_error;
    bool saw_current;
    bool launched;
    bool observing_startup;
    bool waiting_first_sample;
    bool cooling;
    bool cooling_recovery;
    bool cooling_exiting;
    bool ambient_recovering;
    bool host_has_target;
    v2_pi_state_t pump_pi;
    v2_pi_state_t fan_pi;
    uint8_t automatic_ambient;

    uint64_t device_id;
    uint64_t hello_nonce;
    uint64_t session_id;
    uint32_t outgoing_seq;
    uint32_t last_request_seq;
    uint32_t grant_counter;
    uint32_t grant_id;
    uint32_t leased_ms;
    uint32_t host_seen_ms;
    uint32_t publish_ms;
    bool connected;
    bool write_allowed;
    bool publish_pending;
    bool reply_pending;
    bool stop_reply_pending;
    uint8_t last_kind;
    uint16_t last_size;
    uint8_t last_payload[USB_CDC_MAX_PAYLOAD_SIZE];
    uint8_t reply_kind;
    uint16_t reply_size;
    uint8_t reply_payload[V2_MAX_REPLY_SIZE];
    v2_telemetry_ref_t telemetry[V2_TELEMETRY_HISTORY];
    uint8_t next_telemetry;
} controller_v2_t;

/* The platform owns this state and calls all methods on one foreground loop. */
void controller_v2_init(controller_v2_t *c, const v2_ops_t *ops, uint64_t device_id,
                        bool output_enabled, const v2_record_t *loaded, bool storage_error);
void controller_v2_step(controller_v2_t *c, uint32_t now_ms, const v2_inputs_t *inputs);
void controller_v2_link(controller_v2_t *c, bool connected);
void controller_v2_rx(controller_v2_t *c, const usb_cdc_frame_t *request);
void controller_v2_telemetry_sent(controller_v2_t *c, uint64_t session_id, uint32_t seq);
const v2_tuning_t *controller_v2_tuning(const controller_v2_t *c);
void v2_tuning_encode(const v2_tuning_t *settings, uint8_t bytes[V2_TUNING_SIZE]);
void v2_tuning_decode(v2_tuning_t *settings, const uint8_t bytes[V2_TUNING_SIZE]);
bool controller_v2_diagnostic(controller_v2_t *c, const char *message);

v2_result_t controller_v2_stop(controller_v2_t *c);
v2_result_t controller_v2_clear_ocp(controller_v2_t *c);
v2_result_t controller_v2_start(controller_v2_t *c, bool confirm_uncertain);
v2_result_t controller_v2_request_bootsel(controller_v2_t *c);
v2_result_t controller_v2_local_mode(controller_v2_t *c, bool enabled);
v2_result_t controller_v2_local_duty(controller_v2_t *c, bool fan, uint8_t duty);

bool v2_config_valid(const v2_config_t *config);
bool v2_record_valid(const v2_record_t *record);
void v2_config_encode(const v2_config_t *config, uint8_t bytes[V2_CONFIG_SIZE]);
void v2_config_decode(v2_config_t *config, const uint8_t bytes[V2_CONFIG_SIZE]);

#ifdef __cplusplus
}
#endif

#endif
