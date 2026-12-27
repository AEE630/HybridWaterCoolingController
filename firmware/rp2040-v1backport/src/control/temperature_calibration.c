#include "controller_v2_internal.h"

#include <math.h>
#include <string.h>

enum {
    SETTLE_MS = 30000u,
    COLLECTION_LIMIT_MS = 4u * 60u * 60u * 1000u,
    MIN_SAMPLES = 120u,
    MIN_BIN_SAMPLES = 4u,
    MAX_BIN_SAMPLES = 64u,
    MIN_BINS = 12u,
    MIN_SPAN_BINS = 15u,
    MAX_BIN_GAP = 3u,
    MAX_RAW = 8500,
    MAX_DELTA = 300,
    MAX_RMSE = 25,
    MAX_COLD_TARGET = 6900,
    RATE_POINT_MS = 10000,
    RATE_MAX_SAMPLE_GAP_MS = 5000,
    RATE_LIMIT_CENTI_C_PER_MIN = 60,
    CURVE_CENTER = 4000,
    CURVE_SCALE = 4000,
    COEFFICIENT_SCALE = 100,
};

bool v2_calibration_probes_bound(const v2_config_t *config)
{
    for (unsigned i = 0; i < V2_CALIBRATION_PROBE_COUNT; ++i) {
        if (config->probe_rom[i][0] != 0x28u) {
            return false;
        }
    }
    return true;
}

static double coordinate(double raw)
{
    return (raw - CURVE_CENTER) / CURVE_SCALE;
}

static double evaluate(const v2_temperature_curve_t *curve, double x)
{
    const int32_t *a = curve->coefficient;
    return ((a[2] * x + a[1]) * x + a[0]) / COEFFICIENT_SCALE;
}

static bool valid_curve(const v2_temperature_curve_t *curve)
{
    if (curve->raw_max - curve->raw_min < 1200 || curve->raw_min < 0 ||
        curve->raw_max > MAX_RAW || curve->rmse_centi_c > MAX_RMSE) {
        return false;
    }
    const double low = coordinate(curve->raw_min);
    const double high = coordinate(curve->raw_max);
    const double intercept = curve->coefficient[1];
    const double gradient = 2.0 * curve->coefficient[2];
    /* Bound correction and the slope of the corrected thermometer. */
    if (fabs(evaluate(curve, low)) > MAX_DELTA || fabs(evaluate(curve, high)) > MAX_DELTA ||
        fabs(intercept + gradient * low) > 0.2 * CURVE_SCALE * COEFFICIENT_SCALE ||
        fabs(intercept + gradient * high) > 0.2 * CURVE_SCALE * COEFFICIENT_SCALE) {
        return false;
    }
    if (gradient == 0.0) {
        return true;
    }
    const double vertex = -intercept / gradient;
    return vertex <= low || vertex >= high || fabs(evaluate(curve, vertex)) <= MAX_DELTA;
}

bool v2_temperature_curves_valid(const v2_record_t *record)
{
    const v2_temperature_curve_t *a = &record->water_curve[0];
    const v2_temperature_curve_t *b = &record->water_curve[1];
    if (a->raw_max == 0 && b->raw_max == 0) {
        return true;
    }
    return record->config.revision != 0 && v2_calibration_probes_bound(&record->config) &&
        valid_curve(a) && valid_curve(b);
}

int32_t v2_water_temperature(const v2_temperature_curve_t *curve, int16_t raw)
{
    const int32_t bounded = raw < curve->raw_min ? curve->raw_min :
                            raw > curve->raw_max ? curve->raw_max : raw;
    const int32_t x = bounded - CURVE_CENTER;
    const int32_t *a = curve->coefficient;
    const int64_t numerator = ((int64_t)a[2] * x + (int64_t)a[1] * CURVE_SCALE) * x +
        (int64_t)a[0] * CURVE_SCALE * CURVE_SCALE;
    const int64_t divisor = (int64_t)CURVE_SCALE * CURVE_SCALE * COEFFICIENT_SCALE;
    return raw + (int32_t)((numerator + (numerator < 0 ? -divisor / 2 : divisor / 2)) / divisor);
}

static bool sample_is_usable(const v2_temp_t *sample)
{
    return sample->quality == V2_VALID && sample->seq != 0 &&
        sample->age_ms <= V2_TEMP_MAX_AGE_MS && sample->value >= 0 && sample->value <= MAX_RAW;
}

static bool slow_bath_change(v2_temperature_calibration_t *calibration,
                             uint32_t now_ms, int16_t reference)
{
    if (now_ms - calibration->last_observed_ms > RATE_MAX_SAMPLE_GAP_MS) {
        calibration->rate_count = 0;
        calibration->next_rate_point = 0;
    }
    calibration->last_observed_ms = now_ms;
    const unsigned next = calibration->next_rate_point;
    const unsigned previous = (next + V2_CALIBRATION_RATE_POINTS - 1u) % V2_CALIBRATION_RATE_POINTS;
    const bool full = calibration->rate_count == V2_CALIBRATION_RATE_POINTS;
    bool slow = false;
    if (full) {
        const v2_cooling_rate_point_t oldest = calibration->rate_points[next];
        const uint32_t elapsed = now_ms - oldest.at_ms;
        const int32_t change = reference - oldest.reference;
        const uint32_t magnitude = (uint32_t)(change < 0 ? -change : change);
        slow = magnitude * 60000u <= elapsed * RATE_LIMIT_CENTI_C_PER_MIN;
    }
    if (calibration->rate_count == 0 || now_ms - calibration->rate_points[previous].at_ms >= RATE_POINT_MS) {
        calibration->rate_points[next] = (v2_cooling_rate_point_t){now_ms, reference};
        calibration->next_rate_point = (uint8_t)((next + 1u) % V2_CALIBRATION_RATE_POINTS);
        if (!full) {
            ++calibration->rate_count;
        }
    }
    return slow;
}

void v2_calibration_sample(controller_v2_t *c)
{
    v2_temperature_calibration_t *calibration = &c->temperature_calibration;
    if (!calibration->collecting) {
        return;
    }
    const uint32_t elapsed = c->now_ms - calibration->started_ms;
    if (elapsed >= COLLECTION_LIMIT_MS || c->status.output_state != V2_OUTPUT_STOPPED ||
        !v2_maintenance_stopped(c)) {
        calibration->collecting = false;
        return;
    }
    if (elapsed < SETTLE_MS + V2_TEMP_MAX_AGE_MS) {
        return;
    }
    const uint32_t *batches = c->inputs.temperature_batch;
    if (batches[0] == 0 || batches[0] == calibration->last_batch ||
        batches[0] != batches[1] || batches[0] != batches[2]) {
        return;
    }
    calibration->last_batch = batches[0];
    const v2_temp_t *raw = c->inputs.temperature;
    for (unsigned i = 0; i < V2_CALIBRATION_PROBE_COUNT; ++i) {
        if (!sample_is_usable(&raw[i])) {
            return;
        }
    }
    const int32_t reference = raw[V2_TEMP_AMBIENT_PROBE].value +
        c->record.config.temperature_offset_centi_c[V2_TEMP_AMBIENT_PROBE];
    if (reference < 0 || reference > MAX_RAW) {
        return;
    }
    calibration->slow_cooling = slow_bath_change(calibration, c->now_ms, (int16_t)reference);
    if (!calibration->slow_cooling ||
        (calibration->samples && reference > calibration->coldest_reference + 100)) {
        return;
    }
    int32_t delta[V2_WATER_PROBE_COUNT];
    for (unsigned i = 0; i < V2_WATER_PROBE_COUNT; ++i) {
        delta[i] = reference - raw[i].value;
        if (delta[i] < -MAX_DELTA || delta[i] > MAX_DELTA) {
            return;
        }
    }
    v2_temperature_bin_t *bin = &calibration->bins[reference / 100];
    if (bin->count && reference <= calibration->cold_target &&
        bin->reference_min > calibration->cold_target) {
        /* Reserve this bin for the requested low end. Earlier samples in
         * the bin may have filled the quota before ever reaching it. */
        calibration->samples -= bin->count;
        memset(bin, 0, sizeof(*bin));
    }
    if (bin->count >= MAX_BIN_SAMPLES) {
        return;
    }
    if (!calibration->samples || reference < calibration->coldest_reference) {
        calibration->coldest_reference = (int16_t)reference;
    }
    if (!bin->count || reference < bin->reference_min) {
        bin->reference_min = (int16_t)reference;
    }
    for (unsigned i = 0; i < V2_WATER_PROBE_COUNT; ++i) {
        v2_temperature_bin_channel_t *channel = &bin->channel[i];
        if (!bin->count || raw[i].value < channel->raw_min) {
            channel->raw_min = raw[i].value;
        }
        if (!bin->count || raw[i].value > channel->raw_max) {
            channel->raw_max = raw[i].value;
        }
        if (bin->count % 2u == 0) {
            channel->train_raw += raw[i].value;
            channel->train_delta += delta[i];
        } else {
            const int64_t x = (int32_t)raw[i].value - CURVE_CENTER;
            const int64_t x2 = x * x;
            channel->check_power[0] += x;
            channel->check_power[1] += x2;
            channel->check_power[2] += x2 * x;
            channel->check_power[3] += x2 * x2;
            channel->check_cross[0] += x * delta[i];
            channel->check_cross[1] += x2 * delta[i];
            channel->check_delta += delta[i];
            channel->check_delta_squared += (uint32_t)(delta[i] * delta[i]);
        }
    }
    ++bin->count;
    ++calibration->samples;
}

v2_calibration_progress_t v2_calibration_status(const controller_v2_t *c)
{
    const v2_temperature_calibration_t *calibration = &c->temperature_calibration;
    v2_calibration_progress_t progress = {0};
    if (v2_calibration_probes_bound(&c->record.config)) {
        progress.flags |= V2_CALIBRATION_BOUND;
    }
    if (c->record.water_curve[0].raw_max != 0) {
        progress.flags |= V2_CALIBRATION_SAVED;
    }
    if (!calibration->collecting) {
        return progress;
    }
    progress.flags |= V2_CALIBRATION_COLLECTING;
    if (c->now_ms - calibration->started_ms < SETTLE_MS + V2_TEMP_MAX_AGE_MS) {
        progress.flags |= V2_CALIBRATION_SETTLING;
    } else if (!calibration->slow_cooling ||
               c->now_ms - calibration->last_observed_ms > RATE_MAX_SAMPLE_GAP_MS) {
        progress.flags |= V2_CALIBRATION_WAITING_FOR_SLOW_COOLING;
    }
    bool contiguous = true;
    for (uint8_t i = 0; i < V2_TEMPERATURE_CALIBRATION_BINS; ++i) {
        if (calibration->bins[i].count < MIN_BIN_SAMPLES) {
            continue;
        }
        if (progress.bins == 0) {
            progress.cold_bin = i;
        } else if (i - progress.hot_bin > (int)MAX_BIN_GAP) {
            contiguous = false;
        }
        progress.hot_bin = i;
        ++progress.bins;
        progress.samples += calibration->bins[i].count;
    }
    if (progress.samples >= MIN_SAMPLES && progress.bins >= MIN_BINS && contiguous &&
        progress.hot_bin - progress.cold_bin >= (int)MIN_SPAN_BINS &&
        calibration->bins[progress.cold_bin].reference_min <= calibration->cold_target) {
        progress.flags |= V2_CALIBRATION_READY;
    }
    return progress;
}

static bool solve(double m[3][4], int32_t coefficient[3])
{
    /* Least squares with partial pivoting on the 3-by-3 normal equations. */
    for (unsigned column = 0; column < 3; ++column) {
        unsigned pivot = column;
        for (unsigned row = column + 1; row < 3; ++row) {
            if (fabs(m[row][column]) > fabs(m[pivot][column])) {
                pivot = row;
            }
        }
        const double divisor = m[pivot][column];
        if (fabs(divisor) < 1e-9) {
            return false;
        }
        for (unsigned j = column; j < 4; ++j) {
            const double value = m[pivot][j];
            m[pivot][j] = m[column][j];
            m[column][j] = value / divisor;
        }
        for (unsigned row = 0; row < 3; ++row) {
            if (row != column) {
                const double factor = m[row][column];
                for (unsigned j = column; j < 4; ++j) {
                    m[row][j] -= factor * m[column][j];
                }
            }
        }
    }
    for (unsigned i = 0; i < 3; ++i) {
        const double value = m[i][3] * COEFFICIENT_SCALE;
        if (!isfinite(value) || fabs(value) > 1000000.0) {
            return false;
        }
        coefficient[i] = (int32_t)(value + (value < 0 ? -0.5 : 0.5));
    }
    return true;
}

static double validation_mean_square(const v2_temperature_bin_channel_t *data, unsigned n,
                                     const v2_temperature_curve_t *curve)
{
    /* Expand the squared residual of each held-out sample using its moments.
     * These samples are all inside the measured raw range of the curve. */
    const double a = (double)curve->coefficient[0] / COEFFICIENT_SCALE;
    const double b = (double)curve->coefficient[1] / (COEFFICIENT_SCALE * (double)CURVE_SCALE);
    const double d = (double)curve->coefficient[2] /
        (COEFFICIENT_SCALE * (double)CURVE_SCALE * CURVE_SCALE);
    const double predicted_square_sum = a * a * n + 2 * a * b * data->check_power[0] +
        (b * b + 2 * a * d) * data->check_power[1] +
        2 * b * d * data->check_power[2] + d * d * data->check_power[3];
    const double product_sum = a * data->check_delta + b * data->check_cross[0] +
        d * data->check_cross[1];
    return (data->check_delta_squared - 2 * product_sum + predicted_square_sum) / n;
}

static bool fit_curve(const v2_temperature_calibration_t *calibration, unsigned channel,
                      v2_temperature_curve_t *curve)
{
    double m[3][4] = {{0}};
    *curve = (v2_temperature_curve_t){.raw_min = MAX_RAW};
    for (unsigned i = 0; i < V2_TEMPERATURE_CALIBRATION_BINS; ++i) {
        const v2_temperature_bin_t *bin = &calibration->bins[i];
        if (bin->count < MIN_BIN_SAMPLES) {
            continue;
        }
        const unsigned n = (bin->count + 1u) / 2u;
        const v2_temperature_bin_channel_t *data = &bin->channel[channel];
        if (data->raw_min < curve->raw_min) {
            curve->raw_min = data->raw_min;
        }
        if (data->raw_max > curve->raw_max) {
            curve->raw_max = data->raw_max;
        }
        const double x = coordinate((double)data->train_raw / n);
        const double y = (double)data->train_delta / n;
        const double basis[] = {1.0, x, x * x};
        for (unsigned row = 0; row < 3; ++row) {
            for (unsigned column = 0; column < 3; ++column) {
                m[row][column] += basis[row] * basis[column];
            }
            m[row][3] += basis[row] * y;
        }
    }
    if (!solve(m, curve->coefficient) || !valid_curve(curve)) {
        return false;
    }
    double mean_square = 0;
    unsigned bins = 0;
    for (unsigned i = 0; i < V2_TEMPERATURE_CALIBRATION_BINS; ++i) {
        const v2_temperature_bin_t *bin = &calibration->bins[i];
        if (bin->count < MIN_BIN_SAMPLES) {
            continue;
        }
        mean_square += validation_mean_square(&bin->channel[channel], bin->count / 2u, curve);
        ++bins;
    }
    mean_square /= bins;
    if (mean_square > MAX_RMSE * MAX_RMSE) {
        return false;
    }
    curve->rmse_centi_c = (uint16_t)(sqrt(fmax(0.0, mean_square)) + 0.5);
    return true;
}

v2_result_t v2_calibration_command(controller_v2_t *c, uint8_t action, uint32_t revision,
                                  uint16_t cold_target)
{
    v2_temperature_calibration_t *calibration = &c->temperature_calibration;
    if (action < V2_CALIBRATION_BEGIN || action > V2_CALIBRATION_RESET ||
        (action == V2_CALIBRATION_BEGIN ? cold_target > MAX_COLD_TARGET : cold_target != 0)) {
        return V2_BAD_PAYLOAD;
    }
    if (revision != c->record.config.revision) {
        return V2_CONFIG_CONFLICT;
    }
    if (action == V2_CALIBRATION_CANCEL) {
        calibration->collecting = false;
        return V2_OK;
    }
    if (c->status.output_state != V2_OUTPUT_STOPPED || !v2_maintenance_stopped(c) ||
        revision == 0 || revision == UINT32_MAX ||
        !v2_calibration_probes_bound(&c->record.config)) {
        return V2_STATE_BLOCKED;
    }
    if (action == V2_CALIBRATION_BEGIN) {
        if (calibration->collecting || c->storage_error) {
            return V2_STATE_BLOCKED;
        }
        memset(calibration, 0, sizeof(*calibration));
        calibration->started_ms = c->now_ms;
        calibration->cold_target = cold_target;
        calibration->collecting = true;
        return V2_OK;
    }

    v2_record_t candidate = c->record;
    if (action == V2_CALIBRATION_SAVE) {
        if (!(v2_calibration_status(c).flags & V2_CALIBRATION_READY)) {
            return V2_CALIBRATION_NEEDS_SAMPLES;
        }
        for (unsigned i = 0; i < V2_WATER_PROBE_COUNT; ++i) {
            if (!fit_curve(calibration, i, &candidate.water_curve[i])) {
                return V2_CALIBRATION_BAD_FIT;
            }
        }
    } else {
        if (calibration->collecting || candidate.water_curve[0].raw_max == 0) {
            return V2_STATE_BLOCKED;
        }
        memset(candidate.water_curve, 0, sizeof(candidate.water_curve));
    }
    ++candidate.config.revision;
    if (!v2_persist_record(c, &candidate)) {
        return V2_SAVE_FAILED;
    }
    calibration->collecting = false;
    return V2_OK;
}
