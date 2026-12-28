#include "../control/controller_v2_internal.h"

#include "firmware_version.h"

#include <limits.h>
#include <string.h>

#define HELLO_INTERVAL_MS 250u
#define TELEMETRY_INTERVAL_MS 20u
#define V2_TELEMETRY_SIZE 108u

static uint64_t read_le(const uint8_t *bytes, size_t length)
{
    uint64_t result = 0;
    while (length > 0) {
        result = (result << 8) | bytes[--length];
    }
    return result;
}

static int16_t read_i16(const uint8_t *bytes)
{
    const int32_t value = (int32_t)read_le(bytes, 2);
    return (int16_t)(value <= INT16_MAX ? value : value - 65536);
}

static void append_le(uint8_t **cursor, uint64_t value, size_t length)
{
    for (size_t i = 0; i < length; ++i) {
        *(*cursor)++ = (uint8_t)value;
        value >>= 8;
    }
}

void v2_config_encode(const v2_config_t *config, uint8_t bytes[V2_CONFIG_SIZE])
{
    uint8_t *p = bytes;
    append_le(&p, config->revision, 4);
    append_le(&p, config->flow_target_ml_min, 4);
    append_le(&p, config->flow_k_ppl, 4);
    *p++ = config->ambient_preferred;
    for (size_t i = 0; i < V2_TEMPERATURE_COUNT; ++i) {
        append_le(&p, (uint16_t)config->temperature_offset_centi_c[i], 2);
    }
    memcpy(p, config->probe_rom, sizeof(config->probe_rom));
}

void v2_config_decode(v2_config_t *config, const uint8_t bytes[V2_CONFIG_SIZE])
{
    *config = (v2_config_t){
        .revision = (uint32_t)read_le(bytes, 4),
        .flow_target_ml_min = (uint32_t)read_le(bytes + 4, 4),
        .flow_k_ppl = (uint32_t)read_le(bytes + 8, 4),
        .ambient_preferred = bytes[12],
    };
    for (size_t i = 0; i < V2_TEMPERATURE_COUNT; ++i) {
        config->temperature_offset_centi_c[i] = read_i16(bytes + 13 + 2 * i);
    }
    memcpy(config->probe_rom, bytes + 23, sizeof(config->probe_rom));
}

void v2_tuning_encode(const v2_tuning_t *t, uint8_t bytes[V2_TUNING_SIZE])
{
    uint8_t *p = bytes;
    for (unsigned i = 0; i < 4; ++i) append_le(&p, t->gains[i], 2);
    append_le(&p, t->fan_target_centi_c, 2);
    for (unsigned i = 0; i < 2; ++i) *p++ = t->minimum[i];
    for (unsigned i = 0; i < 2; ++i) *p++ = t->maximum[i];
    for (unsigned i = 0; i < 2; ++i) append_le(&p, t->rise_pct_s[i], 2);
    for (unsigned i = 0; i < 2; ++i) append_le(&p, t->fall_pct_s[i], 2);
    append_le(&p, t->flow_stop_ms, 2);
    *p++ = t->water_count;
    for (unsigned i = 0; i < V2_WATER_POINTS; ++i) {
        const v2_water_point_t point = i < t->water_count ? t->water[i] : (v2_water_point_t){0};
        append_le(&p, point.temperature_centi_c, 2);
        *p++ = point.floor[0];
        *p++ = point.floor[1];
    }
    *p++ = t->fan_start_duty;
    *p++ = t->fan_fault_duty;
    *p++ = t->fan_retries;
    append_le(&p, t->fan_spinup_ms, 2);
    append_le(&p, t->fan_retry_ms, 2);
}

static uint16_t take_u16(const uint8_t **p)
{
    const uint16_t value = (uint16_t)read_le(*p, 2);
    *p += 2;
    return value;
}

void v2_tuning_decode(v2_tuning_t *t, const uint8_t bytes[V2_TUNING_SIZE])
{
    const uint8_t *p = bytes;
    *t = (v2_tuning_t){0};
    for (unsigned i = 0; i < 4; ++i) t->gains[i] = take_u16(&p);
    t->fan_target_centi_c = take_u16(&p);
    for (unsigned i = 0; i < 2; ++i) t->minimum[i] = *p++;
    for (unsigned i = 0; i < 2; ++i) t->maximum[i] = *p++;
    for (unsigned i = 0; i < 2; ++i) t->rise_pct_s[i] = take_u16(&p);
    for (unsigned i = 0; i < 2; ++i) t->fall_pct_s[i] = take_u16(&p);
    t->flow_stop_ms = take_u16(&p);
    t->water_count = *p++;
    for (unsigned i = 0; i < V2_WATER_POINTS; ++i) {
        t->water[i].temperature_centi_c = take_u16(&p);
        t->water[i].floor[0] = *p++;
        t->water[i].floor[1] = *p++;
    }
    t->fan_start_duty = *p++;
    t->fan_fault_duty = *p++;
    t->fan_retries = *p++;
    t->fan_spinup_ms = take_u16(&p);
    t->fan_retry_ms = take_u16(&p);
}

static void clear_session(controller_v2_t *c)
{
    v2_revoke(c);
    c->session_id = 0;
    c->write_allowed = false;
    c->temperature_calibration.collecting = false;
    c->outgoing_seq = 0;
    c->last_request_seq = 0;
    c->grant_counter = 0;
    c->next_telemetry = 0;
    memset(c->telemetry, 0, sizeof(c->telemetry));
    c->reply_pending = false;
    c->stop_reply_pending = false;
    c->publish_pending = true;
}

static void renew_nonce(controller_v2_t *c)
{
    const uint64_t old = c->hello_nonce;
    for (unsigned n = 0; c->ops.nonce && n < 4u; ++n) {
        const uint64_t candidate = c->ops.nonce(c->ops.context);
        if (candidate && candidate != old) {
            c->hello_nonce = candidate;
            return;
        }
    }
    /* A board with broken entropy has no usable new handshake. */
    c->hello_nonce = 0;
}

static void restart_handshake(controller_v2_t *c)
{
    clear_session(c);
    renew_nonce(c);
}

void controller_v2_link(controller_v2_t *c, bool connected)
{
    if (c->connected == connected) {
        return;
    }
    c->connected = connected;
    clear_session(c);
    if (connected) {
        renew_nonce(c);
    }
}

static bool send_frame(controller_v2_t *c, uint8_t kind, uint64_t session, uint32_t seq,
                       const uint8_t *payload, uint16_t size)
{
    const usb_cdc_frame_t frame = {
        .major = USB_CDC_MAJOR_VERSION,
        .minor = USB_CDC_MINOR_VERSION,
        .kind = kind,
        .session_id = session,
        .seq = seq,
        .payload_len = size,
        .payload = payload,
    };
    return c->ops.send && c->ops.send(c->ops.context, &frame);
}

static bool send_sequenced(controller_v2_t *c, uint8_t kind, const uint8_t *data, uint16_t size)
{
    if (c->session_id == 0) {
        return false;
    }
    if (c->outgoing_seq >= UINT32_MAX - 1u) {
        restart_handshake(c);
        return false;
    }
    if (!send_frame(c, kind, c->session_id, c->outgoing_seq + 1u, data, size)) {
        return false;
    }
    ++c->outgoing_seq;
    return true;
}

bool controller_v2_diagnostic(controller_v2_t *c, const char *message)
{
    if (!message || c->reply_pending) {
        return false;
    }
    const size_t size = strlen(message);
    return size <= USB_CDC_MAX_PAYLOAD_SIZE &&
           send_sequenced(c, V2_DIAGNOSTIC, (const uint8_t *)message, (uint16_t)size);
}

static void ack(controller_v2_t *c, v2_result_t result, uint32_t grant);

static void try_reply(controller_v2_t *c)
{
    /* Retries share the same pending STOP. Only acknowledge a durable cut. */
    if (c->stop_reply_pending) {
        if (c->stopping) return;
        ack(c, c->storage_error ? V2_SAVE_FAILED : V2_OK, 0);
        c->stop_reply_pending = false;
    }
    if (c->reply_pending && send_sequenced(c, c->reply_kind, c->reply_payload, c->reply_size)) {
        c->reply_pending = false;
    }
}

static uint16_t encode_telemetry(const controller_v2_t *c, uint8_t bytes[V2_TELEMETRY_SIZE])
{
    const v2_status_t *s = &c->status;
    const v2_inputs_t *inputs = &c->inputs;
    uint8_t *p = bytes;
    append_le(&p, c->now_ms, 4);
    *p++ = s->mode;
    *p++ = s->output_state;
    append_le(&p, s->flags & 0xffu, 2);
    append_le(&p, c->grant_id, 4);
    append_le(&p, c->record.config.revision, 4);
    memcpy(p, s->applied.duty, sizeof(s->applied.duty));
    p += sizeof(s->applied.duty);
    *p++ = s->applied.switches;
    for (size_t i = 0; i < 3; ++i) {
        append_le(&p, inputs->rpm[i], 2);
    }
    *p++ = inputs->rpm_valid & 7u;
    append_le(&p, (uint32_t)inputs->current.ma, 4);
    *p++ = inputs->current.quality;
    append_le(&p, inputs->current.age_ms, 4);
    append_le(&p, inputs->flow.ml_min, 4);
    *p++ = inputs->flow.quality;
    append_le(&p, inputs->flow.age_ms, 4);
    append_le(&p, inputs->flow.seq, 4);
    for (size_t i = 0; i < V2_TEMPERATURE_COUNT; ++i) {
        const v2_temp_t *temp = &s->temperature[i];
        append_le(&p, (uint16_t)temp->value, 2);
        *p++ = temp->quality;
        append_le(&p, temp->age_ms, 4);
        append_le(&p, temp->seq, 4);
    }
    *p++ = s->ambient_preferred;
    *p++ = s->ambient_active;
    *p++ = s->pump_loop;
    *p++ = s->fan_loop;
    return (uint16_t)(p - bytes);
}

void v2_usb_service(controller_v2_t *c)
{
    if (!c->connected) {
        return;
    }
    if (c->reply_pending && !(c->stop_reply_pending && c->stopping)) {
        try_reply(c);
        return;
    }
    if (c->bootsel_pending) {
        return;
    }
    const uint32_t interval = c->session_id ? TELEMETRY_INTERVAL_MS : HELLO_INTERVAL_MS;
    if (!c->publish_pending && c->now_ms - c->publish_ms < interval) {
        return;
    }

    bool sent = false;
    if (c->session_id != 0) {
        uint8_t bytes[V2_TELEMETRY_SIZE];
        const uint16_t size = encode_telemetry(c, bytes);
        sent = send_sequenced(c, V2_TELEMETRY, bytes, size);
        if (sent) {
            c->telemetry[c->next_telemetry] = (v2_telemetry_ref_t){
                .seq = c->outgoing_seq,
                .captured_ms = c->now_ms,
                .config_revision = c->record.config.revision,
            };
            c->next_telemetry = (uint8_t)((c->next_telemetry + 1u) % V2_TELEMETRY_HISTORY);
        }
    } else if (c->device_id != 0 && c->hello_nonce != 0) {
        uint8_t bytes[18];
        uint8_t *p = bytes;
        append_le(&p, c->device_id, 8);
        append_le(&p, c->hello_nonce, 8);
        append_le(&p, V2_CONTROL_PROFILE, 2);
        sent = send_frame(c, V2_HELLO, 0, 0, bytes, sizeof(bytes));
    }
    if (sent) {
        c->publish_ms = c->now_ms;
        c->publish_pending = false;
    }
}

void controller_v2_telemetry_sent(controller_v2_t *c, uint64_t session_id, uint32_t seq)
{
    if (!session_id || session_id != c->session_id || !seq || seq > c->outgoing_seq) {
        return;
    }
    for (size_t i = 0; i < V2_TELEMETRY_HISTORY; ++i) {
        if (c->telemetry[i].seq == seq) {
            c->telemetry[i].sent = true;
            break;
        }
    }
}

static void ack(controller_v2_t *c, v2_result_t result, uint32_t grant)
{
    uint8_t *p = c->reply_payload;
    append_le(&p, c->last_request_seq, 4);
    *p++ = (uint8_t)result;
    append_le(&p, grant, 4);
    append_le(&p, c->record.config.revision, 4);
    c->reply_kind = V2_ACK;
    c->reply_size = (uint16_t)(p - c->reply_payload);
}

static void calibration_reply(controller_v2_t *c, uint32_t request_seq)
{
    const v2_calibration_progress_t progress = v2_calibration_status(c);
    uint8_t *p = c->reply_payload;
    append_le(&p, request_seq, 4);
    append_le(&p, c->record.config.revision, 4);
    *p++ = progress.flags;
    append_le(&p, progress.samples, 2);
    *p++ = progress.bins;
    *p++ = progress.cold_bin;
    *p++ = progress.hot_bin;
    append_le(&p, (progress.flags & V2_CALIBRATION_COLLECTING) ? c->temperature_calibration.cold_target : 0, 2);
    for (unsigned i = 0; i < V2_WATER_PROBE_COUNT; ++i) {
        const v2_temperature_curve_t *curve = &c->record.water_curve[i];
        append_le(&p, (uint16_t)curve->raw_min, 2);
        append_le(&p, (uint16_t)curve->raw_max, 2);
        append_le(&p, curve->rmse_centi_c, 2);
    }
    c->reply_kind = V2_TEMPERATURE_CALIBRATION;
    c->reply_size = (uint16_t)(p - c->reply_payload);
}

static void tuning_reply(controller_v2_t *c, uint32_t request_seq)
{
    uint8_t *p = c->reply_payload;
    append_le(&p, request_seq, 4);
    append_le(&p, c->record.config.revision, 4);
    *p++ = (uint8_t)(c->record.tuning_saved | (c->tuning_active ? 2u : 0u));
    *p++ = c->fan_attempts;
    *p++ = (uint8_t)(c->status.flags >> 8);
    *p++ = c->status.water_floor_valid;
    *p++ = c->status.water_floor_valid ? c->status.water_floor[0] : 0;
    *p++ = c->status.water_floor_valid ? c->status.water_floor[1] : 0;
    *p++ = c->fan_calibration.phase;
    *p++ = c->fan_calibration.runs;
    *p++ = c->fan_calibration.duty;
    *p++ = c->fan_calibration.starting;
    *p++ = c->fan_calibration.sustaining;
    v2_tuning_encode(v2_saved_tuning(c), p);
    v2_tuning_encode(controller_v2_tuning(c), p + V2_TUNING_SIZE);
    p += 2u * V2_TUNING_SIZE;
    const bool feedback_valid = c->status.automatic_feedback_valid && c->status.output_state == V2_OUTPUT_RUNNING;
    *p++ = feedback_valid ? c->status.rate_limits | 16u : 0;
    *p++ = feedback_valid ? c->status.automatic_feedback[0] : 0;
    *p = feedback_valid ? c->status.automatic_feedback[1] : 0;
    c->reply_kind = V2_TUNING;
    c->reply_size = 22u + 2u * V2_TUNING_SIZE;
}

_Static_assert(22u + 2u * V2_TUNING_SIZE <= V2_MAX_REPLY_SIZE, "tuning reply fits");

static v2_result_t dispatch_write(controller_v2_t *c, const usb_cdc_frame_t *r, uint32_t *grant)
{
    const uint8_t *p = r->payload;
    const uint16_t size = r->payload_len;
    switch (r->kind) {
    case V2_ACQUIRE_CONTROL: {
        const v2_result_t result = size == 1 ? v2_acquire(c, p[0]) : V2_BAD_PAYLOAD;
        if (result == V2_OK) {
            *grant = c->grant_id;
        }
        return result;
    }
    case V2_RELEASE_CONTROL:
        return size == 4 ? v2_release(c, (uint32_t)read_le(p, 4)) : V2_BAD_PAYLOAD;
    case V2_SET_TARGETS: {
        if (size != 16 || p[12] > 100 || p[13] > 100 || p[14] > 100 || (p[15] & ~7u)) {
            return V2_BAD_PAYLOAD;
        }
        const v2_output_t target = {{p[12], p[13], p[14]}, p[15]};
        return v2_targets(c, (uint32_t)read_le(p, 4), (uint32_t)read_le(p + 4, 4),
                          (uint32_t)read_le(p + 8, 4), &target);
    }
    case V2_STOP:
        return size == 0 ? controller_v2_stop(c) : V2_BAD_PAYLOAD;
    case V2_CLEAR_OCP:
        return size == 0 ? controller_v2_clear_ocp(c) : V2_BAD_PAYLOAD;
    case V2_START:
        return size == 1 && p[0] <= 1 ? controller_v2_start(c, p[0] != 0) : V2_BAD_PAYLOAD;
    case V2_ENTER_BOOTSEL:
        return size == 0 ? controller_v2_request_bootsel(c) : V2_BAD_PAYLOAD;
    case V2_WRITE_CONFIG: {
        if (size != V2_CONFIG_SIZE) {
            return V2_BAD_PAYLOAD;
        }
        v2_config_t candidate;
        v2_config_decode(&candidate, p);
        return v2_write_config(c, &candidate);
    }
    default:
        return V2_UNDEFINED_ACTION;
    }
}

static void dispatch(controller_v2_t *c, const usb_cdc_frame_t *r)
{
    const uint8_t *data = r->payload;
    const uint16_t size = r->payload_len;
    uint32_t grant = 0;
    v2_result_t result = V2_OK;
    switch (r->kind) {
    case V2_SET_WRITE_PERMISSION:
        if (size != 1 || data[0] > 1) {
            result = V2_BAD_PAYLOAD;
        } else {
            c->write_allowed = data[0] != 0;
            if (!c->write_allowed) {
                c->temperature_calibration.collecting = false;
                v2_revoke(c);
            }
        }
        break;
    case V2_GET_CONFIG:
        if (size != 0) {
            result = V2_BAD_PAYLOAD;
        } else if (c->record.config.revision == 0) {
            result = V2_STATE_BLOCKED;
        } else {
            uint8_t *p = c->reply_payload;
            append_le(&p, r->seq, 4);
            v2_config_encode(&c->record.config, p);
            c->reply_kind = V2_CONFIG;
            c->reply_size = 4u + V2_CONFIG_SIZE;
            return;
        }
        break;
    case V2_GET_PROBE_TEMPERATURES:
    case V2_LIST_PROBES:
        if (size == 0) {
            uint8_t *p = c->reply_payload;
            append_le(&p, r->seq, 4);
            const uint8_t count = c->inputs.probe_count <= V2_MAX_PROBES
                                      ? c->inputs.probe_count : V2_MAX_PROBES;
            *p++ = count;
            const bool temperatures = r->kind == V2_GET_PROBE_TEMPERATURES;
            for (unsigned i = 0; i < count; ++i) {
                memcpy(p, c->inputs.probes[i], 8);
                p += 8;
                if (temperatures) {
                    append_le(&p, (uint16_t)c->inputs.probe_centi_c[i], 2);
                }
            }
            c->reply_kind = temperatures ? V2_PROBE_TEMPERATURES : V2_PROBES;
            c->reply_size = (uint16_t)(p - c->reply_payload);
            return;
        }
        result = V2_BAD_PAYLOAD;
        break;
    case V2_GET_POWER:
        if (size == 0) {
            const v2_power_t *power = &c->power;
            uint8_t *p = c->reply_payload;
            append_le(&p, r->seq, 4);
            *p++ = power->available | (power->high << 1) | (power->unexpected_loss << 2);
            append_le(&p, power->edge_ms, 4);
            *p++ = power->state;
            append_le(&p, power->shutdown_id, 8);
            *p++ = power->stage;
            *p++ = power->passed;
            *p++ = power->stalled;
            *p++ = power->invalid;
            *p++ = power->boot_reason;
            *p++ = power->stop_reason;
            append_le(&p, power->last_low_ms, 4);
            for (unsigned i = 0; i < 3; ++i) append_le(&p, (uint16_t)power->delta_ma[i], 2);
            c->reply_kind = V2_POWER;
            c->reply_size = (uint16_t)(p - c->reply_payload);
            return;
        }
        result = V2_BAD_PAYLOAD;
        break;
    case V2_POWER_CONTROL:
        if (!c->write_allowed) result = V2_NO_PERMISSION;
        else if (size != 18) result = V2_BAD_PAYLOAD;
        else result = v2_power_control(c, data[0], read_le(data + 1, 8),
            (uint32_t)read_le(data + 9, 4), data[13], (uint32_t)read_le(data + 14, 4));
        break;
    case V2_GET_FIRMWARE:
        if (size == 0) {
            uint8_t *p = c->reply_payload;
            append_le(&p, r->seq, 4);
            append_le(&p, V2_FIRMWARE_MAJOR, 2);
            append_le(&p, V2_FIRMWARE_MINOR, 2);
            append_le(&p, V2_FIRMWARE_PATCH, 2);
            *p++ = c->output_enabled;
            *p++ = V2_FIRMWARE_VARIANT;
            c->reply_kind = V2_FIRMWARE;
            c->reply_size = (uint16_t)(p - c->reply_payload);
            return;
        }
        result = V2_BAD_PAYLOAD;
        break;
    case V2_GET_TEMPERATURE_CALIBRATION:
        if (size == 0) {
            calibration_reply(c, r->seq);
            return;
        }
        result = V2_BAD_PAYLOAD;
        break;
    case V2_GET_TUNING:
        if (size == 0) {
            tuning_reply(c, r->seq);
            return;
        }
        result = V2_BAD_PAYLOAD;
        break;
    case V2_SET_TUNING:
        if (!c->write_allowed) {
            result = V2_NO_PERMISSION;
        } else if ((size == 5u && data[0] == 2u) ||
                   (size == 5u + V2_TUNING_SIZE && (data[0] == 1u || data[0] == 3u))) {
            v2_tuning_t candidate;
            if (data[0] != 2u) v2_tuning_decode(&candidate, data + 5);
            result = v2_set_tuning(c, data[0], (uint32_t)read_le(data + 1, 4), &candidate);
            if (result == V2_OK) {
                tuning_reply(c, r->seq);
                return;
            }
        } else {
            result = V2_BAD_PAYLOAD;
        }
        break;
    case V2_FAN_CALIBRATION:
        if (!c->write_allowed) {
            result = V2_NO_PERMISSION;
        } else if ((size == 11u && data[0] == 1u) || (size == 5u && data[0] == 2u)) {
            if (data[0] == 1u) {
                const v2_fan_cal_spec_t spec = {
                    .ceiling = data[5], .step = data[6], .dwell_ms = (uint16_t)read_le(data + 7, 2),
                    .max_water_centi_c = (uint16_t)read_le(data + 9, 2),
                };
                result = v2_fan_calibration(c, (uint32_t)read_le(data + 1, 4), &spec);
            } else {
                result = v2_fan_calibration(c, (uint32_t)read_le(data + 1, 4), NULL);
            }
            if (result == V2_OK) {
                tuning_reply(c, r->seq);
                return;
            }
        } else {
            result = V2_BAD_PAYLOAD;
        }
        break;
    case V2_SET_TEMPERATURE_CALIBRATION:
        if (!c->write_allowed) {
            result = V2_NO_PERMISSION;
        } else if (size != 7) {
            result = V2_BAD_PAYLOAD;
        } else {
            result = v2_calibration_command(c, data[0], (uint32_t)read_le(data + 1, 4),
                                            (uint16_t)read_le(data + 5, 2));
            if (result == V2_OK) {
                calibration_reply(c, r->seq);
                return;
            }
        }
        break;
    case V2_ENTER_BOOTSEL:
    case V2_ACQUIRE_CONTROL:
    case V2_RELEASE_CONTROL:
    case V2_SET_TARGETS:
    case V2_STOP:
    case V2_CLEAR_OCP:
    case V2_START:
    case V2_WRITE_CONFIG:
        result = c->write_allowed ? dispatch_write(c, r, &grant) : V2_NO_PERMISSION;
        break;
    default:
        result = V2_UNDEFINED_ACTION;
        break;
    }
    if (r->kind == V2_STOP && result == V2_OK && c->stopping) {
        c->stop_reply_pending = true;
        return;
    }
    ack(c, result, grant);
}

static bool duplicate(const controller_v2_t *c, const usb_cdc_frame_t *r)
{
    return r->kind == c->last_kind && r->payload_len == c->last_size &&
           (!c->last_size || memcmp(c->last_payload, r->payload, c->last_size) == 0);
}

void controller_v2_rx(controller_v2_t *c, const usb_cdc_frame_t *r)
{
    if (c->bootsel_pending || !c->connected || r->major != USB_CDC_MAJOR_VERSION || r->minor != USB_CDC_MINOR_VERSION ||
        !r->seq || !r->session_id || r->payload_len > USB_CDC_MAX_PAYLOAD_SIZE ||
        (r->payload_len && !r->payload)) {
        return;
    }
    /* A newer, authorized STOP supersedes an unqueued reply so CDC
     * backpressure cannot delay physical shutdown. */
    const bool urgent_stop = r->kind == V2_STOP && r->payload_len == 0 && c->write_allowed;
    if (c->session_id == 0) {
        if (r->kind != V2_OPEN_SESSION || r->seq != 1 || r->payload_len != 8 ||
            !c->device_id || !c->hello_nonce || read_le(r->payload, 8) != c->hello_nonce) {
            return;
        }
        c->session_id = r->session_id;
    } else if (r->session_id != c->session_id || r->seq < c->last_request_seq) {
        return;
    } else if (r->seq == c->last_request_seq) {
        if (duplicate(c, r)) {
            c->reply_pending = true;
            try_reply(c);
        }
        return;
    } else if (r->seq == UINT32_MAX) {
        if (r->kind == V2_REOPEN_SESSION && r->payload_len == 8u && c->hello_nonce != 0 &&
            read_le(r->payload, 8) == c->hello_nonce) {
            restart_handshake(c);
        }
        return;
    } else if ((c->reply_pending && !urgent_stop) || r->kind == V2_OPEN_SESSION ||
               r->kind == V2_REOPEN_SESSION) {
        return;
    }

    c->last_request_seq = r->seq;
    c->last_kind = r->kind;
    c->last_size = r->payload_len;
    if (r->payload_len != 0) {
        memcpy(c->last_payload, r->payload, r->payload_len);
    }
    if (r->kind == V2_OPEN_SESSION) {
        ack(c, V2_OK, 0);
    } else {
        dispatch(c, r);
    }
    c->reply_pending = true;
    try_reply(c);
}
