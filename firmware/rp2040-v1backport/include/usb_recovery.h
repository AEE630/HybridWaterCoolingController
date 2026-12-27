#ifndef HWCC_USB_RECOVERY_H
#define HWCC_USB_RECOVERY_H

#include <stdbool.h>
#include <stdint.h>

typedef enum {
    HWCC_USB_NO_ACTION,
    HWCC_USB_DETACH,
    HWCC_USB_ATTACH,
    HWCC_USB_RESTORED,
    HWCC_USB_EXHAUSTED,
} hwcc_usb_recovery_action_t;

typedef struct {
    uint32_t blocked_at;
    uint32_t attempted_at;
    uint8_t attempts;
    bool tracking;
    bool received_while_blocked;
    bool detached;
    bool cooldown;
    bool reported_exhausted;
} hwcc_usb_recovery_t;

hwcc_usb_recovery_action_t hwcc_usb_recovery_step(hwcc_usb_recovery_t *state,
    uint32_t now_ms, bool independent, bool connected, bool tx_blocked, bool rx_progress, bool tx_complete);

#endif
