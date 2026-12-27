#ifndef HWCC_FLOW_V2_H
#define HWCC_FLOW_V2_H

#include "controller_v2.h"
#include "flow_mt.h"

typedef struct {
    uint32_t seq;
    uint32_t sampled_ms;
    uint32_t edge_us;
    uint16_t measured_x100;
    uint16_t display_x100;
    uint8_t quality;
} flow_v2_sample_t;

typedef struct {
    uint32_t min_interval_us;
    uint32_t last_raw_us;
    uint8_t short_intervals;
    uint8_t clean_intervals;
    bool overrange;
    bool seen;
    uint32_t stamps[FLOW_TS_RING];
    uint32_t count;
    uint32_t last_accepted_us;
} flow_v2_capture_t;

typedef struct {
    flow_period_t period;
    flow_v2_sample_t sample;
    uint32_t processed;
} flow_v2_meter_t;

/* Returns zero if the configured target is outside the estimator's period range. */
uint32_t flow_v2_min_interval(uint32_t k_ppl, uint32_t target_ml_min);
void flow_v2_capture_edge(volatile flow_v2_capture_t *capture, uint32_t now_us);
/* Process pending edges before reporting a previously valid sample as expired. */
bool flow_v2_refresh_due(const flow_v2_meter_t *meter, uint32_t captured, uint32_t now_ms,
                         uint32_t max_age_ms);
/* Snapshot and clear a failed capture with interrupts masked; estimate after unmasking. */
void flow_v2_snapshot(volatile flow_v2_capture_t *capture, flow_v2_capture_t *snapshot);
void flow_v2_reset(flow_v2_meter_t *meter, uint8_t quality);
void flow_v2_estimate(flow_v2_meter_t *meter, const flow_v2_capture_t *snapshot,
                      uint32_t now_ms, uint32_t now_us);

void flow_v2_publish(flow_v2_sample_t *sample, const flow_period_t *period,
                     uint16_t display_x100, bool new_edges, uint32_t now_ms, uint32_t silence_us);
v2_flow_t flow_v2_reading(const flow_v2_sample_t *sample, uint32_t now_ms, uint32_t flow_k_ppl);
v2_flow_t flow_v2_reading_bounded(const flow_v2_sample_t *sample, uint32_t now_ms,
                                 uint32_t flow_k_ppl, uint32_t stop_ms);

#endif
