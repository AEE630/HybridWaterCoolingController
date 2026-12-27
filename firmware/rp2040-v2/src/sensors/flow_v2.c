#include "flow_v2.h"

uint32_t flow_v2_min_interval(uint32_t k_ppl, uint32_t target_ml_min)
{
    if (!k_ppl || !target_ml_min) return 0;
    /* Preserve the legacy spacing at K450. Denser meters need a shorter gate for
     * the same flow. Bound the supported interrupt rate at 500 accepted edges/s. */
    uint32_t interval = FLOW_EDGE_MIN_INTERVAL_US * FLOW_PULSES_PER_LITRE / k_ppl;
    if (interval > FLOW_EDGE_MIN_INTERVAL_US) interval = FLOW_EDGE_MIN_INTERVAL_US;
    if (interval < 2000u) interval = 2000u;
    const uint64_t pulses = (uint64_t)k_ppl * target_ml_min;
    const uint64_t us_per_min_ml_per_l = 60000000000ull;
    if (pulses > us_per_min_ml_per_l / interval ||
        pulses < us_per_min_ml_per_l / FLOW_ZERO_CAP_US) return 0;
    return interval;
}

void flow_v2_capture_edge(volatile flow_v2_capture_t *capture, uint32_t now_us)
{
    if (!capture->min_interval_us || capture->overrange) return;
    if (capture->seen && now_us - capture->last_raw_us < capture->min_interval_us) {
        capture->clean_intervals = 0;
        if (++capture->short_intervals >= FLOW_PLAUS_CONFIRM) {
            capture->overrange = true;
            return;
        }
    } else if (capture->short_intervals && ++capture->clean_intervals >= FLOW_PLAUS_CONFIRM) {
        capture->short_intervals = 0;
    }
    capture->last_raw_us = now_us;
    if (capture->seen && now_us - capture->last_accepted_us < capture->min_interval_us) return;
    capture->seen = true;
    capture->last_accepted_us = now_us;
    capture->stamps[capture->count & (FLOW_TS_RING - 1u)] = now_us;
    ++capture->count;
}

bool flow_v2_refresh_due(const flow_v2_meter_t *meter, uint32_t captured, uint32_t now_ms,
                         uint32_t max_age_ms)
{
    return captured != meter->processed && meter->sample.quality == V2_VALID &&
           now_ms - meter->sample.sampled_ms >= max_age_ms;
}

void flow_v2_snapshot(volatile flow_v2_capture_t *capture, flow_v2_capture_t *snapshot)
{
    *snapshot = *capture;
    if (capture->overrange) {
        *capture = (flow_v2_capture_t){.min_interval_us = snapshot->min_interval_us};
    }
}

void flow_v2_reset(flow_v2_meter_t *meter, uint8_t quality)
{
    /* Discard period history while keeping the last real sample's identity and age. */
    *meter = (flow_v2_meter_t){.sample = {
        .seq = meter->sample.seq, .sampled_ms = meter->sample.sampled_ms, .quality = quality,
    }};
}

void flow_v2_estimate(flow_v2_meter_t *meter, const flow_v2_capture_t *snapshot,
                      uint32_t now_ms, uint32_t now_us)
{
    if (snapshot->overrange || !snapshot->min_interval_us) {
        flow_v2_reset(meter, V2_UNAVAILABLE);
        return;
    }
    const bool new_edges = snapshot->count != meter->processed;
    flow_period_ingest(&meter->period, snapshot->stamps, snapshot->count, &meter->processed);
    const uint32_t silence_us = now_us - snapshot->last_accepted_us;
    const uint16_t display = flow_period_publish(&meter->period, silence_us);
    const uint32_t previous = meter->sample.seq;
    flow_v2_publish(&meter->sample, &meter->period, display, new_edges, now_ms, silence_us);
    if (previous != meter->sample.seq) meter->sample.edge_us = snapshot->last_accepted_us;
}

void flow_v2_publish(flow_v2_sample_t *sample, const flow_period_t *period,
                     uint16_t display_x100, bool new_edges, uint32_t now_ms, uint32_t silence_us)
{
    const bool fresh_period = period->hat_us != 0 && !period->pending &&
        silence_us <= flow_hold_us(period->hat_us);
    if (fresh_period && new_edges) {
        sample->sampled_ms = now_ms - silence_us / 1000u;
        sample->measured_x100 = display_x100;
        if (++sample->seq == 0) sample->seq = 1;
    }
    sample->display_x100 = display_x100;
    if (display_x100 != 0) {
        sample->quality = fresh_period && sample->seq ? V2_VALID : V2_DISPLAY_ESTIMATE;
    } else {
        sample->quality = sample->seq == 0 ? V2_WAITING : V2_EXPIRED;
    }
}

v2_flow_t flow_v2_reading(const flow_v2_sample_t *sample, uint32_t now_ms, uint32_t flow_k_ppl)
{
    return flow_v2_reading_bounded(sample, now_ms, flow_k_ppl, V2_FLOW_MAX_AGE_MS);
}

v2_flow_t flow_v2_reading_bounded(const flow_v2_sample_t *sample, uint32_t now_ms,
                                 uint32_t flow_k_ppl, uint32_t stop_ms)
{
    const uint32_t age = sample->seq == 0 ? UINT32_MAX : now_ms - sample->sampled_ms;
    const uint32_t uncalibrated = sample->quality == V2_VALID ? sample->measured_x100 : sample->display_x100;
    uint8_t quality = sample->quality;
    if (flow_k_ppl == 0) quality = V2_UNAVAILABLE;
    else if (quality == V2_VALID && age > stop_ms) quality = V2_EXPIRED;

    return (v2_flow_t){
        .ml_min = flow_k_ppl == 0 ? 0 : (uncalibrated * 10u * FLOW_PULSES_PER_LITRE + flow_k_ppl / 2u) / flow_k_ppl,
        .quality = quality,
        .age_ms = age,
        .seq = sample->seq,
        .edge_us = sample->edge_us,
    };
}
