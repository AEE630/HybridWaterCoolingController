/**
 * Authority projection (M2-CONTRACT §6). Five keys, read verbatim; nothing here
 * derives a verdict or treats a missing key as permission.
 *
 * `allowWrite` is only a button gate: the backend still judges every write on
 * its own. A payload without the `authority` key fails closed.
 */
import { DASH, age, isFiniteNumber } from './format.js';

const INTENTS = Object.freeze(['host_direct', 'handed_over']);
const VERDICTS = Object.freeze(['matching', 'contradicted', 'unknown']);

export function authority(snapshot) {
  const raw =
    snapshot && snapshot.authority && typeof snapshot.authority === 'object'
      ? snapshot.authority
      : null;
  if (!raw) {
    return {
      present: false,
      armed: false,
      released: false,
      intent: null,
      intentKey: 'authority.intent.unknown',
      verdict: null,
      verdictKey: 'authority.verdict.unknown',
      ageText: DASH,
      last_change_age_ms: null,
      allowWrite: false,
      tone: 'unknown',
    };
  }

  const armed = raw.armed === true;
  const released = raw.released === true;
  const intent = INTENTS.includes(raw.intent) ? raw.intent : null;
  const verdict = VERDICTS.includes(raw.effect_verdict) ? raw.effect_verdict : null;
  const changeAge = isFiniteNumber(raw.last_change_age_ms) ? raw.last_change_age_ms : null;

  return {
    present: true,
    armed,
    released,
    intent,
    intentKey: intent === null ? 'authority.intent.unknown' : `authority.intent.${intent}`,
    verdict,
    verdictKey: verdict === null ? 'authority.verdict.unknown' : `authority.verdict.${verdict}`,
    ageText: age(changeAge),
    last_change_age_ms: changeAge,
    allowWrite: armed && !released,
    // The tone belongs to the verdict alone. `armed` / `released` are gate and
    // intent facts; painting them green would turn an unknown comparison into
    // a success. A missing verdict stays neutral.
    tone: verdict === 'contradicted' ? 'danger' : verdict === 'matching' ? 'ok' : 'unknown',
  };
}
