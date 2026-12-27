/**
 * M5-U window gate, layout half: the production stylesheet must keep the
 * 1024×640 window free of horizontal scrolling, with the top bar on one row.
 *
 * The measured evidence (three sizes × five views plus the service banner and
 * the evidence drawer) is recorded in
 * `analysis/next-wave-2026-10-30/01-window-gate.md`; these are the three layout
 * facts that measurement depends on, so a future restyle cannot silently
 * reintroduce a fixed-width column or a horizontal scrollbar at 1024 px.
 *
 * The config half (minWidth/minHeight = 1024/640) is pinned by
 * `crates/bypass-gui/tests/window_gate.rs`, which reads `tauri.conf.json`.
 */
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const css = readFileSync(new URL('../../../crates/bypass-gui/frontend/styles.css', import.meta.url), 'utf8');

function rule(selector) {
  const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const match = css.match(new RegExp(`${escaped}\\s*\\{[^}]*\\}`));
  assert.ok(match, `${selector} rule is present`);
  return match[0];
}

test('the shell grid caps the content column so 1024 px cannot overflow horizontally', () => {
  const shell = rule('.app-shell');
  assert.match(
    shell,
    /grid-template-columns:\s*var\(--rail\)\s+minmax\(0,\s*1fr\)/,
    'the content column must be `minmax(0, 1fr)`: a bare `1fr` floors at min-content and pushes the page wider than the window',
  );
  assert.match(shell, /min-width:\s*0/, 'the shell itself must be allowed to shrink');
});

test('the work area is the only scroller: vertical on demand, never horizontal', () => {
  const workarea = rule('.workarea');
  assert.match(workarea, /overflow-y:\s*auto/, 'tall pages scroll inside the work area, not the window');
  assert.match(workarea, /overflow-x:\s*hidden/, 'a 1024 px window must never grow a horizontal scrollbar');
  assert.match(workarea, /min-width:\s*0/, 'the work area must shrink with its grid column');
});

test('the 1120 px breakpoint collapses the two-column grids to one column', () => {
  const block = css.match(/@media \(max-width: 1120px\) \{([\s\S]*?)\n\}/);
  assert.ok(block, 'the 1120 px breakpoint is present');
  const body = block[1];
  for (const selector of ['.run-grid', '.pending-grid', '.data-grid', '.data-charts', '.settings-grid']) {
    // `[^{}]*` also catches the shared selector lists (`.pending-grid, .pending-grid--3`).
    const declaration = body.match(new RegExp(`${selector.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}[^{}]*\\{([^}]*)\\}`));
    assert.ok(declaration, `${selector} is collapsed at 1120 px`);
    assert.match(
      declaration[1],
      /grid-template-columns:\s*minmax\(0,\s*1fr\)/,
      `${selector} must become a single 0-min column at 1024 px`,
    );
  }
});
