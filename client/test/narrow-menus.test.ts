/**
 * The menus that open from a button, on a window narrower than they are.
 * @module
 */
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { test } from 'node:test';

const css = (name: string): string => fs.readFileSync(new URL(`../src/ui/${name}`, import.meta.url), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');

void test('the room\'s start menu is no wider and no taller than the window', () => {
  const rule = /#start-menu-modal \{([^}]*)\}/.exec(css('room/room.css'))?.[1] ?? '';
  assert.match(rule, /max-width: calc\(100vw - 40px\)/);
  assert.match(rule, /max-height: calc\(100dvh - 240px\)/);
});

void test('the menu of the dashboard\'s edit bar lies under the bar on a phone, not from its button', () => {
  const [, phone = ''] = /@media \(max-width: 700px\) \{((?:[^{}]*\{[^{}]*\})*[^{}]*\.edit-bar(?:[^{}]*\{[^{}]*\})*)/.exec(css('css/home.css')) ?? [];
  assert.match(phone, /\.menu-wrap \{ position: static; \}/);
  assert.match(phone, /\.menu \{ inset-inline: 0; min-width: 0; \}/);
});
