/**
 * The tabs the web app launches sessions in: the one of a session that ends
 * closes with it, and one the user closed is let go.
 * @module
 */
import assert from 'node:assert/strict';
import { before, test } from 'node:test';
import v8 from 'node:v8';
import vm from 'node:vm';

import { fields } from '../src/lib/narrow.ts';

const ORIGIN = 'https://seal.example.org';
const SESSION = '0f8fad5b-d9cb-469f-a165-70867728950e';

/** A tab of the browser, as the page that opened it holds it. */
class Tab {
  closed = false;
  opener: unknown = null;
  close(): void { this.closed = true; }
}
let opened: Tab[] = [];

/** A stand-in for the frame, of which the host reads the window alone. */
function frame(stand: { contentWindow: object }): HTMLIFrameElement;
function frame(stand: unknown): unknown { return stand; }

/** Whether a value is what V8 collects its garbage with. */
const isCall = (value: unknown): value is () => void => typeof value === 'function';

before(() => {
  const window = { open: () => { const tab = new Tab(); opened.push(tab); return tab; }, addEventListener() {} };
  Object.assign(globalThis, { window, location: { origin: ORIGIN, href: `${ORIGIN}/`, hostname: 'seal.example.org', port: '' } });
  Object.defineProperty(window, 'chrome', { set(value: unknown) { Object.assign(globalThis, { chrome: value }); } });
});

void test('the tab a launch took to its session closes when the session is ended from the app', async () => {
  const { adoptLaunchTab, closeSessionTab, openLaunchTab } = await import('../src/ui/web-polyfill.ts');
  const { createHost } = await import('../src/lib/host-bridge.ts');
  let post: (event: object) => void = () => {};
  Object.assign(window, { addEventListener(_type: string, listener: (event: object) => void) { post = listener; } });
  const contentWindow = { postMessage() {} };
  const asked: unknown[] = [];
  const host = createHost({
    shell: 'web', iframe: frame({ contentWindow }), openPage() {}, adoptLaunch: adoptLaunchTab, closeTab: closeSessionTab,
    transport: ({ type, payload }) => { asked.push([type, fields(payload).sessionId, opened[0].closed]); return Promise.resolve({ success: true, data: {} }); },
  });
  host.setExpectedOrigin(ORIGIN);
  let id = 0;
  const say = (type: string, payload: object): void => { post({ data: { sealskin: 1, id: ++id, type, payload }, source: contentWindow, origin: ORIGIN }); };
  say('hello', { bridge: 1 });
  assert.ok(openLaunchTab('launch', 'launching.html'));
  say('openSession', { sessionId: SESSION, sessionUrl: `/${SESSION}/`, launchId: 'launch' });
  assert.equal(opened[0].closed, false);
  say('closeSession', { sessionId: SESSION });
  await new Promise((resolve) => { setImmediate(resolve); });
  assert.deepEqual(asked, [['closeSession', SESSION, true]]);
});

void test('a tab the user closed is let go, of a session and of a launch that failed', async () => {
  const { adoptLaunchTab, openLaunchTab } = await import('../src/ui/web-polyfill.ts');
  v8.setFlagsFromString('--expose-gc');
  const collect: unknown = vm.runInNewContext('gc');
  assert.ok(isCall(collect));
  opened = [];
  openLaunchTab('ran', 'launching.html');
  adoptLaunchTab('ran', SESSION);
  openLaunchTab('failed', 'launching.html');
  const held = opened.map((tab) => { tab.close(); return new WeakRef(tab); });
  opened = [];
  openLaunchTab('next', 'launching.html');
  await new Promise((resolve) => { setTimeout(resolve, 10); });
  collect();
  assert.deepEqual(held.map((tab) => tab.deref()?.closed), [undefined, undefined]);
});
