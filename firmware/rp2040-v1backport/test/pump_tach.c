/* Native replay of two pulses per revolution on the legacy board's GP3 and GP5. */
#include "pump_tach.h"
#include <assert.h>
#include <stdio.h>

static void replay(uint32_t period_us, unsigned glitch_us, unsigned phase_us)
{
    pump_tach_t tach = {0};
    uint16_t raw = 0;
    bool previous = false;
    uint32_t next_sample = 0;
    unsigned total = 0;
    for (uint32_t us = 0; us < 1000000; ++us) {
        bool high = us % period_us < period_us / 2;
        if ((us + phase_us) % 40 < glitch_us) high = !high;
        if (previous && !high) ++raw;
        previous = high;
        if (us == next_sample) {
            pump_sample(&tach, high, us);
            next_sample += PUMP_SAMPLE_US;
        }
        if ((us + 1) % 200000u == 0) {
            uint16_t rpm = 0;
            assert(pump_rpm(&tach.window, raw, 200, &rpm));
            int error = (int)rpm - (int)(30000000u / period_us);
            assert(error >= -150 && error <= 150);
            total += rpm;
            tach.window = (pump_window_t){0};
            raw = 0;
        }
    }
    int average_error = (int)(total / 5u) - (int)(30000000u / period_us);
    assert(average_error >= -30 && average_error <= 30);
}

static void replay_independent_pumps(void)
{
    pump_tach_t a = {0}, b = {0};
    for (uint32_t us = 0; us < 200000; us += PUMP_SAMPLE_US) {
        uint32_t now = UINT32_MAX - 100000u + us;
        pump_sample(&a, us % 40 < 10, now);
        pump_sample(&b, us % 10000 < 5000, now);
    }
    uint16_t rpm_a, rpm_b;
    assert(!pump_rpm(&a.window, 5000, 200, &rpm_a) && rpm_a == 0);
    assert(pump_rpm(&b.window, 20, 200, &rpm_b) && rpm_b == 3000);
    a.window = (pump_window_t){0};
    for (uint32_t us = 200000; us < 400000; us += PUMP_SAMPLE_US) {
        pump_sample(&a, us % 7692 < 3846, UINT32_MAX - 100000u + us);
    }
    assert(pump_rpm(&a.window, 26, 200, &rpm_a) && rpm_a == 3900);
}

static void replay_cross_window_period(uint32_t period_us)
{
    /* Split the two confirmed falls across both a window boundary and timer wrap. */
    pump_tach_t tach = {0};
    uint16_t rpm;
    uint32_t us = PUMP_SAMPLE_US;
    for (; us < 200000u; us += PUMP_SAMPLE_US) {
        pump_sample(&tach, us < 198000u || us >= 199000u, us - 200000u);
    }
    assert(pump_rpm(&tach.window, 1, 200, &rpm) && rpm == 150);
    tach.window = (pump_window_t){0};
    for (; us < 400000u; us += PUMP_SAMPLE_US) {
        pump_sample(&tach, us < 198000u + period_us, us - 200000u);
    }
    assert(tach.window.falls == 1);
    if (period_us < PUMP_MIN_PERIOD_US) {
        assert(!pump_rpm(&tach.window, 1, 200, &rpm) && rpm == 0);
    } else {
        assert(pump_rpm(&tach.window, 1, 200, &rpm) && rpm == 150);
    }
}

static void replay_restart_after_timer_wrap(void)
{
    /* The last fall before stopping is at 35000 us. The next one is a full
     * timer cycle plus 1000 us later, with sampling active throughout. */
    const uint64_t restart = 35000u + (UINT64_C(1) << 32) + 1000u;
    pump_tach_t tach = {0};
    uint64_t us = PUMP_SAMPLE_US;
    for (uint64_t start = 0; start <= restart; start += 200000u) {
        tach.window = (pump_window_t){0};
        for (; us < start + 200000u; us += PUMP_SAMPLE_US) {
            bool high = us < 40000u ? us % 10000u < 5000u : true;
            if (us >= restart) high = (us - restart) % 10000u >= 5000u;
            pump_sample(&tach, high, (uint32_t)us);
        }
        if (start == 0) assert(tach.window.falls == 4);
    }
    uint16_t rpm;
    assert(tach.window.falls == 20);
    assert(pump_rpm(&tach.window, 20, 200, &rpm) && rpm == 3000);
}

int main(void)
{
    replay_independent_pumps();
    replay_cross_window_period(2000u);
    replay_cross_window_period(3000u);
    replay_restart_after_timer_wrap();
    const unsigned periods[] = {16667, 10000, 7692, 6061};
    for (unsigned i = 0; i < sizeof periods / sizeof periods[0]; ++i) {
        for (unsigned phase = 0; phase < 40; ++phase) {
            replay(periods[i], 0, phase);
            replay(periods[i], 6, phase);
            replay(periods[i], 10, phase);
        }
    }
    pump_tach_t tach = {0};
    uint16_t rpm = 0;
    assert(!pump_rpm(&tach.window, 0, 200, &rpm));
    for (uint32_t us = 0; us < 200000; us += PUMP_SAMPLE_US) {
        pump_sample(&tach, true, us);
    }
    assert(pump_rpm(&tach.window, 0, 200, &rpm) && rpm == 0);
    assert(!pump_rpm(&tach.window, 1282, 200, &rpm));
    for (uint32_t us = 200000; us < 400000; us += PUMP_SAMPLE_US) {
        pump_sample(&tach, us % 2000 < 1000, us);
    }
    assert(!pump_rpm(&tach.window, 100, 400, &rpm));
    /* A carrier alone must not become a plausible rotor speed. */
    for (unsigned phase = 0; phase < 40; ++phase) {
        tach = (pump_tach_t){0};
        for (uint32_t us = 0; us < 200000; us += PUMP_SAMPLE_US) {
            pump_sample(&tach, (us + phase) % 40 < 10, us);
        }
        assert(!pump_rpm(&tach.window, 5000, 200, &rpm) && rpm == 0);
    }
    puts("pump tach replay passed");
}
