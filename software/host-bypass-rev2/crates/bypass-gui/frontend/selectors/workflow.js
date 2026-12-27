/** Navigation advice only. Existing command gates remain the authority for writes. */
export function operatorGuide(model) {
  if (!model || !model.link || !model.link.open) return 'connect';
  if (model.safety && model.safety.ocLatched === true) return 'stop';
  if (!model.conclusion || model.conclusion.code !== 'normal' || model.authority?.verdict === 'contradicted') return 'inspect';
  const auth = model.authority;
  if (!auth || !auth.present || !auth.armed || auth.released) return 'authority';
  return 'adjust';
}

export const GUIDE_DESTINATIONS = Object.freeze({
  connect: { view: 'control', section: 'connect' },
  stop: { view: 'control', section: 'stop' },
  inspect: { view: 'diagnostics' },
  authority: { view: 'control', section: 'authority' },
  adjust: { view: 'control', section: 'apply' },
});
