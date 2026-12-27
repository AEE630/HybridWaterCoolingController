#pragma once

#include <stddef.h>
#include <stdint.h>
#include <stdbool.h>

enum { spi0, SPI_CPOL_0 = 0, SPI_CPHA_0 = 0, SPI_MSB_FIRST = 1 };
unsigned spi_init(unsigned bus, unsigned baudrate);
void spi_set_format(unsigned bus, unsigned bits, unsigned polarity, unsigned phase, unsigned order);
int spi_write_blocking(unsigned bus, const uint8_t *data, size_t length);

enum { SPI_SSPICR_RORIC_BITS = 1 };
typedef struct { volatile uint32_t dr, icr; } spi_hw_t;
spi_hw_t *spi_get_hw(unsigned bus);
bool spi_is_busy(unsigned bus);
bool spi_is_readable(unsigned bus);
unsigned spi_get_dreq(unsigned bus, bool tx);
