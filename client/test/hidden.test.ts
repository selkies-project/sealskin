/**
 * An element with the `hidden` attribute shows wherever a rule gives it a
 * display, unless a stylesheet of its page says otherwise for all of them.
 * @module
 */
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { test } from 'node:test';

const SRC = new URL('../src/', import.meta.url).pathname;

/**
 * A stylesheet with what it imports.
 * @param file Its path.
 * @returns The rules, in order.
 */
const sheet = (file: string): string => fs.readFileSync(file, 'utf8')
  .replace(/@import "([^"]+)";/g, (_, other: string) => sheet(path.join(path.dirname(file), other)));

void test('hidden hides on every page', () => {
  const pages = fs.globSync('**/*.html', { cwd: SRC }).filter((page) => /\shidden[\s>=]/.test(fs.readFileSync(path.join(SRC, page), 'utf8')));
  assert.ok(pages.includes('ui/index.html') && pages.includes('ui/options.html'));
  for (const page of pages) {
    const linked = [...fs.readFileSync(path.join(SRC, page), 'utf8').matchAll(/<link rel="stylesheet" href="([^"]+)"/g)].map(([, href]) => path.join(path.dirname(path.join(SRC, page)), href));
    const rules = linked.filter((file) => fs.existsSync(file)).map(sheet).join('\n');
    assert.match(rules, /^\[hidden\] \{ display: none !important; \}$/m, page);
  }
});
