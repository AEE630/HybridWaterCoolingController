#ifndef HWCC_USB_RECOVERY_RP2040_H
#define HWCC_USB_RECOVERY_RP2040_H

#include "usb_recovery.h"

bool hwcc_usb_io_ready(void);
void hwcc_usb_rx_progress(uint32_t count);
hwcc_usb_recovery_action_t hwcc_usb_service_recovery(uint32_t now_ms, bool independent, bool blocked);
uint8_t hwcc_usb_attempts(void);
bool hwcc_usb_received_while_blocked(void);

#endif
