#pragma once

#include <stdint.h>
#include <stdbool.h>

void panel_test_set_gpio(uint32_t levels);
unsigned panel_test_gpio_reads(void);
void panel_test_reset(void);
void panel_test_dma_available(bool available);
void panel_test_advance_us(unsigned us);
unsigned panel_test_dma_count(void);
