export const DEFAULT_RPM_SMOOTHING_SECONDS = 1;

// Only the run-page readout consumes these values. The samples and their
// timestamps still belong to the unfiltered telemetry and diagnostics.
export function createRpmDisplay() {
  let session = null;
  let lastSample = null;
  let lastTime = null;
  let values = [null, null, null];

  function update({ sessionId, sample, sampledAtMs, readings }, seconds = DEFAULT_RPM_SMOOTHING_SECONDS) {
    const clockRestarted = sample !== lastSample && lastTime !== null &&
      Number.isFinite(sampledAtMs) && sampledAtMs < lastTime;
    if (sessionId !== session || clockRestarted) {
      session = sessionId;
      lastSample = null;
      lastTime = null;
      values = [null, null, null];
    }
    const dt = lastTime !== null && Number.isFinite(sampledAtMs) ? sampledAtMs - lastTime : 0;
    const isNewSample = sample !== lastSample;
    const alpha = seconds > 0 ? -Math.expm1(-(dt / 1000) / seconds) : 1;
    values = values.map((previous, index) => {
      const reading = readings[index];
      if (!Number.isInteger(reading) || reading < 0) return null;
      if (reading === 0 || previous === null || seconds === 0) return reading;
      return isNewSample ? previous + alpha * (reading - previous) : previous;
    });
    if (isNewSample) {
      lastSample = sample;
      lastTime = Number.isFinite(sampledAtMs) ? sampledAtMs : null;
    }
    return values.map((value) => value === null ? null : Math.round(value));
  }

  return { update };
}
