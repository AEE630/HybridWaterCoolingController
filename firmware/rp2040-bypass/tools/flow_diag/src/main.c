/**
 * @file main.c
 * @brief HWCC RP2040 flow-meter diagnostic firmware - GP7 only, raw-edge CSV at 5 Hz.
 *
 * WHY THIS EXISTS
 *   The owner's old RP2040 board reads unstable below 0.3 L/min and GP10/GP8/GP9 are
 *   damaged (stuck near 0.53 V, about 300 ohm to GND). GP7 - the Hall flow-meter input -
 *   still works, so the meter itself can be characterised before any algorithm is
 *   changed. This firmware therefore does three things and nothing else:
 *
 *     1. records EVERY falling edge on GP7 with a time_us_32() timestamp (no 5 ms gate,
 *        so the raw pulse train - including contact bounce - is visible);
 *     2. runs the product's period filter (src/flow_mt.c) at its 200 ms publication
 *        cadence, so the CSV reports the same nominal-K flow measurement;
 *     3. runs ONE provisional candidate (1 s M/T window with a period-scaled hold) for
 *        side-by-side comparison. It is a yardstick, not a decision - the final
 *        algorithm is chosen later, from these CSVs.
 *
 *   Output is CSV at 5 Hz over the single USB CDC interface. No 24-byte uplink frame,
 *   no PWM, no actuator pin, no other peripheral, no RTOS, no heap, no floats.
 *
 * DELIBERATE LIMITS
 *   - GP7 is the only GPIO initialised. GP10/GP8/GP9 (damaged) and every other product
 *     pin are left alone; the compile-time assertion below pins that down.
 *   - The interrupt service routine only reads the clock, pushes timestamps into two
 *     fixed rings and updates counters. No division, no printing, no GPIO writes.
 *   - All storage is static; nothing is allocated at run time.
 *
 * CSV (one header row per host connection, then 5 Hz data rows):
 *   t_us,age_ms,last_interval_us,inst_lpm_x100,n_200ms,n_1s,current_algo_x100,candidate_x100,bounce
 *
 *   t_us              time_us_32() at the snapshot, microseconds since boot. Wraps every
 *                     71.6 min; only differences are meaningful.
 *   age_ms            ms since the most recent RAW falling edge; -1 if none since boot.
 *   last_interval_us  raw period between the last two falling edges, no bounce filter; -1
 *                     until two edges exist.
 *   inst_lpm_x100     0.01 L/min from that single raw period: floor(6e9 / (450 * dt));
 *                     saturates at 65535; -1 when last_interval_us is -1.
 *   n_200ms           raw falling edges in the trailing 200 ms.
 *   n_1s              raw falling edges in the trailing 1000 ms.
 *   current_algo_x100 0.01 L/min from the product period filter at the nominal K.
 *   candidate_x100    0.01 L/min from the PROVISIONAL candidate (1 s M/T + hold =
 *                     max(400 ms, 1.5 P)). Not the final algorithm.
 *   bounce            raw edges inside this 200 ms print window that the 5 ms gate
 *                     discarded (they still appear in n_200ms/n_1s/last_interval_us).
 */

#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>

#include "flow_mt.h"
#include "hardware/gpio.h"
#include "hardware/sync.h"
#include "hardware/timer.h"
#include "pico/stdlib.h"
#include "tusb.h"

/* =============================================================================
 * Diagnostic settings. The period filter's constants come from flow_mt.h.
 * ============================================================================= */

#define FLOW_PIN                  7u    /* include/pins.h PIN_RP_FLOW */

/* Provisional candidate: 1 s M/T window, hold = max(400 ms, 1.5 P). */
#define CAND_WINDOW_US            1000000u
#define CAND_HOLD_FLOOR_US        400000u

/* Fixed rings. 64 raw edges cover 5.7 s at the 1.5 L/min ceiling (11.25 edges/s);
 * 32 accepted edges cover 2.8 s, well past the 1 s candidate window. */
#define RAW_RING                  64u
#define ACC_RING                  32u
#define RAW_MASK                  (RAW_RING - 1u)
#define ACC_MASK                  (ACC_RING - 1u)

#define PRINT_PERIOD_US           200000u  /* 5 Hz rows */
#define POLL_TICK_MS              20u      /* 50 Hz poll, like the product loop */
#define LINE_MAX                  160u

_Static_assert((RAW_RING & RAW_MASK) == 0u, "RAW_RING must be a power of two");
_Static_assert((ACC_RING & ACC_MASK) == 0u, "ACC_RING must be a power of two");
_Static_assert(ACC_RING >= FLOW_TS_RING, "Diagnostic ring must retain the product filter's edges");
_Static_assert(FLOW_PIN != 8u && FLOW_PIN != 9u && FLOW_PIN != 10u,
               "GP10/GP8/GP9 are damaged on this board and must stay untouched");

/* =============================================================================
 * Edge state
 * =============================================================================
 * Two chains are kept from the same interrupt:
 *   raw      - every falling edge, no gate. Drives last_interval_us, inst_lpm_x100,
 *              n_200ms and n_1s.
 *   accepted - the product's 5 ms bounce gate applied exactly as flow_edge_accepts()
 *              applies it (first edge always accepted, later ones need >= 5000 us).
 *              Drives the product filter and the candidate.
 * The raw chain must record first: the interval of an edge that is about to be
 * discarded as bounce is itself the evidence that it was bounce. */

static volatile uint32_t s_raw_ts[RAW_RING];
static volatile uint32_t s_raw_total;        /* raw edges since boot */
static volatile uint32_t s_raw_last_us;
static volatile uint32_t s_raw_interval_us;  /* last raw period, valid at total >= 2 */
static volatile bool     s_raw_seen;
static volatile uint32_t s_bounce_total;     /* raw edges rejected by the 5 ms gate */

static volatile uint32_t s_acc_ts[ACC_RING];
static volatile uint32_t s_acc_total;        /* accepted edges since boot */
static volatile uint32_t s_edge_last_us;
static volatile uint32_t s_edge_prev_us;
static volatile bool     s_edge_seen;
static volatile bool     s_edge_prev_valid;

/* Main-context only (estimation + printing); the ISR never touches these. */
static flow_period_t s_flow_period;
static uint32_t s_flow_proc_n;
static uint32_t s_last_calc_ms;
static uint16_t s_flow_x100;
static uint16_t s_candidate_x100;
static uint32_t s_last_print_us;
static uint32_t s_bounce_base;
static bool     s_host_present;

/* =============================================================================
 * Interrupt handler
 * =============================================================================
 * Read the clock, push the raw timestamp, apply the product's bounce gate against the
 * last ACCEPTED edge, push the accepted timestamp. Under a microsecond at 125 MHz even
 * at the 1.5 L/min ceiling. Nothing here can block, allocate or print. */

static void flow_edge_isr(uint gpio, uint32_t events) {
    if (gpio != FLOW_PIN || (events & GPIO_IRQ_EDGE_FALL) == 0u) {
        return;
    }

    uint32_t now = time_us_32();

    if (s_raw_seen) {
        s_raw_interval_us = now - s_raw_last_us;
    }
    s_raw_last_us                    = now;
    s_raw_seen                       = true;
    s_raw_ts[s_raw_total & RAW_MASK] = now;
    s_raw_total++;

    if (!flow_edge_accepts(now, s_edge_last_us, s_edge_seen)) {
        s_bounce_total++;
        return;   /* bounce: counted, but never enters the product chain */
    }

    if (s_edge_seen) {
        s_edge_prev_us    = s_edge_last_us;
        s_edge_prev_valid = true;
    }
    s_edge_seen    = true;
    s_edge_last_us = now;
    s_acc_ts[s_acc_total & ACC_MASK] = now;
    s_acc_total++;
}

/* =============================================================================
 * Product period estimator
 * =============================================================================
 * As in poll_flow(), snapshot the latest product-sized ring and call the same
 * ingest/publish functions. V2 applies K calibration and quality in a later step. */

static void current_algo_poll(uint32_t now_ms) {
    uint32_t dt_ms = now_ms - s_last_calc_ms;
    if (dt_ms < FLOW_WINDOW_MIN_MS) {
        return;
    }
    s_last_calc_ms = now_ms;

    uint32_t stamps[FLOW_TS_RING];
    uint32_t status = save_and_disable_interrupts();
    uint32_t total = s_acc_total;
    uint32_t silence = time_us_32() - s_edge_last_us;
    for (uint32_t i = total - FLOW_TS_RING; i != total; ++i) {
        stamps[i & (FLOW_TS_RING - 1u)] = s_acc_ts[i & ACC_MASK];
    }
    restore_interrupts(status);

    flow_period_ingest(&s_flow_period, stamps, total, &s_flow_proc_n);
    s_flow_x100 = flow_period_publish(&s_flow_period, silence);
}

/* =============================================================================
 * Snapshot + provisional candidate + CSV line
 * ============================================================================= */

typedef struct {
    uint32_t now_us;
    uint32_t raw_total;
    uint32_t raw_valid;
    uint32_t raw_ts[RAW_RING];
    uint32_t acc_total;
    uint32_t acc_valid;
    uint32_t acc_ts[ACC_RING];
    bool     raw_seen;
    uint32_t raw_last_us;
    uint32_t raw_interval_us;
    uint32_t t_last;
    uint32_t t_prev;
    bool     prev_valid;
    bool     seen;
    uint32_t bounce_total;
} flow_snap_t;

static flow_snap_t s_snap;

/* One critical section for the whole snapshot: counts, rings and the timestamp are all
 * taken at the same instant, so a row can never mix two windows. 384 bytes of copying
 * with interrupts off is a few microseconds, once per 200 ms. */
static void snapshot(flow_snap_t *s) {
    uint32_t status = save_and_disable_interrupts();

    s->now_us          = time_us_32();
    s->raw_total       = s_raw_total;
    s->acc_total       = s_acc_total;
    s->raw_seen        = s_raw_seen;
    s->raw_last_us     = s_raw_last_us;
    s->raw_interval_us = s_raw_interval_us;
    s->t_last          = s_edge_last_us;
    s->t_prev          = s_edge_prev_us;
    s->prev_valid      = s_edge_prev_valid;
    s->seen            = s_edge_seen;
    s->bounce_total    = s_bounce_total;
    s->raw_valid       = (s->raw_total < RAW_RING) ? s->raw_total : RAW_RING;
    s->acc_valid       = (s->acc_total < ACC_RING) ? s->acc_total : ACC_RING;

    for (uint32_t i = 0u; i < RAW_RING; i++) {
        s->raw_ts[i] = s_raw_ts[i];
    }
    for (uint32_t i = 0u; i < ACC_RING; i++) {
        s->acc_ts[i] = s_acc_ts[i];
    }

    restore_interrupts(status);
}

/* Newest-first walk of a time-ordered ring: returns how many of the last `valid`
 * timestamps are younger than `window_us`, and writes the oldest of those to *oldest_us. */
static uint32_t ring_recent(const uint32_t *ring, uint32_t mask, uint32_t total,
                            uint32_t valid, uint32_t now_us, uint32_t window_us,
                            uint32_t *oldest_us) {
    uint32_t n      = 0u;
    uint32_t oldest = 0u;

    for (uint32_t k = 0u; k < valid; k++) {
        uint32_t ts = ring[(total - 1u - k) & mask];
        if ((uint32_t)(now_us - ts) >= window_us) {
            break;   /* older entries are older still */
        }
        n++;
        oldest = ts;
    }
    *oldest_us = oldest;
    return n;
}

/*
 * PROVISIONAL candidate - 1 s M/T window, hold = max(400 ms, 1.5 P), P = last accepted
 * period. Not a proposal to ship; it exists so the CSV can show whether a wider window
 * plus a period-scaled hold is steadier than the current 200 ms estimator.
 *
 *   2+ accepted edges inside the trailing 1 s -> rate(N - 1, t_last - oldest), true M/T;
 *   1 accepted edge and a known previous edge -> rate(1, t_last - t_prev), because at
 *      0.05 L/min (2.67 s period) a 1 s window rarely holds two edges and a pure M/T
 *      would never update at all;
 *   0 edges (or a single edge with no period yet) -> keep the last value while
 *      age <= max(400 ms, 1.5 P), otherwise 0. 1.5 P is what lets 0.05 L/min hold
 *      between pulses instead of flickering to zero every 200 ms.
 */
static void candidate_update(const flow_snap_t *s) {
    uint32_t oldest = 0u;
    uint32_t n1 = ring_recent(s->acc_ts, ACC_MASK, s->acc_total, s->acc_valid,
                              s->now_us, CAND_WINDOW_US, &oldest);
    uint16_t x;

    if (n1 >= 2u) {
        x = flow_rate_x100(n1 - 1u, s->t_last - oldest);
    } else if (n1 == 1u && s->prev_valid) {
        x = flow_rate_x100(1u, s->t_last - s->t_prev);
    } else if (s->seen) {
        uint32_t hold_us = CAND_HOLD_FLOOR_US;
        if (s->prev_valid) {
            uint64_t h = ((uint64_t)(s->t_last - s->t_prev) * 3u) / 2u;
            if (h > (uint64_t)0xFFFFFFFFu) {
                hold_us = 0xFFFFFFFFu;
            } else if (h > (uint64_t)hold_us) {
                hold_us = (uint32_t)h;
            }
        }
        x = ((uint32_t)(s->now_us - s->t_last) <= hold_us) ? s_candidate_x100 : 0u;
    } else {
        x = 0u;   /* no edge since boot */
    }

    s_candidate_x100 = x;
}

static const char CSV_HEADER[] =
    "t_us,age_ms,last_interval_us,inst_lpm_x100,n_200ms,n_1s,"
    "current_algo_x100,candidate_x100,bounce\r\n";

static void print_tick(void) {
    snapshot(&s_snap);
    candidate_update(&s_snap);

    uint32_t oldest = 0u;
    uint32_t n200 = ring_recent(s_snap.raw_ts, RAW_MASK, s_snap.raw_total, s_snap.raw_valid,
                                s_snap.now_us, 200000u, &oldest);
    uint32_t n1s = ring_recent(s_snap.raw_ts, RAW_MASK, s_snap.raw_total, s_snap.raw_valid,
                               s_snap.now_us, 1000000u, &oldest);

    uint32_t bounce = s_snap.bounce_total - s_bounce_base;
    s_bounce_base   = s_snap.bounce_total;

    if (!tud_cdc_connected()) {
        s_host_present = false;   /* no header, no rows: the CSV stays pure */
        return;
    }

    if (!s_host_present) {
        if (tud_cdc_write_available() < (uint32_t)(sizeof(CSV_HEADER) - 1u)) {
            return;   /* retry next tick: no data row may precede the header */
        }
        tud_cdc_write(CSV_HEADER, (uint32_t)(sizeof(CSV_HEADER) - 1u));
        tud_cdc_write_flush();
        s_host_present = true;
        return;
    }

    long age_ms = -1;
    if (s_snap.raw_seen) {
        age_ms = (long)((uint32_t)(s_snap.now_us - s_snap.raw_last_us) / 1000u);
    }

    long last_interval_us = -1;
    long inst_x100        = -1;
    if (s_snap.raw_total >= 2u && s_snap.raw_interval_us > 0u) {
        last_interval_us = (long)s_snap.raw_interval_us;
        inst_x100        = (long)flow_rate_x100(1u, s_snap.raw_interval_us);
    }

    char line[LINE_MAX];
    int len = snprintf(line, sizeof(line), "%lu,%ld,%ld,%ld,%lu,%lu,%u,%u,%lu\r\n",
                       (unsigned long)s_snap.now_us,
                       age_ms,
                       last_interval_us,
                       inst_x100,
                       (unsigned long)n200,
                       (unsigned long)n1s,
                       (unsigned)s_flow_x100,
                       (unsigned)s_candidate_x100,
                       (unsigned long)bounce);
    if (len <= 0 || (size_t)len >= sizeof(line)) {
        return;
    }
    if (tud_cdc_write_available() < (uint32_t)len) {
        return;   /* host is not draining: drop the row rather than block the loop */
    }
    tud_cdc_write(line, (uint32_t)len);
    tud_cdc_write_flush();
}

/* =============================================================================
 * Entry points
 * ============================================================================= */

static void flow_diag_init(void) {
    gpio_init(FLOW_PIN);
    gpio_set_dir(FLOW_PIN, GPIO_IN);
    gpio_pull_up(FLOW_PIN);   /* open-collector Hall output, same as the product */
    gpio_set_irq_enabled_with_callback(FLOW_PIN, GPIO_IRQ_EDGE_FALL, true, &flow_edge_isr);

    s_last_calc_ms  = to_ms_since_boot(get_absolute_time());
    s_last_print_us = time_us_32();
}

static void flow_diag_step(void) {
    current_algo_poll(to_ms_since_boot(get_absolute_time()));

    uint32_t now_us = time_us_32();
    if ((uint32_t)(now_us - s_last_print_us) >= PRINT_PERIOD_US) {
        s_last_print_us = now_us;
        print_tick();
    }

    sleep_ms(POLL_TICK_MS);
}

#if defined(ARDUINO)
/* framework = arduino (earlephilhower core, the same framework as the product): the
 * core owns main(), pumps USB and calls these. */
void setup(void) {
    flow_diag_init();
}

void loop(void) {
    flow_diag_step();
}
#else
int main(void) {
    flow_diag_init();
    for (;;) {
        flow_diag_step();
    }
    return 0;
}
#endif
