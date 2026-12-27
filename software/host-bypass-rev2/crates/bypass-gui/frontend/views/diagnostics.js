import { t } from '../i18n/index.js';
import { hasFreshBoardTelemetry } from '../board.js';
import { age, DASH } from '../selectors/format.js';
import { createCard, createTextButton } from './components.js';
import { h, setHidden, setText, setTone } from './dom.js';
import { createServiceView } from './service.js';

export function createDiagnosticsView({ onOpenEvidence, onOpenLogs, commands = null, onServiceModeChange = null, onOverrideChange }) {
  const heading = h('header', { class: 'page-head' }, [
    h('div', {}, [
      h('h1', { class: 'page-title', text: t('view.diag.title') }),
      h('p', { class: 'page-subtitle', text: t('view.diag.subtitle') }),
    ]),
  ]);
  const status = createCard(t('view.diag.link.title'));
  const connection = h('dd');
  const freshness = h('dd');
  const heartbeat = h('dd');
  const heartbeatRow = fact(t('view.diag.heartbeat'), heartbeat);
  const device = h('dd');
  const revision = h('dd');
  const deviceRow = fact(t('board.device_id_label'), device);
  const revisionRow = fact(t('board.revision'), revision);
  const error = h('p', { class: 'control-note' });
  status.body.append(h('dl', { class: 'board-facts' }, [
    fact(t('view.diag.connection'), connection),
    fact(t('view.diag.telemetry'), freshness),
    heartbeatRow, deviceRow, revisionRow,
  ]), error);
  status.body.append(h('div', { class: 'control-actions' }, [
    createTextButton(t('view.diag.evidence'), { className: 'button', onClick: onOpenEvidence }),
    createTextButton(t('view.diag.logs'), { className: 'button', onClick: onOpenLogs }),
  ]));

  const power = createCard(t('power.title'));
  const facts = {};
  const fields = ['vbus', 'edge', 'lowTime', 'state', 'boot', 'stop', 'stage', 'pump_a', 'pump_b', 'fan', 'restore'];
  power.body.append(h('dl', { class: 'board-facts' }, fields.map((key) => {
    facts[key] = h('dd');
    return fact(t('power.' + key), facts[key]);
  })));
  const warning = h('p', { class: 'control-note', attrs: { role: 'status' } });
  power.body.append(warning);
  setTone(warning, 'warn');
  function renderPower(status) {
    setHidden(power.el, status?.generation !== 'v2' && !status?.boot_result);
    const data = status?.power;
    const live = hasFreshBoardTelemetry(status) && data?.age_ms < 3500;
    if (!live) for (const key of fields) setText(facts[key], DASH);
    setText(facts.restore, status?.boot_result ? t('power.restore.' + status.boot_result) : DASH);
    const issues = [];
    if (!live) issues.push(t(status?.power_unsupported ? 'power.unsupported' : 'power.waiting'));
    else {
      const voltage = data.vbus & 1 ? (data.vbus & 2 ? 'high' : 'low') : 'unknown';
      setText(facts.vbus, t('power.' + voltage));
      setText(facts.edge, data.edge_ms + ' ms');
      setText(facts.lowTime, data.last_low_ms ? data.last_low_ms + ' ms' : DASH);
      setText(facts.state, t('power.state.' + data.state));
      setText(facts.boot, t('power.boot.' + data.boot_reason));
      setText(facts.stop, t('power.stop.' + data.stop_reason));
      setText(facts.stage, t('power.stage.' + data.stage));
      ['pump_a', 'pump_b', 'fan'].forEach((key, i) => {
        const bit = 1 << i;
        const result = data.invalid & bit ? 'invalid' : data.stalled & bit ? 'stalled' : data.passed & bit ? 'ok' : 'pending';
        const delta = data.delta_ma?.[i];
        const change = result !== 'pending' && Number.isFinite(delta) ? ' · Δ ' + delta + ' mA' : '';
        setText(facts[key], t('power.' + result) + change);
      });
      if (data.vbus & 4) issues.push(t('power.lost'));
      if (data.stalled || data.invalid) issues.push(t('power.isolated'));
      if (status.telemetry.flags & 16) issues.push(t('power.no_flow'));
      if (data.state === 4 || voltage === 'unknown') issues.push(t('power.no_edge'));
    }
    setText(warning, issues.join(' · '));
    setHidden(warning, !issues.length);
  }

  const service = createServiceView({ commands, onModeChange: onServiceModeChange, onOverrideChange });
  const serviceBlock = h('div', { class: 'service-block' }, [service.el, service.panelEl]);
  const el = h('section', { class: 'view view--diagnostics', data: { viewPanel: 'diagnostics' } }, [heading, status.el, power.el, serviceBlock]);
  let lastModel = null;
  let boardStatus = null;

  function render() {
    renderPower(boardStatus);
    const v2 = boardStatus?.generation === 'v2';
    const link = lastModel?.chips.connection;
    const fresh = lastModel?.chips.freshness;
    const lease = lastModel?.chips.heartbeat;
    setText(connection, v2 ? t('board.generation.v2') : link ? t(link.key, link.params) : DASH);
    setText(freshness, v2
      ? t(hasFreshBoardTelemetry(boardStatus) ? 'board.fresh' : 'board.waiting_telemetry', { age: age(boardStatus.telemetry_age_ms) })
      : fresh?.show ? t(fresh.key, fresh.params) : DASH);
    setText(heartbeat, lease?.show ? t(lease.key, lease.params) : DASH);
    setHidden(heartbeatRow, v2);
    setHidden(deviceRow, !v2);
    setHidden(revisionRow, !v2);
    setHidden(serviceBlock, v2 && !service.isActive());
    setText(device, boardStatus?.device_id || DASH);
    setText(revision, v2 && hasFreshBoardTelemetry(boardStatus) ? boardStatus.telemetry.config_revision : DASH);
    const message = v2 ? boardStatus.diagnostic || boardStatus.error : lastModel?.link.error;
    setText(error, message || '');
    setTone(error, 'warn');
    setHidden(error, !message);
  }

  return {
    el,
    update(model) {
      lastModel = model;
      render();
      service.update(model);
    },
    updateBoard(board) {
      boardStatus = board;
      render();
      service.setV2(board?.generation === 'v2');
    },
    enterService: () => service.enter(),
    restoreOverride: () => service.restoreOverride(),
    exitService: () => service.exit(),
    isServiceMode: () => service.isActive(),
    destroy: () => service.destroy(),
  };
}

function fact(label, value) {
  return h('div', {}, [h('dt', { text: label }), value]);
}
