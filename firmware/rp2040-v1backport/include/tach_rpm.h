#ifndef HWCC_TACH_RPM_H
#define HWCC_TACH_RPM_H

#include <stdbool.h>
#include <stdint.h>

/* Two pulses per revolution. Never narrow an unrepresentable window. */
static inline bool tach_rpm(uint16_t pulses, uint32_t elapsed_ms, uint16_t *rpm)
{
    *rpm = 0;
    if (!elapsed_ms) return false;
    const uint32_t rate = (uint32_t)pulses * 30000u / elapsed_ms;
    if (rate > UINT16_MAX) return false;
    *rpm = (uint16_t)rate;
    return true;
}

#endif
