/**
 * The connection page the shells bundle, on a stand-in document and host.
 * Runs after `npm run build`.
 * @module
 */
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { test } from 'node:test';

import { fields } from '../src/lib/narrow.ts';
import { Stand, settle, standPage } from './stand-page.ts';

const PAGE = fs.readFileSync(new URL('../src/shell/connect.html', import.meta.url), 'utf8');

/** What the host was asked, by type, and how it answers one: a throw refuses it. */
const asked: { type: string; payload: Record<string, unknown> }[] = [];
let answer: (type: string, payload: Record<string, unknown>) => unknown = () => ({});
const focused: string[] = [];
const scrolled: string[] = [];

const { element } = standPage('../shell/connect.html', {});
/** The name of an element, by which the page's own are told apart. */
const nameOf = (stand: Stand): string => ['status', 'key-config-view', 'simple-config-view', 'advanced-config-view', 'connected-view'].find((id) => element(id) === stand) ?? stand.tagName;
Object.assign(Stand.prototype, {
  scrollIntoView(this: Stand) { scrolled.push(nameOf(this)); },
  focus(this: Stand) { focused.push(nameOf(this)); },
  select() {},
});
let answered: (event: object) => void = () => {};
let start: () => void = () => {};
const parent = {
  postMessage(message: unknown) {
    const { sealskin, id, type, payload } = fields(message);
    void (async () => {
      await Promise.resolve();
      let reply: object;
      try {
        const given = fields(payload);
        if (type !== 'hello') asked.push({ type: String(type), payload: structuredClone(given) });
        reply = { ok: true, data: type === 'hello' ? { shell: 'extension', locale: 'en', capabilities: {}, config: null } : await answer(String(type), given) };
      } catch (error) {
        reply = { ok: false, error: error instanceof Error ? error.message : String(error) };
      }
      answered({ data: { sealskin, id, ...reply }, source: parent, origin: 'https://seal.example.org' });
    })();
  },
};
Object.assign(globalThis, { window: { parent, addEventListener(_type: string, listener: (event: object) => void) { answered = listener; } } });
Object.assign(document, { addEventListener(_type: string, listener: () => void) { start = listener; } });

const WORKING = { serverIp: 'seal.example.org', apiPort: '8000', sessionPort: '8443', username: 'ada', clientPrivateKey: 'PEM', serverPublicKey: 'PEM' };

/** Open the page over a stored connection. */
async function open(stored: object | null): Promise<void> {
  answer = (type) => (type === 'getConnectConfig' ? { config: stored, pendingConfig: null } : {});
  await import('../src/shell/connect.ts');
  start();
  await settle(60);
  for (const list of [asked, focused, scrolled]) list.length = 0;
}

void test('every button of the page reads in the language of the user', () => {
  const bare = [...PAGE.matchAll(/<button\b([^>]*)>\s*([^<\s][^<]*)/g)].filter(([, attributes]) => !attributes.includes('data-i18n="')).map(([, , text]) => text);
  assert.deepEqual(bare, []);
});

void test('what became of a login is brought into view, and the focus follows a card that gives way', async () => {
  await open(WORKING);
  assert.ok(!PAGE.includes('id="status" class="status" hidden'), 'a screen reader knows the status before it speaks');
  Stand.focused = element('edit-connection');
  element('connected-view').contains = () => true;
  element('edit-connection').send('click');
  element('connected-view').contains = () => false;
  assert.equal(element('advanced-config-view').hidden, false);
  assert.deepEqual(focused, ['H3']);
  answer = (type) => { if (type === 'secureFetch') throw new Error('Could not connect'); return {}; };
  element('login').send('click');
  await settle(60);
  assert.equal(element('status').textContent, 'options.status.loginFailed');
  assert.equal(scrolled.at(-1), 'status');
});

void test('a key the server refuses leaves the connection that worked', async () => {
  await open(WORKING);
  answer = (type) => { if (type === 'secureFetch') throw new Error('HTTP error! status: 401 - {"detail":"unknown"}'); return {}; };
  element('applicationKey').value = 'ssk_aa_bb@seal.example.org:8443';
  element('connectKey').send('click');
  await settle(60);
  const saved = asked.filter(({ type }) => type === 'saveConfig').map(({ payload }) => fields(payload.config));
  assert.equal(saved[0].applicationKey, 'ssk_aa_bb');
  assert.deepEqual(saved.at(-1), WORKING);
  assert.ok(!asked.some(({ type }) => type === 'storageRemove'), 'nor is the draft of another lost');
});

void test('a second click while a login is under way starts no other', async () => {
  await open(null);
  answer = async (type) => { if (type === 'secureFetch') await settle(40); return { username: 'ada', settings: {} }; };
  element('applicationKey').value = 'ssk_aa_bb@seal.example.org:8443';
  element('connectKey').send('click');
  await settle(20);
  element('connectKey').send('click');
  await settle(120);
  assert.deepEqual(asked.map(({ type }) => type), ['saveConfig', 'secureFetch', 'saveConfig', 'storageRemove', 'openPage']);
});

void test('a corrected key takes the place of one whose server does not answer', async () => {
  await open(WORKING);
  let first: (value: object) => void = () => {};
  answer = (type) => {
    if (type !== 'secureFetch') return {};
    const address = fields(asked.findLast((call) => call.type === 'saveConfig')?.payload.config).serverIp;
    return address === 'silent.example.org' ? new Promise((resolve) => { first = resolve; }) : { username: 'ada', settings: {} };
  };
  element('applicationKey').value = 'ssk_aa_bb@silent.example.org';
  element('connectKey').send('click');
  await settle(30);
  element('applicationKey').value = 'ssk_aa_bb@seal.example.org';
  element('connectKey').send('click');
  await settle(60);
  first({ username: 'eve', settings: {} });
  await settle(30);
  const saved = asked.filter(({ type }) => type === 'saveConfig').map(({ payload }) => [fields(payload.config).serverIp, fields(payload.config).username, payload.trial]);
  assert.deepEqual(saved, [['silent.example.org', undefined, true], ['seal.example.org', undefined, true], ['seal.example.org', 'ada', undefined]]);
});
