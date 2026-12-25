/**
 * What the web app's streamed downloads run on: the service worker, whose
 * scope the app's own page is not in, and a frame for each.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { openPage } from './page-dom.ts';

// The page's stand-in events are no events to Node's own targets.
const NativeEvent = Event;
const page = openPage('home.html', {});
const { downloadFrame, downloadWorker } = await import('../src/lib/web-download.ts');
const frames = (): string[] => page.find('iframe').map((frame) => frame.src);

void test('a download’s frame goes once its file has ended, and not before the browser took it up', (context) => {
  context.mock.timers.enable({ apis: ['setTimeout'] });
  const [short, long] = [downloadFrame('/ui/download/short'), downloadFrame('/ui/download/long')];
  short();
  assert.deepEqual(frames(), ['/ui/download/short', '/ui/download/long']);
  context.mock.timers.tick(30_000);
  assert.deepEqual(frames(), ['/ui/download/long']);
  context.mock.timers.tick(3_600_000);
  assert.deepEqual(frames(), ['/ui/download/long'], 'a file still arriving keeps its frame');
  long();
  long();
  context.mock.timers.tick(30_000);
  assert.deepEqual(frames(), []);
});

void test('the worker is found from a page it does not answer for, and once it runs', async () => {
  const worker = Object.assign(new EventTarget(), { state: 'installing' });
  const registration: Record<string, unknown> = { installing: worker };
  const asked: string[] = [];
  // As in a browser, `ready` waits for a worker of this page's own.
  const serviceWorker = { ready: new Promise(() => {}), getRegistration: async (scope: string) => { asked.push(scope); return registration; } };
  Object.defineProperty(globalThis, 'navigator', { value: { serviceWorker }, configurable: true });
  let found: unknown;
  const looking = downloadWorker().then((active) => { found = active; });
  await new Promise((resolve) => { setTimeout(resolve, 10); });
  assert.equal(found, undefined);
  worker.state = 'activated';
  worker.dispatchEvent(new NativeEvent('statechange'));
  await looking;
  assert.ok(found === worker);
  Object.assign(registration, { installing: undefined, active: worker });
  assert.ok(Object.is(await downloadWorker(), worker));
  assert.deepEqual(asked, ['/ui/', '/ui/']);
});
