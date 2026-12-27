/**
 * Run-view model. The view receives finished text/keys and does no judgement:
 * every rule that can change a status lives in this module or in the smaller
 * selectors it calls.
 */
import { DASH, age, clock, clockSeconds, integer, shortSession } from './format.js';
import { connection, freshness, heartbeat, ownership } from './link.js';
import { buildSparkline } from './sparkline.js';
import { authority } from './authority.js';
import { feedforward, feedforwardTrend } from './feedforward.js';
import { flowDisplayLpm } from '../calibration.js';
import { telemetryCharts } from './metrics.js';
import { DEFAULT_RECORD_WINDOW_SECONDS, RECORD_WINDOW_OPTIONS } from '../prefs.js';
import { sourceDetail } from './sidecar.js';
import { conclusion, readback, readouts, rpmTelemetry, safety, switchEcho } from './telemetry.js';

function engineOf(snapshot, engineMode) {
  const reported = engineMode && typeof engineMode.engine === 'string' ? engineMode.engine : null;
  const fromTick = snapshot && typeof snapshot.engine === 'string' ? snapshot.engine : null;
  const code = reported || fromTick || 'unknown';
  const mock = Boolean((engineMode && engineMode.mock === true) || code === 'mock');
  return {
    code,
    mock,
    periodMs: engineMode && Number.isInteger(engineMode.tick_period_ms) ? engineMode.tick_period_ms : null,
    emitErrors: engineMode && Number.isInteger(engineMode.emit_errors) ? engineMode.emit_errors : null,
    selectedBy: engineMode && typeof engineMode.selected_by === 'string' ? engineMode.selected_by : null,
  };
}

function conclusionFor(snapshot, parts, browser) {
  if (snapshot) return conclusion(snapshot, parts);
  return {
    code: browser ? 'browser' : 'unknown',
    tone: 'unknown',
    badge: 'unknown',
  };
}

function conclusionSubKey(code, reported) {
  if (code === 'normal') return { key: 'run.sub.normal', params: { n: reported } };
  if (code === 'latched') return { key: 'run.sub.latched', params: undefined };
  if (code === 'degraded') return { key: 'run.sub.degraded', params: undefined };
  if (code === 'stale') return { key: 'run.sub.stale', params: undefined };
  if (code === 'waiting') return { key: 'run.sub.waiting', params: undefined };
  if (code === 'disconnected') return { key: 'run.sub.disconnected', params: undefined };
  if (code === 'linkStalled') return { key: 'run.sub.linkStalled', params: undefined };
  if (code === 'handover') return { key: 'run.sub.handover', params: undefined };
  if (code === 'authorityUnknown') return { key: 'run.sub.authorityUnknown', params: undefined };
  if (code === 'contradicted') return { key: 'run.sub.contradicted', params: undefined };
  if (code === 'browser') return { key: 'run.sub.browser', params: undefined };
  return { key: 'run.sub.unknown', params: undefined };
}

function ownerCell(owned) {
  if (!owned.token) {
    return {
      primaryKey: 'run.owner.none',
      primaryParams: undefined,
      secondaryKey: 'run.owner.noToken',
      secondaryParams: undefined,
      tone: 'unknown',
    };
  }
  const token = owned.token;
  const primaryKey =
    token.code === 'unknown'
      ? 'run.owner.unrecognized'
      : `run.owner.${token.code}`;
  const primaryParams = token.code === 'unknown' ? { name: token.name || '?' } : undefined;
  let secondaryKey = 'run.owner.tokenOnly';
  if (owned.agreement === 'matching') secondaryKey = 'run.owner.matching';
  else if (owned.agreement === 'contradicted') secondaryKey = 'run.owner.contradicted';
  const tone =
    owned.agreement === 'contradicted'
      ? 'danger'
      : token.code === 'fs'
        ? 'warn'
        : token.code === 'unknown'
          ? 'unknown'
          : 'neutral';
  return { primaryKey, primaryParams, secondaryKey, secondaryParams: undefined, tone };
}

export function buildRunModel(snapshot, options = {}) {
  const meta = options.meta || {};
  const engineMode = options.engineMode || null;
  const environment = options.environment || {};
  // The store appends to its ring in place. Capture this tick's membership so
  // navigating later can materialize a chart consistent with its snapshot.
  const history = Array.isArray(options.history) ? options.history.slice() : [];
  const engine = engineOf(snapshot, engineMode);
  const link = connection(snapshot);
  const fresh = freshness(snapshot);
  const hb = heartbeat(snapshot);
  const secure = safety(snapshot);
  const owned = ownership(snapshot);
  const auth = authority(snapshot);
  const sourceStrip = sourceDetail(snapshot);
  const feed = feedforward(snapshot);
  // The record window is a display preference (P1-B). Every chart on the data
  // page receives the same window; an unknown value falls back to 60 s.
  const windowSeconds = RECORD_WINDOW_OPTIONS.includes(options.recordWindowSeconds)
    ? options.recordWindowSeconds
    : DEFAULT_RECORD_WINDOW_SECONDS;
  const windowMs = windowSeconds * 1000;
  let windowHistory;
  let trend;
  let charts;
  function chartWindow() {
    if (windowHistory) return windowHistory;
    const ordered = options.historyTimeOrdered ? history : history
      .filter((tick) => Number.isFinite(tick?.produced_at_ms))
      .sort((a, b) => a.produced_at_ms - b.produced_at_ms);
    const start = (ordered.at(-1)?.produced_at_ms ?? 0) - windowMs;
    let low = 0;
    let high = ordered.length;
    while (low < high) {
      const middle = Math.floor((low + high) / 2);
      if (ordered[middle].produced_at_ms < start) low = middle + 1;
      else high = middle;
    }
    windowHistory = ordered.slice(low);
    return windowHistory;
  }
  const recon = readback(snapshot);
  const calibration = options.calibration || null;
  const values = readouts(snapshot, { calibration }).map((readout) => {
    let sparkline;
    return {
      ...readout,
      get sparkline() {
        return sparkline ??= buildSparkline(history, readout.key, 120, 28, readout.calibration
          ? { transform: (value) => flowDisplayLpm(value, readout.calibration.k) }
          : undefined);
      },
    };
  });
  const verdict = { code: 'unknown', hasProducer: false };
  const browser = environment.tauri === false;
  const state = conclusionFor(snapshot, { link, freshness: fresh, safety: secure, ownership: owned }, browser);
  const sub = conclusionSubKey(state.code, recon.reported);

  const ageText = age(fresh.age_ms);
  const trustCell =
    fresh.code === 'fresh'
      ? {
          primaryKey: 'run.trust.fresh',
          primaryParams: { age: ageText },
          secondaryKey: snapshot ? 'run.trust.detail' : 'run.trust.detailNone',
          secondaryParams: snapshot ? { seq: integer(snapshot.seq) } : undefined,
          tone: 'ok',
        }
      : fresh.code === 'stale'
        ? {
            primaryKey: 'run.trust.stale',
            primaryParams: { age: ageText },
            secondaryKey: 'run.trust.detail',
            secondaryParams: { seq: integer(snapshot && snapshot.seq) },
            tone: 'warn',
          }
        : {
            primaryKey: 'run.trust.none',
            primaryParams: undefined,
            secondaryKey: 'run.trust.detailNone',
            secondaryParams: undefined,
            tone: 'unknown',
          };

  const safetyCell = {
    primaryKey:
      secure.code === 'latched'
        ? 'run.safety.latched'
        : secure.code === 'unknown'
          ? 'run.safety.unknown'
          : 'run.safety.clear',
    secondaryKey: secure.code === 'unknown' ? 'run.safety.detailNone' : 'run.safety.detail',
    secondaryParams:
      secure.code === 'unknown' ? undefined : { current: integer(secure.currentMa) },
    tone: secure.tone,
  };

  const mock = engine.mock;
  const hz = engine.periodMs ? Math.round(1000 / engine.periodMs) : snapshot ? 20 : null;
  const sessionText = snapshot ? shortSession(snapshot.session_id) : null;
  const producedText = snapshot ? clock(snapshot.produced_at_ms) : null;

  const connectionChip = {
    show: Boolean(snapshot),
    key:
      link.open && link.port
        ? 'chip.link.connected'
        : 'chip.link.disconnected',
    params: link.open && link.port ? { port: link.port } : undefined,
    tone: link.tone === 'ok' ? 'ok' : link.tone,
  };

  let freshnessChip;
  if (fresh.code === 'fresh') {
    freshnessChip = { show: true, key: 'chip.fresh', params: { age: ageText }, tone: 'ok' };
  } else if (fresh.code === 'stale') {
    freshnessChip = { show: true, key: 'chip.stale', params: { age: ageText }, tone: 'warn' };
  } else if (fresh.code === 'waiting') {
    freshnessChip = { show: true, key: 'chip.waiting', params: undefined, tone: 'unknown' };
  } else {
    freshnessChip = { show: false, key: 'chip.waiting', params: undefined, tone: 'unknown' };
  }

  const heartbeatChip = {
    show: Boolean(snapshot),
    key: hb.running
      ? 'chip.hb.running'
      : hb.reason === 'link_closed'
        ? 'chip.hb.paused.link_closed'
        : hb.reason === 'auto_aborted'
          ? 'chip.hb.paused.auto_aborted'
          : 'chip.hb.paused',
    params: hb.running
      ? { age: age(hb.age_ms), expected: integer(hb.expected_ms) }
      : undefined,
    tone: hb.tone,
    reason: hb.reason,
    reasonKnown: hb.reasonKnown,
  };

  return {
    hasSnapshot: Boolean(snapshot),
    browser,
    mock,
    engine,
    // M4-S8: read-only log/export status from the existing `engine_mode` reply. Not a tick key.
    logging:
      engineMode && engineMode.logging && typeof engineMode.logging === 'object'
        ? engineMode.logging
        : null,
    hz,
    updatedText: producedText ? { key: 'topbar.updated', params: { time: producedText } } : { key: 'topbar.updatedNone' },
    updatedAt: producedText,
    link,
    // The raw 24-key telemetry object, for views that must judge a start gate (the host-auto
    // card's switch/owner readback). Not a new tick key: this is the payload's own object.
    telemetry: snapshot && snapshot.telemetry ? snapshot.telemetry : null,
    freshness: fresh,
    heartbeat: hb,
    safety: secure,
    ownership: owned,
    authority: auth,
    sidecar: sourceStrip,
    // No host-auto tick key: the frozen payload keeps sixteen keys. Auto state reaches the
    // settings page only from the `set_host_auto` reply (see calibration.js).
    // M3-S4 data view. `sidecar` keeps the run-page strip shape; `data.source`
    // adds the handshake triple and the "no source object" label, `feedforward`
    // is the payload's seven-key projection and `trend` is the 60 s ring view.
    feedforward: feed,
    data: {
      source: sourceStrip,
      windowSeconds,
      get trend() {
        return trend ??= feedforwardTrend(chartWindow(), { windowMs, timeOrdered: true });
      },
      get charts() {
        return charts ??= telemetryCharts(chartWindow(), { windowMs, calibration, timeOrdered: true });
      },
    },
    readback: recon,
    readouts: values,
    // The three tachometer words and the board's switch echo. Both are
    // projections of existing telemetry/command fields, never new tick keys.
    rpm: rpmTelemetry(snapshot),
    switches: switchEcho(snapshot),
    verdict,
    conclusion: {
      ...state,
      titleKey: `run.title.${state.code}`,
      subKey: sub.key,
      subParams: sub.params,
    },
    cells: {
      ownership: ownerCell(owned),
      trust: trustCell,
      safety: safetyCell,
    },
    chips: {
      engine: {
        key: mock ? 'chip.engine.mock' : engine.code === 'serial' ? 'chip.engine.serial' : 'chip.engine.unknown',
        tone: mock ? 'mock' : engine.code === 'serial' ? 'info' : 'unknown',
      },
      connection: connectionChip,
      freshness: freshnessChip,
      heartbeat: heartbeatChip,
      gap: meta.gap && meta.gap > 0 ? { show: true, key: 'chip.gap', params: { n: meta.gap }, tone: 'warn' } : { show: false },
    },
    session: {
      has: Boolean(snapshot),
      idText: sessionText || DASH,
      startText: snapshot ? clockSeconds(snapshot.session_id) : DASH,
      startedKey: 'nav.session.id',
      startedParams: { id: sessionText || DASH, time: snapshot ? clockSeconds(snapshot.session_id) : DASH },
    },
    footer: {
      left: snapshot
        ? {
            key: 'run.footer.left',
            params: {
              time: producedText,
              session: sessionText,
              seq: integer(snapshot.seq),
              hz: hz === null ? DASH : hz,
            },
          }
        : hz === null
          ? { key: 'run.footer.leftNoRate', params: undefined }
          : { key: 'run.footer.leftNone', params: { hz } },
      gap: meta.gap && meta.gap > 0 ? { key: 'run.footer.gap', params: { n: meta.gap } } : null,
    },
    meta: {
      receivedTicks: Number.isInteger(meta.receivedTicks) ? meta.receivedTicks : 0,
      gap: Number.isInteger(meta.gap) ? meta.gap : 0,
      invalid: Number.isInteger(meta.invalid) ? meta.invalid : 0,
      outOfOrder: Number.isInteger(meta.outOfOrder) ? meta.outOfOrder : 0,
      schemaVersion: snapshot ? snapshot.schema_version : null,
    },
  };
}
