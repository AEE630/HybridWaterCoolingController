#include "boards/pico_v2.h"
#if V2_LCD_DMA
#include "panel_test_hw.h"
#include "lcd_mock.h"
#include <hardware/dma.h>
#include <hardware/spi.h>
#include <unity.h>

enum { CHANNEL = 3, TX_DREQ = 16 };
static spi_hw_t spi;
static bool available = true;
static unsigned transfers, remaining_us, rx_count;
static const volatile uint8_t *source;
static unsigned length;

void panel_test_dma_available(bool value) { available = value; }
unsigned panel_test_dma_count(void) { return transfers; }

int dma_claim_unused_channel(bool required)
{
    TEST_ASSERT_FALSE(required);
    return available ? CHANNEL : -1;
}

dma_channel_config dma_channel_get_default_config(unsigned channel)
{
    (void)channel;
    return (dma_channel_config){0};
}
void channel_config_set_transfer_data_size(dma_channel_config *c, unsigned n) { c->size = n; }
void channel_config_set_dreq(dma_channel_config *c, unsigned n) { c->dreq = n; }
void channel_config_set_read_increment(dma_channel_config *c, bool v) { c->read_increment = v; }
void channel_config_set_write_increment(dma_channel_config *c, bool v) { c->write_increment = v; }

void dma_channel_configure(unsigned channel, const dma_channel_config *c, volatile void *dest,
                           const volatile void *src, unsigned count, bool trigger)
{
    TEST_ASSERT_EQUAL_UINT(CHANNEL, channel);
    TEST_ASSERT_EQUAL_UINT(DMA_SIZE_8, c->size);
    TEST_ASSERT_EQUAL_UINT(TX_DREQ, c->dreq);
    TEST_ASSERT_TRUE(c->read_increment);
    TEST_ASSERT_FALSE(c->write_increment);
    TEST_ASSERT_TRUE(dest == &spi.dr && src == NULL && count == 0 && !trigger);
}

void dma_channel_transfer_from_buffer_now(unsigned channel, const volatile void *src, unsigned count)
{
    TEST_ASSERT_EQUAL_UINT(CHANNEL, channel);
    TEST_ASSERT_EQUAL_UINT(0, remaining_us);
    TEST_ASSERT_EQUAL_UINT(0, rx_count);
    if (transfers) TEST_ASSERT_EQUAL_UINT(SPI_SSPICR_RORIC_BITS, spi.icr);
    spi.icr = 0;
    ++transfers;
    source = src;
    length = count;
    remaining_us = (unsigned)(((uint64_t)count * 8000000u + V2_LCD_SPI_HZ - 1u) / V2_LCD_SPI_HZ);
}

/* Read the caller's original buffer at wire completion. A premature reuse
 * corrupts reconstructed GRAM. The last microsecond models the SPI tail. */
void panel_test_advance_us(unsigned us)
{
    if (!remaining_us) return;
    if (us < remaining_us) {
        remaining_us -= us;
        return;
    }
    lcd_mock_write((const uint8_t *)source, length);
    remaining_us = 0;
    rx_count = 8;
}

bool dma_channel_is_busy(unsigned channel) { (void)channel; return remaining_us > 1; }
void dma_channel_abort(unsigned channel) { (void)channel; remaining_us = 0; }
bool spi_is_busy(unsigned bus) { (void)bus; return remaining_us != 0; }
bool spi_is_readable(unsigned bus)
{
    (void)bus;
    if (!rx_count) return false;
    --rx_count;
    return true;
}
spi_hw_t *spi_get_hw(unsigned bus) { (void)bus; return &spi; }
unsigned spi_get_dreq(unsigned bus, bool tx) { (void)bus; return tx ? TX_DREQ : TX_DREQ + 1; }
void tight_loop_contents(void) { panel_test_advance_us(1); }
#endif
