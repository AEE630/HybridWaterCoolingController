/* Native boundary for the Arduino setup()/loop() in src/main.c. The CDC FIFO
 * can still contain bytes after the host has lowered DTR. */
#pragma once

#include "bypass_dbg.h"
#include "hw_actuators.h"
#include "hw_sensors.h"
#include "usb_recovery_rp2040.h"

#include <stdarg.h>
#include <stdio.h>
#include <string.h>
#include <unity.h>

static struct {
    uint32_t ms;
    bool dtr;
    uint8_t rx[64];
    size_t rx_size;
    bypass_telemetry_frame_t telemetry;
    uint8_t a, b, fan, switches;
    unsigned writes;
    char failsafe_log[BYPASS_DBG_MAXLINE + 1];
    int16_t current_ma;
    bool read_failed;
    bool current_valid;
    uint32_t last_sample_ms;
} board;

typedef unsigned int uint;
static struct { uint32_t gpio_oe, gpio_out; } sio;
static struct { struct { uint32_t csr; } slice[8]; } pwm;
#define sio_hw (&sio)
#define pwm_hw (&pwm)
#define PWM_CH0_CSR_EN_BITS 1u
#define pwm_gpio_to_slice_num(pin) (((pin) / 2u) & 7u)
#define gpio_get_function(pin) 4u
#define gpio_get_dir(pin) 1u
#define get_absolute_time() board.ms
#define to_ms_since_boot(t) (t)
#define save_and_disable_interrupts() 0u
#define restore_interrupts(saved) ((void)(saved))
#define watchdog_caused_reboot() false
#define watchdog_enable_caused_reboot() false
#define watchdog_enable(ms, pause) ((void)0)
#define watchdog_update() ((void)0)

static bool tud_cdc_connected(void) { return board.dtr; }
static uint32_t tud_cdc_available(void) { return (uint32_t)board.rx_size; }
static uint32_t tud_cdc_read(void *dst, uint32_t capacity)
{
    const uint32_t available = tud_cdc_available();
    const uint32_t size = available < capacity ? available : capacity;
    memcpy(dst, board.rx, size);
    board.rx_size -= size;
    memmove(board.rx, board.rx + size, board.rx_size);
    return size;
}
static uint32_t tud_cdc_write_available(void) { return sizeof(board.telemetry); }
static uint32_t tud_cdc_write(const void *src, uint32_t size)
{
    TEST_ASSERT_EQUAL_UINT(sizeof(board.telemetry), size);
    TEST_ASSERT_EQUAL_HEX8(0, bypass_calc_xor_checksum(src, size));
    memcpy(&board.telemetry, src, size);
    return size;
}
static void tud_cdc_write_flush(void) {}
bool hwcc_usb_io_ready(void) { return true; }
void hwcc_usb_rx_progress(uint32_t size) { (void)size; }
uint8_t hwcc_usb_attempts(void) { return 0; }
hwcc_usb_recovery_action_t hwcc_usb_service_recovery(uint32_t now_ms, bool independent, bool blocked)
{
    (void)now_ms;
    (void)independent;
    (void)blocked;
    return HWCC_USB_NO_ACTION;
}

void bypass_dbg_init(void) {}
void bypass_dbg_printf(const char *fmt, ...)
{
    if (strncmp(fmt, "FAILSAFE ", 9) != 0) return;
    va_list args;
    va_start(args, fmt);
    vsnprintf(board.failsafe_log, sizeof(board.failsafe_log), fmt, args);
    va_end(args);
}
void bypass_dbg_pump(void) {}
void hw_actuators_early_init(void) {}
void hw_actuators_init(void) {}
void hw_actuators_apply(uint8_t a, uint8_t b, uint8_t fan, uint8_t switches)
{
    ++board.writes;
    board.a = a;
    board.b = b;
    board.fan = fan;
    board.switches = switches;
}
uint8_t hw_actuators_get_switches(void) { return board.switches; }
void hw_actuators_get_duties(uint8_t *a, uint8_t *b, uint8_t *fan)
{
    *a = board.a;
    *b = board.b;
    *fan = board.fan;
}

void hw_sensors_init(void) { board.last_sample_ms = board.ms - 2u; }
void hw_sensors_poll(uint32_t now_ms) { (void)now_ms; }
void hw_sensors_fill_telemetry(bypass_telemetry_frame_t *frame) { memset(frame, 0, sizeof(*frame)); }
int16_t hw_sensors_ocp_current_ma(void) { return board.current_ma; }
bool hw_sensors_ocp_armed(uint32_t now_ms)
{
    return board.current_valid && now_ms - board.last_sample_ms < BYPASS_OCP_UNARMED_MS;
}
bool hw_sensors_ocp_sample(uint32_t now_ms, int16_t *ma)
{
    /* A skipped poll retains validity. An attempted but failed read loses it. */
    if (now_ms - board.last_sample_ms < 2u) return false;
    board.last_sample_ms = now_ms;
    board.current_valid = !board.read_failed;
    if (board.read_failed) return false;
    *ma = board.current_ma;
    return true;
}

#define BYPASS_NATIVE_TEST
#define ARDUINO 1
#include "../../src/main.c"
#undef ARDUINO
#undef BYPASS_NATIVE_TEST

static void reset_board(uint32_t now_ms)
{
    memset(&board, 0, sizeof(board));
    board.ms = now_ms;
    board.dtr = true;
    s_owner = OWNER_IDLE;
    s_last_ctrl_ms = 0;
    s_oc_latched = false;
    s_oc_selftest = false;
    s_oc_over_count = 0;
    s_oc_peak_ma = 0;
    setup();
}

static void step_at(uint32_t now_ms)
{
    board.ms = now_ms;
    loop();
}

static void queue_bytes(const uint8_t *data, size_t size)
{
    TEST_ASSERT_TRUE(board.rx_size + size <= sizeof(board.rx));
    memcpy(board.rx + board.rx_size, data, size);
    board.rx_size += size;
}
