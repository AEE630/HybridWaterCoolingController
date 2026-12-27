#include "flow_mt.h"

static uint64_t rate_denominator(uint32_t dt_us) {
    /* dt_us == 0 means two edges inside the same microsecond: illegal at a real meter's rate, but
     * a division must never fault. Treated as 1 us, which saturates at the field ceiling. */
    if (dt_us == 0u) {
        dt_us = 1u;
    }
    return (uint64_t)FLOW_PULSES_PER_LITRE * (uint64_t)dt_us;
}

uint16_t flow_rate_x100(uint32_t intervals, uint32_t dt_us) {
    /* Both factors are 64-bit on purpose: 6e9 * intervals needs 38+ bits for any intervals above
     * 3, and 450 * dt_us stays inside uint64 even at the 10 s timeout horizon. */
    uint64_t v = FLOW_NUM_X100 * (uint64_t)intervals / rate_denominator(dt_us);

    return (v > (uint64_t)FLOW_X100_MAX) ? (uint16_t)FLOW_X100_MAX : (uint16_t)v;
}

uint16_t flow_rate_round_x100(uint32_t intervals, uint32_t dt_us) {
    uint64_t den = rate_denominator(dt_us);
    /* Half-up: +den/2 before dividing. den is even for every legal dt (450 * even) but the
     * expression is written so an odd denominator would still round half up. */
    uint64_t v = (FLOW_NUM_X100 * (uint64_t)intervals + den / 2u) / den;

    return (v > (uint64_t)FLOW_X100_MAX) ? (uint16_t)FLOW_X100_MAX : (uint16_t)v;
}

uint32_t flow_hold_us(uint32_t hat_us) {
    if (hat_us == 0u) {
        return FLOW_HOLD_MIN_US;      /* no period evidence: the pre-low-flow behaviour */
    }
    uint32_t h = (uint32_t)(((uint64_t)hat_us * (uint64_t)FLOW_HOLD_MULT_NUM) /
                            (uint64_t)FLOW_HOLD_MULT_DEN);
    if (h < FLOW_HOLD_MIN_US) {
        h = FLOW_HOLD_MIN_US;
    }
    if (h > FLOW_HOLD_CAP_US) {
        h = FLOW_HOLD_CAP_US;
    }
    return h;
}

uint32_t flow_zero_us(uint32_t hat_us) {
    if (hat_us == 0u) {
        return FLOW_ZERO_MIN_US;
    }
    uint32_t z = (uint32_t)(((uint64_t)hat_us * (uint64_t)FLOW_ZERO_MULT_NUM) /
                            (uint64_t)FLOW_ZERO_MULT_DEN);
    if (z < FLOW_ZERO_MIN_US) {
        z = FLOW_ZERO_MIN_US;
    }
    if (z > FLOW_ZERO_CAP_US) {
        z = FLOW_ZERO_CAP_US;
    }
    return z;
}

uint16_t flow_decay2_x100(uint32_t silence_us, uint16_t meas_x100, uint32_t hold_us,
                          uint32_t zero_us) {
    /* Zero first: with the shipped clamps hold < zero always, so the order only matters if a
     * caller ever passes hold >= zero, and then zeroing is the safe answer. */
    if (silence_us >= zero_us) {
        return 0u;
    }
    if (silence_us <= hold_us) {
        return meas_x100;             /* the measurement wins; nothing is "held" from a past window */
    }

    /* 1/D upper bound, FLOOR: with no edge in silence_us the true rate is below 1/silence_us, so
     * the published figure may sit at the bound but never above it. floor (not round) keeps the
     * bound from ever exceeding the truth. */
    uint32_t ub = (uint32_t)flow_rate_x100(1u, silence_us);
    return (ub < (uint32_t)meas_x100) ? (uint16_t)ub : meas_x100;
}

bool flow_edge_accepts(uint32_t now_us, uint32_t last_us, bool seen) {
    if (!seen) {
        return true;   /* first edge after boot: no previous edge to be too close to */
    }
    /* Modular difference: safe across the 71.6-minute time_us_32() wrap because the interval a
     * real meter can produce is orders of magnitude shorter than 2^32 us. */
    return (uint32_t)(now_us - last_us) >= FLOW_EDGE_MIN_INTERVAL_US;
}

/* Allow up to 30% variation between periods at a steady rate. */
static bool similar(uint32_t a, uint32_t b)
{
    uint32_t shorter = a < b ? a : b;
    uint32_t longer = a < b ? b : a;
    return (uint64_t)longer * 10u <= (uint64_t)shorter * 13u;
}

/* Uneven spacing can recur once per rotor revolution. */
static bool repeating(const uint32_t *dt, unsigned n, unsigned stride)
{
    for (unsigned i = stride; i < n; ++i) {
        if (!similar(dt[i], dt[i - stride])) return false;
    }
    return true;
}

/* Use whole windows for a jittery rotor. Comparing only the longest and
 * shortest periods discards usable runs when the mean stays consistent.
 * A half period can be 60% of the six-period mean after a split. A
 * double interval can be 171% after a loss. Leave margin for rounding. */
static bool within_window(uint32_t gap, uint32_t reference)
{
    return gap * 8u >= reference * 5u && gap * 3u < reference * 5u;
}

static bool coherent_window(const uint32_t *dt, unsigned n, uint32_t mean, uint32_t previous)
{
    if (!similar(mean, previous) || !within_window(dt[0], previous)) return false;
    /* Newest first. Exclude the entire burst of short periods when checking
     * for pre-existing jitter. Otherwise the second short period makes a
     * steady history look irregular and bypasses acceleration confirmation. */
    unsigned first = 0;
    while (first < n && dt[first] < previous && !similar(dt[first], previous)) ++first;
    if (first >= n - 1u) return false;
    if (first == 0) first = 1;
    /* A long gap followed by one edge at the old rate cannot establish
     * jitter in the earlier history either. */
    if (first == 1 && dt[1] > previous && !similar(dt[1], previous)) first = 2;
    uint32_t shortest = dt[first], longest = dt[first];
    for (unsigned i = first + 1; i + 1 < n; ++i) {
        if (dt[i] < shortest) shortest = dt[i];
        if (dt[i] > longest) longest = dt[i];
    }
    /* A steady history needs the normal change confirmation below. */
    if (longest * 10u <= shortest * 11u &&
        (first > 1 || !similar(dt[0], previous) || !similar(dt[n - 1], previous))) return false;
    for (unsigned i = 0; i < n; ++i) {
        if (!within_window(dt[i], mean)) return false;
    }
    return true;
}

static void measure(flow_period_t *p, unsigned intervals, uint32_t span)
{
    const uint32_t mean = (span + intervals / 2u) / intervals;
    /* A confirmed step starts a new window. Don't blend pre-step pulses
     * back in as the new rate settles. */
    if (p->hat_us && !similar(mean, p->hat_us)) p->stamps = intervals + 1u;
    p->intervals = intervals;
    p->span_us = span;
    p->hat_us = mean;
    /* Even a fractional microsecond above the limit is display-only. */
    p->pending = span > intervals * FLOW_HOLD_CAP_US;
    p->stall_us = 0;
}

void flow_period_ingest(flow_period_t *p, const uint32_t *ts, uint32_t total, uint32_t *processed)
{
    const uint32_t added = total - *processed;
    if (!added) return;
    *processed = total;

    /* All evidence comes from this snapshot. Never join intervals across
     * overwritten stamps or a long stop. Both counters wrap modulo 2^32. */
    if (added >= FLOW_TS_RING - p->stamps) p->stamps = FLOW_TS_RING;
    else p->stamps += added;
    if (p->stamps < 2) return;

    uint32_t dt[FLOW_TS_RING - 1u];
    unsigned count = 0;
    const uint32_t mask = FLOW_TS_RING - 1u;
    while (count + 1u < p->stamps) {
        const uint32_t i = total - 1u - count;
        const uint32_t gap = ts[i & mask] - ts[(i - 1u) & mask];
        if (gap > FLOW_ZERO_CAP_US) {
            *p = (flow_period_t){.stamps = count + 1u};
            break;
        }
        dt[count++] = gap;
    }
    if (!count) return;

    const uint32_t last = dt[0];
    const bool high = flow_rate_round_x100(1, last) > FLOW_PLAUSIBLE_MAX_X100;
    const bool established = p->hat_us && similar(last, p->hat_us);
    p->pending = true;

    /* Two short gaps can add up to the next long rotor interval. Check the
     * preceding revolutions before the moving average absorbs an extra edge. */
    if (p->hat_us && count >= 8 && last < p->hat_us && !established &&
        dt[1] < p->hat_us && !similar(dt[1], p->hat_us)) {
        for (unsigned stride = 2; stride <= 4; ++stride) {
            const unsigned history = stride == 4 ? 8u : 6u;
            const uint32_t expected = dt[stride + 1u];
            if (count >= history + 2u && expected > p->hat_us &&
                similar(last + dt[1], expected) && repeating(dt + 2, history, stride)) {
                return;
            }
        }
    }

    /* Keep a 6-period average through ordinary jitter. With fast pulses
     * try 12 first. Slow meters retain the short-window path below. */
    if (count >= 6 && p->hat_us && p->hat_us <= 1000000u) {
        unsigned n = count >= 12 && p->hat_us <= 200000u ? 12u : 6u;
        for (; n >= 6; n -= 6) {
            const uint32_t span = ts[(total - 1u) & mask] - ts[(total - 1u - n) & mask];
            if (coherent_window(dt, n, span / n, p->hat_us)) {
                measure(p, n, span);
                return;
            }
        }
    }

    /* At low pulse rates shorten the window. At high rates use more complete
     * intervals without extending the publication interval. */
    unsigned limit = 6;
    if (last > 400000u) limit = 3;
    if (last < 80000u) limit = 12;
    uint32_t shortest = last, longest = last;
    unsigned run = 1;
    while (run < count && run < limit) {
        if (dt[run] < shortest) shortest = dt[run];
        if (dt[run] > longest) longest = dt[run];
        if (!similar(shortest, longest)) break;
        ++run;
    }

    /* Three similar slow periods can still be one and a half rotor pairs. */
    if (run < 6 && count >= 6 && (repeating(dt, 6, 2) || repeating(dt, 6, 3))) {
        /* A very narrow glitch following every edge can also repeat. */
        for (unsigned i = 0; i < 6; ++i) {
            if (dt[i] < shortest) shortest = dt[i];
            if (dt[i] > longest) longest = dt[i];
        }
        if (longest > 5u * shortest) return;
        measure(p, 6, ts[(total - 1u) & mask] - ts[(total - 7u) & mask]);
        return;
    }

    /* Two short intervals can be a single split period. Require a third
     * for acceleration. Keep the first ordinary slow period usable at boot. */
    const bool startup = !p->hat_us && !high &&
        (count == 1 || run >= 2 || dt[1] < last / 4u);
    if (run >= FLOW_PLAUS_CONFIRM || (run >= 2 && established) || startup) {
        uint32_t span = ts[(total - 1u) & mask] - ts[(total - 1u - run) & mask];
        /* An early glitch can leave most of its period inside the stable
         * run. Include its missing prefix once, without counting another pulse. */
        if (established && run < count && dt[run] < p->hat_us / 3u &&
            dt[run - 1u] + dt[run] / 2u < p->hat_us) {
            span += dt[run];
        }
        measure(p, run, span);
        return;
    }

    /* Polling once per revolution can always end on unlike intervals.
     * Bootstrap only from two complete, matching four-interval revolutions. */
    if (!p->hat_us && count >= 8 && repeating(dt, 8, 4)) {
        const uint32_t span = ts[(total - 1u) & mask] - ts[(total - 9u) & mask];
        for (unsigned i = 0; i < 8; ++i) {
            if (!within_window(dt[i], span / 8u)) return;
        }
        measure(p, 8, span);
        return;
    }

    /* Keep the bound until measure() confirms a rate, including when the
     * long period and an extra edge arrived in the same snapshot. */
    if (added >= 2 && count >= 2 && p->hat_us && dt[1] > p->hat_us &&
        !similar(dt[1], p->hat_us) && dt[1] > p->stall_us) {
        p->stall_us = dt[1];
    }
    if (p->hat_us && last > p->hat_us && !established) {
        if (run >= 2) {
            measure(p, 2, last + dt[1]);
        } else if (count >= 3 && dt[1] < last / 4u && similar(last + dt[1], dt[2])) {
            measure(p, 2, last + dt[1] + dt[2]);
        } else if (last > p->stall_us) {
            p->stall_us = last;
        }
    }
}

uint16_t flow_period_publish(flow_period_t *p, uint32_t silence_us)
{
    const uint32_t zero = p->hat_us ? flow_zero_us(p->hat_us) : FLOW_ZERO_CAP_US;
    if (silence_us >= zero) {
        *p = (flow_period_t){0};
        return 0;
    }
    if (!p->intervals) return 0;

    uint16_t measured = flow_rate_round_x100(p->intervals, p->span_us);
    if (p->stall_us) {
        const uint16_t bound = flow_rate_round_x100(1, p->stall_us);
        if (bound < measured) measured = bound;
    }
    return flow_decay2_x100(silence_us, measured, flow_hold_us(p->hat_us), zero);
}
