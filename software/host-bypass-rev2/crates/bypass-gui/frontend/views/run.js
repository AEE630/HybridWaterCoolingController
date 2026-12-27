/**
 * Run view (direction A): L1 conclusion on top, L2 evidence cards below, L3
 * drawer entry in the rail/top bar. The view only places text produced by the
 * model; it never compares a duty, derives a verdict or invents a reading.
 */
import { t } from '../i18n/index.js';
import { createRpmDisplay } from '../rpm-display.js';
import { DASH, age, duty, fixed, integer } from '../selectors/format.js';
import { GUIDE_DESTINATIONS, operatorGuide } from '../selectors/workflow.js';
import {
  createBadge,
  createCard,
  createChip,
  createNotice,
  createTag,
  createTextButton,
  statusGlyph,
} from './components.js';
import { h, icon, setAttr, setHidden, setText, setTone, svgPath } from './dom.js';

function conclusionCell(id) {
  const dot = h('span', { class: 'cell-dot', attrs: { 'aria-hidden': 'true' } });
  const label = h('p', { class: 'cell-label' });
  const valueText = h('span', { class: 'cell-value-text' });
  const value = h('p', { class: 'cell-value' }, [dot, valueText]);
  const sub = h('p', { class: 'cell-sub' });
  const el = h('div', { class: 'l1-cell', data: { cell: id } }, [label, value, sub]);
  function update(cell) {
    setText(label, t(`run.cell.${id}`));
    setText(valueText, t(cell.primaryKey, cell.primaryParams));
    // The dot is the only toned part, so the word keeps full contrast.
    dot.dataset.tone = cell.tone || 'unknown';
    setText(sub, cell.secondaryKey ? t(cell.secondaryKey, cell.secondaryParams) : '');
    setHidden(sub, !cell.secondaryKey);
  }
  return { el, update };
}

function readoutTile(id) {
  const label = h('span', { class: 'tile-label' });
  const calBadge = h('span', { class: 'tile-cal' });
  setHidden(calBadge, true);
  const source = h('span', { class: 'tile-source' });
  const value = h('span', { class: 'tile-value' });
  const unit = h('span', { class: 'tile-unit' });
  const flag = h('span', { class: 'tile-flag' });
  const area = svgPath('', { class: 'spark-area' });
  const line = svgPath('', { class: 'spark-line' });
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  svg.setAttribute('class', 'sparkline');
  svg.setAttribute('viewBox', '0 0 120 28');
  svg.setAttribute('preserveAspectRatio', 'none');
  svg.setAttribute('aria-hidden', 'true');
  svg.setAttribute('focusable', 'false');
  svg.appendChild(area);
  svg.appendChild(line);
  const el = h('article', { class: 'tile', data: { readout: id } }, [
    h('div', { class: 'tile-head' }, [label, calBadge, source]),
    h('div', { class: 'tile-value-row' }, [value, unit, flag]),
    svg,
  ]);
  function update(readout) {
    setText(label, t(`readout.${readout.id}.label`));
    setText(source, t(`readout.${readout.id}.source`));
    setText(value, readout.valueText);
    setText(unit, readout.unit);
    // A calibrated flow tile says so next to its label; the tooltip carries the
    // constant and states that the drawer and JSONL still hold the raw value.
    if (readout.calibration) {
      setText(calBadge, t('readout.flow.calibratedBadge'));
      calBadge.title = t('readout.flow.calibratedTitle', {
        k: integer(readout.calibration.k),
        raw: fixed(readout.calibration.raw, 2),
        shown: readout.valueText,
      });
      setHidden(calBadge, false);
    } else {
      setText(calBadge, '');
      calBadge.title = '';
      setHidden(calBadge, true);
    }
    el.dataset.calibrated = readout.calibration ? 'true' : 'false';
    setTone(el, readout.tone);
    if (readout.flagCode) {
      setText(flag, t(`readout.flag.${readout.flagCode}`));
      flag.dataset.tone = readout.flagCode === 'stale' ? 'warn' : readout.flagCode === 'gated' ? 'warn' : 'unknown';
      setHidden(flag, false);
    } else {
      setText(flag, '');
      setHidden(flag, true);
    }
    const spark = readout.sparkline || { path: '' };
    if (spark.path) {
      area.setAttribute('d', spark.area || '');
      line.setAttribute('d', spark.path);
      setHidden(svg, false);
    } else {
      area.setAttribute('d', '');
      line.setAttribute('d', '');
      setHidden(svg, true);
    }
  }
  return { el, update };
}

export function createRunView({ onOpenEvidence, onJumpToReadback, onNavigate = () => {} }) {
  const rpmDisplay = createRpmDisplay();

  function observeRpm(model, seconds) {
    const rpm = model.rpm;
    const fresh = model.link.open && model.link.alive && rpm.present && !rpm.stale;
    return rpmDisplay.update({
      sessionId: fresh ? `${rpm.sessionId}:${model.link.port}` : null,
      sample: fresh ? rpm.frameIndex : null,
      sampledAtMs: fresh ? rpm.sampledAtMs : null,
      readings: fresh ? rpm.readings.map((reading) => reading.raw) : [],
    }, seconds);
  }
  let guide = 'connect';
  const guideTitle = h('p', { class: 'operator-guide-title' });
  const guideBody = h('p', { class: 'operator-guide-body' });
  const guideAction = h('button', {
    class: 'button button--primary',
    attrs: { type: 'button' },
    data: { action: 'guide' },
    on: { click: () => {
      const destination = GUIDE_DESTINATIONS[guide];
      onNavigate(destination.view, destination.section);
    } },
  });
  const guideStrip = h('section', { class: 'operator-guide', attrs: { 'aria-label': t('ux.guide.aria') } }, [
    h('span', { class: 'operator-guide-icon', attrs: { 'aria-hidden': 'true' } }, [icon('arrow')]),
    h('div', { class: 'operator-guide-copy' }, [guideTitle, guideBody]),
    h('div', { class: 'operator-guide-actions' }, [
      h('button', {
        class: 'button button--quiet',
        attrs: { type: 'button' },
        text: t('ux.guide.trends'),
        on: { click: () => onNavigate('data') },
      }),
      guideAction,
    ]),
  ]);
  // L1 ---------------------------------------------------------------------
  const glyph = statusGlyph('unknown');
  const synthetic = h('span', { class: 'synthetic-tag', text: t('run.synthetic') });
  const title = h('h1', { class: 'conclusion-title', attrs: { 'aria-live': 'polite' } });
  const badge = createBadge();
  const sub = h('p', { class: 'conclusion-sub' });
  const eyebrow = h('div', { class: 'conclusion-eyebrow' }, [
    h('span', { text: t('run.eyebrow') }),
    synthetic,
  ]);
  const main = h('div', { class: 'conclusion-main' }, [
    eyebrow,
    h('div', { class: 'conclusion-title-row' }, [title, badge.el]),
    sub,
  ]);
  const ownershipCell = conclusionCell('ownership');
  const trustCell = conclusionCell('trust');
  const safetyCell = conclusionCell('safety');
  const cells = h('div', { class: 'l1-cells' }, [ownershipCell.el, trustCell.el, safetyCell.el]);
  const conclusionEl = h('section', { class: 'conclusion', attrs: { 'aria-label': t('run.eyebrow') } }, [
    glyph.el,
    main,
    cells,
  ]);

  // L2 readouts ------------------------------------------------------------
  const readoutsCard = createCard(t('run.readouts.title'), { sub: t('run.readouts.window'), className: 'card--readouts' });
  const tileMap = new Map();
  const tiles = h('div', { class: 'tiles' });
  for (const id of ['waterIn', 'waterOut', 'deltaT', 'flow', 'current', 'ambient']) {
    const tile = readoutTile(id);
    tileMap.set(id, tile);
    tiles.appendChild(tile.el);
  }
  readoutsCard.body.appendChild(tiles);

  // Sidecar strip: the four fields of M2-CONTRACT §1.2.5, directly below the
  // key readings. Status and detail are the publisher's controlled words; a
  // missing number is an em dash and never a zero.
  const sidecarChip = createChip();
  const sidecarPower = h('span', { class: 'sidecar-value' });
  const sidecarPowerItem = h('span', { class: 'sidecar-item' }, [
    h('span', { class: 'sidecar-key', text: t('sidecar.powerKey') }),
    sidecarPower,
    h('span', { class: 'sidecar-unit', text: t('sidecar.powerUnit') }),
  ]);
  const sidecarAge = h('span', { class: 'sidecar-value' });
  const sidecarAgeItem = h('span', { class: 'sidecar-item' }, [
    h('span', { class: 'sidecar-key', text: t('sidecar.ageKey') }),
    sidecarAge,
  ]);
  const sidecarDetail = h('span', { class: 'sidecar-value sidecar-value--detail' });
  const sidecarDetailItem = h('span', { class: 'sidecar-item' }, [
    h('span', { class: 'sidecar-key', text: t('sidecar.detailKey') }),
    sidecarDetail,
  ]);
  const sidecarStale = h('span', {
    class: 'sidecar-flag',
    attrs: { title: t('sidecar.staleHint') },
    text: t('sidecar.stale'),
  });
  setHidden(sidecarStale, true);
  const sidecarStrip = h(
    'div',
    { class: 'sidecar-strip', data: { tone: 'unknown' }, attrs: { 'aria-label': t('sidecar.aria') } },
    [
      h('span', { class: 'sidecar-label', text: t('sidecar.label') }),
      sidecarChip.el,
      sidecarPowerItem,
      sidecarAgeItem,
      sidecarDetailItem,
      sidecarStale,
    ],
  );
  readoutsCard.body.appendChild(sidecarStrip);
  // The frame has no flow quality bit (05 §3.3.2), so the card states that a
  // post-pulse reading is an upper bound and that the evidence stays raw.
  readoutsCard.body.appendChild(h('details', { class: 'flow-details' }, [
    h('summary', { text: t('run.flow.detail') }),
    h('p', { class: 'card-foot flow-bound-note', text: t('readout.flow.boundNote') }),
  ]));

  // L2 readback ------------------------------------------------------------
  const readbackCard = createCard(t('run.readback.title'), {
    sub: t('run.readback.sub'),
    className: 'card--readback',
  });
  readbackCard.el.dataset.anchor = 'readback';
  const readbackChip = createChip();
  const pendingChip = h('span', { class: 'readback-pending', attrs: { 'aria-hidden': 'true' } });
  readbackChip.el.append(pendingChip);
  readbackCard.setBadge(readbackChip.el);
  const readbackRows = new Map();
  const tbody = h('tbody');
  for (const id of ['pumpA', 'pumpB', 'fan']) {
    const setpoint = h('td', { class: 'num', text: DASH });
    const written = h('td', { class: 'num', text: DASH });
    const appliedValue = h('span', { class: 'applied-value', text: DASH });
    const relation = h('span', { class: 'relation' });
    const pending = h('span', { class: 'readback-pending', attrs: { 'aria-hidden': 'true' } });
    const applied = h('td', { class: 'num applied' }, [appliedValue, relation, pending]);
    const row = h('tr', {}, [h('th', { scope: 'row', text: t(`run.readback.${id}`) }), setpoint, written, applied]);
    readbackRows.set(id, { row, setpoint, written, applied, appliedValue, relation, pending });
    tbody.appendChild(row);
  }
  const table = h('table', { class: 'readback-table' }, [
    h('thead', {}, [
      h('tr', {}, [
        h('th', { attrs: { scope: 'col' } }),
        h('th', { class: 'num', attrs: { scope: 'col' }, text: t('run.readback.setpoint') }),
        h('th', { class: 'num', attrs: { scope: 'col' }, text: t('run.readback.written') }),
        h('th', { class: 'num', attrs: { scope: 'col' }, text: t('run.readback.applied') }),
      ]),
    ]),
    tbody,
  ]);
  const readbackFoot = h('p', { class: 'card-foot', text: t('run.readback.footNone') });
  const basisButton = createTextButton(`${t('run.readback.basis')} ↗`, {
    className: 'link-button',
    onClick: onOpenEvidence,
  });
  readbackCard.body.append(table, h('div', { class: 'card-foot-row' }, [readbackFoot, basisButton]));

  // L2 ownership + verdict -------------------------------------------------
  const ownerCard = createCard(t('run.owner.title'), { sub: t('run.owner.sub'), className: 'card--owner' });
  const tokenName = h('span', { class: 'owner-name', text: DASH });
  const tokenMeaning = h('span', { class: 'owner-meaning', text: '' });
  const tokenAge = h('p', { class: 'owner-age', text: '' });
  const tokenBox = h('div', { class: 'owner-box' }, [
    h('p', { class: 'owner-label', text: t('run.owner.tokenTitle') }),
    h('p', { class: 'owner-value' }, [tokenName, tokenMeaning]),
    tokenAge,
  ]);
  const stateValue = h('p', { class: 'owner-missing', text: t('run.owner.stateMissing') });
  const stateAge = h('p', { class: 'owner-age', text: '' });
  const stateBox = h('div', { class: 'owner-box' }, [
    h('p', { class: 'owner-label', text: t('run.owner.stateTitle') }),
    stateValue,
    stateAge,
  ]);
  const verdictBasis = createTextButton(`${t('run.verdict.basis')} ↗`, {
    className: 'link-button',
    onClick: onOpenEvidence,
  });
  const verdictGlyph = h('span', { class: 'verdict-glyph', attrs: { 'aria-hidden': 'true' } }, [icon('unknown')]);
  const verdictTitle = h('p', {
    class: 'verdict-title',
    text: t('run.verdict.title', { value: t('authority.verdict.unknown') }),
  });
  const verdictSub = h('p', { class: 'verdict-sub', text: t('run.verdict.noAuthority') });
  const verdictStrip = h('div', { class: 'verdict-strip', data: { tone: 'unknown' } }, [
    verdictGlyph,
    h('div', { class: 'verdict-text' }, [verdictTitle, verdictSub]),
    verdictBasis,
  ]);
  const heartbeatLine = h('p', { class: 'heartbeat-line', text: t('run.owner.heartbeatNoData') });
  ownerCard.body.append(h('div', { class: 'owner-boxes' }, [tokenBox, stateBox]), verdictStrip, heartbeatLine);

  // L2 real-time RPM -------------------------------------------------------
  // The 24 B frame carries three tachometer words (bytes 8–13). This card
  // prints those integers only: a missing or non-numeric field is an em dash,
  // a measured zero is `0 RPM`, and no duty is ever turned into a speed.
  const rpmCard = createCard(t('run.rpm.title'), {
    sub: t('run.rpm.sub'),
    className: 'card--rpm',
  });
  rpmCard.setBadge(createTag(t('run.rpm.badge'), 'unknown'));
  const rpmTileMap = new Map();
  const rpmTiles = h('div', { class: 'tiles' });
  for (const id of ['rpmPumpA', 'rpmPumpB', 'rpmFan']) {
    const tile = readoutTile(id);
    rpmTileMap.set(id, tile);
    rpmTiles.appendChild(tile.el);
  }
  const rpmFoot = h('p', { class: 'card-foot' });
  rpmCard.body.append(rpmTiles, rpmFoot);

  // Data source strip ------------------------------------------------------
  const sourceNotice = createNotice({
    title: t('run.source.title', { status: t('sidecar.status.disconnected') }),
    body: t('run.source.detailNone'),
    tone: 'unknown',
    iconName: 'unknown',
  });
  sourceNotice.el.classList.add('source-notice');
  const sourceStrip = h('section', { class: 'source-strip', data: { tone: 'unknown' } }, [
    h('div', { class: 'source-main' }, [
      h('p', { class: 'source-eyebrow', text: t('run.source.eyebrow') }),
      sourceNotice.el,
      h('p', { class: 'source-next', text: t('run.source.next') }),
    ]),
    h('div', { class: 'source-side' }, [
      h('p', { class: 'source-feedforward', text: t('run.source.feedforward') }),
      createTextButton(`${t('run.source.help')} ↗`, { className: 'link-button', onClick: onOpenEvidence }),
    ]),
  ]);
  // Footer -----------------------------------------------------------------
  const footerLeft = h('span', { class: 'footer-left' });
  const footerGap = h('span', { class: 'footer-gap' });
  const footer = h('footer', { class: 'run-footer' }, [
    h('div', { class: 'footer-main' }, [footerLeft, footerGap]),
    h('span', { class: 'footer-right', text: t('run.footer.right') }),
  ]);

  // Assemble ---------------------------------------------------------------
  const grid = h('div', { class: 'run-grid' }, [
    readoutsCard.el,
    readbackCard.el,
    ownerCard.el,
    rpmCard.el,
    sourceStrip,
  ]);
  const el = h('section', { class: 'view view--run', data: { viewPanel: 'run' } }, [conclusionEl, guideStrip, grid, footer]);

  function update(model, { showFreshnessNumber = true, rpmSmoothingSeconds } = {}) {
    guide = operatorGuide(model);
    setText(guideTitle, t(`ux.guide.${guide}.title`));
    setText(guideBody, t(`ux.guide.${guide}.body`));
    setText(guideAction, t(`ux.guide.${guide}.action`));
    guideStrip.dataset.guide = guide;
    const disconnected = !model.link.open && !model.rpm.present && guide === 'connect';
    setHidden(grid, disconnected);
    setHidden(cells, disconnected);
    setHidden(footer, disconnected);
    if (disconnected) setText(guideBody, t('run.empty'));
    // L1
    setTone(conclusionEl, model.conclusion.tone);
    glyph.update(model.conclusion.tone);
    setText(title, t(model.conclusion.titleKey));
    badge.update({ text: t(`run.badge.${model.conclusion.badge}`), tone: model.conclusion.tone });
    setText(sub, t(model.conclusion.subKey, model.conclusion.subParams));
    setHidden(synthetic, !model.mock);
    ownershipCell.update(model.cells.ownership);
    const trust = model.cells.trust;
    const { code: freshness } = model.freshness;
    if (!showFreshnessNumber && (freshness === 'fresh' || freshness === 'stale')) {
      trustCell.update({ tone: trust.tone, primaryKey: freshness === 'fresh' ? 'run.status.normal' : 'readout.flag.stale' });
    } else {
      trustCell.update(trust);
    }
    safetyCell.update(model.cells.safety);

    // Readouts
    for (const readout of model.readouts) {
      const tile = tileMap.get(readout.id);
      if (tile) tile.update(readout);
    }

    // Sidecar strip (only the four contract fields; no handshake versions)
    const sc = model.sidecar;
    sidecarChip.update({
      text: t(sc.statusKey, sc.statusParams),
      tone: sc.tone,
    });
    setText(sidecarPower, sc.powerText);
    sidecarPowerItem.title = sc.powerHintKey ? t(sc.powerHintKey) : '';
    setText(sidecarAge, sc.ageText);
    setHidden(sidecarAgeItem, !showFreshnessNumber);
    setTone(sidecarStrip, sc.tone);
    sidecarStrip.dataset.stale = sc.stale ? 'true' : 'false';
    if (sc.detailKey) {
      setText(sidecarDetail, t(sc.detailKey, sc.detailParams));
      setHidden(sidecarDetailItem, false);
    } else {
      setText(sidecarDetail, '');
      setHidden(sidecarDetailItem, true);
    }
    setHidden(sidecarStale, !sc.stale);
    sidecarStrip.title = sc.stale ? t('sidecar.staleHint') : '';

    // Data-source strip: the sidecar is part of M2, so this states the live
    // status/power/age the publisher sent instead of a future M3 placeholder.
    const sourceStatus = t(sc.statusKey, sc.statusParams);
    const sourcePower = sc.powerText === DASH ? DASH : `${sc.powerText} W`;
    const sourceParams = {
      status: sourceStatus,
      power: sourcePower,
      ageDetail: showFreshnessNumber ? t('run.source.ageDetail', { age: sc.ageText }) : '',
    };
    let sourceBody;
    if (!sc.present) sourceBody = t('run.source.detailNone');
    else if (sc.stale) sourceBody = t('run.source.detailStale', sourceParams);
    else if (!showFreshnessNumber && sc.current && sc.power_w !== null) sourceBody = t('run.status.normal');
    else if (sc.status !== null && sc.status !== 'live' && sc.status !== 'transport') {
      sourceBody = t('run.source.detailNonLive', sourceParams);
    } else sourceBody = t('run.source.detail', sourceParams);
    sourceNotice.update({
      title: t('run.source.title', { status: sourceStatus }),
      body: sourceBody,
      tone: sc.tone,
    });
    setTone(sourceStrip, sc.tone);

    // Readback
    const recon = model.readback;
    const readbackFresh = model.link.open && model.link.alive && !model.link.stale;
    const unavailableText = t('run.readback.relation.unavailable');
    const compared = recon.comparison?.channels;
    const pending = readbackFresh && Boolean(compared?.some((channel) => channel.pending));
    const chipText = !readbackFresh ? unavailableText : recon.outOfDomain
      ? t('run.readback.chip.out')
      : recon.reported > 0
        ? t('run.readback.chip.reported', { n: recon.reported })
        : t('run.readback.chip.none');
    const chipTone = !readbackFresh ? 'unknown' : recon.outOfDomain
      ? 'danger'
      : recon.timed || compared
        ? compared?.every((channel) => channel.relation === 'equal') ? 'ok'
          : compared?.some((channel) => ['diff', 'limited'].includes(channel.relation)) ? 'warn' : 'unknown'
        : recon.summary === 'all_equal'
        ? 'ok'
        : recon.summary === 'diff'
          ? 'warn'
          : 'unknown';
    readbackChip.update({ text: chipText, tone: chipTone });
    pendingChip.dataset.pending = String(pending);
    setAttr(readbackChip.el, 'aria-busy', pending ? 'true' : null);
    for (const [index, row] of recon.rows.entries()) {
      const refs = readbackRows.get(row.id);
      if (!refs) continue;
      setText(refs.setpoint, row.setpoint === null ? DASH : duty(row.setpoint));
      setText(refs.written, row.written === null ? DASH : duty(row.written));
      setText(refs.appliedValue, row.applied === null ? DASH : duty(row.applied));
      const comparison = compared?.[index];
      const available = readbackFresh && row.relation !== 'unavailable';
      const relation = !available ? 'unavailable' : row.relation === 'out_of_domain' ? row.relation
        : comparison?.relation ?? (recon.timed || row.relation === 'unknown' ? 'unavailable' : row.relation);
      setText(refs.relation, relation === 'unknown' ? DASH : t(`run.readback.relation.${relation}`));
      refs.relation.dataset.tone = { out_of_domain: 'danger', equal: 'ok', diff: 'warn', limited: 'warn' }[relation] || 'unknown';
      const rowPending = available && comparison?.pending === true;
      refs.pending.dataset.pending = String(rowPending);
      setAttr(refs.row, 'aria-busy', rowPending ? 'true' : null);
      refs.row.dataset.relation = relation;
      refs.applied.dataset.relation = relation;
    }
    if (!readbackFresh) {
      setText(readbackFoot, model.link.stale ? t('readout.flag.stale') : '');
    } else if (recon.comparison?.limit) {
      setText(readbackFoot, t(`run.readback.limit.${recon.comparison.limit}`));
    } else if (showFreshnessNumber) {
      setText(readbackFoot, recon.reported > 0
        ? t('run.readback.foot', { seq: integer(recon.seq), age: age(recon.age_ms) })
        : t('run.readback.footNone'));
    } else if (!recon.timed && !compared) {
      const readbackStatus = {
        all_equal: 'run.status.normal',
        diff: 'run.readback.relation.diff',
        out_of_domain: 'run.readback.chip.out',
        no_command: 'run.readback.footNone',
      };
      setText(readbackFoot, t(readbackStatus[recon.summary] || 'run.readback.chip.none'));
    } else {
      setText(readbackFoot, '');
    }

    // Ownership + verdict
    const token = model.ownership.token;
    if (token) {
      setText(tokenName, token.name || DASH);
      setText(
        tokenMeaning,
        token.code === 'unknown'
          ? t('run.owner.unrecognized', { name: token.name || '?' })
          : t(`run.owner.${token.code}`),
      );
    } else {
      setText(tokenName, DASH);
      setText(tokenMeaning, t('run.owner.none'));
    }
    setText(tokenAge, showFreshnessNumber ? t('run.owner.tokenAge', { age: age(token?.age_ms) }) : t('readout.flag.stale'));
    setHidden(tokenAge, !showFreshnessNumber && !(token && model.link.stale));
    const stateLine = model.ownership.state;
    if (stateLine) {
      setText(stateValue, stateLine.owner || t('run.owner.none'));
      stateValue.classList.remove('owner-missing');
      stateValue.dataset.tone = stateLine.stale ? 'warn' : 'neutral';
    } else {
      setText(stateValue, t('run.owner.stateMissing'));
      stateValue.classList.add('owner-missing');
      delete stateValue.dataset.tone;
    }
    setText(stateAge, showFreshnessNumber ? t('run.owner.stateAge', { age: age(stateLine?.age_ms) }) : t('readout.flag.stale'));
    setHidden(stateAge, !showFreshnessNumber && !stateLine?.stale);
    const hb = model.heartbeat;
    if (hb.running) {
      setText(
        heartbeatLine,
        showFreshnessNumber ? t('run.owner.heartbeat', {
          sent: integer(hb.sent),
          age: age(hb.age_ms),
          expected: integer(hb.expected_ms),
        }) : t('chip.hb.running.label'),
      );
    } else if (hb.reason) {
      const reasonKey = hb.reasonKnown ? hb.reason : 'unknown';
      setText(
        heartbeatLine,
        t(showFreshnessNumber ? 'run.owner.heartbeatPaused' : 'run.owner.heartbeatPausedCompact', {
          reason: t(`heartbeat.reason.${reasonKey}`),
          expected: integer(hb.expected_ms),
        }),
      );
    } else {
      setText(heartbeatLine, t(showFreshnessNumber ? 'run.owner.heartbeatNoData' : 'run.owner.heartbeatNoDataCompact'));
    }

    // Verdict: the M2 producer is `authority.effect_verdict` (matching /
    // contradicted / unknown). The view only prints the backend word.
    const auth = model.authority || { present: false, tone: 'unknown' };
    setText(
      verdictTitle,
      t('run.verdict.title', { value: t(auth.verdictKey || 'authority.verdict.unknown') }),
    );
    if (auth.present) {
      setText(
        verdictSub,
        t(showFreshnessNumber ? 'run.verdict.sub' : 'run.verdict.intent', {
          intent: t(auth.intentKey || 'authority.intent.unknown'),
          age: auth.ageText || DASH,
        }),
      );
    } else {
      setText(verdictSub, t('run.verdict.noAuthority'));
    }
    setTone(verdictStrip, auth.tone || 'unknown');
    verdictGlyph.replaceChildren(
      icon(auth.tone === 'ok' ? 'check' : auth.tone === 'warn' || auth.tone === 'danger' ? 'alert' : 'unknown'),
    );

    // RPM: only the three measured tachometer words; the model already turned
    // anything that is not a non-negative integer into an em dash.
    const displayRpm = observeRpm(model, rpmSmoothingSeconds);
    for (const [index, reading] of model.rpm.readings.entries()) {
      const tile = rpmTileMap.get(reading.id);
      if (tile) tile.update({
        ...reading,
        valueText: displayRpm[index] === null ? DASH : integer(displayRpm[index]),
      });
    }
    if (!model.rpm.present) {
      setText(rpmFoot, t('run.rpm.footNone'));
    } else if (!showFreshnessNumber) {
      const key = model.rpm.stale ? 'run.rpm.footStaleCompact'
        : model.rpm.readings.some((reading) => reading.flagCode === 'missing') ? 'run.rpm.footMissing' : 'run.status.normal';
      setText(rpmFoot, t(key));
    } else {
      const frame = model.rpm.frameIndex === null ? DASH : integer(model.rpm.frameIndex);
      const frameAge = age(model.rpm.age_ms);
      setText(
        rpmFoot,
        model.rpm.stale
          ? t('run.rpm.footStale', { frame, age: frameAge })
          : t('run.rpm.foot', { frame, age: frameAge }),
      );
    }

    // Footer
    const left = model.footer.left;
    setText(footerLeft, t(left.key, left.params));
    setHidden(footerLeft, !showFreshnessNumber);
    if (model.footer.gap) {
      setText(footerGap, t(model.footer.gap.key, model.footer.gap.params));
      setHidden(footerGap, false);
    } else {
      setText(footerGap, '');
      setHidden(footerGap, true);
    }
  }

  return { el, update, observeRpm, readbackEl: readbackCard.el, jumpToReadback: onJumpToReadback };
}
