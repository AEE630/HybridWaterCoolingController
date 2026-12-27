// Browser-only fixture for the v2 status and request contracts.
const sample = (value, seq = 10, quality = 1) => ({ value, seq, quality, age_ms: 160 });
const emptyRom = '0000000000000000';
const rawProbeTemperatures = {
  '280102030405069E': 2860, '28020203040506C7': 3280,
  '28030203040506F0': 2450, '2804020304050675': 3620,
};
const hasDs18b20 = (variant) => ![5, 6].includes(variant);
const previewGpu = { id: 'PCI\\PREVIEW-GPU', name: 'Preview GPU' };
const emptyCollection = { collecting: false, ready: false, settling: false, waiting_for_slow_cooling: false,
  samples: 0, bins: 0, cold_bin: 0, hot_bin: 0, cold_target_centi_c: 0 };
const defaultTuning = () => ({ gains: [2000, 400, 2500, 500], fan_target_centi_c: 700,
  minimum: [0, 0], maximum: [100, 100], rise_pct_s: [0, 0], fall_pct_s: [0, 0],
  flow_stop_ms: 0, water: [], fan_start_duty: 0, fan_fault_duty: 0, fan_retries: 0,
  fan_spinup_ms: 0, fan_retry_ms: 0 });
const fanCalibration = () => ({ phase: 0, runs: 0, duty: 0, starting: 0, sustaining: 0 });

export function makeBoardStatus(overrides = {}) {
  const config = {
    revision: 3, flow_target_ml_min: 1500, flow_k_ppl: 450, ambient_preferred: 1,
    temperature_offset_centi_c: [0, 0, 0, 0, 0], probe_rom: Array(4).fill(emptyRom),
  };
  const telemetry = {
    uptime_ms: 42300, mode: 0, output_state: 1, flags: 1, grant_id: 0, config_revision: config.revision,
    applied_duty: [35, 35, 20], switch_drives: 7, rpm: [2130, 2200, 920], rpm_valid: 7,
    current_ma: 935, current_quality: 1, current_age_ms: 3,
    flow: sample(1430),
    temperature: [...Object.values(rawProbeTemperatures).map((value) => sample(value)), sample(2490)],
    ambient_preferred: 1, ambient_active: 1, pump_loop: 2, fan_loop: 2,
  };
  return {
    generation: 'v2', legacy_ready: false, legacy_confirmed: false, version: { major: 2, minor: 0 },
    device_id: '7E7DA50004030201', protocol_session: '0000000000000001', intent_epoch: 0,
    control_profile: 2, session_open: true, write_enabled: false,
    firmware: { version: [0, 2, 1], variant: 1, outputs_confirmed: true },
    probe_telemetry_supported: hasDs18b20(overrides.firmware?.variant),
    telemetry, telemetry_age_ms: 12, config, probes: [], requested_duty: null, requested_switches: null,
    sent_duty: null, sent_switches: null, output_readback: null,
    tuning_age_ms: 100, tuning_unsupported: false,
    tuning: { revision: config.revision, saved: false, trial: false, fan_attempts: 0, fan_flags: 0,
      rate_limits: 0, automatic_feedback: [35, 20],
      water_floor: null, stored: defaultTuning(), effective: defaultTuning(), fan_calibration: fanCalibration() },
    heat_names: {
      'heat/cpu_power/intelcpu/0/0': 'Preview CPU · CPU Package',
      'heat/cpu_temperature/intelcpu/0/0': 'Preview CPU · CPU Package',
      'heat/gpu_power/gpu-nvidia/0/0': 'Preview GPU · GPU Total Board Power',
      'heat/gpu_temperature/gpu-nvidia/0/0': 'Preview GPU · GPU Core',
    },
    heat: { seq: 10, age_ms: 200, channels: [
      { id: 'heat/cpu_power/intelcpu/0/0', value: 90, unit: 'w', validity: 'measured' },
      { id: 'heat/cpu_temperature/intelcpu/0/0', value: 57, unit: 'c', validity: 'measured' },
      { id: 'heat/gpu_power/gpu-nvidia/0/0', physical_device_id: previewGpu.id, value: 130, unit: 'w', validity: 'measured' },
      { id: 'heat/gpu_temperature/gpu-nvidia/0/0', physical_device_id: previewGpu.id, value: 61, unit: 'c', validity: 'measured' },
    ] },
    temperature_calibration: { revision: config.revision, probes_bound: false, curves: null, ...emptyCollection },
    pending: null, pending_request: null, request_results: [], error: null, diagnostic: null, ...overrides,
  };
}

export function createBoardFixture(initial = makeBoardStatus()) {
  let status = structuredClone(initial);
  const received = [];
  let nextGrant = (status.telemetry?.grant_id ?? 0) + 1;
  let session = 1;
  let nextRequest = 1;
  let fanCalStarted = null;
  let targetAt = null;
  let startupAt = null;
  let shutdownUncertain = status.telemetry?.output_state === 5;
  const presets = new Map();
  let experiment = 0;
  let run = { state: 'idle', trials: [] };
  let plan = null;

  function checkContext(expected, stop = false) {
    if (!expected || !status.session_open || expected.device_id !== status.device_id ||
        expected.protocol_session !== status.protocol_session) throw new Error('stale_intent');
    if (!stop && (expected.intent_epoch !== status.intent_epoch ||
        ['config_revision', 'mode', 'output_state', 'grant_id', 'flags'].some(
          (key) => expected[key] !== (status.telemetry?.[key] ?? null)))) throw new Error('stale_intent');
  }

  function calibrationReady() {
    return status.generation === 'v2' && status.session_open && status.control_profile === 2 &&
      [1, 2, 3, 4, 5, 6].includes(status.firmware?.variant) && status.firmware.outputs_confirmed === true &&
      status.telemetry?.mode === 0 && status.telemetry.output_state === 1 && status.telemetry.flags === 1 &&
      status.telemetry_age_ms <= 500 && !status.tuning_unsupported && !!status.tuning && !status.tuning.trial &&
      status.tuning.revision === status.telemetry.config_revision && status.tuning.fan_calibration.phase === 0;
  }

  function gpuMatches(request) {
    if (!request.trajectory.some((phase) => phase.gpu_percent > 0)) return true;
    return request.gpu_adapter_id === previewGpu.id && ['power', 'temperature'].every((role) => {
      const id = request[`gpu_${role}_channel`];
      return id?.startsWith(`heat/gpu_${role}/`) && status.heat?.channels.some((channel) =>
        channel.id === id && channel.physical_device_id === request.gpu_adapter_id);
    });
  }

  function verifyRollback() {
    if (!run.rollback?.startsWith('pending_reconnect_verification') || !status.session_open ||
        status.device_id !== plan.context.device_id || status.telemetry_age_ms > 500 ||
        status.telemetry?.config_revision !== plan.context.config_revision) return;
    if (plan.board) {
      if (status.tuning?.trial === false && status.tuning_age_ms <= 1500 &&
          status.tuning.revision === plan.context.config_revision &&
          JSON.stringify(status.tuning.effective) === JSON.stringify(plan.original)) {
        run.rollback = 'confirmed_original_tuning_restored';
      }
    } else if (status.telemetry.mode === 0 && status.telemetry.grant_id === 0) {
      if (JSON.stringify(status.heat_config) === JSON.stringify(plan.original)) {
        run.rollback = 'confirmed_original_host_configuration_restored';
      } else if (status.protocol_session !== plan.context.protocol_session && !status.heat_config) {
        run.rollback = 'temporary_host_configuration_discarded';
      }
    }
  }

  function finishRun(state, reason) {
    if (run.state !== 'running') return;
    run.state = state;
    run.reason = reason;
    run.phase = null;
    run.rollback = 'pending_reconnect_verification';
    if (reason !== 'link_not_open') verifyRollback();
  }

  // Synthetic samples only. One preview tick advances one phase, without a load process.
  function advanceCalibration() {
    if (run.state !== 'running') return;
    if (!gpuMatches(plan.request)) {
      finishRun('interrupted', 'gpu_adapter_physical_identity_unverified');
      return;
    }
    if (!calibrationReady() || !status.write_enabled || status.intent_epoch !== plan.epoch) {
      finishRun('interrupted', 'calibration_authority_changed');
      return;
    }
    const { trajectory, group } = plan.request;
    const index = run.compared;
    run.candidate = `candidate-${index}`;
    run.phase = trajectory[plan.phase++].name;
    if (plan.phase < trajectory.length) return;
    plan.phase = 0;
    const baselineId = `baseline-${index}-0`;
    const trial = (id, candidate) => {
      const settings = structuredClone(status.tuning.stored);
      if (candidate && plan.board) settings.gains.splice(group === 'pump_pi' ? 0 : 2, 2, ...plan.candidates[index]);
      const flowError = candidate ? 36 : 45;
      const deltaError = candidate ? 0.8 : 1;
      const samples = trajectory.flatMap(({ name }, phase) => [0, 1].map((point) => ({
        phase: name, monotonic_ms: phase * 1000 + point * 500,
        water_c: 30 + phase * 0.1, flow_ml_min: status.config.flow_target_ml_min - flowError,
        delta_c: settings.fan_target_centi_c / 100 + deltaError, source_c: 50 + phase,
      })));
      const scenarios = Object.fromEntries(trajectory.map(({ name }, phase) => [name, {
        water_peak_c: 30 + phase * 0.1, source_rise_peaks_c: [plan.request.cpu_power_channel ? phase : null,
          plan.request.gpu_power_channel ? phase : null],
        seconds: 0.5, flow_error_ml: flowError * 0.5 / 60, delta_error_c_s: deltaError * 0.5,
      }]));
      return { id, settings, samples, valid: true, eligible: candidate,
        heat_settings: candidate && !plan.board ? plan.candidates[index] : status.heat_config,
        score: { worst_tracking: candidate ? 0.8 : 1, fan_rpm_mean: 920, duty_variation: 2, scenarios } };
    };
    const result = trial(run.candidate, true);
    run.trials.push(trial(baselineId, false), result, { ...result, id: run.candidate + '-repeat-0',
      pair: { candidate_id: run.candidate, baseline_id: baselineId } });
    run.best.push(run.candidate);
    run.compared += 1;
    if (run.compared === run.total) finishRun('completed', 'registered_candidate_set_fully_compared');
  }

  function calibrationCommand(name, args) {
    if (name === 'calibration_status') {
      verifyRollback();
      return { available: calibrationReady(), board: status, gpu_adapters: [previewGpu], run };
    }
    if (name === 'stop_calibration') {
      finishRun('stopped', 'manual_stop');
      return run;
    }
    if (name === 'start_calibration' && run.state === 'running') throw new Error('calibration_already_running');
    if (name === 'save_calibration' && (!plan || run.state === 'running' || run.saved ||
        args.experimentId !== run.experiment_id)) throw new Error('calibration_result_not_ready');
    checkContext(args.context);
    if (!status.write_enabled) throw new Error('write_not_authorized');
    if (name === 'start_calibration') {
      if (!calibrationReady()) throw new Error('board_state_blocked');
      const request = structuredClone(args.request);
      const board = ['pump_pi', 'fan_pi'].includes(request.group);
      const candidates = board ? request.gain_pairs : request.host_candidates;
      if (!candidates?.length || candidates.length > 64 || !request.trajectory?.length) throw new Error('finite_candidate_set_required');
      if (!gpuMatches(request)) {
        throw new Error('gpu_adapter_physical_identity_unverified');
      }
      status.intent_epoch += 1;
      plan = { request, board, candidates, phase: 0, epoch: status.intent_epoch,
        context: structuredClone(args.context), original: structuredClone(board ? status.tuning.stored : status.heat_config) };
      run = { experiment_id: `preview-${++experiment}`, state: 'running', trials: [], best: [],
        save_target: { device_id: status.device_id, protocol_session: status.protocol_session,
          config_revision: status.telemetry.config_revision },
        saved: false, compared: 0, total: candidates.length };
      return run;
    }
    if (args.candidateId === 'baseline') throw new Error('baseline_already_stored');
    const trial = run.trials.find((entry) => entry.id === args.candidateId);
    if (!trial?.eligible || Boolean(trial.pair) !== (run.state !== 'completed')) throw new Error('complete_evidence_candidate_required');
    const telemetry = status.telemetry;
    if (status.protocol_session !== plan.context.protocol_session || status.device_id !== plan.context.device_id ||
        telemetry.config_revision !== plan.context.config_revision) throw new Error('stale_intent');
    if (telemetry.output_state !== 2 || telemetry.switch_drives || telemetry.applied_duty.some(Boolean) ||
        status.telemetry_age_ms > 500) throw new Error('explicit_all_stop_required');
    if (plan.board) {
      handle({ action: 'set_tuning', operation: 'save', revision: telemetry.config_revision, settings: trial.settings });
    } else {
      presets.set(status.device_id, structuredClone(trial.heat_settings));
    }
    run.saved = true;
    return run;
  }

  function release() {
    targetAt = null;
    status.sent_duty = status.sent_switches = status.output_readback = null;
    status.requested_duty = null;
    status.requested_switches = null;
    status.telemetry.grant_id = 0;
    status.telemetry.mode = 0;
    cancelTrial();
    if (fanCalStarted !== null && status.tuning) status.tuning.fan_calibration.phase = 6;
    fanCalStarted = null;
  }

  function cancelTrial() {
    if (!status.tuning) return;
    status.tuning.trial = false;
    status.tuning.effective = structuredClone(status.tuning.stored);
  }

  function stop() {
    startupAt = null;
    if (status.power) {
      Object.assign(status.power, { state: 0, stage: 0, stop_reason: 1, shutdown_id: '0000000000000000' });
      status.boot_result = null;
    }
    shutdownUncertain ||= status.telemetry.output_state === 5;
    status.telemetry.output_state = 2;
    status.telemetry.flags |= 128;
    status.telemetry.applied_duty = [0, 0, 0];
    status.telemetry.switch_drives = 0;
    status.telemetry.rpm_valid = 0;
    status.telemetry.pump_loop = 0;
    status.telemetry.fan_loop = 0;
    release();
  }

  function advanceStartup() {
    const { power, telemetry } = status;
    const elapsed = telemetry.uptime_ms - startupAt;
    // Simulate two 200 ms windows per motor, followed by a fresh flow sample.
    const stage = elapsed >= 1300 ? 5 : 1 + Math.floor((elapsed - 50) / 400);
    if (elapsed > 50 && power.stage === stage) return;
    power.stage = stage;
    power.passed = [0, 0, 1, 3, 7, 7][stage];
    power.delta_ma = [360, 350, 115].map((ma, i) => power.passed & (1 << i) ? ma : 0);
    telemetry.switch_drives = [0, 1, 3, 7, 7, 7][stage];
    telemetry.applied_duty = [35, 35, 20].map((duty, i) => telemetry.switch_drives & (1 << i) ? duty : 0);
    telemetry.rpm_valid = power.passed;
    telemetry.rpm = [2130, 2200, 920].map((rpm, i) => power.passed & (1 << i) ? rpm : 0);
    if (stage === 5) {
      startupAt = null;
      telemetry.flow.seq++;
      telemetry.output_state = 1;
      telemetry.pump_loop = telemetry.fan_loop = 1;
      status.intent_epoch++;
    }
  }

  function advance() {
    advanceCalibration();
    if (status.generation !== 'v2' || !status.session_open || !status.telemetry) return;
    status.telemetry.uptime_ms += 50;
    if (startupAt !== null) advanceStartup();
    if (Number.isFinite(status.probes_age_ms)) status.probes_age_ms += 50;
    if (targetAt !== null && status.telemetry.uptime_ms - targetAt >= 120) {
      const telemetry = status.telemetry;
      status.output_readback = status.requested_duty.map((duty, index) => {
        const mask = 1 << index;
        const driveMatches = !((status.requested_switches ^ telemetry.switch_drives) & mask);
        const expected = status.requested_switches & mask ? duty : 0;
        const matches = driveMatches && expected === telemetry.applied_duty[index];
        return { relation: telemetry.flags & 8 ? 'limited' : matches ? 'equal' : 'diff', pending: false };
      });
      targetAt = null;
    }
    if (fanCalStarted !== null && status.tuning) {
      const elapsed = status.telemetry.uptime_ms - fanCalStarted;
      const calibration = status.tuning.fan_calibration;
      calibration.runs = Math.min(3, Math.floor(elapsed / 1500));
      calibration.phase = calibration.runs === 3 ? 5 : 1 + Math.floor(elapsed / 375) % 4;
      if (calibration.phase === 5) {
        calibration.starting = 35;
        calibration.sustaining = 24;
        fanCalStarted = null;
      }
    }
    if (status.telemetry.uptime_ms % 200 !== 100) return;
    // Publish new samples at the simulated sensor cadence. Repeated telemetry
    // between conversions must keep its original sequence number.
    if (status.telemetry.uptime_ms % 1000 === 100) {
      for (const reading of status.telemetry.temperature) {
        if (reading.quality === 1) reading.seq++;
      }
      if (status.heat) status.heat.seq++;
    }
    const sample = status.telemetry.flow;
    sample.seq += 1;
    sample.value += sample.seq % 2 === 0 ? 14 : -14;
  }

  function handle(request) {
    const { action } = request;
    const telemetry = status.telemetry;
    if (action === 'confirm_legacy' && status.generation === 'legacy' && status.legacy_ready) {
      status.legacy_confirmed = true;
      return;
    }
    if (status.generation !== 'v2' || !status.session_open) throw new Error('No v2 session');
    if (!['set_write_permission', 'get_config', 'get_tuning', 'list_probes', 'configure_heat'].includes(action) && !status.write_enabled) {
      throw new Error('Session writes disabled');
    }
    switch (action) {
      case 'set_write_permission':
        status.write_enabled = request.enabled;
        if (!status.write_enabled) {
          release();
          if (status.temperature_calibration) Object.assign(status.temperature_calibration, emptyCollection);
        }
        break;
      case 'acquire_control':
        if (telemetry.output_state !== 1 || telemetry.mode === 1) throw new Error('Control unavailable');
        if (request.mode === 3 && !status.tuning_unsupported && status.tuning?.revision !== telemetry.config_revision) {
          throw new Error('matching_board_config_required');
        }
        release();
        telemetry.mode = request.mode;
        telemetry.grant_id = nextGrant++;
        if (request.mode === 3) {
          if (telemetry.pump_loop === 2) telemetry.pump_loop = 4;
          if (telemetry.fan_loop === 2) telemetry.fan_loop = 4;
        }
        break;
      case 'release_control': release(); break;
      case 'set_targets':
        if (telemetry.mode !== 2 || !telemetry.grant_id || telemetry.output_state !== 1) throw new Error('No manual grant');
        targetAt = telemetry.uptime_ms;
        status.sent_duty = status.sent_switches = null;
        status.output_readback = request.duty.map((_, index) => ({
          relation: status.output_readback?.[index].relation ?? 'unknown', pending: true,
        }));
        status.requested_duty = [...request.duty];
        status.requested_switches = request.switches;
        telemetry.switch_drives = request.switches;
        telemetry.applied_duty = request.duty.map((value, index) => request.switches & (1 << index) ? value : 0);
        break;
      case 'stop': stop(); break;
      case 'clear_ocp':
        if (!(telemetry.flags & 2)) throw new Error('No overcurrent latch');
        stop();
        telemetry.flags &= ~2;
        telemetry.output_state = 4;
        break;
      case 'start':
        if (!telemetry.config_revision || !(telemetry.flags & 1) || (telemetry.flags & 2) ||
            status.temperature_calibration?.collecting ||
            ((shutdownUncertain || telemetry.output_state === 5) && !request.confirm_uncertain)) {
          throw new Error('board_state_blocked');
        }
        shutdownUncertain = false;
        telemetry.flags &= ~128;
        if (status.power) {
          startupAt = telemetry.uptime_ms;
          Object.assign(status.power, { state: 0, shutdown_id: '0000000000000000', boot_reason: 4,
            stage: 1, passed: 0, stalled: 0, invalid: 0, delta_ma: [0, 0, 0] });
          telemetry.output_state = 0;
          telemetry.switch_drives = telemetry.rpm_valid = 0;
          telemetry.applied_duty = [0, 0, 0];
          telemetry.rpm = [0, 0, 0];
          break;
        }
        telemetry.output_state = 1;
        telemetry.switch_drives = 7;
        telemetry.applied_duty = [35, 35, 20];
        telemetry.pump_loop = telemetry.fan_loop = 1;
        break;
      case 'get_config': break;
      case 'get_tuning':
        if (!status.tuning) throw new Error('unsupported_action');
        break;
      case 'configure_heat':
        status.heat_config = structuredClone(request.config);
        break;
      case 'set_tuning':
        if (!status.tuning || !telemetry.config_revision || request.revision !== telemetry.config_revision) {
          throw new Error('config_revision_conflict');
        }
        if (request.operation === 'try') {
          if (telemetry.mode !== 0 || telemetry.output_state !== 1 || telemetry.flags & 8) throw new Error('board_state_blocked');
          status.tuning.trial = true;
          status.tuning.effective = structuredClone(request.settings);
        } else if (request.operation === 'save') {
          if (telemetry.output_state !== 2 || telemetry.switch_drives || telemetry.applied_duty.some(Boolean)) {
            throw new Error('explicit_all_stop_required');
          }
          status.tuning.stored = structuredClone(request.settings);
          status.tuning.saved = true;
          telemetry.config_revision += 1;
          status.config.revision = telemetry.config_revision;
          if (status.temperature_calibration) status.temperature_calibration.revision = telemetry.config_revision;
          cancelTrial();
        } else if (request.operation === 'cancel') cancelTrial();
        else throw new Error('unsupported_action');
        break;
      case 'fan_calibration':
        if (!status.tuning || request.revision !== telemetry.config_revision) throw new Error('config_revision_conflict');
        if (request.spec) {
          if (telemetry.output_state !== 1 || telemetry.mode !== 0 || status.tuning.trial ||
              status.tuning.fan_calibration.phase) throw new Error('board_state_blocked');
          status.tuning.fan_calibration = { ...fanCalibration(), phase: 1, duty: request.spec.ceiling };
          fanCalStarted = telemetry.uptime_ms;
        } else {
          status.tuning.fan_calibration = fanCalibration();
          fanCalStarted = null;
        }
        break;
      case 'write_config': {
        if (telemetry.output_state !== 2 || telemetry.switch_drives || telemetry.applied_duty.some(Boolean)) {
          throw new Error('Board must be stopped');
        }
        if (request.config.revision !== telemetry.config_revision) throw new Error('Configuration revision conflict');
        if (status.temperature_calibration?.collecting) throw new Error('Calibration in progress');
        const { probe_rom, temperature_offset_centi_c } = request.config;
        const probeChanged = (i) => probe_rom[i] !== status.config?.probe_rom[i] ||
          temperature_offset_centi_c[i] !== status.config?.temperature_offset_centi_c[i];
        if (hasDs18b20(status.firmware?.variant)) {
          for (const [index, rom] of probe_rom.entries()) {
            if (!probeChanged(index)) continue;
            const raw = rawProbeTemperatures[rom.toUpperCase()];
            if (raw == null) {
              const quality = rom === emptyRom ? 2 : 3;
              telemetry.temperature[index] = { value: 0, seq: 0, quality, age_ms: 0xFFFFFFFF };
            } else {
              const value = raw + temperature_offset_centi_c[index];
              telemetry.temperature[index] = sample(value, telemetry.temperature[index].seq + 1);
            }
          }
        }
        if (status.temperature_calibration) {
          const calibration = status.temperature_calibration;
          if ([0, 1, 2].some(probeChanged)) calibration.curves = null;
          calibration.probes_bound = probe_rom.slice(0, 3).every((rom) => rom !== emptyRom);
          calibration.revision = telemetry.config_revision + 1;
        }
        telemetry.config_revision += 1;
        status.config = { ...structuredClone(request.config), revision: telemetry.config_revision };
        break;
      }
      case 'list_probes':
        status.probe_temperatures = hasDs18b20(status.firmware?.variant) ? { ...rawProbeTemperatures } : null;
        status.probes = Object.keys(status.probe_temperatures ?? {});
        status.probes_age_ms = 0;
        break;
      case 'begin_temperature_calibration':
      case 'save_temperature_calibration':
      case 'cancel_temperature_calibration':
      case 'reset_temperature_calibration': {
        const calibration = status.temperature_calibration;
        if (!calibration || calibration.revision !== request.revision) throw new Error('config_revision_conflict');
        if (action === 'cancel_temperature_calibration') {
          Object.assign(calibration, emptyCollection);
          break;
        }
        if (!calibration.probes_bound || telemetry.output_state !== 2 ||
            telemetry.switch_drives || telemetry.applied_duty.some(Boolean)) throw new Error('board_state_blocked');
        if (action === 'begin_temperature_calibration') {
          Object.assign(calibration, emptyCollection, { collecting: true, settling: true,
            cold_target_centi_c: request.cold_target_centi_c });
          break;
        }
        const saving = action === 'save_temperature_calibration';
        if (saving && !calibration.ready) throw new Error('calibration_needs_samples');
        Object.assign(calibration, emptyCollection, {
          revision: ++telemetry.config_revision,
          curves: saving ? [{ raw_min: 2630, raw_max: 5240, rmse_centi_c: 4 },
            { raw_min: 2670, raw_max: 5293, rmse_centi_c: 5 }] : null,
        });
        status.config.revision = calibration.revision;
        break;
      }
      default: throw new Error(`Unsupported fixture action ${action}`);
    }
    if (status.tuning) status.tuning.revision = telemetry.config_revision;
    const manual = status.write_enabled && telemetry.mode === 2 && telemetry.grant_id > 0 && run.state !== 'running';
    if (['stop', 'release_control', 'acquire_control', 'start', 'clear_ocp',
      'write_config', 'save_temperature_calibration', 'reset_temperature_calibration'].includes(action) ||
      (action === 'configure_heat' && !manual) ||
      (action === 'set_write_permission' && !request.enabled) ||
      (action === 'set_tuning' && request.operation === 'save')) {
      status.intent_epoch += 1;
    }
    if (!['get_config', 'get_tuning', 'list_probes'].includes(action)) finishRun('interrupted', 'calibration_authority_changed');
  }

  return {
    received,
    advance,
    patch(next) {
      const updated = { ...status, ...structuredClone(next) };
      const changed = ['config_revision', 'mode', 'output_state', 'grant_id', 'flags'].some(
        (key) => status.telemetry?.[key] !== updated.telemetry?.[key]);
      if (next.intent_epoch == null && (changed || (status.write_enabled && !updated.write_enabled))) {
        updated.intent_epoch += 1;
      }
      status = updated;
    },
    setConnected(connected) {
      finishRun('interrupted', 'link_not_open');
      startupAt = null;
      session += 1;
      targetAt = null;
      nextGrant = nextRequest = 1;
      fanCalStarted = null;
      shutdownUncertain = false;
      status = connected ? makeBoardStatus({ power: structuredClone(initial.power), boot_result: initial.boot_result }) :
        makeBoardStatus({ generation: 'disconnected',
        session_open: false, version: null, device_id: null, control_profile: null, firmware: null,
        config: null, telemetry: null, telemetry_age_ms: null, temperature_calibration: null,
        tuning: null, heat: null, heat_names: {} });
      status.protocol_session = connected ? session.toString(16).padStart(16, '0').toUpperCase() : null;
    },
    async invoke(name, args = {}) {
      if (name === 'board_status') {
        const value = structuredClone(status);
        if (!hasDs18b20(value.firmware?.variant)) value.probe_telemetry_supported = false;
        return { ok: true, value };
      }
      try {
        if (name === 'heat_preset') {
          if (!/^[a-f0-9]{16}$/i.test(args.deviceId)) throw new Error('Invalid device identity');
          if (args.config != null) presets.set(args.deviceId, structuredClone(args.config));
          return { ok: true, value: structuredClone(presets.get(args.deviceId) ?? null) };
        }
        if (['calibration_status', 'start_calibration', 'stop_calibration', 'save_calibration'].includes(name)) {
          return { ok: true, value: structuredClone(calibrationCommand(name, args)) };
        }
        if (name !== 'board_request') return { ok: false, error: `Unknown fixture command ${name}` };
        if (args.context) checkContext(args.context, args.request.action === 'stop');
        received.push(structuredClone(args.request));
        handle(args.request);
        status.error = null;
        if (['confirm_legacy', 'configure_heat'].includes(args.request.action)) return { ok: true, value: null };
        const receipt = { session: session.toString(16).padStart(16, '0').toUpperCase(), seq: nextRequest++ };
        status.request_results = [...status.request_results.slice(-15), { receipt, state: 'succeeded', error: null }];
        return { ok: true, value: receipt };
      } catch (error) {
        return { ok: false, error: error.message };
      }
    },
  };
}
