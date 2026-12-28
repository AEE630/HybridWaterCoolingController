#include "panel_test_hw.h"
#include "panel_v2.h"
#include "boards/pico_v2.h"

#include <unity.h>

static controller_v2_t board;
static uint32_t levels, now_ms;

static bool commit(void *context, const v2_record_t *record)
{
    (void)context;
    return v2_record_valid(record);
}

static void begin(uint32_t start_ms)
{
    const v2_ops_t ops = {.commit = commit};
    const v2_record_t record = {.config = {
        .revision = 1, .flow_target_ml_min = 1500, .flow_k_ppl = 450, .ambient_preferred = V2_AMBIENT_AHT21
    }};
    controller_v2_init(&board, &ops, 1, true, &record, false);
    v2_inputs_t inputs = {.current = {.quality = V2_VALID, .seq = 1, .raw_ma = 300, .ma = 300}};
    controller_v2_step(&board, 0, &inputs);
    inputs.rpm_valid = 7;
    inputs.rpm[0] = inputs.rpm[1] = inputs.rpm[2] = 1500;
    inputs.flow = (v2_flow_t){.quality = V2_VALID, .ml_min = 1500, .seq = 1};
    for (uint32_t ms = 200; ms <= 5000; ms += 200) {
        inputs.rpm_window_ms = ms;
        ++inputs.flow.seq;
        ++inputs.current.seq;
        controller_v2_step(&board, ms, &inputs);
    }
    TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_RUNNING, board.status.output_state);

    panel_test_reset();
    levels = UINT32_MAX;
    now_ms = start_ms;
    panel_v2_init(now_ms);
}

static void poll_after(uint32_t elapsed_ms)
{
    now_ms += elapsed_ms;
    panel_test_set_gpio(levels);
    panel_v2_poll_input(&board, now_ms);
}

static void level(unsigned pin, bool high)
{
    const uint32_t bit = UINT32_C(1) << pin;
    if (high) levels |= bit;
    else levels &= ~bit;
}

static void set_ab(unsigned a, unsigned b, unsigned ab)
{
    level(a, (ab & 2u) != 0);
    level(b, (ab & 1u) != 0);
}

/* Start and finish in the pulled-up detent (11). */
static const uint8_t forward[] = {2, 0, 1, 3};
static const uint8_t reverse[] = {1, 0, 2, 3};

static void detent(unsigned a, unsigned b, const uint8_t sequence[4])
{
    for (unsigned i = 0; i < 4; ++i) {
        set_ab(a, b, sequence[i]);
        poll_after(1);
    }
}

static void button(unsigned pin, bool down)
{
    level(pin, !down);
    poll_after(1);
    poll_after(25);
}

static void test_one_snapshot_per_poll(void)
{
    begin(0);
    unsigned before = panel_test_gpio_reads();
    for (unsigned i = 0; i < 200; ++i) {
        level(V2_PIN_LCD_DC, (i & 1u) != 0);
        poll_after(1);
    }
    TEST_ASSERT_EQUAL_UINT(200, panel_test_gpio_reads() - before);
    before = panel_test_gpio_reads();
    detent(V2_PIN_NAV_A, V2_PIN_NAV_B, forward);
    button(V2_PIN_ADJUST_SW, true);
    TEST_ASSERT_EQUAL_UINT(6, panel_test_gpio_reads() - before);
}

static void test_invalid_transitions_and_contact_bounce(void)
{
    begin(0);
    TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_local_mode(&board, true));
    TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_local_duty(&board, false, 95));
    /* Begin a detent, then jump across the quadrature table. The two later
       valid transitions cannot complete the discarded partial movement. */
    const uint8_t partial[] = {2, 0, 3, 2, 0};
    for (unsigned i = 0; i < sizeof(partial); ++i) {
        set_ab(V2_PIN_ADJUST_A, V2_PIN_ADJUST_B, partial[i]);
        poll_after(1);
    }
    TEST_ASSERT_EQUAL_UINT8(95, board.local_target.duty[0]);
    const uint8_t finish[] = {1, 0, 1, 3};
    for (unsigned i = 0; i < sizeof(finish); ++i) {
        set_ab(V2_PIN_ADJUST_A, V2_PIN_ADJUST_B, finish[i]);
        poll_after(1);
    }
    TEST_ASSERT_EQUAL_UINT8(100, board.local_target.duty[0]);
    detent(V2_PIN_ADJUST_A, V2_PIN_ADJUST_B, forward);
    detent(V2_PIN_ADJUST_A, V2_PIN_ADJUST_B, reverse);
    TEST_ASSERT_EQUAL_UINT8(95, board.local_target.duty[0]);
    TEST_ASSERT_EQUAL_UINT8(95, board.local_target.duty[1]);

    TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_local_duty(&board, false, 0));
    detent(V2_PIN_ADJUST_A, V2_PIN_ADJUST_B, reverse);
    TEST_ASSERT_EQUAL_UINT8(0, board.local_target.duty[0]);
    detent(V2_PIN_ADJUST_A, V2_PIN_ADJUST_B, forward);
    TEST_ASSERT_EQUAL_UINT8(5, board.local_target.duty[0]);
    TEST_ASSERT_EQUAL_UINT8(5, board.local_target.duty[1]);
}

static void test_button_debounce_and_long_press_across_wrap(void)
{
    begin(UINT32_MAX - 20);
    TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_local_mode(&board, true));
    TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_local_duty(&board, true, 40));
    TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_local_duty(&board, false, 40));
    level(V2_PIN_ADJUST_SW, false);
    poll_after(1);
    level(V2_PIN_ADJUST_SW, true);
    poll_after(3);
    level(V2_PIN_ADJUST_SW, false);
    poll_after(4);
    poll_after(20);
    detent(V2_PIN_ADJUST_A, V2_PIN_ADJUST_B, forward);
    TEST_ASSERT_EQUAL_UINT8(45, board.local_target.duty[0]);
    poll_after(1); /* 25 ms since the final button edge */
    poll_after(1000);
    detent(V2_PIN_ADJUST_A, V2_PIN_ADJUST_B, forward);
    TEST_ASSERT_EQUAL_UINT8(45, board.local_target.duty[2]);
    button(V2_PIN_ADJUST_SW, false);
    button(V2_PIN_ADJUST_SW, true);
    detent(V2_PIN_ADJUST_A, V2_PIN_ADJUST_B, forward);
    TEST_ASSERT_EQUAL_UINT8(50, board.local_target.duty[0]);
}

static void test_nav_turn_precedes_simultaneous_press(void)
{
    begin(0);
    detent(V2_PIN_NAV_A, V2_PIN_NAV_B, forward); /* ALARMS */
    level(V2_PIN_NAV_SW, false);
    poll_after(1);
    for (unsigned i = 0; i < 4; ++i) {
        set_ab(V2_PIN_NAV_A, V2_PIN_NAV_B, forward[i]);
        poll_after(i == 3 ? 22 : 1);
    }
    TEST_ASSERT_EQUAL_UINT(V2_BOARD_AUTO, board.status.mode);
    button(V2_PIN_NAV_SW, false);
    button(V2_PIN_NAV_SW, true);
    TEST_ASSERT_EQUAL_UINT(V2_LOCAL_MANUAL, board.status.mode);
}

static void stop_and_wait(void)
{
    TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_stop(&board));
    v2_inputs_t inputs = board.inputs;
    for (unsigned i = 0; i < 20 && board.stopping; ++i) {
        ++inputs.current.seq;
        controller_v2_step(&board, board.now_ms + 100, &inputs);
    }
    TEST_ASSERT_FALSE(board.stopping);
}

static void test_confirmation_expires_with_unchanged_inputs(void)
{
    begin(0);
    stop_and_wait();
    detent(V2_PIN_NAV_A, V2_PIN_NAV_B, reverse); /* START */
    button(V2_PIN_NAV_SW, true);
    button(V2_PIN_NAV_SW, false);
    poll_after(3000);
    button(V2_PIN_NAV_SW, true);
    TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_STOPPED, board.status.output_state);
    button(V2_PIN_NAV_SW, false);
    button(V2_PIN_NAV_SW, true);
    TEST_ASSERT_TRUE(board.launched);
}

static void test_simultaneous_rotary_waveforms(void)
{
    const unsigned rates[] = {10, 30, 60};
    for (unsigned r = 0; r < sizeof(rates) / sizeof(rates[0]); ++r) {
        for (unsigned backwards = 0; backwards <= 1; ++backwards) {
            begin(0);
            TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_local_mode(&board, true));
            const uint8_t *wave = backwards ? reverse : forward;
            unsigned expected = 50;
            for (unsigned n = 0; n < 1000; ++n) {
                if (n % 10 == 0) {
                    expected = 50;
                    TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_local_duty(&board, false, expected));
                }
                for (unsigned i = 0; i < 4; ++i) {
                    set_ab(V2_PIN_NAV_A, V2_PIN_NAV_B, wave[i]);
                    set_ab(V2_PIN_ADJUST_A, V2_PIN_ADJUST_B, wave[i]);
                    const uint32_t time_ms = (4u * n + i + 1u) * 1000u / (4u * rates[r]);
                    poll_after(time_ms - now_ms);
                }
                expected = backwards ? expected - 5 : expected + 5;
                TEST_ASSERT_EQUAL_UINT8(expected, board.local_target.duty[0]);
                TEST_ASSERT_EQUAL_UINT8(expected, board.local_target.duty[1]);
            }
            /* Observe the final navigation position through a real menu action.
               +1000 ends on START and -1000 on ALARMS. */
            TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_local_mode(&board, false));
            for (unsigned n = 0; n < (backwards ? 1u : 3u); ++n) {
                detent(V2_PIN_NAV_A, V2_PIN_NAV_B, forward);
            }
            button(V2_PIN_NAV_SW, true);
            TEST_ASSERT_EQUAL_UINT(V2_LOCAL_MANUAL, board.status.mode);
        }
    }
}

static void test_navigation_cancels_pending_start(void)
{
    begin(0);
    stop_and_wait();
    detent(V2_PIN_NAV_A, V2_PIN_NAV_B, reverse); /* START */
    button(V2_PIN_NAV_SW, true);
    button(V2_PIN_NAV_SW, false);
    detent(V2_PIN_NAV_A, V2_PIN_NAV_B, forward); /* STATUS */
    detent(V2_PIN_NAV_A, V2_PIN_NAV_B, reverse); /* START */
    button(V2_PIN_NAV_SW, true);
    TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_STOPPED, board.status.output_state);
    button(V2_PIN_NAV_SW, false);
    button(V2_PIN_NAV_SW, true);
    TEST_ASSERT_TRUE(board.launched);
}

void run_encoder_tests(void)
{
    RUN_TEST(test_one_snapshot_per_poll);
    RUN_TEST(test_invalid_transitions_and_contact_bounce);
    RUN_TEST(test_button_debounce_and_long_press_across_wrap);
    RUN_TEST(test_nav_turn_precedes_simultaneous_press);
    RUN_TEST(test_confirmation_expires_with_unchanged_inputs);
    RUN_TEST(test_navigation_cancels_pending_start);
    RUN_TEST(test_simultaneous_rotary_waveforms);
}
