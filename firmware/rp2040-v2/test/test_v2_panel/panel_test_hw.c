#include "panel_test_hw.h"
#include "lcd_mock.h"
#include <hardware/spi.h>
#include <pico/stdlib.h>

static uint32_t input_levels;
static unsigned input_reads;

void panel_test_reset(void)
{
    input_levels = UINT32_MAX;
    input_reads = 0;
    lcd_mock_reset();
}

void panel_test_set_gpio(uint32_t levels) { input_levels = levels; }
unsigned panel_test_gpio_reads(void) { return input_reads; }

void gpio_init(unsigned pin) { (void)pin; }
void gpio_set_dir(unsigned pin, bool output) { (void)pin; (void)output; }
void gpio_pull_up(unsigned pin) { (void)pin; }
void gpio_set_function(unsigned pin, unsigned function) { (void)pin; (void)function; }
void gpio_put(unsigned pin, bool value) { lcd_mock_pin(pin, value); }

bool gpio_get(unsigned pin)
{
    ++input_reads;
    return (input_levels & (UINT32_C(1) << pin)) != 0;
}

uint32_t gpio_get_all(void)
{
    ++input_reads;
    return input_levels;
}

unsigned spi_init(unsigned bus, unsigned baudrate) { (void)bus; return baudrate; }
void spi_set_format(unsigned bus, unsigned bits, unsigned polarity, unsigned phase, unsigned order)
{
    (void)bus; (void)bits; (void)polarity; (void)phase; (void)order;
}

int spi_write_blocking(unsigned bus, const uint8_t *data, size_t length)
{
    (void)bus;
    lcd_mock_write(data, length);
    return (int)length;
}
