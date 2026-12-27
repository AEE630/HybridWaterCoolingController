import { t } from '../i18n/index.js';
import { createCard } from './components.js';
import { h, setHidden, setText, setTone } from './dom.js';

const label = (key) => t(`heat.${key}`);
const SOURCE_ROLES = [['cpu_power', 'cpu_temperature'], ['gpu_power', 'gpu_temperature']];
const HEAT_READING_FRESH_MS = 2500;
const responseGroups = ['pump_response', 'fan_response', 'temperature_response'];
const settingsFields = [
  ['flow_ml_min_per_w', 0], ['maximum_flow_ml_min', 0],
  ['boost_pct_per_w', 0], ['boost_max_pct', 0], ['boost_decay_s', 0],
  ['fan_pct_per_w', 0], ['fan_max_pct', 0],
];
const storageKey = (device) => `bypass.host-heat.v1.${device}`;
const physicalId = (value) => typeof value === 'string' && value.trim() ? value : null;
const legacyGpu = (config) => config?.channels?.[1]?.some(Boolean) && !physicalId(config.gpu_physical_device_id);
const devicePath = (id) => id.split('/').slice(2, -1).join('/');

export function createHeatSettings(client) {
  const card = createCard(label('title'), { sub: label('binding') });
  let status;
  let device;
  let busy = false;
  let operationEpoch = 0;
  let catalogKey = '';
  const feedback = h('p', { class: 'control-note', attrs: { role: 'status' } });
  const catalogHelp = h('p', { class: 'heat-catalog-help', attrs: { role: 'status' } });

  function numeric(name, initial, step = 'any') {
    const input = h('input', { class: 'control-input control-input--num', attrs: { type: 'number', min: 0, step } });
    input.value = String(initial);
    input.addEventListener('input', updateActions);
    return { input, el: h('label', { class: 'control-field board-field' }, [
      h('span', { text: label(name) }), input,
    ]) };
  }

  const fields = new Map(settingsFields.map(([key, initial]) => [key, numeric(key, initial, key === 'maximum_flow_ml_min' ? 1 : 'any')]));
  const responses = responseGroups.map((key) => {
    const up = numeric(`${key}_rise`, 0);
    const down = numeric(`${key}_fall`, 0);
    return { key, up, down };
  });
  const sources = SOURCE_ROLES.map((roles, index) => {
    const weight = numeric('weight', 1);
    const curve = h('textarea', { class: 'control-input', attrs: { rows: 2 }, on: { input: updateActions } });
    const selectors = roles.map((role) => {
      const input = h('select', { class: 'control-input' });
      const availability = h('small', { class: 'control-note' });
      const reading = h('small', { class: 'control-note' });
      const selector = { role, input, availability, reading, binding: null, problem: '', el: h('label', { class: 'control-field board-field' }, [
        h('span', { text: label(role) }), input, availability, reading,
      ]) };
      input.addEventListener('change', () => {
        if (index === 1) {
          const channel = status?.heat?.channels?.find(({ id }) => id === input.value);
          selector.binding = input.value
            ? { id: input.value, physical: physicalId(channel?.physical_device_id) } : null;
        }
        showSelectors();
        updateActions();
      });
      return selector;
    });
    return { weight, curve, selectors, el: h('fieldset', { class: 'heat-source-fields' }, [
      h('legend', { text: label(index === 0 ? 'cpu' : 'gpu') }),
      h('div', { class: 'board-field-grid' }, [...selectors.map(({ el }) => el), weight.el]),
      h('label', { class: 'control-field' }, [h('span', { text: label('curve') }), curve]),
    ]) };
  });

  function parse(input) {
    const value = input.value.trim() === '' ? NaN : Number(input.value);
    return Number.isFinite(Math.fround(value)) && value >= 0 ? value : null;
  }

  function draft() {
    const gpu = sources[1].selectors;
    if (gpu.some((selector) => selector.problem)) return null;
    const settings = {};
    for (const [key, field] of fields) {
      const value = parse(field.input);
      if (value === null) return null;
      settings[key] = value;
    }
    for (const { key, up, down } of responses) {
      const rise_s = parse(up.input);
      const fall_s = parse(down.input);
      if (rise_s === null || fall_s === null) return null;
      settings[key] = { rise_s, fall_s };
    }
    if (settings.boost_max_pct > 100 || settings.fan_max_pct > 100 ||
        !Number.isInteger(settings.maximum_flow_ml_min) || settings.maximum_flow_ml_min > 30000 ||
        (settings.flow_ml_min_per_w > 0 && settings.maximum_flow_ml_min <= (status?.config?.flow_target_ml_min ?? 0))) return null;
    settings.sources = [];
    const channels = [];
    for (const source of sources) {
      const weight = parse(source.weight.input);
      if (weight === null) return null;
      const temperature_curve = [];
      for (const line of source.curve.value.split(/\r?\n/).filter((line) => line.trim())) {
        const parts = line.split(/[,，]/).map((part) => part.trim());
        const [temperature_c, duty] = parts.map(Number);
        const previous = temperature_curve.at(-1);
        if (parts.length !== 2 || parts.some((part) => part === '') ||
            !Number.isFinite(Math.fround(temperature_c)) || !Number.isFinite(duty) || duty < 0 || duty > 100 ||
            (previous && (temperature_c <= previous.temperature_c || duty < previous.duty))) return null;
        temperature_curve.push({ temperature_c, duty });
      }
      if (temperature_curve.length > 8) return null;
      settings.sources.push({ weight, temperature_curve });
      channels.push(source.selectors.map(({ input }) => input.value || null));
    }
    const binding = gpu[0].binding ?? gpu[1].binding;
    return binding ? { channels, settings, gpu_physical_device_id: binding.physical } : { channels, settings };
  }

  function result(text, ok) {
    setText(feedback, text);
    setTone(feedback, ok ? 'ok' : 'warn');
  }

  function showSelectors(config) {
    const catalog = status?.heat?.channels ?? [];
    const sourceStatus = status?.heat?.source_status;
    const catalogAvailable = status?.heat != null && sourceStatus !== 'transport' &&
      !(sourceStatus === 'never_tried' && status.heat.age_ms == null);
    const help = !catalogAvailable ? label('start_sidecar')
      : sourceStatus === 'live' && !catalog.length ? label('check_sidecar') : '';
    setText(catalogHelp, help);
    setHidden(catalogHelp, !help);
    const [power, temperature] = sources[1].selectors.map(({ binding }) => binding);
    const mixed = power && temperature &&
      (power.physical !== temperature.physical || devicePath(power.id) !== devicePath(temperature.id));
    for (const [index, source] of sources.entries()) {
      for (const [measure, selector] of source.selectors.entries()) {
        const { input, role, binding, availability } = selector;
        const selected = config?.channels?.[index]?.[measure] ?? binding?.id ?? input.value;
        const roleChannels = catalog.filter((channel) => channel.id.startsWith(`heat/${role}/`));
        const current = roleChannels.find(({ id }) => id === selected);
        // Preserve the original selection independently of the live enumeration. A
        // separate option allows explicit re-selection even if the path was reused.
        let conflict = '';
        if (binding) {
          if (!binding.physical) conflict = label(binding.legacy ? 'gpu_reselect' : 'gpu_identity_required');
          else if (current && !physicalId(current.physical_device_id)) conflict = label('gpu_identity_required');
          else if (current && current.physical_device_id !== binding.physical) conflict = label('gpu_identity_mismatch');
        }
        selector.problem = conflict || (binding && mixed ? label('gpu_identity_mismatch') : '');
        const choices = roleChannels.map(({ id }) => id);
        if (selected && !current && !conflict) choices.push(selected);
        input.replaceChildren(h('option', { attrs: { value: '' }, text: label('unbound') }),
          ...choices.map((id) => {
            const path = id.split('/').slice(2).join(' / ');
            const name = status?.heat_names?.[id];
            const channel = catalog.find((candidate) => candidate.id === id);
            const unit = channel?.unit === 'c' ? '°C' : channel?.unit === 'w' ? 'W' : channel?.unit || '';
            const suffix = unit ? ` · ${unit}` : '';
            const deviceId = channel?.physical_device_id ?? binding?.physical;
            const identity = deviceId ? ` · ${deviceId}` : '';
            return h('option', { attrs: { value: id }, text: `${name ? `${name} (${path})` : path}${identity}${suffix}` });
          }));
        if (conflict) {
          input.append(h('option', { attrs: { value: 'unverified', disabled: true },
            text: [selected, binding.physical].filter(Boolean).join(' · ') }));
        }
        input.value = conflict ? 'unverified' : selected || '';
        const hint = selector.problem || (!catalogAvailable ? label('catalog_unavailable')
          : selected && !current
            ? label('selected_unavailable')
          : catalog.length === 0 ? label('catalog_empty')
          : roleChannels.length === 0 ? label('role_empty') : '');
        setText(availability, hint);
        setTone(availability, hint ? 'warn' : 'unknown');
      }
    }
  }

  function adopt(config) {
    for (const [key, initial] of settingsFields) {
      fields.get(key).input.value = String(config?.settings?.[key] ?? initial);
    }
    for (const { key, up, down } of responses) {
      up.input.value = String(config?.settings?.[key]?.rise_s ?? 0);
      down.input.value = String(config?.settings?.[key]?.fall_s ?? 0);
    }
    for (const [index, source] of sources.entries()) {
      source.weight.input.value = String(config?.settings?.sources?.[index]?.weight ?? 1);
      source.curve.value = config?.settings?.sources?.[index]?.temperature_curve
        .map(({ temperature_c, duty }) => `${temperature_c}, ${duty}`).join('\n') || '';
    }
    for (const [index, source] of sources.entries()) {
      for (const [measure, selector] of source.selectors.entries()) {
        const id = config?.channels?.[index]?.[measure];
        selector.input.value = id || '';
        selector.binding = index === 1 && id
          ? { id, physical: physicalId(config.gpu_physical_device_id), legacy: legacyGpu(config) } : null;
      }
    }
    showSelectors(config);
    updateActions();
  }

  const action = (key, click) => h('button', { class: 'button', text: label(key), attrs: { type: 'button' }, on: { click } });
  const apply = action('apply', () => {
    const config = draft();
    if (config) return submit(config);
  });
  apply.classList.add('button--primary');
  const disable = action('disable', () => submit(null));
  const load = action('load', async () => {
    if (busy || !device) return;
    const endpoint = device;
    const epoch = ++operationEpoch;
    const current = () => endpoint === device && epoch === operationEpoch;
    busy = true;
    updateActions();
    try {
      let stored;
      if (client.invoke) {
        const response = await client.invoke('heat_preset', { deviceId: endpoint });
        if (!current()) return;
        if (!response?.ok) throw Error(response?.error);
        stored = response.value;
      }
      if (!stored) {
        stored = JSON.parse(globalThis.localStorage?.getItem(storageKey(endpoint)) || 'null');
        if (stored && client.invoke && !legacyGpu(stored)) {
          const migrated = await client.invoke('heat_preset', { deviceId: endpoint, config: stored });
          if (!current()) return;
          if (!migrated?.ok) throw Error(migrated?.error);
        }
      }
      if (!stored) return result(label('no_preset'), false);
      adopt(stored);
      if (legacyGpu(stored)) result(label('gpu_reselect'), false);
      else result(label('preset_loaded'), true);
    } catch {
      if (!current()) return;
      adopt(status?.heat_config);
      result(label('storage_error'), false);
    } finally {
      if (current()) { busy = false; updateActions(); }
    }
  });
  const save = action('save', async () => {
    const config = draft();
    if (!config || busy || !device) return;
    const endpoint = device;
    const epoch = ++operationEpoch;
    const current = () => endpoint === device && epoch === operationEpoch;
    busy = true;
    updateActions();
    try {
      if (client.invoke) {
        const response = await client.invoke('heat_preset', { deviceId: endpoint, config });
        if (!current()) return;
        if (!response?.ok) throw Error(response?.error);
      } else {
        globalThis.localStorage.setItem(storageKey(endpoint), JSON.stringify(config));
      }
      result(label('preset_saved'), true);
    } catch {
      if (current()) result(label('storage_error'), false);
    } finally {
      if (current()) { busy = false; updateActions(); }
    }
  });

  async function submit(config) {
    if (busy || !device) return;
    const endpoint = device;
    const epoch = ++operationEpoch;
    busy = true;
    updateActions();
    try {
      const reply = await client.request('configure_heat', { config });
      if (endpoint !== device || epoch !== operationEpoch) return;
      result(reply?.ok ? label('applied') : reply?.error || t('board.unavailable'), !!reply?.ok);
    } catch (error) {
      if (endpoint === device && epoch === operationEpoch) result(String(error), false);
    } finally {
      if (endpoint === device && epoch === operationEpoch) {
        busy = false;
        update(client.get());
      }
    }
  }

  function updateActions() {
    const available = !!status?.session_open && !busy && !!draft();
    apply.disabled = !available;
    save.disabled = !device || !available;
    load.disabled = !device || busy;
    disable.disabled = !status?.session_open || !status.heat_config || busy;
    const heat = status?.heat;
    for (const { selectors } of sources) {
      for (const { input, reading, problem } of selectors) {
        const channel = heat?.channels?.find(({ id }) => id === input.value);
        const fresh = heat?.age_ms != null && heat.age_ms <= HEAT_READING_FRESH_MS;
        setText(reading, !input.value || problem ? '' : !fresh || channel?.validity === 'stale'
          ? label('stale')
          : channel?.value != null
          ? t('heat.reading', { value: channel.value.toFixed(1), unit: channel.unit === 'c' ? '°C' : 'W', age: heat.age_ms })
          : label(channel?.validity === 'stale' ? 'stale' : 'missing'));
      }
    }
  }

  function update(next) {
    status = next;
    const nextDevice = next?.device_id || null;
    if (device !== nextDevice) {
      device = nextDevice;
      operationEpoch += 1;
      busy = false;
      adopt(next?.heat_config);
      result('', true);
    }
    const catalog = JSON.stringify([next?.heat?.source_status, next?.heat?.age_ms == null,
      (next?.heat?.channels ?? []).map(({ id, unit, physical_device_id }) => [id, unit, physical_device_id, next.heat_names?.[id]])]);
    if (catalog !== catalogKey) {
      catalogKey = catalog;
      showSelectors();
    }
    updateActions();
  }

  card.body.append(catalogHelp, ...sources.map(({ el }) => el),
    h('div', { class: 'board-field-grid' }, [...fields.values()].map(({ el }) => el)),
    h('div', { class: 'board-field-grid' }, responses.flatMap(({ up, down }) => [up.el, down.el])),
    h('div', { class: 'control-actions' }, [apply, disable, save, load]), feedback);
  updateActions();
  return { el: card.el, update };
}
