/* Keep the board snapshot and PWM window calculation intact. Only the SDK
 * counters, clock and unrelated buses are simulated. */
#include <unity.h>
#include <string.h>
#include "hw_sensors.h"
#include "pins.h"

#define HWCC_SENSOR_SIMULATION
typedef unsigned uint;
typedef unsigned pwm_config;
static uint16_t counters[3];
static uint32_t clock_us;
#define pwm_gpio_to_slice_num(pin) ((pin) / 2u)
#define pwm_get_counter(slice) counters[slice]
#define pwm_set_counter(slice, value) (counters[slice] = (value))
#define pwm_get_default_config() 0u
#define pwm_config_set_clkdiv_mode(cfg, mode) ((void)(cfg))
#define pwm_config_set_clkdiv(cfg, div) ((void)(cfg))
#define pwm_config_set_wrap(cfg, limit) ((void)(cfg))
#define pwm_init(slice, cfg, enabled) ((void)(cfg))
#define pwm_set_enabled(slice, enabled) ((void)(slice))
#define gpio_init(pin) ((void)(pin))
#define gpio_set_dir(pin, direction) ((void)(pin))
#define gpio_set_function(pin, function) ((void)(pin))
#define gpio_pull_up(pin) ((void)(pin))
#define GPIO_IRQ_EDGE_FALL 1u
#define gpio_set_irq_enabled_with_callback(pin, edge, enable, callback) ((void)(callback))
#define time_us_32() clock_us
#define to_ms_since_boot(time) (clock_us / 1000u)
#define save_and_disable_interrupts() 0u
#define restore_interrupts(state) ((void)(state))
#define i2c_init(bus, rate) ((void)(rate))
static int unavailable(const uint8_t *bytes) { (void)bytes; return -1; }
#define i2c_write_timeout_us(bus, addr, buf, len, stop, timeout) unavailable(buf)
#define i2c_read_timeout_us(bus, addr, buf, len, stop, timeout) (memset(buf, 0, len), -1)

#include "../../src/hw_sensors.c"

static bool save_run(void *context, const v2_record_t *record)
{
    (void)context;
    return record->flags == V2_RECORD_RUNNING;
}

void test_startup_excludes_tach_window_spanning_pump_enable(void)
{
    const v2_record_t ready = {.config = {.revision = 1, .flow_target_ml_min = 1500,
        .flow_k_ppl = 450, .ambient_preferred = V2_AMBIENT_AHT21}};
    const v2_ops_t ops = {.commit = save_run};
    controller_v2_t board;
    v2_inputs_t inputs = {0};
    clock_us = 0;
    hw_sensors_init();
    /* Start with an empty, completed window even when run after other PWM tests. */
    clock_us = 200000;
    hw_sensors_v2_snapshot(200, &ready.config, 0, &inputs);
    controller_v2_init(&board, &ops, 33, true, &ready, false);
    const unsigned times[] = {0, 2, 202, 402, 602};
    for (unsigned i = 0; i < sizeof(times) / sizeof(times[0]); ++i) {
        const unsigned t = times[i];
        const uint32_t now = 200 + t;
        clock_us = now * 1000;
        /* One pulse at 1 ms before the 2 ms enable, then one at 300 and 500 ms. */
        counters[PIN_RP_PUMP_A_TACH / 2] = (t >= 1) + (t >= 300) + (t >= 500);
        hw_sensors_v2_snapshot(now, &ready.config, 0, &inputs);
        if (t == 202) TEST_ASSERT_EQUAL_UINT(148, inputs.rpm[0]);
        inputs.current = (v2_current_t){.seq = i + 1, .raw_ma = 350, .quality = V2_VALID};
        controller_v2_step(&board, now, &inputs);
        if (t == 402) TEST_ASSERT_EQUAL_UINT(0, board.power.passed);
    }
    TEST_ASSERT_EQUAL_UINT(1, board.power.passed);
    TEST_ASSERT_EQUAL_UINT(1, board.status.applied.switches);
}

void test_snapshot_publishes_tach_before_startup_deadline(void)
{
    const v2_config_t config = {.flow_target_ml_min = 1500, .flow_k_ppl = 450};
    v2_inputs_t inputs = {0};
    hw_sensors_init();
    for (unsigned t = 0; t <= 2800; t += 200) {
        clock_us = t * 1000;
        hw_sensors_v2_snapshot(t, &config, 0, &inputs);
    }
    counters[PIN_RP_PUMP_A_TACH / 2] = 10;
    counters[PIN_RP_PUMP_B_TACH / 2] = 12;
    counters[PIN_RP_FAN_TACH / 2] = 8;
    clock_us = 2999000;
    hw_sensors_v2_snapshot(2999, &config, 0, &inputs);
    TEST_ASSERT_EQUAL_UINT(2800, inputs.rpm_window_ms);
    TEST_ASSERT_EQUAL_UINT(0, inputs.rpm[0]);
    clock_us = 3000000;
    hw_sensors_v2_snapshot(3000, &config, 0, &inputs);
    TEST_ASSERT_EQUAL_UINT(3000, inputs.rpm_window_ms);
    TEST_ASSERT_EQUAL_UINT(7, inputs.rpm_valid);
    TEST_ASSERT_EQUAL_UINT(1500, inputs.rpm[0]);
    TEST_ASSERT_EQUAL_UINT(1800, inputs.rpm[1]);
    TEST_ASSERT_EQUAL_UINT(1200, inputs.rpm[2]);
}
