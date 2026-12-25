/**
 * What the web app's streamed downloads run on: the service worker, whose
 * scope the app's own page is not in.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { downloadWorker } from '../src/lib/web-download.ts';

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
  worker.dispatchEvent(new Event('statechange'));
  await looking;
  assert.ok(found === worker);
  Object.assign(registration, { installing: undefined, active: worker });
  assert.ok(Object.is(await downloadWorker(), worker));
  assert.deepEqual(asked, ['/ui/', '/ui/']);
});
