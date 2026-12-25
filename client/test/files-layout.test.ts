/**
 * The file manager's stylesheet on a narrow window, where the settings'
 * stylesheet it builds on draws the sidebar across the whole width.
 * @module
 */
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { test } from 'node:test';

const css = (name: string): string => fs.readFileSync(new URL(`../src/ui/css/${name}`, import.meta.url), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');

/** The rules of a stylesheet that hold on a window of a width, as one text. */
function rulesAt(sheet: string, width: number): string {
  let held = '';
  for (const [, most, block] of sheet.matchAll(/@media \(max-width: (\d+)px\) \{((?:[^{}]*\{[^{}]*\})*)\s*\}/g)) if (width <= Number(most)) held += block;
  return held;
}

void test('the files sit under the sidebar wherever it takes the whole width', () => {
  for (let width = 320; width <= 1200; width += 40) {
    const sidebar = /(?:^|\s)\.sidebar \{[^}]*width: 100%/.test(rulesAt(css('options.css'), width));
    const stacked = /\.file-manager-container \{[^}]*flex-direction: column/.test(rulesAt(css('files.css'), width));
    assert.equal(stacked, sidebar, `at ${width} px`);
  }
});
