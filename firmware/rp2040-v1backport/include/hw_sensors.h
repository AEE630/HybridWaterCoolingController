/**
 * @file hw_sensors.h
 * @brief RP2040 Bypass Direct Firmware - Hardware Sensors Interface
 *
 * Interfaces for:
 * - SPI0 MCP3204 12-bit ADC (NTC water in, water out, ambient fallback)
 * - I2C0 INA219 (current monitor) & AHT21 (temperature/humidity)
 * - Tachometers on PWM slices (Pump A: GP3, Pump B: GP5, Fan: GP1)
 * - Hall Flow Meter on GP7 (GPIO falling edge IRQ)
 */

#ifndef HW_SENSORS_H
#define HW_SENSORS_H

#include "bypass_proto.h"
#include <stdint.h>
#include <stdbool.h>

#ifdef __cplusplus
extern "C" {
#endif

/**
 * @brief Initialize all sensor hardware peripherals.
 */
void hw_sensors_init(void);

/**
 * @brief Periodic sensor polling routine (called in 50 Hz control loop).
 *
 * @param now_ms Current timestamp in milliseconds
 */
void hw_sensors_poll(uint32_t now_ms);

/**
 * @brief How stale a current sample may be before the overcurrent guard counts as unarmed.
 *
 * Lives here, next to its owner, because the sampler is the only writer of the timestamp this
 * window is measured against and the only source of the reading it protects. main.c asks the
 * predicate below instead of keeping a second copy of either - a second copy is how a published
 * number goes stale.
 */
#define BYPASS_OCP_UNARMED_MS 1000u

/* =============================================================================
 * INA219 rail-current range: the electrical facts the overcurrent guard sits on
 * =============================================================================
 *
 * These live in the sampler's header, next to BYPASS_OCP_UNARMED_MS, because the trip point
 * main.c defines is only meaningful if it falls inside the current this driver can physically
 * report, and that relationship has to be checkable at compile time from both files. What that
 * check exists to prevent: with the shunt full scale at 40 mV and a 10 mohm sense resistor the
 * Current register pins at 4000 counts, so a 5000 mA trip point sat ABOVE the maximum value the
 * sensor could ever return - a real short read a steady 4000 mA, looked like an ordinary load,
 * and the guard could not latch. The selftest hides it because it injects its number past the
 * sampler entirely.
 *
 * Datasheet facts, taken from the copy on this machine at
 * scratch/orch_datasheet/ina219.txt (Texas Instruments INA219, ZHCSFN9G):
 *   - Equation 4: Current register = Shunt register x Calibration register / 4096.
 *     NOT /32768, and the scaling is not free-standing: it is the shunt register's own value.
 *   - Shunt voltage register LSB is 10 uV, two's complement, so the register holds 100 counts
 *     per mV of shunt drop.
 *   - Table 3/4 (Configuration bit 12:11, PG1:PG0): 00 = 40 mV range, 01 = 80 mV, 10 = 160 mV,
 *     11 = 320 mV (the power-on default).
 *   - Table 7 pins the register at the selected range: the 40 mV column stops at decimal 4000,
 *     the 80 mV column at 8000. The clip is in the analogue front end, so lowering CAL cannot
 *     buy range - it only rescales the number that is already pinned.
 *   - Calibration = 0.04096 / (current_LSB x Rshunt), which at 1 mA and 10 mohm is 4096 = 0x1000.
 */
#define INA219_SHUNT_RES_MOHM     10u       /* documented sense resistor: 0.01 ohm */
#define INA219_PGA_SHIFT          11u       /* PG0 is bit 11, PG1 is bit 12 */
#define INA219_PGA_CODE           1u        /* 01 = 80 mV shunt full scale (Table 4) */
#define INA219_CONFIG_BASE        0x019Fu   /* BRNG=0 16V bus, BADC=SADC=12-bit, MODE=continuous, PG=00 */
#define INA219_CONFIG_VAL         (INA219_CONFIG_BASE | (INA219_PGA_CODE << INA219_PGA_SHIFT))
#define INA219_CAL_VAL            4096u     /* 0x1000 */
#define INA219_SHUNT_LSB_UV       10u
#define INA219_SHUNT_FSR_MV       (40u << INA219_PGA_CODE)              /* 80 mV at PGA code 1 */
#define INA219_SHUNT_FSR_COUNTS   (100u * INA219_SHUNT_FSR_MV)          /* counts at full scale */

/* current_LSB in mA: 40.96 / (CAL x Rshunt_ohm) = 40960 / (CAL x Rshunt_mohm). */
#define INA219_CURRENT_LSB_MA     (40960u / (INA219_CAL_VAL * INA219_SHUNT_RES_MOHM))

/* The largest current this driver can report at all, in mA: the shunt register at its PGA full
 * scale, run through Equation 4, times current_LSB. This is BYPASS_OCP_SENSOR_MAX_MA rather than
 * a second spelling of the trip point - one fact, one owner, asserted against the trip in main.c. */
#define BYPASS_OCP_SENSOR_MAX_MA  ((INA219_SHUNT_FSR_COUNTS * INA219_CAL_VAL / 4096u) * INA219_CURRENT_LSB_MA)

/* Compile-time ties. Each one fails the build for the mutation it is named after:
 *   - INA219_CONFIG_VAL == 0x099F: the literal bytes written to the CONFIG register. Reaching for
 *     40 mV again (0x019F) does not compile, so the unreachable-trip bug class cannot come back
 *     as a silent one-character edit.
 *   - the PGA field decoded out of the written word equals INA219_PGA_CODE: the range the ceiling
 *     is computed from and the range the chip is actually set to cannot drift apart.
 *   - current_LSB is exactly 1 mA: the telemetry current_ma field, the trip point and the state
 *     line's cur= are all plain mA, so a CAL or Rshunt edit that changed the LSB is a contract
 *     change, not a local tuning.
 *   - the ceiling fits int16_t, and still exceeds the trip point (asserted in main.c, which owns
 *     the trip). */
_Static_assert(INA219_CONFIG_VAL == 0x099Fu,
               "bypass_ina219_config_bytes_changed: CONFIG must stay 0x099F (80 mV shunt range, 8 A reportable)");
_Static_assert(((INA219_CONFIG_VAL >> INA219_PGA_SHIFT) & 0x3u) == INA219_PGA_CODE,
               "bypass_ina219_pga_field_must_match INA219_PGA_CODE: the range the ceiling is computed from must be the range written to the chip");
_Static_assert(INA219_CAL_VAL == 0x1000u,
               "bypass_ina219_cal_bytes_changed: CAL must stay 0x1000 for 1 mA per Current-register count");
_Static_assert(INA219_CURRENT_LSB_MA == 1u,
               "bypass_ina219_current_lsb_is_1ma: current_ma, BYPASS_OCP_TRIP_MA and cur= are all plain mA");
_Static_assert(INA219_SHUNT_FSR_COUNTS <= 32767u,
               "bypass_ina219_shunt_full_scale_must_fit_the_signed_16bit_shunt_register");
_Static_assert(BYPASS_OCP_SENSOR_MAX_MA <= 32767,
               "bypass_ina219_reportable_ceiling_must_fit_the_int16_t_current_reading");

/**
 * @brief Sample the load-rail current for the overcurrent guard.
 *
 * Call this from the main context on every loop iteration; the function
 * rate-limits itself. It is the sole writer of the current reading and of the
 * INA219 validity flag, so the 50 Hz telemetry path only publishes whatever
 * this leaves behind.
 *
 * A failed transaction returns false rather than zero: a sensor that is not
 * answering must never look like a load that is not drawing current.
 *
 * @param now_ms   Current timestamp in milliseconds
 * @param out_ma   Receives the fresh reading in mA when true is returned
 * @return true only when a new, valid sample was taken by this call
 */
bool hw_sensors_ocp_sample(uint32_t now_ms, int16_t *out_ma);

/**
 * @brief Whether the overcurrent guard currently has a live current feed to protect the rail.
 *
 * True only while the last valid sample is younger than BYPASS_OCP_UNARMED_MS. The state line's
 * arm= field and main.c's "OCP UNARMED" warning both ask THIS predicate and nothing else, so the
 * two can never disagree about whether protection is running.
 *
 * A selftest injection cannot influence it: the injection overwrites a local copy of the reading
 * in the caller, never the sampler's timestamp.
 *
 * @param now_ms Current timestamp in milliseconds
 * @return true when a fresh-enough valid sample backs the guard
 */
bool hw_sensors_ocp_armed(uint32_t now_ms);

/**
 * @brief The last genuine rail current in mA, straight from the sampler's own variable.
 *
 * The single read path for the RAW number: main.c keeps no copy of it, so the 1 Hz state line can
 * never drift from what the guard trips on. The frame carries the sampler's smoothed average of
 * the same series, so cur= and frame->current_ma can differ during a load step. Returns the last
 * value, 0 before the first successful sample - read hw_sensors_ocp_armed() to know if it is real.
 */
int16_t hw_sensors_ocp_current_ma(void);

/**
 * @brief Populate the uplink telemetry frame with the latest sensor data.
 *
 * @param frame Pointer to telemetry frame
 */
void hw_sensors_fill_telemetry(bypass_telemetry_frame_t *frame);

#ifdef HWCC_SENSOR_TRACE
const char *hw_sensors_trace(void);
#endif

#include "controller_v2.h"
void hw_sensors_v2_snapshot(uint32_t now_ms, const v2_config_t *config,
                           uint16_t flow_stop_ms, v2_inputs_t *inputs);

#ifdef __cplusplus
}
#endif

#endif /* HW_SENSORS_H */
