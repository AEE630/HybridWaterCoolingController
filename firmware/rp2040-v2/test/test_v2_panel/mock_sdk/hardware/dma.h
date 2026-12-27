#pragma once

#include <stdbool.h>
#include <stdint.h>

enum { DMA_SIZE_8 };
typedef struct {
    unsigned size, dreq;
    bool read_increment, write_increment;
} dma_channel_config;

int dma_claim_unused_channel(bool required);
dma_channel_config dma_channel_get_default_config(unsigned channel);
void channel_config_set_transfer_data_size(dma_channel_config *config, unsigned size);
void channel_config_set_dreq(dma_channel_config *config, unsigned dreq);
void channel_config_set_read_increment(dma_channel_config *config, bool increment);
void channel_config_set_write_increment(dma_channel_config *config, bool increment);
void dma_channel_configure(unsigned channel, const dma_channel_config *config, volatile void *dest,
                           const volatile void *src, unsigned count, bool trigger);
void dma_channel_transfer_from_buffer_now(unsigned channel, const volatile void *src, unsigned count);
bool dma_channel_is_busy(unsigned channel);
void dma_channel_abort(unsigned channel);
