/* GP3 and GP5 tachometers on the legacy PCB. A raw PWM counter also counts narrow
 * transients. Sample at varying phases of the 40 us drive carrier and require
 * sustained evidence for both levels before counting a falling edge. */
#ifndef PUMP_TACH_H
#define PUMP_TACH_H

#include <stdbool.h>
#include <stdint.h>

#define PUMP_SAMPLE_US 137
#define PUMP_LEVEL_THRESHOLD 6u
#define PUMP_MIN_PERIOD_US 2500u  /* 12000 rpm at two pulses per revolution */

typedef struct {
    uint32_t samples;
    uint32_t falls;
    bool unreliable;
} pump_window_t;

typedef struct {
    pump_window_t window;
    uint32_t last_sample_us;
    uint32_t last_fall_us;
    uint8_t level;
    bool high;
    bool recent_fall;
} pump_tach_t;

static inline void pump_sample(volatile pump_tach_t *tach, bool high, uint32_t now_us)
{
    /* A delayed timer may catch up with several callbacks at the same level. */
    const uint32_t elapsed = now_us - tach->last_sample_us;
    if (elapsed < PUMP_SAMPLE_US / 2u) return;
    if (tach->window.samples && elapsed > PUMP_MIN_PERIOD_US / 2u) {
        tach->window.unreliable = true;
    }
    tach->last_sample_us = now_us;
    ++tach->window.samples;

    /* Keep short intervals across windows, but expire the previous fall while
     * sampling a stopped pump, before the 32-bit timer can wrap back to it. */
    if (tach->recent_fall && now_us - tach->last_fall_us >= PUMP_MIN_PERIOD_US) {
        tach->recent_fall = false;
    }

    if (high) {
        if (tach->level < PUMP_LEVEL_THRESHOLD) ++tach->level;
        if (tach->level == PUMP_LEVEL_THRESHOLD) tach->high = true;
    } else if (tach->level) {
        --tach->level;
        if (!tach->level && tach->high) {
            tach->high = false;
            if (tach->recent_fall) {
                tach->window.unreliable = true;
            }
            tach->last_fall_us = now_us;
            tach->recent_fall = true;
            ++tach->window.falls;
        }
    }
}

/* Keep the hardware count as a cross-check. A noisy line without identifiable
 * pulses must not be reported as a confirmed stop. */
static inline bool pump_rpm(const pump_window_t *window, uint16_t raw_falls,
                              uint32_t elapsed_ms, uint16_t *rpm)
{
    *rpm = 0;
    if (!elapsed_ms || window->unreliable ||
        window->samples * PUMP_SAMPLE_US < elapsed_ms * 900u ||
        (!window->falls && raw_falls > 1u)) return false;
    const uint64_t rate = (uint64_t)window->falls * 30000u / elapsed_ms;
    if (rate > 30000000u / PUMP_MIN_PERIOD_US) return false;
    *rpm = (uint16_t)rate;
    return true;
}

#endif
