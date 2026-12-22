/**
 * The extension's background stays awake while it answers a message, and only
 * then: a browser ends one with no activity for 30 s, whatever it waits for.
 * Runs after `npm run build`.
 * @module
 */
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { mock, test } from 'node:test';
import vm from 'node:vm';

const BACKGROUND = new URL('../dist/extension/background.js', import.meta.url);
assert.ok(fs.existsSync(BACKGROUND), 'build the client first (npm run build)');

type Listener = (request: unknown, sender: unknown, respond: (answer: unknown) => void) => unknown;

/** Let what is settled run on. */
const turn = (): Promise<void> => new Promise((resolve) => { setImmediate(resolve); });

void test('the background is active every 20 s until its last pending answer, and not after', async () => {
  mock.timers.enable({ apis: ['setInterval'] });
  let calls = 0;
  const reads: (() => void)[] = [];
  const listeners: Listener[] = [];
  const context: Record<string, unknown> = {
    chrome: {
      runtime: { onMessage: { addListener: (added: Listener) => { listeners.push(added); } }, getPlatformInfo: async () => { calls += 1; } },
      // An answer waits for the storage, here for as long as the test holds it.
      storage: { local: { get: () => new Promise((resolve) => { reads.push(() => { resolve({}); }); }) }, onChanged: { addListener() {} } },
    },
    console, crypto, URL, setTimeout, clearTimeout, setInterval, clearInterval, TextEncoder, TextDecoder, navigator: { userAgent: '' },
  };
  Object.assign(context, { window: context, self: context });
  vm.runInNewContext(fs.readFileSync(BACKGROUND, 'utf8'), context);
  await turn();
  reads.length = 0;
  let answers = 0;
  const ask = (): void => { listeners[0]({ type: 'storageGet', payload: { keys: ['simple_launch_profile'] } }, {}, () => { answers += 1; }); };

  mock.timers.tick(60000);
  assert.equal(calls, 0, 'nothing pending');
  ask();
  ask();
  await turn();
  mock.timers.tick(60000);
  assert.equal(calls, 3);
  reads[0]();
  await turn();
  mock.timers.tick(20000);
  assert.deepEqual([answers, calls], [1, 4], 'one answer still pending');
  reads[1]();
  await turn();
  mock.timers.tick(60000);
  assert.deepEqual([answers, calls], [2, 4]);
  mock.timers.reset();
});
