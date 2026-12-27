#ifndef CONTROLLER_V2_INTERNAL_H
#define CONTROLLER_V2_INTERNAL_H

#include "controller_v2.h"

#define V2_LEASE_MS 2000u
#define V2_REFERENCE_MAX_AGE_MS 500u

v2_result_t v2_power_control(controller_v2_t *c, uint8_t action, uint64_t id,
                             uint32_t revision, uint8_t mode, uint32_t grant);
void v2_revoke(controller_v2_t *c);
void v2_cancel_tuning(controller_v2_t *c);
v2_result_t v2_set_tuning(controller_v2_t *c, uint8_t action, uint32_t revision,
                          const v2_tuning_t *settings);
const v2_tuning_t *v2_saved_tuning(const controller_v2_t *c);
v2_result_t v2_fan_calibration(controller_v2_t *c, uint32_t revision, const v2_fan_cal_spec_t *spec);
v2_result_t v2_acquire(controller_v2_t *c, uint8_t mode);
v2_result_t v2_release(controller_v2_t *c, uint32_t grant_id);
v2_result_t v2_targets(controller_v2_t *c, uint32_t grant_id, uint32_t revision,
                       uint32_t seen_seq, const v2_output_t *target);
v2_result_t v2_write_config(controller_v2_t *c, v2_config_t *config);
void v2_usb_service(controller_v2_t *c);
bool v2_maintenance_stopped(const controller_v2_t *c);
bool v2_calibration_probes_bound(const v2_config_t *config);
void v2_calibration_sample(controller_v2_t *c);
v2_result_t v2_calibration_command(controller_v2_t *c, uint8_t action, uint32_t revision,
                                  uint16_t cold_target);
typedef struct {
    uint16_t samples;
    uint8_t flags;
    uint8_t bins;
    uint8_t cold_bin;
    uint8_t hot_bin;
} v2_calibration_progress_t;

v2_calibration_progress_t v2_calibration_status(const controller_v2_t *c);
bool v2_temperature_curves_valid(const v2_record_t *record);
int32_t v2_water_temperature(const v2_temperature_curve_t *curve, int16_t raw);
bool v2_persist_record(controller_v2_t *c, const v2_record_t *record);

#endif
