/**
 * @file hw_sensors.c
 * @brief RP2040 Bypass Direct Firmware - Hardware Sensors Driver
 */

#include "hw_sensors.h"
#include "tach_rpm.h"
#include "pins.h"
#include "bypass_proto.h"
#include "flow_mt.h"
#include "pump_tach.h"

#include <pico/stdlib.h>
#include <hardware/spi.h>
#include <hardware/i2c.h>
#include <hardware/gpio.h>
#include <hardware/pwm.h>
#include <hardware/sync.h>

#include <math.h>
#include <string.h>
#ifdef HWCC_SENSOR_TRACE
#include <stdio.h>
#endif

#include "flow_v2.h"
#define sensor_debug(...) ((void)0)

/* =============================================================================
 * Constants & Sensor Addresses
 * ============================================================================= */
#define SPI_ADC_HZ              1000000u    /* 1.0 MHz SPI for MCP3204 */
#define I2C_BUS_HZ              400000u     /* 400 kHz Fast-Mode */
#define I2C_TIMEOUT_US          500u        /* bounds one transaction so a dead device cannot stall the loop */
#define OCP_SAMPLE_MS           2u          /* 500 Hz: the INA219's own conversions land ~1 ms apart */
#define INA219_CAL_CHECK_MS     500u        /* CONFIG+CAL re-verification cadence; strictly below BYPASS_OCP_UNARMED_MS */
/* 7-bit address on the revised legacy PCB. */
#define INA219_ADDR             0x40u
#define INA219_REG_CONFIG       0x00u
#define INA219_REG_CURRENT      0x04u
#define INA219_REG_CALIBRATION  0x05u
/* INA219_CONFIG_VAL and INA219_CAL_VAL are defined in hw_sensors.h next to the shunt range they
 * set, so the range the guard is sized against and the bytes actually written to the chip are one
 * and the same definition (CONFIG 0x099F: PG=01 -> +-80 mV -> 8000 mA reportable ceiling; CAL
 * 0x1000 -> 1 mA per Current-register count). See the compile-time ties in that header. */

/* Smoothing window for the DISPLAY/UPLINK track only. Sized against the two cadences this firmware
 * already states in numbers: a sample lands at most every OCP_SAMPLE_MS 2 ms (above), and the frame
 * leaves every 20 ms - main.c send_telemetry_50hz()'s `now_ms - s_last_telem_ms) < 20u` gate - so
 * 10 x 2 ms = exactly one telemetry period: each published value averages the samples taken since
 * the previous frame instead of decimating them to one. Group delay (10-1)/2 x 2 ms ~ 9 ms stays
 * under half a display tick, and settling is 20 ms = 50x under both the host's STALE_MS 1000
 * (software/host-bypass/bypass-gui/src/link.rs) and BYPASS_OCP_UNARMED_MS 1000u in hw_sensors.h, so
 * a smoothed reading can never be mistaken for a held or a missing frame. What it must not smear is
 * the real change rate: a duty command is applied immediately, and the documented envelope steps
 * 3.67 A inrush -> 2.2-2.5 A steady (main.c's BYPASS_OCP_TRIP_MA comment) - a tens-of-ms event this
 * window resolves rather than hides. Consecutive samples are independent conversions (the INA219's
 * own conversions land ~1 ms apart, OCP_SAMPLE_MS's note), so the average costs no information and
 * takes ~sqrt(10) ~ 3.2x off the per-count jitter.
 * Shape copies the one filtering precedent this repository has,
 * firmware/rp2040/src/hwcc_mcp3204.c adc_ch_filter_t + push_sample(): ring of samples, running sum,
 * partial window, avg = sum/count. No framework, no knob, no runtime switch - and the 5 A guard
 * never reads a word of it.
 */
#define CURRENT_AVG_WINDOW      10u

#define AHT21_ADDR              0x38u
#define AHT21_CMD_MEASURE       0xACu

/* FLOW_PULSES_PER_LITRE (450u, owner-frozen) now lives in flow_mt.h next to the estimator that
 * divides by it; the value itself is unchanged. The window, hold, decay and bounce-gate constants
 * moved with it for the same reason: one owner for the flow arithmetic. */

/* =============================================================================
 * Internal Sensor State Variables
 * ============================================================================= */
static int16_t  s_t_water_in      = 0;
static int16_t  s_t_water_out     = 0;
static int16_t  s_t_ambient_ntc   = 0;
static int16_t  s_t_ambient_aht   = 0;
static bool     s_aht_valid       = false;
static bool     s_ina_valid       = false;
static bool     s_ina_configured  = false;
static uint32_t s_ina_cfg_try_ms  = 0;
static uint32_t s_ina_check_ms    = 0;   /* cadence keeper for the 500 ms CONFIG+CAL re-verification */
static uint32_t s_ocp_try_ms      = 0;
static uint32_t s_ocp_last_ok_ms  = 0;   /* sole owner: the guard's armed window is measured here */
static uint32_t s_oc_range_report_ms = 0; /* throttle for the full-scale (pinned register) report */
static bool     s_adc_valid       = false;

static int16_t  s_current_ma      = 0;

/* The display/uplink twin of s_current_ma, and the second half of the dual track: the guard and the
 * 1 Hz state line keep reading the raw s_current_ma (via hw_sensors_ocp_sample()'s out_ma and
 * hw_sensors_ocp_current_ma()), while only hw_sensors_fill_telemetry() publishes this average.
 * Initialisation is the static-zero at load - hw_sensors_init() does not touch it and needs no
 * reset line, because there is no other writer and a watchdog reset re-runs the startup zeroing
 * along with every other .bss object here. So before the first successful sample avg is 0 mA, which
 * is exactly what the raw path published at that point, and byte18 bit1 INA_OK=0 is what names it
 * as not-a-measurement rather than as a real 0 mA. The window is not cleared by a failed read
 * either: push_current_ma() runs only on a valid sample, so a dead INA219 freezes the average and
 * the frame keeps holding the last valid figure, the same hold-not-zero rule s_current_ma follows.
 */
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
static uint16_t s_flow_lpm        = 0;

/* Tachometer tracking variables */
static uint16_t s_last_tach_pump_a = 0;
static uint16_t s_last_tach_pump_b = 0;
static uint16_t s_last_tach_fan    = 0;
static uint32_t s_last_tach_calc_ms = 0;
static uint32_t s_tach_interval_ms;

/* Capture only timestamps in the ISR. poll_flow snapshots the ring and its count together. */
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
static bool s_v2_rpm_seen;
static bool s_fan_valid;

#define NTC_SAMPLE_MS 100u
static const uint8_t ntc_channel[] = {
    [V2_TEMP_WATER_IN] = 0,
    [V2_TEMP_WATER_OUT] = 1,
    [V2_TEMP_AMBIENT_PROBE] = 2,
};
static v2_temp_t s_ntc[sizeof(ntc_channel)];
static uint32_t s_ntc_sample_ms[sizeof(ntc_channel)];
static uint32_t s_last_ntc_poll_ms;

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

#ifdef HWCC_SENSOR_TRACE
static volatile uint32_t s_raw_edges;
static volatile uint32_t s_raw_us[4];
static volatile uint32_t s_raw_low_us[4];
static bool s_waiting_for_rise;
static volatile uint32_t s_rejected_edges;
static uint16_t s_tach_a_raw;
static uint32_t s_tach_a_filtered;
static uint16_t s_tach_b_raw;
static uint32_t s_tach_b_filtered;
static char s_trace[256];

const char *hw_sensors_trace(void) {
    return s_trace;
}
#endif

static void flow_gpio_irq_callback(uint gpio, uint32_t events) {
    if (gpio != PIN_RP_FLOW) return;
    const uint32_t now = time_us_32();
#ifdef HWCC_SENSOR_TRACE
    /* Width is diagnostic only. If both flags are latched we cannot infer
     * edge order, so leave the width unknown and still count the fall. */
    if (events & GPIO_IRQ_EDGE_RISE) {
        if (s_waiting_for_rise && !(events & GPIO_IRQ_EDGE_FALL)) {
            const unsigned slot = (s_raw_edges - 1u) & 3u;
            s_raw_low_us[slot] = now - s_raw_us[slot];
        }
        s_waiting_for_rise = false;
    }
#endif
    if (!(events & GPIO_IRQ_EDGE_FALL)) return;
#ifdef HWCC_SENSOR_TRACE
    const uint32_t before = s_v2_capture.count;
    const unsigned slot = s_raw_edges++ & 3u;
    s_raw_us[slot] = now;
    s_raw_low_us[slot] = 0;
    s_waiting_for_rise = !(events & GPIO_IRQ_EDGE_RISE);
#endif
    flow_v2_capture_edge(&s_v2_capture, now);
#ifdef HWCC_SENSOR_TRACE
    if (s_v2_capture.count == before) ++s_rejected_edges;
#endif
}

/* =============================================================================
 * MCP3204 SPI ADC Driver & NTC Temperature Conversion
 * ============================================================================= */
static uint16_t mcp3204_read_raw(uint8_t ch) {
    uint8_t tx[3];
    uint8_t rx[3] = {0, 0, 0};

    /* Start bit (1), Single-ended (1), D2 */
    tx[0] = (uint8_t)(0x06u | ((ch & 0x04u) >> 2));
    /* D1, D0 in bits [7:6] */
    tx[1] = (uint8_t)((ch & 0x03u) << 6);
    tx[2] = 0x00u;

    gpio_put(PIN_RP_ADC_CS, 0);
    spi_write_read_blocking(spi0, tx, rx, 3);
    gpio_put(PIN_RP_ADC_CS, 1);

    return (uint16_t)(((rx[1] & 0x0Fu) << 8) | rx[2]);
}

static bool ntc_code_to_temperature(uint16_t code, unsigned units_per_degree, int16_t *out) {
    /* 12-bit code sanity bounds (open or short circuit) */
    if (code <= 2u || code >= 4093u) {
        return false;
    }

    /* R_ntc / R0 = code / (4096 - code) when R_pull == R0 == 10k */
    float r_ratio = (float)code / (4096.0f - (float)code);
    float ln_ratio = logf(r_ratio);

    /* Steinhart-Hart B-formula: 1/T = 1/T0 + (1/B) * ln(R/R0) */
    /* T0 = 298.15 K (25.0 °C), B = 3950 K */
    float inv_t_k = (1.0f / 298.15f) + (ln_ratio / 3950.0f);
    float t_c = (1.0f / inv_t_k) - 273.15f;

    const long scaled = lroundf(t_c * (float)units_per_degree);
    if (scaled < INT16_MIN || scaled > INT16_MAX) {
        return false;
    }
    *out = (int16_t)scaled;
    return true;
}

static void poll_mcp3204_v2(uint32_t now_ms) {
    if (now_ms - s_last_ntc_poll_ms < NTC_SAMPLE_MS) {
        return;
    }
    s_last_ntc_poll_ms = now_ms;
    for (unsigned role = 0; role < sizeof(ntc_channel); ++role) {
        v2_temp_t *sample = &s_ntc[role];
        if (ntc_code_to_temperature(mcp3204_read_raw(ntc_channel[role]), 100, &sample->value)) {
            next_sample(&sample->seq);
            sample->quality = V2_VALID;
            s_ntc_sample_ms[role] = now_ms;
        } else {
            sample->quality = V2_INVALID;
        }
    }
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
 *            (ina219.txt:1295) - at CAL 0x1000 that is 4000 mA, under main.c's 5000 mA trip
 *            (BYPASS_OCP_TRIP_MA), so the trip becomes unreachable while the reading looks fine.
 * So "configured" must mean BOTH words were read back, not that bytes were ACKed. A mismatch
 * fails closed - no arming (INA_OK=0 on the wire, the caller's OCP UNARMED line) and the
 * caller's existing 1 s throttle re-runs this whole write+readback. Cost: one bounded read
 * pair, <=1 ms with a dead device (2 x I2C_TIMEOUT_US), ~70 us live (3 wire bytes), and only
 * on the boot / retry path; the 500 ms recheck below carries the steady-state cadence.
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
            /* CAL still 0 means the Current register reads a hard 0 while still ACKing, so the
               telemetry would show 0 mA and the guard would be silently disarmed. A CONFIG word
               that verified wrong now lands here the same way. Throttled to the 1 s retry
               cadence. */
            sensor_debug("ina219 config/cal write failed");
            s_ina_valid = false;
            return false;
        }
        s_ina_check_ms = now_ms;
        sensor_debug("ina219 cal ok");
    } else if ((uint32_t)(now_ms - s_ina_check_ms) >= INA219_CAL_CHECK_MS) {
        /* s_ina_configured latches once and this is the only place it is re-checked: a device that
           later drops a register still ACKs 0x04, so the read below would publish cur=0 as a live
           sample and keep the guard armed - a real 5000 mA short unreachable.
           Both words are read back because they fail differently. CAL to 0 is that hard-0 case.
           CONFIG to its POR default 0x399F leaves PGA 11 (320 mV) where 0x099F wrote 01 (80 mV),
           Table 4, moving the front-end clip from 8000 counts to 32000 (Table 7) while the
           1 mA-per-count scale stands: the full-scale test below then announces a bound the chip no
           longer applies, and the BYPASS_OCP_SENSOR_MAX_MA ceiling hw_sensors.h ties the trip to
           stops describing the device. A CAL-only read sees none of that.
           Cost: one recheck per 500 ms = every 250th tick, so no two sampling ticks run recheck I2C
           back to back. 6 wire bytes ~135 us at 400 kHz, 0.027 % duty; each read is bounded by
           2 x I2C_TIMEOUT_US, so <=2 ms with a dead device, 0.4 % duty worst case.
           Sitting strictly under BYPASS_OCP_UNARMED_MS is what makes a miss observable instead of
           merely repaired: s_ina_valid drops and no timestamp refreshes, and the re-program at the
           head of this function is throttled to one attempt per 1000 ms, so each miss leaves the
           guard unarmed ~500 ms - long enough for INA_OK (byte18 bit1) to read 0 across the 20 ms
           telemetry frames and, with a load switched on, for main.c's "OCP UNARMED" line to clear
           its own 1 s throttle from the second miss onward. At 1000 ms the two windows matched, the
           unarmed stretch was 2 ms and neither of those happened. What is NOT closed: a register can
           still be wrong for up to one cadence, halved rather than removed.
           The stamp stays ahead of the reads. A mismatch clears s_ina_configured and this branch
           cannot be re-entered until a successful re-program has stamped it again, so holding the
           stamp back to the success path changes nothing; writing it here is what bounds the recheck
           to one per cadence whatever the bus answers. */
        s_ina_check_ms = now_ms;
        uint16_t cfg_readback = 0u;
        uint16_t cal_readback = 0u;
        if (!ina219_read_reg(INA219_REG_CONFIG, &cfg_readback) ||
            cfg_readback != (uint16_t)INA219_CONFIG_VAL ||
            !ina219_read_reg(INA219_REG_CALIBRATION, &cal_readback) ||
            cal_readback != (uint16_t)INA219_CAL_VAL) {
            s_ina_configured = false;
            s_ina_valid = false;
            sensor_debug("ina219 config/cal lost on recheck");
            return false;
        }
    }

    uint16_t raw_curr = 0;
    if (!ina219_read_reg(INA219_REG_CURRENT, &raw_curr)) {
        s_ina_valid = false;
        return false;
    }

    /* The register is already the answer, in mA: two's complement 16-bit, one count = one mA,
     * because Equation 4 divides by 4096 and CAL is 4096. Nothing here scales it, and nothing may
     * be added later: the trip point, the telemetry current_ma field and the state line's cur= are
     * all plain mA, which is what hw_sensors.h's 1 mA-per-count tie protects.
     */
    s_current_ma    = (int16_t)raw_curr;
    s_ina_valid     = true;
    s_ocp_last_ok_ms = now_ms;
    next_sample(&s_v2_current_seq);

    /* Full scale, announced - not clamped into silence. The analogue front end pins the register at
     * the PGA range (Table 7: the 80 mV column stops at decimal 8000), so a load harder than 8 A
     * reads exactly the ceiling and is indistinguishable from a genuine 8 A draw by the number
     * alone. Saying so on the debug channel is what keeps a trip that DID fire from being blamed on
     * a sensor that "only saw 8000 mA", and keeps a reading at the ceiling from ever being read as
     * an ordinary load. The reading itself is not zeroed or widened: it is still a valid sample, it
     * is simply known to be a lower bound. Throttled to one line per second like every other report
     * on this channel, so a sustained short cannot drown the loop.
     */
    if ((s_current_ma >= (int16_t)BYPASS_OCP_SENSOR_MAX_MA) ||
        (s_current_ma <= (int16_t)(0 - BYPASS_OCP_SENSOR_MAX_MA))) {
        if ((uint32_t)(now_ms - s_oc_range_report_ms) >= 1000u) {
            s_oc_range_report_ms = now_ms;
            sensor_debug("ina219 pinned at %dmA full scale: rail >= this, not a clamp",
                              (int)BYPASS_OCP_SENSOR_MAX_MA);
        }
    }

    /* Feed the display track from the raw value that was just stored. Nothing reads back from
       s_current_ma_smooth into s_current_ma, into out_ma below, or into the full-scale report
       above, so the trip's 2-sample debounce, its ~4 ms latency and s_oc_peak_ma all still see the
       untouched sample; only the telemetry frame takes the averaged path. */
    push_current_ma(s_current_ma);

    if (out_ma) {
        *out_ma = s_current_ma;
    }
    return true;
}

/* The guard's armed predicate, and the only place its timestamp is read. Both the 1 Hz state line
 * and main.c's "OCP UNARMED" warning ask this function, so the report an operator reads and the
 * protection actually in force cannot drift apart. Note that a failed transaction clears s_ina_valid
 * on the way out above, which disarms here - a sensor that is not answering must never look like a
 * load that is not drawing current.
 * s_ina_configured is required too: it latches only after ina219_configure() has read BOTH the
 * CONFIG and CALIBRATION words back, so an armed guard is always reading a device whose mode
 * and range were verified, never merely one that ACKed a byte. Every current path sets
 * s_ina_valid only below that latch, and the recheck failure clears the two together, so this
 * term rides along as a no-op on those sequences; it is what keeps the predicate honest to its
 * own name if one ever drifts.
 */
bool hw_sensors_ocp_armed(uint32_t now_ms) {
    if (!s_ina_valid) {
        return false;
    }
    if (!s_ina_configured) {
        return false;
    }
    return (uint32_t)(now_ms - s_ocp_last_ok_ms) < BYPASS_OCP_UNARMED_MS;
}

int16_t hw_sensors_ocp_current_ma(void) {
    return s_current_ma;
}

/* =============================================================================
 * AHT21 Digital Temp / Humidity Driver
 * ============================================================================= */
static uint8_t s_aht_fail_count = 0;

/* CRC-8 over the first six bytes of an AHT21 status+measurement response (polynomial 0x31 =
 * x^8+x^5+x^4+1, init 0xFF, MSB first, no final xor), implemented exactly as the mainline driver on
 * this machine does it at firmware/rp2040/src/hwcc_aht21.c:84-98 and checked the same way there at
 * :283-284. The seventh byte of the read below is this CRC, and until now it was clocked in and
 * thrown away while only bit7 of the status byte was inspected - so a frame corrupted on the bus
 * (SDA sampled a bit early, a 400 kHz edge right at the pull-up's rise time) still looked like a
 * completed conversion, set s_t_ambient_aht and s_aht_valid, and went out on the wire as a live
 * reading. A mismatch is counted into s_aht_fail_count, the counter that already owns AHT21
 * failures, so five of them take the sensor invalid exactly like five failed transactions do.
 */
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
                    if (++s_aht_fail_count >= 5u) {
                        s_aht_valid = false;
                    }
                    s_aht_timer_ms = now_ms;
                }
            }
            break;
        }
        case AHT_STATE_WAIT_MEAS: {
            if (now_ms - s_aht_timer_ms >= 80u) {
                uint8_t rx[7];
                bool ok = false;
                s_v2_aht_quality = V2_UNAVAILABLE;
                if (i2c_read_timeout_us(i2c0, AHT21_ADDR, rx, 7, false, I2C_TIMEOUT_US) == 7) {
                    s_v2_aht_quality = V2_INVALID;
                    if ((rx[0] & 0x80u) == 0u && aht21_crc8(rx) == rx[6]) {
                        /* Conversion complete and the frame checks out: extract 20-bit temperature value */
                        uint32_t st = (((uint32_t)rx[3] & 0x0Fu) << 16) | ((uint32_t)rx[4] << 8) | rx[5];
                        float t_c = ((float)st * 200.0f / 1048576.0f) - 50.0f;
                        s_t_ambient_aht = (int16_t)lroundf(t_c * 10.0f);
                        s_aht_valid = true;
                        s_aht_fail_count = 0;
                        ok = true;
                        const int32_t centi_c = (int32_t)(((uint64_t)st * 20000u + 524288u) >> 20) - 5000;
                        if (centi_c >= -4000 && centi_c <= 8500) {
                            s_v2_aht_centi_c = (int16_t)centi_c;
                            s_v2_aht_ms = now_ms;
                            next_sample(&s_v2_aht_seq);
                            s_v2_aht_quality = V2_VALID;
                        }
                    }
                }
                if (!ok) {
                    if (++s_aht_fail_count >= 5u) {
                        s_aht_valid = false;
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
static repeating_timer_t s_pump_timer;
static volatile pump_tach_t s_pump_a_tach;
static volatile pump_tach_t s_pump_b_tach;
static bool s_pump_a_valid;
static bool s_pump_b_valid;

static bool sample_pumps(repeating_timer_t *timer) {
    (void)timer;
    const uint32_t now_us = time_us_32();
    const uint32_t levels = gpio_get_all();
    pump_sample(&s_pump_a_tach, levels & (1u << PIN_RP_PUMP_A_TACH), now_us);
    pump_sample(&s_pump_b_tach, levels & (1u << PIN_RP_PUMP_B_TACH), now_us);
    return true;
}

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

    const uint32_t irq_state = save_and_disable_interrupts();
    uint16_t cnt_a = pwm_get_counter(slice_a);
    uint16_t cnt_b = pwm_get_counter(slice_b);
    const pump_window_t window_a = s_pump_a_tach.window;
    const pump_window_t window_b = s_pump_b_tach.window;
    s_pump_a_tach.window = (pump_window_t){0};
    s_pump_b_tach.window = (pump_window_t){0};
    restore_interrupts(irq_state);
    uint16_t cnt_f = pwm_get_counter(slice_f);

    uint16_t delta_a = (uint16_t)(cnt_a - s_last_tach_pump_a);
    uint16_t delta_b = (uint16_t)(cnt_b - s_last_tach_pump_b);
    uint16_t delta_f = (uint16_t)(cnt_f - s_last_tach_fan);

    s_last_tach_pump_a = cnt_a;
    s_last_tach_pump_b = cnt_b;
    s_last_tach_fan    = cnt_f;

#ifdef HWCC_SENSOR_TRACE
    s_tach_a_raw = delta_a;
    s_tach_a_filtered = window_a.falls;
    s_tach_b_raw = delta_b;
    s_tach_b_filtered = window_b.falls;
#endif
    s_pump_a_valid = pump_rpm(&window_a, delta_a, dt_ms, &s_rpm_pump_a);
    s_pump_b_valid = pump_rpm(&window_b, delta_b, dt_ms, &s_rpm_pump_b);
    s_fan_valid = tach_rpm(delta_f, dt_ms, &s_rpm_fan);
    s_v2_rpm_seen = true;
}

static void poll_flow(uint32_t now_ms) {
    s_last_flow_calc_ms = now_ms;

    flow_v2_capture_t snapshot;
    const uint32_t irq_state = save_and_disable_interrupts();
    const uint32_t now_us = time_us_32();
    flow_v2_snapshot(&s_v2_capture, &snapshot);
#ifdef HWCC_SENSOR_TRACE
    const uint32_t raw = s_raw_edges;
    const uint32_t rejected = s_rejected_edges;
    uint32_t stamps[4], low_us[4];
    for (unsigned i = 0; i < 4; ++i) {
        const unsigned slot = (raw + i) & 3u;
        stamps[i] = s_raw_us[slot];
        low_us[i] = s_raw_low_us[slot];
    }
#endif
    restore_interrupts(irq_state);
    flow_v2_estimate(&s_v2_meter, &snapshot, now_ms, now_us);
    s_flow_lpm = s_v2_meter.sample.display_x100;
#ifdef HWCC_SENSOR_TRACE
    const flow_period_t *period = &s_v2_meter.period;
    snprintf(s_trace, sizeof s_trace,
        "sensor ms=%lu raw=%lu rejected=%lu us=%lu,%lu,%lu,%lu span=%u/%lu pending=%u "
        "B=%u/%lu valid=%u A=%u/%lu a_valid=%u low=%lu,%lu,%lu,%lu",
        (unsigned long)now_ms, (unsigned long)raw, (unsigned long)rejected,
        (unsigned long)stamps[0], (unsigned long)stamps[1],
        (unsigned long)stamps[2], (unsigned long)stamps[3],
        (unsigned)period->intervals, (unsigned long)period->span_us, (unsigned)period->pending,
        (unsigned)s_tach_b_raw, (unsigned long)s_tach_b_filtered, (unsigned)s_pump_b_valid,
        (unsigned)s_tach_a_raw, (unsigned long)s_tach_a_filtered, (unsigned)s_pump_a_valid,
        (unsigned long)low_us[0], (unsigned long)low_us[1],
        (unsigned long)low_us[2], (unsigned long)low_us[3]);
#endif
}

/* =============================================================================
 * Public Hardware Sensors APIs
 * ============================================================================= */
void hw_sensors_init(void) {
    /* 1. SPI0 Init for MCP3204 ADC */
    spi_init(spi0, SPI_ADC_HZ);
    spi_set_format(spi0, 8, SPI_CPOL_0, SPI_CPHA_0, SPI_MSB_FIRST);
    gpio_set_function(PIN_RP_ADC_SCK, GPIO_FUNC_SPI);
    gpio_set_function(PIN_RP_ADC_MOSI, GPIO_FUNC_SPI);
    gpio_set_function(PIN_RP_ADC_MISO, GPIO_FUNC_SPI);
    gpio_init(PIN_RP_ADC_CS);
    gpio_put(PIN_RP_ADC_CS, 1);
    gpio_set_dir(PIN_RP_ADC_CS, GPIO_OUT);

    /* 2. I2C0 Init for INA219 and AHT21 */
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

    /* 3. Tachometer PWM Slices (channel B falling edge counter) */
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

    /* If timer allocation fails, missing samples keep both pumps invalid. */
    add_repeating_timer_us(-PUMP_SAMPLE_US, sample_pumps, NULL, &s_pump_timer);

    /* 4. Flow Meter GPIO Falling Edge IRQ */
    gpio_init(PIN_RP_FLOW);
    gpio_set_dir(PIN_RP_FLOW, GPIO_IN);
    gpio_pull_up(PIN_RP_FLOW);
    gpio_set_irq_enabled_with_callback(PIN_RP_FLOW, GPIO_IRQ_EDGE_FALL, true, flow_gpio_irq_callback);
#ifdef HWCC_SENSOR_TRACE
    gpio_set_irq_enabled(PIN_RP_FLOW, GPIO_IRQ_EDGE_RISE, true);
#endif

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
    poll_mcp3204_v2(now_ms);
    /* The INA219 reading is not taken here: hw_sensors_ocp_sample() runs from the main loop at
       500 Hz so the overcurrent guard does not have to wait for this 20 ms tick. */
    poll_aht21(now_ms);
    if (now_ms - s_last_flow_calc_ms >= FLOW_WINDOW_MIN_MS) {
        poll_flow(now_ms);
    }
}

void hw_sensors_fill_telemetry(bypass_telemetry_frame_t *frame) {
    if (!frame) return;

    frame->t_water_in   = s_t_water_in;
    frame->t_water_out  = s_t_water_out;
    frame->t_ambient    = s_aht_valid ? s_t_ambient_aht : s_t_ambient_ntc;
    frame->rpm_pump_a   = s_rpm_pump_a;
    frame->rpm_pump_b   = s_rpm_pump_b;
    frame->rpm_fan      = s_rpm_fan;
    frame->flow_lpm     = s_flow_lpm;
    /* The uplink/display track: the smoothed average of the same sample series, not the raw store.
       hw_sensors_ocp_current_ma() above still returns s_current_ma raw, which is what main.c's 5 A
       trip and the 1 Hz state line's cur= read, so the two tracks are separate by construction and
       agree in steady state. */
    frame->current_ma   = s_current_ma_smooth.avg;

    uint8_t flags = 0;
    if (s_aht_valid) flags |= BYPASS_STATUS_AHT_OK;
    if (s_ina_valid) flags |= BYPASS_STATUS_INA_OK;
    if (s_adc_valid) flags |= BYPASS_STATUS_ADC_OK;
    frame->status_flags = flags;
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
    for (unsigned role = 0; role < sizeof(ntc_channel); ++role) {
        v2_temp_t sample = s_ntc[role];
        sample.age_ms = sample.seq ? now_ms - s_ntc_sample_ms[role] : UINT32_MAX;
        inputs->temperature[role] = sample;
    }
    inputs->temperature[V2_TEMP_COLD_PLATE] = (v2_temp_t){
        .quality = V2_UNAVAILABLE,
        .age_ms = UINT32_MAX,
    };
    /* Publish a window due at the deadline before the controller judges it. */
    poll_tachometers(now_ms);
    inputs->rpm[0] = s_rpm_pump_a;
    inputs->rpm[1] = s_rpm_pump_b;
    inputs->rpm[2] = s_rpm_fan;
    inputs->rpm_window_ms = s_last_tach_calc_ms;
    inputs->rpm_window_duration_ms = s_tach_interval_ms;
    inputs->rpm_valid = 0;
    if (s_v2_rpm_seen && now_ms - s_last_tach_calc_ms <= 600u) {
        if (s_fan_valid) inputs->rpm_valid |= 4u;
        if (s_pump_a_valid) inputs->rpm_valid |= 1u;
        if (s_pump_b_valid) inputs->rpm_valid |= 2u;
    }
}
