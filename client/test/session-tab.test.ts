/**
 * Where the shells open a session a page launched: on the origin the server
 * says serves it. The page's half runs against a stand-in host frame, and the
 * built background on a stand-in `chrome`, the extension's own and the app's
 * polyfill. Runs after `npm run build`.
 * @module
 */
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { test } from 'node:test';
import vm from 'node:vm';

import { fields, isRecord } from '../src/lib/narrow.ts';
import { sessionsOutOfReach } from '../src/lib/session-origin.ts';
import { installPolyfill } from '../src/shell/polyfill.ts';

const BACKGROUND = new URL('../dist/extension/background.js', import.meta.url);
assert.ok(fs.existsSync(BACKGROUND), 'build the client first (npm run build)');

const ID = '0f8fad5b-d9cb-469f-a165-70867728950e';
const PATH = `/${ID}/?access_token=t`;
const OWN = `https://${ID}.seal.example.org:8443${PATH}`;
const SHARED = `https://seal.example.org:8443${PATH}`;
const session = { session_id: ID, session_url: PATH, own_origin: true };

type Listener = (request: unknown, sender: unknown, respond: (answer: unknown) => void) => unknown;

/**
 * Run the background in a shell connected to a server.
 * @param options The shell.
 * @param options.server The server's address.
 * @param options.app Whether it is the mobile app, whose tabs are out of its reach.
 * @returns The addresses opened, and a call of the background.
 */
function shell({ server = 'seal.example.org', app = false } = {}) {
  const opened: string[] = [];
  const stored: Record<string, unknown> = { sealskinConfig: { serverIp: server, sessionPort: 8443 } };
  let listener: Listener = () => assert.fail('no listener');
  let chrome: unknown;
  let window: Record<string, unknown> = {};
  if (app) {
    const kept = new Map(Object.entries(stored).map(([key, value]) => [key, JSON.stringify(value)]));
    const localStorage = { getItem: (key: string) => kept.get(key) ?? null, setItem: (key: string, value: string) => kept.set(key, value), removeItem: (key: string) => kept.delete(key) };
    Object.assign(globalThis, { window, localStorage });
    installPolyfill({ openExternal: async (url) => { opened.push(url); }, openPopup() {} });
    chrome = window.chrome;
  } else {
    chrome = {
      runtime: { onMessage: { addListener(added: Listener) { listener = added; } } },
      storage: {
        local: {
          get: async (keys: string | string[]) => Object.fromEntries([keys].flat().filter((key) => key in stored).map((key) => [key, stored[key]])),
          set: async (items: object) => { Object.assign(stored, items); },
        },
        onChanged: { addListener() {} },
      },
      tabs: { create: async ({ url }: { url: string }) => ({ id: opened.push(url) }), update: async (id: number) => ({ id }) },
    };
  }
  const context: Record<string, unknown> = {
    chrome, console, crypto, URL, AbortSignal, setTimeout, clearTimeout, setInterval, clearInterval, TextEncoder, TextDecoder, navigator: { userAgent: '' },
    fetch: async (url: string) => {
      const { hostname, pathname } = new URL(url);
      if (pathname !== '/sealskin-origin' || !hostname.endsWith('.seal.example.org')) throw new TypeError('Failed to fetch');
      return new Response('sealskin');
    },
  };
  if (!app) window = context;
  Object.assign(context, { window, self: window });
  vm.runInNewContext(fs.readFileSync(BACKGROUND, 'utf8'), context);
  if (app) {
    const { handleMessage } = window;
    assert.ok(typeof handleMessage === 'function');
    listener = (...call) => { Reflect.apply(handleMessage, null, call); };
  }
  const call = (type: string, payload: object) => new Promise<unknown>((resolve) => { listener({ type, payload }, {}, resolve); });
  return { opened, call };
}

const succeeded = (answer: unknown): boolean => isRecord(answer) && answer.success === true;

void test('a page asks for a launch as for a listed session where only an origin apart serves it', async () => {
  const asked: Record<string, unknown>[] = [];
  let answered: (event: object) => void = () => {};
  const parent = {
    postMessage(message: unknown) {
      const { sealskin, id, type, payload } = fields(message);
      if (type !== 'hello') asked.push({ type, payload });
      queueMicrotask(() => { answered({ data: { sealskin, id, ok: true, data: {} }, source: parent, origin: 'https://localhost' }); });
    },
  };
  const window = { parent, addEventListener(_type: string, listener: (event: object) => void) { answered = listener; } };
  Object.assign(globalThis, { window, location: { origin: 'https://seal.example.org:8443', pathname: '/companion/ui/popup.html' } });
  const { bridge } = await import('../src/lib/bridge.ts');
  await bridge.openSession(session);
  // A key file's launch, and one an older server answers.
  await bridge.openSession({ ...session, own_origin: false });
  await bridge.openSession({ session_id: ID, session_url: PATH });
  const shared = { type: 'openSession', payload: { sessionId: ID, sessionUrl: PATH } };
  assert.deepEqual(asked, [{ type: 'focusSession', payload: { session } }, shared, shared]);
});

for (const app of [false, true]) {
  const kind = app ? 'the app' : 'the extension';
  void test(`${kind} opens each session on the origin that serves it`, async () => {
    const { opened, call } = shell({ app });
    assert.ok(succeeded(await call('createTabAndTrack', { sessionId: ID, session_url: PATH })));
    assert.deepEqual(opened, [SHARED]);
    const own = shell({ app });
    assert.ok(succeeded(await own.call('focusOrCreateTab', { session })));
    assert.deepEqual(own.opened, [OWN]);
  });

  void test(`${kind} says so where the server's address can have no names under it`, async () => {
    const { opened, call } = shell({ app, server: '192.0.2.7' });
    assert.equal(fields(await call('focusOrCreateTab', { session })).error, 'noSessionOrigin');
    assert.deepEqual(opened, []);
  });
}

void test('a launch is refused beforehand where its session could not be opened', () => {
  const status = { session_isolation: true, session_domain: '', session_host: '', via: 'application' };
  assert.equal(sessionsOutOfReach('192.0.2.7', status), true);
  assert.equal(sessionsOutOfReach('2001:db8::7', status), true);
  assert.equal(sessionsOutOfReach('seal.example.org', status), false);
  assert.equal(sessionsOutOfReach('192.0.2.7', { ...status, via: 'key' }), false);
  assert.equal(sessionsOutOfReach('192.0.2.7', { ...status, session_isolation: false }), false);
  assert.equal(sessionsOutOfReach('192.0.2.7', { ...status, session_domain: 'example.org' }), false);
  assert.equal(sessionsOutOfReach('192.0.2.7', { ...status, session_host: 'sessions.example.org' }), false);
});

void test('the extension returns to the tab of a session, and the app opens it at an address made anew', async () => {
  for (const [app, expected] of [[false, [SHARED]], [true, [SHARED, OWN]]] as const) {
    const { opened, call } = shell({ app });
    await call('createTabAndTrack', { sessionId: ID, session_url: PATH });
    assert.ok(succeeded(await call('focusOrCreateTab', { session })));
    assert.deepEqual(opened, expected);
  }
});
