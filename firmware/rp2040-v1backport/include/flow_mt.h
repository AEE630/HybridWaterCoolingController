/* Shared arithmetic for the standalone RP2040 builds. Only the main loop estimates flow. */
#ifndef FLOW_MT_H
#define FLOW_MT_H

#include <stdbool.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Legacy wire units are 0.01 L/min at K450. v2 applies its configured K at readout. */
#define FLOW_PULSES_PER_LITRE     450u
#define FLOW_NUM_X100             6000000000ULL
#define FLOW_X100_MAX             65535u
#define FLOW_WINDOW_MIN_MS        200u
#define FLOW_EDGE_MIN_INTERVAL_US 5000u
#define FLOW_TS_RING              16u
#define FLOW_PLAUS_CONFIRM        3u
#define FLOW_PLAUSIBLE_MAX_X100   400u

#define FLOW_HOLD_MIN_US          400000u
#define FLOW_HOLD_MULT_NUM        5u
#define FLOW_HOLD_MULT_DEN        4u
#define FLOW_HOLD_CAP_US          3000000u
#define FLOW_ZERO_MIN_US          4000000u
#define FLOW_ZERO_MULT_NUM        5u
#define FLOW_ZERO_MULT_DEN        2u
#define FLOW_ZERO_CAP_US          10000000u

typedef struct {
    uint32_t hat_us;       /* rounded mean for timeouts, not control eligibility */
    uint32_t span_us;      /* elapsed time across whole intervals */
    uint32_t stall_us;     /* longest pending gap limits display until a rate is confirmed */
    uint8_t intervals;
    uint8_t stamps;        /* usable timestamps since startup or loss of signal */
    bool pending;          /* unconfirmed change or exact mean above the control limit */
} flow_period_t;

uint16_t flow_rate_x100(uint32_t intervals, uint32_t dt_us);
uint16_t flow_rate_round_x100(uint32_t intervals, uint32_t dt_us);
uint32_t flow_hold_us(uint32_t hat_us);
uint32_t flow_zero_us(uint32_t hat_us);
uint16_t flow_decay2_x100(uint32_t silence_us, uint16_t meas_x100, uint32_t hold_us,
                          uint32_t zero_us);
bool flow_edge_accepts(uint32_t now_us, uint32_t last_us, bool seen);
void flow_period_ingest(flow_period_t *p, const uint32_t *ts, uint32_t total, uint32_t *processed);
uint16_t flow_period_publish(flow_period_t *p, uint32_t silence_us);

#ifdef __cplusplus
}
#endif
#endif
