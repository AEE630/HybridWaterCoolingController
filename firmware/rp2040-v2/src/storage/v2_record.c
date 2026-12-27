#include "v2_storage.h"

#include <string.h>

enum {
    RECORD_FORMAT_BASE = 1,
    RECORD_FORMAT_CALIBRATED = 2,
    RECORD_FORMAT_TUNED = 3,
    GENERATION_OFFSET = 5,
    FLAGS_OFFSET = 9,
    CONFIG_OFFSET = 10,
    CURVES_OFFSET = CONFIG_OFFSET + V2_CONFIG_SIZE,
    CURVE_SIZE = 18,
    CALIBRATED_CRC_OFFSET = CURVES_OFFSET + V2_WATER_PROBE_COUNT * CURVE_SIZE,
    TUNING_OFFSET = CALIBRATED_CRC_OFFSET,
    TUNED_CRC_OFFSET = TUNING_OFFSET + V2_TUNING_SIZE,
    COMMIT_GENERATION_OFFSET = 4,
    COMMIT_CRC_OFFSET = 8,
    STANDBY_OFFSET = TUNED_CRC_OFFSET + 4,
};

_Static_assert(STANDBY_OFFSET + 32u <= V2_STORAGE_PAGE_SIZE, "standby fits journal page");
static const uint8_t record_tag[4] = {'H', 'W', 'R', '2'};
static const uint8_t commit_tag[4] = {'C', 'M', 'T', '2'};
_Static_assert(TUNED_CRC_OFFSET + 4u <= V2_STORAGE_PAGE_SIZE, "tuning fits journal page");

static void write32(uint8_t *bytes, uint32_t value)
{
    for (unsigned i = 0; i < 4; ++i) {
        bytes[i] = (uint8_t)(value >> (8u * i));
    }
}

static uint32_t read32(const uint8_t *bytes)
{
    return (uint32_t)bytes[0] | (uint32_t)bytes[1] << 8 |
        (uint32_t)bytes[2] << 16 | (uint32_t)bytes[3] << 24;
}

static void write16(uint8_t *bytes, uint16_t value)
{
    bytes[0] = (uint8_t)value;
    bytes[1] = (uint8_t)(value >> 8);
}

static uint16_t read16(const uint8_t *bytes)
{
    return (uint16_t)(bytes[0] | (uint16_t)bytes[1] << 8);
}

static void encode_curve(uint8_t *bytes, const v2_temperature_curve_t *curve)
{
    write16(bytes, (uint16_t)curve->raw_min);
    write16(bytes + 2, (uint16_t)curve->raw_max);
    for (unsigned i = 0; i < 3; ++i) {
        write32(bytes + 4 + i * 4, (uint32_t)curve->coefficient[i]);
    }
    write16(bytes + 16, curve->rmse_centi_c);
}

static void decode_curve(v2_temperature_curve_t *curve, const uint8_t *bytes)
{
    const uint16_t min = read16(bytes);
    const uint16_t max = read16(bytes + 2);
    curve->raw_min = min <= INT16_MAX ? (int16_t)min : -1;
    curve->raw_max = max <= INT16_MAX ? (int16_t)max : -1;
    for (unsigned i = 0; i < 3; ++i) {
        const uint32_t value = read32(bytes + 4 + i * 4);
        curve->coefficient[i] = value <= INT32_MAX ? (int32_t)value :
            -1 - (int32_t)(UINT32_MAX - value);
    }
    curve->rmse_centi_c = read16(bytes + 16);
}

static uint32_t standby_crc(const uint8_t *data, unsigned crc_offset)
{
    /* Do not checksum a message together with its own CRC (constant residue). */
    uint8_t bound[TUNED_CRC_OFFSET + 28];
    memcpy(bound, data, crc_offset);
    memcpy(bound + crc_offset, data + STANDBY_OFFSET, 28);
    return usb_cdc_crc32(bound, crc_offset + 28);
}

void v2_slot_encode(v2_slot_pages_t *pages, const v2_slot_record_t *slot)
{
    memset(pages, UINT8_MAX, sizeof(*pages));
    memcpy(pages->data, record_tag, sizeof(record_tag));
    const bool calibrated = slot->record.water_curve[0].raw_max != 0;
    const bool tuned = slot->record.tuning_saved;
    pages->data[4] = tuned ? RECORD_FORMAT_TUNED : calibrated ? RECORD_FORMAT_CALIBRATED : RECORD_FORMAT_BASE;
    write32(pages->data + GENERATION_OFFSET, slot->generation);
    pages->data[FLAGS_OFFSET] = slot->record.flags;
    v2_config_encode(&slot->record.config, pages->data + CONFIG_OFFSET);
    const unsigned crc_offset = tuned ? TUNED_CRC_OFFSET : calibrated ? CALIBRATED_CRC_OFFSET : CURVES_OFFSET;
    if (calibrated || tuned) {
        for (unsigned i = 0; i < V2_WATER_PROBE_COUNT; ++i) {
            encode_curve(pages->data + CURVES_OFFSET + i * CURVE_SIZE, &slot->record.water_curve[i]);
        }
    }
    if (tuned) v2_tuning_encode(&slot->record.tuning, pages->data + TUNING_OFFSET);
    const uint32_t crc = usb_cdc_crc32(pages->data, crc_offset);
    write32(pages->data + crc_offset, crc);
    /* A legacy reader still sees a valid explicit stop. */
    if (slot->record.standby_id) {
        uint8_t *tail = pages->data + STANDBY_OFFSET;
        memcpy(tail, "PWR2", 4);
        const uint64_t fields[] = {slot->record.standby_id, slot->record.standby_device,
                                   slot->record.standby_build};
        for (unsigned i = 0; i < 3; ++i) {
            write32(tail + 4 + i * 8, (uint32_t)fields[i]);
            write32(tail + 8 + i * 8, (uint32_t)(fields[i] >> 32));
        }
        write32(tail + 28, standby_crc(pages->data, crc_offset));
    }
    memcpy(pages->commit, commit_tag, sizeof(commit_tag));
    write32(pages->commit + COMMIT_GENERATION_OFFSET, slot->generation);
    write32(pages->commit + COMMIT_CRC_OFFSET, crc);
}

bool v2_slot_decode(v2_slot_record_t *slot, const v2_slot_pages_t *pages)
{
    const uint8_t format = pages->data[4];
    if (memcmp(pages->data, record_tag, sizeof(record_tag)) != 0 ||
        (format != RECORD_FORMAT_BASE && format != RECORD_FORMAT_CALIBRATED && format != RECORD_FORMAT_TUNED) ||
        memcmp(pages->commit, commit_tag, sizeof(commit_tag)) != 0) {
        return false;
    }
    const uint32_t generation = read32(pages->data + GENERATION_OFFSET);
    const unsigned crc_offset = format == RECORD_FORMAT_TUNED ? TUNED_CRC_OFFSET :
        format == RECORD_FORMAT_CALIBRATED ? CALIBRATED_CRC_OFFSET : CURVES_OFFSET;
    const uint32_t crc = read32(pages->data + crc_offset);
    if (!generation || generation != read32(pages->commit + COMMIT_GENERATION_OFFSET) ||
        crc != read32(pages->commit + COMMIT_CRC_OFFSET) ||
        crc != usb_cdc_crc32(pages->data, crc_offset)) {
        return false;
    }
    v2_slot_record_t decoded = {.generation = generation};
    decoded.record.flags = pages->data[FLAGS_OFFSET];
    v2_config_decode(&decoded.record.config, pages->data + CONFIG_OFFSET);
    if (format != RECORD_FORMAT_BASE) {
        for (unsigned i = 0; i < V2_WATER_PROBE_COUNT; ++i) {
            decode_curve(&decoded.record.water_curve[i], pages->data + CURVES_OFFSET + i * CURVE_SIZE);
        }
        if (format == RECORD_FORMAT_CALIBRATED && decoded.record.water_curve[0].raw_max == 0) {
            return false;
        }
    }
    if (format == RECORD_FORMAT_TUNED) {
        decoded.record.tuning_saved = true;
        v2_tuning_decode(&decoded.record.tuning, pages->data + TUNING_OFFSET);
    }
    const uint8_t *tail = pages->data + STANDBY_OFFSET;
    if (memcmp(tail, "PWR1", 4) == 0) {
        /* Pre-binding standby authorizations can only migrate as explicit stops. */
        if (decoded.record.flags != V2_RECORD_STOPPED ||
            read32(tail + 12) != usb_cdc_crc32(pages->data, STANDBY_OFFSET + 12)) return false;
    } else if (read32(tail) != UINT32_MAX) {
        if (memcmp(tail, "PWR2", 4) != 0 ||
            read32(tail + 28) != standby_crc(pages->data, crc_offset)) return false;
        decoded.record.standby_id = read32(tail + 4) | ((uint64_t)read32(tail + 8) << 32);
        decoded.record.standby_device = read32(tail + 12) | ((uint64_t)read32(tail + 16) << 32);
        decoded.record.standby_build = read32(tail + 20) | ((uint64_t)read32(tail + 24) << 32);
        if (!decoded.record.standby_id) return false;
    }
    if (!v2_record_valid(&decoded.record)) {
        return false;
    }
    *slot = decoded;
    return true;
}

void v2_stop_page(uint8_t page[V2_STORAGE_PAGE_SIZE], uint8_t flags)
{
    memset(page, UINT8_MAX, V2_STORAGE_PAGE_SIZE);
    page[0] = flags;
    page[1] = (uint8_t)~flags;
}

bool v2_stop_pending(const uint8_t page[V2_STORAGE_PAGE_SIZE])
{
    for (unsigned i = 0; i < V2_STORAGE_PAGE_SIZE; ++i) {
        if (page[i] != UINT8_MAX) return true;
    }
    return false;
}

void v2_recover_stop(v2_record_t *record, uint8_t flags)
{
    const uint8_t reasons = (record->flags | flags) &
        (V2_RECORD_OCP | V2_RECORD_CURRENT_LOST | V2_RECORD_WAIT);
    record->flags = V2_RECORD_STOPPED | reasons;
    if (reasons & V2_RECORD_CURRENT_LOST) record->flags |= V2_RECORD_WAIT;
    record->standby_id = 0;
}

static bool erased(const v2_slot_pages_t *pages)
{
    for (unsigned i = 0; i < V2_STORAGE_PAGE_SIZE; ++i) {
        if (pages->data[i] != UINT8_MAX || pages->commit[i] != UINT8_MAX ||
            pages->stop[i] != UINT8_MAX || pages->trip[i] != UINT8_MAX) {
            return false;
        }
    }
    return true;
}

v2_storage_load_t v2_slot_select(v2_slot_record_t *selected, int *active_slot,
                                 const v2_slot_pages_t *first, const v2_slot_pages_t *second)
{
    v2_slot_record_t a;
    v2_slot_record_t b;
    const bool a_valid = v2_slot_decode(&a, first);
    const bool b_valid = v2_slot_decode(&b, second);
    if (!a_valid && !b_valid) {
        *active_slot = -1;
        *selected = (v2_slot_record_t){0};
        return erased(first) && erased(second) ? V2_STORAGE_EMPTY : V2_STORAGE_CORRUPT;
    }
    if (a_valid && b_valid && a.generation == b.generation) {
        *active_slot = -1;
        *selected = (v2_slot_record_t){.generation = a.generation};
        return V2_STORAGE_CORRUPT;
    }
    const bool first_newest = a_valid && (!b_valid || a.generation > b.generation);
    *active_slot = first_newest ? 0 : 1;
    *selected = first_newest ? a : b;
    const v2_slot_pages_t *active = first_newest ? first : second;
    const uint8_t *stop = active->stop;
    const bool trip = v2_stop_pending(active->trip);
    if (trip || v2_stop_pending(stop)) {
        /* A torn intent cannot authorize a restart or clear an existing trip. */
        const bool intact = (stop[0] ^ stop[1]) == UINT8_MAX;
        v2_recover_stop(&selected->record, intact ? stop[0] : V2_RECORD_WAIT | V2_RECORD_OCP);
        if (trip) selected->record.flags |= V2_RECORD_OCP;
        return V2_STORAGE_RECOVERED;
    }
    const bool damaged = (!a_valid && !erased(first)) || (!b_valid && !erased(second));
    if (damaged) selected->record.standby_id = 0;
    return damaged ? V2_STORAGE_RECOVERED : V2_STORAGE_LOADED;
}
