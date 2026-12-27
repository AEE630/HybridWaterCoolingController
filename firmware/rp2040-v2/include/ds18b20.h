#ifndef HWCC_DS18B20_H
#define HWCC_DS18B20_H

#include <stdbool.h>
#include <stdint.h>

#define DS18B20_ROLES 4u
#define DS18B20_ROM_SIZE 8u
#define DS18B20_MAX_PROBES 16u
#define DS18B20_MAX_AGE_MS 2500u

typedef enum {
    DS18B20_WAITING = 0,
    DS18B20_VALID = 1,
    DS18B20_UNBOUND = 2,
    DS18B20_UNAVAILABLE = 3,
    DS18B20_INVALID = 4,
    DS18B20_STALE = 5,
} ds18b20_quality_t;

typedef struct {
    int16_t centi_c;
    ds18b20_quality_t quality;
    uint32_t age_ms;
    uint32_t seq;
    uint32_t batch;
} ds18b20_reading_t;

typedef struct {
    bool (*reset)(void);
    bool (*read_bit)(void);
    void (*write_bit)(bool bit);
} ds18b20_bus_t;

typedef struct {
    uint8_t rom[DS18B20_ROM_SIZE];
    int16_t centi_c;
    ds18b20_quality_t quality;
    uint32_t sampled_at_ms;
    uint32_t seq;
    uint32_t batch;
    uint8_t conversion_marker;
    bool has_sample;
    bool marker_written;
    bool conversion_started;
} ds18b20_role_t;

typedef struct {
    ds18b20_bus_t bus;
    /* Only the first four slots feed control. Extra slots measure unbound ROMs. */
    ds18b20_role_t roles[DS18B20_ROLES + DS18B20_MAX_PROBES];
    uint8_t probe_slot[DS18B20_MAX_PROBES];
    uint8_t probes[DS18B20_MAX_PROBES][DS18B20_ROM_SIZE];
    uint8_t found[DS18B20_MAX_PROBES][DS18B20_ROM_SIZE];
    uint8_t search_rom[DS18B20_ROM_SIZE];
    uint8_t scratchpad[9];
    uint32_t conversion_start_ms;
    uint32_t conversion_batch;
    uint32_t recall_start_ms;
    uint32_t last_search_ms;
    uint8_t state;
    uint8_t operation;
    uint8_t role;
    uint8_t index;
    uint8_t probes_count;
    uint8_t found_count;
    uint8_t search_passes;
    uint8_t last_discrepancy;
    uint8_t next_discrepancy;
    bool searched;
} ds18b20_t;

void ds18b20_init(ds18b20_t *sensor, ds18b20_bus_t bus);
void ds18b20_bind(ds18b20_t *sensor, const uint8_t rom[DS18B20_ROLES][DS18B20_ROM_SIZE]);
void ds18b20_poll(ds18b20_t *sensor, uint32_t now_ms);
ds18b20_reading_t ds18b20_reading(const ds18b20_t *sensor, unsigned role, uint32_t now_ms);
bool ds18b20_read_scratchpad(const uint8_t data[9], int16_t *centi_c);
ds18b20_bus_t ds18b20_pico_bus_init(void);

#endif
