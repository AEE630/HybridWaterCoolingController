/**
 * @file main.c
 * @brief HWCC RP2040 pin-damage test firmware - every selected GPIO as a
 *        0.25 Hz, 50 % duty square wave (2 s low, 2 s high).
 *
 * WHY THIS EXISTS
 *   The only instrument on the bench is a DC multimeter. A healthy GPIO that is
 *   driven as a 0.25 Hz square wave reads ~1.65 V in DC volts (the average of a
 *   50 % duty 3.3 V signal), or visibly alternates 0 V / 3.3 V if the meter is
 *   watched for a few seconds. A damaged pin - blown output driver, shorted to
 *   a rail, or stuck - reads a constant 0 V or a constant 3.3 V. That is the
 *   whole test: one pin at a time, probe, read, move on.
 *
 * WHY SIO AND NOT PWM
 *   The RP2040 PWM peripheral has 16 channels and cannot reach GPIO 0-29 at
 *   once. The SIO block drives every GPIO independently, so the firmware just
 *   flips the output latch of all selected pins with a single register write.
 *
 * THIS IS A MEASUREMENT FIRMWARE, NOT A SAFE OPERATING MODE
 *   The product maps these same GPIOs to gate drivers, PWM inputs, tach inputs
 *   and buses (see include/pins.h and README.md in this directory). A 0.25 Hz
 *   square wave on a MOSFET gate driver switches a pump or fan on and off every
 *   two seconds, and the 0.25 Hz "PWM" on GP8/GP10/GP11 is not the product's
 *   25 kHz carrier. DISCONNECT ALL ACTUATORS before running this. Pins that
 *   would fight an external supply on a stock Pico are skipped by default.
 *
 * CONFIGURATION (both overridable from tools/pin_test/platformio.ini build_flags)
 *   PIN_TEST_SKIP_MASK  bits set here are NOT driven. Default 0x2B800000 =
 *                       GPIO 23, 24, 25, 29 - the stock-Pico special pins:
 *                         23 : not brought out on the Pico header
 *                         24 : VBUS sense (input from the USB VBUS divider)
 *                         25 : on-board LED
 *                         29 : VSYS sense / ADC3 (not a free GPIO)
 *                       Set it to 0u to drive all 30 GPIOs 0-29 as well.
 *   PIN_TEST_PHASE_MS   half period in ms. Both halves use the same value, so
 *                       the duty cycle is exactly 50 % for any value.
 */

#include <stdint.h>

#include "pico/stdlib.h"
#include "hardware/gpio.h"

#ifndef PIN_TEST_PHASE_MS
#define PIN_TEST_PHASE_MS 2000u
#endif

#ifndef PIN_TEST_SKIP_MASK
/* GPIO 23 | GPIO 24 | GPIO 25 | GPIO 29. Set to 0u to include them. */
#define PIN_TEST_SKIP_MASK 0x2B800000u
#endif

#define PIN_TEST_GPIO_COUNT 30u
#define PIN_TEST_ALL_MASK   ((1u << PIN_TEST_GPIO_COUNT) - 1u) /* 0x3FFFFFFF */
#define PIN_TEST_MASK       (PIN_TEST_ALL_MASK & ~PIN_TEST_SKIP_MASK)

_Static_assert((PIN_TEST_SKIP_MASK & ~PIN_TEST_ALL_MASK) == 0u,
               "PIN_TEST_SKIP_MASK has bits above GPIO 29");
_Static_assert(PIN_TEST_MASK != 0u,
               "PIN_TEST_SKIP_MASK excludes every GPIO - nothing would be tested");
_Static_assert(PIN_TEST_PHASE_MS > 0u,
               "PIN_TEST_PHASE_MS must be > 0 (both halves use it, so duty stays 50 %)");

static const uint32_t s_pin_mask = PIN_TEST_MASK;

/**
 * @brief Put every selected GPIO into a driven-low SIO output.
 *
 * Order matters: the output latch is written low *before* the driver is
 * enabled, so a pin that was high cannot glitch high on entry. Pulls are
 * disabled and the input buffer is turned off, so no selected pin is ever left
 * floating or listening - a meter on a driven pin must read the driver, not a
 * weak pull or an external divider through an enabled input.
 */
static void pin_test_init(void) {
    for (uint gpio = 0u; gpio < PIN_TEST_GPIO_COUNT; gpio++) {
        if ((s_pin_mask & (1u << gpio)) == 0u) {
            continue;
        }
        gpio_init(gpio);                     /* SIO function, latch low, input on */
        gpio_put(gpio, 0);                   /* known state: low ... */
        gpio_disable_pulls(gpio);            /* ... no internal pull ... */
        gpio_set_input_enabled(gpio, false); /* ... and not an input */
        gpio_set_dir(gpio, GPIO_OUT);        /* drive low from here on */
    }
}

/**
 * @brief One half period of the test waveform.
 *
 * Every selected pin is initialised low, so the timeline is
 *   0-2 s low, 2-4 s high, 4-6 s low, ...  -> 50 % duty, 0.25 Hz.
 * gpio_xor_mask() is a single write to SIO GPIO_OUT_XOR: all pins change state
 * in the same cycle, with no per-pin loop skew.
 */
static void pin_test_step(void) {
    sleep_ms(PIN_TEST_PHASE_MS);
    gpio_xor_mask(s_pin_mask);
}

#if defined(ARDUINO)
/* Entry points for the earlephilhower Arduino core (framework = arduino, the
   same framework the product uses). The core pumps USB and then calls these. */
void setup(void) {
    pin_test_init();
}

void loop(void) {
    pin_test_step();
}
#else
int main(void) {
    pin_test_init();
    for (;;) {
        pin_test_step();
    }
    return 0;
}
#endif
