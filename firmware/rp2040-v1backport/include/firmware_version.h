#ifndef HWCC_FIRMWARE_VERSION_H
#define HWCC_FIRMWARE_VERSION_H

#define V2_FIRMWARE_MAJOR 0u
#define V2_FIRMWARE_MINOR 2u
#define V2_FIRMWARE_PATCH 1u

/* Keep the USB recovery experiment on its own signed update channel. */
#if HWCC_USB_RECOVERY_ENABLED
#define V2_FIRMWARE_VARIANT 6u
#else
#define V2_FIRMWARE_VARIANT 5u
#endif

#endif
