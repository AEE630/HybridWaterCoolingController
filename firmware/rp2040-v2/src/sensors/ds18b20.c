#include "ds18b20.h"

#include <string.h>

enum {
    IDLE,
    SEARCH_RESET, SEARCH_COMMAND, SEARCH_BITS,
    POWER_RESET, POWER_SKIP, POWER_COMMAND, POWER_READ,
    SELECT_RESET, SELECT_MATCH, SELECT_ROM, FUNCTION_COMMAND,
    RECALL_WAIT, READ_BYTES, MARKER_BYTES, CONVERT_WAIT,
};

enum { RECALL_EEPROM, READ_EEPROM, WRITE_MARKER, CONVERT_PROBE, READ_CONVERSION };

/* Include the sub-millisecond command write and integer loop-clock rounding. */
enum { SEARCH_INTERVAL_MS = 5000u, CONVERSION_MS = 752u, RECALL_TIMEOUT_MS = 20u };

static uint8_t crc8(const uint8_t *bytes, unsigned size)
{
    uint8_t crc = 0;
    for (unsigned i = 0; i < size; ++i) {
        crc ^= bytes[i];
        for (unsigned bit = 0; bit < 8; ++bit) {
            crc = (uint8_t)((crc >> 1) ^ ((crc & 1u) ? 0x8Cu : 0u));
        }
    }
    return crc;
}

bool ds18b20_read_scratchpad(const uint8_t data[9], int16_t *centi_c)
{
    if (crc8(data, 8) != data[8] || (data[4] & 0x9Fu) != 0x1Fu) {
        return false;
    }
    const uint16_t word = (uint16_t)(data[0] | (uint16_t)data[1] << 8);
    const unsigned missing_fraction_bits = 3u - ((data[4] >> 5) & 3u);
    const uint16_t masked = (uint16_t)(word & ~((1u << missing_fraction_bits) - 1u));
    const int32_t raw = masked <= INT16_MAX ? masked : (int32_t)masked - 65536;
    if (raw < -55 * 16 || raw > 125 * 16) {
        return false;
    }
    *centi_c = (int16_t)((raw * 100 + (raw < 0 ? -8 : 8)) / 16);
    return true;
}

static void write_byte(const ds18b20_t *sensor, uint8_t byte)
{
    for (unsigned bit = 0; bit < 8; ++bit) {
        sensor->bus.write_bit((byte & (1u << bit)) != 0);
    }
}

static uint8_t read_byte(const ds18b20_t *sensor)
{
    uint8_t byte = 0;
    for (unsigned bit = 0; bit < 8; ++bit) {
        if (sensor->bus.read_bit()) {
            byte |= (uint8_t)(1u << bit);
        }
    }
    return byte;
}

void ds18b20_init(ds18b20_t *sensor, ds18b20_bus_t bus)
{
    memset(sensor, 0, sizeof(*sensor));
    sensor->bus = bus;
    for (unsigned role = 0; role < DS18B20_ROLES; ++role) {
        sensor->roles[role].quality = DS18B20_UNBOUND;
    }
}

static void map_discovered_probes(ds18b20_t *sensor)
{
    for (unsigned i = 0; i < sensor->probes_count; ++i) {
        const uint8_t *rom = sensor->probes[i];
        unsigned slot = DS18B20_ROLES + i;
        ds18b20_role_t *extra = &sensor->roles[slot];
        for (unsigned role = 0; role < DS18B20_ROLES; ++role) {
            if (memcmp(sensor->roles[role].rom, rom, DS18B20_ROM_SIZE) == 0) {
                slot = role;
                break;
            }
        }
        sensor->probe_slot[i] = (uint8_t)slot;
        if (slot < DS18B20_ROLES) {
            *extra = (ds18b20_role_t){.quality = DS18B20_UNBOUND};
        } else if (memcmp(extra->rom, rom, DS18B20_ROM_SIZE) != 0) {
            *extra = (ds18b20_role_t){.quality = DS18B20_WAITING};
            memcpy(extra->rom, rom, DS18B20_ROM_SIZE);
        }
    }
}

void ds18b20_bind(ds18b20_t *sensor, const uint8_t rom[DS18B20_ROLES][DS18B20_ROM_SIZE])
{
    static const uint8_t empty[DS18B20_ROM_SIZE];
    /* A ROM may still be converting when it moves between slots. Its volatile
     * marker belongs to the chip. Do not recall/read it mid-conversion. */
    uint8_t marker[DS18B20_MAX_PROBES];
    bool written[DS18B20_MAX_PROBES];
    for (unsigned i = 0; i < sensor->probes_count; ++i) {
        const ds18b20_role_t *entry = &sensor->roles[sensor->probe_slot[i]];
        marker[i] = entry->conversion_marker;
        written[i] = entry->marker_written;
    }
    for (unsigned role = 0; role < DS18B20_ROLES; ++role) {
        ds18b20_role_t *entry = &sensor->roles[role];
        if (memcmp(entry->rom, rom[role], DS18B20_ROM_SIZE) == 0) {
            continue;
        }
        memcpy(entry->rom, rom[role], DS18B20_ROM_SIZE);
        entry->quality = memcmp(rom[role], empty, DS18B20_ROM_SIZE) == 0
            ? DS18B20_UNBOUND : DS18B20_WAITING;
        entry->has_sample = false;
        entry->marker_written = false;
        entry->centi_c = 0;
        sensor->state = IDLE;
    }
    map_discovered_probes(sensor);
    for (unsigned i = 0; i < sensor->probes_count; ++i) {
        ds18b20_role_t *entry = &sensor->roles[sensor->probe_slot[i]];
        entry->conversion_marker = marker[i];
        entry->marker_written = written[i];
    }
}

static void search_finished(ds18b20_t *sensor, uint32_t now_ms)
{
    sensor->probes_count = sensor->found_count;
    memcpy(sensor->probes, sensor->found, sizeof(sensor->probes));
    map_discovered_probes(sensor);
    sensor->last_search_ms = now_ms;
    sensor->searched = true;
    sensor->state = POWER_RESET;
}

static void search_one_bit(ds18b20_t *sensor, uint32_t now_ms)
{
    const bool id = sensor->bus.read_bit();
    const bool inverse = sensor->bus.read_bit();
    const unsigned pos = sensor->index + 1u;
    const unsigned octet = sensor->index / 8u;
    const unsigned mask = 1u << (sensor->index % 8u);

    if (id && inverse) {
        search_finished(sensor, now_ms);
        return;
    }

    bool branch = id;
    if (!id && !inverse) {
        branch = pos < sensor->last_discrepancy ? (sensor->search_rom[octet] & mask) != 0
                                                : pos == sensor->last_discrepancy;
        if (!branch) {
            sensor->next_discrepancy = (uint8_t)pos;
        }
    }
    if (branch) {
        sensor->search_rom[octet] |= (uint8_t)mask;
    } else {
        sensor->search_rom[octet] &= (uint8_t)~mask;
    }
    sensor->bus.write_bit(branch);
    if (++sensor->index != 64) {
        return;
    }

    if (sensor->search_rom[0] == 0x28u && crc8(sensor->search_rom, DS18B20_ROM_SIZE) == 0) {
        memcpy(sensor->found[sensor->found_count++], sensor->search_rom, DS18B20_ROM_SIZE);
    }
    if (++sensor->search_passes >= DS18B20_MAX_PROBES || sensor->next_discrepancy == 0) {
        search_finished(sensor, now_ms);
    } else {
        sensor->last_discrepancy = sensor->next_discrepancy;
        sensor->state = SEARCH_RESET;
    }
}

static void select_probe(ds18b20_t *sensor, uint8_t operation)
{
    sensor->operation = operation;
    sensor->state = SELECT_RESET;
}

static void select_next_conversion(ds18b20_t *sensor)
{
    while (sensor->role < DS18B20_ROLES + sensor->probes_count && sensor->roles[sensor->role].quality == DS18B20_UNBOUND) {
        ++sensor->role;
    }
    if (sensor->role == DS18B20_ROLES + sensor->probes_count) {
        sensor->state = CONVERT_WAIT;
    } else {
        select_probe(sensor, sensor->roles[sensor->role].marker_written ? CONVERT_PROBE : RECALL_EEPROM);
    }
}

static void start_conversions(ds18b20_t *sensor, uint32_t now_ms)
{
    if (++sensor->conversion_batch == 0) {
        sensor->conversion_batch = 1;
    }
    for (unsigned role = 0; role < DS18B20_ROLES + sensor->probes_count; ++role) {
        sensor->roles[role].conversion_started = false;
    }
    sensor->role = 0;
    sensor->conversion_start_ms = now_ms;
    select_next_conversion(sensor);
}

static void conversion_unavailable(ds18b20_t *sensor, uint32_t now_ms)
{
    for (unsigned role = 0; role < DS18B20_ROLES + sensor->probes_count; ++role) {
        sensor->roles[role].conversion_started = false;
        if (sensor->roles[role].quality != DS18B20_UNBOUND) {
            sensor->roles[role].quality = DS18B20_UNAVAILABLE;
        }
    }
    sensor->role = DS18B20_ROLES + sensor->probes_count;
    sensor->conversion_start_ms = now_ms;
    sensor->state = CONVERT_WAIT;
}

static void select_next_read(ds18b20_t *sensor)
{
    while (sensor->role < DS18B20_ROLES + sensor->probes_count && !sensor->roles[sensor->role].conversion_started) {
        ++sensor->role;
    }
    if (sensor->role == DS18B20_ROLES + sensor->probes_count) {
        sensor->state = IDLE;
    } else {
        select_probe(sensor, READ_CONVERSION);
    }
}

static void fail_probe(ds18b20_t *sensor, ds18b20_quality_t quality)
{
    sensor->roles[sensor->role++].quality = quality;
    if (sensor->operation == READ_CONVERSION) {
        select_next_read(sensor);
    } else {
        select_next_conversion(sensor);
    }
}

static void finish_read(ds18b20_t *sensor, uint32_t now_ms)
{
    ds18b20_role_t *role = &sensor->roles[sensor->role];
    int16_t centi_c;
    if (!ds18b20_read_scratchpad(sensor->scratchpad, &centi_c)) {
        for (unsigned i = 0; i < sizeof(sensor->scratchpad); ++i) {
            if (sensor->scratchpad[i] != UINT8_MAX) {
                fail_probe(sensor, DS18B20_INVALID);
                return;
            }
        }
        fail_probe(sensor, DS18B20_UNAVAILABLE);
        return;
    }
    if (sensor->operation == READ_EEPROM) {
        /* TH is restored from EEPROM on power-on reset. Use a distinct volatile
         * value to distinguish a measured 85 C from a reset between conversion
         * and read. Keep TL and the configured resolution, and never copy to EEPROM. */
        role->conversion_marker = (uint8_t)~sensor->scratchpad[2];
        sensor->scratchpad[2] = role->conversion_marker;
        select_probe(sensor, WRITE_MARKER);
        return;
    }
    if (sensor->scratchpad[2] != role->conversion_marker) {
        role->marker_written = false;
        fail_probe(sensor, DS18B20_UNAVAILABLE);
        return;
    }
    role->centi_c = centi_c;
    role->quality = DS18B20_VALID;
    role->sampled_at_ms = now_ms;
    role->batch = sensor->conversion_batch;
    role->has_sample = true;
    if (++role->seq == 0) {
        role->seq = 1;
    }
    ++sensor->role;
    select_next_read(sensor);
}

static void start_probe_conversion(ds18b20_t *sensor, uint32_t now_ms)
{
    ds18b20_role_t *role = &sensor->roles[sensor->role++];
    write_byte(sensor, 0x44);
    sensor->conversion_start_ms = now_ms;
    /* Only the selected ROM can pull this status slot low. An absent probe
     * leaves it high, even if another probe is present on the bus. */
    role->conversion_started = !sensor->bus.read_bit();
    if (!role->conversion_started) {
        role->quality = DS18B20_UNAVAILABLE;
    }
    select_next_conversion(sensor);
}

static void send_function(ds18b20_t *sensor, uint32_t now_ms)
{
    switch (sensor->operation) {
    case RECALL_EEPROM:
        write_byte(sensor, 0xB8);
        sensor->recall_start_ms = now_ms;
        sensor->state = RECALL_WAIT;
        break;
    case READ_EEPROM:
    case READ_CONVERSION:
        write_byte(sensor, 0xBE);
        sensor->index = 0;
        sensor->state = READ_BYTES;
        break;
    case WRITE_MARKER:
        write_byte(sensor, 0x4E);
        sensor->index = 2;
        sensor->state = MARKER_BYTES;
        break;
    case CONVERT_PROBE:
        start_probe_conversion(sensor, now_ms);
        break;
    }
}

static void write_marker_byte(ds18b20_t *sensor)
{
    write_byte(sensor, sensor->scratchpad[sensor->index++]);
    if (sensor->index == 5) {
        sensor->roles[sensor->role].marker_written = true;
        select_probe(sensor, CONVERT_PROBE);
    }
}

static void poll_recall(ds18b20_t *sensor, uint32_t now_ms)
{
    if (sensor->bus.read_bit()) {
        select_probe(sensor, READ_EEPROM);
    } else if (now_ms - sensor->recall_start_ms >= RECALL_TIMEOUT_MS) {
        fail_probe(sensor, DS18B20_UNAVAILABLE);
    }
}

void ds18b20_poll(ds18b20_t *sensor, uint32_t now_ms)
{
    switch (sensor->state) {
    case IDLE:
        if (!sensor->searched || now_ms - sensor->last_search_ms >= SEARCH_INTERVAL_MS) {
            sensor->found_count = 0;
            sensor->search_passes = 0;
            sensor->last_discrepancy = 0;
            memset(sensor->search_rom, 0, sizeof(sensor->search_rom));
            sensor->state = SEARCH_RESET;
        } else {
            sensor->state = POWER_RESET;
        }
        break;
    case SEARCH_RESET:
        if (sensor->bus.reset()) {
            sensor->state = SEARCH_COMMAND;
        } else {
            search_finished(sensor, now_ms);
        }
        break;
    case SEARCH_COMMAND:
        write_byte(sensor, 0xF0);
        sensor->index = 0;
        sensor->next_discrepancy = 0;
        sensor->state = SEARCH_BITS;
        break;
    case SEARCH_BITS:
        search_one_bit(sensor, now_ms);
        break;
    case POWER_RESET:
        if (sensor->bus.reset()) {
            sensor->state = POWER_SKIP;
        } else {
            conversion_unavailable(sensor, now_ms);
        }
        break;
    case POWER_SKIP:
        write_byte(sensor, 0xCC);
        sensor->state = POWER_COMMAND;
        break;
    case POWER_COMMAND:
        write_byte(sensor, 0xB4);
        sensor->state = POWER_READ;
        break;
    case POWER_READ:
        if (sensor->bus.read_bit()) {
            start_conversions(sensor, now_ms);
        } else {
            conversion_unavailable(sensor, now_ms);
        }
        break;
    case CONVERT_WAIT:
        /* Externally powered probes keep converting while the bus launches
         * the other ROMs. The newest launch bounds completion for the batch. */
        if (now_ms - sensor->conversion_start_ms >= CONVERSION_MS) {
            sensor->role = 0;
            select_next_read(sensor);
        }
        break;
    case SELECT_RESET:
        if (sensor->bus.reset()) {
            sensor->index = 0;
            sensor->state = SELECT_MATCH;
        } else {
            fail_probe(sensor, DS18B20_UNAVAILABLE);
        }
        break;
    case SELECT_MATCH:
        write_byte(sensor, 0x55);
        sensor->state = SELECT_ROM;
        break;
    case SELECT_ROM:
        write_byte(sensor, sensor->roles[sensor->role].rom[sensor->index++]);
        if (sensor->index == DS18B20_ROM_SIZE) {
            sensor->state = FUNCTION_COMMAND;
        }
        break;
    case FUNCTION_COMMAND:
        send_function(sensor, now_ms);
        break;
    case RECALL_WAIT:
        poll_recall(sensor, now_ms);
        break;
    case MARKER_BYTES:
        write_marker_byte(sensor);
        break;
    case READ_BYTES:
        sensor->scratchpad[sensor->index++] = read_byte(sensor);
        if (sensor->index == sizeof(sensor->scratchpad)) {
            finish_read(sensor, now_ms);
        }
        break;
    }
}

ds18b20_reading_t ds18b20_reading(const ds18b20_t *sensor, unsigned role, uint32_t now_ms)
{
    const ds18b20_role_t *entry = &sensor->roles[role];
    const uint32_t age = entry->has_sample ? now_ms - entry->sampled_at_ms : UINT32_MAX;
    return (ds18b20_reading_t){
        .centi_c = entry->centi_c,
        .quality = entry->quality == DS18B20_VALID && age > DS18B20_MAX_AGE_MS
            ? DS18B20_STALE : entry->quality,
        .age_ms = age,
        .seq = entry->has_sample ? entry->seq : 0,
        .batch = entry->has_sample ? entry->batch : 0,
    };
}
