#include "boards/pico_v2.h"
#include "config.h"
#include "controller_v2.h"
#include "pins.h"
#include "ds18b20.h"
#include "firmware_version.h"
#include "hw_actuators.h"
#include "hw_sensors.h"
#include "panel_v2.h"
#include "v2_storage.h"
#include "usb_recovery_rp2040.h"

#include <hardware/sync.h>
#include <hardware/watchdog.h>
#include <hardware/structs/watchdog.h>
#include <pico/bootrom.h>
#include <pico/rand.h>
#include <pico/stdlib.h>
#include <pico/unique_id.h>
#include <stddef.h>
#include <stdio.h>
#include <string.h>
#include <tusb.h>

enum { CDC_RX_BUDGET = 32, CDC_TX_BUDGET = 64, WATCHDOG_MS = 50 };
enum {
    BACKGROUND_SENSORS,
    BACKGROUND_PROBES,
#if HWCC_V2_ENABLE_LCD
    BACKGROUND_DISPLAY,
#endif
    BACKGROUND_TASK_COUNT
};

static controller_v2_t controller;
static v2_inputs_t inputs;
static ds18b20_t probes;
static usb_cdc_decoder_t decoder;
static bool connected;
static uint64_t diagnostic_session;
static const char *boot_diagnostic;
static char usb_diagnostic[64];
static bool tx_blocked;
static uint8_t usb_attempt;

/* One flash record per image. The release tool reads this board's actual output
 * permission and firmware version from the UF2 before signing its manifest. */
struct v2_release_profile {
    char tag[16];
    uint16_t version[3];
    uint8_t outputs_confirmed;
    uint8_t variant;
};
_Static_assert(offsetof(struct v2_release_profile, version) == 16 &&
               offsetof(struct v2_release_profile, outputs_confirmed) == 22 &&
               offsetof(struct v2_release_profile, variant) == 23,
               "UF2 release profile layout must match verify-ota-image.mjs");

const struct v2_release_profile hwcc_v2_release_profile __attribute__((aligned(32))) = {
    "HWCC:rp2040_v2B",
    {V2_FIRMWARE_MAJOR, V2_FIRMWARE_MINOR, V2_FIRMWARE_PATCH},
    HWCC_V2_OUTPUTS_CONFIRMED, V2_FIRMWARE_VARIANT
};

static struct {
    uint8_t bytes[CDC_RX_BUDGET];
    size_t size;
    size_t pos;
} rx;

static struct {
    uint8_t bytes[USB_CDC_MAX_WIRE_SIZE];
    size_t size;
    size_t pos;
    uint64_t session_id;
    uint32_t seq;
    uint8_t kind;
} tx;

_Static_assert(DS18B20_ROLES == 4 && DS18B20_MAX_PROBES == V2_MAX_PROBES, "v2 probe dimensions");
_Static_assert((int)DS18B20_VALID == V2_VALID && (int)DS18B20_STALE == V2_EXPIRED &&
               DS18B20_MAX_AGE_MS == V2_TEMP_MAX_AGE_MS, "v2 probe quality and age mapping");
_Static_assert(PICO_UNIQUE_BOARD_ID_SIZE_BYTES <= 8u, "v2 device ID fits in the protocol field");

static void apply_outputs(void *context, const v2_output_t *output)
{
    (void)context;
    if (hwcc_v2_release_profile.outputs_confirmed) {
        hw_actuators_apply(output->duty[0], output->duty[1], output->duty[2], output->switches);
    } else {
        hw_actuators_apply(0, 0, 0, 0);
    }
}

static bool commit_record(void *context, const v2_record_t *record)
{
    (void)context;
    return v2_storage_commit(record);
}

static uint64_t connection_nonce(void *context)
{
    (void)context;
    uint64_t nonce;
    do {
        nonce = get_rand_64();
    } while (nonce == 0);
    return nonce;
}

static bool queue_frame(void *context, const usb_cdc_frame_t *frame)
{
    (void)context;
    if (!connected || tx.size != 0) {
        return false;
    }
    tx.size = usb_cdc_frame_encode(frame, tx.bytes, sizeof(tx.bytes));
    tx.pos = 0;
    tx.kind = frame->kind;
    tx.session_id = frame->session_id;
    tx.seq = frame->seq;
    return tx.size != 0;
}

static void update_link(void)
{
    /* Arduino-Pico services TinyUSB from its USB IRQ. Do not preempt a foreground
     * endpoint claim or CDC FIFO operation with the IRQ accessing the same state. */
    const uint32_t interrupts = save_and_disable_interrupts();
    const bool ready = hwcc_usb_io_ready();
    const bool active = ready && tud_cdc_connected();
    if (ready && !active && connected) {
        tud_cdc_read_flush();
        tud_cdc_write_clear();
    }
    restore_interrupts(interrupts);
    if (active == connected) {
        return;
    }
    connected = active;
    rx.size = rx.pos = tx.size = tx.pos = 0;
    diagnostic_session = 0;
    usb_cdc_decoder_reset(&decoder);
    controller_v2_link(&controller, connected);
}

static void send_cdc_chunk(void)
{
    tx_blocked = false;
    if (!connected || tx.size == 0) {
        return;
    }
    size_t requested = tx.size - tx.pos;
    if (requested > CDC_TX_BUDGET) requested = CDC_TX_BUDGET;
    uint32_t sent = 0;
    const uint32_t interrupts = save_and_disable_interrupts();
    if (tud_cdc_connected()) {
        const uint32_t available = tud_cdc_write_available();
        tx_blocked = available == 0;
        if (requested > available) requested = available;
        if (requested != 0) {
            sent = tud_cdc_write(tx.bytes + tx.pos, (uint32_t)requested);
            tud_cdc_write_flush();
        }
    }
    restore_interrupts(interrupts);

    tx.pos += sent;
    if (tx.pos == tx.size) {
        if (tx.kind == V2_TELEMETRY) {
            controller_v2_telemetry_sent(&controller, tx.session_id, tx.seq);
        }
        tx.size = 0;
    }
}

static void receive_cdc_chunk(void)
{
    if (!connected) {
        return;
    }
    if (rx.pos == rx.size) {
        const uint32_t interrupts = save_and_disable_interrupts();
        rx.size = tud_cdc_connected() ? tud_cdc_read(rx.bytes, sizeof(rx.bytes)) : 0;
        restore_interrupts(interrupts);
        hwcc_usb_rx_progress((uint32_t)rx.size);
        rx.pos = 0;
    }
    while (rx.pos < rx.size) {
        usb_cdc_frame_t frame;
        if (usb_cdc_decoder_push(&decoder, rx.bytes[rx.pos++], &frame) == USB_CDC_RX_FRAME) {
            controller_v2_rx(&controller, &frame);
            return;
        }
    }
}

static uint64_t stable_device_id(void)
{
    pico_unique_board_id_t id;
    pico_get_unique_board_id(&id);
    uint64_t value = 0;
    for (unsigned i = 0; i < sizeof(id.id); ++i) {
        value |= (uint64_t)id.id[i] << (8u * i);
    }
    return value == 0 ? 1 : value;
}

#if HWCC_V2_OUTPUTS_CONFIRMED
#define PROFILE_DIAGNOSTIC ""
#else
#define PROFILE_DIAGNOSTIC "Outputs disabled for provisional board profile. "
#endif

static const char *startup_diagnostic(v2_storage_load_t load)
{
    switch (load) {
    case V2_STORAGE_EMPTY:
        return PROFILE_DIAGNOSTIC "Flash journal was empty at startup.";
    case V2_STORAGE_RECOVERED:
        return PROFILE_DIAGNOSTIC "Flash journal recovered from one damaged slot at startup.";
    case V2_STORAGE_CORRUPT:
        return PROFILE_DIAGNOSTIC "Flash journal was corrupt or ambiguous at startup.";
    case V2_STORAGE_INVALID_LAYOUT:
        return PROFILE_DIAGNOSTIC "Flash journal layout does not match the board profile.";
    case V2_STORAGE_LOADED:
        return PROFILE_DIAGNOSTIC;
    }
    return PROFILE_DIAGNOSTIC;
}

/* Scratch 0 is not one of the bootrom reboot-vector registers (4..7). */
static uint32_t start_attempts(bool begin)
{
    const uint32_t marker = 0x48574300u;
    const uint32_t saved = watchdog_hw->scratch[0];
    const uint32_t count = (saved & ~255u) == marker ? saved & 255u : 0u;
    if (!begin) {
        watchdog_hw->scratch[0] = 0;
        return 0;
    }
    watchdog_hw->scratch[0] = marker | (count < 3u ? count + 1u : 3u);
    return count;
}

void setup(void)
{
    hw_actuators_early_init();
    hw_actuators_init();
    hw_sensors_init();
#if HWCC_VBUS_SENSE
    /* Pico onboard divider. Never source current or enable pulls on this pin. */
    gpio_init(PIN_RP_VBUS_SENSE);
    gpio_set_dir(PIN_RP_VBUS_SENSE, GPIO_IN);
    gpio_disable_pulls(PIN_RP_VBUS_SENSE);
#endif
#if HWCC_V2_ENABLE_LCD
    panel_v2_init((uint32_t)to_ms_since_boot(get_absolute_time()));
#endif
    ds18b20_init(&probes, ds18b20_pico_bus_init());

    v2_record_t loaded;
    const v2_storage_load_t load = v2_storage_load(&loaded);
    const bool has_record = load == V2_STORAGE_LOADED || load == V2_STORAGE_RECOVERED;
    const bool storage_error = load != V2_STORAGE_EMPTY && load != V2_STORAGE_LOADED;
    boot_diagnostic = startup_diagnostic(load);
    const v2_ops_t ops = {
        .apply = apply_outputs,
        .commit = commit_record,
        .now_us = time_us_32,
        .mark_stop = v2_storage_mark_stop,
        .start_attempts = start_attempts,
        .nonce = connection_nonce,
        .send = queue_frame,
    };
    controller_v2_init(&controller, &ops, stable_device_id(), hwcc_v2_release_profile.outputs_confirmed != 0,
                       has_record ? &loaded : NULL, storage_error);
    watchdog_enable(WATCHDOG_MS, false);
}

void loop(void)
{
    static uint32_t binding_revision;
    static bool binding_loaded;
    static unsigned background_task;

    const uint32_t now_ms = (uint32_t)to_ms_since_boot(get_absolute_time());
    const uint32_t revision = controller.record.config.revision;
    if (!binding_loaded || binding_revision != revision) {
        ds18b20_bind(&probes, controller.record.config.probe_rom);
        binding_revision = revision;
        binding_loaded = true;
    }
    hw_sensors_ocp_sample(now_ms, NULL);
    hw_sensors_v2_snapshot(now_ms, &controller.record.config,
                           controller_v2_tuning(&controller)->flow_stop_ms, &inputs);
    for (unsigned role = 0; role < DS18B20_ROLES; ++role) {
        const ds18b20_reading_t sample = ds18b20_reading(&probes, role, now_ms);
        inputs.temperature[role] = (v2_temp_t){sample.centi_c, (uint8_t)sample.quality, sample.age_ms, sample.seq};
        if (role < V2_CALIBRATION_PROBE_COUNT) {
            inputs.temperature_batch[role] = sample.batch;
        }
    }
    inputs.probe_count = probes.probes_count;
    memcpy(inputs.probes, probes.probes, sizeof(inputs.probes));
    for (unsigned i = 0; i < inputs.probe_count; ++i) {
        const ds18b20_reading_t sample = ds18b20_reading(&probes, probes.probe_slot[i], now_ms);
        inputs.probe_centi_c[i] = sample.quality == DS18B20_VALID ? sample.centi_c : INT16_MIN;
    }

#if HWCC_VBUS_SENSE
    inputs.vbus_available = true;
    inputs.vbus_high = gpio_get(PIN_RP_VBUS_SENSE);
#endif
    update_link();
    send_cdc_chunk();
    controller_v2_step(&controller, now_ms, &inputs);
    if (controller.bootsel_pending) {
        const uint32_t elapsed = now_ms - controller.bootsel_since_ms;
        if ((elapsed >= 150u && !controller.reply_pending && tx.size == 0) || elapsed >= 1000u) {
            reset_usb_boot(0, 0);
        }
        watchdog_update();
        return;
    }
    receive_cdc_chunk();
    if (controller.bootsel_pending) {
        watchdog_update();
        return;
    }
    const hwcc_usb_recovery_action_t recovery = hwcc_usb_service_recovery(now_ms,
        controller.grant_id == 0 && controller.status.mode != V2_HOST_AUTO &&
        controller.status.mode != V2_HOST_MANUAL, tx_blocked);
    if (recovery == HWCC_USB_DETACH) {
        update_link();
        usb_attempt = hwcc_usb_attempts();
        snprintf(usb_diagnostic, sizeof(usb_diagnostic), "usb stalled attempt=%u", (unsigned)usb_attempt);
    } else if (recovery == HWCC_USB_RESTORED || recovery == HWCC_USB_EXHAUSTED) {
        snprintf(usb_diagnostic, sizeof(usb_diagnostic), "usb %s attempts=%u",
            recovery == HWCC_USB_RESTORED ? "tx restored" : "recovery exhausted", (unsigned)usb_attempt);
    }
#if HWCC_V2_ENABLE_EC11
    panel_v2_poll_input(&controller, now_ms);
#endif

    if (boot_diagnostic[0] && controller.session_id && controller.session_id != diagnostic_session &&
        controller_v2_diagnostic(&controller, boot_diagnostic)) {
        diagnostic_session = controller.session_id;
    }
    if (usb_diagnostic[0] && controller_v2_diagnostic(&controller, usb_diagnostic)) usb_diagnostic[0] = '\0';

    /* Keep one potentially slow peripheral operation between protection samples. */
    switch (background_task) {
    case BACKGROUND_SENSORS: hw_sensors_poll(now_ms); break;
    case BACKGROUND_PROBES: ds18b20_poll(&probes, now_ms); break;
#if HWCC_V2_ENABLE_LCD
    case BACKGROUND_DISPLAY: panel_v2_poll_display(&controller, now_ms); break;
#endif
    }
    background_task = (background_task + 1u) % BACKGROUND_TASK_COUNT;
    watchdog_update();
}
