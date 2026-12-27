import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import { afterEach, beforeEach, test } from 'node:test';
import { click, findButton, installDom } from './dom-stub.mjs';
import { makeTick } from '../fixture.js';
import { createDisplayPrefs, DEFAULT_THEME, LEGACY_PREFS_STORAGE_KEY, PREFS_STORAGE_KEY, THEME_OPTIONS } from '../../../crates/bypass-gui/frontend/prefs.js';
import { createShell } from '../../../crates/bypass-gui/frontend/views/shell.js';
import { applyTheme } from '../../../crates/bypass-gui/frontend/views/themes.js';
import { buildRunModel } from '../../../crates/bypass-gui/frontend/selectors/run.js';
import { t } from '../../../crates/bypass-gui/frontend/i18n/index.js';

let env;
beforeEach(() => { env = installDom(); });
afterEach(() => { env.restore(); });
const bootstrap = readFileSync(new URL('../../../crates/bypass-gui/frontend/theme-init.js', import.meta.url), 'utf8');

function storage(initial) {
  const map = new Map(initial === undefined ? [] : [[PREFS_STORAGE_KEY, initial]]);
  return { getItem: key => map.get(key) ?? null, setItem: (key,value) => map.set(key,value) };
}
function boot(localStorage) {
  const doc = { documentElement: { dataset: {} } };
  vm.runInNewContext(bootstrap, { document: doc, localStorage });
  return doc.documentElement.dataset;
}
function mount() {
  const prefs = createDisplayPrefs({ storage: null });
  const calls = [];
  const shell = createShell({ prefs, onOpenDrawer() {}, commands: { async invoke(name,args) { calls.push({name,args}); return {ok:true,value:[]}; } } });
  const tick = makeTick({ authority: { armed: true } });
  shell.update(buildRunModel(tick, { history: [tick] }));
  return {shell,prefs,calls};
}
function choose(root, value) {
  const radio=root.querySelector(`#settings-theme-${value}`);
  radio.checked=true;
  radio.dispatchEvent({type:'change'});
}

test('theme enum persists each supported choice while unknown values stay out of storage', () => {
  const target = storage();
  const prefs = createDisplayPrefs({ storage: target });
  assert.equal(prefs.get().theme, DEFAULT_THEME);
  for (const theme of THEME_OPTIONS) {
    prefs.update({theme});
    assert.equal(createDisplayPrefs({storage:target}).get().theme, theme);
    assert.equal(boot(target).theme,theme,'first paint and hydrated store agree');
  }
  for (const theme of ['system','light','__proto__',false,{},null]) {
    prefs.update({theme});
    assert.equal(prefs.get().theme,DEFAULT_THEME);
  }
});

test('bootstrap and store agree on legacy, corrupt, absent and future-version settings', () => {
  for (const raw of [undefined,'{','null','[]',JSON.stringify({version:3,theme:'dark'}),JSON.stringify({version:2,theme:'unknown'}),JSON.stringify({version:2,showExplanatoryText:false})]) {
    const target = storage(raw);
    assert.equal(boot(target).theme,createDisplayPrefs({storage:target}).get().theme);
  }
  const blocked={ getItem() { throw Error('blocked'); }, setItem() { throw Error('blocked'); } };
  assert.equal(boot(blocked).theme,DEFAULT_THEME);
  assert.equal(boot(undefined).theme,DEFAULT_THEME);
  const legacyRaw=JSON.stringify({version:1,theme:'dark',showExplanatoryText:false});
  const legacy={getItem:key=>key===LEGACY_PREFS_STORAGE_KEY?legacyRaw:null,setItem() {}};
  const migrated=createDisplayPrefs({storage:legacy}).get();
  assert.equal(migrated.theme,boot(legacy).theme,'v1 extra keys cannot flash a different theme');
  assert.equal(migrated.showExplanatoryText,false);
});

test('boot applies stored theme before production and preview stylesheets without inline script', () => {
  for (const file of ['../../../crates/bypass-gui/frontend/index.html','../index.html']) {
    const html=readFileSync(new URL(file,import.meta.url),'utf8');
    assert.ok(html.indexOf('theme-init.js') < html.indexOf('rel="stylesheet"'));
    assert.match(html,/themes\/tokens\.css/);
    assert.match(html,/themes\/studio\.css/);
    assert.doesNotMatch(html,/<script>[^<]+/);
  }
  assert.equal(applyTheme('studio-dark'),'studio-dark');
  assert.equal(env.doc.body.dataset.design,'studio');
  assert.equal(applyTheme('dark'),'dark');
  assert.equal(env.doc.body.dataset.design,'classic');
});

test('settings radios change theme without a header theme picker or any command', () => {
  const {shell,prefs,calls}=mount();
  try {
    assert.equal(shell.el.querySelector('#shell-theme'),null);
    choose(shell.el,'studio-dark');
    assert.equal(shell.el.querySelector('#settings-theme-studio-dark').checked,true);
    assert.equal(shell.el.querySelector('#settings-theme-studio-light').checked,false);
    const radio=shell.el.querySelector('#settings-theme-dark');
    radio.checked=true;
    radio.dispatchEvent({type:'change'});
    assert.equal(prefs.get().theme,'dark');
    assert.equal(shell.el.dataset.theme,'dark');
    assert.deepEqual(calls,[]);
    assert.equal(shell.el.querySelectorAll('.theme-radio').length,3);
    assert.ok(shell.el.querySelector('#shell-preset'));
  } finally { shell.destroy(); }
});

test('switching themes preserves pending output edits, active page and confirmation state', () => {
  const {shell,calls}=mount();
  try {
    shell.setActive('control');
    const input=shell.el.querySelector('#control-duty-a');
    input.value='42'; input.dispatchEvent({type:'input'});
    const sw=shell.el.querySelector('#control-sw-b');
    sw.checked=false; sw.dispatchEvent({type:'change'});
    click(findButton(shell.el,'断开…'));
    const confirmation=shell.el.querySelector('.card--connect .control-confirm');
    assert.equal(confirmation.hidden,false);
    for (const theme of THEME_OPTIONS) choose(shell.el,theme);
    assert.equal(shell.getActive(),'control');
    assert.equal(shell.el.querySelector('#control-duty-a'),input,'input identity is stable');
    assert.equal(input.value,'42');
    assert.equal(sw.checked,false);
    assert.equal(confirmation.hidden,false);
    assert.deepEqual(calls,[]);
  } finally { shell.destroy(); }
});

test('reset is available for a theme-only change and restores light without other state writes', () => {
  const {shell,prefs,calls}=mount();
  try {
    shell.setActive('settings');
    const reset=findButton(shell.el,t('view.settings.storage.reset'));
    assert.ok(reset);
    assert.equal(reset.disabled,true);
    prefs.update({theme:'studio-dark'});
    assert.equal(reset.disabled,false);
    click(reset);
    assert.equal(prefs.get().theme,DEFAULT_THEME);
    assert.equal(reset.disabled,true);
    assert.deepEqual(calls,[]);
  } finally { shell.destroy(); }
});
