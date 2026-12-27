#include "usb_cdc_codec.h"

#include <stdbool.h>
#include <stdio.h>
#include <string.h>
#include <unity.h>

static const char FIXTURE_PATH[] = "../../tests/fixtures/usb-cdc/frames.txt";
static const uint8_t PAYLOAD[] = { 0x7E, 0x7D, 0xA5 };
static const usb_cdc_frame_t FRAME = {
    .major = USB_CDC_MAJOR_VERSION,
    .minor = USB_CDC_MINOR_VERSION,
    .kind = 0x05,
    .session_id = UINT64_C(0x0123456789ABCDEF),
    .seq = 0x11223344,
    .payload_len = sizeof(PAYLOAD),
    .payload = PAYLOAD,
};

void setUp(void) {}

void tearDown(void) {}

static void expect_bytes(usb_cdc_decoder_t *decoder, const uint8_t *bytes, size_t len,
                         usb_cdc_rx_result_t last_result, usb_cdc_frame_t *frame)
{
    for (size_t i = 0; i < len; ++i) {
        const usb_cdc_rx_result_t expected = i + 1 == len ? last_result : USB_CDC_RX_NONE;
        TEST_ASSERT_EQUAL_INT(expected, usb_cdc_decoder_push(decoder, bytes[i], frame));
    }
}

static unsigned hex_digit(char digit)
{
    if ('0' <= digit && digit <= '9') {
        return digit - '0';
    }
    if ('A' <= digit && digit <= 'F') {
        return digit - 'A' + 10u;
    }
    if ('a' <= digit && digit <= 'f') {
        return digit - 'a' + 10u;
    }
    TEST_FAIL_MESSAGE("Invalid hex digit in shared USB CDC vector");
    return 0;
}

static size_t parse_hex(const char *hex, uint8_t *bytes, size_t capacity)
{
    const size_t len = strlen(hex);
    TEST_ASSERT_TRUE(len % 2 == 0);
    TEST_ASSERT_TRUE(len / 2 <= capacity);
    for (size_t i = 0; i < len / 2; ++i) {
        bytes[i] = (uint8_t)((hex_digit(hex[2 * i]) << 4) | hex_digit(hex[2 * i + 1]));
    }
    return len / 2;
}

static uint64_t expected_le(const uint8_t *bytes, size_t len)
{
    uint64_t value = 0;
    for (size_t i = 0; i < len; ++i) {
        value |= (uint64_t)bytes[i] << (8 * i);
    }
    return value;
}

static void check_v2_vector(const uint8_t *wire, size_t wire_len, const char *body_hex)
{
    uint8_t body[USB_CDC_MAX_BODY_SIZE];
    const size_t body_len = parse_hex(body_hex, body, sizeof(body));
    TEST_ASSERT_TRUE(body_len >= USB_CDC_MIN_BODY_SIZE);
    const size_t payload_len = body_len - USB_CDC_MIN_BODY_SIZE;
    TEST_ASSERT_NULL(memchr(wire, 0xA5, wire_len));

    usb_cdc_decoder_t decoder = {0};
    usb_cdc_frame_t frame;
    const bool supported = body[4] == USB_CDC_MAJOR_VERSION && body[5] == USB_CDC_MINOR_VERSION;
    expect_bytes(&decoder, wire, wire_len,
                 supported ? USB_CDC_RX_FRAME : USB_CDC_RX_UNSUPPORTED_VERSION, &frame);
    TEST_ASSERT_EQUAL_HEX8(body[4], frame.major);
    TEST_ASSERT_EQUAL_HEX8(body[5], frame.minor);
    TEST_ASSERT_EQUAL_HEX8(body[6], frame.kind);
    TEST_ASSERT_EQUAL_UINT(payload_len, frame.payload_len);
    TEST_ASSERT_EQUAL_HEX64(expected_le(body + 9, 8), frame.session_id);
    TEST_ASSERT_EQUAL_HEX32(expected_le(body + 17, 4), frame.seq);
    if (payload_len != 0) {
        TEST_ASSERT_EQUAL_HEX8_ARRAY(body + 21, frame.payload, payload_len);
    }

    uint8_t encoded[USB_CDC_MAX_WIRE_SIZE];
    const size_t encoded_len = usb_cdc_frame_encode(&frame, encoded, sizeof(encoded));
    if (supported) {
        TEST_ASSERT_EQUAL_UINT(wire_len, encoded_len);
        TEST_ASSERT_EQUAL_HEX8_ARRAY(wire, encoded, encoded_len);
    } else {
        TEST_ASSERT_EQUAL_UINT(0, encoded_len);
    }
}

static void check_legacy_rejection(const uint8_t *wire, size_t wire_len)
{
    uint8_t encoded[USB_CDC_MAX_WIRE_SIZE];
    const size_t encoded_len = usb_cdc_frame_encode(&FRAME, encoded, sizeof(encoded));
    TEST_ASSERT_NOT_EQUAL(0, encoded_len);
    usb_cdc_decoder_t decoder = {0};
    usb_cdc_frame_t frame;
    expect_bytes(&decoder, encoded, encoded_len, USB_CDC_RX_FRAME, &frame);
    for (size_t i = 0; i < wire_len; ++i) {
        const usb_cdc_rx_result_t result = usb_cdc_decoder_push(&decoder, wire[i], &frame);
        TEST_ASSERT_TRUE(result == USB_CDC_RX_NONE || result == USB_CDC_RX_REJECTED);
    }
    expect_bytes(&decoder, encoded, encoded_len, USB_CDC_RX_FRAME, &frame);
}

static void test_shared_vectors(void)
{
    FILE *fixture = fopen(FIXTURE_PATH, "r");
    TEST_ASSERT_NOT_NULL_MESSAGE(fixture, FIXTURE_PATH);

    // Room for both maximum-length hex fields and the columns that label them.
    char line[2 * (USB_CDC_MAX_WIRE_SIZE + USB_CDC_MAX_BODY_SIZE) + 64];
    unsigned v2_count = 0;
    unsigned legacy_count = 0;
    while (fgets(line, sizeof(line), fixture) != NULL) {
        const char *generation = strtok(line, " \t\r\n");
        if (generation == NULL || generation[0] == '#') {
            continue;
        }
        const char *name = strtok(NULL, " \t\r\n");
        const char *wire_hex = strtok(NULL, " \t\r\n");
        const char *body_hex = strtok(NULL, " \t\r\n");
        TEST_ASSERT_NOT_NULL(name);
        TEST_ASSERT_NOT_NULL(wire_hex);
        TEST_ASSERT_NOT_NULL(body_hex);
        TEST_ASSERT_NULL(strtok(NULL, " \t\r\n"));

        uint8_t wire[USB_CDC_MAX_WIRE_SIZE];
        const size_t wire_len = parse_hex(wire_hex, wire, sizeof(wire));
        if (strcmp(generation, "v2") == 0) {
            check_v2_vector(wire, wire_len, body_hex);
            ++v2_count;
        } else {
            TEST_ASSERT_EQUAL_STRING("legacy", generation);
            TEST_ASSERT_EQUAL_STRING("-", body_hex);
            check_legacy_rejection(wire, wire_len);
            ++legacy_count;
        }
    }
    const int read_error = ferror(fixture);
    fclose(fixture);
    TEST_ASSERT_EQUAL_INT(0, read_error);
    TEST_ASSERT_TRUE(v2_count >= 4);
    TEST_ASSERT_TRUE(legacy_count >= 2);
}

static void test_crc_reference(void)
{
    const uint8_t reference[] = "123456789";
    TEST_ASSERT_EQUAL_HEX32(0xCBF43926, usb_cdc_crc32(reference, sizeof(reference) - 1));
}

static void test_split_frames_and_reset(void)
{
    uint8_t wire[USB_CDC_MAX_WIRE_SIZE];
    const size_t len = usb_cdc_frame_encode(&FRAME, wire, sizeof(wire));
    TEST_ASSERT_TRUE(len > 8);
    usb_cdc_decoder_t decoder = {0};
    usb_cdc_frame_t frame;

    expect_bytes(&decoder, wire, 8, USB_CDC_RX_NONE, &frame);
    expect_bytes(&decoder, wire + 8, len - 8, USB_CDC_RX_FRAME, &frame);
    expect_bytes(&decoder, wire, len, USB_CDC_RX_FRAME, &frame);
    expect_bytes(&decoder, wire + 1, len - 1, USB_CDC_RX_FRAME, &frame);

    expect_bytes(&decoder, wire, 8, USB_CDC_RX_NONE, &frame);
    usb_cdc_decoder_reset(&decoder);
    expect_bytes(&decoder, wire + 8, len - 8, USB_CDC_RX_NONE, &frame);
    expect_bytes(&decoder, wire, len, USB_CDC_RX_FRAME, &frame);
}

static void test_rejection_and_resynchronization(void)
{
    const uint8_t bad_escape[] = { 0x7E, 0x48, 0x7D, 0x00 };
    const uint8_t cut_escape[] = { 0x7E, 0x48, 0x7D, 0x7E };
    const uint8_t bare_legacy_marker[] = { 0x7E, 0x48, 0xA5 };
    uint8_t wire[USB_CDC_MAX_WIRE_SIZE];
    const size_t len = usb_cdc_frame_encode(&FRAME, wire, sizeof(wire));
    TEST_ASSERT_TRUE(len > 8);
    usb_cdc_decoder_t decoder = {0};
    usb_cdc_frame_t frame;

    expect_bytes(&decoder, bad_escape, sizeof(bad_escape), USB_CDC_RX_REJECTED, &frame);
    expect_bytes(&decoder, cut_escape, sizeof(cut_escape), USB_CDC_RX_REJECTED, &frame);
    expect_bytes(&decoder, bare_legacy_marker, sizeof(bare_legacy_marker), USB_CDC_RX_REJECTED, &frame);

    wire[7] ^= 1; // Change kind, preserving the header length and valid escaping.
    expect_bytes(&decoder, wire, len, USB_CDC_RX_REJECTED, &frame);
    wire[7] ^= 1;

    wire[1] = 'X';
    expect_bytes(&decoder, wire, len, USB_CDC_RX_REJECTED, &frame);
    wire[1] = 'H';

    wire[8] = (uint8_t)(sizeof(PAYLOAD) + 1);
    expect_bytes(&decoder, wire, len, USB_CDC_RX_REJECTED, &frame);
    wire[8] = 1;
    wire[9] = 1;
    expect_bytes(&decoder, wire, len, USB_CDC_RX_REJECTED, &frame);
    wire[8] = sizeof(PAYLOAD);
    wire[9] = 0;

    expect_bytes(&decoder, wire, 8, USB_CDC_RX_NONE, &frame);
    TEST_ASSERT_EQUAL_INT(USB_CDC_RX_REJECTED, usb_cdc_decoder_push(&decoder, 0x7E, &frame));
    expect_bytes(&decoder, wire + 1, len - 1, USB_CDC_RX_FRAME, &frame);

    uint8_t oversized[USB_CDC_MAX_BODY_SIZE + 2];
    memset(oversized, 0x01, sizeof(oversized));
    oversized[0] = 0x7E;
    expect_bytes(&decoder, oversized, sizeof(oversized), USB_CDC_RX_REJECTED, &frame);
    expect_bytes(&decoder, wire, len, USB_CDC_RX_FRAME, &frame);
}

static void test_max_payload_and_encode_capacity(void)
{
    uint8_t payload[USB_CDC_MAX_PAYLOAD_SIZE];
    memset(payload, 0xA5, sizeof(payload));
    usb_cdc_frame_t input = FRAME;
    input.payload = payload;
    input.payload_len = sizeof(payload);
    uint8_t wire[USB_CDC_MAX_WIRE_SIZE];
    const size_t len = usb_cdc_frame_encode(&input, wire, sizeof(wire));
    TEST_ASSERT_TRUE(len > 2 * sizeof(payload));
    TEST_ASSERT_NULL(memchr(wire, 0xA5, len));

    usb_cdc_decoder_t decoder = {0};
    usb_cdc_frame_t output;
    expect_bytes(&decoder, wire, len, USB_CDC_RX_FRAME, &output);
    TEST_ASSERT_EQUAL_UINT(sizeof(payload), output.payload_len);
    TEST_ASSERT_EQUAL_HEX8_ARRAY(payload, output.payload, sizeof(payload));

    TEST_ASSERT_EQUAL_UINT(len, usb_cdc_frame_encode(&input, wire, len));
    memset(wire, 0xCC, sizeof(wire));
    TEST_ASSERT_EQUAL_UINT(0, usb_cdc_frame_encode(&input, wire, len - 1));
    input.payload_len += 1;
    TEST_ASSERT_EQUAL_UINT(0, usb_cdc_frame_encode(&input, wire, sizeof(wire)));
    TEST_ASSERT_EACH_EQUAL_HEX8(0xCC, wire, sizeof(wire));
}

int main(void)
{
    UNITY_BEGIN();
    RUN_TEST(test_shared_vectors);
    RUN_TEST(test_crc_reference);
    RUN_TEST(test_split_frames_and_reset);
    RUN_TEST(test_rejection_and_resynchronization);
    RUN_TEST(test_max_payload_and_encode_capacity);
    return UNITY_END();
}
