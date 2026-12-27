/**
 * @file bypass_proto.h
 * @brief Unified Binary Protocol for Direct Bypass Firmware
 *
 * 1. Downlink Control Frame (PC -> RP2040, 8 bytes fixed):
 *    - Byte 0: 0xA5 (SYNC0)
 *    - Byte 1: 0x5A (SYNC1)
 *    - Byte 2: pump_a_duty (uint8, 0..100 %)
 *    - Byte 3: pump_b_duty (uint8, 0..100 %)
 *    - Byte 4: fan_duty    (uint8, 0..100 %)
 *    - Byte 5: switches    (uint8, bit0: Pump A SW, bit1: Pump B SW, bit2: Fan SW,
 *                          bit3: one-shot overcurrent selftest request, bit4..7: reserved)
 *    - Byte 6: seq         (uint8, rolling packet counter)
 *    - Byte 7: chksum      (uint8, XOR of Byte 0..6)
 *
 * 2. Uplink Telemetry Frame (RP2040 -> PC, 24 bytes fixed, 50 Hz):
 *    - Byte 0:    0x5A (SYNC0)
 *    - Byte 1:    0xA5 (SYNC1)
 *    - Byte 2..3: t_water_in   (int16_t, Little-Endian, 0.1 °C, e.g. 250 = 25.0 °C)
 *    - Byte 4..5: t_water_out  (int16_t, Little-Endian, 0.1 °C)
 *    - Byte 6..7: t_ambient    (int16_t, Little-Endian, 0.1 °C)
 *    - Byte 8..9: rpm_pump_a   (uint16_t, Little-Endian, RPM)
 *    - Byte 10..11: rpm_pump_b (uint16_t, Little-Endian, RPM)
 *    - Byte 12..13: rpm_fan    (uint16_t, Little-Endian, RPM)
 *    - Byte 14..15: flow_lpm   (uint16_t, Little-Endian, 0.01 L/min, e.g. 150 = 1.50 LPM)
 *    - Byte 16..17: current_ma (int16_t, Little-Endian, mA - SIGNED: the INA219 Current register
 *                    is two's complement and a reverse-connected shunt reads negative, so an
 *                    unsigned reinterpretation would print -1 mA as 65535 mA)
 *    - Byte 18:   status_flags (uint8, bit0: AHT_OK, bit1: INA_OK, bit2: ADC_OK,
 *                               bit3..5: SW_PUMP_A / SW_PUMP_B / SW_FAN echo,
 *                               bit6: BYPASS_STATUS_SPARE, reads 0, NOT a free bit (a set
 *                               bit6 = unknown generation to hosts); bit7: OC_LATCHED.)
 *    - Byte 19:   owner        (uint8, WHO HOLDS THE OUTPUTS right now: 0 = idle (boot, no host has
 *                               attached yet), 1 = host (the board is obeying the host), 2 = failsafe
 *                               (the board is in its own host-loss fallback: entry duties 20/20/10,
 *                               switches 0x07; bytes 20..22 state the level it holds now). Same
 *                               order as link_owner_t, see BYPASS_OWNER_IDLE / _HOST / _FAILSAFE.)
 *    - Byte 20:   applied_pump_a_duty (uint8, percent 0..100 - THE DUTY THE DRIVER IS RUNNING, read
 *                               back from hw_actuators_get_duties(); deliberately NOT an echo of the
 *                               duty fields (Byte 2..4) of the last control frame)
 *    - Byte 21:   applied_pump_b_duty (uint8, percent 0..100, same source)
 *    - Byte 22:   applied_fan_duty    (uint8, percent 0..100, same source)
 *    - Byte 23:   chksum       (uint8, XOR of Byte 0..22)
 *
 *    Readback vs echo, because the two are easy to confuse: the switch bits at Byte 18 bit3..5 are
 *    the mask the driver last accepted (hw_actuators_get_switches()), Byte 19 says WHO told it, and
 *    neither of them says AT WHAT DUTY. So a host that commanded 50/50/50 and a board that had gone
 *    to its own 20/20/10 host-loss fallback announced the difference only in the owner byte plus
 *    whatever the tachometers happened to read - no field stated the level, and the tach route is a
 *    inference, not a readback. While the overcurrent latch refuses every non-all-stop frame the
 *    host had nothing on the frame to contradict the command it believed was live. Bytes 20..22 are
 *    the level the driver holds. They are the closest thing on this board to a measurement, and still not one: nothing is
 *    measured per channel (the single INA219 shunt sits upstream of all three loads), and the frame
 *    cannot show that a load is actually turning - only rpm fields can suggest it.
 *
 *    CROSS-VERSION HAZARD, stated rather than hidden: the checksum span grows with the frame, so a
 *    board and a host of different generations never agree - and the two directions do NOT fail
 *    alike, retiring this paragraph's old "nothing decodes / rx_frames stays at 0" signature. A
 *    24-byte host reading a 21-byte board checks a window that straddles two frames: a valid
 *    21-byte frame XORs to 0, so what it expects is the next frame's sync pair (0x5A ^ 0xA5 = 0xFF)
 *    and what it compares is that frame's THIRD byte, t_water_in's low byte. Nothing decodes unless
 *    that byte is 0xFF (25.5 C, 51.1 C, ...): about half the frames on such a stream, one value in
 *    256 on an ordinary one. What decodes is a spliced frame whose three duty bytes are that frame's
 *    own checksum, 0x5A and 0xA5 - the level reads checksum/90/165, outside the 0..100 domain. A
 *    20-byte board splices one byte later: its three duty bytes are 0x5A, 0xA5 and the next frame's
 *    first payload byte, so 90/165/255 holds only at 25.5 C, where that byte is 0xFF. A 21-byte
 *    host reading this 24-byte board compares XOR(0..19) against byte 20, now the pump-A duty, so
 *    it accepts whenever the two coincide: about one value in 256 with a moving payload, all or
 *    nothing with a frozen one, and each accepted frame is CORRECT in its 20 fields (it just does
 *    not know three bytes went missing). Both are framing arithmetic measured in a model, not on
 *    silicon - bench evidence is still owed. The rule does not change: this firmware is inert -
 *    and unsafe to flash - until EVERY host has been updated; update hosts first, never the reverse.
 *
 *    And what the mismatch costs: the operator's view, not the board's behaviour. The host-loss
 *    fallback, the overcurrent latch and the 8-byte downlink - ALL-STOP and latch-clear included -
 *    are untouched by this cut. That holds only while the downlink stays 8 bytes: widen it and the
 *    same mismatch stops being a blindness and becomes an inability, because an old board rejects
 *    every frame a new host sends, refuses to renew the lease, and the operator loses the all-stop
 *    inside the BYPASS_CTRL_TIMEOUT_MS window. That is why the downlink is frozen, not merely
 *    unchanged.
 *
 * 3. A third frame type, the debug line frame, shares the same USB CDC stream; its layout and
 *    line budget live in bypass_dbg.h.
 */

#ifndef BYPASS_PROTO_H
#define BYPASS_PROTO_H

#include <stdint.h>
#include <stddef.h>
#include <stdbool.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Downlink Control Constants */
#define BYPASS_CTRL_SYNC0       0xA5u
#define BYPASS_CTRL_SYNC1       0x5Au
#define BYPASS_CTRL_FRAME_LEN   8u

/* Switch Bitmasks (downlink Byte 5) */
#define BYPASS_SW_PUMP_A        (1u << 0)
#define BYPASS_SW_PUMP_B        (1u << 1)
#define BYPASS_SW_FAN           (1u << 2)

/* The only bits that are switch commands: these three, and no others, ever reach the GPIO driver
   or the reported sw= field. */
#define BYPASS_SW_HOST_MASK     (BYPASS_SW_PUMP_A | BYPASS_SW_PUMP_B | BYPASS_SW_FAN)

/* bit3 is a REQUEST, not a switch: a frame carrying it asks the overcurrent guard to prove it can
   still trip, once, and is ignored while the latch is already set. It is never applied, so it can
   never appear in hw_actuators_get_switches() nor in the state line's sw=. */
#define BYPASS_SW_OC_SELFTEST   (1u << 3)

/* bit4..7 are reserved. A frame carrying one is DISQUALIFIED, not silently masked: the downlink
   path keeps refusing to apply anything outside BYPASS_SW_HOST_MASK to the driver, but the whole
   byte is still compared when the latch decides whether a frame is a deliberate all-stop, so a
   reserved bit costs a frame its clearance capability instead of being quietly forgotten. A future
   allocation therefore cannot be absorbed by an old firmware without changing behaviour. */
#define BYPASS_SW_RESERVED_MASK (0xF0u)

/* The three masks above are a partition of the switches byte, and the disqualification rule only
   means anything if it is: every bit of an incoming frame is either a switch command, the selftest
   request, or reserved. A fourth interpretation cannot be added without failing here. */
_Static_assert((BYPASS_SW_HOST_MASK | BYPASS_SW_OC_SELFTEST | BYPASS_SW_RESERVED_MASK) == 0xFFu,
               "switches byte must be fully accounted for by HOST_MASK | OC_SELFTEST | RESERVED_MASK");
_Static_assert((BYPASS_SW_HOST_MASK & BYPASS_SW_RESERVED_MASK) == 0u,
               "HOST_MASK and RESERVED_MASK must not overlap");
_Static_assert((BYPASS_SW_OC_SELFTEST & (BYPASS_SW_HOST_MASK | BYPASS_SW_RESERVED_MASK)) == 0u,
               "the selftest request bit must be neither a switch nor reserved");

/* Uplink Telemetry Constants */
#define BYPASS_TELEM_SYNC0      0x5Au
#define BYPASS_TELEM_SYNC1      0xA5u
#define BYPASS_TELEM_FRAME_LEN  24u

/* Telemetry Status Flags */
#define BYPASS_STATUS_AHT_OK    (1u << 0)  /**< AHT21 sensor online & valid */
#define BYPASS_STATUS_INA_OK    (1u << 1)  /**< INA219 current monitor online & valid. Necessary but
                                                not sufficient for the guard to be armed: that also
                                                needs verified s_ina_configured and a fresh s_ocp_last_ok_ms,
                                                so INA_OK cannot alone imply an armed guard; INA_OK=0 => unarmed. */
#define BYPASS_STATUS_ADC_OK    (1u << 2)  /**< MCP3204 SPI ADC online & valid */
#define BYPASS_STATUS_SW_PUMP_A (1u << 3)  /**< Pump A PMOS driver active */
#define BYPASS_STATUS_SW_PUMP_B (1u << 4)  /**< Pump B PMOS driver active */
#define BYPASS_STATUS_SW_FAN    (1u << 5)  /**< Fan PMOS driver active */
/* Firmware side: no bit6 write point in include/ or src/ (hw_sensors_fill_telemetry() builds flags from 0), and
   no unknown-generation symbol: protocol.rs derives STATUS_UNKNOWN_MASK = !STATUS_KNOWN_MASK. The duty
   readback went into new bytes 20..22 rather than onto this bit, so the tripwire keeps reading 0. */
#define BYPASS_STATUS_SPARE     (1u << 6)
#define BYPASS_STATUS_OC_LATCHED (1u << 7) /**< Overcurrent tripped: all loads open and every control
                                                frame except an all-stop (duties 0 and switches 0) is
                                                rejected, until an all-stop frame clears the latch. */

/* Telemetry owner token (uplink Byte 19) - WHO HOLDS THE OUTPUTS, not whether a cable is attached.
   1 = the board is obeying the host. 2 = the board is running its own host-loss fallback (the
   20/20/10 with switches 0x07 state). 0 = boot/idle, before any host has ever attached.
   The producer derives it from s_owner in main.c and from nothing else: never from DTR, and never
   from "a command arrived this tick" - a board in fallback can have both, and either shortcut would
   report it as obeying the operator. The three values are pinned to the link_owner_t enumerators by
   _Static_assert in main.c, where that enum lives; this header cannot see the enum, so it states the
   contract instead of restating the type. */
#define BYPASS_OWNER_IDLE     0u
#define BYPASS_OWNER_HOST     1u
#define BYPASS_OWNER_FAILSAFE 2u

/**
 * @brief Downlink Control Frame Structure (PC -> RP2040)
 */
typedef struct __attribute__((packed)) {
    uint8_t sync0;          /**< 0xA5 */
    uint8_t sync1;          /**< 0x5A */
    uint8_t pump_a_duty;    /**< 0..100 */
    uint8_t pump_b_duty;    /**< 0..100 */
    uint8_t fan_duty;       /**< 0..100 */
    uint8_t switches;       /**< bit0: Pump A SW, bit1: Pump B SW, bit2: Fan SW, bit3: OCP selftest
                                 request, bit4..7: reserved - see BYPASS_SW_HOST_MASK */
    uint8_t seq;            /**< Sequence number */
    uint8_t chksum;         /**< XOR of Byte 0..6 */
} bypass_ctrl_frame_t;

_Static_assert(sizeof(bypass_ctrl_frame_t) == BYPASS_CTRL_FRAME_LEN, "Ctrl frame must be exactly 8 bytes");

/* Field offsets, not just the total length, are the cross-end contract: the hosts address these
   bytes by fixed index, so a same-width reorder keeps every sizeof green while silently swapping
   which byte carries which value. */
_Static_assert(offsetof(bypass_ctrl_frame_t, sync0)       == 0, "ctrl sync0 must be at byte 0");
_Static_assert(offsetof(bypass_ctrl_frame_t, sync1)       == 1, "ctrl sync1 must be at byte 1");
_Static_assert(offsetof(bypass_ctrl_frame_t, pump_a_duty) == 2, "ctrl pump_a_duty must be at byte 2");
_Static_assert(offsetof(bypass_ctrl_frame_t, pump_b_duty) == 3, "ctrl pump_b_duty must be at byte 3");
_Static_assert(offsetof(bypass_ctrl_frame_t, fan_duty)    == 4, "ctrl fan_duty must be at byte 4");
_Static_assert(offsetof(bypass_ctrl_frame_t, switches)    == 5, "ctrl switches must be at byte 5");
_Static_assert(offsetof(bypass_ctrl_frame_t, seq)         == 6, "ctrl seq must be at byte 6");
_Static_assert(offsetof(bypass_ctrl_frame_t, chksum)      == 7, "ctrl chksum must be at byte 7");

/**
 * @brief Uplink Telemetry Frame Structure (RP2040 -> PC)
 */
typedef struct __attribute__((packed)) {
    uint8_t  sync0;         /**< 0x5A */
    uint8_t  sync1;         /**< 0xA5 */
    int16_t  t_water_in;    /**< 0.1 °C (e.g. 250 = 25.0 °C) */
    int16_t  t_water_out;   /**< 0.1 °C */
    int16_t  t_ambient;     /**< 0.1 °C */
    uint16_t rpm_pump_a;    /**< RPM */
    uint16_t rpm_pump_b;    /**< RPM */
    uint16_t rpm_fan;       /**< RPM */
    uint16_t flow_lpm;      /**< 0.01 L/min (e.g. 150 = 1.50 LPM) */
    int16_t  current_ma;    /**< Current in mA */
    uint8_t  status_flags;  /**< Status bits */
    uint8_t  owner;         /**< 0 idle / 1 host / 2 failsafe - see BYPASS_OWNER_IDLE above */
    uint8_t  applied_pump_a_duty; /**< PERCENT THE PUMP A DRIVER IS RUNNING, 0..100, from
                                       hw_actuators_get_duties() - an applied-duty readback, never
                                       copied from the control frame that asked for it */
    uint8_t  applied_pump_b_duty; /**< Same domain and same source, pump B */
    uint8_t  applied_fan_duty;    /**< Same domain and same source, fan */
    uint8_t  chksum;        /**< XOR of Byte 0..22 */
} bypass_telemetry_frame_t;

_Static_assert(sizeof(bypass_telemetry_frame_t) == BYPASS_TELEM_FRAME_LEN, "Telemetry frame must be exactly BYPASS_TELEM_FRAME_LEN bytes");

/* Same contract for the uplink frame: the hosts unpack it at fixed byte offsets, so the total
   length alone cannot catch a reorder - every field's offset is pinned instead. */
_Static_assert(offsetof(bypass_telemetry_frame_t, sync0)        == 0,  "telem sync0 must be at byte 0");
_Static_assert(offsetof(bypass_telemetry_frame_t, sync1)        == 1,  "telem sync1 must be at byte 1");
_Static_assert(offsetof(bypass_telemetry_frame_t, t_water_in)   == 2,  "telem t_water_in must be at byte 2");
_Static_assert(offsetof(bypass_telemetry_frame_t, t_water_out)  == 4,  "telem t_water_out must be at byte 4");
_Static_assert(offsetof(bypass_telemetry_frame_t, t_ambient)    == 6,  "telem t_ambient must be at byte 6");
_Static_assert(offsetof(bypass_telemetry_frame_t, rpm_pump_a)   == 8,  "telem rpm_pump_a must be at byte 8");
_Static_assert(offsetof(bypass_telemetry_frame_t, rpm_pump_b)   == 10, "telem rpm_pump_b must be at byte 10");
_Static_assert(offsetof(bypass_telemetry_frame_t, rpm_fan)      == 12, "telem rpm_fan must be at byte 12");
_Static_assert(offsetof(bypass_telemetry_frame_t, flow_lpm)     == 14, "telem flow_lpm must be at byte 14");
_Static_assert(offsetof(bypass_telemetry_frame_t, current_ma)   == 16, "telem current_ma must be at byte 16");
_Static_assert(offsetof(bypass_telemetry_frame_t, status_flags) == 18, "telem status_flags must be at byte 18");
_Static_assert(offsetof(bypass_telemetry_frame_t, owner)        == 19, "telem owner must be at byte 19");
_Static_assert(offsetof(bypass_telemetry_frame_t, applied_pump_a_duty) == 20,
               "telem applied_pump_a_duty must be at byte 20");
_Static_assert(offsetof(bypass_telemetry_frame_t, applied_pump_b_duty) == 21,
               "telem applied_pump_b_duty must be at byte 21");
_Static_assert(offsetof(bypass_telemetry_frame_t, applied_fan_duty)    == 22,
               "telem applied_fan_duty must be at byte 22");
_Static_assert(offsetof(bypass_telemetry_frame_t, chksum)       == 23, "telem chksum must be at byte 23");

/* The duty domain as the WIRE states it: percent, and small enough to be one byte. The producer's
   own ceiling is ACTUATOR_DUTY_MAX_PERCENT in hw_actuators.h, which hw_actuators_apply() enforces
   before it stores the value the readback bytes are taken from, so a command above 100 clamps to 100
   instead of wrapping through 255. This header cannot include the driver header (the driver includes
   this one), so the two constants are tied by a _Static_assert in main.c, where both are visible;
   widening the driver's ceiling without widening the wire is a compile error there, not a silent
   byte-sized lie. */
#define BYPASS_TELEM_DUTY_MAX_PERCENT 100u

/**
 * @brief Calculate XOR checksum over byte buffer
 */
static inline uint8_t bypass_calc_xor_checksum(const uint8_t *data, size_t len) {
    uint8_t c = 0u;
    for (size_t i = 0u; i < len; i++) {
        c ^= data[i];
    }
    return c;
}

#ifdef __cplusplus
}
#endif

#endif /* BYPASS_PROTO_H */
