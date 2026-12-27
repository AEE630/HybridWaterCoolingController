#include "usb_cdc_codec.h"

#include <stdbool.h>
#include <string.h>

enum {
    FLAG = 0x7E,
    ESCAPE = 0x7D,
    LEGACY_MARKER = 0xA5,
    ESCAPE_MASK = 0x20,
    MAJOR_OFFSET = 4,
    MINOR_OFFSET = 5,
    KIND_OFFSET = 6,
    LENGTH_OFFSET = 7,
    SESSION_OFFSET = 9,
    SEQ_OFFSET = 17,
    PAYLOAD_OFFSET = 21,
    CRC_SIZE = 4,
};

static const uint8_t MAGIC[] = { 'H', 'W', 'C', 'C' };

_Static_assert(PAYLOAD_OFFSET + CRC_SIZE == USB_CDC_MIN_BODY_SIZE, "USB CDC envelope size");

static bool reserved_byte(uint8_t byte)
{
    return byte == FLAG || byte == ESCAPE || byte == LEGACY_MARKER;
}

static bool supported_version(uint8_t major, uint8_t minor)
{
    return major == USB_CDC_MAJOR_VERSION && minor == USB_CDC_MINOR_VERSION;
}

static uint64_t read_le(const uint8_t *bytes, size_t size)
{
    uint64_t value = 0;
    while (size != 0) {
        value = (value << 8) | bytes[--size];
    }
    return value;
}

static void write_le(uint8_t *bytes, size_t size, uint64_t value)
{
    for (size_t i = 0; i < size; ++i) {
        bytes[i] = (uint8_t)value;
        value >>= 8;
    }
}

uint32_t usb_cdc_crc32(const uint8_t *data, size_t len)
{
    uint32_t crc = UINT32_MAX;
    for (size_t i = 0; i < len; ++i) {
        crc ^= data[i];
        for (unsigned bit = 0; bit < 8; ++bit) {
            crc = (crc >> 1) ^ ((crc & 1u) ? UINT32_C(0xEDB88320) : 0u);
        }
    }
    return crc ^ UINT32_MAX;
}

size_t usb_cdc_frame_encode(const usb_cdc_frame_t *frame, uint8_t *wire, size_t wire_capacity)
{
    if (!supported_version(frame->major, frame->minor) ||
        frame->payload_len > USB_CDC_MAX_PAYLOAD_SIZE ||
        (frame->payload_len != 0 && frame->payload == NULL)) {
        return 0;
    }

    uint8_t body[USB_CDC_MAX_BODY_SIZE];
    memcpy(body, MAGIC, sizeof(MAGIC));
    body[MAJOR_OFFSET] = frame->major;
    body[MINOR_OFFSET] = frame->minor;
    body[KIND_OFFSET] = frame->kind;
    write_le(body + LENGTH_OFFSET, sizeof(frame->payload_len), frame->payload_len);
    write_le(body + SESSION_OFFSET, sizeof(frame->session_id), frame->session_id);
    write_le(body + SEQ_OFFSET, sizeof(frame->seq), frame->seq);
    if (frame->payload_len != 0) {
        memcpy(body + PAYLOAD_OFFSET, frame->payload, frame->payload_len);
    }
    const size_t crc_offset = PAYLOAD_OFFSET + frame->payload_len;
    write_le(body + crc_offset, CRC_SIZE, usb_cdc_crc32(body, crc_offset));

    const size_t body_len = crc_offset + CRC_SIZE;
    size_t wire_len = body_len + 2u;
    for (size_t i = 0; i < body_len; ++i) {
        wire_len += reserved_byte(body[i]);
    }
    if (wire_len > wire_capacity) {
        return 0;
    }

    size_t pos = 0;
    wire[pos++] = FLAG;
    for (size_t i = 0; i < body_len; ++i) {
        uint8_t byte = body[i];
        if (reserved_byte(byte)) {
            wire[pos++] = ESCAPE;
            byte ^= ESCAPE_MASK;
        }
        wire[pos++] = byte;
    }
    wire[pos++] = FLAG;
    return pos;
}

static usb_cdc_rx_result_t decode_body(const uint8_t *body, size_t len, usb_cdc_frame_t *frame)
{
    if (len < USB_CDC_MIN_BODY_SIZE || memcmp(body, MAGIC, sizeof(MAGIC)) != 0) {
        return USB_CDC_RX_REJECTED;
    }

    const uint16_t payload_len = (uint16_t)read_le(body + LENGTH_OFFSET, sizeof(payload_len));
    if (payload_len > USB_CDC_MAX_PAYLOAD_SIZE || len != USB_CDC_MIN_BODY_SIZE + payload_len) {
        return USB_CDC_RX_REJECTED;
    }

    const size_t crc_offset = len - CRC_SIZE;
    if (usb_cdc_crc32(body, crc_offset) != read_le(body + crc_offset, CRC_SIZE)) {
        return USB_CDC_RX_REJECTED;
    }

    *frame = (usb_cdc_frame_t){
        .major = body[MAJOR_OFFSET],
        .minor = body[MINOR_OFFSET],
        .kind = body[KIND_OFFSET],
        .session_id = read_le(body + SESSION_OFFSET, sizeof(frame->session_id)),
        .seq = (uint32_t)read_le(body + SEQ_OFFSET, sizeof(frame->seq)),
        .payload_len = payload_len,
        .payload = body + PAYLOAD_OFFSET,
    };
    return supported_version(frame->major, frame->minor) ? USB_CDC_RX_FRAME
                                                         : USB_CDC_RX_UNSUPPORTED_VERSION;
}

void usb_cdc_decoder_reset(usb_cdc_decoder_t *decoder)
{
    decoder->state = USB_CDC_RX_WAITING_FOR_FLAG;
    decoder->body_len = 0;
}

usb_cdc_rx_result_t usb_cdc_decoder_push(usb_cdc_decoder_t *decoder, uint8_t byte,
                                        usb_cdc_frame_t *frame)
{
    const usb_cdc_rx_state_t previous = decoder->state;
    if (byte == FLAG) {
        const size_t len = decoder->body_len;
        decoder->state = USB_CDC_RX_COLLECTING;
        decoder->body_len = 0;
        if (previous == USB_CDC_RX_ESCAPED) {
            return USB_CDC_RX_REJECTED;
        }
        if (previous == USB_CDC_RX_COLLECTING && len != 0) {
            return decode_body(decoder->body, len, frame);
        }
        return USB_CDC_RX_NONE;
    }

    if (previous == USB_CDC_RX_WAITING_FOR_FLAG || previous == USB_CDC_RX_DISCARDING) {
        return USB_CDC_RX_NONE;
    }

    if (previous == USB_CDC_RX_ESCAPED) {
        byte ^= ESCAPE_MASK;
        if (!reserved_byte(byte)) {
            decoder->state = USB_CDC_RX_DISCARDING;
            return USB_CDC_RX_REJECTED;
        }
        decoder->state = USB_CDC_RX_COLLECTING;
    } else if (byte == ESCAPE) {
        decoder->state = USB_CDC_RX_ESCAPED;
        return USB_CDC_RX_NONE;
    } else if (byte == LEGACY_MARKER) {
        decoder->state = USB_CDC_RX_DISCARDING;
        return USB_CDC_RX_REJECTED;
    }

    if (decoder->body_len == USB_CDC_MAX_BODY_SIZE) {
        decoder->state = USB_CDC_RX_DISCARDING;
        return USB_CDC_RX_REJECTED;
    }
    decoder->body[decoder->body_len++] = byte;
    return USB_CDC_RX_NONE;
}
