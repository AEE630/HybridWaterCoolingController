/**
 * TEST-ONLY command/telemetry adapter for the browser preview.
 *
 * It is a small simulated board: connect / disconnect / apply / set_authority /
 * clear_latch / set_feedforward / get_wire plus the three service-mode byte ops
 * and a switchable sidecar reading. It exists so the real control view can be
 * exercised end-to-end in a browser.
 *
 * This file lives in `tools/ui-preview/`, which is outside the Tauri
 * `frontendDist`; it is never bundled, shipped or loaded by the product.
 * It is NOT a second engine and proves nothing about the board.
 */
import {
  DEFAULT_AUTO_PARAMS,
  DEFAULT_SENSORS,
  validateCalibration,
} from '../../crates/bypass-gui/frontend/calibration.js';
import { frameHex, makeFeedforward, makeSource, makeTick, SESSION_ID } from './fixture.js';

export const PREVIEW_PORTS = Object.freeze(['COM6', 'COM7', 'COM8']);

export const PREVIEW_SIDECAR_MODES = Object.freeze([
  'live',
  'stale',
  'transport',
  'never_tried',
  'driver_missing',
  'not_permitted',
]);

const ARMED_AND_RELEASED_REFUSAL =
  'armed 与 released 同时为真是一个自相矛盾的登记：既声明"本机直控已武装"（armed=true），' +
  '又声明"本机已交还控制权"（released=true）。没有任何一对值能同时为真，所以这一对没有被存储；' +
  '要交还，请先把 armed 置为 false，再置 released=true。';

const CLEAR_LATCH_MISSING =
  '缺少参数 pump_a：不接受把缺失当成 0；clear_latch 需要当前命令帧（cmd），三路占空比与整个 ' +
  'switches 字节都必须是 0。';

const CLEAR_LATCH_DIRTY =
  '清除过流锁存要求三个占空比全为 0，且整个 switches 字节 == 0x00；本帧不是该形状，未写出。';

const NOT_ARMED =
  '本机尚未授权（authority.armed=false）：这个引擎不往链路上写任何字节——一条没人按下的开关不是许可。先 set_authority&armed=true 再下发。';

const RELEASED =
  '本机已把控制权交还（authority.released）：在重新授权之前，这个引擎不往链路上写任何字节。要重新接手，请先置 armed、清 released。';

const SELF_TEST_REFUSAL =
  'apply 不接受 self_test=true：bit3（0x08）是一次性过流自检注入，本构建的 self_test 只做只读诊断、不写任何帧；普通 apply 只写泵/风扇帧。';

function xorHex(bytes) {
  return bytes
    .concat([bytes.slice(0, 7).reduce((acc, byte) => acc ^ byte, 0)])
    .map((byte) => byte.toString(16).padStart(2, '0'))
    .join(' ');
}

function switchWord(switches) {
  return `0x${switches.toString(16).toUpperCase().padStart(2, '0')}`;
}

function isDuty(value) {
  return Number.isInteger(value) && value >= 0 && value <= 255;
}

export function createPreviewCommands(options = {}) {
  const boardFixture = options.boardFixture;
  const onConnection = options.onConnection;
  const onSidecarStarted = options.onSidecarStarted;
  const now = typeof options.now === 'function' ? options.now : () => Date.now();
  const ports = Array.isArray(options.ports) && options.ports.length > 0 ? [...options.ports] : [...PREVIEW_PORTS];

  const session = {
    connected: options.connected !== false,
    port: options.port || 'COM6',
    baud: 115200,
    lastSeq: null,
    authority: { armed: false, released: false, changeAt: null },
    manualOverride: false,
    hostFallback: { pump_a: 20, pump_b: 20, fan: 10 },
    feedforward: { active: false, max_power_w: null },
    command: null,
    applied: { pump_a: 30, pump_b: 30, fan: 20 },
    switches: 0x07,
    latched: false,
    owner: 1,
    sidecarMode: PREVIEW_SIDECAR_MODES.includes(options.sidecar) ? options.sidecar : 'live',
    sampledAt: now(),
    // Preview-only mirror of the Rust store's shape. The real store is auto-params.json; this
    // object exists so the settings page can be exercised without a backend.
    calibration: {
      revision: 0,
      valid: true,
      notice: null,
      params: { ...DEFAULT_AUTO_PARAMS },
      sensors: { ...DEFAULT_SENSORS },
    },
    // Preview-only mirror of the serial engine's HostAuto state. The real loop lives in
    // `crates/bypass-gui/src/host_auto.rs`; this object exists so the control card can be
    // exercised end-to-end in a browser. It is not a second auto algorithm and writes no bytes.
    hostAuto: {
      active: false,
      phase: 'off',
      reason: null,
      pump_pct: 30,
      fan_pct: 20,
      fan_integral: 0,
      pump_integral: 30,
      frame_index: null,
      heartbeat_suspended: false,
    },
    autoError: null,
    // Preview-only mirror of the S7 run manager (`engine_mode.service`). The real
    // workers live in Rust; this keeps the browser preview's panel renderable.
    serviceRuns: { nextId: 1, running: [], recent: [] },
  };
  boardFixture?.setConnected(session.connected);

  let sessionCounter = SESSION_ID;
  let tickSeq = 0;
  let txSeq = 100;

  function nextCtrlSeq() {
    txSeq = (txSeq + 1) & 0xff;
    return txSeq;
  }

  function finishServiceRun(run, state, detail, ok) {
    const running = session.serviceRuns.running;
    const index = running.findIndex((entry) => entry.id === run.id);
    if (index === -1) return;
    running.splice(index, 1);
    session.serviceRuns.recent.unshift({
      id: run.id,
      kind: run.kind,
      state,
      started_at_ms: run.started_at_ms,
      finished_at_ms: now(),
      phase: state === 'completed' ? 'done' : run.phase,
      progress: state === 'completed' ? 100 : run.progress,
      frames: run.frames,
      writes_emitted: run.writes_emitted,
      ok,
      detail,
    });
    session.serviceRuns.recent = session.serviceRuns.recent.slice(0, 8);
  }

  function serviceRunsDto() {
    return {
      running: session.serviceRuns.running.map((run) => ({ ...run })),
      recent: session.serviceRuns.recent.map((run) => ({ ...run })),
    };
  }

  function startServiceRun(kind) {
    if (session.serviceRuns.running.length > 0) {
      return { accepted: false, reason: 'run-in-progress', run_id: null };
    }
    if (!session.connected) return { accepted: false, reason: 'link-not-open', run_id: null };
    if (!session.authority.armed) return { accepted: false, reason: 'not-armed', run_id: null };
    if (session.authority.released) return { accepted: false, reason: 'released', run_id: null };
    if (session.latched) return { accepted: false, reason: 'latch-set', run_id: null };
    if (session.hostAuto.active) return { accepted: false, reason: 'auto-active', run_id: null };
    if (session.owner > 1) return { accepted: false, reason: 'owner-fallback', run_id: null };
    const id = session.serviceRuns.nextId;
    session.serviceRuns.nextId += 1;
    const run = {
      id,
      kind,
      started_at_ms: now(),
      cancel_requested: false,
      phase: kind === 'run_bench' ? 'ramp_up' : 'baseline',
      progress: 1,
      frames: 0,
      writes_emitted: 0,
    };
    session.serviceRuns.running.push(run);
    // A preview run lasts a fraction of the real one; it still has a terminal
    // state and the same word set.
    setTimeout(() => {
      if (kind === 'run_bench') {
        run.phase = 'soak';
        run.progress = 60;
        run.frames = 600;
        run.writes_emitted = 600;
        setTimeout(() => {
          run.phase = 'done';
          run.progress = 100;
          run.frames = 1000;
          run.writes_emitted = 1000;
          finishServiceRun(run, 'completed', '预览：脚本基准完成，写出 1000 帧。', true);
        }, 250);
      } else {
        finishServiceRun(run, 'completed', '预览：只读验证完成；写出 0 帧。', true);
      }
    }, 250);
    return { accepted: true, reason: 'accepted', run_id: id };
  }

  function ctrlHex(seq, cmd) {
    return xorHex([0x5a, 0xa5, cmd.pump_a, cmd.pump_b, cmd.fan, cmd.switches, seq]);
  }

  function telemetryOverrides() {
    return {
      owner: session.owner,
      oc_latched: session.latched,
      // The board echo is the last command byte the simulated board latched, so
      // the preview can show an echo that differs from this page's intent.
      sw_pump_a: (session.switches & 0x01) !== 0,
      sw_pump_b: (session.switches & 0x02) !== 0,
      sw_fan: (session.switches & 0x04) !== 0,
      applied_pump_a_duty: session.applied.pump_a,
      applied_pump_b_duty: session.applied.pump_b,
      applied_fan_duty: session.applied.fan,
    };
  }

  function activeCommand() {
    return session.command
      ? {
          pump_a: session.command.pump_a,
          pump_b: session.command.pump_b,
          fan: session.command.fan,
          switches: session.command.switches,
          seq: session.command.seq,
          self_test: false,
        }
      : null;
  }

  function heartbeat() {
    const running =
      Boolean(session.command) &&
      session.connected &&
      session.authority.armed &&
      !session.authority.released &&
      !session.hostAuto.heartbeat_suspended;
    // Same ladder as the backend (`link_closed` > `no_command_yet` >
    // `handed_over` > `not_armed` > `auto_aborted`): a fresh link that never
    // wrote a command is "no_command_yet" even while the desk is unregistered.
    let reason = null;
    if (!session.connected) reason = 'link_closed';
    else if (!session.command) reason = 'no_command_yet';
    else if (session.authority.released) reason = 'handed_over';
    else if (!session.authority.armed) reason = 'not_armed';
    else if (session.hostAuto.heartbeat_suspended) reason = 'auto_aborted';
    return {
      expected_ms: 500,
      sent: session.command ? (txSeq % 1000) + 1 : 0,
      age_ms: running ? 120 : null,
      running,
      reason,
    };
  }

  function sourceDto() {
    const mode = session.sidecarMode;
    const triple = {
      proto_generation: '1',
      lib_version: '0.0.0-preview',
      driver_version: '0.0.0-preview',
    };
    if (mode === 'stale') {
      return makeSource({ ...triple, status: 'live', age_ms: 4000, detail: null, power_w: 42 });
    }
    if (mode === 'transport') {
      return makeSource({
        proto_generation: null,
        lib_version: null,
        driver_version: null,
        status: 'transport',
        age_ms: null,
        detail: 'connect_timed_out',
        power_w: null,
      });
    }
    if (mode === 'never_tried') {
      // Never asked this session: no handshake, no age, no sample.
      return makeSource({
        proto_generation: null,
        lib_version: null,
        driver_version: null,
        status: 'never_tried',
        age_ms: null,
        detail: null,
        power_w: null,
      });
    }
    if (mode === 'driver_missing' || mode === 'not_permitted') {
      return makeSource({ ...triple, status: mode, age_ms: null, detail: null, power_w: null });
    }
    // live: a 450 ms pump round; the sample refreshes, so the age cycles under 450 ms.
    if (now() - session.sampledAt >= 450) {
      session.sampledAt = now();
    }
    return makeSource({
      ...triple,
      status: 'live',
      age_ms: Math.max(0, now() - session.sampledAt),
      detail: null,
      power_w: 42,
    });
  }

  /**
   * A preview-only ladder stand-in. The adapter already simulates a board and a
   * sidecar; it must not make the data view itself do math. Non-live and stale
   * inputs project nulls exactly like the gated producer. The filter is not
   * simulated here; its fixture value only exists for the demo chart.
   */
  function feedforwardDto(source) {
    const max = session.feedforward.max_power_w;
    const fresh = source.status === 'live' && Number.isFinite(source.age_ms) && source.age_ms <= 2500;
    const power = fresh && typeof source.power_w === 'number' ? source.power_w : null;
    if (power === null) {
      return makeFeedforward({
        active: session.feedforward.active,
        total_power_w: null,
        filtered_power_w: null,
        normalized: null,
        ff_pump: null,
        ff_fan: null,
        max_power_w: max,
      });
    }
    const normalized = max !== null && max > 0 ? Math.min(Math.max(power / max, 0), 1) : null;
    return makeFeedforward({
      active: session.feedforward.active,
      total_power_w: power,
      filtered_power_w: 41.2,
      normalized,
      ff_pump: normalized === null ? null : Math.min(normalized * 0.15, 0.5),
      ff_fan: normalized === null ? null : Math.min(normalized * 0.4, 0.5),
      max_power_w: max,
    });
  }

  function authorityDto() {
    const { armed, released, changeAt } = session.authority;
    return {
      armed,
      released,
      intent: released ? 'handed_over' : 'host_direct',
      last_change_age_ms: changeAt === null ? null : Math.max(0, now() - changeAt),
      effect_verdict: 'unknown',
    };
  }

  /** The flat `set_host_auto` reply (auto state + the preview's calibration snapshot). */
  function hostAutoDto() {
    return {
      active: session.hostAuto.active,
      phase: session.hostAuto.phase,
      reason: session.hostAuto.reason,
      pump_pct: session.hostAuto.pump_pct,
      fan_pct: session.hostAuto.fan_pct,
      applied_pump_a: session.applied.pump_a,
      applied_pump_b: session.applied.pump_b,
      applied_fan: session.applied.fan,
      fan_integral: session.hostAuto.fan_integral,
      pump_integral: session.hostAuto.pump_integral,
      frame_index: session.hostAuto.frame_index,
      heartbeat_suspended: session.hostAuto.heartbeat_suspended,
      ...session.calibration,
    };
  }

  function writeFallbackFrame() {
    if (!session.latched) {
      session.applied = { ...session.hostFallback };
      session.switches = 0x07;
      session.owner = 1;
    }
    session.command = {
      ...session.hostFallback,
      switches: 0x07,
      seq: nextCtrlSeq(),
      self_test: false,
    };
    session.lastSeq = session.command.seq;
    session.hostAuto.frame_index = tickSeq + 1;
  }

  /**
   * Stop the preview's auto run. `fallback` mirrors the engine's operator stop: one
   * configured host fallback frame with mask 0x07, then silence. Manual apply/clear-latch/disarm/disconnect pass
   * `fallback: false` and clear the hold because another write (or no write) follows.
   */
  function haltHostAuto(reason, { fallback = false, sentence = null } = {}) {
    const wasRunning = session.hostAuto.active;
    session.hostAuto.active = false;
    session.hostAuto.phase = 'off';
    session.hostAuto.reason = wasRunning ? reason : session.hostAuto.reason;
    if (wasRunning && fallback) {
      writeFallbackFrame();
      session.hostAuto.heartbeat_suspended = true;
      session.autoError = sentence;
    } else {
      session.hostAuto.heartbeat_suspended = false;
      if (reason !== 'disconnect' && reason !== 'session_boundary') session.autoError = null;
    }
    // The engine resets the controller on every stop and reports the applied triple as its
    // last target; the reply must not keep showing the pre-stop 45/60 as if it went out.
    session.hostAuto.pump_pct = session.applied.pump_a;
    session.hostAuto.fan_pct = session.applied.fan;
    session.hostAuto.fan_integral = 0;
    session.hostAuto.pump_integral = 30;
    return wasRunning;
  }

  function wireUnits() {
    const units = [
      { n: 1, t: 50, dir: 'rx', tag: 'telem', len: 24, hex: frameHex() },
    ];
    if (session.command) {
      units.push({
        n: 2,
        t: 100,
        dir: 'tx',
        tag: 'ctrl',
        len: 8,
        hex: ctrlHex(session.command.seq, session.command),
      });
    }
    return units;
  }

  function buildTick(overrides = {}) {
    tickSeq += 1;
    const source = sourceDto();
    const command = activeCommand();
    const limit = session.latched ? 'overcurrent' : session.owner === 2 ? 'fallback' : null;
    const legacyReadback = session.connected && command ? {
      channels: ['pump_a', 'pump_b', 'fan'].map((key) => ({
        relation: limit ? 'limited' : command[key] === session.applied[key] ? 'equal' : 'diff',
        pending: false,
      })),
      limit, write_age_ms: null,
    } : null;
    return makeTick({
      seq: Number.isInteger(overrides.seq) ? overrides.seq : tickSeq,
      sessionId: Number.isInteger(overrides.sessionId) ? overrides.sessionId : sessionCounter,
      producedAt: Number.isFinite(overrides.producedAt) ? overrides.producedAt : now(),
      connected: session.connected,
      telemetry: telemetryOverrides(),
      command,
      legacyReadback: overrides.legacyReadback ?? legacyReadback,
      link: {
        open: session.connected,
        port: session.connected ? session.port : '',
        baud: session.baud,
        error: session.autoError,
      },
      heartbeat: heartbeat(),
      source,
      authority: authorityDto(),
      feedforward: feedforwardDto(source),
    });
  }

  function resetAfterConnect() {
    session.manualOverride = false;
    session.command = null;
    session.lastSeq = null;
    session.applied = { pump_a: 30, pump_b: 30, fan: 20 };
    session.switches = 0x07;
    session.latched = false;
    session.owner = 1;
    session.hostAuto = {
      active: false,
      phase: 'off',
      reason: null,
      pump_pct: 30,
      fan_pct: 20,
      fan_integral: 0,
      pump_integral: 30,
      frame_index: null,
      heartbeat_suspended: false,
    };
    session.autoError = null;
    sessionCounter = now();
    tickSeq = 0;
  }

  async function invoke(name, args = {}) {
    const a = args || {};
    switch (name) {
      case 'start_sidecar':
        if (!['never_tried', 'transport'].includes(session.sidecarMode)) {
          return { ok: true, value: { status: 'already_running' } };
        }
        session.sidecarMode = 'live';
        session.sampledAt = now();
        onSidecarStarted?.();
        return { ok: true, value: { status: 'started' } };

      case 'board_status':
      case 'board_request':
      case 'calibration_status':
      case 'start_calibration':
      case 'stop_calibration':
      case 'save_calibration':
      case 'heat_preset':
        return boardFixture ? boardFixture.invoke(name, args) : { ok: false, error: `预览夹具不认识命令 ${name}` };

      case 'list_ports':
        return { ok: true, value: [...ports] };

      case 'connect': {
        const port = typeof a.port === 'string' ? a.port.trim() : '';
        if (port === '') return { ok: false, error: 'connect 需要非空 port' };
        const baud = Number.isInteger(a.baud) && a.baud > 0 ? a.baud : 115200;
        session.connected = true;
        session.port = port;
        session.baud = baud;
        resetAfterConnect();
        boardFixture?.setConnected(true);
        onConnection?.(true);
        return {
          ok: true,
          value: `connect 已返回成功（port=${port} baud=${baud}）。链路是否真的在收，只看上方 link 字段。`,
        };
      }

      case 'disconnect':
        session.manualOverride = false;
        haltHostAuto('disconnect');
        session.connected = false;
        boardFixture?.setConnected(false);
        session.command = null;
        session.lastSeq = null;
        session.autoError = null;
        sessionCounter = now();
        onConnection?.(false);
        return { ok: true, value: 'disconnect 完成：串口句柄已释放。' };

      case 'set_authority': {
        if (a.armed === true && a.released === true) {
          return { ok: false, error: ARMED_AND_RELEASED_REFUSAL };
        }
        const armed = a.armed === true;
        const released = a.released === true;
        if (armed !== session.authority.armed || released !== session.authority.released) {
          session.authority.changeAt = now();
        }
        session.authority.armed = armed;
        session.authority.released = released;
        if (released || !armed) {
          session.manualOverride = false;
          // The engine halts auto on a disarm/hand-back without writing a byte.
          haltHostAuto('disarm');
        }
        if (released) {
          // The board's own lease runs out; this is a display simulation only.
          session.owner = 2;
          session.applied = { pump_a: 20, pump_b: 20, fan: 10 };
          session.switches = 0x07;
        } else if (armed) {
          session.owner = 1;
        }
        return {
          ok: true,
          value: `本机信念已登记：armed=${armed} released=${released}（发帧门只看这一对）。归属到底换了没有，只看 telemetry.owner 与 state 行的 own，不要相信这条确认。`,
        };
      }

      case 'set_feedforward': {
        const active = a.active === true;
        const maxPowerW =
          a.maxPowerW === undefined || a.maxPowerW === null
            ? null
            : typeof a.maxPowerW === 'number'
              ? a.maxPowerW
              : null;
        session.feedforward = { active, max_power_w: maxPowerW };
        return {
          ok: true,
          value: `本机前馈参数已登记：active=${active}，${maxPowerW === null ? 'max_power_w 未设定' : `max_power_w=${maxPowerW}`}。这两个字段不进 CommandDto；五个分量由后端梯子投影到 feedforward 键与数据页。`,
        };
      }

      case 'apply': {
        const cmd = a.cmd;
        if (!cmd || typeof cmd !== 'object') {
          return { ok: false, error: 'apply 需要六键 cmd（pump_a / pump_b / fan / switches / seq / self_test）。' };
        }
        if (cmd.self_test === true) return { ok: false, error: SELF_TEST_REFUSAL };
        if (!session.connected) return { ok: false, error: 'link is not open' };
        if (!session.authority.armed) return { ok: false, error: NOT_ARMED };
        if (session.authority.released) return { ok: false, error: RELEASED };
        if (!isDuty(cmd.pump_a) || !isDuty(cmd.pump_b) || !isDuty(cmd.fan)) {
          return { ok: false, error: '占空比必须是 0–255 的整数；缺失或越界不会被当成 0。' };
        }
        if (!Number.isInteger(cmd.switches) || cmd.switches < 0 || cmd.switches > 255) {
          return { ok: false, error: 'switches 必须是 0–255 的整数。' };
        }
        if ((cmd.switches & 0x08) !== 0) {
          return { ok: false, error: 'switches 含 bit3（0x08）：本构建的 self_test 只做只读诊断，不发送该帧；普通 apply 不接受。' };
        }
        if ((cmd.switches & 0xf0) !== 0) {
          return { ok: false, error: `switches=${switchWord(cmd.switches)} 的 bit4..7 未定义。` };
        }
        if (!Number.isInteger(cmd.seq) || cmd.seq < 0 || cmd.seq > 255) {
          return { ok: false, error: 'seq 必须是 0–255 的整数。' };
        }
        // A manual apply (including an all-stop) is a takeover; the engine halts auto
        // under the session lock before the frame is judged/written, so the preview does too.
        haltHostAuto('manual_apply');
        session.hostAuto.heartbeat_suspended = false;
        session.autoError = null;
        // The real firmware clamps >100 for the actuators; the readback mirrors that.
        session.applied = {
          pump_a: Math.min(cmd.pump_a, 100),
          pump_b: Math.min(cmd.pump_b, 100),
          fan: Math.min(cmd.fan, 100),
        };
        session.switches = cmd.switches;
        session.owner = 1;
        session.lastSeq = cmd.seq;
        session.command = {
          pump_a: cmd.pump_a,
          pump_b: cmd.pump_b,
          fan: cmd.fan,
          switches: cmd.switches,
          seq: cmd.seq,
          self_test: false,
        };
        return {
          ok: true,
          value: `已下发（本机已把该帧写出串口，不代表板子已生效）：pump_a=${cmd.pump_a} pump_b=${cmd.pump_b} fan=${cmd.fan} switches=${switchWord(cmd.switches)} seq=${cmd.seq} · 执行器有没有真动，只看 rpm_* 与 current_ma，以及 state 的 pa/pb/fn。`,
        };
      }

      case 'clear_latch': {
        const cmd = a.cmd;
        if (!cmd || typeof cmd !== 'object') return { ok: false, error: CLEAR_LATCH_MISSING };
        if (cmd.pump_a !== 0 || cmd.pump_b !== 0 || cmd.fan !== 0 || cmd.switches !== 0) {
          return { ok: false, error: CLEAR_LATCH_DIRTY };
        }
        if (!session.connected) return { ok: false, error: 'link is not open' };
        if (!session.authority.armed) return { ok: false, error: NOT_ARMED };
        if (session.authority.released) return { ok: false, error: RELEASED };
        haltHostAuto('manual_apply');
        session.hostAuto.heartbeat_suspended = false;
        session.autoError = null;
        session.latched = false;
        session.applied = { pump_a: 0, pump_b: 0, fan: 0 };
        session.switches = 0;
        session.owner = 1;
        session.lastSeq = cmd.seq;
        session.command = {
          pump_a: 0,
          pump_b: 0,
          fan: 0,
          switches: 0,
          seq: cmd.seq,
          self_test: false,
        };
        return {
          ok: true,
          value: '已写出清锁存帧 0/0/0 + switches=0x00（整字节相等判定）。是否真的清掉，看 oc_latched 与 state.ocp 是否归零，不要相信这条确认。',
        };
      }

      case 'get_wire': {
        const limit = Number.isInteger(a.limit) && a.limit > 0 ? Math.min(a.limit, 4096) : 64;
        const units = wireUnits();
        return {
          ok: true,
          value: {
            capacity: 256,
            total: units.length,
            missed: 0,
            returned: Math.min(limit, units.length),
            limit,
            entries: units.slice(-limit),
          },
        };
      }

      case 'dissect': {
        const index = Number.isInteger(a.index) ? a.index : 0;
        const unit = wireUnits().find((u) => u.n === index);
        if (!unit) {
          return {
            ok: true,
            value: { error: `无法解剖字节单元 #${index}：预览夹具只有 #1（遥测）与 #2（本机 tx）。` },
          };
        }
        return {
          ok: true,
          value: {
            ok: true,
            op: 'dissect',
            n: unit.n,
            t: unit.t,
            dir: unit.dir,
            tag: unit.tag,
            len: unit.len,
            hex: unit.hex,
            fields: [],
            why: '预览夹具不解码字段（test-only）',
          },
        };
      }

      case 'replay': {
        const index = Number.isInteger(a.index) ? a.index : 0;
        const unit = wireUnits().find((u) => u.n === index);
        if (!session.connected) {
          return { ok: true, value: { error: `无法重放字节单元 #${index}：串口未连接，本机没有可写出的句柄` } };
        }
        if (!unit) {
          return { ok: true, value: { error: `无法重放字节单元 #${index}：它不在保留窗口内` } };
        }
        if (unit.dir !== 'tx') {
          return { ok: true, value: { error: '只能重放本机写出的帧；收到的字节不是本机指令' } };
        }
        const seq = nextCtrlSeq();
        return {
          ok: true,
          value: {
            ok: true,
            op: 'replay',
            n: unit.n,
            from_hex: unit.hex,
            sent_hex: ctrlHex(seq, session.command),
            seq_then: session.command.seq,
            seq_now: seq,
            detail: '预览夹具：没有串口写出（test-only）',
          },
        };
      }

      case 'inject_bad_ctrl': {
        if (!session.connected) {
          return { ok: true, value: { error: '注入未执行：串口未连接，本机没有可写出的句柄。先 connect。' } };
        }
        const bytes = [0x5a, 0xa5, 0, 0, 0, 0, 0];
        const correct = bytes.reduce((acc, byte) => acc ^ byte, 0);
        const sent = bytes
          .concat([correct ^ 0xff])
          .map((byte) => byte.toString(16).padStart(2, '0'))
          .join(' ');
        return {
          ok: true,
          value: {
            ok: true,
            op: 'inject_bad_ctrl',
            sent_hex: sent,
            seq: 0,
            xor_correct: correct,
            xor_sent: correct ^ 0xff,
            detail: '预览夹具：没有串口写出（test-only）',
          },
        };
      }

      case 'set_host_auto': {
        if (a.active == null && a.params == null && a.calibration == null) {
          return { ok: false, error: '请指定自动控制开关或要保存的标定。' };
        }
        if (a.active != null && typeof a.active !== 'boolean') {
          return { ok: false, error: 'active must be a boolean' };
        }
        if (a.params != null || a.calibration != null) {
          const checked = validateCalibration(a.params ?? session.calibration.params, a.calibration ?? session.calibration.sensors);
          if (!checked.ok) {
            const fields = [
              ...Object.keys(checked.errors.params).map((field) => `params.${field}`),
              ...Object.keys(checked.errors.sensors).map((field) => `sensors.${field}`),
            ];
            return { ok: false, error: `标定越界：${fields.join('、')}；整个请求未保存。` };
          }
          session.calibration = {
            revision: session.calibration.revision + 1,
            valid: true,
            notice: null,
            params: checked.values.params,
            sensors: checked.values.sensors,
          };
        }
        if (a.active == null) return { ok: true, value: hostAutoDto() };
        if (a.active === true) {
          if (session.hostAuto.active) return { ok: true, value: hostAutoDto() };
          if (!session.connected) {
            return { ok: false, error: 'host auto 启动被拒：link is not open。先 connect。' };
          }
          if (session.authority.released) {
            return { ok: false, error: 'host auto 启动被拒：authority.released=true。先重新接管。' };
          }
          if (!session.authority.armed) {
            return { ok: false, error: 'host auto 启动被拒：authority.armed=false。先接管。' };
          }
          if (!session.manualOverride && session.latched) {
            return { ok: false, error: 'host auto 启动被拒：板子报告过流锁存。先全停并 clear_latch。' };
          }
          if (!session.manualOverride && session.switches !== 0x07) {
            return { ok: false, error: 'host auto 启动被拒：三路开关回显不是 0x07。' };
          }
          if (!session.manualOverride && ![0, 1, 2].includes(session.owner)) {
            return { ok: false, error: `host auto 启动被拒：owner=${session.owner} 不是 0/1/2。` };
          }
          // A synthetic running snapshot: computed targets, one auto frame and the
          // board readback the preview model will report. No real loop exists here.
          session.hostAuto = {
            active: true,
            phase: 'running',
            reason: null,
            pump_pct: 45,
            fan_pct: 60,
            fan_integral: 12.3,
            pump_integral: 30,
            frame_index: tickSeq + 1,
            heartbeat_suspended: false,
          };
          session.autoError = null;
          if (!session.latched) {
            session.owner = 1;
            session.applied = { pump_a: 45, pump_b: 45, fan: 60 };
            session.switches = 0x07;
          }
          const seq = nextCtrlSeq();
          session.lastSeq = seq;
          session.command = {
            pump_a: 45,
            pump_b: 45,
            fan: 60,
            switches: 0x07,
            seq,
            self_test: false,
          };
          return { ok: true, value: hostAutoDto() };
        }
        if (session.hostAuto.active) {
          const { pump_a, pump_b, fan } = session.hostFallback;
          haltHostAuto('operator_stop', {
            fallback: true,
            sentence:
              `host auto 已停止（operator_stop）：本机写出上位机兜底 ${pump_a}/${pump_b}/${fan} + 0x07 并停止续租。`,
          });
        }
        return { ok: true, value: hostAutoDto() };
      }

      case 'set_manual_override': {
        if (a.active === true) {
          if (a.confirm !== true) return { ok: false, error: 'service-mode-required' };
          if (!session.connected) return { ok: false, error: 'link-not-open' };
          if (!session.authority.armed || session.authority.released) return { ok: false, error: 'not-armed' };
          if (session.serviceRuns.running.length) return { ok: false, error: 'run-in-progress' };
        }
        session.manualOverride = a.active === true;
        return { ok: true, value: session.manualOverride };
      }

      case 'set_host_fallback': {
        if (a.confirm !== true) return { ok: false, error: 'service-mode-required' };
        const { pump_a, pump_b, fan } = a.duties || {};
        if (![pump_a, pump_b, fan].every((duty) => Number.isInteger(duty) && duty >= 0 && duty <= 100)) {
          return { ok: false, error: 'duty-out-of-range' };
        }
        session.hostFallback = { pump_a, pump_b, fan };
        return { ok: true, value: { ...session.hostFallback } };
      }

      case 'run_bench': {
        if (a.confirm !== true) {
          return { ok: true, value: { accepted: false, reason: 'service-mode-required', run_id: null } };
        }
        const duty = a.duty && typeof a.duty === 'object' ? a.duty : null;
        const pa = duty ? Number(duty.pa) : NaN;
        const pb = duty ? Number(duty.pb) : NaN;
        const fan = duty ? Number(duty.fn_duty) : NaN;
        if (
          !Number.isInteger(pa) || !Number.isInteger(pb) || !Number.isInteger(fan) ||
          pa < 0 || pa > 100 || pb < 0 || pb > 100 || fan < 0 || fan > 100
        ) {
          return { ok: true, value: { accepted: false, reason: 'bench-duty-invalid', run_id: null } };
        }
        const duration = Number(a.duration_s);
        if (!Number.isInteger(duration) || duration < 1 || duration > 60) {
          return { ok: true, value: { accepted: false, reason: 'bench-duration-invalid', run_id: null } };
        }
        if (session.manualOverride) return { ok: true, value: { accepted: false, reason: 'manual-override-active', run_id: null } };
        return { ok: true, value: startServiceRun('run_bench') };
      }

      case 'run_verify': {
        if (a.confirm !== true) {
          return { ok: true, value: { accepted: false, reason: 'service-mode-required', run_id: null } };
        }
        return { ok: true, value: startServiceRun('run_verify') };
      }

      case 'stop_run': {
        const running = [...session.serviceRuns.running];
        for (const run of running) {
          finishServiceRun(run, 'cancelled', '预览：stop_run 取消；不发送全停。', null);
        }
        return {
          ok: true,
          value: { accepted: true, reason: running.length > 0 ? 'cancelled' : 'nothing_running' },
        };
      }

      case 'engine_mode':
        return {
          ok: true,
          value: {
            engine: 'mock',
            mock: true,
            selected_by: 'UI 预览夹具（浏览器）：test-only，合成数据，不是板卡证据',
            tick_period_ms: 50,
            emit_errors: 0,
            // Append-only, same shape as the Rust `CalibrationSnapshot`.
            calibration: { ...session.calibration },
            // Append-only, same shape as the Rust `ServiceStatusDto`.
            service: serviceRunsDto(),
            manual_override: session.manualOverride,
            host_auto_fallback: { ...session.hostFallback },
          },
        };

      default:
        return { ok: false, error: `预览夹具不认识命令 ${name}` };
    }
  }

  return {
    session,
    invoke,
    buildTick,
    setSidecarMode(mode) {
      if (!PREVIEW_SIDECAR_MODES.includes(mode)) return false;
      session.sidecarMode = mode;
      session.sampledAt = now();
      return true;
    },
    getSidecarMode: () => session.sidecarMode,
    // TEST-ONLY: pin the simulated board's latched switch byte (0x00–0x07), so a
    // screenshot can show an echo that differs from the checkboxes on this page.
    setBoardSwitches(raw) {
      const value = typeof raw === 'string' ? Number.parseInt(raw, 0) : Number(raw);
      if (!Number.isInteger(value) || value < 0 || value > 0x07) return false;
      session.switches = value;
      session.command = {
        pump_a: 0,
        pump_b: 0,
        fan: 0,
        switches: value,
        seq: nextCtrlSeq(),
        self_test: false,
      };
      return true;
    },
    setConnected(connected) {
      session.connected = connected === true;
      boardFixture?.setConnected(session.connected);
    },
    get connected() {
      return session.connected;
    },
  };
}
