/**
 * The warning before a launch on a home directory in use: which session is
 * named, when the list is read anew, and that every language has its words
 * and names the extension's menu as the menu reads.
 * @module
 */
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { test } from 'node:test';

import { homeInUse, sessionUsing } from '../src/lib/home-in-use.ts';
import { fields, listOf, type Fields } from '../src/lib/narrow.ts';

const gimp = { session_id: '1', app_id: 'gimp', home: 'work', node: 'alpha' };
const chrome = { session_id: '2', app_id: 'chrome', home: 'work', node: 'beta' };
const clean = { session_id: '3', app_id: 'gimp', home: '' };

void test('the session on the same home is named, on whichever node, the same application first', () => {
  assert.equal(sessionUsing([gimp, chrome], 'work', { id: 'chrome' }), chrome);
  assert.equal(sessionUsing([gimp, chrome], 'work', { id: 'firefox' }), gimp);
});

void test('another home and a cleanroom are never asked about', () => {
  assert.equal(sessionUsing([gimp, clean], 'auto-gimp', { id: 'gimp' }), undefined);
  assert.equal(sessionUsing([gimp, clean, { ...clean, home: 'cleanroom' }], 'cleanroom', { id: 'gimp' }), undefined);
  assert.equal(sessionUsing([gimp, clean], '', { id: 'gimp' }), undefined);
});

void test('a meta-app has the home the server named, whatever its name is made of', () => {
  const paint = { id: 'paint', name: '그림판', is_meta_app: true };
  const running = { session_id: '4', app_id: 'paint', home: 'auto-unnamed-1f2e3d4c' };
  const other = { session_id: '5', app_id: 'memo', home: 'auto-memo' };
  assert.equal(sessionUsing([other, running], 'auto-', paint), running);
  assert.equal(sessionUsing([other, { ...running, home: '' }], 'auto-', paint), undefined);
  assert.equal(sessionUsing([running], 'cleanroom', paint), undefined);
  // An application of the same name has the same home.
  const plain = { session_id: '6', app_id: 'paint-app', home: 'auto-paint' };
  assert.equal(sessionUsing([plain], 'auto-paint', { id: 'paint-meta', name: 'Paint', is_meta_app: true }), plain);
});

void test('the list is read anew, but for a tab the click must take', async () => {
  let held: Fields[] = [];
  let reads = 0;
  const look = (fresh: Fields[], takesTab: boolean): Promise<Fields | undefined> => homeInUse(
    'work',
    () => sessionUsing(held, 'work', { id: 'gimp' }),
    () => { reads += 1; held = fresh; return Promise.resolve(); },
    takesTab,
  );
  assert.equal(await look([gimp], false), gimp, 'a session started elsewhere');
  assert.equal(await look([], true), undefined, 'a session stopped elsewhere');
  assert.equal(reads, 2);
  assert.equal(await look([gimp], true), undefined);
  assert.equal(reads, 2, 'the tab waited for the server');
  assert.equal(await homeInUse('cleanroom', () => gimp, () => assert.fail('a cleanroom waited for the server'), false), undefined);
});

void test('a list that cannot be read does not stop the launch', async () => {
  assert.equal(await homeInUse('work', () => undefined, () => Promise.reject(new Error('gone')), false), undefined);
  assert.equal(await homeInUse('work', () => gimp, () => Promise.reject(new Error('gone')), false), gimp);
});

const LANGUAGES = new URL('../src/i18n/', import.meta.url);
for (const file of fs.readdirSync(LANGUAGES)) {
  void test(`${file} has the warning and names the extension's menu as it reads`, () => {
    const words = fields(JSON.parse(fs.readFileSync(new URL(file, LANGUAGES), 'utf8')));
    const warning = fields(fields(words.popup).homeInUse);
    for (const key of ['title', 'message', 'open', 'launch']) assert.ok(warning[key], key);
    for (const name of ['{app}', '{home}']) assert.ok(String(warning.message).includes(name), name);
    const [open, send] = listOf(fields(fields(words.options).dashboard).howToList).map(String);
    // Chrome names the group after the extension, which has one name in every language.
    assert.ok(open.includes('SealSkin Isolation'), open);
    const entry = String(fields(fields(words.background).contextMenu).sendDownload);
    assert.ok(send.includes(entry), `${send} / ${entry}`);
  });
}
