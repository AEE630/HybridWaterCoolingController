#ifndef HWCC_TEST_LCD_MOCK_H
#define HWCC_TEST_LCD_MOCK_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

enum { LCD_WIDTH = 428, LCD_HEIGHT = 142, LCD_Y_OFFSET = 14 };

typedef struct {
    unsigned bus_bytes;
    unsigned pixel_bytes;
    unsigned windows;
    unsigned selections;
    unsigned first_light_bytes;
    bool backlight;
    bool protocol_error;
} lcd_observation_t;

void lcd_mock_reset(void);
void lcd_mock_pin(unsigned pin, bool value);
void lcd_mock_write(const uint8_t *data, size_t len);
lcd_observation_t lcd_mock_observe(void);
uint32_t lcd_mock_frame_hash(void);

#endif
