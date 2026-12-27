#include "boards/pico_v2.h"
#include "lcd_mock.h"
#include "panel_test_hw.h"
#include "panel_v2.h"
#include <unity.h>
#include <stdio.h>

/* Captured via the SPI mock from b24a9f1 using these inputs. Each settled
 * refresh, including the idle and one-digit cases, used 123114 wire bytes,
 * 121552 pixel bytes, 142 windows and 1704 CS assertions before optimization. */
#define STATUS_FRAME UINT32_C(0x795EA8DD)
#define UPDATED_DIGIT_FRAME UINT32_C(0x6F8F86A5)
#define EXPIRED_FRAME UINT32_C(0xA2723A5D)
#define ALARMS_FRAME UINT32_C(0xA73C5DFD)
#define CLEARED_FRAME UINT32_C(0x809BC765)

/* Expected LCD images with FAN STALL on row 1 and FAN TACH LOST on row 3.
 * The full page keeps rows 2 and 4 and uses OCP and NVM ERR on the crowded rows. */
#define FAN_STALL_FRAME UINT32_C(0x1EAA7685)
#define FAN_TACH_LOST_FRAME UINT32_C(0xD2FA7715)
#define BOTH_FAN_ALARMS_FRAME UINT32_C(0x8727E3FD)
#define ALL_ALARMS_FRAME UINT32_C(0x7FCFAB15)

static controller_v2_t device;
static uint32_t now_ms;

static void start_panel(void)
{
    device = (controller_v2_t){
        .status = {
            .mode = V2_BOARD_AUTO, .output_state = V2_OUTPUT_RUNNING,
            .applied = {.duty = {35, 35, 50}, .switches = 7},
            .ambient_active = V2_AMBIENT_AHT21,
            .temperature = {{.value = 2534, .quality = V2_VALID}, {.value = -123, .quality = V2_VALID},
                            {0}, {.value = 3700, .quality = V2_VALID}, {.value = 2245, .quality = V2_VALID}},
        },
        .inputs = {.flow = {.ml_min = 1430, .quality = V2_DISPLAY_ESTIMATE},
                   .current = {.ma = 420, .quality = V2_VALID}},
    };
    panel_test_reset();
    panel_test_set_gpio(UINT32_MAX);
    now_ms = 0;
    panel_v2_init(now_ms);
}

static void display_slot(void)
{
    const lcd_observation_t before = lcd_mock_observe();
    panel_v2_poll_display(&device, now_ms);
#if V2_LCD_DMA
    const unsigned pixel_limit = 4 * LCD_WIDTH * 2;
    panel_test_advance_us(1000);
#else
    const unsigned pixel_limit = LCD_WIDTH * 2;
#endif
    const lcd_observation_t after = lcd_mock_observe();
    TEST_ASSERT_FALSE(after.protocol_error);
    TEST_ASSERT_LESS_OR_EQUAL_UINT(pixel_limit + 11, after.bus_bytes - before.bus_bytes);
    TEST_ASSERT_LESS_OR_EQUAL_UINT(pixel_limit, after.pixel_bytes - before.pixel_bytes);
    TEST_ASSERT_LESS_OR_EQUAL_UINT(1, after.windows - before.windows);
}

static void finish_boot(void)
{
    while (!lcd_mock_observe().backlight && now_ms < 1000u) {
        ++now_ms;
        display_slot();
    }
    TEST_ASSERT_TRUE(lcd_mock_observe().backlight);
    TEST_ASSERT_EQUAL_UINT(LCD_WIDTH * LCD_HEIGHT * 2u, lcd_mock_observe().first_light_bytes);
    TEST_ASSERT_EQUAL_UINT32(STATUS_FRAME, lcd_mock_frame_hash());
}

static void paint_pending(void)
{
    /* Fixed time services queued chunks without crossing another telemetry refresh. */
    for (unsigned i = 0; i < LCD_HEIGHT; ++i) display_slot();
}

static void next_telemetry_refresh(void)
{
    now_ms += 200;
    paint_pending();
}

static void turn_nav(bool forward)
{
    const unsigned a = 1u << V2_PIN_NAV_A, b = 1u << V2_PIN_NAV_B;
    const unsigned low_pins[4] = {forward ? b : a, a | b, forward ? a : b, 0};
    for (unsigned i = 0; i < 4; ++i) {
        panel_test_set_gpio(~low_pins[i]);
        panel_v2_poll_input(&device, ++now_ms);
    }
}

static void fill_alarms(void)
{
    device.status.flags = V2_FLAG_OCP | V2_FLAG_CURRENT_LOST | V2_FLAG_NO_FLOW |
                          V2_FLAG_WATER_INCOMPLETE | V2_FLAG_FORCE_COOLING | V2_FLAG_STORAGE_ERROR;
    device.status.ambient_active = V2_AMBIENT_NONE;
    device.status.pump_loop = device.status.fan_loop = V2_LOOP_FALLBACK;
}

static void test_first_light_and_idle_bus(void)
{
    start_panel();
    finish_boot();
    const lcd_observation_t first = lcd_mock_observe();
    TEST_ASSERT_EQUAL_UINT(1, first.windows);
    TEST_ASSERT_EQUAL_UINT(LCD_WIDTH * LCD_HEIGHT * 2u, first.pixel_bytes);
    for (unsigned i = 0; i < 5; ++i) next_telemetry_refresh();
    TEST_ASSERT_EQUAL_UINT(first.bus_bytes, lcd_mock_observe().bus_bytes);
    TEST_ASSERT_EQUAL_UINT(first.selections, lcd_mock_observe().selections);
}

static void test_one_digit_and_shortened_telemetry(void)
{
    start_panel();
    finish_boot();
    const lcd_observation_t before = lcd_mock_observe();
    device.inputs.current.ma = 421;
    next_telemetry_refresh();
    TEST_ASSERT_EQUAL_UINT32(UPDATED_DIGIT_FRAME, lcd_mock_frame_hash());
    const lcd_observation_t after = lcd_mock_observe();
    TEST_ASSERT_EQUAL_UINT(1, after.windows - before.windows);
    TEST_ASSERT_LESS_OR_EQUAL_UINT(12u * 14u * 2u + 11u, after.bus_bytes - before.bus_bytes);

    device.inputs.flow.quality = device.inputs.current.quality = V2_EXPIRED;
    next_telemetry_refresh();
    TEST_ASSERT_EQUAL_UINT32(EXPIRED_FRAME, lcd_mock_frame_hash());
}

static void test_alarm_navigation_and_erasing_lines(void)
{
    start_panel();
    finish_boot();
    fill_alarms();
    turn_nav(true);
    paint_pending();
    TEST_ASSERT_EQUAL_UINT32(ALARMS_FRAME, lcd_mock_frame_hash());
    device.status.flags = 0;
    device.status.ambient_active = V2_AMBIENT_AHT21;
    device.status.pump_loop = device.status.fan_loop = V2_LOOP_CLOSED;
    next_telemetry_refresh();
    TEST_ASSERT_EQUAL_UINT32(CLEARED_FRAME, lcd_mock_frame_hash());
}

static void test_fan_alarms_and_recovery(void)
{
    start_panel();
    finish_boot();
    device.status.flags = V2_FLAG_FAN_STALL;
    turn_nav(true);
    paint_pending();
    TEST_ASSERT_EQUAL_UINT32(FAN_STALL_FRAME, lcd_mock_frame_hash());
    device.status.flags |= V2_FLAG_FAN_TACH_LOST;
    next_telemetry_refresh();
    TEST_ASSERT_EQUAL_UINT32(BOTH_FAN_ALARMS_FRAME, lcd_mock_frame_hash());
    device.status.flags = V2_FLAG_FAN_TACH_LOST;
    next_telemetry_refresh();
    TEST_ASSERT_EQUAL_UINT32(FAN_TACH_LOST_FRAME, lcd_mock_frame_hash());
    device.status.flags = 0;
    next_telemetry_refresh();
    TEST_ASSERT_EQUAL_UINT32(CLEARED_FRAME, lcd_mock_frame_hash());
}

static void test_fan_alarms_with_all_other_alarms(void)
{
    start_panel();
    finish_boot();
    fill_alarms();
    device.status.flags |= V2_FLAG_FAN_STALL | V2_FLAG_FAN_TACH_LOST;
    turn_nav(true);
    paint_pending();
    TEST_ASSERT_EQUAL_UINT32(ALL_ALARMS_FRAME, lcd_mock_frame_hash());
    fill_alarms();
    next_telemetry_refresh();
    TEST_ASSERT_EQUAL_UINT32(ALARMS_FRAME, lcd_mock_frame_hash());
}

static void test_return_to_status_during_alarm_paint(void)
{
    start_panel();
    finish_boot();
    fill_alarms();
    turn_nav(true);
    const unsigned previous = lcd_mock_observe().pixel_bytes;
    display_slot();
    TEST_ASSERT_GREATER_THAN_UINT(previous, lcd_mock_observe().pixel_bytes);
    device.status.ambient_active = V2_AMBIENT_AHT21;
    turn_nav(false);
    paint_pending();
    TEST_ASSERT_EQUAL_UINT32(STATUS_FRAME, lcd_mock_frame_hash());
}

#if V2_LCD_DMA
static void test_no_dma_channel_at_boot(void)
{
    panel_test_dma_available(false);
    start_panel();
    finish_boot();
    TEST_ASSERT_EQUAL_UINT(0, panel_test_dma_count());
    panel_test_dma_available(true);
}

static void test_dma_owns_buffer_and_cs_through_last_spi_bit(void)
{
    start_panel();
    finish_boot();
    device.inputs.current.ma = 421;
    now_ms += 200;
    const unsigned transfers = panel_test_dma_count();
    panel_v2_poll_display(&device, now_ms);
    TEST_ASSERT_EQUAL_UINT(transfers + 1, panel_test_dma_count());
    const lcd_observation_t started = lcd_mock_observe();
    turn_nav(true);
    panel_v2_poll_display(&device, now_ms);
    TEST_ASSERT_EQUAL_UINT(started.bus_bytes, lcd_mock_observe().bus_bytes);
    /* 336 byte payload at 31.25 MHz takes 86.016 us. DMA has fed the
     * last byte before the shifter finishes. A waiting poll must return. */
    panel_test_advance_us(86);
    panel_v2_poll_display(&device, now_ms);
    TEST_ASSERT_EQUAL_UINT(transfers + 1, panel_test_dma_count());
    panel_test_advance_us(1);
    TEST_ASSERT_FALSE(lcd_mock_observe().protocol_error);
    TEST_ASSERT_EQUAL_UINT32(UPDATED_DIGIT_FRAME, lcd_mock_frame_hash());
    turn_nav(false);
    paint_pending();
    TEST_ASSERT_EQUAL_UINT32(UPDATED_DIGIT_FRAME, lcd_mock_frame_hash());
}

static void test_60hz_menu_with_one_display_slot_per_ms(void)
{
    start_panel();
    finish_boot();
    turn_nav(true); /* ALARMS */
    turn_nav(true); /* LOCAL MANUAL */
    paint_pending();
    const uint32_t local_menu = lcd_mock_frame_hash();
    turn_nav(true); /* BOARD AUTO */
    paint_pending();
    const uint32_t auto_menu = lcd_mock_frame_hash();
    TEST_ASSERT_NOT_EQUAL(local_menu, auto_menu);

    /* Alternate between two menus for two seconds. Each edge is delivered
     * on a separate input poll, followed by one display slot per ms. */
    const uint32_t a = 1u << V2_PIN_NAV_A, b = 1u << V2_PIN_NAV_B;
    for (unsigned frame = 0; frame < 120; ++frame) {
        const bool forward = (frame & 1u) != 0;
        const uint32_t low[4] = {forward ? b : a, a | b, forward ? a : b, 0};
        const unsigned frame_ms = (frame + 1) * 1000 / 60 - frame * 1000 / 60;
        for (unsigned tick = 0; tick < frame_ms; ++tick) {
            if (tick < 4) panel_test_set_gpio(~low[tick]);
            panel_v2_poll_input(&device, ++now_ms);
            display_slot();
        }
        TEST_ASSERT_EQUAL_UINT32(forward ? auto_menu : local_menu, lcd_mock_frame_hash());
    }
}

static unsigned slots_to_frame(uint32_t expected)
{
    /* Each changed text row needs at most four DMA chunks in this profile. */
    for (unsigned slot = 1; slot <= 7u * 4u; ++slot) {
        ++now_ms;
        display_slot();
        if (lcd_mock_frame_hash() == expected) return slot;
    }
    return 0;
}

static void test_status_and_alarm_page_budget(void)
{
    start_panel();
    finish_boot();
    fill_alarms();
    turn_nav(true);
    unsigned before = lcd_mock_observe().bus_bytes;
    const unsigned alarm_slots = slots_to_frame(ALARMS_FRAME);
    const unsigned alarm_bytes = lcd_mock_observe().bus_bytes - before;
    TEST_ASSERT_GREATER_THAN_UINT(0, alarm_slots);
    device.status.ambient_active = V2_AMBIENT_AHT21;
    turn_nav(false);
    before = lcd_mock_observe().bus_bytes;
    const unsigned status_slots = slots_to_frame(STATUS_FRAME);
    TEST_ASSERT_GREATER_THAN_UINT(0, status_slots);
    char message[128];
    snprintf(message, sizeof(message), "1 ms model: STATUS->ALARMS %u slots (%u B), ALARMS->STATUS %u slots (%u B)",
             alarm_slots, alarm_bytes, status_slots, lcd_mock_observe().bus_bytes - before);
    TEST_MESSAGE(message);
}
#endif

void run_display_tests(void)
{
#if V2_LCD_DMA
    RUN_TEST(test_no_dma_channel_at_boot);
    RUN_TEST(test_dma_owns_buffer_and_cs_through_last_spi_bit);
    RUN_TEST(test_60hz_menu_with_one_display_slot_per_ms);
    RUN_TEST(test_status_and_alarm_page_budget);
#endif
    RUN_TEST(test_first_light_and_idle_bus);
    RUN_TEST(test_one_digit_and_shortened_telemetry);
    RUN_TEST(test_alarm_navigation_and_erasing_lines);
    RUN_TEST(test_fan_alarms_and_recovery);
    RUN_TEST(test_fan_alarms_with_all_other_alarms);
    RUN_TEST(test_return_to_status_during_alarm_paint);
}
