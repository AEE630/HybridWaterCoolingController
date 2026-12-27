#ifndef HWCC_FIRMWARE_VERSION_H
#define HWCC_FIRMWARE_VERSION_H

#define V2_FIRMWARE_MAJOR 0u
#define V2_FIRMWARE_MINOR 2u
#define V2_FIRMWARE_PATCH 2u

#include "boards/pico_v2.h"
#include "config.h"

/* Wire/UF2 IDs. A custom display timing has no production update channel. */
#if !HWCC_V2_ENABLE_LCD
#define V2_FIRMWARE_VARIANT 2u /* headless */
#elif V2_LCD_DMA == 0 && V2_LCD_SPI_HZ == 16000000u
#if HWCC_V2_ENABLE_EC11
#define V2_FIRMWARE_VARIANT 1u /* panel */
#else
#define V2_FIRMWARE_VARIANT 3u /* display-only */
#endif
#elif HWCC_V2_ENABLE_EC11 && V2_LCD_DMA == 1 && V2_LCD_SPI_HZ == 31250000u
#define V2_FIRMWARE_VARIANT 4u /* panel-dma */
#else
#define V2_FIRMWARE_VARIANT 0u /* unregistered build */
#endif

#endif
