/**
 * @file hw_sensors.h
 * @brief RP2040 v2 - Hardware Sensors Interface
 *
 * Interfaces for:
 * - I2C0 INA219 (current monitor) & AHT21 (temperature/humidity)
 * - Tachometers on PWM slices (Pump A: GP3, Pump B: GP5, Fan: GP1)
 * - Hall Flow Meter on GP7 (GPIO falling edge IRQ)
 */

#ifndef HW_SENSORS_H
#define HW_SENSORS_H

#include "controller_v2.h"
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
 * @brief Poll background sensors from the board loop.
 *
 * @param now_ms Current timestamp in milliseconds
 */
void hw_sensors_poll(uint32_t now_ms);

/* INA219 rail-current range (Texas Instruments INA219, ZHCSFN9G).
 * The 80 mV shunt range and 10 mohm resistor provide 8000 mA full scale.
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

#define INA219_SENSOR_MAX_MA  ((INA219_SHUNT_FSR_COUNTS * INA219_CAL_VAL / 4096u) * INA219_CURRENT_LSB_MA)

_Static_assert(INA219_CONFIG_VAL == 0x099Fu,
               "ina219_config_bytes_changed: CONFIG must stay 0x099F (80 mV shunt range, 8 A reportable)");
_Static_assert(((INA219_CONFIG_VAL >> INA219_PGA_SHIFT) & 0x3u) == INA219_PGA_CODE,
               "ina219_pga_field_must_match INA219_PGA_CODE: the range the ceiling is computed from must be the range written to the chip");
_Static_assert(INA219_CAL_VAL == 0x1000u,
               "ina219_cal_bytes_changed: CAL must stay 0x1000 for 1 mA per Current-register count");
_Static_assert(INA219_CURRENT_LSB_MA == 1u,
               "ina219_current_lsb_is_1ma: telemetry and raw current are in mA");
_Static_assert(INA219_SHUNT_FSR_COUNTS <= 32767u,
               "ina219_shunt_full_scale_must_fit_the_signed_16bit_shunt_register");
_Static_assert(INA219_SENSOR_MAX_MA <= 32767,
               "ina219_reportable_ceiling_must_fit_the_int16_t_current_reading");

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

bool hw_sensors_ocp_armed(uint32_t now_ms);

void hw_sensors_v2_snapshot(uint32_t now_ms, const v2_config_t *config,
                           uint16_t flow_stop_ms, v2_inputs_t *inputs);

#ifdef __cplusplus
}
#endif

#endif /* HW_SENSORS_H */
