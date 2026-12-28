import { boardSamples, hasFreshBoardTelemetry } from '../board.js';
import { SOURCE_STALE_MS } from './sidecar.js';
import { buildTrendSeries, decimateRuns, runsOf, sparklineBounds, TREND_MAX_POINTS } from './sparkline.js';

const temps = [
  { id: 'water-in', labelKey: 'board.water_a' }, { id: 'water-out', labelKey: 'board.water_b' },
  { id: 'ambient-ds', labelKey: 'board.ambient_ds' }, { id: 'cold-plate', labelKey: 'board.surface' },
  { id: 'ambient', labelKey: 'board.ambient_aht' },
];
export const BOARD_SERIES = [
  temps,
  [{ id: 'flow', labelKey: 'board.flow' }],
  [{ id: 'current', labelKey: 'board.current' }],
  [{ id: 'cpu-watts', labelKey: 'heat.cpu_power' }, { id: 'gpu-watts', labelKey: 'heat.gpu_power' }],
  [{ id: 'cpu-heat', labelKey: 'heat.cpu_temperature' }, { id: 'gpu-heat', labelKey: 'heat.gpu_temperature' }],
  [{ id: 'flow-base', labelKey: 'heat.flow_base' }, { id: 'flow-target', labelKey: 'heat.flow_request' },
    { id: 'flow-measured', labelKey: 'board.flow' }],
];
const DEFINITIONS = BOARD_SERIES.flat();

const devicePath = (id) => id.split('/').slice(2, -1).join('/');

// Display only. A partial binding also identifies the device for the other reading.
function heatReadings(heat, config, kind) {
  if (!Number.isFinite(heat?.age_ms) || heat.age_ms > SOURCE_STALE_MS ||
      (heat.source_status != null && heat.source_status !== 'live')) return [null, null];
  const gpu = kind === 'gpu';
  const bindings = config?.channels?.[gpu ? 1 : 0] ?? [];
  const bound = bindings.find(Boolean);
  const path = bound && devicePath(bound);
  const physical = gpu && bound ? config.gpu_physical_device_id : null;
  const reading = (measure, role) => {
    const id = bindings[measure];
    const prefix = `heat/${kind}_${role}/`;
    const matches = (heat.channels ?? []).filter((item) => {
      if (!item.id.startsWith(prefix) || (id && item.id !== id)) return false;
      if (path && devicePath(item.id) !== path) return false;
      if (physical && item.physical_device_id !== physical) return false;
      return item.validity === 'measured' && Number.isFinite(item.value);
    });
    return matches.length === 1 ? matches[0] : null;
  };
  const power = reading(0, 'power');
  const temperature = reading(1, 'temperature');
  if (power && temperature && (devicePath(power.id) !== devicePath(temperature.id) ||
      power.physical_device_id !== temperature.physical_device_id)) return [null, null];
  return [power, temperature].map((channel) => channel && ({
    quality: 1, seq: heat.seq, value: channel.value, age_ms: heat.age_ms,
    source: `${channel.id}:${channel.physical_device_id ?? ''}`,
  }));
}

function hostSamples(status, observed) {
  const [cpuPower, cpuTemperature] = heatReadings(status.heat, status.heat_config, 'cpu');
  const [gpuPower, gpuTemperature] = heatReadings(status.heat, status.heat_config, 'gpu');
  const fresh = hasFreshBoardTelemetry(status);
  const flow = status.heat_demand;
  const projected = (value) => fresh && Number.isFinite(value)
    ? { quality: 1, seq: status.telemetry.uptime_ms, value: value / 1000, age_ms: status.telemetry_age_ms }
    : null;
  return [
    cpuPower, gpuPower, cpuTemperature, gpuTemperature,
    projected(flow?.base_flow_ml_min ?? (status.config?.revision === status.telemetry?.config_revision
      ? status.config?.flow_target_ml_min : null)), projected(flow?.flow_ml_min),
    observed ? { ...observed, value: observed.value / 1000 } : null,
  ];
}

export function createBoardTrends() {
  let key = null;
  let uptime = null;
  let epoch = 0;
  let lastPoll = -Infinity;
  let channels = new Map();

  function reset() {
    epoch += 1;
    channels = new Map(DEFINITIONS.map(({ id }) => [id, { sample: null, entries: [] }]));
    uptime = null;
    lastPoll = -Infinity;
  }
  reset();

  function record(status, now = performance.now()) {
    const telemetry = status?.telemetry;
    if (status?.generation !== 'v2' || !status.session_open) {
      if (key !== null) reset();
      key = null;
      return;
    }
    const identity = `${status.device_id}/${status.protocol_session ?? '-'}/${telemetry?.config_revision ?? '-'}`;
    if (identity !== key || (telemetry && uptime !== null && telemetry.uptime_ms < uptime)) {
      reset();
      key = identity;
    }
    if (telemetry) uptime = telemetry.uptime_ms;
    if (now - lastPoll < 150) return;
    lastPoll = now;
    const board = boardSamples(status);
    const inputs = [...Array.from({ length: 7 }, (_, index) => board[index]), ...hostSamples(status, board[5])];
    DEFINITIONS.forEach(({ id }, index) => {
      const channel = channels.get(id);
      const candidate = inputs[index];
      const valid = candidate?.quality === 1;
      const value = valid ? candidate.value / (index < 5 ? 100 : index === 5 ? 1000 : 1) : null;
      const sampleId = valid ? candidate.seq : null;
      const entries = channel.entries;
      // Never join different sensors into one curve when the catalogue or binding changes.
      if (candidate?.source && channel.source !== candidate.source) {
        channel.source = candidate.source;
        entries.length = 0;
      }
      if (channel.sample !== sampleId || (!entries.length && valid)) {
        channel.sample = sampleId;
        const measuredAt = valid ? now - candidate.age_ms : now;
        if (!entries.length || measuredAt >= entries.at(-1).t) entries.push({ t: measuredAt, v: value });
      }
      while (entries.length && (entries.length > 2001 || entries[0].t < now - 302000)) entries.shift();
    });
  }

  function chart(seriesDefs, seconds, now = performance.now(), minimumSpan = 0) {
    const t0 = now - seconds * 1000;
    const timelines = seriesDefs.map(({ id }) => channels.get(id).entries.filter((point) => point.t >= t0));
    const values = timelines.flatMap((timeline) => timeline.filter(({ v }) => v !== null).map(({ v }) => v));
    const bounds = values.length ? sparklineBounds(values) : { min: 0, max: 1 };
    const domain = { t0, t1: now, min: bounds.min, max: bounds.max };
    // Keep small measurement fluctuations from filling an entire overview tile.
    if (domain.max - domain.min < minimumSpan) {
      const midpoint = (domain.max + domain.min) / 2;
      domain.min = midpoint - minimumSpan / 2;
      domain.max = midpoint + minimumSpan / 2;
    }
    const series = seriesDefs.map(({ id }, index) => {
      const points = timelines[index];
      const geometry = buildTrendSeries(decimateRuns(runsOf(points, 'v'), TREND_MAX_POINTS), domain);
      return { id, samples: points, path: geometry.path, area: geometry.area,
        points: points.filter(({ v }) => v !== null).length, drawnPoints: geometry.points };
    });
    return { series, domain, calibrated: false,
      emptyKey: 'chart.empty', sparseKey: 'chart.sparse', totalPoints: values.length, hasPoints: values.length > 0,
      hasLine: series.some(({ path }) => path !== ''), maxPoints: TREND_MAX_POINTS,
      drawnPoints: series.reduce((count, { drawnPoints }) => count + drawnPoints, 0) };
  }
  return { record, chart, get epoch() { return epoch; } };
}
