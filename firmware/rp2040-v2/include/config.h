#ifndef HWCC_CONFIG_H
#define HWCC_CONFIG_H

/* RP2040 v2 features. Override defaults with PlatformIO build_flags. */
#ifndef HWCC_V2_ENABLE_LCD
#define HWCC_V2_ENABLE_LCD 1
#endif

/* EC11 actions and their confirmations use the LCD menu. */
#ifndef HWCC_V2_ENABLE_EC11
#define HWCC_V2_ENABLE_EC11 HWCC_V2_ENABLE_LCD
#endif

#if (HWCC_V2_ENABLE_LCD != 0 && HWCC_V2_ENABLE_LCD != 1) || \
    (HWCC_V2_ENABLE_EC11 != 0 && HWCC_V2_ENABLE_EC11 != 1)
#error "RP2040 v2 feature switches must be 0 or 1"
#endif

#if HWCC_V2_ENABLE_EC11 && !HWCC_V2_ENABLE_LCD
#error "RP2040 v2 EC11 controls require the LCD to show actions and confirmations"
#endif

#endif
