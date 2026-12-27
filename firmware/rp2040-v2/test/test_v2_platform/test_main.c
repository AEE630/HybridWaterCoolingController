#include "ds18b20.h"
#include "flow_v2.h"
#include "usb_recovery.h"
#include "v2_storage.h"

#include <string.h>
#include <unity.h>

enum {
    ROM_COMMAND, SEARCH_ROM, MATCH_ROM, FUNCTION_COMMAND, READ_POWER,
    READ_SCRATCHPAD, WRITE_SCRATCHPAD, RECALL_STATUS, CONVERT_STATUS,
};
enum { FAKE_CONVERSION_MS = 750u };

static struct {
    uint8_t rom[DS18B20_ROLES][8];
    uint8_t scratchpad[DS18B20_ROLES][9];
    uint8_t eeprom[DS18B20_ROLES][3];
    uint16_t temperature_raw[DS18B20_ROLES];
    uint8_t present;
    uint8_t attached;
    uint8_t parasite_power;
    uint8_t corrupted_reads;
    uint8_t converting;
    uint8_t group;
    uint8_t command;
    uint8_t bit;
    uint8_t index;
    uint8_t match[8];
    uint8_t search_reads;
    uint32_t now_ms;
    uint32_t converted_ms[DS18B20_ROLES];
    unsigned conversions[DS18B20_ROLES];
} fake;

void setUp(void)
{
    memset(&fake, 0, sizeof(fake));
}

void tearDown(void) {}

static void fill_crc(uint8_t *bytes, unsigned size)
{
    uint8_t crc = 0;
    for (unsigned byte = 0; byte + 1 < size; ++byte) {
        crc ^= bytes[byte];
        for (unsigned bit = 0; bit < 8; ++bit) {
            const bool low = (crc & 1u) != 0;
            crc >>= 1;
            if (low) crc ^= 0x8c;
        }
    }
    bytes[size - 1u] = crc;
}

static void fake_power_on(unsigned probe)
{
    fake.converting &= (uint8_t)~(1u << probe);
    fake.scratchpad[probe][0] = 0x50;
    fake.scratchpad[probe][1] = 0x05;
    memcpy(&fake.scratchpad[probe][2], fake.eeprom[probe], sizeof(fake.eeprom[probe]));
}

static void fake_probe(unsigned probe, uint16_t temperature_raw)
{
    fake.rom[probe][0] = 0x28;
    fake.rom[probe][1] = (uint8_t)(probe + 1);
    fill_crc(fake.rom[probe], sizeof(fake.rom[probe]));
    fake.eeprom[probe][0] = 75;
    fake.eeprom[probe][1] = 70;
    fake.eeprom[probe][2] = 0x7f;
    fake.temperature_raw[probe] = temperature_raw;
    fake_power_on(probe);
}

static void fake_complete_conversions(void)
{
    for (unsigned probe = 0; probe < DS18B20_ROLES; ++probe) {
        const uint8_t mask = (uint8_t)(1u << probe);
        if ((fake.converting & mask) && fake.now_ms - fake.converted_ms[probe] >= FAKE_CONVERSION_MS) {
            fake.converting &= (uint8_t)~mask;
            fake.scratchpad[probe][0] = (uint8_t)fake.temperature_raw[probe];
            fake.scratchpad[probe][1] = (uint8_t)(fake.temperature_raw[probe] >> 8);
        }
    }
}

static bool fake_reset(void)
{
    fake.attached = fake.present;
    fake.group = ROM_COMMAND;
    fake.command = fake.bit = fake.index = fake.search_reads = 0;
    return fake.attached != 0;
}

static bool fake_read_bit(void)
{
    fake.attached &= fake.present;
    bool result = true;
    if (fake.group == SEARCH_ROM) {
        for (unsigned probe = 0; probe < DS18B20_ROLES; ++probe) {
            if ((fake.attached & (1u << probe)) != 0) {
                const bool id = (fake.rom[probe][fake.index / 8u] & (1u << (fake.index % 8u))) != 0;
                result = result && (fake.search_reads == 0 ? id : !id);
            }
        }
        ++fake.search_reads;
    } else if (fake.group == READ_SCRATCHPAD) {
        for (unsigned probe = 0; probe < DS18B20_ROLES; ++probe) {
            if ((fake.attached & (1u << probe)) != 0) {
                result = result && (fake.scratchpad[probe][fake.index / 8u] & (1u << (fake.index % 8u))) != 0;
            }
        }
        ++fake.index;
    } else if (fake.group == READ_POWER) {
        result = (fake.attached & fake.parasite_power) == 0;
    } else if (fake.group == CONVERT_STATUS) {
        result = (fake.attached & fake.converting) == 0;
    } else {
        TEST_ASSERT_EQUAL_UINT8(RECALL_STATUS, fake.group);
    }
    return result;
}

static void fake_accept_byte(uint8_t byte)
{
    if (fake.group == ROM_COMMAND) {
        if (byte == 0xf0) fake.group = SEARCH_ROM;
        else if (byte == 0x55) fake.group = MATCH_ROM;
        else {
            TEST_ASSERT_EQUAL_HEX8(0xcc, byte);
            fake.group = FUNCTION_COMMAND;
        }
    } else if (fake.group == MATCH_ROM) {
        fake.match[fake.index++] = byte;
        if (fake.index == 8) {
            fake.group = FUNCTION_COMMAND;
            for (unsigned probe = 0; probe < DS18B20_ROLES; ++probe) {
                if (memcmp(fake.match, fake.rom[probe], 8) != 0) fake.attached &= (uint8_t)~(1u << probe);
            }
        }
    } else if (fake.group == WRITE_SCRATCHPAD) {
        TEST_ASSERT_LESS_THAN_UINT8(5, fake.index);
        for (unsigned probe = 0; probe < DS18B20_ROLES; ++probe) {
            if (fake.attached & (1u << probe)) {
                fake.scratchpad[probe][fake.index] = byte;
            }
        }
        ++fake.index;
    } else {
        TEST_ASSERT_EQUAL_UINT8(FUNCTION_COMMAND, fake.group);
        if (byte == 0xb4) fake.group = READ_POWER;
        else if (byte == 0xb8) {
            fake.group = RECALL_STATUS;
            for (unsigned probe = 0; probe < DS18B20_ROLES; ++probe) {
                if (fake.attached & (1u << probe)) {
                    memcpy(&fake.scratchpad[probe][2], fake.eeprom[probe], sizeof(fake.eeprom[probe]));
                }
            }
        } else if (byte == 0x4e) {
            fake.group = WRITE_SCRATCHPAD;
            fake.index = 2;
        } else if (byte == 0x44) {
            TEST_ASSERT_EQUAL_UINT8(0, fake.attached & fake.parasite_power);
            fake.group = CONVERT_STATUS;
            for (unsigned probe = 0; probe < DS18B20_ROLES; ++probe) {
                if (fake.attached & (1u << probe)) {
                    fake.converted_ms[probe] = fake.now_ms;
                    ++fake.conversions[probe];
                }
            }
            fake.converting |= fake.attached;
        } else {
            TEST_ASSERT_EQUAL_HEX8(0xbe, byte);
            TEST_ASSERT_EQUAL_UINT8(0, fake.attached & fake.converting);
            for (unsigned probe = 0; probe < DS18B20_ROLES; ++probe) {
                if (fake.attached & (1u << probe)) {
                    fill_crc(fake.scratchpad[probe], sizeof(fake.scratchpad[probe]));
                    if (fake.corrupted_reads & (1u << probe)) {
                        fake.scratchpad[probe][8] ^= 1;
                    }
                }
            }
            fake.group = READ_SCRATCHPAD;
            fake.index = 0;
        }
    }
}

static void fake_write_bit(bool bit)
{
    fake.attached &= fake.present;
    if (fake.group == SEARCH_ROM) {
        TEST_ASSERT_EQUAL_UINT8(2, fake.search_reads);
        for (unsigned probe = 0; probe < DS18B20_ROLES; ++probe) {
            const bool id = (fake.rom[probe][fake.index / 8u] & (1u << (fake.index % 8u))) != 0;
            if (bit != id) fake.attached &= (uint8_t)~(1u << probe);
        }
        ++fake.index;
        fake.search_reads = 0;
        return;
    }
    if (bit) fake.command |= (uint8_t)(1u << fake.bit);
    if (++fake.bit == 8) {
        const uint8_t byte = fake.command;
        fake.command = fake.bit = 0;
        fake_accept_byte(byte);
    }
}

static void poll_for(ds18b20_t *sensor, uint32_t duration_ms)
{
    while (duration_ms-- != 0) {
        fake_complete_conversions();
        ds18b20_poll(sensor, fake.now_ms++);
    }
}

static void test_probe_search_conversion_crc_and_binding_across_uptime_wrap(void)
{
    fake.now_ms = UINT32_MAX - 500u;
    fake.present = 3;
    fake_probe(0, 0x0191); /* +25.0625 C */
    fake_probe(1, 0xff5e); /* -10.125 C */

    ds18b20_t sensor;
    ds18b20_init(&sensor, (ds18b20_bus_t){fake_reset, fake_read_bit, fake_write_bit});
    uint8_t mapping[4][8] = {{0}};
    memcpy(mapping[0], fake.rom[1], 8);
    memcpy(mapping[2], fake.rom[0], 8);
    ds18b20_bind(&sensor, mapping);
    poll_for(&sensor, 400);
    TEST_ASSERT_EQUAL_UINT8(2, sensor.probes_count);
    TEST_ASSERT_EQUAL_MEMORY(fake.rom[1], sensor.probes[0], 8);
    TEST_ASSERT_EQUAL_MEMORY(fake.rom[0], sensor.probes[1], 8);
    TEST_ASSERT_EQUAL_UINT(1, fake.conversions[0]);
    TEST_ASSERT_EQUAL_UINT(1, fake.conversions[1]);
    TEST_ASSERT_EQUAL_INT(DS18B20_WAITING, ds18b20_reading(&sensor, 0, fake.now_ms).quality);
    TEST_ASSERT_EQUAL_UINT32(UINT32_MAX, ds18b20_reading(&sensor, 0, fake.now_ms).age_ms);

    poll_for(&sensor, 700);
    const ds18b20_reading_t water = ds18b20_reading(&sensor, 0, fake.now_ms);
    const ds18b20_reading_t ambient = ds18b20_reading(&sensor, 2, fake.now_ms);
    TEST_ASSERT_EQUAL_INT(DS18B20_VALID, water.quality);
    TEST_ASSERT_EQUAL_INT(-1013, water.centi_c);
    TEST_ASSERT_EQUAL_INT(2506, ambient.centi_c);
    TEST_ASSERT_EQUAL_UINT32(1, water.seq);
    TEST_ASSERT_EQUAL_UINT32(1, ambient.seq);
    TEST_ASSERT_NOT_EQUAL(0, water.batch);
    TEST_ASSERT_EQUAL_UINT32(water.batch, ambient.batch);
    TEST_ASSERT_EQUAL_INT(DS18B20_UNBOUND, ds18b20_reading(&sensor, 1, fake.now_ms).quality);
    TEST_ASSERT_EQUAL_INT(DS18B20_STALE, ds18b20_reading(&sensor, 0, fake.now_ms + 2501).quality);

    fake.corrupted_reads = 2;
    poll_for(&sensor, 830);
    TEST_ASSERT_EQUAL_INT(DS18B20_INVALID, ds18b20_reading(&sensor, 0, fake.now_ms).quality);
    TEST_ASSERT_EQUAL_UINT32(1, ds18b20_reading(&sensor, 0, fake.now_ms).seq);
    TEST_ASSERT_EQUAL_UINT32(water.batch, ds18b20_reading(&sensor, 0, fake.now_ms).batch);
    TEST_ASSERT_EQUAL_INT(DS18B20_VALID, ds18b20_reading(&sensor, 2, fake.now_ms).quality);
    TEST_ASSERT_EQUAL_UINT32(2, ds18b20_reading(&sensor, 2, fake.now_ms).seq);
    TEST_ASSERT_NOT_EQUAL(ambient.batch, ds18b20_reading(&sensor, 2, fake.now_ms).batch);

    memset(mapping[0], 0, 8);
    ds18b20_bind(&sensor, mapping);
    TEST_ASSERT_EQUAL_INT(DS18B20_UNBOUND, ds18b20_reading(&sensor, 0, fake.now_ms).quality);
    TEST_ASSERT_EQUAL_UINT32(0, ds18b20_reading(&sensor, 0, fake.now_ms).batch);
    TEST_ASSERT_EQUAL_UINT32(2, ds18b20_reading(&sensor, 2, fake.now_ms).seq);

    fake_probe(2, 0x0180);
    fake.present |= 4;
    memcpy(mapping[0], fake.rom[2], 8);
    ds18b20_bind(&sensor, mapping);
    TEST_ASSERT_EQUAL_INT(DS18B20_WAITING, ds18b20_reading(&sensor, 0, fake.now_ms).quality);
    TEST_ASSERT_EQUAL_UINT32(0, ds18b20_reading(&sensor, 0, fake.now_ms).batch);
    poll_for(&sensor, 1000);
    TEST_ASSERT_EQUAL_INT(DS18B20_VALID, ds18b20_reading(&sensor, 0, fake.now_ms).quality);
    TEST_ASSERT_EQUAL_INT(2400, ds18b20_reading(&sensor, 0, fake.now_ms).centi_c);
    TEST_ASSERT_EQUAL_UINT32(ds18b20_reading(&sensor, 0, fake.now_ms).batch,
                              ds18b20_reading(&sensor, 2, fake.now_ms).batch);
}

static void bind_fake_probes(ds18b20_t *sensor, unsigned count)
{
    uint8_t mapping[DS18B20_ROLES][DS18B20_ROM_SIZE] = {{0}};
    for (unsigned role = 0; role < count; ++role) {
        memcpy(mapping[role], fake.rom[role], DS18B20_ROM_SIZE);
    }
    ds18b20_init(sensor, (ds18b20_bus_t){fake_reset, fake_read_bit, fake_write_bit});
    ds18b20_bind(sensor, mapping);
}

static void test_discovered_temperatures_do_not_bind_control_roles(void)
{
    ds18b20_t sensor;
    fake_probe(0, 0x0191);
    fake_probe(1, 0xff5e);
    fake.present = 3;
    bind_fake_probes(&sensor, 0);
    poll_for(&sensor, 1150);
    TEST_ASSERT_EQUAL_UINT8(2, sensor.probes_count);
    TEST_ASSERT_EQUAL_INT(DS18B20_UNBOUND, ds18b20_reading(&sensor, 0, fake.now_ms).quality);
    TEST_ASSERT_EQUAL_INT(-1013, ds18b20_reading(&sensor, sensor.probe_slot[0], fake.now_ms).centi_c);
    TEST_ASSERT_EQUAL_INT(2506, ds18b20_reading(&sensor, sensor.probe_slot[1], fake.now_ms).centi_c);

    uint8_t mapping[4][8] = {{0}};
    memcpy(mapping[2], fake.rom[0], 8);
    ds18b20_bind(&sensor, mapping);
    TEST_ASSERT_EQUAL_UINT8(2, sensor.probe_slot[1]);
    TEST_ASSERT_EQUAL_INT(DS18B20_WAITING, ds18b20_reading(&sensor, 2, fake.now_ms).quality);
    poll_for(&sensor, 1050);
    TEST_ASSERT_EQUAL_INT(2506, ds18b20_reading(&sensor, 2, fake.now_ms).centi_c);
    TEST_ASSERT_EQUAL_UINT(fake.conversions[1], fake.conversions[0]);
}

static void test_late_probe_requires_own_conversion_and_accepts_measured_85(void)
{
    ds18b20_t sensor;
    fake_probe(0, 0x0550); /* The real measurement and the power-on value match. */
    fake_probe(1, 0x0191);
    fake.present = 2;
    bind_fake_probes(&sensor, 2);

    poll_for(&sensor, 250);
    TEST_ASSERT_EQUAL_UINT(0, fake.conversions[0]);
    TEST_ASSERT_EQUAL_UINT(1, fake.conversions[1]);
    fake.present = 3;
    poll_for(&sensor, fake.converted_ms[1] + FAKE_CONVERSION_MS + 30u - fake.now_ms);

    ds18b20_reading_t water = ds18b20_reading(&sensor, 0, fake.now_ms);
    TEST_ASSERT_EQUAL_INT(DS18B20_UNAVAILABLE, water.quality);
    TEST_ASSERT_EQUAL_UINT32(0, water.seq);
    TEST_ASSERT_EQUAL_UINT32(UINT32_MAX, water.age_ms);
    TEST_ASSERT_EQUAL_INT(DS18B20_VALID, ds18b20_reading(&sensor, 1, fake.now_ms).quality);

    poll_for(&sensor, 920);
    water = ds18b20_reading(&sensor, 0, fake.now_ms);
    TEST_ASSERT_EQUAL_INT(DS18B20_VALID, water.quality);
    TEST_ASSERT_EQUAL_INT(8500, water.centi_c);
    TEST_ASSERT_EQUAL_UINT32(1, water.seq);
    TEST_ASSERT_EQUAL_UINT8(75, fake.eeprom[0][0]);
    TEST_ASSERT_EQUAL_UINT8(70, fake.scratchpad[0][3]);
    TEST_ASSERT_EQUAL_UINT8(0x7f, fake.scratchpad[0][4]);
}

static void test_data_line_dropout_does_not_refresh_previous_conversion(void)
{
    ds18b20_t sensor;
    fake_probe(0, 0x0191);
    fake_probe(1, 0x0191);
    fake.present = 3;
    bind_fake_probes(&sensor, 2);

    for (unsigned n = 0; n < 1200u && ds18b20_reading(&sensor, 1, fake.now_ms).seq == 0; ++n) {
        poll_for(&sensor, 1);
    }
    TEST_ASSERT_EQUAL_UINT32(1, ds18b20_reading(&sensor, 0, fake.now_ms).seq);
    TEST_ASSERT_EQUAL_UINT32(1, ds18b20_reading(&sensor, 1, fake.now_ms).seq);

    /* VDD stays up and the validated scratchpad marker survives this DQ dropout. */
    fake.present = 2;
    for (unsigned n = 0; n < 80u && fake.conversions[1] == 1; ++n) {
        poll_for(&sensor, 1);
    }
    TEST_ASSERT_EQUAL_UINT(1, fake.conversions[0]);
    TEST_ASSERT_EQUAL_UINT(2, fake.conversions[1]);
    fake.present = 3;
    poll_for(&sensor, FAKE_CONVERSION_MS + 60u);

    const ds18b20_reading_t water = ds18b20_reading(&sensor, 0, fake.now_ms);
    TEST_ASSERT_EQUAL_INT(DS18B20_UNAVAILABLE, water.quality);
    TEST_ASSERT_EQUAL_UINT32(1, water.seq);
    TEST_ASSERT_EQUAL_UINT32(2, ds18b20_reading(&sensor, 1, fake.now_ms).seq);
}

static void test_probe_reset_after_conversion_cannot_publish_power_on_temperature(void)
{
    ds18b20_t sensor;
    fake_probe(0, 0x0180);
    fake_probe(1, 0x0191);
    fake.present = 3;
    bind_fake_probes(&sensor, 2);

    poll_for(&sensor, 350);
    TEST_ASSERT_EQUAL_UINT(1, fake.conversions[0]);
    TEST_ASSERT_EQUAL_UINT(1, fake.conversions[1]);
    poll_for(&sensor, fake.converted_ms[0] + FAKE_CONVERSION_MS + 1u - fake.now_ms);
    TEST_ASSERT_EQUAL_UINT8(0, fake.converting & 1u);
    fake_power_on(0);
    poll_for(&sensor, 130);

    ds18b20_reading_t water = ds18b20_reading(&sensor, 0, fake.now_ms);
    TEST_ASSERT_EQUAL_INT(DS18B20_UNAVAILABLE, water.quality);
    TEST_ASSERT_EQUAL_UINT32(0, water.seq);
    TEST_ASSERT_EQUAL_INT(DS18B20_VALID, ds18b20_reading(&sensor, 1, fake.now_ms).quality);

    poll_for(&sensor, 920);
    water = ds18b20_reading(&sensor, 0, fake.now_ms);
    TEST_ASSERT_EQUAL_INT(DS18B20_VALID, water.quality);
    TEST_ASSERT_EQUAL_INT(2400, water.centi_c);
    TEST_ASSERT_EQUAL_UINT32(1, water.seq);
}

static void test_four_probes_keep_valid_cadence_across_discovery(void)
{
    ds18b20_t sensor;
    fake.present = 0x0f;
    for (unsigned role = 0; role < DS18B20_ROLES; ++role) {
        fake_probe(role, (uint16_t)(0x0190u + 16u * role));
    }
    bind_fake_probes(&sensor, DS18B20_ROLES);

    bool observed_partial_batch = false;
    bool observed_complete_batch = false;
    for (unsigned elapsed = 0; elapsed < 10000u; elapsed += 2u) {
        poll_for(&sensor, 1);
        ++fake.now_ms; /* Exercise a poll every 2 ms, including the discovery rescan. */
        if (elapsed >= 2200u) {
            const uint32_t first_batch = ds18b20_reading(&sensor, 0, fake.now_ms).batch;
            const uint32_t second_batch = ds18b20_reading(&sensor, 1, fake.now_ms).batch;
            const uint32_t third_batch = ds18b20_reading(&sensor, 2, fake.now_ms).batch;
            const bool same_batch = first_batch == second_batch && first_batch == third_batch;
            observed_partial_batch |= !same_batch;
            observed_complete_batch |= first_batch != 0 && same_batch;
            for (unsigned role = 0; role < DS18B20_ROLES; ++role) {
                const ds18b20_reading_t reading = ds18b20_reading(&sensor, role, fake.now_ms);
                TEST_ASSERT_EQUAL_INT(DS18B20_VALID, reading.quality);
                TEST_ASSERT_EQUAL_INT(2500 + 100 * (int)role, reading.centi_c);
                TEST_ASSERT_LESS_OR_EQUAL_UINT32(DS18B20_MAX_AGE_MS, reading.age_ms);
            }
        }
    }
    TEST_ASSERT_TRUE(observed_partial_batch);
    TEST_ASSERT_TRUE(observed_complete_batch);
    TEST_ASSERT_EQUAL_UINT8(4, sensor.probes_count);
    for (unsigned role = 0; role < DS18B20_ROLES; ++role) {
        TEST_ASSERT_GREATER_OR_EQUAL_UINT(6, ds18b20_reading(&sensor, role, fake.now_ms).seq);
    }
}

static void test_parasite_power_blocks_conversion(void)
{
    ds18b20_t sensor;
    fake.present = 3;
    fake.parasite_power = 2;
    fake_probe(0, 0x0191);
    fake_probe(1, 0x0191);
    bind_fake_probes(&sensor, 2);
    poll_for(&sensor, 1800);

    for (unsigned role = 0; role < 2; ++role) {
        TEST_ASSERT_EQUAL_UINT(0, fake.conversions[role]);
        TEST_ASSERT_EQUAL_INT(DS18B20_UNAVAILABLE, ds18b20_reading(&sensor, role, fake.now_ms).quality);
    }
    fake.parasite_power = 0;
    poll_for(&sensor, 1700);
    TEST_ASSERT_EQUAL_INT(DS18B20_VALID, ds18b20_reading(&sensor, 0, fake.now_ms).quality);
    TEST_ASSERT_EQUAL_INT(DS18B20_VALID, ds18b20_reading(&sensor, 1, fake.now_ms).quality);
}

static v2_slot_record_t slot(uint32_t generation, uint8_t flags)
{
    return (v2_slot_record_t){.generation = generation, .record = {
        .config = {.revision = 1, .flow_target_ml_min = 1000, .flow_k_ppl = 450, .ambient_preferred = V2_AMBIENT_AHT21},
        .flags = flags,
    }};
}

static void test_flow_repeated_and_estimated_values_do_not_refresh_control_sample(void)
{
    flow_period_t period = {0};
    flow_v2_sample_t sample = {0};
    flow_v2_publish(&sample, &period, 0, true, 1000, 0);
    v2_flow_t flow = flow_v2_reading(&sample, 1000, 900);
    TEST_ASSERT_EQUAL_UINT8(V2_WAITING, flow.quality);
    TEST_ASSERT_EQUAL_UINT32(UINT32_MAX, flow.age_ms);

    period.hat_us = 133333;
    flow_v2_publish(&sample, &period, 100, true, 1200, 20000);
    flow = flow_v2_reading(&sample, 1200, 900);
    TEST_ASSERT_EQUAL_UINT8(V2_VALID, flow.quality);
    TEST_ASSERT_EQUAL_UINT32(500, flow.ml_min);
    TEST_ASSERT_EQUAL_UINT32(20, flow.age_ms);
    TEST_ASSERT_EQUAL_UINT32(1, flow.seq);

    flow_v2_publish(&sample, &period, 110, false, 1400, 220000);
    flow = flow_v2_reading(&sample, 1400, 900);
    TEST_ASSERT_EQUAL_UINT8(V2_VALID, flow.quality);
    TEST_ASSERT_EQUAL_UINT32(500, flow.ml_min);
    TEST_ASSERT_EQUAL_UINT32(220, flow.age_ms);
    TEST_ASSERT_EQUAL_UINT32(1, flow.seq);
    TEST_ASSERT_EQUAL_UINT8(V2_EXPIRED, flow_v2_reading(&sample, 3181, 900).quality);

    flow_v2_publish(&sample, &period, 46, false, 2380, 1200000);
    flow = flow_v2_reading(&sample, 2380, 900);
    TEST_ASSERT_EQUAL_UINT8(V2_DISPLAY_ESTIMATE, flow.quality);
    TEST_ASSERT_EQUAL_UINT32(230, flow.ml_min);
    TEST_ASSERT_EQUAL_UINT32(1200, flow.age_ms);
    TEST_ASSERT_EQUAL_UINT32(1, flow.seq);
    TEST_ASSERT_EQUAL_UINT8(V2_UNAVAILABLE, flow_v2_reading(&sample, 2380, 0).quality);
}

typedef struct {
    flow_v2_meter_t meter;
    flow_v2_capture_t capture;
    uint32_t k_ppl;
} flow_trace_t;

static flow_trace_t flow_trace(uint32_t k_ppl, uint32_t target_ml_min)
{
    return (flow_trace_t){.k_ppl = k_ppl, .capture.min_interval_us = flow_v2_min_interval(k_ppl, target_ml_min)};
}

static void flow_trace_edge(flow_trace_t *trace, uint32_t now_us)
{
    flow_v2_capture_edge(&trace->capture, now_us);
}

static v2_flow_t flow_trace_publish(flow_trace_t *trace, uint32_t now_ms)
{
    flow_v2_capture_t snapshot;
    flow_v2_snapshot(&trace->capture, &snapshot);
    flow_v2_estimate(&trace->meter, &snapshot, now_ms, now_ms * 1000u);
    return flow_v2_reading(&trace->meter.sample, now_ms, trace->k_ppl);
}

static bool record_in_memory(void *context, const v2_record_t *record)
{
    (void)context;
    return v2_record_valid(record);
}

static void test_dense_meter_counts_four_ms_pulses_and_refuses_aliased_feedback(void)
{
    flow_trace_t trace = flow_trace(10000, 1500);
    v2_slot_record_t ready = slot(1, 0);
    ready.record.config.flow_k_ppl = 10000;
    ready.record.config.flow_target_ml_min = 1500;
    const v2_ops_t ops = {.commit = record_in_memory};
    controller_v2_t board;
    controller_v2_init(&board, &ops, 1, true, &ready.record, false);
    v2_inputs_t inputs = {.current = {.quality = V2_VALID, .raw_ma = 350}};
    uint32_t edge_us = 0;
    for (uint32_t now_ms = 200; now_ms <= 4000; now_ms += FLOW_WINDOW_MIN_MS) {
        for (; edge_us <= now_ms * 1000u; edge_us += 4000) flow_trace_edge(&trace, edge_us);
        inputs.flow = flow_trace_publish(&trace, now_ms);
        TEST_ASSERT_EQUAL_UINT8(V2_VALID, inputs.flow.quality);
        TEST_ASSERT_EQUAL_UINT32(1500, inputs.flow.ml_min);
        TEST_ASSERT_EQUAL_UINT32(now_ms / 200, inputs.flow.seq);
        ++inputs.current.seq;
        inputs.rpm_window_ms = now_ms;
        inputs.rpm_valid = 7;
        inputs.rpm[0] = inputs.rpm[1] = inputs.rpm[2] = 1800;
        controller_v2_step(&board, now_ms, &inputs);
    }
    TEST_ASSERT_EQUAL_UINT32(1001, trace.capture.count);
    TEST_ASSERT_EQUAL_UINT8(V2_LOOP_CLOSED, board.status.pump_loop);
    for (; edge_us <= 4200000; edge_us += 1000) flow_trace_edge(&trace, edge_us);
    inputs.flow = flow_trace_publish(&trace, 4200);
    TEST_ASSERT_EQUAL_UINT8(V2_UNAVAILABLE, inputs.flow.quality);
    TEST_ASSERT_EQUAL_UINT32(20, inputs.flow.seq);
    ++inputs.current.seq;
    controller_v2_step(&board, 4200, &inputs);
    TEST_ASSERT_EQUAL_UINT8(V2_LOOP_FALLBACK, board.status.pump_loop);
    flow_trace_edge(&trace, 4204000);
    TEST_ASSERT_EQUAL_UINT8(V2_EXPIRED, flow_trace_publish(&trace, 4204).quality);
    for (uint32_t t = 4208000; t <= 4400000; t += 4000) flow_trace_edge(&trace, t);
    inputs.flow = flow_trace_publish(&trace, 4400);
    TEST_ASSERT_EQUAL_UINT8(V2_VALID, inputs.flow.quality);
    TEST_ASSERT_EQUAL_UINT32(21, inputs.flow.seq);
    TEST_ASSERT_EQUAL_UINT32(1500, inputs.flow.ml_min);
}

static void test_default_gate_boundary_and_preexisting_unmeasurable_config(void)
{
    flow_trace_t trace = flow_trace(450, 1500);
    TEST_ASSERT_EQUAL_UINT32(5000, trace.capture.min_interval_us);
    flow_trace_edge(&trace, UINT32_MAX - 1000);
    flow_trace_edge(&trace, 3998); /* 4999 us since the accepted edge, across wrap */
    TEST_ASSERT_EQUAL_UINT32(1, trace.capture.count);
    flow_trace_edge(&trace, 3999);
    TEST_ASSERT_EQUAL_UINT32(2, trace.capture.count);
    TEST_ASSERT_FALSE(flow_edge_accepts(4999, 0, true));
    TEST_ASSERT_TRUE(flow_edge_accepts(5000, 0, true));
    TEST_ASSERT_EQUAL_UINT32(2000, flow_v2_min_interval(10000, 3000));
    TEST_ASSERT_EQUAL_UINT32(0, flow_v2_min_interval(10000, 3001));
    TEST_ASSERT_EQUAL_UINT32(0, flow_v2_min_interval(1, 1));

    v2_slot_record_t old = slot(2, 0), decoded;
    old.record.config.flow_k_ppl = 100000;
    old.record.config.flow_target_ml_min = 30000;
    v2_slot_pages_t pages;
    v2_slot_encode(&pages, &old);
    TEST_ASSERT_TRUE(v2_slot_decode(&decoded, &pages));
    controller_v2_t board;
    const v2_ops_t ops = {.commit = record_in_memory};
    controller_v2_init(&board, &ops, 1, true, &decoded.record, false);
    trace = flow_trace(board.record.config.flow_k_ppl, board.record.config.flow_target_ml_min);
    v2_inputs_t inputs = {.current = {.quality = V2_VALID, .raw_ma = 350}};
    for (uint32_t ms = 200; ms <= 10000; ms += 200) {
        flow_trace_edge(&trace, ms * 1000u);
        inputs.flow = flow_trace_publish(&trace, ms);
        TEST_ASSERT_EQUAL_UINT8(V2_UNAVAILABLE, inputs.flow.quality);
        ++inputs.current.seq;
        inputs.rpm_window_ms = ms;
        inputs.rpm_valid = 7;
        inputs.rpm[0] = inputs.rpm[1] = inputs.rpm[2] = 1800;
        controller_v2_step(&board, ms, &inputs);
    }
    TEST_ASSERT_EQUAL_UINT8(V2_LOOP_FALLBACK, board.status.pump_loop);
    TEST_ASSERT_EQUAL_UINT8(40, board.status.applied.duty[0]);
}

static void test_flow_control_is_valid_across_phases_at_five_litres_per_minute(void)
{
    const v2_slot_record_t ready = slot(1, 0);
    const v2_ops_t ops = {.commit = record_in_memory};
    for (uint32_t phase_ms = 0; phase_ms < FLOW_WINDOW_MIN_MS; ++phase_ms) {
        controller_v2_t board;
        controller_v2_init(&board, &ops, 1, true, &ready.record, false);
        v2_inputs_t inputs = {.current = {.quality = V2_VALID, .raw_ma = 350}};
        flow_trace_t trace = flow_trace(450, 1500);
        uint32_t pulse = 0;
        for (uint32_t now_ms = 200; now_ms <= 10000; now_ms += FLOW_WINDOW_MIN_MS) {
            uint32_t edge_us = phase_ms * 1000u + (pulse * 80000u) / 3u;
            while (edge_us <= now_ms * 1000u) {
                flow_trace_edge(&trace, edge_us);
                edge_us = phase_ms * 1000u + (++pulse * 80000u) / 3u;
            }
            const uint32_t previous_seq = trace.meter.sample.seq;
            inputs.flow = flow_trace_publish(&trace, now_ms);
            ++inputs.current.seq;
            inputs.rpm_window_ms = now_ms;
            inputs.rpm_valid = 7;
            inputs.rpm[0] = inputs.rpm[1] = inputs.rpm[2] = 1800;
            controller_v2_step(&board, now_ms, &inputs);
            if (now_ms >= 1000) {
                TEST_ASSERT_EQUAL_UINT8(V2_VALID, inputs.flow.quality);
                TEST_ASSERT_EQUAL_UINT32(5000, inputs.flow.ml_min);
                TEST_ASSERT_EQUAL_UINT32(previous_seq + 1u, inputs.flow.seq);
                if (now_ms < 1800) TEST_ASSERT_EQUAL_UINT8(V2_OUTPUT_CHECKING, board.status.output_state);
                else if (now_ms == 1800) TEST_ASSERT_EQUAL_UINT8(V2_LOOP_STARTUP, board.status.pump_loop);
                else if (now_ms == 2000) TEST_ASSERT_EQUAL_UINT8(V2_LOOP_RECOVERY, board.status.pump_loop);
                else TEST_ASSERT_EQUAL_UINT8(V2_LOOP_CLOSED, board.status.pump_loop);
            }
        }
        const v2_flow_t decaying = flow_trace_publish(&trace, 10600);
        TEST_ASSERT_EQUAL_UINT8(V2_DISPLAY_ESTIMATE, decaying.quality);
        inputs.flow = decaying;
        ++inputs.current.seq;
        controller_v2_step(&board, 10600, &inputs);
        TEST_ASSERT_EQUAL_UINT8(V2_LOOP_FALLBACK, board.status.pump_loop);
        TEST_ASSERT_EQUAL_UINT8(40, board.status.applied.duty[0]);
        TEST_ASSERT_EQUAL_UINT8(40, board.status.applied.duty[1]);
        const v2_flow_t stopped = flow_trace_publish(&trace, 14200);
        TEST_ASSERT_EQUAL_UINT8(V2_EXPIRED, stopped.quality);
        TEST_ASSERT_EQUAL_UINT32(0, stopped.ml_min);
        TEST_ASSERT_EQUAL_UINT32(decaying.seq, stopped.seq);
    }
}

static void test_flow_four_interval_rotor_locks_at_every_poll_phase(void)
{
    const uint32_t gaps_ms[] = {40, 60, 60, 40};
    for (uint32_t phase_ms = 0; phase_ms < FLOW_WINDOW_MIN_MS; ++phase_ms) {
        flow_trace_t trace = flow_trace(450, 1500);
        uint32_t edge_ms = phase_ms;
        unsigned pulse = 0;
        for (uint32_t ms = 200; ms <= 60000; ms += FLOW_WINDOW_MIN_MS) {
            while (edge_ms <= ms) {
                flow_trace_edge(&trace, edge_ms * 1000u);
                edge_ms += gaps_ms[pulse++ % 4];
            }
            const uint32_t previous_seq = trace.meter.sample.seq;
            const v2_flow_t reading = flow_trace_publish(&trace, ms);
            /* By 600 ms every phase has two full revolutions, by 800 ms three. */
            if (ms < 600) continue;
            TEST_ASSERT_EQUAL_UINT8(V2_VALID, reading.quality);
            TEST_ASSERT_EQUAL_UINT32(previous_seq + 1u, reading.seq);
            if (ms >= 800) TEST_ASSERT_EQUAL_UINT32(2670, reading.ml_min);
        }
    }
}

static void test_split_long_rotor_period_is_not_a_new_measurement(void)
{
    const unsigned periods[][3] = {{34, 58}, {37, 43, 58}};
    for (unsigned i = 0; i < 2; ++i) {
        flow_trace_t trace = flow_trace(450, 1500);
        unsigned edge = i ? 96 : 4;
        unsigned count = 0;
        v2_flow_t previous = {0};
        for (unsigned ms = 200; ms <= 1200; ms += 200) {
            while (edge <= ms) {
                if (edge == 1200) flow_trace_edge(&trace, 1171000);
                flow_trace_edge(&trace, edge * 1000u);
                edge += periods[i][count++ % (2 + i)];
            }
            const v2_flow_t sample = flow_trace_publish(&trace, ms);
            if (ms == 1200) {
                TEST_ASSERT_EQUAL_UINT8(V2_VALID, previous.quality);
                TEST_ASSERT_EQUAL_UINT8(V2_DISPLAY_ESTIMATE, sample.quality);
                TEST_ASSERT_EQUAL_UINT32(previous.seq, sample.seq);
                TEST_ASSERT_EQUAL_UINT32(previous.ml_min, sample.ml_min);
            }
            previous = sample;
        }
    }
}

static void test_flow_single_midpoint_edge_never_doubles_feedback(void)
{
    const uint32_t periods[] = {1333333, 444444, 222222, 151515, 88889, 26667};
    for (unsigned i = 0; i < sizeof periods / sizeof periods[0]; ++i) {
        const uint32_t period = periods[i];
        flow_trace_t trace = flow_trace(450, 600);
        for (unsigned j = 0; j <= 6; ++j) flow_trace_edge(&trace, j * period);
        const v2_flow_t before = flow_trace_publish(&trace, (6 * period + 999) / 1000);
        TEST_ASSERT_EQUAL_UINT8(V2_VALID, before.quality);
        flow_trace_edge(&trace, 6 * period + period / 2);
        flow_trace_edge(&trace, 7 * period);
        const v2_flow_t split = flow_trace_publish(&trace, (7 * period + 999) / 1000);
        TEST_ASSERT_EQUAL_UINT8(V2_DISPLAY_ESTIMATE, split.quality);
        TEST_ASSERT_EQUAL_UINT32(before.seq, split.seq);
        TEST_ASSERT_EQUAL_UINT32(before.ml_min, split.ml_min);

        flow_trace_edge(&trace, 8 * period);
        flow_trace_edge(&trace, 9 * period);
        const v2_flow_t resumed = flow_trace_publish(&trace, (9 * period + 999) / 1000);
        TEST_ASSERT_EQUAL_UINT8(V2_VALID, resumed.quality);
        TEST_ASSERT_EQUAL_UINT32(before.ml_min, resumed.ml_min);
    }
}

static void test_flow_uneven_spacing_preserves_total_volume(void)
{
    const uint32_t patterns[][3] = {
        {166667, 166667, 333333}, {133333, 133333, 400001}, {111111, 111111, 444445},
    };
    for (unsigned i = 0; i < sizeof patterns / sizeof patterns[0]; ++i) {
        flow_trace_t trace = flow_trace(450, 600);
        uint32_t edge = 0;
        unsigned count = 0;
        unsigned valid = 0;
        for (uint32_t ms = 200; ms <= 12000; ms += 200) {
            while (edge <= ms * 1000u) {
                flow_trace_edge(&trace, edge);
                edge += patterns[i][count++ % 3];
            }
            const v2_flow_t reading = flow_trace_publish(&trace, ms);
            if (ms >= 4000 && reading.quality == V2_VALID) {
                ++valid;
                TEST_ASSERT_EQUAL_UINT32(600, reading.ml_min);
            }
        }
        TEST_ASSERT_GREATER_THAN_UINT(30, valid);
    }
}

/* GP7 trace, 2026-12-14. Timestamps relative to uptime 276 s. The
 * first four seconds warm the filter. No edges were rejected at capture. */
static void test_flow_continuous_but_irregular_rotor(void)
{
    const uint32_t stamps[] = {
        8177, 480703, 1015189, 1539670, 2044713, 2478679, 3018922, 3604056,
        4151492, 4829723, 5445088, 6095657, 6522164, 7026095, 7622860, 8070233,
        8606086, 9159035, 9485717, 9852617, 10181189, 10561163, 11182130, 11898309,
        12345836, 12904000, 13413097, 13810581, 14139246, 14538963, 14948946,
        15525280, 16188340, 16869962, 17654414, 18409312, 19025054, 19548238,
        20042009, 20578721, 21204606, 21713341, 22074949, 22689034, 23424654,
        23974591, 24451649, 24813015, 25326619, 25804330, 26186774, 26515168,
        27091832, 27695577, 28055876, 28415400, 28819829,
    };
    flow_trace_t trace = flow_trace(450, 600);
    unsigned i = 0, valid = 0, sum = 0;
    for (uint32_t ms = 2; ms < 29000; ms += 200) {
        while (i < sizeof stamps / sizeof stamps[0] && stamps[i] <= ms * 1000u) {
            flow_trace_edge(&trace, stamps[i++]);
        }
        const v2_flow_t reading = flow_trace_publish(&trace, ms);
        if (ms < 4000) continue;
        TEST_ASSERT_LESS_THAN_UINT32(1200, reading.age_ms);
        if (reading.quality == V2_VALID) {
            ++valid;
            sum += reading.ml_min;
        }
    }
    TEST_ASSERT_GREATER_OR_EQUAL_UINT(110, valid);
    /* 48 complete intervals in 24.668 s at K450. No reference volume was measured. */
    TEST_ASSERT_UINT32_WITHIN(10, 259, sum / valid);
}

static void test_flow_sparse_restart_cannot_refresh_control(void)
{
    flow_trace_t trace = flow_trace(450, 600);
    flow_trace_edge(&trace, 0);
    flow_trace_edge(&trace, 5413396);
    const v2_flow_t slow = flow_trace_publish(&trace, 5600);
    TEST_ASSERT_EQUAL_UINT8(V2_DISPLAY_ESTIMATE, slow.quality);
    TEST_ASSERT_EQUAL_UINT32(0, slow.seq);
    TEST_ASSERT_EQUAL_UINT32(20, slow.ml_min);
    for (unsigned i = 1; i <= 3; ++i) flow_trace_edge(&trace, 5413396 + 300000 * i);
    const v2_flow_t resumed = flow_trace_publish(&trace, 6400);
    TEST_ASSERT_EQUAL_UINT8(V2_VALID, resumed.quality);
    TEST_ASSERT_EQUAL_UINT32(440, resumed.ml_min);
}

static void test_flow_confirmed_slowdown_does_not_reuse_faster_history(void)
{
    flow_trace_t trace = flow_trace(450, 600);
    for (unsigned i = 0; i <= 12; ++i) flow_trace_edge(&trace, i * 100000u);
    TEST_ASSERT_EQUAL_UINT32(1330, flow_trace_publish(&trace, 1200).ml_min);
    for (uint32_t ms = 1400; ms <= 3800; ms += 200) {
        flow_trace_edge(&trace, ms * 1000u);
        const v2_flow_t reading = flow_trace_publish(&trace, ms);
        if (ms == 1400) {
            TEST_ASSERT_EQUAL_UINT8(V2_DISPLAY_ESTIMATE, reading.quality);
        } else {
            TEST_ASSERT_EQUAL_UINT8(V2_VALID, reading.quality);
            TEST_ASSERT_EQUAL_UINT32(670, reading.ml_min);
        }
    }
}

static void test_flow_acceleration_waits_for_three_periods_even_with_a_full_window(void)
{
    flow_trace_t trace = flow_trace(450, 600);
    for (unsigned i = 0; i <= 10; ++i) flow_trace_edge(&trace, i * 400000u);
    const v2_flow_t before = flow_trace_publish(&trace, 4000);
    TEST_ASSERT_EQUAL_UINT8(V2_VALID, before.quality);
    TEST_ASSERT_EQUAL_UINT32(330, before.ml_min);

    for (unsigned i = 1; i <= 4; ++i) {
        flow_trace_edge(&trace, 4000000u + i * 250000u);
        const v2_flow_t reading = flow_trace_publish(&trace, 4000u + i * 250u);
        if (i < 3) {
            TEST_ASSERT_EQUAL_UINT8(V2_DISPLAY_ESTIMATE, reading.quality);
            TEST_ASSERT_EQUAL_UINT32(before.seq, reading.seq);
            TEST_ASSERT_EQUAL_UINT32(i * 250u, reading.age_ms);
            TEST_ASSERT_EQUAL_UINT32(before.ml_min, reading.ml_min);
        } else {
            TEST_ASSERT_EQUAL_UINT8(V2_VALID, reading.quality);
            TEST_ASSERT_EQUAL_UINT32(before.seq + i - 2u, reading.seq);
            TEST_ASSERT_EQUAL_UINT32(530, reading.ml_min);
            TEST_ASSERT_EQUAL_UINT8(i, trace.meter.period.intervals);
            TEST_ASSERT_EQUAL_UINT32(i * 250000u, trace.meter.period.span_us);
        }
    }
}

static void test_flow_slow_alternating_periods_use_six_intervals_in_both_phases(void)
{
    flow_trace_t trace = flow_trace(450, 600);
    uint32_t edge = 0;
    flow_trace_edge(&trace, edge);
    for (unsigned i = 1; i <= 8; ++i) {
        edge += i % 2 ? 2650000u : 3400000u;
        flow_trace_edge(&trace, edge);
        const uint32_t seq = trace.meter.sample.seq;
        const v2_flow_t reading = flow_trace_publish(&trace, edge / 1000u);
        if (i < 6) continue;
        TEST_ASSERT_EQUAL_UINT8(6, trace.meter.period.intervals);
        TEST_ASSERT_EQUAL_UINT32(18150000, trace.meter.period.span_us);
        TEST_ASSERT_EQUAL_UINT32(40, reading.ml_min);
        TEST_ASSERT_EQUAL_UINT8(V2_DISPLAY_ESTIMATE, reading.quality);
        TEST_ASSERT_EQUAL_UINT32(seq, reading.seq);
    }
}

static void test_flow_control_limit_uses_the_exact_span_before_rounding(void)
{
    for (uint32_t extra_us = 0; extra_us <= 2; ++extra_us) {
        flow_trace_t trace = flow_trace(450, 600);
        flow_trace_edge(&trace, 0);
        flow_trace_edge(&trace, 3000000);
        const v2_flow_t first = flow_trace_publish(&trace, 3000);
        TEST_ASSERT_EQUAL_UINT8(V2_VALID, first.quality);
        flow_trace_edge(&trace, 6000000 + extra_us);
        flow_trace_publish(&trace, 6200);
        flow_trace_edge(&trace, 9000000 + extra_us);
        const v2_flow_t reading = flow_trace_publish(&trace, 9200);
        TEST_ASSERT_EQUAL_UINT32(9000000 + extra_us, trace.meter.period.span_us);
        TEST_ASSERT_EQUAL_UINT32(40, reading.ml_min);
        if (extra_us) {
            TEST_ASSERT_EQUAL_UINT8(V2_DISPLAY_ESTIMATE, reading.quality);
            TEST_ASSERT_EQUAL_UINT32(first.seq, reading.seq);
            TEST_ASSERT_EQUAL_UINT32(6200, reading.age_ms);
        } else {
            TEST_ASSERT_EQUAL_UINT8(V2_VALID, reading.quality);
            TEST_ASSERT_EQUAL_UINT32(first.seq + 2u, reading.seq);
        }
    }
}

static void test_flow_extra_edge_at_old_speed_keeps_the_slow_display_bound(void)
{
    flow_trace_t trace = flow_trace(450, 600);
    for (unsigned i = 0; i <= 11; ++i) flow_trace_edge(&trace, i * 100000u);
    const v2_flow_t before = flow_trace_publish(&trace, 1200);
    TEST_ASSERT_EQUAL_UINT32(1330, before.ml_min);
    /* A 150 ms gap fits the jitter window, but the preceding 100 ms
     * intervals were uniform. One extra edge cannot confirm a new rate. */
    flow_trace_t moderate = trace;
    flow_trace_edge(&moderate, 1250000);
    flow_trace_edge(&moderate, 1350000);
    const v2_flow_t bounded = flow_trace_publish(&moderate, 1400);
    TEST_ASSERT_EQUAL_UINT32(890, bounded.ml_min);
    TEST_ASSERT_EQUAL_UINT8(V2_DISPLAY_ESTIMATE, bounded.quality);
    TEST_ASSERT_EQUAL_UINT32(before.seq, bounded.seq);

    flow_trace_edge(&trace, 1500000);
    flow_trace_t same_poll = trace;
    const v2_flow_t slow = flow_trace_publish(&trace, 1500);
    TEST_ASSERT_EQUAL_UINT32(330, slow.ml_min);
    TEST_ASSERT_EQUAL_UINT8(V2_DISPLAY_ESTIMATE, slow.quality);
    flow_trace_edge(&trace, 1600000);
    const v2_flow_t extra = flow_trace_publish(&trace, 1700);
    TEST_ASSERT_EQUAL_UINT32(slow.ml_min, extra.ml_min);
    TEST_ASSERT_EQUAL_UINT8(V2_DISPLAY_ESTIMATE, extra.quality);
    TEST_ASSERT_EQUAL_UINT32(before.seq, extra.seq);
    TEST_ASSERT_EQUAL_UINT32(600, extra.age_ms);

    /* The 400 ms gap and extra edge can also arrive in one snapshot. */
    flow_trace_edge(&same_poll, 1600000);
    const v2_flow_t together = flow_trace_publish(&same_poll, 1700);
    TEST_ASSERT_EQUAL_UINT32(slow.ml_min, together.ml_min);
    TEST_ASSERT_EQUAL_UINT8(V2_DISPLAY_ESTIMATE, together.quality);
    TEST_ASSERT_EQUAL_UINT32(before.seq, together.seq);

    flow_trace_edge(&trace, 1700000);
    flow_trace_edge(&trace, 1800000);
    const v2_flow_t resumed = flow_trace_publish(&trace, 1900);
    TEST_ASSERT_EQUAL_UINT8(V2_VALID, resumed.quality);
    TEST_ASSERT_EQUAL_UINT32(before.ml_min, resumed.ml_min);
}

static void test_flow_step_loss_timeout_and_restart(void)
{
    flow_trace_t trace = flow_trace(450, 600);
    for (unsigned i = 0; i <= 6; ++i) flow_trace_edge(&trace, i * 222222u);
    const v2_flow_t base = flow_trace_publish(&trace, 1400);
    TEST_ASSERT_EQUAL_UINT32(600, base.ml_min);

    uint32_t edge = 6 * 222222u;
    for (unsigned i = 0; i < 2; ++i) {
        edge += 111111;
        flow_trace_edge(&trace, edge);
    }
    TEST_ASSERT_EQUAL_UINT32(base.seq, flow_trace_publish(&trace, 1600).seq);
    edge += 111111;
    flow_trace_edge(&trace, edge);
    const v2_flow_t fast = flow_trace_publish(&trace, 1800);
    TEST_ASSERT_EQUAL_UINT8(V2_VALID, fast.quality);
    TEST_ASSERT_EQUAL_UINT32(1200, fast.ml_min);

    edge += 222222; /* missing pulse, or the start of a slowdown */
    flow_trace_edge(&trace, edge);
    const v2_flow_t suspect = flow_trace_publish(&trace, 2000);
    TEST_ASSERT_EQUAL_UINT8(V2_DISPLAY_ESTIMATE, suspect.quality);
    TEST_ASSERT_EQUAL_UINT32(fast.seq, suspect.seq);
    TEST_ASSERT_EQUAL_UINT32(600, suspect.ml_min);
    flow_trace_edge(&trace, edge + 222222);
    const v2_flow_t slow = flow_trace_publish(&trace, 2200);
    TEST_ASSERT_EQUAL_UINT8(V2_VALID, slow.quality);
    TEST_ASSERT_EQUAL_UINT32(600, slow.ml_min);

    TEST_ASSERT_EQUAL_UINT8(V2_EXPIRED, flow_trace_publish(&trace, 6400).quality);
    flow_trace_edge(&trace, 6500000);
    const v2_flow_t lone = flow_trace_publish(&trace, 6600);
    TEST_ASSERT_EQUAL_UINT32(slow.seq, lone.seq);
    TEST_ASSERT_EQUAL_UINT8(V2_EXPIRED, lone.quality);
    flow_trace_edge(&trace, 6722222);
    const v2_flow_t restart = flow_trace_publish(&trace, 6800);
    TEST_ASSERT_EQUAL_UINT8(V2_VALID, restart.quality);
    TEST_ASSERT_EQUAL_UINT32(600, restart.ml_min);
}

static void test_flow_overwritten_stamps_do_not_confirm_a_short_pair(void)
{
    flow_trace_t trace = flow_trace(450, 600);
    flow_trace_edge(&trace, 0);
    flow_trace_edge(&trace, 80000);
    const v2_flow_t before = flow_trace_publish(&trace, 100);
    flow_trace_edge(&trace, 105000);
    TEST_ASSERT_EQUAL_UINT8(V2_DISPLAY_ESTIMATE, flow_trace_publish(&trace, 110).quality);
    uint32_t edge = 105000;
    for (unsigned i = 0; i < FLOW_TS_RING; ++i) {
        edge += 80000;
        flow_trace_edge(&trace, edge);
    }
    flow_trace_edge(&trace, edge + 25000);
    flow_trace_edge(&trace, edge + 50000);
    const v2_flow_t pair = flow_trace_publish(&trace, edge / 1000 + 50);
    TEST_ASSERT_EQUAL_UINT8(V2_DISPLAY_ESTIMATE, pair.quality);
    TEST_ASSERT_EQUAL_UINT32(before.seq, pair.seq);
    flow_trace_edge(&trace, edge + 75000);
    const v2_flow_t confirmed = flow_trace_publish(&trace, edge / 1000 + 75);
    TEST_ASSERT_EQUAL_UINT8(V2_VALID, confirmed.quality);
    TEST_ASSERT_EQUAL_UINT32(5330, confirmed.ml_min);
}

static void test_flow_isolated_extra_edges_do_not_relock_the_period(void)
{
    flow_trace_t trace = flow_trace(450, 1500);
    for (uint32_t edge_us = 0; edge_us <= 560000; edge_us += 80000) {
        flow_trace_edge(&trace, edge_us);
    }
    const v2_flow_t before = flow_trace_publish(&trace, 560);
    TEST_ASSERT_EQUAL_UINT8(V2_VALID, before.quality);
    TEST_ASSERT_EQUAL_UINT32(1670, before.ml_min);

    flow_trace_edge(&trace, 562000);  /* rejected by the ISR's minimum spacing */
    flow_trace_edge(&trace, 585000);  /* accepted at the ISR, rejected by the period filter */
    const v2_flow_t suspect = flow_trace_publish(&trace, 600);
    TEST_ASSERT_EQUAL_UINT8(V2_DISPLAY_ESTIMATE, suspect.quality);
    TEST_ASSERT_EQUAL_UINT32(before.seq, suspect.seq);
    flow_trace_edge(&trace, 640000);
    flow_trace_edge(&trace, 720000);
    flow_trace_edge(&trace, 800000);
    const v2_flow_t resumed = flow_trace_publish(&trace, 800);
    TEST_ASSERT_EQUAL_UINT8(V2_VALID, resumed.quality);
    TEST_ASSERT_EQUAL_UINT32(before.ml_min, resumed.ml_min);
    TEST_ASSERT_EQUAL_UINT32(80000, trace.meter.period.hat_us);
}

static void test_flow_one_extra_edge_cannot_relock_an_established_high_flow(void)
{
    flow_trace_t trace = flow_trace(450, 1500);
    for (uint32_t i = 0; i < 8; ++i) flow_trace_edge(&trace, i * 80000u / 3u);
    const v2_flow_t before = flow_trace_publish(&trace, 200);
    TEST_ASSERT_EQUAL_UINT8(V2_VALID, before.quality);
    for (uint32_t i = 8; i < 15; ++i) flow_trace_edge(&trace, i * 80000u / 3u);
    flow_trace_edge(&trace, 386667);  /* splits the last 26.7 ms period in two */
    flow_trace_edge(&trace, 400000);
    const v2_flow_t suspect = flow_trace_publish(&trace, 400);
    TEST_ASSERT_EQUAL_UINT8(V2_DISPLAY_ESTIMATE, suspect.quality);
    TEST_ASSERT_EQUAL_UINT32(before.seq, suspect.seq);
    TEST_ASSERT_EQUAL_UINT32(5000, suspect.ml_min);
    for (uint32_t i = 16; i <= 22; ++i) flow_trace_edge(&trace, i * 80000u / 3u);
    const v2_flow_t resumed = flow_trace_publish(&trace, 600);
    TEST_ASSERT_EQUAL_UINT8(V2_VALID, resumed.quality);
    TEST_ASSERT_EQUAL_UINT32(5000, resumed.ml_min);
}

static void test_flow_one_extra_edge_preserves_the_pending_slow_period(void)
{
    flow_trace_t trace = flow_trace(450, 1500);
    for (uint32_t edge_us = 0; edge_us <= 400000; edge_us += 80000) {
        if (edge_us == 240000) flow_trace_publish(&trace, 200);
        flow_trace_edge(&trace, edge_us);
    }
    const v2_flow_t before = flow_trace_publish(&trace, 400);
    TEST_ASSERT_EQUAL_UINT8(V2_VALID, before.quality);
    TEST_ASSERT_EQUAL_UINT16(167, trace.meter.sample.display_x100);

    for (uint32_t now_ms = 600; now_ms <= 1600; now_ms += FLOW_WINDOW_MIN_MS) {
        flow_trace_publish(&trace, now_ms);
    }
    TEST_ASSERT_EQUAL_UINT16(11, trace.meter.sample.display_x100);

    flow_trace_edge(&trace, 1733333);  /* first complete period at 0.10 L/min */
    flow_trace_edge(&trace, 1743333);  /* extra edge passes the ISR spacing gate */
    const v2_flow_t suspect = flow_trace_publish(&trace, 1800);
    TEST_ASSERT_EQUAL_UINT16(10, trace.meter.sample.display_x100);
    TEST_ASSERT_EQUAL_UINT8(V2_DISPLAY_ESTIMATE, suspect.quality);
    TEST_ASSERT_EQUAL_UINT32(100, suspect.ml_min);
    TEST_ASSERT_EQUAL_UINT32(before.seq, suspect.seq);
    TEST_ASSERT_EQUAL_UINT32(1400, suspect.age_ms);

    flow_trace_edge(&trace, 3066666);
    const v2_flow_t resumed = flow_trace_publish(&trace, 3200);
    TEST_ASSERT_EQUAL_UINT16(10, trace.meter.sample.display_x100);
    TEST_ASSERT_EQUAL_UINT8(V2_VALID, resumed.quality);
    TEST_ASSERT_EQUAL_UINT32(100, resumed.ml_min);
    TEST_ASSERT_EQUAL_UINT32(before.seq + 1u, resumed.seq);
}

static void test_flow_first_slow_period_can_lock_after_an_extra_edge(void)
{
    flow_trace_t trace = flow_trace(450, 1500);
    flow_trace_edge(&trace, 0);
    flow_trace_edge(&trace, 10000);
    const v2_flow_t waiting = flow_trace_publish(&trace, 200);
    TEST_ASSERT_EQUAL_UINT8(V2_WAITING, waiting.quality);
    TEST_ASSERT_EQUAL_UINT16(0, trace.meter.sample.display_x100);

    flow_trace_edge(&trace, 1343333);
    const v2_flow_t first = flow_trace_publish(&trace, 1400);
    TEST_ASSERT_EQUAL_UINT8(V2_VALID, first.quality);
    TEST_ASSERT_EQUAL_UINT16(10, trace.meter.sample.display_x100);
    TEST_ASSERT_EQUAL_UINT32(100, first.ml_min);
    TEST_ASSERT_EQUAL_UINT32(1, first.seq);
}

static void test_flow_high_period_confirmation_restarts_after_interruption(void)
{
    flow_trace_t trace = flow_trace(450, 1500);
    flow_trace_edge(&trace, 0);
    flow_trace_edge(&trace, 80000);
    flow_trace_edge(&trace, 160000);
    const v2_flow_t before = flow_trace_publish(&trace, 200);
    TEST_ASSERT_EQUAL_UINT8(V2_VALID, before.quality);

    flow_trace_edge(&trace, 240000);
    flow_trace_edge(&trace, 265000);
    const v2_flow_t candidate = flow_trace_publish(&trace, 400);
    TEST_ASSERT_EQUAL_UINT8(V2_DISPLAY_ESTIMATE, candidate.quality);
    TEST_ASSERT_EQUAL_UINT32(before.seq, candidate.seq);

    flow_trace_edge(&trace, 540000);  /* breaks the sequence of short intervals */
    flow_trace_edge(&trace, 565000);
    flow_trace_edge(&trace, 590000);
    flow_trace_edge(&trace, 600000);
    const v2_flow_t suspect = flow_trace_publish(&trace, 600);
    TEST_ASSERT_EQUAL_UINT16(167, trace.meter.sample.display_x100);
    TEST_ASSERT_EQUAL_UINT8(V2_DISPLAY_ESTIMATE, suspect.quality);
    TEST_ASSERT_EQUAL_UINT32(before.seq, suspect.seq);

    for (uint32_t edge_us = 625000; edge_us <= 800000; edge_us += 25000) {
        flow_trace_edge(&trace, edge_us);
    }
    const v2_flow_t faster = flow_trace_publish(&trace, 800);
    TEST_ASSERT_EQUAL_UINT16(533, trace.meter.sample.display_x100);
    TEST_ASSERT_EQUAL_UINT8(V2_VALID, faster.quality);
    TEST_ASSERT_EQUAL_UINT32(5330, faster.ml_min);
    TEST_ASSERT_EQUAL_UINT32(before.seq + 1u, faster.seq);
}

static void test_flash_journal_requires_marker_and_recovers_after_torn_stop(void)
{
    v2_slot_pages_t a;
    v2_slot_pages_t b;
    v2_slot_record_t loaded;
    int active;
    const v2_slot_record_t running = slot(41, V2_RECORD_RUNNING);
    const v2_slot_record_t trip = slot(42, V2_RECORD_OCP | V2_RECORD_STOPPED);
    v2_slot_encode(&a, &running);
    memset(&b, UINT8_MAX, sizeof(b));
    TEST_ASSERT_EQUAL_INT(V2_STORAGE_LOADED, v2_slot_select(&loaded, &active, &a, &b));
    TEST_ASSERT_EQUAL_INT(0, active);
    TEST_ASSERT_EQUAL_UINT8(V2_RECORD_RUNNING, loaded.record.flags);

    v2_slot_encode(&b, &trip);
    TEST_ASSERT_EQUAL_INT(V2_STORAGE_LOADED, v2_slot_select(&loaded, &active, &a, &b));
    TEST_ASSERT_EQUAL_INT(1, active);
    TEST_ASSERT_EQUAL_UINT8(V2_RECORD_OCP | V2_RECORD_STOPPED, loaded.record.flags);
    TEST_ASSERT_EQUAL_UINT32(42, loaded.generation);
    TEST_ASSERT_EQUAL_UINT32(450, loaded.record.config.flow_k_ppl);

    memset(b.commit, UINT8_MAX, sizeof(b.commit));
    TEST_ASSERT_FALSE(v2_slot_decode(&loaded, &b));
    TEST_ASSERT_EQUAL_INT(V2_STORAGE_RECOVERED, v2_slot_select(&loaded, &active, &a, &b));
    TEST_ASSERT_EQUAL_INT(0, active);
    TEST_ASSERT_EQUAL_UINT8(V2_RECORD_RUNNING, loaded.record.flags);
}

static void test_interrupted_stop_blocks_the_previous_running_or_wake_record(void)
{
    v2_slot_pages_t a, b;
    v2_slot_record_t decoded;
    int active;
    const uint8_t reasons[] = {V2_RECORD_STOPPED, V2_RECORD_OCP,
                              V2_RECORD_CURRENT_LOST | V2_RECORD_WAIT};
    for (unsigned i = 0; i < sizeof(reasons); ++i) {
        v2_slot_record_t running = slot(19, V2_RECORD_RUNNING);
        if (i == 0) {
            running.record.flags = V2_RECORD_STOPPED;
            running.record.standby_id = 42;
        }
        v2_slot_encode(&a, &running);
        v2_stop_page(a.stop, reasons[i]);
        memset(&b, UINT8_MAX, sizeof(b));
        for (unsigned torn = 0; torn < 2; ++torn) {
            if (torn) b.data[0] = 'H';
            TEST_ASSERT_EQUAL_INT(V2_STORAGE_RECOVERED, v2_slot_select(&decoded, &active, &a, &b));
            TEST_ASSERT_EQUAL_UINT(V2_RECORD_STOPPED | reasons[i], decoded.record.flags);
            TEST_ASSERT_EQUAL_HEX64(0, decoded.record.standby_id);
            controller_v2_t c;
            const v2_ops_t ops = {0};
            controller_v2_init(&c, &ops, 1, true, &decoded.record, true);
            v2_inputs_t input = {.current = {.quality = V2_VALID}};
            for (unsigned t = 1; t <= 6001; t += 200) {
                ++input.current.seq;
                controller_v2_step(&c, t, &input);
                TEST_ASSERT_FALSE(c.launched);
                TEST_ASSERT_EQUAL_UINT(0, c.status.applied.switches);
            }
        }
        a.stop[1] = UINT8_MAX;
        TEST_ASSERT_EQUAL_INT(V2_STORAGE_RECOVERED, v2_slot_select(&decoded, &active, &a, &b));
        TEST_ASSERT_TRUE(decoded.record.flags & V2_RECORD_OCP);
        const v2_slot_record_t newer = slot(20, reasons[i]);
        v2_slot_encode(&b, &newer);
        TEST_ASSERT_EQUAL_INT(V2_STORAGE_LOADED, v2_slot_select(&decoded, &active, &a, &b));
        TEST_ASSERT_EQUAL_UINT(20, decoded.generation);
    }
}

static void test_standby_extension_rejects_spliced_generations(void)
{
    v2_slot_pages_t a, b;
    v2_slot_record_t decoded;
    v2_slot_record_t standby = slot(79, V2_RECORD_STOPPED);
    standby.record.standby_id = 42;
    standby.record.standby_device = 123;
    standby.record.standby_build = 456;
    v2_slot_encode(&a, &standby);
    TEST_ASSERT_TRUE(v2_slot_decode(&decoded, &a));
    TEST_ASSERT_EQUAL_HEX64(123, decoded.record.standby_device);
    TEST_ASSERT_EQUAL_HEX64(456, decoded.record.standby_build);
    for (unsigned i = 0; i < 2; ++i) {
        v2_slot_record_t stop = slot(i ? 79 : 80, V2_RECORD_STOPPED);
        if (i) stop.record.config.flow_target_ml_min += 100;
        v2_slot_encode(&b, &stop);
        memcpy(b.data + 153, a.data + 153, 32);
        TEST_ASSERT_FALSE(v2_slot_decode(&decoded, &b));
    }
    standby.record.tuning_saved = true;
    standby.record.tuning = (v2_tuning_t){.maximum = {100, 100}, .flow_stop_ms = 3000};
    v2_slot_encode(&b, &standby);
    TEST_ASSERT_EQUAL_UINT(3, b.data[4]);
    TEST_ASSERT_TRUE(v2_slot_decode(&decoded, &b));
    v2_slot_pages_t altered;
    standby.record.standby_id = 0;
    standby.record.tuning.maximum[0] = 95;
    v2_slot_encode(&altered, &standby);
    memcpy(altered.data + 153, b.data + 153, 32);
    TEST_ASSERT_FALSE(v2_slot_decode(&decoded, &altered));

    memcpy(a.data + 153, "PWR1", 4);
    uint32_t crc = usb_cdc_crc32(a.data, 165);
    for (unsigned i = 0; i < 4; ++i) a.data[165 + i] = (uint8_t)(crc >> (i * 8u));
    TEST_ASSERT_TRUE(v2_slot_decode(&decoded, &a));
    TEST_ASSERT_EQUAL_UINT(V2_RECORD_STOPPED, decoded.record.flags);
    TEST_ASSERT_EQUAL_HEX64(0, decoded.record.standby_id);
}

static void test_flash_corruption_is_not_treated_as_clean_boot(void)
{
    v2_slot_pages_t a;
    v2_slot_pages_t b;
    v2_slot_record_t loaded;
    int active;
    memset(&a, UINT8_MAX, sizeof(a));
    memset(&b, UINT8_MAX, sizeof(b));
    TEST_ASSERT_EQUAL_INT(V2_STORAGE_EMPTY, v2_slot_select(&loaded, &active, &a, &b));
    TEST_ASSERT_EQUAL_INT(-1, active);
    TEST_ASSERT_EQUAL_UINT32(0, loaded.generation);

    v2_slot_record_t standby = slot(79, V2_RECORD_STOPPED);
    standby.record.standby_id = UINT64_C(0x1234567812345678);
    v2_slot_encode(&a, &standby);
    TEST_ASSERT_TRUE(v2_slot_decode(&loaded, &a));
    TEST_ASSERT_EQUAL_HEX64(standby.record.standby_id, loaded.record.standby_id);
    a.data[160] ^= 1;
    TEST_ASSERT_FALSE(v2_slot_decode(&loaded, &a));

    const v2_slot_record_t ready = slot(80, 0);
    const v2_slot_record_t running = slot(81, V2_RECORD_RUNNING);
    v2_slot_encode(&a, &ready);
    v2_slot_encode(&b, &running);
    b.data[18] ^= 1;
    TEST_ASSERT_FALSE(v2_slot_decode(&loaded, &b));
    TEST_ASSERT_EQUAL_INT(V2_STORAGE_RECOVERED, v2_slot_select(&loaded, &active, &a, &b));
    TEST_ASSERT_EQUAL_INT(0, active);
    TEST_ASSERT_EQUAL_UINT8(0, loaded.record.flags);

    a.data[31] ^= 1;
    TEST_ASSERT_EQUAL_INT(V2_STORAGE_CORRUPT, v2_slot_select(&loaded, &active, &a, &b));
    TEST_ASSERT_EQUAL_INT(-1, active);
    TEST_ASSERT_EQUAL_UINT32(0, loaded.generation);
    v2_slot_encode(&a, &ready);
    v2_slot_encode(&b, &ready);
    TEST_ASSERT_EQUAL_INT(V2_STORAGE_CORRUPT, v2_slot_select(&loaded, &active, &a, &b));
    TEST_ASSERT_EQUAL_INT(-1, active);
    TEST_ASSERT_EQUAL_UINT32(80, loaded.generation);
    TEST_ASSERT_EQUAL_UINT32(0, loaded.record.config.revision);
}

static bool fake_stop_commit(void *context, const v2_record_t *record)
{
    (void)context;
    TEST_ASSERT_TRUE((record->flags & V2_RECORD_STOPPED) || record->config.revision == 1);
    return true;
}

static void test_boot_storage_fault_is_visible_while_outputs_stay_off(void)
{
    controller_v2_t board;
    const v2_ops_t ops = {.commit = fake_stop_commit};
    controller_v2_init(&board, &ops, 1, true, NULL, false);
    TEST_ASSERT_EQUAL_INT(V2_OUTPUT_CHECKING, board.status.output_state);
    TEST_ASSERT_FALSE(board.status.flags & V2_FLAG_STORAGE_ERROR);

    controller_v2_init(&board, &ops, 1, true, NULL, true);
    TEST_ASSERT_EQUAL_INT(V2_OUTPUT_WAITING, board.status.output_state);
    TEST_ASSERT_TRUE(board.status.flags & V2_FLAG_STORAGE_ERROR);
    const v2_inputs_t inputs = {.current = {.quality = V2_VALID, .seq = 1}};
    controller_v2_step(&board, 1, &inputs);
    TEST_ASSERT_EQUAL_INT(V2_OUTPUT_WAITING, board.status.output_state);
    TEST_ASSERT_EQUAL_UINT8(0, board.status.applied.switches);
    TEST_ASSERT_EQUAL_INT(V2_OK, controller_v2_stop(&board));
    TEST_ASSERT_EQUAL_INT(V2_OUTPUT_STOPPED, board.status.output_state);
    TEST_ASSERT_FALSE(board.status.flags & V2_FLAG_STORAGE_ERROR);

    const v2_slot_record_t recovered = slot(80, V2_RECORD_UNCERTAIN);
    controller_v2_init(&board, &ops, 1, true, &recovered.record, true);
    TEST_ASSERT_EQUAL_UINT32(1, board.record.config.revision);
    TEST_ASSERT_EQUAL_INT(V2_OUTPUT_WAITING, board.status.output_state);
    TEST_ASSERT_TRUE(board.status.flags & V2_FLAG_STORAGE_ERROR);
    controller_v2_step(&board, 1, &inputs);
    TEST_ASSERT_EQUAL_INT(V2_STATE_BLOCKED, controller_v2_start(&board, false));
    TEST_ASSERT_EQUAL_UINT8(0, board.status.applied.switches);
}

static void test_flash_journal_reads_original_and_calibrated_formats(void)
{
    v2_slot_record_t record = slot(1, V2_RECORD_STOPPED);
    const uint8_t roms[3][8] = {
        {0x28, 1, 0, 0, 0, 0, 0, 0x29},
        {0x28, 2, 0, 0, 0, 0, 0, 0x70},
        {0x28, 3, 0, 0, 0, 0, 0, 0x47},
    };
    memcpy(record.record.config.probe_rom, roms, sizeof(roms));
    v2_slot_pages_t before, calibrated;
    v2_slot_encode(&before, &record);
    TEST_ASSERT_EQUAL_UINT8(1, before.data[4]);
    record.generation = 2;
    record.record.water_curve[0] = (v2_temperature_curve_t){2500, 5500, {250, -5000, 6000}, 8};
    record.record.water_curve[1] = (v2_temperature_curve_t){2550, 5550, {-1250, 5000, -24000}, 9};
    v2_slot_encode(&calibrated, &record);
    TEST_ASSERT_EQUAL_UINT8(2, calibrated.data[4]);
    v2_slot_record_t decoded;
    TEST_ASSERT_TRUE(v2_slot_decode(&decoded, &calibrated));
    TEST_ASSERT_EQUAL_INT32(-24000, decoded.record.water_curve[1].coefficient[2]);
    TEST_ASSERT_EQUAL_UINT16(8, decoded.record.water_curve[0].rmse_centi_c);
    calibrated.data[80] ^= 1u;
    int active;
    TEST_ASSERT_EQUAL_INT(V2_STORAGE_RECOVERED, v2_slot_select(&decoded, &active, &before, &calibrated));
    TEST_ASSERT_EQUAL_INT(0, active);
    TEST_ASSERT_EQUAL_INT(0, decoded.record.water_curve[0].raw_max);
    TEST_ASSERT_EQUAL_INT(0, decoded.record.water_curve[1].raw_max);
}

static void test_tuning_record_preserves_curves_and_recovers_the_previous_stop_after_torn_write(void)
{
    v2_slot_record_t before = slot(1, V2_RECORD_STOPPED);
    const uint8_t roms[3][8] = {
        {0x28, 1, 0, 0, 0, 0, 0, 0x29},
        {0x28, 2, 0, 0, 0, 0, 0, 0x70},
        {0x28, 3, 0, 0, 0, 0, 0, 0x47},
    };
    memcpy(before.record.config.probe_rom, roms, sizeof(roms));
    before.record.water_curve[0] = (v2_temperature_curve_t){2500, 5500, {250, -5000, 6000}, 8};
    before.record.water_curve[1] = (v2_temperature_curve_t){2550, 5550, {-1250, 5000, -24000}, 9};
    before.record.tuning_saved = true;
    before.record.tuning = (v2_tuning_t){.maximum = {100, 100}, .flow_stop_ms = 3000,
        .water_count = 2, .water = {{3500, {45, 35}}, {4500, {75, 65}}}};
    v2_slot_pages_t saved, torn;
    v2_slot_encode(&saved, &before);
    TEST_ASSERT_EQUAL_UINT(3, saved.data[4]);
    v2_slot_record_t decoded;
    TEST_ASSERT_TRUE(v2_slot_decode(&decoded, &saved));
    TEST_ASSERT_EQUAL_UINT(3000, decoded.record.tuning.flow_stop_ms);
    TEST_ASSERT_EQUAL_UINT(75, decoded.record.tuning.water[1].floor[0]);
    TEST_ASSERT_EQUAL_INT32(-24000, decoded.record.water_curve[1].coefficient[2]);
    v2_slot_record_t after = before;
    ++after.generation;
    after.record.tuning.water[1].floor[0] = 80;
    v2_slot_encode(&torn, &after);
    torn.commit[0] = 0xffu;
    int active;
    TEST_ASSERT_EQUAL_UINT(V2_STORAGE_RECOVERED, v2_slot_select(&decoded, &active, &saved, &torn));
    TEST_ASSERT_EQUAL_INT(0, active);
    TEST_ASSERT_TRUE(decoded.record.flags & V2_RECORD_STOPPED);
    TEST_ASSERT_EQUAL_UINT(75, decoded.record.tuning.water[1].floor[0]);
}

static void test_candidate_flow_window_covers_long_period_and_expires_without_an_edge(void)
{
    const flow_period_t period = {.hat_us = 2666666u};
    flow_v2_sample_t sample = {0};
    flow_v2_publish(&sample, &period, 5, true, 3000, 0);
    flow_v2_publish(&sample, &period, 5, false, 5600, 2600000);
    TEST_ASSERT_EQUAL_UINT(V2_EXPIRED, flow_v2_reading(&sample, 5600, 450).quality);
    const v2_flow_t reading = flow_v2_reading_bounded(&sample, 5600, 450, 3000);
    TEST_ASSERT_EQUAL_UINT(V2_VALID, reading.quality);
    TEST_ASSERT_EQUAL_UINT(50, reading.ml_min);
    TEST_ASSERT_EQUAL_UINT(1, reading.seq);
    TEST_ASSERT_EQUAL_UINT(V2_EXPIRED, flow_v2_reading_bounded(&sample, 6001, 450, 3000).quality);
}

static void test_pending_flow_edge_is_consumed_at_the_sample_deadline(void)
{
    flow_trace_t trace = flow_trace(450, 400);
    flow_trace_edge(&trace, 100000);
    flow_trace_edge(&trace, 433333);
    flow_trace_publish(&trace, 600);
    flow_trace_edge(&trace, 766666);
    flow_trace_publish(&trace, 800);
    const v2_flow_t previous = flow_trace_publish(&trace, 1000);
    TEST_ASSERT_EQUAL_UINT8(V2_VALID, previous.quality);
    TEST_ASSERT_EQUAL_UINT32(400, previous.ml_min);
    TEST_ASSERT_EQUAL_UINT32(766666, previous.edge_us);

    // 3 Hz, next scheduled poll at 1200 ms. The old sample expires at 1168 ms.
    flow_trace_edge(&trace, 1100000);
    TEST_ASSERT_FALSE(flow_v2_refresh_due(&trace.meter, trace.capture.count, 1100, 400));
    TEST_ASSERT_TRUE(flow_v2_refresh_due(&trace.meter, trace.capture.count, 1168, 400));
    const v2_flow_t next = flow_trace_publish(&trace, 1168);
    TEST_ASSERT_EQUAL_UINT32(previous.seq + 1u, next.seq);
    TEST_ASSERT_EQUAL_UINT32(68, next.age_ms);
    TEST_ASSERT_EQUAL_UINT32(1100000, next.edge_us);
    TEST_ASSERT_EQUAL_UINT32(400, next.ml_min);
    TEST_ASSERT_FALSE(flow_v2_refresh_due(&trace.meter, trace.capture.count, 1501, 400));
    TEST_ASSERT_EQUAL_UINT8(V2_EXPIRED, flow_v2_reading_bounded(&trace.meter.sample, 1501, 450, 400).quality);
}

static void test_usb_recovery_preserves_minimum_spacing_after_a_completed_transfer(void)
{
    hwcc_usb_recovery_t recovery = {0};
    const uint32_t first = UINT32_MAX - 3000u;
    TEST_ASSERT_EQUAL_UINT(HWCC_USB_NO_ACTION, hwcc_usb_recovery_step(&recovery, first - 5000u, true, true, true, false, false));
    TEST_ASSERT_EQUAL_UINT(HWCC_USB_DETACH, hwcc_usb_recovery_step(&recovery, first, true, true, true, false, false));
    TEST_ASSERT_EQUAL_UINT(HWCC_USB_ATTACH, hwcc_usb_recovery_step(&recovery, first + 250u, true, false, false, false, false));
    TEST_ASSERT_EQUAL_UINT(HWCC_USB_RESTORED, hwcc_usb_recovery_step(&recovery, first + 1000u, true, true, false, false, true));
    TEST_ASSERT_EQUAL_UINT(0, recovery.attempts);
    TEST_ASSERT_EQUAL_UINT(HWCC_USB_NO_ACTION, hwcc_usb_recovery_step(&recovery, first + 1100u, true, true, true, false, false));
    TEST_ASSERT_EQUAL_UINT(HWCC_USB_NO_ACTION, hwcc_usb_recovery_step(&recovery, first + 6100u, true, true, true, false, false));
    TEST_ASSERT_EQUAL_UINT(HWCC_USB_NO_ACTION, hwcc_usb_recovery_step(&recovery, first + 9999u, true, true, true, false, false));
    TEST_ASSERT_EQUAL_UINT(HWCC_USB_DETACH, hwcc_usb_recovery_step(&recovery, first + 10000u, true, true, true, false, false));
    TEST_ASSERT_EQUAL_UINT(1, recovery.attempts);
}

static void test_usb_recovery_waits_for_an_independent_stall_and_bounds_attempts(void)
{
    hwcc_usb_recovery_t recovery = {0};
    TEST_ASSERT_EQUAL_UINT(HWCC_USB_NO_ACTION, hwcc_usb_recovery_step(&recovery, 9000, false, true, true, false, false));
    TEST_ASSERT_EQUAL_UINT(HWCC_USB_NO_ACTION, hwcc_usb_recovery_step(&recovery, 19000, true, false, true, false, false));
    TEST_ASSERT_EQUAL_UINT(HWCC_USB_NO_ACTION, hwcc_usb_recovery_step(&recovery, 20000, true, true, true, false, false));
    TEST_ASSERT_EQUAL_UINT(HWCC_USB_NO_ACTION, hwcc_usb_recovery_step(&recovery, 25100, true, true, true, false, true));
    TEST_ASSERT_EQUAL_UINT(HWCC_USB_NO_ACTION, hwcc_usb_recovery_step(&recovery, 26000, true, true, true, false, false));
    uint32_t at = 31000;
    for (unsigned i = 0; i < 3; ++i) {
        TEST_ASSERT_EQUAL_UINT(HWCC_USB_DETACH, hwcc_usb_recovery_step(&recovery, at, true, true, true, false, false));
        TEST_ASSERT_EQUAL_UINT(i + 1, recovery.attempts);
        TEST_ASSERT_EQUAL_UINT(HWCC_USB_NO_ACTION, hwcc_usb_recovery_step(&recovery, at + 100, true, false, false, false, false));
        TEST_ASSERT_EQUAL_UINT(HWCC_USB_ATTACH, hwcc_usb_recovery_step(&recovery, at + 250, true, false, false, false, false));
        TEST_ASSERT_EQUAL_UINT(HWCC_USB_NO_ACTION, hwcc_usb_recovery_step(&recovery, at + 1000, true, true, true, false, false));
        TEST_ASSERT_EQUAL_UINT(HWCC_USB_NO_ACTION, hwcc_usb_recovery_step(&recovery, at + 9000, true, true, true, false, false));
        at += 10000;
    }
    TEST_ASSERT_EQUAL_UINT(HWCC_USB_EXHAUSTED, hwcc_usb_recovery_step(&recovery, at, true, true, true, false, false));
    TEST_ASSERT_EQUAL_UINT(HWCC_USB_NO_ACTION, hwcc_usb_recovery_step(&recovery, at + 1, true, true, true, false, false));
    TEST_ASSERT_EQUAL_UINT(HWCC_USB_RESTORED, hwcc_usb_recovery_step(&recovery, at + 2, true, true, false, false, true));
    TEST_ASSERT_EQUAL_UINT(0, recovery.attempts);
}

void test_reset_during_cut_or_blank_erase_keeps_stop(void);
void test_watchdog_then_power_loss_preserves_operator_stop(void);
void test_watchdog_then_power_loss_preserves_overcurrent(void);
void test_power_loss_after_each_stop_write_and_later_trip(void);
void test_stop_page_must_be_erased_before_commit(void);
void test_standby_mismatch_survives_identity_rollback(void);
void test_only_post_enable_edge_can_confirm_flow(void);
void test_snapshot_publishes_tach_before_startup_deadline(void);
void test_startup_excludes_tach_window_spanning_pump_enable(void);

int main(void)
{
    UNITY_BEGIN();
    RUN_TEST(test_snapshot_publishes_tach_before_startup_deadline);
    RUN_TEST(test_startup_excludes_tach_window_spanning_pump_enable);
    RUN_TEST(test_only_post_enable_edge_can_confirm_flow);
    RUN_TEST(test_reset_during_cut_or_blank_erase_keeps_stop);
    RUN_TEST(test_watchdog_then_power_loss_preserves_operator_stop);
    RUN_TEST(test_watchdog_then_power_loss_preserves_overcurrent);
    RUN_TEST(test_power_loss_after_each_stop_write_and_later_trip);
    RUN_TEST(test_stop_page_must_be_erased_before_commit);
    RUN_TEST(test_standby_mismatch_survives_identity_rollback);

    RUN_TEST(test_probe_search_conversion_crc_and_binding_across_uptime_wrap);
    RUN_TEST(test_discovered_temperatures_do_not_bind_control_roles);
    RUN_TEST(test_late_probe_requires_own_conversion_and_accepts_measured_85);
    RUN_TEST(test_data_line_dropout_does_not_refresh_previous_conversion);
    RUN_TEST(test_probe_reset_after_conversion_cannot_publish_power_on_temperature);
    RUN_TEST(test_four_probes_keep_valid_cadence_across_discovery);
    RUN_TEST(test_parasite_power_blocks_conversion);
    RUN_TEST(test_flow_repeated_and_estimated_values_do_not_refresh_control_sample);
    RUN_TEST(test_dense_meter_counts_four_ms_pulses_and_refuses_aliased_feedback);
    RUN_TEST(test_default_gate_boundary_and_preexisting_unmeasurable_config);
    RUN_TEST(test_flow_control_is_valid_across_phases_at_five_litres_per_minute);
    RUN_TEST(test_flow_four_interval_rotor_locks_at_every_poll_phase);
    RUN_TEST(test_split_long_rotor_period_is_not_a_new_measurement);
    RUN_TEST(test_flow_single_midpoint_edge_never_doubles_feedback);
    RUN_TEST(test_flow_uneven_spacing_preserves_total_volume);
    RUN_TEST(test_flow_continuous_but_irregular_rotor);
    RUN_TEST(test_flow_sparse_restart_cannot_refresh_control);
    RUN_TEST(test_flow_confirmed_slowdown_does_not_reuse_faster_history);
    RUN_TEST(test_flow_acceleration_waits_for_three_periods_even_with_a_full_window);
    RUN_TEST(test_flow_slow_alternating_periods_use_six_intervals_in_both_phases);
    RUN_TEST(test_flow_control_limit_uses_the_exact_span_before_rounding);
    RUN_TEST(test_flow_extra_edge_at_old_speed_keeps_the_slow_display_bound);
    RUN_TEST(test_flow_step_loss_timeout_and_restart);
    RUN_TEST(test_flow_overwritten_stamps_do_not_confirm_a_short_pair);
    RUN_TEST(test_flow_isolated_extra_edges_do_not_relock_the_period);
    RUN_TEST(test_flow_one_extra_edge_cannot_relock_an_established_high_flow);
    RUN_TEST(test_flow_one_extra_edge_preserves_the_pending_slow_period);
    RUN_TEST(test_flow_first_slow_period_can_lock_after_an_extra_edge);
    RUN_TEST(test_flow_high_period_confirmation_restarts_after_interruption);
    RUN_TEST(test_flash_journal_requires_marker_and_recovers_after_torn_stop);
    RUN_TEST(test_interrupted_stop_blocks_the_previous_running_or_wake_record);
    RUN_TEST(test_standby_extension_rejects_spliced_generations);
    RUN_TEST(test_flash_corruption_is_not_treated_as_clean_boot);
    RUN_TEST(test_boot_storage_fault_is_visible_while_outputs_stay_off);
    RUN_TEST(test_flash_journal_reads_original_and_calibrated_formats);
    RUN_TEST(test_tuning_record_preserves_curves_and_recovers_the_previous_stop_after_torn_write);
    RUN_TEST(test_candidate_flow_window_covers_long_period_and_expires_without_an_edge);
    RUN_TEST(test_pending_flow_edge_is_consumed_at_the_sample_deadline);
    RUN_TEST(test_usb_recovery_preserves_minimum_spacing_after_a_completed_transfer);
    RUN_TEST(test_usb_recovery_waits_for_an_independent_stall_and_bounds_attempts);
    return UNITY_END();
}
