#include "usb_recovery.h"

// Candidate timings until checked against sleep, hub and disconnect traces.
enum { STALL_MS = 5000u, DETACHED_MS = 250u, RETRY_MS = 10000u, MAX_ATTEMPTS = 3u };

hwcc_usb_recovery_action_t hwcc_usb_recovery_step(hwcc_usb_recovery_t *state,
    uint32_t now_ms, bool independent, bool connected, bool tx_blocked, bool rx_progress, bool tx_complete)
{
    // A completed transfer ends a fault, but consecutive resets still need spacing.
    if (state->cooldown && now_ms - state->attempted_at >= RETRY_MS) {
        state->cooldown = false;
    }
    if (state->detached) {
        if (now_ms - state->attempted_at < DETACHED_MS) return HWCC_USB_NO_ACTION;
        state->detached = false;
        return HWCC_USB_ATTACH;
    }
    if (connected && tx_complete && state->attempts != 0) {
        state->attempts = 0;
        state->tracking = false;
        state->reported_exhausted = false;
        return HWCC_USB_RESTORED;
    }
    if (!independent || !connected || !tx_blocked || tx_complete) {
        state->tracking = false;
        return HWCC_USB_NO_ACTION;
    }
    // REOPEN_SESSION retries can still arrive over OUT while IN is stuck.
    // Keep that evidence without restarting the transmit stall timer.
    if (!state->tracking) {
        state->blocked_at = now_ms;
        state->received_while_blocked = rx_progress;
        state->tracking = true;
        return HWCC_USB_NO_ACTION;
    }
    state->received_while_blocked |= rx_progress;
    if (now_ms - state->blocked_at < STALL_MS || state->cooldown) {
        return HWCC_USB_NO_ACTION;
    }
    if (state->attempts >= MAX_ATTEMPTS) {
        if (state->reported_exhausted) return HWCC_USB_NO_ACTION;
        state->reported_exhausted = true;
        return HWCC_USB_EXHAUSTED;
    }
    ++state->attempts;
    state->attempted_at = now_ms;
    state->cooldown = true;
    state->tracking = false;
    state->detached = true;
    return HWCC_USB_DETACH;
}
