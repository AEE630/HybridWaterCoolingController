/* RP2040 v2 pump, fan and sensor pins. Panel and 1-Wire pins are in boards/pico_v2.h. */
#ifndef HWCC_V2_PINS_H
#define HWCC_V2_PINS_H

#include <stdint.h>

/* --- Actuators: PWM Outputs (25 kHz) --- */
#define PIN_RP_PUMP_A_PWM   11u  /* Slice 5, Channel B */
#define PIN_RP_PUMP_B_PWM   10u  /* Slice 5, Channel A */
#define PIN_RP_FAN_PWM       8u  /* Slice 4, Channel A */

/* --- Actuators: PMOS Switch Gate Drivers (Active HIGH: 1=ON, 0=OFF) --- */
#define PIN_RP_PUMP_A_SWDRV 28u
#define PIN_RP_PUMP_B_SWDRV 22u
#define PIN_RP_FAN_SWDRV     9u

/* --- Sensors: Tachometer Pulse Inputs (PWM B Channel Falling Edge Counter) --- */
#define PIN_RP_PUMP_A_TACH   3u  /* Slice 1, Channel B */
#define PIN_RP_PUMP_B_TACH   5u  /* Slice 2, Channel B */
#define PIN_RP_FAN_TACH      1u  /* Slice 0, Channel B */

/* --- Sensors: Hall Flow Meter Pulse Input (GPIO Falling Edge IRQ) --- */
/* Onboard Pico VBUS divider, input only. Set HWCC_VBUS_SENSE=0 on boards without it. */
#ifndef HWCC_VBUS_SENSE
#define HWCC_VBUS_SENSE 1
#endif
#define PIN_RP_VBUS_SENSE 24u

#define PIN_RP_FLOW          7u

/* I2C0: INA219 and AHT21 */
#define PIN_RP_I2C_SDA      20u
#define PIN_RP_I2C_SCL      21u

/* -----------------------------------------------------------------------------
 * Compile-time hardware sanity assertions
 * ----------------------------------------------------------------------------- */

/* Tachometer inputs must fall on PWM B channels (odd numbered GPIOs) */
_Static_assert(PIN_RP_PUMP_A_TACH % 2u == 1u, "Pump A tach must be PWM B channel");
_Static_assert(PIN_RP_PUMP_B_TACH % 2u == 1u, "Pump B tach must be PWM B channel");
_Static_assert(PIN_RP_FAN_TACH    % 2u == 1u, "Fan tach must be PWM B channel");

/* Tachometer slices must be independent */
_Static_assert(PIN_RP_PUMP_A_TACH / 2u != PIN_RP_PUMP_B_TACH / 2u, "Tach slices must be independent");
_Static_assert(PIN_RP_PUMP_A_TACH / 2u != PIN_RP_FAN_TACH    / 2u, "Tach slices must be independent");
_Static_assert(PIN_RP_PUMP_B_TACH / 2u != PIN_RP_FAN_TACH    / 2u, "Tach slices must be independent");

/* PWM slices must not be occupied by tachometer pulse counting */
_Static_assert(PIN_RP_PUMP_A_PWM / 2u != PIN_RP_PUMP_A_TACH / 2u &&
               PIN_RP_PUMP_A_PWM / 2u != PIN_RP_PUMP_B_TACH / 2u &&
               PIN_RP_PUMP_A_PWM / 2u != PIN_RP_FAN_TACH    / 2u, "Pump A PWM slice conflict with tach");
_Static_assert(PIN_RP_PUMP_B_PWM / 2u != PIN_RP_PUMP_A_TACH / 2u &&
               PIN_RP_PUMP_B_PWM / 2u != PIN_RP_PUMP_B_TACH / 2u &&
               PIN_RP_PUMP_B_PWM / 2u != PIN_RP_FAN_TACH    / 2u, "Pump B PWM slice conflict with tach");
_Static_assert(PIN_RP_FAN_PWM    / 2u != PIN_RP_PUMP_A_TACH / 2u &&
               PIN_RP_FAN_PWM    / 2u != PIN_RP_PUMP_B_TACH / 2u &&
               PIN_RP_FAN_PWM    / 2u != PIN_RP_FAN_TACH    / 2u, "Fan PWM slice conflict with tach");

/* Two PWM outputs on the SAME slice are legal only on different channels: a slice has one counter,
   one TOP and one divider, but a separate compare register per channel. The two pump PWMs (GP11/GP10)
   are slice 5 channel B/A and the fan (GP8) is slice 4 channel A, so all three pairs pass - and this
   is what catches it if a pin is moved onto a channel that is already carrying a carrier.
 */
_Static_assert(PIN_RP_PUMP_A_PWM / 2u != PIN_RP_PUMP_B_PWM / 2u ||
               PIN_RP_PUMP_A_PWM % 2u != PIN_RP_PUMP_B_PWM % 2u, "Two pump PWMs must not share a channel");
_Static_assert(PIN_RP_FAN_PWM    / 2u != PIN_RP_PUMP_A_PWM / 2u ||
               PIN_RP_FAN_PWM    % 2u != PIN_RP_PUMP_A_PWM % 2u, "Fan and pump A PWM must not share a channel");
_Static_assert(PIN_RP_FAN_PWM    / 2u != PIN_RP_PUMP_B_PWM / 2u ||
               PIN_RP_FAN_PWM    % 2u != PIN_RP_PUMP_B_PWM % 2u, "Fan and pump B PWM must not share a channel");

#endif /* HWCC_V2_PINS_H */
