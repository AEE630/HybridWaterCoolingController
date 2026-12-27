/**
 * @file pins.h
 * @brief RP2040 Bypass Direct Firmware - Hardware Pin Mapping
 * 
 * Pins follow the HWCC unified hardware pinout:
 * - PWM: Pump A (GP11), Pump B (GP10), Fan (GP8)
 * - Switch Drivers: Pump A (GP28), Pump B (GP22), Fan (GP9)
 * - Tachometer Inputs: Pump A (GP3), Pump B (GP5), Fan (GP1)
 * - Flow Meter: GP7
 * - SPI0 ADC (MCP3204): SCK (GP18), MOSI (GP19), MISO (GP16), CS (GP17)
 * - I2C0 Bus (INA219 / AHT21): SDA (GP20), SCL (GP21)
 * - USB CDC: control, telemetry and debug (no UART interface on this board)
 */

#ifndef BYPASS_PINS_H
#define BYPASS_PINS_H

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

/* --- Bus: SPI0 MCP3204 12-bit ADC --- */
#define PIN_RP_ADC_SCK      18u
#define PIN_RP_ADC_MOSI     19u
#define PIN_RP_ADC_MISO     16u
#define PIN_RP_ADC_CS       17u

/* --- Bus: I2C Bus (INA219 Current & AHT21 Temp/Humidity) ---
 * The instance is i2c0 in code (src/hw_sensors.c calls i2c_init(i2c0, ...)); doc blocks outside this tree
 * (docs/development/, firmware/rp2040/) that say "I2C1" mean the same two wires. Do not read an instance number off this header:
 * the GPIOs are the contract, the sdk_i2c_instance is whatever the driver opens. The alternative
 * function each pin takes on is not stated here because that table is RP2040 datasheet material and
 * is not what the driver depends on. */
#define PIN_RP_I2C_SDA      20u
#define PIN_RP_I2C_SCL      21u

/* --- No hardware serial interface ---
 * This board does not bring out a UART connector, so uart0 is not initialised at all.
 *
 * PIN PARITY: the values above are byte-for-byte the shared-signal rows of the authoritative table,
 * firmware/rp2040/include/hwcc/pins.h (pump PWM 11/10, fan PWM 8, SWDRV 28/22/9, tach 3/5/1,
 * flow 7, ADC SCK/MOSI/MISO/CS 18/19/16/17, I2C SDA/SCL 20/21). Where the two trees differ it is
 * only in what each one does NOT allocate: the mainline header additionally reserves GP0/GP2 as
 * UART0 TX/CTS and GP4/GP6 as the CAN backend, and this firmware drives neither.
 *
 * GP0 / GP1 / GP2 are therefore NOT a serial port and must not be treated as one - GP1 in particular
 * is the fan tachometer input above, which the silicon happens to also list as a possible UART0 RX
 * alternative. Debug text, telemetry and control all share the single TinyUSB CDC interface; see the
 * frame types in bypass_dbg.h and bypass_proto.h.
 *
 * (For reference, the silicon pairs UART0 TX with GP0/12/16/28 and UART0 RX with GP1/13/17 only -
 * GP2/14/18 are CTS, never RX.)
 */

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
   Parity with the authoritative mainline table: firmware/rp2040/include/hwcc/pins.h carries exactly
   these three assertions; this header had none of them, which left a same-channel collision as a
   silent duty-stealing bug rather than a compile error. */
_Static_assert(PIN_RP_PUMP_A_PWM / 2u != PIN_RP_PUMP_B_PWM / 2u ||
               PIN_RP_PUMP_A_PWM % 2u != PIN_RP_PUMP_B_PWM % 2u, "Two pump PWMs must not share a channel");
_Static_assert(PIN_RP_FAN_PWM    / 2u != PIN_RP_PUMP_A_PWM / 2u ||
               PIN_RP_FAN_PWM    % 2u != PIN_RP_PUMP_A_PWM % 2u, "Fan and pump A PWM must not share a channel");
_Static_assert(PIN_RP_FAN_PWM    / 2u != PIN_RP_PUMP_B_PWM / 2u ||
               PIN_RP_FAN_PWM    % 2u != PIN_RP_PUMP_B_PWM % 2u, "Fan and pump B PWM must not share a channel");

#endif /* BYPASS_PINS_H */
