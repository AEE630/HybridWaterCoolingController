#ifndef HWCC_PICO_V2_H
#define HWCC_PICO_V2_H

#include "pins.h"

/* Provisional Raspberry Pi Pico allocation. Commissioning requires a confirmed pinout,
 * flash layout, polarity and validated control profile. */
#ifndef HWCC_V2_OUTPUTS_CONFIRMED
#define HWCC_V2_OUTPUTS_CONFIRMED 0
#endif

#define V2_PIN_ONEWIRE    14u
#define V2_PIN_LCD_SCK    18u
#define V2_PIN_LCD_MOSI   19u
#define V2_PIN_LCD_CS     17u
#define V2_PIN_LCD_DC     16u
#define V2_PIN_LCD_RESET  26u
#define V2_PIN_LCD_BL     27u
#define V2_PIN_NAV_A       0u
#define V2_PIN_NAV_B       2u
#define V2_PIN_NAV_SW      4u
#define V2_PIN_ADJUST_A    6u
#define V2_PIN_ADJUST_B   12u
#define V2_PIN_ADJUST_SW  13u

#ifndef V2_LCD_SPI_HZ
#define V2_LCD_SPI_HZ 16000000u
#endif
#ifndef V2_LCD_DMA
#define V2_LCD_DMA 0
#endif
#define V2_LCD_BL_ACTIVE 1u
#define V2_ENCODER_EDGES_PER_DETENT 4
#define V2_BOARD_FLASH_BYTES 2097152u
#define V2_FLASH_REGION_BYTES 16384u
#define V2_BOARD_GPIO_MASK 0x1C7FFFFFu

#define V2_BOARD_PINS(X) \
    X(PIN_RP_PUMP_A_PWM) X(PIN_RP_PUMP_B_PWM) X(PIN_RP_FAN_PWM) \
    X(PIN_RP_PUMP_A_SWDRV) X(PIN_RP_PUMP_B_SWDRV) X(PIN_RP_FAN_SWDRV) \
    X(PIN_RP_PUMP_A_TACH) X(PIN_RP_PUMP_B_TACH) X(PIN_RP_FAN_TACH) \
    X(PIN_RP_FLOW) X(PIN_RP_I2C_SDA) X(PIN_RP_I2C_SCL) \
    X(V2_PIN_ONEWIRE) X(V2_PIN_LCD_SCK) X(V2_PIN_LCD_MOSI) X(V2_PIN_LCD_CS) \
    X(V2_PIN_LCD_DC) X(V2_PIN_LCD_RESET) X(V2_PIN_LCD_BL) \
    X(V2_PIN_NAV_A) X(V2_PIN_NAV_B) X(V2_PIN_NAV_SW) \
    X(V2_PIN_ADJUST_A) X(V2_PIN_ADJUST_B) X(V2_PIN_ADJUST_SW)

#define V2_PIN_OR(pin) | (UINT32_C(1) << (pin))
#define V2_PIN_ADD(pin) + (UINT64_C(1) << (pin))
_Static_assert((0u V2_BOARD_PINS(V2_PIN_OR)) == (0u V2_BOARD_PINS(V2_PIN_ADD)),
               "v2 board function GPIOs must be distinct");
_Static_assert(((0u V2_BOARD_PINS(V2_PIN_OR)) & ~V2_BOARD_GPIO_MASK) == 0u,
               "v2 board pins must be available on the Pico header");
_Static_assert(HWCC_V2_OUTPUTS_CONFIRMED == 0 || HWCC_V2_OUTPUTS_CONFIRMED == 1,
               "v2 output profile confirmation must be boolean");
#undef V2_PIN_ADD
#undef V2_PIN_OR
#undef V2_BOARD_PINS

#endif
