#include "ds18b20.h"
#include "boards/pico_v2.h"

#include <hardware/sync.h>
#include <pico/stdlib.h>

/* Standard-speed 1-Wire on an externally powered bus with its physical pull-up.
 * The pin only actively drives low. Conversion and multi-byte work are split by the caller. */
static bool reset_bus(void)
{
    if (!gpio_get(V2_PIN_ONEWIRE)) {
        return false;
    }
    gpio_set_dir(V2_PIN_ONEWIRE, GPIO_OUT);
    busy_wait_us_32(500);
    const uint32_t interrupts = save_and_disable_interrupts();
    gpio_set_dir(V2_PIN_ONEWIRE, GPIO_IN);
    busy_wait_us_32(68);
    const bool presence = !gpio_get(V2_PIN_ONEWIRE);
    restore_interrupts(interrupts);
    busy_wait_us_32(415);
    return presence && gpio_get(V2_PIN_ONEWIRE);
}

static void write_bit(bool high)
{
    const uint32_t interrupts = save_and_disable_interrupts();
    gpio_set_dir(V2_PIN_ONEWIRE, GPIO_OUT);
    busy_wait_us_32(high ? 6 : 62);
    gpio_set_dir(V2_PIN_ONEWIRE, GPIO_IN);
    restore_interrupts(interrupts);
    busy_wait_us_32(high ? 60 : 5);
}

static bool read_bit(void)
{
    const uint32_t interrupts = save_and_disable_interrupts();
    gpio_set_dir(V2_PIN_ONEWIRE, GPIO_OUT);
    busy_wait_us_32(2);
    gpio_set_dir(V2_PIN_ONEWIRE, GPIO_IN);
    busy_wait_us_32(10);
    const bool value = gpio_get(V2_PIN_ONEWIRE);
    restore_interrupts(interrupts);
    busy_wait_us_32(55);
    return value;
}

ds18b20_bus_t ds18b20_pico_bus_init(void)
{
    gpio_init(V2_PIN_ONEWIRE);
    gpio_put(V2_PIN_ONEWIRE, false);
    gpio_set_dir(V2_PIN_ONEWIRE, GPIO_IN);
    return (ds18b20_bus_t){.reset = reset_bus, .read_bit = read_bit, .write_bit = write_bit};
}
