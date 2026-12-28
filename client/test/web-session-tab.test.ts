/**
 * Where the web app takes a session: its own tab, on whichever origin the
 * server serves sessions. The built web app runs on a stand-in page. Runs
 * after `npm run build`.
 * @module
 */
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { test } from 'node:test';

import { fields } from '../src/lib/narrow.ts';
import { settle, standPage } from './stand-page.ts';

const UI = new URL('../dist/ui/', import.meta.url);
assert.ok(fs.existsSync(new URL('index.html', UI)), 'build the client first (npm run build)');
const [, script] = /<script type="module" src="([^"]+)"/.exec(fs.readFileSync(new URL('index.html', UI), 'utf8')) ?? [];

const ID = '0f8fad5b-d9cb-469f-a165-70867728950e';
const PATH = `/${ID}/?access_token=t`;
const ELSEWHERE = `https://pages.example.com/${ID}/`;

/**
 * Open the web app where the server serves sessions as its status says, then
 * a session and an address of another site.
 * @param names The status's fields on where sessions open.
 * @param listed The session as the list of running ones has it, opened from there; none for one just launched.
 * @param reached Whether the browser reaches the names.
 * @returns The addresses the web app took its own tab to, those it opened a tab at, and why the session did not open.
 */
async function openedWith(names: object, listed?: object, reached = true) {
  const went: string[] = [];
  const opened: string[] = [];
  standPage('index.html', {});
  const kept = new Map<string, string>();
  Object.assign(location, { hostname: 'seal.example.org', port: '', hash: '', assign: (url: string) => { went.push(url); } });
  Object.assign(globalThis, window, {
    window: globalThis, history: { pushState() {}, replaceState() {} }, open: (url: string) => { opened.push(url); return null; },
    localStorage: { getItem: (key: string) => kept.get(key) ?? null, setItem: (key: string, value: string) => kept.set(key, value), removeItem: (key: string) => kept.delete(key) },
    fetch: async (url: string) => new Response(url.endsWith('/sealskin-origin') ? (reached ? 'sealskin' : 'another server') : JSON.stringify({ username: 'ada', via: 'root', settings: {}, session_isolation: true, session_domain: '', session_host: '', ...names })),
  });
  await import(`${new URL(script, UI).href}?${new URLSearchParams(Object.entries({ ...names, ...listed, reached }).map(([key, value]) => [key, String(value)]))}`);
  await settle();
  const { handleMessage } = window;
  assert.ok(handleMessage);
  const call = (type: string, payload: object) => new Promise<unknown>((resolve) => { handleMessage({ type, payload }, {}, resolve); });
  const session = listed ? ['focusOrCreateTab', { session: { session_id: ID, session_url: PATH, ...listed } }] as const : ['createTabAndTrack', { sessionId: ID, session_url: PATH }] as const;
  let refused: unknown;
  for (const [type, payload] of [session, ['openExternal', { url: ELSEWHERE }]] as const) {
    const answer = fields(await call(type, payload));
    if (!answer.success) refused = answer.error;
  }
  return { went, opened, refused };
}

void test('a session takes the web app\'s tab on any origin the server serves it on, and no other address does', async () => {
  const { error, warn } = console;
  // The stand-in page has no address to load a language file from, so the web app says its keys.
  Object.assign(console, { error() {}, warn() {} });
  try {
    for (const [names, origin] of [
      [{ session_isolation: false }, 'https://seal.example.org'],
      [{ session_domain: 'example.org' }, `https://${ID}.example.org`],
      [{ session_host: 'sessions.example.org' }, 'https://sessions.example.org'],
    ] as const) {
      assert.deepEqual(await openedWith(names), { went: [origin + PATH], opened: [ELSEWHERE], refused: undefined });
    }
    // A running session stays where it was started for, though isolation was turned off since.
    for (const [listed, origin] of [
      [{ own_origin: true }, `https://${ID}.seal.example.org`],
      [{ own_origin: false }, 'https://seal.example.org'],
    ] as const) {
      assert.deepEqual(await openedWith({ session_isolation: false }, listed), { went: [origin + PATH], opened: [ELSEWHERE], refused: undefined });
    }
    const unreached = { went: [], opened: [ELSEWHERE] };
    assert.deepEqual(await openedWith({ session_isolation: false }, { own_origin: true }, false), { ...unreached, refused: 'oldSessionOrigin' });
    assert.deepEqual(await openedWith({ session_isolation: true }, { own_origin: true }, false), { ...unreached, refused: 'noSessionOrigin' });
  } finally {
    Object.assign(console, { error, warn });
  }
});
