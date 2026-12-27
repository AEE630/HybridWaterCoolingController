import { createCard } from './components.js';
import { h, setHidden, setText, setTone, svgPath } from './dom.js';
import { hasKey, t } from '../i18n/index.js';

const key = (name, values) => t(`auto_calibration.${name}`, values);
const groups = ['pump_pi', 'fan_pi', 'host_flow', 'host_boost', 'host_fan', 'cpu_envelope', 'gpu_envelope'];
const phases = ['idle', 'pulse', 'sustained', 'unload', 'recovery'];
function input(name, value, min, max, step = 1) {
  return h('input', { class: 'control-input', attrs: { type: 'number', value, min, max, step }, data: { calibrationField: name } });
}
function reason(value) {
  if (!value) return '';
  const name = String(value).split(':')[0];
  return hasKey(`auto_calibration.reason.${name}`) ? key(`reason.${name}`) : hasKey(`board.error.${name}`) ? t(`board.error.${name}`) : key('reason_detail', { reason: value });
}
function options(select, values) {
  const selected = select.value;
  const signature = JSON.stringify(values);
  if (select.dataset.options === signature) return;
  select.dataset.options = signature;
  select.replaceChildren(h('option', { attrs: { value: '' }, text: key('select') }), ...values.map(([value, text]) => h('option', { attrs: { value }, text })));
  if (Array.from(select.childNodes).some((option) => option.value === selected)) select.value = selected;
}
function averageSeries(trials, metric) {
  const phases = new Map();
  for (const trial of trials) {
    const byPhase = new Map();
    for (const point of trial?.samples || []) {
      if (!Number.isFinite(point[metric])) continue;
      if (!byPhase.has(point.phase)) byPhase.set(point.phase, []);
      byPhase.get(point.phase).push(point[metric]);
    }
    for (const [phase, values] of byPhase) {
      if (!phases.has(phase)) phases.set(phase, []);
      phases.get(phase).push(values);
    }
  }
  const bins = 12;
  return [...phases].flatMap(([phase, runs]) => Array.from({ length: bins }, (_, index) => {
    const values = runs.map((run) => run[Math.round(index / (bins - 1) * (run.length - 1))]).filter(Number.isFinite);
    return values.length ? { phase, progress: index / (bins - 1), value: values.reduce((sum, value) => sum + value, 0) / values.length } : null;
  }).filter(Boolean));
}

function completeSamples(trial, phases) {
  if (!trial?.valid || !trial.score || !trial.samples?.length) return false;
  return phases.every((phase) => {
    const points = trial.samples.filter((point) => point.phase === phase);
    return points.length >= 2 && points.every((point, index) => index === 0 || point.monotonic_ms > points[index - 1].monotonic_ms);
  });
}

function pairedTrials(trials, selected) {
  const candidates = selected.pair ? [selected] : trials.filter((trial) =>
    trial.pair?.candidate_id === selected.id && completeSamples(trial, phases));
  const pairs = candidates.map((candidate) => {
    const baseline = trials.find((trial) => trial.id === candidate.pair.baseline_id);
    return completeSamples(baseline, phases) ? [baseline, candidate] : null;
  }).filter(Boolean);
  return { baseline: pairs.map(([baseline]) => baseline), candidate: pairs.map(([, candidate]) => candidate) };
}

function selectable(trial, run, trials) {
  if (!completeSamples(trial, phases)) return false;
  if (trial.id === 'baseline') return trial.eligible === true;
  if (!trial.pair) return run.state === 'completed' && trial.eligible && trial.id.startsWith('candidate-');
  return ['completed', 'stopped', 'interrupted'].includes(run.state)
    && pairedTrials(trials, trial).candidate.length > 0;
}

function saveable(trial, run, trials) {
  if (!trial || trial.id === 'baseline' || !selectable(trial, run, trials)) return false;
  if (!trial.eligible) return false;
  return trial.pair ? ['stopped', 'interrupted'].includes(run.state) : run.state === 'completed';
}

function curve(baseTrials, candidateTrials, metric, label) {
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  svg.setAttribute('viewBox', '0 0 600 120');
  svg.setAttribute('role', 'img');
  svg.setAttribute('aria-label', label);
  svg.setAttribute('class', 'data-trend chart-trend');
  const series = [averageSeries(baseTrials, metric), averageSeries(candidateTrials, metric)];
  const values = series.flat().map((point) => point.value).filter(Number.isFinite);
  if (!values.length) return h('p', { class: 'control-note', text: key('no_results') });
  const minimum = Math.min(...values), span = Math.max(...values) - minimum || 1;
  for (const [index, points] of series.entries()) {
    const phases = [...new Set(points.map((point) => point.phase))];
    const path = points.map((point, i) => {
      const phaseIndex = phases.indexOf(point.phase);
      const x = 10 + ((phaseIndex + point.progress) / phases.length) * 580;
      return `${i ? 'L' : 'M'}${x},${110 - (point.value - minimum) / span * 100}`;
    }).join(' ');
    svg.append(svgPath(path, { fill: 'none', stroke: index ? 'var(--accent)' : 'var(--text-3)', 'stroke-width': '2' }));
  }
  return h('div', {}, [h('p', { class: 'control-note', text: label }), svg]);
}

export function createAutoCalibration(client) {
  let reply = null, board = null, updating = null, busy = false;
  const available = typeof client.invoke === 'function' && typeof client.confirmCalibration === 'function';
  const form = createCard(key('title')), result = createCard(key('results'));
  const feedback = h('p', { class: 'control-note', attrs: { role: 'status' } });
  const state = h('p', { class: 'control-note', attrs: { role: 'status' } });
  const group = h('select', { class: 'control-input', data: { calibrationField: 'group' } }, groups.map((value) => h('option', { attrs: { value }, text: key(value) })));
  const cpu = input('cpu_load', 0, 0, 100), gpu = input('gpu_load', 0, 0, 100), duration = input('phase_seconds', 10, 3, 3600), recovery = input('recovery_seconds', 30, 3, 3600);
  const kpStart = input('kp_start', 100, 0, 65535), kiStart = input('ki_start', 100, 0, 65535), kpEnd = input('kp_end', 200, 0, 65535), kiEnd = input('ki_end', 200, 0, 65535), step = input('step', 100, 1, 65535);
  const cpuPower = h('select', { class: 'control-input', data: { calibrationField: 'cpu_power_channel' } }), cpuTemperature = h('select', { class: 'control-input', data: { calibrationField: 'cpu_temperature_channel' } });
  const gpuPower = h('select', { class: 'control-input', data: { calibrationField: 'gpu_power_channel' } }), gpuTemperature = h('select', { class: 'control-input', data: { calibrationField: 'gpu_temperature_channel' } }), adapter = h('select', { class: 'control-input', data: { calibrationField: 'gpu_adapter' } });
  const hostCandidates = h('textarea', { class: 'control-input', attrs: { rows: 8, spellcheck: false }, data: { calibrationField: 'host_candidates' } });
  const selectedResult = h('select', { class: 'control-input', data: { calibrationField: 'result' } });
  const button = (name) => h('button', { class: `button${name === 'start' ? ' button--primary' : ''}`, text: key(name), attrs: { type: 'button', disabled: true }, data: { calibrationAction: name } });
  const start = button('start'), stop = button('stop'), save = button('save'), refresh = button('refresh'), copy = button('copy_baseline');
  const grid = h('div', { class: 'board-field-grid' });
  const field = (name, control) => h('label', { class: 'control-field board-field' }, [h('span', { class: 'control-field-label', text: key(name) }), control]);
  grid.append(...[['group', group], ['cpu_load', cpu], ['gpu_load', gpu], ['phase_seconds', duration], ['recovery_seconds', recovery], ['cpu_power_channel', cpuPower], ['cpu_temperature_channel', cpuTemperature], ['gpu_power_channel', gpuPower], ['gpu_temperature_channel', gpuTemperature], ['gpu_adapter', adapter]].map(([name, control]) => field(name, control)));
  const piFields = h('div', { class: 'board-field-grid' }, [['kp_start', kpStart], ['ki_start', kiStart], ['kp_end', kpEnd], ['ki_end', kiEnd], ['step', step]].map(([name, control]) => field(name, control)));
  const hostFields = h('div', {}, [h('p', { class: 'control-note', text: key('host_candidates_help') }), field('host_candidates', hostCandidates), copy]);
  const hardware = h('p', { class: 'control-note' });
  setHidden(hardware, true);
  form.body.append(h('p', { class: 'control-note', text: key('description') }), hardware, grid, piFields, hostFields, h('div', { class: 'control-actions' }, [start, stop, refresh]), state, feedback);
  result.body.append(selectedResult, save);
  function saveTargetCurrent() {
    const target = reply?.run?.save_target;
    const current = client.get ? client.get() : board;
    return Boolean(target && current?.session_open && current.device_id === target.device_id &&
      current.protocol_session === target.protocol_session &&
      current.telemetry?.config_revision === target.config_revision);
  }
  function controls() {
    const running = reply?.run?.state === 'running';
    const selected = (reply?.run?.trials || []).find((trial) => trial.id === selectedResult.value);
    const baseline = selected?.id === 'baseline';
    const run = reply?.run || {};
    const canSave = saveable(selected, run, run.trials || []);
    const host = !['pump_pi', 'fan_pi'].includes(group.value || 'pump_pi');
    setHidden(piFields, host); setHidden(hostFields, !host);
    start.disabled = !available || busy || !reply?.available || running || !(Number(cpu.value) > 0 || Number(gpu.value) > 0);
    stop.disabled = !available || busy || !running;
    refresh.disabled = !available || busy;
    save.disabled = !available || busy || running || !canSave || !saveTargetCurrent() || run.saved;
    save.hidden = baseline || !selected || !canSave;
    copy.disabled = !available || !board?.heat_config;
  }
  function pairs() {
    const values = [kpStart, kpEnd, kiStart, kiEnd, step].map((control) => {
      const value = Number(control.value);
      if (!control.value.trim() || !Number.isSafeInteger(value) || value < 0 || value > 65535) {
        throw Error(key('candidate_limit'));
      }
      return value;
    });
    const [minKp, maxKp, minKi, maxKi, increment] = values;
    if (increment < 1 || maxKp < minKp || maxKi < minKi) throw Error(key('candidate_limit'));

    const kpCount = Math.floor((maxKp - minKp) / increment) + 1;
    const kiCount = Math.floor((maxKi - minKi) / increment) + 1;
    if (kpCount * kiCount > 64) throw Error(key('candidate_limit'));
    const result = [];
    for (let kp = minKp; kp <= maxKp; kp += increment) {
      for (let ki = minKi; ki <= maxKi; ki += increment) {
        result.push([kp, ki]);
      }
    }
    return result;
  }
  function request() {
    const host = !['pump_pi', 'fan_pi'].includes(group.value || 'pump_pi');
    const load = { cpu_percent: Number(cpu.value), gpu_percent: Number(gpu.value) };
    if (![load.cpu_percent, load.gpu_percent].every((value) => Number.isInteger(value) && value >= 0 && value <= 100) || load.cpu_percent + load.gpu_percent === 0) throw Error(key('load_required'));
    if (![Number(duration.value), Number(recovery.value)].every((value) => Number.isInteger(value) && value >= 3 && value <= 3600)) throw Error(key('duration_invalid'));
    let hostCandidatesValue = [];
    if (host) {
      try { hostCandidatesValue = JSON.parse(hostCandidates.value); } catch { throw Error(key('host_candidates_invalid')); }
    }
    if (host && (!Array.isArray(hostCandidatesValue) || !hostCandidatesValue.length)) throw Error(key('host_candidates_invalid'));
    if (load.cpu_percent && (!cpuPower.value || !cpuTemperature.value)) throw Error(key('cpu_channels_required'));
    if (load.gpu_percent && (!gpuPower.value || !gpuTemperature.value || !adapter.value)) throw Error(key('gpu_channels_required'));
    const phases = ['idle', 'pulse', 'sustained', 'unload', 'recovery'].map((name) => ({ name, cpu_percent: ['pulse', 'sustained'].includes(name) ? load.cpu_percent : 0, gpu_percent: ['pulse', 'sustained'].includes(name) ? load.gpu_percent : 0, duration_ms: Number(['unload', 'recovery'].includes(name) ? recovery.value : duration.value) * 1000 }));
    return { group: group.value || 'pump_pi', gain_pairs: host ? [] : pairs(), host_candidates: hostCandidatesValue, cpu_power_channel: load.cpu_percent ? cpuPower.value || null : null, cpu_temperature_channel: load.cpu_percent ? cpuTemperature.value || null : null, gpu_power_channel: load.gpu_percent ? gpuPower.value || null : null, gpu_temperature_channel: load.gpu_percent ? gpuTemperature.value || null : null, gpu_adapter_id: load.gpu_percent ? adapter.value || null : null, trajectory: phases };
  }
  function renderResults() {
    const run = reply?.run || {};
    const allTrials = run.trials || [];
    const candidates = allTrials.filter((trial) => selectable(trial, run, allTrials));
    options(selectedResult, candidates.map((trial) => {
      const best = run.best?.includes(trial.id);
      return [trial.id, `${trial.id === 'baseline' ? key('baseline') : trial.id}${best ? ` · ${key(run.state === 'completed' ? 'best' : 'best_observed')}` : ''}`];
    }));
    if (!selectedResult.value && candidates[0]) selectedResult.value = candidates[0].id;
    const trial = candidates.find((trial) => trial.id === selectedResult.value);
    const pair = trial && pairedTrials(allTrials, trial);
    const baselinePair = trial?.id === 'baseline'
      ? allTrials.filter((entry) => /^baseline-\d+-\d+$/.test(entry.id) && completeSamples(entry, phases))
      : pair?.baseline || [];
    const candidatePair = trial?.id === 'baseline' ? baselinePair : pair?.candidate || [];
    const details = h('div');
    details.append(h('p', { class: 'control-note', text: key('scope', { total: run.total || 0, compared: run.compared || 0 }) }), h('p', { class: 'control-note', text: key('rollback', { value: reason(run.rollback) }) }));
    if (run.best?.length) details.append(h('p', { class: 'control-note', text: key('best_summary', {
      scope: key(run.state === 'completed' ? 'best' : 'best_observed'),
      candidates: run.best.map((id) => id === 'baseline' ? key('baseline') : id).join(' / '),
    }) }));
    if (trial) {
      const score = trial.score;
      if (trial.reason) details.append(h('p', { class: 'control-note', text: reason(trial.reason) }));
      details.append(h('p', { class: 'control-note', text: key('trial', { id: trial.id === 'baseline' ? key('baseline') : trial.id, tracking: score.worst_tracking.toFixed(3), fan: score.fan_rpm_mean.toFixed(0), duty: score.duty_variation.toFixed(1) }) }));
      for (const [phase, score] of Object.entries(trial.score.scenarios || {})) details.append(h('p', { class: 'control-note', text: key('scenario', { phase, water: score.water_peak_c.toFixed(2), sources: (score.source_rise_peaks_c || []).map((value) => value?.toFixed(2) ?? '—').join(' / '), flow: score.flow_error_ml.toFixed(1), delta: score.delta_error_c_s.toFixed(2) }) }));
      details.append(h('p', { class: 'control-note', text: key('curve_legend') }), curve(baselinePair, candidatePair, 'water_c', key('water_curve')), curve(baselinePair, candidatePair, 'flow_ml_min', key('flow_curve')), curve(baselinePair, candidatePair, 'source_c', key('source_curve')));
    } else details.append(h('p', { class: 'control-note', text: key('no_results') }));
    result.body.replaceChildren(selectedResult, save, details);
  }
  async function updateStatus() {
    const response = await client.invoke('calibration_status', {});
    if (!response?.ok) throw Error(response?.error || key('status_failed'));
    reply = response.value;
    board = reply.board || board;
    const variantKey = 'update.variant.' + reply.board?.firmware?.variant;
    setHidden(hardware, !hasKey(variantKey));
    if (hasKey(variantKey)) setText(hardware, key('backport', { name: t(variantKey) }));
    const channels = board?.heat?.channels || [];
    for (const [role, select] of [['cpu_power', cpuPower], ['cpu_temperature', cpuTemperature], ['gpu_power', gpuPower], ['gpu_temperature', gpuTemperature]]) options(select, channels.filter((channel) => channel.id?.startsWith(`heat/${role}/`) && channel.validity === 'measured').map((channel) => [channel.id, `${channel.display_name || channel.id} · ${channel.unit}`]));
    options(adapter, (reply.gpu_adapters || []).map((value) => [value.id, `${value.name} · ${value.physical_device_id || value.id}`]));
    setText(state, key('status', { state: key(`state.${reply.run?.state || 'idle'}`), candidate: reply.run?.candidate || '—', compared: reply.run?.compared || 0, total: reply.run?.total || 0, reason: reason(reply.run?.reason) }));
    setText(feedback, reply.available ? '' : reason(reply.reason));
    renderResults(); controls();
  }
  function update() {
    if (!available || updating) return updating;
    updating = updateStatus().catch((error) => { setText(feedback, error.message); setTone(feedback, 'warn'); }).finally(() => { updating = null; controls(); });
    return updating;
  }
  async function execute(action, args, permission = false) {
    if (!available || busy) return;
    busy = true; controls();
    try {
      const isCurrent = () => action !== 'save' ||
        (args.experimentId === reply?.run?.experiment_id && !reply.run.saved && saveTargetCurrent());
      if (!isCurrent()) return;
      const context = await client.confirmCalibration(`${action}_calibration`, { permission, isCurrent });
      if (!context || !isCurrent()) return;
      const response = await client.invoke(`${action}_calibration`, { ...args, context });
      if (!response?.ok) throw Error(reason(response?.error));
      setText(feedback, key(`${action}_requested`)); setTone(feedback, 'ok');
      await update();
    } catch (error) { setText(feedback, error.message); setTone(feedback, 'warn'); }
    finally { busy = false; controls(); }
  }
  start.addEventListener('click', () => { let snapshot; try { snapshot = request(); } catch (error) { setText(feedback, error.message); setTone(feedback, 'warn'); return; } void execute('start', { request: snapshot }, true); });
  stop.addEventListener('click', () => execute('stop', {}));
  save.addEventListener('click', () => execute('save', {
    experimentId: reply?.run?.experiment_id, candidateId: selectedResult.value,
  }, true));
  refresh.addEventListener('click', update);
  copy.addEventListener('click', () => { hostCandidates.value = JSON.stringify([board.heat_config], null, 2); });
  selectedResult.addEventListener('change', () => { renderResults(); controls(); });
  for (const control of [group, cpu, gpu, duration, recovery, kpStart, kiStart, kpEnd, kiEnd, step, cpuPower, cpuTemperature, gpuPower, gpuTemperature, adapter, hostCandidates]) control.addEventListener('input', controls);
  group.addEventListener('change', controls);
  controls();
  if (!available) setText(feedback, key('backend_required'));
  void update();
  return { el: h('div', { class: 'board-controls settings-board-sensors' }, [form.el, result.el]), update(next) { board = next || board; void update(); } };
}
