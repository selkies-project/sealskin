/**
 * A note typed on the dashboard just before its page is left: the page's own
 * code on a stand-in page that is opened twice.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { settle, Stand, standPage } from './stand-page.ts';

/** What the shell was handed to keep. A page that is left has nobody to hand it to, and hears nothing. */
const heard: string[] = [];
let there = true;
let answerLate = (): void => {};
const answers: Record<string, unknown> = {
  storageGet: () => ({ home_layout: { active: 'one', own: [
    { id: 'one', name: 'One', tiles: [{ id: 'n1', kind: 'widget', type: 'notes', w: 3, h: 2, config: { text: '' } }] },
  ] } }),
  storageSet: (sent: unknown) => {
    if (!there) return new Promise<void>((resolve) => { answerLate = resolve; });
    heard.push(JSON.stringify(sent));
    return {};
  },
  '/api/admin/status': { settings: {} }, '/api/applications': [], '/api/sessions': [],
  '/api/dashboard': { boards: [], widgets: [], policy: { customize: true, links: true }, user_types: ['notes'] },
};
const { element } = standPage('home.html', answers);
/** The note's body, empty until the page writes its text area into it. */
const area = new Stand('textarea');
const body = Object.assign(new Stand(), { querySelector: (): Stand | null => (body.innerHTML ? area : null) });
Object.assign(element('board'), { querySelector: (selector: string): Stand => (selector.endsWith('.widget-body') ? body : new Stand()) });

const kept = new Map<string, string>();
let leave = (): void => {};
const { addEventListener } = window;
Object.assign(globalThis, { localStorage: { getItem: (key: string) => kept.get(key) ?? null, setItem: (key: string, value: string) => kept.set(key, value), removeItem: (key: string) => kept.delete(key) } });
Object.assign(window, { addEventListener(type: string, listener: () => void) { if (type === 'pagehide') leave = listener; else addEventListener(type, listener); } });

let opened = 0;
async function openPage(): Promise<void> {
  const { error, warn } = console;
  body.innerHTML = '';
  area.value = '';
  // The stand-in host serves no language file, so the page says its keys.
  Object.assign(console, { error() {}, warn() {} });
  await import(new URL(`../src/ui/home.ts?${++opened}`, import.meta.url).href);
  await settle();
  Object.assign(console, { error, warn });
}

void test('a note typed just before the page is left is there when it is opened again', async () => {
  await openPage();
  there = false;
  area.value = 'call back at nine';
  area.send('input');
  leave();
  there = true;
  await openPage();
  assert.equal(area.value, 'call back at nine');
  assert.match(String(heard.at(-1)), /call back at nine/, 'the shell has it by now');
  assert.equal(kept.size, 0, 'and the page holds nothing any more');
  answerLate();
  await settle(20);
});
