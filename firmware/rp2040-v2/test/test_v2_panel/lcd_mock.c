#include "lcd_mock.h"
#include "boards/pico_v2.h"
#include <string.h>

static uint8_t gram[LCD_HEIGHT][LCD_WIDTH][2];
static lcd_observation_t observed;
static bool chip_selected, data_mode, selection_has_data;
static uint8_t command, address[4];
static unsigned address_bytes, left, right, top, bottom, cursor, window_bytes;

void lcd_mock_reset(void)
{
    /* Unwritten pixels must differ from the black background on first light. */
    memset(gram, 0xA5, sizeof(gram));
    observed = (lcd_observation_t){0};
    chip_selected = data_mode = selection_has_data = false;
    command = 0;
    address_bytes = cursor = window_bytes = 0;
    left = right = top = bottom = 0;
}

void lcd_mock_pin(unsigned pin, bool value)
{
    if (pin == V2_PIN_LCD_CS) {
        if (!chip_selected && !value) {
            ++observed.selections;
            selection_has_data = false;
        }
        chip_selected = !value;
    } else if (pin == V2_PIN_LCD_DC) {
        data_mode = value;
    } else if (pin == V2_PIN_LCD_BL) {
        if (!observed.backlight && value == V2_LCD_BL_ACTIVE)
            observed.first_light_bytes = observed.pixel_bytes;
        observed.backlight = value == V2_LCD_BL_ACTIVE;
    }
}

static void start_command(uint8_t next)
{
    if ((command == 0x2A || command == 0x2B) && address_bytes != 4u)
        observed.protocol_error = true;
    if (command == 0x2C && cursor != window_bytes)
        observed.protocol_error = true;
    command = next;
    address_bytes = 0;
    if (command == 0x2C) {
        ++observed.windows;
        cursor = window_bytes = 0;
        if (left > right || right >= LCD_WIDTH || top > bottom ||
            top < LCD_Y_OFFSET || bottom >= LCD_Y_OFFSET + LCD_HEIGHT) {
            observed.protocol_error = true;
        } else {
            window_bytes = (right - left + 1u) * (bottom - top + 1u) * 2u;
        }
    }
}

static void write_data(uint8_t value)
{
    if (command == 0x2A || command == 0x2B) {
        if (address_bytes >= sizeof(address)) {
            observed.protocol_error = true;
            return;
        }
        address[address_bytes++] = value;
        if (address_bytes == sizeof(address)) {
            unsigned first = ((unsigned)address[0] << 8) | address[1];
            unsigned last = ((unsigned)address[2] << 8) | address[3];
            if (command == 0x2A) {
                left = first;
                right = last;
            } else {
                top = first;
                bottom = last;
            }
        }
    } else if (command == 0x2C) {
        ++observed.pixel_bytes;
        if (cursor >= window_bytes) {
            observed.protocol_error = true;
            return;
        }
        const unsigned width = right - left + 1u;
        const unsigned pixel = cursor / 2u;
        gram[top - LCD_Y_OFFSET + pixel / width][left + pixel % width][cursor % 2u] = value;
        ++cursor;
    }
}

void lcd_mock_write(const uint8_t *data, size_t len)
{
    if (!chip_selected) observed.protocol_error = true;
    /* The module's reference sequence pulses CS for each command and parameter. */
    if ((!data_mode || command != 0x2C) && (len != 1 || selection_has_data))
        observed.protocol_error = true;
    selection_has_data = true;
    observed.bus_bytes += (unsigned)len;
    for (size_t i = 0; i < len; ++i) {
        if (data_mode) write_data(data[i]);
        else start_command(data[i]);
    }
}

lcd_observation_t lcd_mock_observe(void)
{
    return observed;
}

uint32_t lcd_mock_frame_hash(void)
{
    /* FNV-1a over the complete logical frame, high RGB565 byte first. */
    const uint8_t *bytes = (const uint8_t *)&gram;
    uint32_t hash = UINT32_C(2166136261);
    for (size_t i = 0; i < sizeof(gram); ++i) {
        hash = (hash ^ bytes[i]) * UINT32_C(16777619);
    }
    return hash;
}
