/**
 * The bridge across the pages one frame shows in turn: an answer that comes
 * after its page is gone reaches no request of the next page.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { fields } from '../src/lib/narrow.ts';

const ORIGIN = 'https://seal.example.org';
type Sent = Record<string, unknown>;

/** A stand-in for the frame, of which the host reads the window alone. */
function frame(stand: { contentWindow: object }): HTMLIFrameElement;
function frame(stand: unknown): unknown {
  return stand;
}

void test('the host answers no page with what the page before it asked', async () => {
  const sent: Sent[] = [];
  const contentWindow = { postMessage: (message: unknown) => { sent.push(fields(message)); } };
  let post: (event: object) => void = () => {};
  Object.assign(globalThis, { window: { addEventListener(_type: string, listener: (event: object) => void) { post = listener; } }, location: { origin: ORIGIN } });
  const { createHost } = await import('../src/lib/host-bridge.ts');
  const answers = new Map<string, (data: unknown) => void>();
  const host = createHost({
    shell: 'web', iframe: frame({ contentWindow }), openPage() {},
    transport: ({ type, payload }) => (type === 'secureFetch'
      ? new Promise((resolve) => { answers.set(String(fields(payload).url), (data) => { resolve({ success: true, data }); }); })
      : Promise.resolve({ success: true, data: null })),
  });
  host.setExpectedOrigin(ORIGIN);
  const turn = (): Promise<void> => new Promise((resolve) => { setImmediate(resolve); });
  const say = async (id: number, type: string, payload: object = {}): Promise<void> => {
    post({ data: { sealskin: 1, id, type, payload }, source: contentWindow, origin: ORIGIN });
    await turn();
  };
  const settle = async (url: string, data: unknown): Promise<void> => {
    const answer = answers.get(url);
    assert.ok(answer, `${url} was asked for`);
    answer(data);
    await turn();
  };

  await say(1, 'hello', { bridge: 1 });
  await say(2, 'secureFetch', { url: '/api/sessions' });
  // The frame turns to another page, which counts its requests anew, as those of 0.5.3 do.
  await say(1, 'hello', { bridge: 1 });
  await say(2, 'secureFetch', { url: '/api/homedirs' });
  sent.length = 0;
  await settle('/api/sessions', ['a session']);
  assert.deepEqual(sent, []);
  await settle('/api/homedirs', ['a home']);
  assert.deepEqual(sent.map(({ id, ok, data }) => ({ id, ok, data })), [{ id: 2, ok: true, data: ['a home'] }]);
});

void test('a page counts its requests from where no page before it did', async () => {
  const ids: unknown[] = [];
  let answered: (event: object) => void = () => {};
  const parent = {
    postMessage(message: unknown) {
      const { id } = fields(message);
      ids.push(id);
      queueMicrotask(() => { answered({ data: { sealskin: 1, id, ok: true, data: {} }, source: parent, origin: ORIGIN }); });
    },
  };
  const window = { parent, addEventListener(_type: string, listener: (event: object) => void) { answered = listener; } };
  Object.assign(globalThis, { window, location: { origin: ORIGIN, pathname: '/ui/home.html' } });
  const before = Date.now();
  const { bridge } = await import('../src/lib/bridge.ts');
  await bridge.hello();
  assert.ok(Number(ids[0]) >= before);
});
