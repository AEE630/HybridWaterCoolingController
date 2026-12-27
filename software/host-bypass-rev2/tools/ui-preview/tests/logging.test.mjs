import assert from 'node:assert/strict';
import { afterEach, beforeEach, test } from 'node:test';

import { click, flush, installDom } from './dom-stub.mjs';
import { catalogueFor, getLocale, hasKey } from '../../../crates/bypass-gui/frontend/i18n/index.js';
import { createDisplayPrefs } from '../../../crates/bypass-gui/frontend/prefs.js';
import { buildRunModel } from '../../../crates/bypass-gui/frontend/selectors/run.js';
import { createSettingsView } from '../../../crates/bypass-gui/frontend/views/settings.js';

let env;

beforeEach(() => {
  env = installDom();
});

afterEach(() => {
  env.restore();
});

const LOGGING_KEYS = [
  'view.settings.log.title',
  'view.settings.log.sub',
  'view.settings.log.status.on',
  'view.settings.log.status.off',
  'view.settings.log.status.error',
  'view.settings.log.status.unknown',
  'view.settings.log.path',
  'view.settings.log.size',
  'view.settings.log.rotations',
  'view.settings.log.files',
  'view.settings.log.records',
  'view.settings.log.dropped',
  'view.settings.log.writeErrors',
  'view.settings.log.lastWrite',
  'view.settings.log.export',
  'view.settings.log.export.none',
  'view.settings.log.export.ok',
  'view.settings.log.export.failed',
  'view.settings.log.export.note',
  'view.settings.log.export.manual',
  'view.settings.log.refresh',
  'view.settings.log.refreshing',
  'view.settings.log.refresh.failed',
  'view.settings.log.refresh.unavailable',
  'view.settings.log.sizeValue',
  'view.settings.log.filesValue',
  'view.settings.log.countValue',
  'view.settings.log.lastError',
];

function memoryStorage() {
  const map = new Map();
  return {
    getItem(key) {
      return map.has(key) ? map.get(key) : null;
    },
    setItem(key, value) {
      map.set(key, String(value));
    },
  };
}

function loggingStatus(overrides = {}) {
  return {
    enabled: true,
    dir: 'C:\\Users\\operator\\AppData\\Roaming\\com.bypass.host.production\\logs',
    current_file: 'events.jsonl',
    current_path:
      'C:\\Clearflow\\logs\\events.jsonl',
    current_bytes: 2621440,
    max_file_bytes: 10485760,
    max_files: 5,
    retained_files: 2,
    rotations: 3,
    records: 42,
    dropped: 0,
    write_errors: 0,
    last_error: null,
    last_write_ms: 1700000000123,
    export: {
      path: 'C:\\Users\\operator\\AppData\\Roaming\\com.bypass.host.production\\diagnostics\\1700000000000',
      generated_at_ms: 1700000000000,
      reason: 'disconnect',
      ok: true,
      error: null,
    },
    ...overrides,
  };
}

function mount(logging, options = {}) {
  const prefs = createDisplayPrefs({ storage: memoryStorage() });
  const view = createSettingsView({ prefs, ...options });
  view.update(prefs.get(), { hasSnapshot: false, logging });
  return { view, prefs };
}

function cardByTitle(root, title) {
  return root.querySelectorAll('.card').find((card) => {
    const heading = card.querySelector('.card-title');
    return heading ? heading.textContent === title : false;
  });
}

function valueFor(card, label) {
  const row = card
    .querySelectorAll('.logging-row')
    .find((node) => node.querySelector('.logging-label').textContent === label);
  return row ? row.querySelector('.logging-value, .logging-path').textContent : null;
}

test('the settings page mounts a logging card with size, rotation, path and export status', () => {
  const { view } = mount(loggingStatus());
  const card = cardByTitle(view.el, '日志与诊断导出');
  assert.ok(card, 'the logging card is mounted');

  const status = card.querySelector('.log-status');
  assert.equal(status.textContent, '记录中');
  assert.equal(status.getAttribute('data-tone'), 'ok');
  assert.match(valueFor(card, '当前大小'), /2\.5 MB \/ 10\.0 MB/);
  assert.equal(valueFor(card, '已轮转'), '3');
  assert.equal(valueFor(card, '保留文件'), '2 / 5');
  assert.equal(valueFor(card, '已写入'), '42');
  assert.equal(valueFor(card, '队列丢弃'), '0');
  assert.match(valueFor(card, '位置'), /logs\\events\.jsonl/);
  assert.match(card.querySelector('.logging-export').textContent, /已导出/);
  assert.match(card.querySelector('.logging-export').textContent, /diagnostics/);
  assert.equal(card.querySelectorAll('[data-tone="danger"]').length, 0, 'normal is never red');
  assert.equal(card.querySelectorAll('.button--danger').length, 0);
  assert.equal(card.querySelectorAll('input, select').length, 0, 'no language switch or form field');
  assert.match(card.textContent, /不提供“打开文件夹”/);
  view.destroy?.();
});

test('a write error is shown honestly as a warning, still without red', () => {
  const { view } = mount(
    loggingStatus({ write_errors: 2, last_error: '磁盘已满', current_bytes: 10485760 }),
  );
  const card = cardByTitle(view.el, '日志与诊断导出');
  const status = card.querySelector('.log-status');
  assert.equal(status.textContent, '记录异常');
  assert.equal(status.getAttribute('data-tone'), 'warn');
  assert.match(card.querySelector('.logging-error').textContent, /磁盘已满/);
  assert.equal(card.querySelector('.logging-error').hidden, false);
  assert.equal(card.querySelectorAll('[data-tone="danger"]').length, 0);
  assert.equal(card.querySelectorAll('.button--danger').length, 0);
});

test('a disabled logger says not enabled and shows the reason', () => {
  const { view } = mount(
    loggingStatus({
      enabled: false,
      last_error: '日志目录不可写',
      current_path: null,
      current_bytes: 0,
      export: null,
    }),
  );
  const card = cardByTitle(view.el, '日志与诊断导出');
  assert.equal(card.querySelector('.log-status').textContent, '未启用');
  assert.equal(card.querySelector('.log-status').getAttribute('data-tone'), 'warn');
  assert.match(card.querySelector('.logging-error').textContent, /日志目录不可写/);
  assert.equal(valueFor(card, '当前大小'), '0 B / 10.0 MB');
  assert.equal(card.querySelector('.logging-export').textContent, '尚无导出（断开连接或关闭应用时自动生成）');
});

test('a missing status object never invents numbers', () => {
  const { view } = mount(null);
  const card = cardByTitle(view.el, '日志与诊断导出');
  assert.equal(card.querySelector('.log-status').textContent, '无状态');
  assert.equal(valueFor(card, '当前大小'), '—');
  assert.equal(valueFor(card, '保留文件'), '—');
  assert.equal(card.querySelector('.logging-export').textContent, '尚无导出（断开连接或关闭应用时自动生成）');
});

test('the refresh action calls the existing read path and reports failure verbatim', async () => {
  let calls = 0;
  const { view } = mount(loggingStatus(), {
    onRefreshLogging: async () => {
      calls += 1;
      return { error: 'engine_mode failed' };
    },
  });
  const card = cardByTitle(view.el, '日志与诊断导出');
  click(card.querySelector('.button'));
  await flush();
  assert.equal(calls, 1);
  assert.match(card.querySelector('.log-refresh-result').textContent, /刷新失败：engine_mode failed/);
  assert.equal(card.querySelector('.log-refresh-result').getAttribute('data-tone'), 'warn');
  assert.equal(card.querySelector('.button').textContent, '刷新状态');
});

test('the refresh action is honest when no command channel exists', async () => {
  const { view } = mount(loggingStatus());
  const card = cardByTitle(view.el, '日志与诊断导出');
  click(card.querySelector('.button'));
  await flush();
  assert.match(card.querySelector('.log-refresh-result').textContent, /无命令通道/);
});

test('the run model carries engine_mode.logging and never invents it', () => {
  const status = loggingStatus();
  const model = buildRunModel(null, {
    meta: {},
    history: [],
    engineMode: { engine: 'serial', mock: false, logging: status },
  });
  assert.deepEqual(model.logging, status);
  const blank = buildRunModel(null, { meta: {}, history: [], engineMode: { engine: 'serial' } });
  assert.equal(blank.logging, null);
});

test('logging i18n keys exist in both catalogues with full parity and zh-CN default', () => {
  const zh = catalogueFor('zh-CN');
  const en = catalogueFor('en-US');
  assert.deepEqual(Object.keys(zh), Object.keys(en), 'zh-CN and en-US keep 100% key parity');
  assert.equal(getLocale(), 'zh-CN');
  for (const key of LOGGING_KEYS) {
    assert.ok(hasKey(key, 'zh-CN'), `zh-CN missing ${key}`);
    assert.ok(hasKey(key, 'en-US'), `en-US missing ${key}`);
  }
});
