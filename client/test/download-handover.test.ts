/**
 * The way of a file from the file manager to the browser's downloads: the web
 * app hands its service worker the stream, and a frame asks for it. The built
 * web app and its worker run on a stand-in page, where the worker takes a
 * message when the test has it do so. Runs after `npm run build`.
 * @module
 */
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { beforeEach, test } from 'node:test';
import vm from 'node:vm';

import { fields } from '../src/lib/narrow.ts';
import { settle, standPage } from './stand-page.ts';

const UI = new URL('../dist/ui/', import.meta.url);
assert.ok(fs.existsSync(new URL('index.html', UI)), 'build the client first (npm run build)');
const [, script] = /<script type="module" src="([^"]+)"/.exec(fs.readFileSync(new URL('index.html', UI), 'utf8')) ?? [];

const ORIGIN = 'https://seal.example.org';
const FILES: Record<string, string> = { '/a.txt': 'first', '/b.txt': 'second' };

type Listener = (event: object) => void;
const none: Listener = () => {};

/** What the service worker listens to. */
const worker = new Map<string, Listener>();
class ServiceWorkerGlobalScope {}
const self = Object.assign(new ServiceWorkerGlobalScope(), {
  addEventListener: (type: string, listener: Listener) => { worker.set(type, listener); },
  location: { origin: ORIGIN }, registration: { scope: `${ORIGIN}/ui/` },
});
vm.runInNewContext(fs.readFileSync(new URL('sw.js', UI), 'utf8'), { self, ServiceWorkerGlobalScope, ReadableStream, Response, URL });

/** The messages the worker has yet to take. */
const waiting: object[] = [];
const take = (): void => { for (const event of waiting.splice(0)) worker.get('message')?.(event); };
const active = { postMessage(data: unknown, items: unknown[] = []) { waiting.push({ data, origin: ORIGIN, ports: items.filter((item) => item instanceof MessagePort) }); } };
const registration = async (): Promise<object> => ({ active });

/** The frames of the page, each with the worker's answer to it; undefined where the request goes on to the server, which knows no such address. */
const frames = new Map<object, Response | undefined>();
function ask(frame: { src: string }): void {
  frames.set(frame, undefined);
  worker.get('fetch')?.({ request: { method: 'GET', url: new URL(frame.src, ORIGIN).href }, respondWith: (answer: Response) => { frames.set(frame, answer); } });
}

/** What the framed file manager is answered, by its request's number. */
const answers = new Map<unknown, (answer: object) => void>();
const manager = { postMessage(message: unknown) { const { id, ok, error } = fields(message); answers.get(id)?.(ok ? { ok } : { ok, error }); }, location: { replace() {} } };
let hear = none;
let asked = 0;
/** Click a file in the file manager. */
const download = (path: string): Promise<object> => new Promise((resolve) => {
  answers.set(++asked, resolve);
  hear({ data: { sealskin: 1, id: asked, type: 'downloadFile', payload: { home: 'work', path, filename: path.slice(1) } }, source: manager, origin: ORIGIN });
});

/** How many of the next chunks a proxy answers for in place of the server. */
let refusals = 0;
const { element } = standPage('index.html', {});
const kept = new Map<string, string>();
Object.assign(element('app-frame'), { contentWindow: manager });
Object.assign(document.body, { append: (frame: { src: string }) => { ask(Object.assign(frame, { remove: () => { frames.delete(frame); } })); } });
Object.assign(location, { hostname: 'seal.example.org', port: '', hash: '' });
Object.defineProperty(globalThis, 'navigator', { configurable: true, value: { language: 'en', serviceWorker: { register: registration, getRegistration: registration } } });
Object.assign(globalThis, window, {
  window: globalThis, history: { pushState() {}, replaceState() {} },
  localStorage: { getItem: (key: string) => kept.get(key) ?? null, setItem: (key: string, value: string) => kept.set(key, value), removeItem: (key: string) => kept.delete(key) },
  addEventListener: (type: string, listener: Listener) => { if (type === 'message') hear = listener; },
  fetch: async (url: string) => {
    const path = new URL(url, ORIGIN).searchParams.get('path');
    if (path && refusals-- > 0) return new Response('', { status: 502 });
    return Response.json(path ? { chunk_data_b64: btoa(FILES[path]), is_last_chunk: true } : { username: 'ada', via: 'root', settings: {} });
  },
});
const { error, warn } = console;
// The stand-in page has no address to load a language file from, so the web app says its keys.
Object.assign(console, { error() {}, warn() {} });
await import(new URL(script, UI).href);
await settle();
Object.assign(console, { error, warn });

beforeEach(() => { waiting.length = 0; frames.clear(); refusals = 0; });

void test('a file is asked for once the worker holds it, however late it takes the message', async (context) => {
  context.mock.timers.enable({ apis: ['setTimeout'] });
  const clicked = [download('/a.txt'), download('/b.txt')];
  // As long as the browser starts the worker: both files are here meanwhile.
  await turns();
  take();
  assert.deepEqual(await Promise.all(clicked), [{ ok: true }, { ok: true }]);
  const [first, second] = frames.values();
  assert.ok(first && second, 'a request went on to the server');
  assert.match(String(first.headers.get('Content-Disposition')), /a\.txt/);
  assert.equal(await first.text(), 'first');
  await second.body?.cancel();
  await turns();
  context.mock.timers.tick(30_000);
  assert.equal(frames.size, 0, 'the frames go, of a file that was saved and of one that was canceled');
});

void test('where the worker does not answer, the file manager is told to do without it', async (context) => {
  context.mock.timers.enable({ apis: ['setTimeout'] });
  const clicked = download('/a.txt');
  await turns();
  context.mock.timers.tick(3000);
  assert.deepEqual(await clicked, { ok: false, error: 'no-stream-worker' });
  assert.equal(frames.size, 0);
});

void test('a proxy that finds no server for a moment does not end a download, and the file manager is told of one that failed', async (context) => {
  context.mock.timers.enable({ apis: ['setTimeout'] });
  refusals = 1;
  const saved = download('/a.txt');
  await turns();
  take();
  await turns();
  context.mock.timers.tick(1000);
  assert.deepEqual(await saved, { ok: true });
  assert.equal(await [...frames.values()][0]?.text(), 'first');

  refusals = Infinity;
  const lost = download('/b.txt');
  for (const pause of [1000, 2000, 3000, 4000]) {
    await turns();
    take();
    context.mock.timers.tick(pause);
  }
  assert.deepEqual(await lost, { ok: false, error: 'HTTP error! status: 502 - ' });
});

/** Let everything run that waits for no timer. */
async function turns(): Promise<void> {
  for (let i = 0; i < 20; i++) await new Promise((resolve) => { setImmediate(resolve); });
}
