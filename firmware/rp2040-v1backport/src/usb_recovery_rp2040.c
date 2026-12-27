#include "usb_recovery_rp2040.h"

#include <hardware/sync.h>
#include <tusb.h>

#ifndef HWCC_USB_RECOVERY_ENABLED
#define HWCC_USB_RECOVERY_ENABLED 0
#endif

static hwcc_usb_recovery_t recovery;
static volatile uint32_t completed;
static uint32_t seen_completed;
static bool received_bytes;
static bool initialization_failed;

void tud_cdc_tx_complete_cb(uint8_t interface)
{
    if (interface == 0) ++completed;
}

bool hwcc_usb_io_ready(void)
{
    return !recovery.detached && !initialization_failed;
}

void hwcc_usb_rx_progress(uint32_t count)
{
    received_bytes |= count != 0;
}

uint8_t hwcc_usb_attempts(void)
{
    return recovery.attempts;
}

bool hwcc_usb_received_while_blocked(void)
{
    return recovery.received_while_blocked;
}

hwcc_usb_recovery_action_t hwcc_usb_service_recovery(uint32_t now_ms, bool independent, bool blocked)
{
    if (!HWCC_USB_RECOVERY_ENABLED || initialization_failed) return HWCC_USB_NO_ACTION;

    const uint32_t interrupts = save_and_disable_interrupts();
    const bool connected = !recovery.detached && tud_cdc_connected();
    const uint32_t tx_completed = completed;
    restore_interrupts(interrupts);
    const hwcc_usb_recovery_action_t action = hwcc_usb_recovery_step(&recovery, now_ms,
        independent, connected, blocked, received_bytes, tx_completed != seen_completed);
    seen_completed = tx_completed;
    received_bytes = false;
    if (action == HWCC_USB_DETACH || action == HWCC_USB_ATTACH) {
        // The Arduino-Pico USB task runs from a user IRQ. Only the stack
        // initialization is masked. The detached wait leaves the main loop live.
        const uint32_t usb_interrupts = save_and_disable_interrupts();
        if (action == HWCC_USB_DETACH) {
            initialization_failed = !tud_deinit(0);
        } else {
            const tusb_rhport_init_t init = { .role = TUSB_ROLE_DEVICE, .speed = TUSB_SPEED_FULL };
            initialization_failed = !tud_rhport_init(0, &init);
        }
        restore_interrupts(usb_interrupts);
        if (initialization_failed) return HWCC_USB_EXHAUSTED;
    }
    return action;
}
