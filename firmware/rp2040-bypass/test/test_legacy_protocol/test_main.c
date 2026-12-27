#include "bypass_proto.h"
#include "usb_recovery.h"

#include <stdio.h>
#include <string.h>
#include <unity.h>

#include "legacy_control.h"

void setUp(void) {}
void tearDown(void) {}

static void check_legacy_vector(const char *name, const uint8_t *wire, size_t wire_len)
{
    TEST_ASSERT_TRUE(wire_len >= 2);
    TEST_ASSERT_EQUAL_HEX8(wire[wire_len - 1], bypass_calc_xor_checksum(wire, wire_len - 1));
    if (strcmp(name, "CONTROL") == 0) {
        bypass_ctrl_frame_t control;
        TEST_ASSERT_EQUAL_UINT(sizeof(control), wire_len);
        memcpy(&control, wire, sizeof(control));
        TEST_ASSERT_EQUAL_HEX8(BYPASS_CTRL_SYNC0, control.sync0);
        TEST_ASSERT_EQUAL_HEX8(BYPASS_CTRL_SYNC1, control.sync1);
        TEST_ASSERT_EQUAL_UINT8(40, control.pump_a_duty);
        TEST_ASSERT_EQUAL_UINT8(40, control.pump_b_duty);
        TEST_ASSERT_EQUAL_UINT8(15, control.fan_duty);
        TEST_ASSERT_EQUAL_HEX8(BYPASS_SW_HOST_MASK, control.switches);
    } else {
        bypass_telemetry_frame_t telemetry;
        TEST_ASSERT_EQUAL_STRING("TELEMETRY", name);
        TEST_ASSERT_EQUAL_UINT(sizeof(telemetry), wire_len);
        memcpy(&telemetry, wire, sizeof(telemetry));
        TEST_ASSERT_EQUAL_HEX8(BYPASS_TELEM_SYNC0, telemetry.sync0);
        TEST_ASSERT_EQUAL_HEX8(BYPASS_TELEM_SYNC1, telemetry.sync1);
        TEST_ASSERT_EQUAL_UINT8(BYPASS_OWNER_HOST, telemetry.owner);
        TEST_ASSERT_EQUAL_UINT8(40, telemetry.applied_pump_a_duty);
        TEST_ASSERT_EQUAL_UINT8(40, telemetry.applied_pump_b_duty);
        TEST_ASSERT_EQUAL_UINT8(15, telemetry.applied_fan_duty);
    }
}

static void test_legacy_frames(void)
{
    const char path[] = "../../tests/fixtures/usb-cdc/frames.txt";
    FILE *fixture = fopen(path, "r");
    TEST_ASSERT_NOT_NULL_MESSAGE(fixture, path);
    char line[256];
    bool control_seen = false;
    bool telemetry_seen = false;
    while (fgets(line, sizeof(line), fixture)) {
        char *generation = strtok(line, " \t\r\n");
        if (!generation || strcmp(generation, "legacy") != 0) {
            continue;
        }
        const char *name = strtok(NULL, " \t\r\n");
        const char *hex = strtok(NULL, " \t\r\n");
        TEST_ASSERT_NOT_NULL(name);
        TEST_ASSERT_NOT_NULL(hex);
        TEST_ASSERT_EQUAL_STRING("-", strtok(NULL, " \t\r\n"));
        uint8_t wire[BYPASS_TELEM_FRAME_LEN];
        const size_t length = strlen(hex);
        TEST_ASSERT_EQUAL_UINT(length, strspn(hex, "0123456789ABCDEFabcdef"));
        TEST_ASSERT_EQUAL_UINT(0, length % 2);
        TEST_ASSERT_TRUE(length / 2 <= sizeof(wire));
        for (size_t i = 0; i < length / 2; ++i) {
            TEST_ASSERT_EQUAL_INT(1, sscanf(hex + i * 2, "%2hhx", &wire[i]));
        }
        check_legacy_vector(name, wire, length / 2);
        control_seen |= strcmp(name, "CONTROL") == 0;
        telemetry_seen |= strcmp(name, "TELEMETRY") == 0;
    }
    TEST_ASSERT_EQUAL_INT(0, ferror(fixture));
    fclose(fixture);
    TEST_ASSERT_TRUE(control_seen);
    TEST_ASSERT_TRUE(telemetry_seen);
}

static void test_usb_recovery_preserves_minimum_spacing_after_a_completed_transfer(void)
{
    hwcc_usb_recovery_t recovery = {0};
    const uint32_t first = UINT32_MAX - 3000u;
    TEST_ASSERT_EQUAL_UINT(HWCC_USB_NO_ACTION, hwcc_usb_recovery_step(&recovery, first - 5000u, true, true, true, false, false));
    TEST_ASSERT_EQUAL_UINT(HWCC_USB_DETACH, hwcc_usb_recovery_step(&recovery, first, true, true, true, false, false));
    TEST_ASSERT_EQUAL_UINT(HWCC_USB_ATTACH, hwcc_usb_recovery_step(&recovery, first + 250u, true, false, false, false, false));
    TEST_ASSERT_EQUAL_UINT(HWCC_USB_RESTORED, hwcc_usb_recovery_step(&recovery, first + 1000u, true, true, false, false, true));
    TEST_ASSERT_EQUAL_UINT(0, recovery.attempts);
    TEST_ASSERT_EQUAL_UINT(HWCC_USB_NO_ACTION, hwcc_usb_recovery_step(&recovery, first + 1100u, true, true, true, false, false));
    TEST_ASSERT_EQUAL_UINT(HWCC_USB_NO_ACTION, hwcc_usb_recovery_step(&recovery, first + 6100u, true, true, true, false, false));
    TEST_ASSERT_EQUAL_UINT(HWCC_USB_NO_ACTION, hwcc_usb_recovery_step(&recovery, first + 9999u, true, true, true, false, false));
    TEST_ASSERT_EQUAL_UINT(HWCC_USB_DETACH, hwcc_usb_recovery_step(&recovery, first + 10000u, true, true, true, false, false));
    TEST_ASSERT_EQUAL_UINT(1, recovery.attempts);
}

static void test_usb_recovery_waits_for_an_independent_stall_and_bounds_attempts(void)
{
    hwcc_usb_recovery_t recovery = {0};
    TEST_ASSERT_EQUAL_UINT(HWCC_USB_NO_ACTION, hwcc_usb_recovery_step(&recovery, 9000, false, true, true, false, false));
    TEST_ASSERT_EQUAL_UINT(HWCC_USB_NO_ACTION, hwcc_usb_recovery_step(&recovery, 19000, true, false, true, false, false));
    TEST_ASSERT_EQUAL_UINT(HWCC_USB_NO_ACTION, hwcc_usb_recovery_step(&recovery, 20000, true, true, true, false, false));
    TEST_ASSERT_EQUAL_UINT(HWCC_USB_NO_ACTION, hwcc_usb_recovery_step(&recovery, 25100, true, true, true, false, true));
    TEST_ASSERT_EQUAL_UINT(HWCC_USB_NO_ACTION, hwcc_usb_recovery_step(&recovery, 26000, true, true, true, false, false));
    uint32_t at = 31000;
    for (unsigned i = 0; i < 3; ++i) {
        TEST_ASSERT_EQUAL_UINT(HWCC_USB_DETACH, hwcc_usb_recovery_step(&recovery, at, true, true, true, false, false));
        TEST_ASSERT_EQUAL_UINT(i + 1, recovery.attempts);
        TEST_ASSERT_EQUAL_UINT(HWCC_USB_NO_ACTION, hwcc_usb_recovery_step(&recovery, at + 100, true, false, false, false, false));
        TEST_ASSERT_EQUAL_UINT(HWCC_USB_ATTACH, hwcc_usb_recovery_step(&recovery, at + 250, true, false, false, false, false));
        TEST_ASSERT_EQUAL_UINT(HWCC_USB_NO_ACTION, hwcc_usb_recovery_step(&recovery, at + 1000, true, true, true, false, false));
        TEST_ASSERT_EQUAL_UINT(HWCC_USB_NO_ACTION, hwcc_usb_recovery_step(&recovery, at + 9000, true, true, true, false, false));
        at += 10000;
    }
    TEST_ASSERT_EQUAL_UINT(HWCC_USB_EXHAUSTED, hwcc_usb_recovery_step(&recovery, at, true, true, true, false, false));
    TEST_ASSERT_EQUAL_UINT(HWCC_USB_NO_ACTION, hwcc_usb_recovery_step(&recovery, at + 1, true, true, true, false, false));
    TEST_ASSERT_EQUAL_UINT(HWCC_USB_RESTORED, hwcc_usb_recovery_step(&recovery, at + 2, true, true, false, false, true));
    TEST_ASSERT_EQUAL_UINT(0, recovery.attempts);
}

int main(void)
{
    UNITY_BEGIN();
    RUN_TEST(test_legacy_frames);
    RUN_TEST(test_late_all_stop_clears_latch_without_restarting);
    RUN_TEST(test_only_exact_all_stop_clears_latch);
    RUN_TEST(test_disconnected_run_cannot_overwrite_fallback);
    RUN_TEST(test_disconnected_frames_cannot_extend_control_or_arm_selftest);
    RUN_TEST(test_queued_stop_survives_reopen_between_reads);
    RUN_TEST(test_unread_commands_remain_offline_after_reopen);
    RUN_TEST(test_new_bytes_cannot_complete_an_offline_prefix);
    RUN_TEST(test_no_control_timeout_while_dtr_is_debouncing);
    RUN_TEST(test_reopening_dtr_requires_new_control_to_leave_fallback);
    RUN_TEST(test_boot_fallback_with_and_without_dtr);
    RUN_TEST(test_expired_selftest_cannot_supply_a_real_trip_sample);
    RUN_TEST(test_read_failure_breaks_overcurrent_streak);
    RUN_TEST(test_stale_sample_cannot_complete_overcurrent_trip);
    RUN_TEST(test_selftest_needs_two_fresh_samples);
    RUN_TEST(test_truncated_control_does_not_swallow_all_stop);
    RUN_TEST(test_split_control_and_sync_bytes_in_sequence_and_checksum);
    RUN_TEST(test_bad_checksum_does_not_renew_or_block_next_frame);
    RUN_TEST(test_usb_recovery_preserves_minimum_spacing_after_a_completed_transfer);
    RUN_TEST(test_usb_recovery_waits_for_an_independent_stall_and_bounds_attempts);
    return UNITY_END();
}
