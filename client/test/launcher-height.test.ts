/**
 * The launcher in the extension's popup shares it with the shell's notice, as
 * the one on plain HTTP: its footer, with Launch and the status, is in view
 * while the page is no higher than the frame the notice leaves it.
 * @module
 */
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { test } from 'node:test';

const css = (file: string): string => fs.readFileSync(new URL(`../src/${file}`, import.meta.url), 'utf8');

void test('the launcher is as high as the popup, and no higher than its frame', () => {
  const popup = /^body\[data-page="popup"\] \{[^}]*\bheight: (\d+px);/m.exec(css('shell/host.css'))?.[1];
  const launcher = /^html:has\(\.popup-container\),\nbody:has\(\.popup-container\) \{[^}]*?\bheight: ([^;]+);/m.exec(css('ui/css/options.css'))?.[1];
  assert.ok(popup);
  assert.equal(launcher, `min(${popup}, 100vh)`);
});
