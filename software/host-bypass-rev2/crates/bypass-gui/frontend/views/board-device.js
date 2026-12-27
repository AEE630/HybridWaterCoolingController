// Primary content is board state and applied outputs. Write permission is the
// first action, with control, protection and maintenance grouped beneath it.
// Reuse the Studio card, button and field styles and the existing space tokens.
import { boardRequestOutcome, boardSamples, canStopBoard, flowWindowValid, hasFreshBoardTelemetry } from '../board.js';
import { hasKey, t } from '../i18n/index.js';
import { BOARD_SERIES } from '../selectors/board-trends.js';
import { createRpmDisplay } from '../rpm-display.js';
import { createCard, createChip, createDraftComparison } from './components.js';
import { h, setAttr, setHidden, setText, setTone, svgPath } from './dom.js';
import { createBoardTuning } from './board-tuning.js';
import { createHeatSettings } from './heat-settings.js';
import { createManualTargets } from './manual-targets.js';

const EMPTY = '—';
const EMPTY_ROM = '0000000000000000';
const TEMPERATURES = ['water_a', 'water_b', 'ambient_ds', 'surface', 'ambient_aht'];
const MEASUREMENTS = [...TEMPERATURES, 'flow', 'current'];
const LOADS = ['pump_a', 'pump_b', 'fan'];
const FLAGS = ['current_ready', 'ocp', 'current_lost', 'cooling', 'no_flow', 'water_unknown', 'storage', 'stopped'];

const msg = (name, params) => t(`board.${name}`, params);
function legacyRecovery(status) {
  // A missing or timed-out power poll alone says nothing about support.
  return !status?.power && (status?.power_unsupported === true || status?.telemetry?.output_state === 5);
}
function explainError(value, action, recovery = false) {
  if (value === 'start: board_state_blocked' || (action === 'start' && value === 'board_state_blocked')) {
    return msg(recovery ? 'error.start_blocked' : 'error.start_protected');
  }
  return value && hasKey(`board.error.${value}`) ? msg(`error.${value}`) : value;
}
const named = (field, value) => Number.isInteger(value) ? msg(`${field}.${value}`) : EMPTY;
const age = (value) => Number.isFinite(value) && value < 0xffffffff ? `${value} ms` : EMPTY;

function button(label, action, { tone = '', id = '' } = {}) {
  return h('button', { class: `button ${tone}`, text: msg(label), data: { boardAction: id || label },
    attrs: { type: 'button' }, on: { click: action } });
}

function resultLine() {
  const el = h('p', { class: 'control-result board-result', attrs: { role: 'status' } });
  return { el, show(text, tone) { setText(el, text); setTone(el, tone); setHidden(el, !text); } };
}

function nestedField(label, input) {
  return h('label', { class: 'control-field board-field' }, [
    h('span', { class: 'control-field-label', text: msg(label) }), input,
  ]);
}

function integerField(label, min, max) {
  const input = h('input', { class: 'control-input control-input--num', data: { boardField: label },
    attrs: { type: 'number', min, max, step: 1, required: true, inputmode: 'numeric' } });
  return { input, el: nestedField(label, input), read() {
    const value = Number(input.value);
    return input.value.trim() !== '' && Number.isInteger(value) && value >= min && value <= max ? value : null;
  } };
}

function row(label, count, key) {
  const cells = Array.from({ length: count }, () => h('td'));
  return { cells, el: h('tr', { data: { boardRow: key } }, [
    h('th', { text: msg(label), attrs: { scope: 'row' } }), ...cells,
  ]) };
}

function table(columns, rows) {
  return h('table', { class: 'board-table' }, [
    h('thead', {}, [h('tr', {}, columns.map((label) => h('th', { text: msg(label), attrs: { scope: 'col' } })))]),
    h('tbody', {}, rows.map((entry) => entry.el)),
  ]);
}

function fill(rowRef, ...values) {
  rowRef.cells.forEach((cell, index) => setText(cell, values[index] ?? EMPTY));
}

export function createBoardConnection(client) {
  let state = null;
  let pending = false;
  let localError = '';
  const label = createChip();
  const details = h('span', { class: 'control-note board-device-id' });
  const result = resultLine();
  const confirm = button('confirm_legacy', async () => {
    if (confirm.disabled) return;
    pending = true;
    localError = '';
    update(state);
    const response = await client.request('confirm_legacy');
    pending = false;
    if (!response?.ok) localError = response?.error || msg('unavailable');
    update(client.get());
  });
  const el = h('div', { class: 'board-connection' }, [label.el, details, confirm, result.el]);

  function update(status) {
    if (state?.generation !== status?.generation) localError = '';
    state = status;
    const generation = status?.generation;
    const visible = Boolean(generation && generation !== 'disconnected' && generation !== 'fixture');
    setHidden(el, !visible);
    if (!visible) { result.show(''); return; }
    const recognized = generation === 'v2' || generation === 'legacy';
    label.update({ text: msg(`generation.${generation}`), tone: recognized ? 'info' : 'warn' });
    const version = status.version ? `${status.version.major}.${status.version.minor}` : EMPTY;
    setText(details, generation === 'legacy'
      ? msg(status.legacy_confirmed ? 'legacy_confirmed' : status.legacy_ready ? 'legacy_confirm_needed' : 'legacy_wait')
      : generation === 'identifying' ? msg('listen_only')
        : msg('identity', { version, id: status.device_id || EMPTY, profile: status.control_profile ?? EMPTY }));
    setHidden(confirm, !(generation === 'legacy' && status.legacy_ready && !status.legacy_confirmed));
    confirm.disabled = pending || !status.legacy_ready || status.legacy_confirmed;
    result.show(explainError(status.error || localError, null, legacyRecovery(status)), 'error');
  }
  update(null);
  return { el, update };
}

// The compact overview and the detailed table share the same quality checks.
// The trend store belongs to the shell's data view, even when charts are paused.
function createOverview(onControl, onTrends) {
  const mode = h('h1');
  const permit = h('span', { class: 'output-permission' });
  const issues = h('p', { class: 'overview-issues', attrs: { role: 'status' } });
  const status = h('header', { class: 'overview-status' }, [
    mode, permit,
    h('div', { class: 'overview-actions' }, [
      onTrends && button('go_trends', onTrends, { tone: 'button--ghost' }),
      onControl && button('go_control', onControl, { tone: 'button--primary' }),
    ]),
  ]);
  const tiles = [0, 1, 5, 3].map((index) => {
    const series = index === 5 ? BOARD_SERIES[1][0] : BOARD_SERIES[0][index];
    const value = h('strong');
    const quality = h('span', { class: 'overview-quality' });
    const path = svgPath('', { class: 'chart-line chart-line--' + series.id });
    const graph = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    graph.setAttribute('viewBox', '0 0 720 160');
    graph.setAttribute('preserveAspectRatio', 'none');
    graph.setAttribute('aria-hidden', 'true');
    graph.appendChild(path);
    const el = h('section', { class: 'card overview-tile', attrs: { title: msg('spark_window') } }, [
      h('div', { class: 'overview-label' }, [h('span', { text: t(series.labelKey) }), quality]),
      h('div', { class: 'overview-value' }, [value, h('span', { text: index === 5 ? 'L/min' : '°C' })]),
      graph,
    ]);
    return { index, series, el, value, quality, path };
  });
  const metrics = h('div', { class: 'overview-metrics' }, tiles.map((tile) => tile.el));
  function update(state, samples, trends) {
    const live = hasFreshBoardTelemetry(state);
    const output = state?.telemetry?.output_state;
    setText(mode, live ? named('mode', state.telemetry.mode) : msg('waiting_telemetry.label'));
    setText(permit, live ? named('permit', output) : '');
    setTone(permit, output === 1 ? 'ok' : output === 3 || output === 5 ? 'danger' : 'warn');
    const now = performance.now();
    const faults = samples.flatMap((sample, index) => sample.quality === 1 ? [] :
      [msg(MEASUREMENTS[index]) + ' · ' + named('quality', sample.quality)]);
    setText(issues, live ? faults.join('　') : '');
    setHidden(issues, !issues.textContent);
    for (const tile of tiles) {
      const sample = samples[tile.index];
      const valid = live && sample?.quality === 1 && Number.isFinite(sample.value);
      const flow = tile.index === 5;
      setText(tile.value, valid ? (sample.value / (flow ? 1000 : 100)).toFixed(flow ? 3 : 2) : EMPTY);
      setText(tile.quality, valid ? '' : named('quality', sample?.quality));
      const minimumSpan = flow ? 0.1 : 0.5;
      const path = valid && trends ? trends.chart([tile.series], 60, now, minimumSpan).series[0].path : '';
      if (tile.path.getAttribute('d') !== path) tile.path.setAttribute('d', path);
    }
  }
  return { status, metrics, issues, update };
}

export function createBoardReadout({ onControl, onTrends, trends, view = 'run' } = {}) {
  const rpmDisplay = createRpmDisplay();
  const heading = createCard(msg('status'));
  const frame = createChip();
  const facts = h('dl', { class: 'board-facts' });
  const fields = ['mode', 'permit', 'write', 'grant', 'revision', 'pump_loop', 'fan_loop', 'ambient_preferred', 'ambient_active'];
  const factValues = fields.map((field) => {
    const value = h('dd');
    facts.append(h('div', {}, [h('dt', { text: msg(field) }), value]));
    return value;
  });
  const warning = h('p', { class: 'control-note board-flags' });
  const diagnostic = h('p', { class: 'control-note board-flags' });
  const overview = view === 'run' ? createOverview(onControl, onTrends) : null;
  heading.body.append(facts);
  if (!overview) {
    heading.body.append(warning, diagnostic);
  }
  heading.actions.append(frame.el);

  const sensors = createCard(msg('measurements'));
  const samples = MEASUREMENTS.map((key) => row(key, 3, key));
  const sampleTable = table(['sensor', 'reading', 'quality', 'sample_age'], samples);
  const sampleAgeHeading = sampleTable.querySelectorAll('thead th')[3];
  sampleTable.classList.add('board-measurements');
  sensors.body.append(sampleTable);
  const outputs = createCard(msg('outputs'));
  const loads = LOADS.map((key) => row(key, 3, key));
  const meters = overview ? loads.map(({ cells }) => {
    const bar = h('progress', { class: 'output-meter', attrs: { max: 100, 'aria-hidden': 'true' } });
    const value = h('strong');
    cells[1].append(bar, value);
    return { bar, value };
  }) : [];
  const rpmValues = loads.map(({ el }) => {
    const value = h('span');
    const cell = h('td', { class: 'board-rpm' }, [
      value, h('span', { class: 'board-rpm-unit', text: ' rpm' }),
    ]);
    el.append(cell);
    return { value, cell };
  });
  const verdicts = loads.map(({ el }) => {
    const verdict = h('span', { class: 'relation' });
    const ring = h('span', { class: 'readback-pending', attrs: { 'aria-hidden': 'true' } });
    const cell = h('td', { class: 'board-verdict' }, [verdict, ring]);
    el.append(cell);
    return { verdict, ring, cell };
  });
  const outputTable = table(['load', 'request', 'applied', 'drive', 'rpm', 'readback'], loads);
  outputTable.classList.add('board-outputs');
  outputs.body.append(outputTable);
  const demand = view === 'control' ? createCard(t('heat.diagnostics')) : null;
  const demandFields = [
    ['flow_base', 'base_flow_ml_min', 'mL/min'], ['flow_request', 'flow_ml_min', 'mL/min'],
    ['instant_boost', 'boost_pct', '%'], ['fan_feed', 'fan_pct', '%'],
    ['cpu_floor', 'temperature_floor', '%', 0], ['gpu_floor', 'temperature_floor', '%', 1],
  ];
  const demandFacts = h('dl', { class: 'board-facts' });
  const demandValues = demandFields.map(([title]) => {
    const target = h('dd');
    demandFacts.append(h('div', {}, [h('dt', { text: t(`heat.${title}`) }), target]));
    return target;
  });
  const demandSources = h('p', { class: 'control-note' });
  const controlFacts = ['board_feedback', 'host_feedback', 'water_floor', 'rate_limit'].map((key) => {
    const value = h('dd');
    demandFacts.append(h('div', {}, [h('dt', { text: t(`heat.${key}`) }), value]));
    return value;
  });
  demand?.body.append(demandFacts, demandSources);
  const fanRecovery = h('p', { class: 'control-note' });
  outputs.body.append(fanRecovery);
  const contents = overview ? [
    h('div', { class: 'overview-heading' }, [overview.status, warning, diagnostic, overview.issues]),
    overview.metrics, outputs.el,
    h('div', { class: 'overview-details' }, [sensors.el, heading.el]),
  ] : [heading.el, sensors.el, outputs.el, demand.el];
  const el = h('section', { class: 'view board-view', data: { boardView: view } }, contents);

  function update(status, { showFreshnessNumber = true, rpmSmoothingSeconds } = {}, visible = true) {
    const telemetry = status?.telemetry;
    const fresh = hasFreshBoardTelemetry(status);
    const key = fresh ? 'fresh' : 'waiting_telemetry';
    frame.update({ text: status?.session_open
      ? (showFreshnessNumber ? msg(key, { age: age(status.telemetry_age_ms) }) : msg(`${key}.label`))
      : msg('opening'), tone: fresh ? 'ok' : 'warn' });
    const loop = (value) => telemetry?.mode === 3 && value === 2 ? msg('loop_host_target') : named('loop', value);
    const values = [named('mode', telemetry?.mode), named('permit', telemetry?.output_state),
      msg(status?.write_enabled ? 'permission_on' : 'permission_off'), telemetry?.grant_id || EMPTY,
      telemetry?.config_revision, loop(telemetry?.pump_loop), loop(telemetry?.fan_loop),
      named('ambient', telemetry?.ambient_preferred), named('ambient', telemetry?.ambient_active)];
    factValues.forEach((value, index) => setText(value, values[index] ?? EMPTY));
    const flags = telemetry?.flags;
    const warnings = [];
    if (Number.isInteger(flags) && flags >= 0 && flags <= 0xffff) {
      if (!fresh) warnings.push(msg('protection_stale'));
      for (let bit = 1; bit < FLAGS.length; bit += 1) {
        if (flags & (1 << bit)) warnings.push(msg(`flag.${FLAGS[bit]}`));
      }
    }
    const power = status?.power;
    if (power && !(power.age_ms < 3500)) warnings.push(t('power.waiting'));
    else if (power?.invalid || power?.stalled) warnings.push(t('power.isolated'));
    const clear = fresh && flags === 1 && !warnings.length;
    if (warnings.length) {
      setText(warning, warnings.join(' · '));
      setTone(warning, 'warn');
    } else {
      setText(warning, msg(clear ? 'protection_clear' : 'protection_unknown'));
      setTone(warning, clear && view === 'run' ? 'ok' : 'unknown');
    }
    setHidden(warning, clear && view !== 'run');
    setText(diagnostic, status?.diagnostic || explainError(status?.error, null, legacyRecovery(status)) || '');
    setHidden(diagnostic, !(status?.diagnostic || status?.error));
    const readings = boardSamples(status);
    if (visible) overview?.update(status, readings, trends);
    setHidden(sampleAgeHeading, !showFreshnessNumber);
    samples.forEach((sampleRow, index) => {
      const sample = readings[index];
      let value = EMPTY;
      if (sample && sample.age_ms < 0xffffffff) {
        if (index < 5) value = `${(sample.value / 100).toFixed(2)} °C`;
        else value = `${sample.value} ${index === 5 ? 'mL/min' : 'mA'}`;
      }
      fill(sampleRow, value, named('quality', sample?.quality), age(sample?.age_ms));
      sampleRow.el.dataset.quality = String(sample?.quality ?? 0);
      sampleRow.el.dataset.stale = String(sample?.quality === 5);
      setHidden(sampleRow.cells[2], !showFreshnessNumber);
    });
    const rpmMask = telemetry?.rpm_valid ?? 0;
    const displayRpm = rpmDisplay.update({
      sessionId: fresh ? status.protocol_session ?? status.device_id ?? 'v2' : null,
      sample: fresh ? telemetry.uptime_ms : null,
      sampledAtMs: fresh ? telemetry.uptime_ms : null,
      readings: fresh ? LOADS.map((_, index) => rpmMask & (1 << index) ? telemetry.rpm[index] : null) : [],
    }, rpmSmoothingSeconds);
    loads.forEach((loadRow, index) => {
      const asked = status?.requested_duty?.[index];
      const applied = telemetry?.applied_duty?.[index];
      const request = asked === undefined ? EMPTY : msg('requested_duty', {
        duty: asked, drive: msg(status.requested_switches & (1 << index) ? 'on' : 'off'),
      });
      const [requested, actual, drive] = loadRow.cells;
      setText(requested, request);
      setText(drive, telemetry ? msg(telemetry.switch_drives & (1 << index) ? 'on' : 'off') : EMPTY);
      const meter = meters[index];
      const duty = applied === undefined ? EMPTY : applied + '%';
      if (meter) {
        setHidden(meter.bar, !fresh || applied === undefined);
        meter.bar.value = applied ?? 0;
        setText(meter.value, duty);
      } else setText(actual, duty);
      loadRow.el.dataset.stale = String(!fresh);
      setTone(drive, fresh && (telemetry.switch_drives & (1 << index)) ? 'ok' : 'unknown');
      loadRow.el.title = fresh ? '' : t('readout.flag.stale');
      setText(rpmValues[index].value, displayRpm[index] ?? EMPTY);
      rpmValues[index].cell.dataset.rpmAvailable = String(displayRpm[index] !== null);
      const reason = displayRpm[index] !== null ? null
        : t(fresh ? 'readout.flag.missing' : telemetry ? 'readout.flag.stale' : 'readout.flag.absent');
      setAttr(rpmValues[index].cell, 'title', reason);
      setAttr(rpmValues[index].value, 'aria-label', reason);
      const sent = status?.sent_duty?.[index];
      const awaitingAck = fresh && sent !== undefined &&
        (sent !== asked || ((status.sent_switches ^ status.requested_switches) & (1 << index)) !== 0);
      const comparison = status?.output_readback?.[index];
      const relation = fresh ? comparison?.relation || (awaitingAck ? 'unknown' : 'unavailable') : 'unavailable';
      const { verdict, ring, cell } = verdicts[index];
      setText(verdict, relation === 'unknown' ? EMPTY : t(`run.readback.relation.${relation}`));
      setTone(verdict, { equal: 'ok', diff: 'warn', limited: 'warn', out_of_domain: 'danger' }[relation] || 'unknown');
      ring.dataset.pending = String(awaitingAck || (fresh && comparison?.pending === true));
      setAttr(cell, 'aria-busy', ring.dataset.pending);
      setAttr(loadRow.cells[0], 'title', awaitingAck ? msg('sent_target', { duty: sent }) : null);
    });
    const tuning = status?.tuning;
    const fanFlags = tuning?.fan_flags ?? 0;
    setText(fanRecovery, fanFlags & 2 ? t('tuning.tach_unavailable')
      : fanFlags & 1 ? t('tuning.fan_stalled', { count: tuning.fan_attempts })
        : tuning?.fan_attempts ? t('tuning.fan_attempts', { count: tuning.fan_attempts }) : '');
    setHidden(fanRecovery, !fanRecovery.textContent);
    if (demand) {
      demandFields.forEach(([, key, unit, index], slot) => {
        const item = status?.heat_demand?.[key];
        const value = index === undefined ? item : item?.[index];
        setText(demandValues[slot], fresh && Number.isFinite(value) ? `${Number(value.toFixed(1))} ${unit}` : EMPTY);
      });
      const trace = fresh && Number.isFinite(status.tuning_age_ms) && status.tuning_age_ms <= 1500 &&
        tuning?.revision === telemetry.config_revision
        ? tuning : null;
      const percent = (pair) => pair?.some(Number.isFinite)
        ? pair.map((value) => Number.isFinite(value) ? `${Number(value.toFixed(1))}%` : EMPTY).join(' / ') : EMPTY;
      setText(controlFacts[0], percent(trace?.automatic_feedback));
      setText(controlFacts[1], percent(fresh ? status.host_feedback : null));
      setText(controlFacts[2], percent(trace?.water_floor));
      const limits = ['pump_rise', 'pump_fall', 'fan_rise', 'fan_fall']
        .filter((_, bit) => trace?.rate_limits & (1 << bit)).map((key) => t(`tuning.${key}`));
      setText(controlFacts[3], limits.join(' · ') || EMPTY);
      const sourceIds = status?.heat_effective_sources ?? [];
      const labels = sourceIds.map((id) => {
        if (!id) return t('heat.source_unbound');
        const name = status?.heat_names?.[id];
        return name ? `${name} (${id})` : id;
      });
      setText(demandSources, labels.some(Boolean)
        ? t('heat.effective_sources', { cpu: labels[0] || t('heat.source_unbound'), gpu: labels[1] || t('heat.source_unbound') })
        : t('heat.effective_sources_unavailable'));
      setTone(demandSources, sourceIds.some(Boolean) ? 'ok' : 'warn');
    }
  }
  return { el, update };
}

function createMaintenance(request) {
  const card = createCard(t('subnav.settings.sensors'));
  const pumps = createCard(t('subnav.settings.pumps'));
  const revision = h('p', { class: 'control-note' });
  const comparison = createDraftComparison();
  const conditions = h('p', { class: 'save-conditions', attrs: { 'aria-label': t('settings.conditions') } });
  const flow = integerField('flow_target', 1, 30000);
  const k = integerField('flow_k', 1, 100000);
  const initialConfig = h('p', { class: 'control-note', text: msg('initial_config') });
  const ambient = h('select', { class: 'control-input', data: { boardField: 'ambient_preferred' } }, [1, 2].map((value) =>
    h('option', { text: named('ambient', value), attrs: { value } })));
  const offsets = TEMPERATURES.map((key) => integerField(`offset.${key}`, -2000, 2000));
  const probes = TEMPERATURES.slice(0, 4).map((key) => h('select', {
    class: 'control-input board-rom', data: { boardField: `rom.${key}` },
  }));
  const draftInputs = [flow.input, k.input, ambient, ...offsets.map((field) => field.input), ...probes];
  const probeSummary = h('p', { class: 'control-note board-probes' });
  const result = resultLine();
  let status = null;
  let draftDevice = null;
  let bound = null;
  const edited = new Set();
  let submitted = null;
  let submitting = false;
  let saveFeedback = null;
  let lastProbeList = '';
  const sameSettings = (a, b) => a && b && a.flow_target_ml_min === b.flow_target_ml_min &&
    a.flow_k_ppl === b.flow_k_ppl && a.ambient_preferred === b.ambient_preferred &&
    a.temperature_offset_centi_c.every((value, index) => value === b.temperature_offset_centi_c[index]) &&
    a.probe_rom.every((rom, index) => rom.toUpperCase() === b.probe_rom[index].toUpperCase());

  function refreshProbes(selection) {
    const selected = selection ?? probes.map((input) => input.value);
    const found = new Set(status?.probes);
    const temperatures = status?.probe_temperatures;
    const ageMs = status?.probes_age_ms;
    const config = status?.config;
    // Backports use the same telemetry slots for NTC sensors, regardless of saved ROMs.
    const useTelemetry = !temperatures && status?.probe_telemetry_supported === true &&
      config && config.revision === status.telemetry?.config_revision;
    const samples = useTelemetry ? boardSamples(status) : [];
    const boundRoms = config?.probe_rom.map((rom) => rom.toUpperCase()) ?? [];
    const roms = new Set([...found, ...boundRoms, ...selected]);
    roms.delete(EMPTY_ROM);
    roms.delete('');
    const options = [...roms].map((rom) => {
      // Legacy telemetry follows the board's confirmed binding, never the draft or discovery order.
      const sample = samples[boundRoms.indexOf(rom)];
      const value = temperatures ? temperatures[rom] : sample?.quality === 1 ? sample.value : null;
      if (!temperatures && Number.isFinite(value)) found.add(rom);
      const reading = Number.isFinite(value) ? `${(value / 100).toFixed(2)} °C` : msg('probe_unavailable');
      const missing = Number.isFinite(ageMs) && !found.has(rom);
      return [rom, `${missing ? msg('probe_missing') : reading} · ${rom}`];
    });
    const key = JSON.stringify(options);
    if (selection || key !== lastProbeList) {
      lastProbeList = key;
      probes.forEach((input, index) => {
        input.replaceChildren(h('option', { text: named('quality', 2), attrs: { value: '' } }),
          ...options.map(([value, text]) => h('option', { text, attrs: { value } })));
        input.value = selected[index];
      });
    }
    let summary = msg('probe_hint');
    if (Number.isFinite(ageMs)) {
      if (!found.size) summary = msg('no_probes');
      else if (!temperatures) summary = msg('probe_legacy');
      else summary = msg('found_probes', { count: found.size, seconds: Math.floor(ageMs / 1000) });
    }
    setText(probeSummary, summary);
  }

  function adopt(config, keepEdits = false) {
    if (!config) return;
    if (!keepEdits) edited.clear();
    bound = config;
    if (!edited.has(flow.input)) flow.input.value = String(config.flow_target_ml_min);
    if (!edited.has(k.input)) k.input.value = String(config.flow_k_ppl);
    if (!edited.has(ambient)) ambient.value = String(config.ambient_preferred);
    offsets.forEach(({ input }, index) => {
      if (!edited.has(input)) input.value = String(config.temperature_offset_centi_c[index]);
    });
    refreshProbes(config.probe_rom.map((rom, index) => {
      if (edited.has(probes[index])) return probes[index].value;
      return rom === EMPTY_ROM ? '' : rom.toUpperCase();
    }));
  }

  function showChanges() {
    const changes = [];
    if (bound) {
      const original = [bound.flow_target_ml_min, bound.flow_k_ppl, bound.ambient_preferred,
        ...bound.temperature_offset_centi_c, ...bound.probe_rom];
      draftInputs.forEach((input, index) => {
        const key = input.dataset.boardField;
        const format = (value) => {
          if (key === 'ambient_preferred') return named('ambient', Number(value));
          if (key.startsWith('rom.')) return !value || value === EMPTY_ROM ? named('quality', 2) : value.toUpperCase();
          return value === '' ? EMPTY : String(Number(value));
        };
        const before = format(original[index]);
        const after = format(input.value);
        const changed = edited.has(input) && before !== after;
        input.classList.toggle('draft-changed', changed);
        if (changed) changes.push([msg(key), before, after]);
      });
    }
    comparison.update(changes);
    return changes.length;
  }

  function candidate() {
    const probeRom = probes.map((input) => input.value.trim().toUpperCase() || EMPTY_ROM);
    const used = probeRom.filter((rom) => rom !== EMPTY_ROM);
    const result = {
      revision: bound?.revision ?? 0, flow_target_ml_min: flow.read(), flow_k_ppl: k.read(),
      ambient_preferred: Number(ambient.value), temperature_offset_centi_c: offsets.map(({ read }) => read()),
      probe_rom: probeRom,
    };
    if (result.flow_target_ml_min === null || result.flow_k_ppl === null ||
        result.temperature_offset_centi_c.some((value) => value === null) ||
        ![1, 2].includes(result.ambient_preferred) ||
        used.some((rom) => !/^28[0-9A-F]{14}$/.test(rom)) || new Set(used).size !== used.length) return null;
    return result;
  }

  const read = button('read_config', () => request('get_config'));
  const list = button('list_probes', () => request('list_probes'));
  const rebase = button('discard_draft', () => {
    submitted = null;
    saveFeedback = null;
    adopt(status?.config);
    binding.checked = false;
    update(status);
  });
  const binding = h('input', { attrs: { type: 'checkbox' }, data: { boardField: 'confirm_probes' } });
  const bindingConfirm = nestedField('confirm_probes', binding);
  const save = button('save_config', async () => {
    if (save.disabled) return;
    const submission = { config: candidate(), receipt: null };
    submitted = submission;
    saveFeedback = null;
    submitting = true;
    update(status);
    const response = await request('write_config', { config: submission.config });
    submitting = false;
    if (submitted === submission) {
      if (response?.ok && response.value) submission.receipt = response.value;
      else {
        saveFeedback = explainError(response?.error) || msg(response?.ok ? 'request_unconfirmed' : 'unavailable');
        submitted = null;
      }
    }
    update(status);
  }, { tone: 'button--primary' });

  function update(next) {
    status = next;
    const device = next?.device_id;
    if (device && device !== draftDevice) {
      draftDevice = device;
      for (const input of draftInputs) input.value = '';
      edited.clear();
      bound = null;
      submitted = null;
      saveFeedback = null;
      result.show('');
      binding.checked = false;
    }
    const boardRevision = next?.telemetry?.config_revision;
    const config = next?.config;
    const outcome = boardRequestOutcome(next, submitted?.receipt);
    if (outcome && outcome.state !== 'pending') {
      if (outcome.state === 'succeeded' && config?.revision > submitted.config.revision &&
          sameSettings(config, submitted.config)) {
        adopt(config);
        binding.checked = false;
        result.show(msg('readback_saved', { revision: config.revision }), 'ok');
      } else {
        saveFeedback = explainError(outcome.error) || msg('request_unconfirmed');
      }
      submitted = null;
    }
    // Only the first read may fill gaps in a draft. Later revisions require an explicit reload.
    const dirty = edited.size > 0;
    if (config && (!bound || (!dirty && bound.revision !== config.revision))) {
      adopt(config, dirty);
      result.show('');
    } else if (!bound && boardRevision === 0) {
      adopt({ revision: 0, flow_target_ml_min: 1500, flow_k_ppl: 450, ambient_preferred: 1,
        temperature_offset_centi_c: [0, 0, 0, 0, 0], probe_rom: Array(4).fill(EMPTY_ROM) }, dirty);
    }
    refreshProbes();
    setText(revision, msg('config_revision', { revision: boardRevision ?? EMPTY, draft: bound?.revision ?? EMPTY }));
    setHidden(initialConfig, boardRevision !== 0 || Boolean(config));
    const fresh = hasFreshBoardTelemetry(next);
    const allOff = next?.telemetry?.output_state === 2 && !next.telemetry.switch_drives &&
      next.telemetry.applied_duty.every((value) => value === 0);
    const busy = Boolean(next?.pending || submitting);
    const draft = candidate();
    const probeChanged = draft && bound && draft.probe_rom.some((rom, index) => rom !== bound.probe_rom[index].toUpperCase());
    const stale = bound && bound.revision !== boardRevision;
    const tuningReady = next?.tuning && next.tuning.revision === boardRevision;
    const windowMismatch = draft && !stale && tuningReady && !flowWindowValid(draft, next.tuning.stored.flow_stop_ms);
    const changed = showChanges();
    const requirements = [];
    if (!fresh) requirements.push(msg('waiting_telemetry.label'));
    else if (next.telemetry.output_state !== 2) requirements.push(t('settings.pendingStop'));
    else if (!allOff) requirements.push(t('settings.pendingOff'));
    else requirements.push(t('settings.ready'));
    if (next?.temperature_calibration?.collecting) requirements.push(t('settings.pendingCal'));
    if (!next?.write_enabled) requirements.push(t('settings.auth'));
    if (boardRevision === 0) requirements.push(t('settings.first'));
    else if (!bound) requirements.push(msg('read_config'));
    else if (fresh && !changed && !stale) requirements.push(t('settings.noChange'));
    setText(conditions, requirements.join(' · '));
    setTone(conditions, fresh && allOff ? 'info' : 'warn');
    setHidden(bindingConfirm, !probeChanged);
    save.disabled = !(fresh && allOff && !busy && bound && !stale && draft &&
      !windowMismatch && !next.temperature_calibration?.collecting &&
      (!probeChanged || binding.checked) && (dirty || bound.revision === 0));
    read.disabled = list.disabled = !next?.session_open || busy;
    rebase.disabled = !dirty || !config || busy;
    if (saveFeedback) result.show(saveFeedback, 'error');
    else if (dirty && !draft) result.show(msg('invalid_config'), 'error');
    else if (dirty && windowMismatch) result.show(msg('flow_window_error'), 'error');
    else if (dirty && stale && fresh) result.show(msg('stale_config'), 'warn');
    else if (dirty && !busy) result.show('');
  }

  for (const input of draftInputs) {
    input.addEventListener('input', () => {
      edited.add(input);
      saveFeedback = null;
      binding.checked = false;
      update(status);
    });
  }
  binding.addEventListener('change', () => update(status));
  const group = (items) => h('div', { class: 'board-field-grid' }, items);
  pumps.body.append(group([flow.el]));
  card.actions.append(list);
  card.body.append(probeSummary,
    h('div', { class: 'board-field-grid board-probe-grid' },
      probes.map((input, index) => nestedField(`rom.${TEMPERATURES[index]}`, input))),
    group([k.el, nestedField('ambient_preferred', ambient)]), group(offsets.map(({ el }) => el)));
  const actions = h('section', { class: 'card board-config-actions', attrs: { 'aria-label': msg('config') } }, [
    h('div', { class: 'cal-save-row' }, [
      revision, h('div', { class: 'control-actions' }, [read, rebase, save]),
    ]),
    conditions, comparison.el, initialConfig, bindingConfirm, result.el,
  ]);
  return { sensors: card.el, pumps: pumps.el, actions, update };
}

function createTemperatureCalibration(request) {
  // Prioritize collection progress and the current action. Use the shared card,
  // field grid, action spacing and result styles for instructions and readback.
  const card = createCard(msg('temperature_calibration'), { sub: msg('temperature_calibration_setup') });
  const progress = h('p', { class: 'control-note' });
  const saved = h('p', { class: 'control-note' });
  const feedback = resultLine();
  const coldTarget = integerField('calibration_cold_target', 0, 69);
  const targetFields = h('div', { class: 'board-field-grid' }, [coldTarget.el]);
  let status = null;
  let submission = null;
  let targetInitialized = false;

  function action(name, options, fields = () => ({})) {
    const trigger = button(name, async () => {
      if (trigger.disabled || submission?.pending) return;
      const revision = status.temperature_calibration.revision;
      const args = fields();
      const sent = { pending: true };
      submission = sent;
      update(status);
      const response = await request(name, { revision, ...args });
      if (submission !== sent) return;
      sent.pending = false;
      sent.receipt = response?.value;
      sent.error = response?.ok && sent.receipt ? '' : response?.error || msg('request_unconfirmed');
      update(status);
    }, options);
    return trigger;
  }

  const begin = action('begin_temperature_calibration', {}, () => ({ cold_target_centi_c: coldTarget.read() * 100 }));
  const save = action('save_temperature_calibration', { tone: 'button--primary' });
  const cancel = action('cancel_temperature_calibration');
  const reset = action('reset_temperature_calibration');
  card.body.append(progress, targetFields, saved,
    h('div', { class: 'control-actions' }, [begin, save, cancel, reset]), feedback.el);
  coldTarget.input.addEventListener('input', () => update(status));

  function update(next) {
    if (!next?.session_open || next?.device_id !== status?.device_id) submission = null;
    if (next?.device_id !== status?.device_id) targetInitialized = false;
    status = next;
    const calibration = next?.temperature_calibration;
    setHidden(card.el, !calibration);
    if (!calibration) return;
    const telemetry = next.telemetry;
    if (!targetInitialized && telemetry) {
      const air = boardSamples(next)[4];
      const suggested = air?.quality === 1 ? Math.ceil(air.value / 100 + 2) : 30;
      coldTarget.input.value = String(Math.min(69, Math.max(0, suggested)));
      targetInitialized = true;
    }
    const live = hasFreshBoardTelemetry(next) && telemetry.config_revision === calibration.revision;
    const outcome = boardRequestOutcome(next, submission?.receipt);
    const pending = submission?.pending || outcome?.state === 'pending';
    const writable = live && !next.pending && !pending;
    const stopped = writable && telemetry.output_state === 2 && !telemetry.switch_drives &&
      telemetry.applied_duty.every((value) => value === 0);
    const canCalibrate = stopped && calibration.probes_bound && calibration.revision > 0 &&
      calibration.revision < 0xffffffff;
    begin.disabled = !(canCalibrate && !calibration.collecting && !(telemetry.flags & 64) && coldTarget.read() !== null);
    save.disabled = !(canCalibrate && calibration.ready);
    cancel.disabled = !(writable && calibration.collecting);
    reset.disabled = !(canCalibrate && !calibration.collecting && calibration.curves);
    setHidden(begin, calibration.collecting);
    setHidden(save, !calibration.collecting);
    setHidden(cancel, !calibration.collecting);
    setHidden(reset, calibration.collecting || !calibration.curves);
    setHidden(targetFields, calibration.collecting || !calibration.probes_bound);

    const range = calibration.bins ? `${calibration.cold_bin}–${calibration.hot_bin} °C` : EMPTY;
    const info = !calibration.probes_bound ? 'calibration_bind_probes' :
      calibration.settling ? 'calibration_settling' :
      calibration.ready ? 'calibration_ready' :
      calibration.waiting_for_slow_cooling ? 'calibration_slow_cooling' :
      calibration.collecting ? 'calibration_collecting' : 'calibration_before_start';
    setText(progress, msg(info, { samples: calibration.samples, bins: calibration.bins, range,
      target: (calibration.cold_target_centi_c / 100).toFixed(1) }));
    setHidden(saved, !calibration.curves);
    const describe = ({ raw_min, raw_max, rmse_centi_c }) =>
      `${(raw_min / 100).toFixed(2)}–${(raw_max / 100).toFixed(2)} °C (RMSE ${(rmse_centi_c / 100).toFixed(2)} °C)`;
    if (calibration.curves) {
      setText(saved, msg('calibration_saved', { a: describe(calibration.curves[0]), b: describe(calibration.curves[1]) }));
    }
    const rejected = outcome && !['pending', 'succeeded'].includes(outcome.state);
    const error = submission?.error || (rejected && (outcome.error || msg('request_unconfirmed')));
    feedback.show(explainError(error) || (pending ? msg('sending') :
      outcome?.state === 'succeeded' ? msg('updated') : ''), error ? 'error' : pending ? 'info' : 'ok');
  }
  return { el: card.el, update };
}

export function createBoardControls(client) {
  const control = createCard(msg('control'));
  const manualCard = createCard(t('subnav.control.manual'));
  const autoCard = createCard(t('subnav.control.automatic'));
  const result = resultLine();
  const stateLine = h('p', { class: 'control-note' });
  const modeLine = h('div', { class: 'control-mode-line' });
  let status = null;
  let localBusy = false;
  let immediateError = '';
  let tracked = null;
  let latestSend = 0;
  let shutdownUncertain = false;

  async function send(action, fields, options) {
    const ordinary = action !== 'stop';
    // Cancel pending edits before the confirmation can release the busy client.
    if (!ordinary) manualTargets.reset();
    if (localBusy && ordinary) return { ok: false, busy: true };
    if (ordinary) localBusy = true;
    const sendId = ++latestSend;
    tracked = null;
    immediateError = '';
    update(status);
    result.show(msg('sending'), 'info');
    const response = await client.request(action, fields, options);
    if (ordinary) localBusy = false;
    if (sendId === latestSend) {
      tracked = { action, receipt: response?.ok ? response.value : null };
      if (!tracked.receipt) {
        immediateError = response?.error ||
          msg(response?.ok ? 'request_unconfirmed' : response?.busy ? 'busy' : 'unavailable');
      }
    }
    update(client.get());
    return response;
  }

  const enable = button('enable_write', () => send('set_write_permission', { enabled: !status.write_enabled }));
  const manual = button('acquire_manual', () => send('acquire_control', { mode: 2 }));
  const auto = button('acquire_auto', () => send('acquire_control', { mode: 3 }));
  const autoReason = h('p', { class: 'control-note' });
  const release = button('release', () => send('release_control'));
  const manualTargets = createManualTargets({ send, client });

  const safety = createCard(msg('protection'));
  const stop = button('stop', () => send('stop'), { tone: 'button--danger' });
  const clear = button('clear_ocp', () => send('clear_ocp'));
  const start = button('start', () => send('start', { confirm_uncertain: false }));
  const recover = button('recover_start', () => send('start', { confirm_uncertain: true }));
  const recoveryHelp = h('p', { class: 'control-note board-start-help', text: msg('start_uncertain_help') });

  const maintenance = createMaintenance(send);
  const calibration = createTemperatureCalibration(client.request);
  const tuning = createBoardTuning(client);
  const heat = createHeatSettings(client);
  const el = h('div', { class: 'board-controls' }, [
    control.el, safety.el, manualCard.el, autoCard.el, maintenance.actions, maintenance.pumps,
    maintenance.sensors, calibration.el, result.el, tuning.actions, ...Object.values(tuning.sections), heat.el,
  ]);
  control.body.append(stateLine, h('div', { class: 'control-actions' }, [enable, release]));
  manualCard.body.append(h('div', { class: 'control-actions' }, [manual]), manualTargets.el);
  autoCard.body.append(autoReason, h('div', { class: 'control-actions' }, [auto]));
  safety.body.append(h('div', { class: 'control-actions' }, [stop, clear, start, recover]));
  safety.body.append(recoveryHelp);

  function update(next) {
    if (status?.generation === 'v2' && (next?.generation !== 'v2' ||
        status.device_id !== next.device_id || status.protocol_session !== next.protocol_session ||
        (status.session_open && !next.session_open))) {
      immediateError = '';
      shutdownUncertain = false;
      result.show('');
      tracked = null;
      latestSend += 1;
      manualTargets.reset();
    }
    status = next;
    setHidden(el, next?.generation !== 'v2');
    setHidden(modeLine, next?.generation !== 'v2');
    maintenance.update(next);
    calibration.update(next);
    tuning.update(next);
    heat.update(next);
    if (next?.generation !== 'v2') return;
    const live = hasFreshBoardTelemetry(next);
    const telemetry = next.telemetry;
    const running = live && telemetry.output_state === 1;
    const grant = live && telemetry.grant_id > 0;
    const busy = localBusy || Boolean(next.pending) || next.closing === true;
    const writable = next.session_open && !busy;
    const mode = telemetry?.mode;
    const permit = telemetry?.output_state;
    const flags = telemetry?.flags ?? 0;
    const flagsText = FLAGS.filter((_, bit) => flags & (1 << bit)).map((flag) => msg(`flag.${flag}`)).join(' · ');
    const permission = msg(next.write_enabled ? 'permission_on' : 'permission_off');
    setText(modeLine, live ? [named('mode', mode), named('permit', permit), permission].join('　·　')
      : msg('waiting_telemetry.label') + '　·　' + permission);
    setTone(modeLine, running ? 'info' : 'warn');
    setText(stateLine, live ? msg('control_state', {
      mode: named('mode', mode), permit: named('permit', permit),
      grant: telemetry.grant_id || EMPTY, flags: flagsText || EMPTY,
    }) : msg('waiting_telemetry.label'));
    setText(enable, msg(next.write_enabled ? 'disable_write' : 'enable_write'));
    enable.disabled = !next.session_open || busy;
    const canAcquire = writable && running && mode !== 1;
    manual.disabled = !canAcquire || (grant && mode === 2);
    const autoProfileSupported = [1, 2].includes(next.control_profile);
    const tuningReady = next?.tuning_unsupported === true ||
      (next?.tuning && next.tuning.revision === telemetry?.config_revision);
    const degraded = next.power && (next.power.stalled || next.power.invalid || (flags & 16));
    auto.disabled = degraded || !canAcquire || (grant && mode === 3) || !autoProfileSupported || !tuningReady || !next.config ||
      next.config.revision !== telemetry?.config_revision;
    setText(autoReason, degraded ? t('power.degraded') : msg(!autoProfileSupported ? 'unknown_profile' : !tuningReady ? 'await_tuning' : 'auto_rule'));
    release.disabled = !(writable && grant);
    const manualAllowed = next.write_enabled && running && grant && mode === 2;
    manualTargets.update(next, manualAllowed, busy);
    stop.disabled = !canStopBoard(next);
    clear.disabled = !(writable && live && (flags & 2));
    const outcome = boardRequestOutcome(next, tracked?.receipt);
    const rejected = outcome && !['pending', 'succeeded'].includes(outcome.state);
    // STOP can mask an earlier uncertain shutdown until a successful start.
    if (live && permit === 5) shutdownUncertain = true;
    if (running) shutdownUncertain = false;
    const requestError = immediateError || (rejected && outcome.error);
    const staleStart = next.error === 'start: board_state_blocked' && (tracked || localBusy);
    const statusError = staleStart ? null : next.error;
    // Cancelling the dialog changes the message, not the board's last refusal.
    const startBlocked = next.error === 'start: board_state_blocked' ||
      (tracked?.action === 'start' && requestError === 'board_state_blocked');
    const ready = live && (flags & 1) && !(flags & 2) && telemetry.config_revision > 0 &&
      !next.temperature_calibration?.collecting;
    const normalStart = permit === 2 || permit === 4;
    const recovery = legacyRecovery(next) || (!next.power && shutdownUncertain);
    const offerRecovery = recovery && (permit === 5 || (normalStart && (shutdownUncertain || (ready && startBlocked))));
    start.disabled = !(writable && ready && normalStart);
    recover.disabled = !(writable && ready && offerRecovery);
    setHidden(start, permit === 5);
    setHidden(recover, !offerRecovery);
    setHidden(recoveryHelp, !offerRecovery);
    const error = explainError(requestError, tracked?.action, recovery) ||
      (rejected ? msg('request_unconfirmed') : explainError(statusError, null, recovery));
    const pendingAction = outcome?.state === 'pending' ? tracked.action : next.pending;
    const pending = localBusy ? msg('sending') : pendingAction ? msg('pending', { action: pendingAction }) : '';
    result.show(error || pending || (outcome?.state === 'succeeded' ? msg('updated') : ''),
      error ? 'error' : pending ? 'info' : 'ok');
  }
  update(null);
  return {
    el, update,
    modeLine, operation: [control.el, safety.el],
    manual: manualCard.el,
    automatic: autoCard.el,
    manualTargets,
    updateDisplayPrefs(prefs) { manualTargets.updatePrefs(prefs); },
    settings: { pumps: maintenance.pumps, sensors: [maintenance.sensors, calibration.el], actions: maintenance.actions,
      tuning, heat: heat.el },
    result: result.el,
  };
}
