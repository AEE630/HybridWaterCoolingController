/**
 * @file bypass_dbg.c
 * @brief Debug line queue framed onto the single USB CDC stream alongside telemetry.
 */

#include "bypass_dbg.h"
#include "bypass_proto.h"

#include <stdarg.h>
#include <stdio.h>
#include <hardware/sync.h>
#include <tusb.h>

/* Producer advances head, consumer (main context) advances tail. They only ever meet at the
   empty and full conditions, both of which are checked, so a masked window is not required for
   correctness — it just stops the producer from making a spurious overflow drop mid-extract. */
static volatile uint16_t s_head;
static uint16_t          s_tail;
static char              s_ring[BYPASS_DBG_RINGSZ];

/* Whole lines the ring could not hold since boot. Counted, never acted upon: a control loop that
   stopped emitting debug text to preserve lines would be trading the bug away for a worse one. */
static volatile uint16_t s_dropped;

/* The producer's print buffer is sized from the frame width, not from a second constant: two
   independent numbers here is how the line split started in the first place. The compile-time tie
   between the state line and that width is in bypass_dbg.h. */
_Static_assert(BYPASS_DBG_MAXLINE >= BYPASS_DBG_STATE_MAXLINE,
               "print buffer can no longer hold the worst-case state line whole");

void bypass_dbg_init(void) {
    s_head    = 0u;
    s_tail    = 0u;
    s_dropped = 0u;
}

uint16_t bypass_dbg_dropped(void) {
    return s_dropped;
}

static uint16_t dbg_free_bytes(void) {
    uint16_t head = s_head;
    uint16_t tail = s_tail;
    if (head >= tail) {
        return (uint16_t)(BYPASS_DBG_RINGSZ - 1u - (uint16_t)(head - tail));
    }
    return (uint16_t)(tail - (uint16_t)head - 1u);
}

/* Admission is decided before a single byte is written, and the answer is all or nothing.
 *
 * The previous version copied byte by byte and broke out of the loop when the ring filled, which
 * committed a PARTIAL line: the bytes it had already moved stayed queued, the newline was routinely
 * the last one dropped, and the next line then merged onto the end of the fragment. That is exactly
 * what the bench read as "st own=fina219 cal write failed" - the state line cut at "st own=f" glued
 * to the sensor line behind it, in one frame, with a valid checksum, so nothing downstream could
 * tell it was corrupt. A dropped line is a loss of information; a merged line is a lie. Dropping
 * whole lines is the cheaper failure, and it is counted rather than silent. */
static void dbg_put(const char *p, uint16_t n) {
    /* Whole line or nothing - the ring either takes all n bytes of this line or takes none of
       them, and the free-space test happens inside the same masked window as the copy. */
    if (n == 0u) {
        return;
    }

    uint32_t save = save_and_disable_interrupts();
    if (dbg_free_bytes() < (uint32_t)n) {
        s_dropped++;
        restore_interrupts(save);
        return;
    }
    for (uint16_t i = 0u; i < n; i++) {
        s_ring[s_head] = p[i];
        s_head = (uint16_t)((s_head + 1u) % BYPASS_DBG_RINGSZ);
    }
    restore_interrupts(save);
}

void bypass_dbg_printf(const char *fmt, ...) {
    char    buf[BYPASS_DBG_MAXLINE];
    va_list ap;
    int     n;

    va_start(ap, fmt);
    n = vsnprintf(buf, sizeof(buf), fmt, ap);
    va_end(ap);

    if (n < 0) {
        return;
    }
    /* vsnprintf returns the pre-newline length, so this clamp bites only above 78 chars: today's
       widest producer expansion is 77 (67 + 10 digits, main.c's expired-selftest line) and the
       longest line shipped is 71. It CUTs the tail uncounted; re-armed past 78, or MAXLINE < 79. */
    if (n > (int)sizeof(buf) - 2) {
        n = (int)sizeof(buf) - 2;
    }
    if (n == 0 || buf[n - 1] != '\n') {
        buf[n++] = '\n';
    }

    dbg_put(buf, (uint16_t)n);
}

void bypass_dbg_pump(void) {
    for (uint8_t f = 0u; f < BYPASS_DBG_MAXFRAMES; f++) {
        uint8_t  frame[3u + BYPASS_DBG_MAXLINE + 1u];
        uint16_t take = 0u;
        uint16_t j = s_tail;
        uint16_t total;

        /* Walk to the terminator. The width of the frame is NOT the splitter any more: a line
           reaches the ring whole or not at all, so its '\n' is always present and scanning past
           the old 32-byte window can no longer read into the next line. The ring itself bounds
           the walk. */
        while (j != s_head) {
            char c = s_ring[j];
            j = (uint16_t)((j + 1u) % BYPASS_DBG_RINGSZ);
            take++;
            if (c == '\n') {
                break;
            }
        }
        if (take == 0u) {
            return;   /* queue empty */
        }

        if (take > BYPASS_DBG_MAXLINE) {
            /* Only reachable if a producer bypassed bypass_dbg_printf() and queued an oversized
               line. Discard it whole rather than overflow the frame - and count it, so the loss is
               visible instead of becoming the next merge. */
            s_dropped++;
            s_tail = (uint16_t)((s_tail + take) % BYPASS_DBG_RINGSZ);
            continue;
        }

        frame[0] = BYPASS_DBG_SYNC0;
        frame[1] = BYPASS_DBG_SYNC1;
        frame[2] = (uint8_t)take;
        for (uint16_t k = 0u; k < take; k++) {
            frame[3u + k] = (uint8_t)s_ring[(uint16_t)((s_tail + k) % BYPASS_DBG_RINGSZ)];
        }
        total = (uint16_t)(4u + take);
        frame[total - 1u] = bypass_calc_xor_checksum(frame, (size_t)(total - 1u));

        /* Same interrupt-masked rule the telemetry frame uses: the core drives tud_task() from
           a 1 ms user IRQ and TinyUSB's endpoint claim blocks forever, so main must not be
           preempted while it is inside the CDC FIFO. */
        uint32_t save = save_and_disable_interrupts();
        if (!tud_cdc_connected() || tud_cdc_write_available() < total) {
            restore_interrupts(save);
            return;   /* leave the line queued; the host is not draining */
        }
        tud_cdc_write(frame, total);
        tud_cdc_write_flush();
        s_tail = (uint16_t)((s_tail + take) % BYPASS_DBG_RINGSZ);
        restore_interrupts(save);
    }
}
