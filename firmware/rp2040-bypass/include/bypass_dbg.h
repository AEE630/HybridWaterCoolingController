/**
 * @file bypass_dbg.h
 * @brief Line-oriented debug channel that shares the single USB CDC stream with telemetry.
 *
 * The board has no UART interface and the TinyUSB stack is compiled with CFG_TUD_CDC = 1,
 * so one COM port carries everything. Two frame types coexist on that stream, distinguished
 * by the second sync byte:
 *
 *   telemetry  0x5A 0xA5 | 21 payload bytes       | xor(0..22)  -> fixed 24 bytes
 *   debug      0x5A 0xA6 | len | len ASCII bytes   | xor(0..len+1) -> 3 + len + 1 bytes
 *
 * XOR covers every preceding byte including the sync pair and the length, exactly as the
 * other two frames do.
 *
 * One debug frame carries one WHOLE line today, NOT always: dbg_put() takes a line whole or drops
 * it counted, so none merge. bypass_dbg.c:94 is a TRIPWIRE, not a guarantee - it clamps only when
 * n exceeds sizeof(buf)-2 = 78, CUTs the tail uncounted (no s_dropped++), and ships a HALF line in
 * one frame. Unreachable today: widest 77 (67 text + 10 digits), shipped 71. It re-arms past 78,
 * or under BYPASS_DBG_MAXLINE < 79; both _Static_assert bind only the state line's 61, not this.
 *
 * The producer side may be called from any context (the ring index updates are interrupt masked);
 * the consumer must run in main context because it writes to the CDC FIFO.
 */

#ifndef BYPASS_DBG_H
#define BYPASS_DBG_H

#include <stdint.h>
#include <stdbool.h>

/* Sync pair of the debug frame. SYNC0 deliberately equals BYPASS_TELEM_SYNC0: the two frame types
 * on this stream are distinguished by the SECOND byte (0xA5 telemetry, 0xA6 debug), which is what
 * lets the host resynchronise from any byte offset. */
#define BYPASS_DBG_SYNC0   0x5Au
#define BYPASS_DBG_SYNC1   0xA6u

/* Data width of one debug frame, in bytes, newline included. 80, not the earlier 32: the state
 * line below is 61 bytes worst case and the 32-byte budget split it across two frames, which the
 * host's strict one-line-per-frame parser can neither predict nor recover from. What this header
 * bounds is that 61-byte WIDEST expansion (spelled out below); a given line is shorter and varies
 * with the field values, so no fixed wire width is a property of this code. */
#define BYPASS_DBG_MAXLINE 80u

/* Ring capacity in bytes. dbg_put() keeps one slot spare to tell full from empty, so 255 bytes of
 * a 256-byte ring are usable - four worst-case state lines. */
#define BYPASS_DBG_RINGSZ  256u

#define BYPASS_DBG_MAXFRAMES 4u   /* per telemetry tick, bounds the share of the TX FIFO */

/* Prefix of the 1 Hz state line, spelled out here because the host parsers match on it verbatim. */
#define BYPASS_DBG_STATE_PREFIX "st "

/* Worst-case length of that state line, INCLUDING the newline bypass_dbg_printf() forces:
 *
 *   "st own=host ocp=1 arm=1 pa=100 pb=100 fn=100 sw=7 cur=-32768" = 60 characters, + 1 = 61.
 *
 * Field by field: 38 bytes of fixed text ("st ", "own=", " ocp=", " arm=", " pa=", " pb=", " fn=",
 * " sw=", " cur="), then the widest each conversion can produce - own= is "host" (4; "idle" is the
 * same width and "fs" is shorter), ocp= and arm= are one digit each, pa=/pb=/fn= are percent
 * 0..100 so three digits each, sw= is one digit because a driver byte can never carry bit3 (see
 * BYPASS_SW_OC_SELFTEST), and cur= is int16_t printed with %d so "-32768" is six.
 *
 * This is the producer's ceiling, and only the producer can hold it: a host-side consumer cannot
 * unsplit a line that left the board in two frames. The assert below is what fails, at compile
 * time, if the format string in main.c is widened past the frame the pump can describe - which is
 * exactly the accident that a green test suite has already certified once in this repository. */
#define BYPASS_DBG_STATE_MAXLINE 61u

_Static_assert(BYPASS_DBG_STATE_MAXLINE <= BYPASS_DBG_MAXLINE,
               "state line no longer fits one debug frame: widen BYPASS_DBG_MAXLINE or shorten the format");

/** Reset the ring. Call once from init, before any dbg_printf(). */
void bypass_dbg_init(void);

/**
 * @brief Append one formatted line. A trailing newline is added if the format lacks one.
 *
 * The format attribute is what turns bypass_safety_update()'s argument count into a compile error
 * rather than a bench artefact: the FAILSAFE line once passed three arguments to four conversions
 * and printed "fan 536878700%" (0x2000000C, an off-stack garbage word) on real hardware.
 */
#if defined(__GNUC__)
__attribute__((format(printf, 1, 2)))
#endif
void bypass_dbg_printf(const char *fmt, ...);

/** Emit up to BYPASS_DBG_MAXFRAMES queued lines onto the CDC stream. Main context only. */
void bypass_dbg_pump(void);

/** How many whole lines the ring could not hold since init. Diagnostic only; the control path
 *  never consults it, because counting a drop must not cost the loop a branch. */
uint16_t bypass_dbg_dropped(void);

#endif /* BYPASS_DBG_H */
