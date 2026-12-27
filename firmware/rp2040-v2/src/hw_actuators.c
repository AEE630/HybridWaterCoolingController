/**
 * @file hw_actuators.c
 * @brief RP2040 v2 - Actuator Driver Implementation
 */

#include "hw_actuators.h"
#include "pins.h"

#include <pico/stdlib.h>
#include <hardware/gpio.h>
#include <hardware/pwm.h>
#include <hardware/sync.h>

#define SW_PUMP_A (1u << 0)
#define SW_PUMP_B (1u << 1)
#define SW_FAN    (1u << 2)
#define SW_MASK   (SW_PUMP_A | SW_PUMP_B | SW_FAN)

static uint8_t s_duty_pump_a = 0u;
static uint8_t s_duty_pump_b = 0u;
static uint8_t s_duty_fan    = 0u;
static uint8_t s_switches    = 0u;

/* Bit n set once PWM slice n has been configured by setup_pwm_channel(). The two pumps share
   slice 5 (GP10 = 5A, GP11 = 5B), and pwm_init() clears BOTH compare registers of the slice it is
   called on - which on an active-low carrier is 100 % drive on the other channel. So a slice is
   configured exactly once, and no channel is attached to it before its own OFF compare is loaded. */
static uint32_t s_pwm_slices_configured = 0u;

static void setup_pwm_channel(uint pin) {
    uint slice = pwm_gpio_to_slice_num(pin);
    if ((s_pwm_slices_configured & (1u << slice)) == 0u) {
        pwm_config cfg = pwm_get_default_config();
        pwm_config_set_clkdiv(&cfg, 1.0f);
        pwm_config_set_wrap(&cfg, ACTUATOR_PWM_WRAP);
        /* Not started here: hw_actuators_init() enables the slices only after every channel of
           them has its OFF compare loaded, so the counter never runs against a zero compare. */
        pwm_init(slice, &cfg, false);
        s_pwm_slices_configured |= (1u << slice);
    }
    /* Load the OFF level BEFORE the pad is switched to the PWM function: with the slice stopped
       the write is latched immediately, and the pad can then never carry even one carrier period
       at 0 counts (= 100 % on an active-low output). */
    pwm_set_gpio_level(pin, ACTUATOR_PWM_LEVEL_OFF);
    gpio_set_function(pin, GPIO_FUNC_PWM);
}

void hw_actuators_early_init(void) {
    /* 1. Drive PMOS switch gate drivers strongly to LOW (OFF) immediately */
    gpio_init(PIN_RP_PUMP_A_SWDRV);
    gpio_put(PIN_RP_PUMP_A_SWDRV, 0);
    gpio_set_dir(PIN_RP_PUMP_A_SWDRV, GPIO_OUT);

    gpio_init(PIN_RP_PUMP_B_SWDRV);
    gpio_put(PIN_RP_PUMP_B_SWDRV, 0);
    gpio_set_dir(PIN_RP_PUMP_B_SWDRV, GPIO_OUT);

    gpio_init(PIN_RP_FAN_SWDRV);
    gpio_put(PIN_RP_FAN_SWDRV, 0);
    gpio_set_dir(PIN_RP_FAN_SWDRV, GPIO_OUT);

    /* 2. Drive the PWM output lines to their INACTIVE level before slice initialization.
       The carriers are ACTIVE LOW, so HIGH - not low - is 0 %: a pad held low is a 100 % request,
       which is only harmless while the switch drivers above stay off. Both are made safe here so
       that either one alone can never energise a load. */
    gpio_init(PIN_RP_PUMP_A_PWM);
    gpio_put(PIN_RP_PUMP_A_PWM, 1);
    gpio_set_dir(PIN_RP_PUMP_A_PWM, GPIO_OUT);

    gpio_init(PIN_RP_PUMP_B_PWM);
    gpio_put(PIN_RP_PUMP_B_PWM, 1);
    gpio_set_dir(PIN_RP_PUMP_B_PWM, GPIO_OUT);

    gpio_init(PIN_RP_FAN_PWM);
    gpio_put(PIN_RP_FAN_PWM, 1);
    gpio_set_dir(PIN_RP_FAN_PWM, GPIO_OUT);
}

void hw_actuators_init(void) {
    s_pwm_slices_configured = 0u;

    setup_pwm_channel(PIN_RP_PUMP_A_PWM);
    setup_pwm_channel(PIN_RP_PUMP_B_PWM);
    setup_pwm_channel(PIN_RP_FAN_PWM);

    /* Start the three carriers only now that every compare says OFF (full wrap = 0 %). Pairing
       with the OFF compare above is what makes boot/reset physically off: before this cut the
       compare was 0 on every channel, i.e. a standing 100 % request the moment a slice ran. */
    pwm_set_enabled(pwm_gpio_to_slice_num(PIN_RP_PUMP_A_PWM), true);
    pwm_set_enabled(pwm_gpio_to_slice_num(PIN_RP_PUMP_B_PWM), true);
    pwm_set_enabled(pwm_gpio_to_slice_num(PIN_RP_FAN_PWM),    true);

    s_duty_pump_a = 0u;
    s_duty_pump_b = 0u;
    s_duty_fan = 0u;
    s_switches = 0u;
}

void hw_actuators_apply(uint8_t duty_pump_a, uint8_t duty_pump_b, uint8_t duty_fan, uint8_t switches) {
    if (duty_pump_a > ACTUATOR_DUTY_MAX_PERCENT) duty_pump_a = ACTUATOR_DUTY_MAX_PERCENT;
    if (duty_pump_b > ACTUATOR_DUTY_MAX_PERCENT) duty_pump_b = ACTUATOR_DUTY_MAX_PERCENT;
    if (duty_fan    > ACTUATOR_DUTY_MAX_PERCENT) duty_fan    = ACTUATOR_DUTY_MAX_PERCENT;

    switches = (uint8_t)(switches & SW_MASK);

    s_duty_pump_a = duty_pump_a;
    s_duty_pump_b = duty_pump_b;
    s_duty_fan    = duty_fan;
    s_switches    = switches;

    /* Active-low PWM. The new compare takes effect at the next wrap (up to 40 us).
       A newly enabled load can see the previous duty until then. Gate-off is immediate. */
    uint16_t level_pump_a = (uint16_t)((ACTUATOR_DUTY_MAX_PERCENT - duty_pump_a) * 50u);
    uint16_t level_pump_b = (uint16_t)((ACTUATOR_DUTY_MAX_PERCENT - duty_pump_b) * 50u);
    uint16_t level_fan    = (uint16_t)((ACTUATOR_DUTY_MAX_PERCENT - duty_fan)    * 50u);

    uint32_t save = save_and_disable_interrupts();

    pwm_set_gpio_level(PIN_RP_PUMP_A_PWM, level_pump_a);
    pwm_set_gpio_level(PIN_RP_PUMP_B_PWM, level_pump_b);
    pwm_set_gpio_level(PIN_RP_FAN_PWM,    level_fan);

    gpio_put(PIN_RP_PUMP_A_SWDRV, (switches & SW_PUMP_A) ? 1 : 0);
    gpio_put(PIN_RP_PUMP_B_SWDRV, (switches & SW_PUMP_B) ? 1 : 0);
    gpio_put(PIN_RP_FAN_SWDRV,    (switches & SW_FAN)    ? 1 : 0);

    restore_interrupts(save);
}

uint8_t hw_actuators_get_switches(void) {
    return s_switches;
}

void hw_actuators_get_duties(uint8_t *duty_pump_a, uint8_t *duty_pump_b, uint8_t *duty_fan) {
    if (duty_pump_a) *duty_pump_a = s_duty_pump_a;
    if (duty_pump_b) *duty_pump_b = s_duty_pump_b;
    if (duty_fan)    *duty_fan    = s_duty_fan;
}
