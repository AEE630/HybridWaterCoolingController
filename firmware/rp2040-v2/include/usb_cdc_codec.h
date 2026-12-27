#ifndef USB_CDC_CODEC_H
#define USB_CDC_CODEC_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define USB_CDC_MAJOR_VERSION 2u
#define USB_CDC_MINOR_VERSION 0u
#define USB_CDC_MAX_PAYLOAD_SIZE 256u
#define USB_CDC_MIN_BODY_SIZE 25u
#define USB_CDC_MAX_BODY_SIZE (USB_CDC_MIN_BODY_SIZE + USB_CDC_MAX_PAYLOAD_SIZE)
#define USB_CDC_MAX_WIRE_SIZE (2u * USB_CDC_MAX_BODY_SIZE + 2u)

typedef struct {
    uint8_t major;
    uint8_t minor;
    uint8_t kind;
    uint64_t session_id;
    uint32_t seq;
    uint16_t payload_len;
    const uint8_t *payload;
} usb_cdc_frame_t;

typedef enum {
    USB_CDC_RX_NONE,
    USB_CDC_RX_FRAME,
    USB_CDC_RX_UNSUPPORTED_VERSION,
    USB_CDC_RX_REJECTED,
} usb_cdc_rx_result_t;

typedef enum {
    USB_CDC_RX_WAITING_FOR_FLAG,
    USB_CDC_RX_COLLECTING,
    USB_CDC_RX_ESCAPED,
    USB_CDC_RX_DISCARDING,
} usb_cdc_rx_state_t;

typedef struct {
    uint8_t body[USB_CDC_MAX_BODY_SIZE];
    size_t body_len;
    usb_cdc_rx_state_t state;
} usb_cdc_decoder_t;

/* CRC-32/ISO-HDLC over an unescaped byte sequence. */
uint32_t usb_cdc_crc32(const uint8_t *data, size_t len);

/* Encodes a v2.0 envelope. On failure returns 0 and leaves wire untouched.
 * Payload, kind and session semantics are validated by the message layer. */
size_t usb_cdc_frame_encode(const usb_cdc_frame_t *frame, uint8_t *wire, size_t wire_capacity);

/* Start a fresh stream, including after reconnect. Zero initialization also works. */
void usb_cdc_decoder_reset(usb_cdc_decoder_t *decoder);

/* A valid envelope fills frame on FRAME or UNSUPPORTED_VERSION. Its payload borrows
 * decoder storage and is valid until the next push or reset. Handle unsupported
 * versions as device identification only. Validate message semantics before use. */
usb_cdc_rx_result_t usb_cdc_decoder_push(usb_cdc_decoder_t *decoder, uint8_t byte,
                                        usb_cdc_frame_t *frame);

#ifdef __cplusplus
}
#endif

#endif /* USB_CDC_CODEC_H */
