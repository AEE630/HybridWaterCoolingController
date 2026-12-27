/**
 * @file hw_sensors.c
 * @brief RP2040 v2 - Hardware Sensors Driver
 */

#include "hw_sensors.h"
#include "tach_rpm.h"
#include "pins.h"
#include "flow_v2.h"

#ifndef HWCC_SENSOR_SIMULATION
#include <pico/stdlib.h>
#include <hardware/i2c.h>
#include <hardware/gpio.h>
#include <hardware/pwm.h>
#include <hardware/sync.h>
#endif

/* =============================================================================
 * Constants & Sensor Addresses
 * ============================================================================= */
#define I2C_BUS_HZ              400000u     /* 400 kHz Fast-Mode */
#define I2C_TIMEOUT_US          500u        /* bounds one transaction so a dead device cannot stall the loop */
#define OCP_SAMPLE_MS           2u          /* 500 Hz: the INA219's own conversions land ~1 ms apart */
#define INA219_CAL_CHECK_MS     500u        /* CONFIG+CAL re-verification cadence; strictly below V2_CURRENT_MAX_AGE_MS */
/* INA219 7-bit slave address: 0x40 = 1000000 = A1=GND, A0=GND (datasheet Table 1). NEW BOARD REV */
#define INA219_ADDR             0x40u       /* grounds both strap pins. The OLD board strapped A1/A0 to VS+ and answered at 0x45 (1000101) - that was the old PCB; do not restore it here. */
#define INA219_REG_CONFIG       0x00u
#define INA219_REG_CURRENT      0x04u
#define INA219_REG_CALIBRATION  0x05u
/* INA219_CONFIG_VAL and INA219_CAL_VAL are defined in hw_sensors.h next to the shunt range they
 * set, so the range the guard is sized against and the bytes actually written to the chip are one
 * and the same definition (CONFIG 0x099F: PG=01 -> +-80 mV -> 8000 mA reportable ceiling; CAL
 * 0x1000 -> 1 mA per Current-register count). See the compile-time ties in that header. */

/* Average ten 2 ms samples for telemetry. Protection uses the raw current. */
#define CURRENT_AVG_WINDOW      10u

#define AHT21_ADDR              0x38u
#define AHT21_CMD_MEASURE       0xACu


/* =============================================================================
 * Internal Sensor State Variables
 * ============================================================================= */
static bool     s_ina_valid       = false;
static bool     s_ina_configured  = false;
static uint32_t s_ina_cfg_try_ms  = 0;
static uint32_t s_ina_check_ms    = 0;   /* cadence keeper for the 500 ms CONFIG+CAL re-verification */
static uint32_t s_ocp_try_ms      = 0;
static uint32_t s_ocp_last_ok_ms  = 0;   /* sole owner: the guard's armed window is measured here */
static int16_t  s_current_ma      = 0;

typedef struct {
    int16_t window[CURRENT_AVG_WINDOW];
    int32_t sum;      /* 10 x int16 always fits; the register itself is bounded by the PGA front end */
    uint8_t head;
    uint8_t count;
    int16_t avg;
} current_ma_filter_t;

static current_ma_filter_t s_current_ma_smooth;

static uint16_t s_rpm_pump_a      = 0;
static uint16_t s_rpm_pump_b      = 0;
static uint16_t s_rpm_fan         = 0;

/* Tachometer tracking variables */
static uint16_t s_last_tach_pump_a = 0;
static uint16_t s_last_tach_pump_b = 0;
static uint16_t s_last_tach_fan    = 0;
static uint32_t s_last_tach_calc_ms = 0;
static uint32_t s_tach_interval_ms;

static uint32_t s_last_flow_calc_ms = 0;

static uint32_t s_v2_current_seq;
static uint32_t s_v2_aht_seq;
static uint32_t s_v2_aht_ms;
static int16_t s_v2_aht_centi_c;
static uint8_t s_v2_aht_quality = V2_WAITING;
static flow_v2_meter_t s_v2_meter;
static volatile flow_v2_capture_t s_v2_capture;
static uint32_t s_v2_k_ppl;
static uint32_t s_v2_target_ml_min;
static uint8_t s_v2_rpm_valid;

static void next_sample(uint32_t *seq) {
    if (++*seq == 0) {
        *seq = 1;
    }
}

/* AHT21 non-blocking state machine */
typedef enum {
    AHT_STATE_IDLE = 0,
    AHT_STATE_WAIT_MEAS
} aht_state_t;

static aht_state_t s_aht_state = AHT_STATE_IDLE;
static uint32_t    s_aht_timer_ms = 0;

static void flow_gpio_irq_callback(uint gpio, uint32_t events) {
    if (gpio != PIN_RP_FLOW || !(events & GPIO_IRQ_EDGE_FALL)) {
        return;
    }

    uint32_t now = time_us_32();
    flow_v2_capture_edge(&s_v2_capture, now);
}

/* =============================================================================
 * INA219 Current Monitor Driver
 * ============================================================================= */
static bool ina219_write_reg(uint8_t reg, uint16_t val) {
    uint8_t buf[3];
    buf[0] = reg;
    buf[1] = (uint8_t)(val >> 8);
    buf[2] = (uint8_t)(val & 0xFFu);
    int ret = i2c_write_timeout_us(i2c0, INA219_ADDR, buf, 3, false, I2C_TIMEOUT_US);
    return (ret == 3);
}

static bool ina219_read_reg(uint8_t reg, uint16_t *val) {
    int ret = i2c_write_timeout_us(i2c0, INA219_ADDR, &reg, 1, false, I2C_TIMEOUT_US);
    if (ret != 1) return false;

    uint8_t buf[2] = {0, 0};
    ret = i2c_read_timeout_us(i2c0, INA219_ADDR, buf, 2, false, I2C_TIMEOUT_US);
    if (ret != 2) return false;

    *val = (uint16_t)(((uint16_t)buf[0] << 8) | buf[1]);
    return true;
}

/* INA219 keeps the Current register at 0 until the Calibration register is genuinely
 * programmed, so a CAL write that silently failed would leave 0x04 reading 0 while still
 * ACKing. Verify by readback, and re-attempt from the poll path rather than only at boot.
 *
 * CONFIG is read back here too, before s_ina_configured latches, because an ACK only says the
 * byte was framed - not that it landed. One SDA bit sampled over the pull-up's rise is enough,
 * and the landings that would matter are all invisible to the CAL-only check, leaving 0x04
 * answering while the guard looks armed:
 *   bit0  -> 0x099E, MODE 111->110: bus-voltage-only continuous, the Current register stops
 *            converting and keeps returning its last value (ina219.txt:1231).
 *   bit2  -> 0x099B, MODE 111->011: one triggered conversion, then no more updates until a
 *            CONFIG rewrite (ina219.txt:649, Table 6 at 1224-1232).
 *   bit11 -> 0x019F, PG 01->00: the shunt front end drops to 40 mV, pinned at 4000 counts
 *            (ina219.txt:1295), below the controller's 5000 mA trip threshold.
 * Keep the sample invalid until both registers match. Retry once a second.
 */
static bool ina219_configure(void) {
    if (!ina219_write_reg(INA219_REG_CONFIG, (uint16_t)INA219_CONFIG_VAL)) {
        s_ina_configured = false;
        return false;
    }
    if (!ina219_write_reg(INA219_REG_CALIBRATION, (uint16_t)INA219_CAL_VAL)) {
        s_ina_configured = false;
        return false;
    }

    uint16_t readback = 0u;
    if (!ina219_read_reg(INA219_REG_CALIBRATION, &readback) || readback != (uint16_t)INA219_CAL_VAL) {
        s_ina_configured = false;
        return false;
    }
    if (!ina219_read_reg(INA219_REG_CONFIG, &readback) || readback != (uint16_t)INA219_CONFIG_VAL) {
        s_ina_configured = false;
        return false;
    }

    s_ina_configured = true;
    return true;
}

/* Sliding moving average of the raw rail current - the display track, and the only writer of
 * s_current_ma_smooth. Partial window from boot, exactly like the repo precedent's push_sample():
 * count climbs 1 .. CURRENT_AVG_WINDOW and avg is sum/count, so the first value the frame carries
 * after a valid sample IS that sample - no zero history is averaged in.
 */
static void push_current_ma(int16_t ma) {
    current_ma_filter_t *f = &s_current_ma_smooth;

    if (f->count < CURRENT_AVG_WINDOW) {
        f->count++;
    } else {
        f->sum -= f->window[f->head];
    }
    f->sum += ma;
    f->window[f->head] = ma;
    f->head = (uint8_t)((f->head + 1u) % CURRENT_AVG_WINDOW);
    f->avg  = (int16_t)(f->sum / (int32_t)f->count);
}

/* Sole writer of s_current_ma / s_ina_valid / s_ocp_last_ok_ms, and - through push_current_ma()
 * below - of the display-track average in s_current_ma_smooth. Runs at OCP_SAMPLE_MS so the guard
 * reacts in milliseconds instead of the telemetry tick's 20 ms.
 */
bool hw_sensors_ocp_sample(uint32_t now_ms, int16_t *out_ma) {
    if ((uint32_t)(now_ms - s_ocp_try_ms) < OCP_SAMPLE_MS) {
        return false;
    }
    s_ocp_try_ms = now_ms;

    if (!s_ina_configured) {
        if ((uint32_t)(now_ms - s_ina_cfg_try_ms) < 1000u) {
            s_ina_valid = false;
            return false;
        }
        s_ina_cfg_try_ms = now_ms;
        if (!ina219_configure()) {
            s_ina_valid = false;
            return false;
        }
        s_ina_check_ms = now_ms;
    } else if ((uint32_t)(now_ms - s_ina_check_ms) >= INA219_CAL_CHECK_MS) {
        /* Verify both range and scale. A reset can leave the device acknowledging
           reads while returning zero or reporting a different full-scale range. */
        s_ina_check_ms = now_ms;
        uint16_t cfg_readback = 0u;
        uint16_t cal_readback = 0u;
        if (!ina219_read_reg(INA219_REG_CONFIG, &cfg_readback) ||
            cfg_readback != (uint16_t)INA219_CONFIG_VAL ||
            !ina219_read_reg(INA219_REG_CALIBRATION, &cal_readback) ||
            cal_readback != (uint16_t)INA219_CAL_VAL) {
            s_ina_configured = false;
            s_ina_valid = false;
            return false;
        }
    }

    uint16_t raw_curr = 0;
    if (!ina219_read_reg(INA219_REG_CURRENT, &raw_curr)) {
        s_ina_valid = false;
        return false;
    }

    /* Signed current, 1 mA per count. */
    s_current_ma    = (int16_t)raw_curr;
    s_ina_valid     = true;
    s_ocp_last_ok_ms = now_ms;
    next_sample(&s_v2_current_seq);

    push_current_ma(s_current_ma);

    if (out_ma) {
        *out_ma = s_current_ma;
    }
    return true;
}

bool hw_sensors_ocp_armed(uint32_t now_ms) {
    if (!s_ina_valid) {
        return false;
    }
    if (!s_ina_configured) {
        return false;
    }
    return (uint32_t)(now_ms - s_ocp_last_ok_ms) < V2_CURRENT_MAX_AGE_MS;
}

/* CRC-8 over the six status and measurement bytes, polynomial 0x31. */
static uint8_t aht21_crc8(const uint8_t *data) {
    uint8_t crc = 0xFFu;
    for (uint8_t i = 0u; i < 6u; i++) {
        crc ^= data[i];
        for (uint8_t bit = 0u; bit < 8u; bit++) {
            if ((crc & 0x80u) != 0u) {
                crc = (uint8_t)((crc << 1) ^ 0x31u);
            } else {
                crc = (uint8_t)(crc << 1);
            }
        }
    }
    return crc;
}

static void aht21_init_sensor(void) {
    uint8_t cmd_status = 0x71u;
    uint8_t status = 0;
    if (i2c_write_timeout_us(i2c0, AHT21_ADDR, &cmd_status, 1, false, I2C_TIMEOUT_US) == 1) {
        if (i2c_read_timeout_us(i2c0, AHT21_ADDR, &status, 1, false, I2C_TIMEOUT_US) == 1) {
            if ((status & 0x18u) != 0x18u) {
                uint8_t init_b[3] = {0x1Bu, 0x33u, 0x00u};
                uint8_t init_c[3] = {0x1Cu, 0x33u, 0x00u};
                uint8_t init_e[3] = {0x1Eu, 0x33u, 0x00u};
                i2c_write_timeout_us(i2c0, AHT21_ADDR, init_b, 3, false, I2C_TIMEOUT_US);
                i2c_write_timeout_us(i2c0, AHT21_ADDR, init_c, 3, false, I2C_TIMEOUT_US);
                i2c_write_timeout_us(i2c0, AHT21_ADDR, init_e, 3, false, I2C_TIMEOUT_US);
            }
        }
    }
}

static void poll_aht21(uint32_t now_ms) {
    switch (s_aht_state) {
        case AHT_STATE_IDLE: {
            if (now_ms - s_aht_timer_ms >= 100u) {
                uint8_t trig[3] = {AHT21_CMD_MEASURE, 0x33u, 0x00u};
                if (i2c_write_timeout_us(i2c0, AHT21_ADDR, trig, 3, false, I2C_TIMEOUT_US) == 3) {
                    s_aht_timer_ms = now_ms;
                    s_aht_state = AHT_STATE_WAIT_MEAS;
                } else {
                    s_v2_aht_quality = V2_UNAVAILABLE;
                    s_aht_timer_ms = now_ms;
                }
            }
            break;
        }
        case AHT_STATE_WAIT_MEAS: {
            if (now_ms - s_aht_timer_ms >= 80u) {
                uint8_t rx[7];
                s_v2_aht_quality = V2_UNAVAILABLE;
                if (i2c_read_timeout_us(i2c0, AHT21_ADDR, rx, 7, false, I2C_TIMEOUT_US) == 7) {
                    s_v2_aht_quality = V2_INVALID;
                    if ((rx[0] & 0x80u) == 0u && aht21_crc8(rx) == rx[6]) {
                        /* Conversion complete and the frame checks out: extract 20-bit temperature value */
                        uint32_t st = (((uint32_t)rx[3] & 0x0Fu) << 16) | ((uint32_t)rx[4] << 8) | rx[5];
                        const int32_t centi_c = (int32_t)(((uint64_t)st * 20000u + 524288u) >> 20) - 5000;
                        if (centi_c >= -4000 && centi_c <= 8500) {
                            s_v2_aht_centi_c = (int16_t)centi_c;
                            s_v2_aht_ms = now_ms;
                            next_sample(&s_v2_aht_seq);
                            s_v2_aht_quality = V2_VALID;
                        }
                    }
                }
                s_aht_timer_ms = now_ms;
                s_aht_state = AHT_STATE_IDLE;
            }
            break;
        }
        default:
            s_aht_state = AHT_STATE_IDLE;
            break;
    }
}

/* =============================================================================
 * Tachometer Calculation
 * ============================================================================= */
static void poll_tachometers(uint32_t now_ms) {
    uint32_t dt_ms = now_ms - s_last_tach_calc_ms;
    if (dt_ms < 200u) {
        return;
    }
    s_last_tach_calc_ms = now_ms;
    s_tach_interval_ms = dt_ms;

    uint slice_a = pwm_gpio_to_slice_num(PIN_RP_PUMP_A_TACH);
    uint slice_b = pwm_gpio_to_slice_num(PIN_RP_PUMP_B_TACH);
    uint slice_f = pwm_gpio_to_slice_num(PIN_RP_FAN_TACH);

    uint16_t cnt_a = pwm_get_counter(slice_a);
    uint16_t cnt_b = pwm_get_counter(slice_b);
    uint16_t cnt_f = pwm_get_counter(slice_f);

    uint16_t delta_a = (uint16_t)(cnt_a - s_last_tach_pump_a);
    uint16_t delta_b = (uint16_t)(cnt_b - s_last_tach_pump_b);
    uint16_t delta_f = (uint16_t)(cnt_f - s_last_tach_fan);

    s_last_tach_pump_a = cnt_a;
    s_last_tach_pump_b = cnt_b;
    s_last_tach_fan    = cnt_f;

    s_v2_rpm_valid = 0;
    if (tach_rpm(delta_a, dt_ms, &s_rpm_pump_a)) s_v2_rpm_valid |= 1u;
    if (tach_rpm(delta_b, dt_ms, &s_rpm_pump_b)) s_v2_rpm_valid |= 2u;
    if (tach_rpm(delta_f, dt_ms, &s_rpm_fan)) s_v2_rpm_valid |= 4u;
}

/* Snapshot the edge ring and timestamp in one critical section. */
static void poll_flow(uint32_t now_ms) {
    s_last_flow_calc_ms = now_ms;

    flow_v2_capture_t snapshot;
    const uint32_t irq_state = save_and_disable_interrupts();
    const uint32_t now_us = time_us_32();
    flow_v2_snapshot(&s_v2_capture, &snapshot);
    restore_interrupts(irq_state);
    flow_v2_estimate(&s_v2_meter, &snapshot, now_ms, now_us);
}

/* =============================================================================
 * Public Hardware Sensors APIs
 * ============================================================================= */
void hw_sensors_init(void) {
    /* I2C0 Init for INA219 and AHT21 */
    i2c_init(i2c0, I2C_BUS_HZ);
    gpio_set_function(PIN_RP_I2C_SDA, GPIO_FUNC_I2C);
    gpio_set_function(PIN_RP_I2C_SCL, GPIO_FUNC_I2C);
    gpio_pull_up(PIN_RP_I2C_SDA);
    gpio_pull_up(PIN_RP_I2C_SCL);

    if (!ina219_configure()) {
        /* CAL may still be 0, which would pin the Current register at 0.
           hw_sensors_ocp_sample() re-attempts the whole write+readback every 1 s. */
        s_ina_valid = false;
    }
    aht21_init_sensor();

    /* Tachometer PWM Slices (channel B falling edge counter) */
    static const uint tach_pins[3] = { PIN_RP_PUMP_A_TACH, PIN_RP_PUMP_B_TACH, PIN_RP_FAN_TACH };
    for (int i = 0; i < 3; i++) {
        uint pin = tach_pins[i];
        uint slice = pwm_gpio_to_slice_num(pin);
        gpio_set_function(pin, GPIO_FUNC_PWM);
        gpio_pull_up(pin);
        pwm_config cfg = pwm_get_default_config();
        pwm_config_set_clkdiv_mode(&cfg, PWM_DIV_B_FALLING);
        pwm_config_set_clkdiv(&cfg, 1.0f);
        pwm_config_set_wrap(&cfg, 0xFFFFu);
        pwm_init(slice, &cfg, false);
        pwm_set_counter(slice, 0);
        pwm_set_enabled(slice, true);
    }

    /* Flow Meter GPIO Falling Edge IRQ */
    gpio_init(PIN_RP_FLOW);
    gpio_set_dir(PIN_RP_FLOW, GPIO_IN);
    gpio_pull_up(PIN_RP_FLOW);
    gpio_set_irq_enabled_with_callback(PIN_RP_FLOW, GPIO_IRQ_EDGE_FALL, true, flow_gpio_irq_callback);

    /* Initialize timestamps */
    uint32_t now = to_ms_since_boot(get_absolute_time());
    s_last_tach_calc_ms = now;
    s_last_flow_calc_ms = now;
    s_aht_timer_ms      = now;
    s_ina_cfg_try_ms    = now;
    s_ina_check_ms      = now;
    s_ocp_try_ms        = now - OCP_SAMPLE_MS;   /* let the first main-loop call sample right away */
    s_ocp_last_ok_ms    = now;                   /* counts down from init, not from t=0 */
}

void hw_sensors_poll(uint32_t now_ms) {
    /* The INA219 reading is not taken here: hw_sensors_ocp_sample() runs from the main loop at
       500 Hz so the overcurrent guard does not have to wait for this 20 ms tick. */
    poll_aht21(now_ms);
    if (now_ms - s_last_flow_calc_ms >= FLOW_WINDOW_MIN_MS) {
        poll_flow(now_ms);
    }
}

void hw_sensors_v2_snapshot(uint32_t now_ms, const v2_config_t *config,
                           uint16_t flow_stop_ms, v2_inputs_t *inputs) {
    if (config->flow_k_ppl != s_v2_k_ppl || config->flow_target_ml_min != s_v2_target_ml_min) {
        s_v2_k_ppl = config->flow_k_ppl;
        s_v2_target_ml_min = config->flow_target_ml_min;
        const uint32_t interval = flow_v2_min_interval(s_v2_k_ppl, s_v2_target_ml_min);
        const uint32_t irq_state = save_and_disable_interrupts();
        s_v2_capture = (flow_v2_capture_t){.min_interval_us = interval};
        restore_interrupts(irq_state);
        flow_v2_reset(&s_v2_meter, interval ? V2_WAITING : V2_UNAVAILABLE);
    }
    const uint32_t current_age = s_v2_current_seq == 0 ? UINT32_MAX : now_ms - s_ocp_last_ok_ms;
    const uint32_t aht_age = s_v2_aht_seq == 0 ? UINT32_MAX : now_ms - s_v2_aht_ms;

    inputs->current = (v2_current_t){
        .ma = s_current_ma_smooth.avg,
        .raw_ma = s_current_ma,
        .quality = hw_sensors_ocp_armed(now_ms) ? V2_VALID :
            (s_v2_current_seq == 0 ? V2_WAITING : current_age >= V2_CURRENT_MAX_AGE_MS ? V2_EXPIRED : V2_UNAVAILABLE),
        .age_ms = current_age,
        .seq = s_v2_current_seq,
    };
    const uint32_t max_age_ms = flow_stop_ms ? flow_stop_ms : V2_FLOW_MAX_AGE_MS;
    if (flow_v2_refresh_due(&s_v2_meter, s_v2_capture.count, now_ms, max_age_ms)) {
        poll_flow(now_ms);
    }
    inputs->flow = flow_v2_reading_bounded(&s_v2_meter.sample, now_ms, s_v2_k_ppl, max_age_ms);
    if (s_v2_capture.overrange) inputs->flow.quality = V2_UNAVAILABLE;
    inputs->temperature[V2_TEMP_AHT21] = (v2_temp_t){
        .value = s_v2_aht_centi_c,
        .quality = s_v2_aht_quality == V2_VALID && aht_age > V2_TEMP_MAX_AGE_MS ? V2_EXPIRED : s_v2_aht_quality,
        .age_ms = aht_age,
        .seq = s_v2_aht_seq,
    };
    /* Publish a window due at the deadline before the controller judges it. */
    poll_tachometers(now_ms);
    inputs->rpm[0] = s_rpm_pump_a;
    inputs->rpm[1] = s_rpm_pump_b;
    inputs->rpm[2] = s_rpm_fan;
    inputs->rpm_window_ms = s_last_tach_calc_ms;
    inputs->rpm_window_duration_ms = s_tach_interval_ms;
    inputs->rpm_valid = now_ms - s_last_tach_calc_ms <= 600u ? s_v2_rpm_valid : 0u;
}
