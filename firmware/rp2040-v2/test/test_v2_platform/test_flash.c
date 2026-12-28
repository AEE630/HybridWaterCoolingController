/* Exercise the production commit/load order with one-way writes and reset injection. */
#include "v2_storage.h"
#include "flow_v2.h"
#include "../../src/control/controller_v2_internal.h"
#include <setjmp.h>
#include <string.h>
#include <unity.h>

#define V2_FLASH_SIMULATION
#define FLASH_PAGE_SIZE V2_STORAGE_PAGE_SIZE
#define FLASH_SECTOR_SIZE V2_STORAGE_SECTOR_SIZE
static uint8_t flash[2 * FLASH_SECTOR_SIZE];
#define XIP_BASE ((uintptr_t)flash)
static struct { uint32_t scratch[8]; } watchdog;
#define watchdog_hw (&watchdog)
static jmp_buf restart;
static unsigned cut, operations;
static bool reset_on_off;
static unsigned residual_page;
static controller_v2_t board;
static uint8_t switches;
static uint32_t simulated_us;
static uint32_t clock_us(void) { return simulated_us; }

static bool region_valid(void) { return true; }
static bool outputs_off(void) { return switches == 0; }
static uint32_t save_and_disable_interrupts(void) { return 0; }
static void restore_interrupts(uint32_t state) { (void)state; }
static void watchdog_enable(unsigned ms, bool pause) { (void)ms; (void)pause; }
static const v2_slot_pages_t *slot_pages(unsigned index)
{
    return (const v2_slot_pages_t *)(flash + index * FLASH_SECTOR_SIZE);
}

static void flash_range_erase(unsigned offset, unsigned length)
{
    TEST_ASSERT_TRUE(outputs_off());
    TEST_ASSERT_TRUE(offset + length <= sizeof(flash));
    memset(flash + offset, 255, length);
    if (residual_page) flash[offset + residual_page * FLASH_PAGE_SIZE] = 0;
    if (++operations == cut) longjmp(restart, 1);
}

static void flash_range_program(unsigned offset, const uint8_t *data, unsigned length)
{
    TEST_ASSERT_TRUE(outputs_off());
    TEST_ASSERT_TRUE(offset + length <= sizeof(flash));
    for (unsigned i = 0; i < length; ++i) flash[offset + i] &= data[i];
    if (++operations == cut) longjmp(restart, 1);
}

#include "../../src/storage/v2_flash.c"

static void apply(void *context, const v2_output_t *output)
{
    (void)context;
    switches = output->switches;
    if (!switches && reset_on_off) longjmp(restart, 1);
}

static bool store(void *context, const v2_record_t *record)
{
    (void)context;
    return v2_storage_commit(record);
}

static void boot(uint64_t device, bool cold)
{
    if (cold) memset(&watchdog, 0, sizeof(watchdog));
    switches = cut = operations = 0;
    reset_on_off = false;
    residual_page = 0;
    active_slot = -1;
    generation = 0;
    v2_record_t record;
    v2_storage_load_t load = v2_storage_load(&record);
    const bool valid = load == V2_STORAGE_LOADED || load == V2_STORAGE_RECOVERED;
    const v2_ops_t ops = {.apply = apply, .commit = store, .mark_stop = v2_storage_mark_stop};
    controller_v2_init(&board, &ops, device, true, valid ? &record : NULL,
                       load != V2_STORAGE_LOADED && load != V2_STORAGE_EMPTY);
}

static void tick(uint32_t ms, bool high, int ma)
{
    const v2_inputs_t input = {
        .current = {.quality = V2_VALID, .seq = ms + 1, .raw_ma = ma},
        .vbus_available = true, .vbus_high = high,
        .flow = {.quality = V2_VALID, .ml_min = 1500, .seq = ms + 1},
        .rpm = {1800, 1800, 1800}, .rpm_valid = 7, .rpm_window_ms = ms
    };
    controller_v2_step(&board, ms, &input);
}

static void running(void)
{
    memset(flash, 255, sizeof(flash));
    boot(33, true);
    for (unsigned t = 0; t <= 5000; t += 200) tick(t, true, 350);
    TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_RUNNING, board.status.output_state);
    operations = 0;
}

static void expect_stopped(bool cold)
{
    boot(33, cold);
    for (unsigned t = 0; t <= 2000; t += 200) {
        tick(t, true, 350);
        TEST_ASSERT_EQUAL_UINT(0, switches);
    }
    TEST_ASSERT_TRUE(board.record.flags & V2_RECORD_STOPPED);
}

static void finish_stop(void)
{
    for (unsigned i = 0; i < 20 && board.stopping; ++i) tick(board.now_ms + 100, true, 350);
    TEST_ASSERT_FALSE(board.stopping);
}

static void interrupt_stop(unsigned step)
{
    if (!setjmp(restart)) {
        reset_on_off = !step;
        cut = step;
        controller_v2_stop(&board);
        finish_stop();
        TEST_FAIL_MESSAGE("stop did not reach the requested interruption");
    }
}

void test_reset_during_cut_or_blank_erase_keeps_stop(void)
{
    running();
    interrupt_stop(0);
    expect_stopped(false);
    memset(flash, 255, sizeof(flash));
    flash[0] = 0;
    boot(33, true);
    TEST_ASSERT_TRUE(board.storage_error);
    interrupt_stop(1);
    expect_stopped(false);
    TEST_ASSERT_EQUAL_UINT(0, board.record.config.revision);
    TEST_ASSERT_TRUE(board.storage_error);
    TEST_ASSERT_EQUAL_UINT(0, operations);
}

static void expect_stop_across_resets(uint8_t flags)
{
    TEST_ASSERT_EQUAL_UINT(0, operations);
    const int slot = active_slot;
    const v2_slot_pages_t before = *slot_pages(slot);
    boot(33, false);
    const unsigned recovery_writes = operations;
    TEST_ASSERT_EQUAL_UINT(flags, board.record.flags);
    TEST_ASSERT_TRUE(board.status.flags & V2_FLAG_STORAGE_ERROR);
    TEST_ASSERT_EQUAL_UINT(0, switches);

    /* Lose scratch before the first control cycle of the watchdog boot. */
    expect_stopped(true);
    TEST_ASSERT_EQUAL_UINT(flags, board.record.flags);
    TEST_ASSERT_TRUE(board.status.flags & V2_FLAG_STORAGE_ERROR);
    TEST_ASSERT_EQUAL_INT(slot, active_slot);
    TEST_ASSERT_EQUAL_MEMORY(before.data, slot_pages(slot)->data, FLASH_PAGE_SIZE);
    TEST_ASSERT_EQUAL_MEMORY(before.commit, slot_pages(slot)->commit, FLASH_PAGE_SIZE);
    TEST_ASSERT_EQUAL_UINT(1, recovery_writes);
    TEST_ASSERT_EQUAL_UINT(0, operations);
}

void test_watchdog_then_power_loss_preserves_operator_stop(void)
{
    running();
    TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_stop(&board));
    tick(5100, true, 350);
    TEST_ASSERT_TRUE(board.stopping);
    TEST_ASSERT_EQUAL_UINT(7, switches);
    expect_stop_across_resets(V2_RECORD_STOPPED);

    running();
    interrupt_stop(0);
    expect_stop_across_resets(V2_RECORD_STOPPED);

    /* A reset after the commit page needs no further programming. */
    running();
    interrupt_stop(4);
    expect_stopped(false);
    TEST_ASSERT_EQUAL_UINT(0, operations);
}

void test_watchdog_then_power_loss_preserves_overcurrent(void)
{
    for (unsigned stopped = 0; stopped <= 1; ++stopped) {
        running();
        if (stopped) {
            interrupt_stop(1);
            boot(33, false);
            TEST_ASSERT_EQUAL_UINT(0, operations);
        }
        if (!setjmp(restart)) {
            reset_on_off = true;
            tick(5100, true, 5100);
            tick(5102, true, 5100);
            TEST_FAIL_MESSAGE("overcurrent did not cut power");
        }
        expect_stop_across_resets(V2_RECORD_STOPPED | V2_RECORD_OCP);
    }
}

void test_power_loss_after_each_stop_write_and_later_trip(void)
{
    for (unsigned step = 1; step <= 4; ++step) {
        running();
        interrupt_stop(step);
        expect_stopped(true);
    }
    running();
    interrupt_stop(1);
    boot(33, false);
    if (!setjmp(restart)) {
        cut = 2;
        tick(1, true, 5100);
        tick(3, true, 5100);
        TEST_FAIL_MESSAGE("missing second protection write");
    }
    expect_stopped(true);
    TEST_ASSERT_TRUE(board.record.flags & V2_RECORD_OCP);
}

void test_stop_page_must_be_erased_before_commit(void)
{
    for (unsigned page = 2; page <= 3; ++page) {
        running();
        residual_page = page;
        TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_stop(&board));
        finish_stop();
        TEST_ASSERT_TRUE(board.storage_error);
        expect_stopped(true);
    }
}

void test_standby_mismatch_survives_identity_rollback(void)
{
    for (unsigned version = 0; version < 2; ++version) {
        running();
        TEST_ASSERT_EQUAL_UINT(V2_OK, v2_power_control(&board, 1, 42, 1, V2_BOARD_AUTO, 0));
        for (unsigned ms = 5100; ms <= 10100; ms += 100) tick(ms, false, 350);
        TEST_ASSERT_EQUAL_HEX64(42, board.record.standby_id);
        if (version) {
            board.record.standby_build ^= 1u << 16;
            TEST_ASSERT_TRUE(v2_storage_commit(&board.record));
        }
        boot(version ? 33 : 34, true);
        TEST_ASSERT_EQUAL_HEX64(0, board.record.standby_id);
        expect_stopped(true);
        TEST_ASSERT_EQUAL_HEX64(0, board.record.standby_id);
        TEST_ASSERT_FALSE(board.storage_error);
    }
}

void test_only_post_enable_edge_can_confirm_flow(void)
{
    for (unsigned wrap = 0; wrap < 2; ++wrap) {
        memset(flash, 255, sizeof(flash));
        boot(33, true);
        board.ops.now_us = clock_us;
        simulated_us = wrap ? UINT32_MAX - 50u : 1900u;
        tick(0, true, 350);
        tick(1, true, 350);
        TEST_ASSERT_EQUAL_UINT(1, switches);
        flow_v2_sample_t sample = {0};
        const flow_period_t period = {.hat_us = 1500000};
        flow_v2_publish(&sample, &period, 9, true, 101, 99400);
        TEST_ASSERT_EQUAL_UINT(2, sample.sampled_ms);
        sample.seq = 3;
        sample.edge_us = simulated_us - 100u;
        v2_inputs_t input = {.current = {.quality = V2_VALID, .raw_ma = 350},
            .rpm = {1800, 1800, 1800}, .rpm_valid = 7};
        for (unsigned t = 201; t <= 4601; t += 200) {
            input.rpm_window_ms = t;
            input.current.seq = t;
            input.flow = flow_v2_reading(&sample, t, 450);
            controller_v2_step(&board, t, &input);
            if (t == 201) TEST_ASSERT_EQUAL_UINT(V2_EXPIRED, board.inputs.flow.quality);
        }
        TEST_ASSERT_EQUAL_UINT(CHECK_FLOW, board.power.stage);
        flow_v2_publish(&sample, &period, 9, true, 4602, 100);
        sample.edge_us = simulated_us + 100u;
        input.flow = flow_v2_reading(&sample, 4602, 450);
        input.current.seq++;
        controller_v2_step(&board, 4602, &input);
        TEST_ASSERT_EQUAL_UINT(CHECK_COMPLETE, board.power.stage);
    }
}
