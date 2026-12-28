#include "controller_v2.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static controller_v2_t controller;
static usb_cdc_decoder_t decoder;
static v2_record_t stored = {
    .config = { .revision = 1, .flow_target_ml_min = 1500, .flow_k_ppl = 450,
                .ambient_preferred = V2_AMBIENT_AHT21 },
};
static uint64_t nonce_value = 800;
static uint64_t last_telemetry_session;
static uint32_t last_telemetry_seq;
static uint32_t serial_tick;
static uint32_t clock_ms;
static int32_t current_ma = 600;
static bool vbus = true;
static int bath_reference = -1;
static v2_output_t output;

static void apply(void *context, const v2_output_t *target)
{
    (void)context;
    output = *target;
}

static bool store(void *context, const v2_record_t *record)
{
    (void)context;
    stored = *record;
    return true;
}

static uint64_t nonce(void *context)
{
    (void)context;
    return ++nonce_value;
}

static bool send(void *context, const usb_cdc_frame_t *frame)
{
    (void)context;
    uint8_t wire[USB_CDC_MAX_WIRE_SIZE];
    const size_t size = usb_cdc_frame_encode(frame, wire, sizeof(wire));
    if (size == 0) {
        return false;
    }
    for (size_t i = 0; i < size; ++i) {
        printf("%02X", (unsigned)wire[i]);
    }
    putchar('\n');
    if (frame->kind == V2_TELEMETRY) {
        last_telemetry_session = frame->session_id;
        last_telemetry_seq = frame->seq;
    }
    return true;
}

static void reset(void)
{
    const v2_ops_t ops = { .apply = apply, .commit = store, .nonce = nonce, .send = send };
    controller_v2_init(&controller, &ops, UINT64_C(0xA57E7D0504030201), true, &stored, false);
    usb_cdc_decoder_reset(&decoder);
}

static void tick(uint32_t now_ms)
{
    clock_ms = now_ms;
    ++serial_tick;
    v2_inputs_t inputs = {
        .rpm = {2000, 2000, 1500}, .rpm_valid = 7, .rpm_window_ms = now_ms,
        .vbus_available = true, .vbus_high = vbus,
        .flow = { .ml_min = 1450, .quality = V2_VALID, .seq = serial_tick },
        .current = { .ma = current_ma, .raw_ma = current_ma, .quality = V2_VALID, .seq = serial_tick },
    };
    for (size_t i = 0; i < V2_TEMPERATURE_COUNT; ++i) {
        inputs.temperature[i] = (v2_temp_t){ .value = (int16_t)(3000 + 100 * i),
                                             .quality = V2_VALID, .seq = serial_tick };
    }
    if (bath_reference >= 0) {
        inputs.probe_count = 2;
        const uint8_t probes[2][8] = {{0x28, 1, 2, 3, 4, 5, 6, 0x9e}, {0x28, 2, 2, 3, 4, 5, 6, 0xc7}};
        memcpy(inputs.probes, probes, sizeof(probes));
        inputs.probe_centi_c[0] = (int16_t)bath_reference;
        inputs.probe_centi_c[1] = INT16_MIN;
        const int centered = bath_reference - 4000;
        const int curve = centered * centered / 32000;
        inputs.temperature[0].value = (int16_t)(bath_reference - 40 - curve);
        inputs.temperature[1].value = (int16_t)(bath_reference + 55 + curve / 2);
        inputs.temperature[2].value = (int16_t)bath_reference;
        for (unsigned i = 0; i < V2_CALIBRATION_PROBE_COUNT; ++i) {
            inputs.temperature_batch[i] = serial_tick;
        }
    }
    controller_v2_step(&controller, clock_ms, &inputs);
    if (last_telemetry_seq != 0) {
        controller_v2_telemetry_sent(&controller, last_telemetry_session, last_telemetry_seq);
        last_telemetry_seq = 0;
    }
}

static int hex_digit(char ch)
{
    if (ch >= '0' && ch <= '9') return ch - '0';
    if (ch >= 'A' && ch <= 'F') return ch - 'A' + 10;
    return -1;
}

static bool receive(char *hex)
{
    const size_t len = strcspn(hex, "\r\n");
    if (len % 2 || len > 2 * USB_CDC_MAX_WIRE_SIZE) return false;
    for (size_t i = 0; i < len; i += 2) {
        const int high = hex_digit(hex[i]);
        const int low = hex_digit(hex[i + 1]);
        if (high < 0 || low < 0) return false;
        usb_cdc_frame_t frame;
        if (usb_cdc_decoder_push(&decoder, (uint8_t)((high << 4) | low), &frame) == USB_CDC_RX_FRAME) {
            controller_v2_rx(&controller, &frame);
        }
    }
    return true;
}

int main(void)
{
    reset();
    /* Run the ordinary healthy cold-start sequence before time zero. */
    for (uint32_t i = 0; i <= 25; ++i) tick(UINT32_MAX - 5000u + 200u * i);
    char line[2 * USB_CDC_MAX_WIRE_SIZE + 16];
    while (fgets(line, sizeof(line), stdin)) {
        if (strncmp(line, "tick ", 5) == 0) {
            tick((uint32_t)strtoul(line + 5, NULL, 10));
        } else if (strncmp(line, "link ", 5) == 0) {
            controller_v2_link(&controller, line[5] == '1');
            usb_cdc_decoder_reset(&decoder);
        } else if (strncmp(line, "wire ", 5) == 0) {
            if (!receive(line + 5)) return 2;
        } else if (strncmp(line, "vbus ", 5) == 0) {
            vbus = line[5] == '1';
        } else if (strncmp(line, "current ", 8) == 0) {
            current_ma = (int32_t)strtol(line + 8, NULL, 10);
        } else if (strncmp(line, "bath ", 5) == 0) {
            bath_reference = (int)strtol(line + 5, NULL, 10);
            if (bath_reference < 0 || bath_reference > 8500) return 2;
        } else if (strncmp(line, "reset", 5) == 0) {
            reset();
        } else if (strncmp(line, "output", 6) == 0) {
            printf("%u/%u/%u/%u\n", output.duty[0], output.duty[1], output.duty[2], output.switches);
        } else {
            return 2;
        }
        puts(".");
        fflush(stdout);
    }
    return ferror(stdin) != 0;
}
