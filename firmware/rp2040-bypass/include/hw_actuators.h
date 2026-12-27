/**
 * @file hw_actuators.h
 * @brief RP2040 Bypass Direct Firmware - Actuator Control Interface
 *
 * Microsecond direct writing to PWM registers (25 kHz, 0..100% logical -> 5000..0 counts:
 * the carriers are ACTIVE LOW, so the compare is written inverted) and GPIO registers
 * (PMOS SWDRV GP28, GP22, GP9, active HIGH).
 */

#ifndef HW_ACTUATORS_H
#define HW_ACTUATORS_H

#include <stdint.h>
#include <stdbool.h>

#ifdef __cplusplus
extern "C" {
#endif

#define ACTUATOR_PWM_FREQ_HZ    25000u
#define ACTUATOR_PWM_WRAP       4999u
#define ACTUATOR_PWM_MAX_LEVEL  5000u

/* The compare value that means OFF. The three PWM inputs are ACTIVE LOW - the load's drive is the
 * carrier's LOW time - so 0 counts (always low) is 100 % and the always-high level, wrap + 1 =
 * 5000 counts, is 0 %. Equal to ACTUATOR_PWM_MAX_LEVEL by value and named apart because one is a
 * range bound and this one is the safe state: hw_actuators_init() loads it on every channel before
 * it starts a slice, hw_actuators_early_init() drives the pads high, and every zero-duty write
 * lands here. */
#define ACTUATOR_PWM_LEVEL_OFF  ACTUATOR_PWM_MAX_LEVEL

/* The driver's own duty ceiling, in percent: hw_actuators_apply() clamps every incoming duty to this
 * BEFORE storing it, and the stored value is exactly what hw_actuators_get_duties() reports - on the
 * 1 Hz state line and in the uplink frame's applied-duty bytes. It is a ceiling, not a scale: 100 %
 * is the widest number this driver can ever hand out, which is why one uint8_t is enough for three
 * of them on the wire (main.c ties this to BYPASS_TELEM_DUTY_MAX_PERCENT at compile time). */
#define ACTUATOR_DUTY_MAX_PERCENT 100u

/**
 * @brief Early safe initialization of actuator pins before peripheral setup.
 *
 * Immediately drives all PMOS switch drivers to LOW (OFF) and all PWM pins to LOW.
 */
void hw_actuators_early_init(void);

/**
 * @brief Initialize PWM slices and GPIOs for actuators.
 */
void hw_actuators_init(void);

/**
 * @brief Apply incoming control commands with microsecond direct register writes.
 *
 * @param duty_pump_a Pump A duty cycle (0..100)
 * @param duty_pump_b Pump B duty cycle (0..100)
 * @param duty_fan    Fan duty cycle (0..100)
 * @param switches    PMOS switch bitmask (bit0: Pump A, bit1: Pump B, bit2: Fan)
 */
void hw_actuators_apply(uint8_t duty_pump_a, uint8_t duty_pump_b, uint8_t duty_fan, uint8_t switches);

/**
 * @brief Get currently applied PMOS switch bitmask.
 */
uint8_t hw_actuators_get_switches(void);

/**
 * @brief Get currently applied duty cycles.
 *
 * Each out-param receives the percent hw_actuators_apply() stored AFTER clamping it to
 * ACTUATOR_DUTY_MAX_PERCENT, i.e. the duty the driver is running, not the duty some control frame
 * asked for. A caller that wants the difference between the two must remember the command itself;
 * this function cannot report it. A NULL out-param is ignored, not written.
 */
void hw_actuators_get_duties(uint8_t *duty_pump_a, uint8_t *duty_pump_b, uint8_t *duty_fan);

#ifdef __cplusplus
}
#endif

#endif /* HW_ACTUATORS_H */
