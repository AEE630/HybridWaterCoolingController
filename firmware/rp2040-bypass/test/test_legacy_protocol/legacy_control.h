#pragma once

#include "legacy_board.h"

static const uint8_t run_frame[] = {0xA5, 0x5A, 40, 40, 15, 7, 4, 0xF3};
static const uint8_t stop_frame[] = {0xA5, 0x5A, 0, 0, 0, 0, 5, 0xFA};
static const uint8_t selftest_frame[] = {0xA5, 0x5A, 0, 0, 0, 8, 6, 0xF1};

static void send_at(uint32_t ms, const uint8_t *frame)
{
    queue_bytes(frame, BYPASS_CTRL_FRAME_LEN);
    step_at(ms);
}

static void expect_outputs(uint8_t a, uint8_t b, uint8_t fan, uint8_t switches)
{
    TEST_ASSERT_EQUAL_UINT8(a, board.a);
    TEST_ASSERT_EQUAL_UINT8(b, board.b);
    TEST_ASSERT_EQUAL_UINT8(fan, board.fan);
    TEST_ASSERT_EQUAL_HEX8(switches, board.switches);
}

static void start_running(void)
{
    reset_board(0);
    send_at(100, run_frame);
    expect_outputs(40, 40, 15, 7);
    TEST_ASSERT_EQUAL_UINT8(BYPASS_OWNER_HOST, board.telemetry.owner);
}

static void trip_overcurrent(void)
{
    start_running();
    board.current_ma = -5000;
    step_at(198);
    step_at(199);  /* no new sample */
    TEST_ASSERT_FALSE(s_oc_latched);
    step_at(200);
    TEST_ASSERT_TRUE(s_oc_latched);
    expect_outputs(0, 0, 0, 0);
    board.current_ma = 0;
}

static void test_late_all_stop_clears_latch_without_restarting(void)
{
    trip_overcurrent();
    step_at(1499);
    queue_bytes(stop_frame, sizeof(stop_frame));
    board.dtr = false;
    step_at(1500);
    TEST_ASSERT_FALSE(s_oc_latched);
    expect_outputs(0, 0, 0, 0);
    step_at(1520);
    expect_outputs(0, 0, 0, 0);
    step_at(2499);
    expect_outputs(20, 20, 10, 7);

    /* If loss of link was already due while latched, an offline stop
       must not release the old fallback request onto the outputs. */
    trip_overcurrent();
    board.dtr = false;
    step_at(1200);
    send_at(1500, stop_frame);
    TEST_ASSERT_FALSE(s_oc_latched);
    expect_outputs(0, 0, 0, 0);
    step_at(4000);
    expect_outputs(0, 0, 0, 0);
    board.dtr = true;
    send_at(4020, run_frame);
    expect_outputs(40, 40, 15, 7);
}

static void test_only_exact_all_stop_clears_latch(void)
{
    const uint8_t reserved[] = {0xA5, 0x5A, 0, 0, 0, 0x10, 7, 0xE8};
    trip_overcurrent();
    board.dtr = false;
    step_at(2400);
    expect_outputs(0, 0, 0, 0);
    board.dtr = true;
    queue_bytes(selftest_frame, sizeof(selftest_frame));
    send_at(2500, reserved);
    TEST_ASSERT_EQUAL_UINT32(2500, s_last_ctrl_ms);
    TEST_ASSERT_TRUE(s_oc_latched);
    TEST_ASSERT_FALSE(s_oc_selftest);
    send_at(2520, stop_frame);
    TEST_ASSERT_FALSE(s_oc_latched);
    expect_outputs(0, 0, 0, 0);
    send_at(2540, run_frame);
    expect_outputs(40, 40, 15, 7);
}

static void test_disconnected_run_cannot_overwrite_fallback(void)
{
    start_running();
    step_at(2100);
    expect_outputs(20, 20, 10, 7);
    const unsigned writes = board.writes;
    queue_bytes(run_frame, sizeof(run_frame));
    board.dtr = false;
    step_at(2200);
    TEST_ASSERT_EQUAL_UINT(writes, board.writes);
    TEST_ASSERT_EQUAL_UINT32(100, s_last_ctrl_ms);
    step_at(10000);
    expect_outputs(20, 20, 10, 7);
    send_at(10020, stop_frame);
    step_at(13000);
    expect_outputs(0, 0, 0, 0);
}

static void test_disconnected_frames_cannot_extend_control_or_arm_selftest(void)
{
    start_running();
    step_at(2000);
    board.dtr = false;
    queue_bytes(selftest_frame, sizeof(selftest_frame));
    send_at(2099, run_frame);
    TEST_ASSERT_FALSE(s_oc_selftest);
    step_at(2100);
    expect_outputs(20, 20, 10, 7);
}

static void test_queued_stop_survives_reopen_between_reads(void)
{
    for (size_t split = 1; split < sizeof(run_frame); ++split) {
        start_running();
        queue_bytes(run_frame, split);
        step_at(101);
        queue_bytes(run_frame + split, sizeof(run_frame) - split);
        queue_bytes(run_frame, sizeof(run_frame));
        queue_bytes(stop_frame, sizeof(stop_frame));
        board.dtr = false;
        step_at(102);
        TEST_ASSERT_EQUAL_UINT(sizeof(stop_frame) - split, board.rx_size);
        TEST_ASSERT_EQUAL_UINT(1, board.writes);
        TEST_ASSERT_EQUAL_UINT32(100, s_last_ctrl_ms);

        board.dtr = true;
        step_at(103);
        TEST_ASSERT_EQUAL_UINT(0, board.rx_size);
        TEST_ASSERT_EQUAL_UINT32(103, s_last_ctrl_ms);
        TEST_ASSERT_EQUAL_UINT(2, board.writes);
        expect_outputs(0, 0, 0, 0);
    }
}

static void test_unread_commands_remain_offline_after_reopen(void)
{
    start_running();
    step_at(2100);
    const unsigned writes = board.writes;
    board.dtr = false;
    for (unsigned i = 0; i < 3; ++i) {
        queue_bytes(run_frame, sizeof(run_frame));
        queue_bytes(selftest_frame, sizeof(selftest_frame));
    }
    step_at(2101);
    TEST_ASSERT_EQUAL_UINT(32, board.rx_size);
    board.dtr = true;
    step_at(2102);
    step_at(2103);
    TEST_ASSERT_EQUAL_UINT(0, board.rx_size);
    TEST_ASSERT_EQUAL_UINT(writes, board.writes);
    TEST_ASSERT_FALSE(s_oc_selftest);
    TEST_ASSERT_FALSE(s_oc_latched);
    TEST_ASSERT_EQUAL_UINT32(100, s_last_ctrl_ms);
    TEST_ASSERT_EQUAL_UINT(OWNER_FAILSAFE, s_owner);
    expect_outputs(20, 20, 10, 7);
    send_at(2104, run_frame);
    expect_outputs(40, 40, 15, 7);
}

static void test_new_bytes_cannot_complete_an_offline_prefix(void)
{
    const uint8_t *frames[] = {run_frame, selftest_frame, stop_frame};
    for (size_t i = 0; i < sizeof(frames) / sizeof(frames[0]); ++i) {
        for (size_t split = 1; split < BYPASS_CTRL_FRAME_LEN; ++split) {
            const bool latched = frames[i] == stop_frame;
            if (latched) trip_overcurrent();
            else start_running();
            const unsigned writes = board.writes;
            board.dtr = false;
            queue_bytes(run_frame, sizeof(run_frame));
            queue_bytes(run_frame, sizeof(run_frame));
            queue_bytes(frames[i], split);
            step_at(201);
            TEST_ASSERT_EQUAL_UINT(split, board.rx_size);

            /* Old prefix and new suffix arrive in the same read. */
            board.dtr = true;
            queue_bytes(frames[i] + split, BYPASS_CTRL_FRAME_LEN - split);
            step_at(202);
            TEST_ASSERT_EQUAL_UINT(writes, board.writes);
            TEST_ASSERT_EQUAL_UINT32(100, s_last_ctrl_ms);
            TEST_ASSERT_FALSE(s_oc_selftest);
            TEST_ASSERT_EQUAL(latched, s_oc_latched);
        }
    }
}

static void test_no_control_timeout_while_dtr_is_debouncing(void)
{
    start_running();
    step_at(2000);
    board.dtr = false;
    step_at(2099);
    expect_outputs(40, 40, 15, 7);
    step_at(2100);
    expect_outputs(20, 20, 10, 7);
    TEST_ASSERT_EQUAL_STRING("FAILSAFE ctrl >2000ms no frame", board.failsafe_log);
}

static void test_reopening_dtr_requires_new_control_to_leave_fallback(void)
{
    start_running();
    board.dtr = false;
    step_at(1099);
    expect_outputs(40, 40, 15, 7);
    step_at(1100);
    expect_outputs(20, 20, 10, 7);
    TEST_ASSERT_EQUAL_STRING("FAILSAFE no host >1000ms: pump 20/20% fan 10% sw=7", board.failsafe_log);
    board.dtr = true;
    step_at(1200);
    TEST_ASSERT_EQUAL_UINT8(BYPASS_OWNER_FAILSAFE, board.telemetry.owner);
    TEST_ASSERT_EQUAL_UINT8(20, board.telemetry.applied_pump_a_duty);
    send_at(1220, run_frame);
    TEST_ASSERT_EQUAL_UINT8(BYPASS_OWNER_HOST, board.telemetry.owner);
    expect_outputs(40, 40, 15, 7);
}

static void test_boot_fallback_with_and_without_dtr(void)
{
    reset_board(0);
    step_at(20);
    TEST_ASSERT_EQUAL_UINT8(BYPASS_OWNER_IDLE, board.telemetry.owner);
    step_at(1999);
    expect_outputs(0, 0, 0, 0);
    step_at(2000);
    expect_outputs(20, 20, 10, 7);

    reset_board(UINT32_MAX - 500u);
    board.dtr = false;
    step_at(498);
    expect_outputs(0, 0, 0, 0);
    step_at(499);
    expect_outputs(20, 20, 10, 7);
}

static void test_expired_selftest_cannot_supply_a_real_trip_sample(void)
{
    start_running();
    board.read_failed = true;
    send_at(200, selftest_frame);
    board.read_failed = false;
    step_at(1198);
    TEST_ASSERT_EQUAL_UINT8(1, s_oc_over_count);
    board.current_ma = 5000;
    step_at(1200);
    TEST_ASSERT_FALSE(s_oc_selftest);
    TEST_ASSERT_FALSE(s_oc_latched);
    TEST_ASSERT_EQUAL_INT(5000, s_oc_peak_ma);
    step_at(1202);
    TEST_ASSERT_TRUE(s_oc_latched);
}

static void test_read_failure_breaks_overcurrent_streak(void)
{
    start_running();
    board.current_ma = 7000;
    step_at(200);
    board.read_failed = true;
    step_at(202);
    board.read_failed = false;
    board.current_ma = 5000;
    step_at(204);
    TEST_ASSERT_FALSE(s_oc_latched);
    TEST_ASSERT_EQUAL_INT(5000, s_oc_peak_ma);
    step_at(206);
    TEST_ASSERT_TRUE(s_oc_latched);
}

static void test_stale_sample_cannot_complete_overcurrent_trip(void)
{
    start_running();
    board.current_ma = 5000;
    step_at(200);
    step_at(1300);
    TEST_ASSERT_FALSE(s_oc_latched);
    step_at(1302);
    TEST_ASSERT_TRUE(s_oc_latched);
}

static void test_selftest_needs_two_fresh_samples(void)
{
    start_running();
    send_at(198, selftest_frame);
    step_at(199);
    TEST_ASSERT_FALSE(s_oc_latched);
    step_at(200);
    TEST_ASSERT_TRUE(s_oc_latched);
    TEST_ASSERT_FALSE(s_oc_selftest);
    expect_outputs(0, 0, 0, 0);
}

static void test_truncated_control_does_not_swallow_all_stop(void)
{
    /* A stop header in switches/sequence plus a zero duty can also pass
       the truncated command's XOR. Never energize the spliced command. */
    const uint8_t truncated[] = {0xA5, 0x5A, 20, 20, 0};
    start_running();
    queue_bytes(truncated, sizeof(truncated));
    send_at(1120, stop_frame);
    expect_outputs(0, 0, 0, 0);
    TEST_ASSERT_EQUAL_UINT(2, board.writes);

    for (size_t prefix = 1; prefix < sizeof(run_frame); ++prefix) {
        start_running();
        queue_bytes(run_frame, prefix);
        step_at(1100);
        TEST_ASSERT_EQUAL_UINT32(100, s_last_ctrl_ms);
        send_at(1120, stop_frame);
        TEST_ASSERT_EQUAL_UINT32(1120, s_last_ctrl_ms);
        expect_outputs(0, 0, 0, 0);
        TEST_ASSERT_FALSE(s_oc_selftest);
        TEST_ASSERT_EQUAL_UINT(2, board.writes);
    }
}

static void test_split_control_and_sync_bytes_in_sequence_and_checksum(void)
{
    const uint8_t reserved[] = {0xA5, 0x5A, 20, 20, 10, 0xA5, 0x5A, 10};
    start_running();
    send_at(200, reserved);
    expect_outputs(20, 20, 10, 5);
    TEST_ASSERT_FALSE(s_oc_selftest);

    const uint8_t stop[] = {0xA5, 0x5A, 0, 0, 0, 0, 0xA5, 0x5A};
    for (size_t split = 1; split < sizeof(stop); ++split) {
        start_running();
        queue_bytes(stop, split);
        step_at(1100);
        expect_outputs(40, 40, 15, 7);
        queue_bytes(stop + split, sizeof(stop) - split);
        step_at(1120);
        expect_outputs(0, 0, 0, 0);
        send_at(1140, run_frame);
        expect_outputs(40, 40, 15, 7);
    }
}

static void test_bad_checksum_does_not_renew_or_block_next_frame(void)
{
    start_running();
    uint8_t bad[sizeof(run_frame)];
    memcpy(bad, run_frame, sizeof(bad));
    bad[7] ^= 1;
    send_at(1100, bad);
    TEST_ASSERT_EQUAL_UINT32(100, s_last_ctrl_ms);
    queue_bytes(bad, sizeof(bad));
    send_at(1120, stop_frame);
    expect_outputs(0, 0, 0, 0);
}
