#include "usb_recovery.h"

#include <assert.h>
#include <stddef.h>

int main(void)
{
    // Host REOPEN_SESSION offsets from the 2026-12-10 trace. Assume the
    // controller receives every retry while its CDC IN FIFO stays full.
    const uint32_t retries[] = {
        0, 1046, 2047, 3096, 4152, 5149, 6150, 7150, 8197, 9199, 10245, 11246, 12300
    };
    hwcc_usb_recovery_t state = {0};
    size_t next = 0;
    const size_t count = sizeof(retries) / sizeof(retries[0]);
    for (uint32_t ms = 0; ms <= retries[count - 1]; ++ms) {
        const bool received = ms == retries[next];
        if (received) ++next;
        hwcc_usb_recovery_action_t expected = HWCC_USB_NO_ACTION;
        if (ms == 5000) expected = HWCC_USB_DETACH;
        if (ms == 5250) expected = HWCC_USB_ATTACH;
        assert(hwcc_usb_recovery_step(&state, ms, true, !state.detached, true,
                                      received, false) == expected);
        if (expected == HWCC_USB_DETACH) assert(state.received_while_blocked);
    }
    assert(hwcc_usb_recovery_step(&state, 15000, true, true, true, false, false) == HWCC_USB_DETACH);
    assert(hwcc_usb_recovery_step(&state, 15250, true, false, false, false, false) == HWCC_USB_ATTACH);
    assert(hwcc_usb_recovery_step(&state, 15251, true, true, false, false, true) == HWCC_USB_RESTORED);
    assert(state.attempts == 0);

    // A brief success resets the attempt count, but not the detach interval.
    hwcc_usb_recovery_t restall = state;
    assert(hwcc_usb_recovery_step(&restall, 15300, true, true, true, false, false) == HWCC_USB_NO_ACTION);
    assert(hwcc_usb_recovery_step(&restall, 20300, true, true, true, false, false) == HWCC_USB_NO_ACTION);
    assert(hwcc_usb_recovery_step(&restall, 24999, true, true, true, false, false) == HWCC_USB_NO_ACTION);
    assert(hwcc_usb_recovery_step(&restall, 25000, true, true, true, false, false) == HWCC_USB_DETACH);
    assert(restall.attempts == 1);

    for (uint32_t ms = 16000; ms < 50000; ++ms) {
        const bool independent = ms >= 24000;
        const bool connected = ms < 24000 || ms >= 32000;
        const bool blocked = ms < 40000;
        const bool completed = ms >= 32000 && ms % 1000 == 0;
        assert(hwcc_usb_recovery_step(&state, ms, independent, connected, blocked,
                                      false, completed) == HWCC_USB_NO_ACTION);
    }
    // Complete silence must still trigger recovery, with bounded attempts.
    for (uint32_t ms = 50000; ms <= 90000; ++ms) {
        hwcc_usb_recovery_action_t expected = HWCC_USB_NO_ACTION;
        if (ms == 55000 || ms == 65000 || ms == 75000) expected = HWCC_USB_DETACH;
        if (ms == 55250 || ms == 65250 || ms == 75250) expected = HWCC_USB_ATTACH;
        if (ms == 85000) expected = HWCC_USB_EXHAUSTED;
        assert(hwcc_usb_recovery_step(&state, ms, true, !state.detached, true,
                                      false, false) == expected);
        assert(!state.received_while_blocked);
    }
    assert(state.attempts == 3);
    return 0;
}
