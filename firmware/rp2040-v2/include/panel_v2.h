#ifndef HWCC_PANEL_V2_H
#define HWCC_PANEL_V2_H

#include "config.h"

#if HWCC_V2_ENABLE_LCD
#include "controller_v2.h"

void panel_v2_init(uint32_t now_ms);
void panel_v2_poll_display(const controller_v2_t *controller, uint32_t now_ms);
#if HWCC_V2_ENABLE_EC11
void panel_v2_poll_input(controller_v2_t *controller, uint32_t now_ms);
#endif
#endif

#endif
