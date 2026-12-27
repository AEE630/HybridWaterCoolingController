/* TinyUSB updates its CDC connection state and line coding before these callbacks.
 * The v2 transport reads that state directly. Override Arduino-Pico's weak callbacks
 * so neither CDC notification can reset a running controller at 1200 baud.
 * cdc_device.h declares them weak; include only the CDC types here. */
#include "class/cdc/cdc.h"

#ifdef ENABLE_PICOTOOL_USB
#error "The v2 application must not expose the picotool USB reset interface"
#endif

void tud_cdc_line_state_cb(uint8_t itf, bool dtr, bool rts)
{
    (void)itf;
    (void)dtr;
    (void)rts;
}

void tud_cdc_line_coding_cb(uint8_t itf, const cdc_line_coding_t *coding)
{
    (void)itf;
    (void)coding;
}
