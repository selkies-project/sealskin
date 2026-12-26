/**
 * What the extension's background asks a server over: HTTPS from its service
 * worker, a page of the extension where Chrome refuses the worker a
 * certificate the user accepted, and plain HTTP, which Firefox never takes.
 * Runs after `npm run build`.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { arrayBufferToBase64 } from '../src/lib/crypto-utils.ts';
import { answerWorker } from '../src/lib/page-fetch.ts';
import { StandBrowser } from './stand-background.ts';

const KEYED = { serverIp: 'seal.example.org', sessionPort: '8443', username: 'ada', applicationKey: 'ssk_aa_bb' };
const ASK = { url: '/api/sessions', options: { method: 'POST', body: '{"a":1}' } };

/** What a page asked for, by its id. */
const asked: [string, string, unknown][] = [];
let asking = '';
/** What a page's own requests come to. */
let reaches = async (): Promise<Response> => Response.json({ taken: true });
Object.assign(globalThis, { fetch: (url: string, init?: RequestInit) => { asked.push([asking, url, init?.body]); return reaches(); } });
let hear: (event: object) => void = () => {};
Object.defineProperty(globalThis, 'navigator', { configurable: true, value: {} });
// As in Firefox's extension pages, which have none: the page starts all the same.
answerWorker();
Object.defineProperty(globalThis, 'navigator', { value: { serviceWorker: { addEventListener: (_type: string, listener: typeof hear) => { hear = listener; }, startMessages() {} } } });
answerWorker();

/** A page that is open, or one that closes on the message it is sent. */
function page(browser: () => StandBrowser, id: string, path: string, closes = false): WorkerClient {
  return {
    id,
    url: `chrome-extension://sealskin${path}`,
    postMessage(data, ports) {
      asking = id;
      if (closes) browser().pages = browser().pages.filter((open) => open.id !== id);
      else hear({ data, ports });
    },
  };
}

void test('one page makes the request the worker\'s certificate check refuses, and a page that closed is passed over', async () => {
  const browser: StandBrowser = new StandBrowser({ local: { sealskinConfig: KEYED } });
  const own = (): StandBrowser => browser;
  browser.pages = [page(own, 'files', '/connect.html'), page(own, 'popup', '/popup.html', true), page(own, 'first', '/host.html'), page(own, 'second', '/options.html')];
  asked.length = 0;
  assert.deepEqual(await browser.call('secureFetch', ASK), { success: true, data: { taken: true } });
  assert.deepEqual(asked, [['first', 'https://seal.example.org:8443/companion/api/sessions', '{"a":1}']]);
  reaches = async () => new Response(null, { status: 204 });
  assert.deepEqual(await browser.call('secureFetch', ASK), { success: true, data: null });
  reaches = async () => new Response('no', { status: 403 });
  assert.match(String((await browser.call('secureFetch', ASK)).error), /status: 403 - no/);
});

/** A server's side of the first handshake version, which is enough to have a session. */
async function handshakes(): Promise<{ pem: string; answer: (url: string) => Promise<Response> }> {
  const { subtle } = crypto;
  const pair = await subtle.generateKey({ name: 'RSA-PSS', modulusLength: 2048, publicExponent: new Uint8Array([1, 0, 1]), hash: 'SHA-256' }, true, ['sign', 'verify']);
  const pem = `-----BEGIN PUBLIC KEY-----\n${arrayBufferToBase64(await subtle.exportKey('spki', pair.publicKey))}\n-----END PUBLIC KEY-----`;
  const answer = async (url: string): Promise<Response> => {
    if (url.endsWith('/exchange')) return Response.json({ session_id: 's' });
    if (!url.endsWith('/initiate')) return Response.json({});
    const nonce = crypto.getRandomValues(new Uint8Array(32));
    return Response.json({ nonce: arrayBufferToBase64(nonce.buffer), signature: arrayBufferToBase64(await subtle.sign({ name: 'RSA-PSS', saltLength: 32 }, pair.privateKey, nonce)) });
  };
  return { pem, answer };
}
const { pem, answer } = await handshakes();
const FILE = { serverIp: 'seal.example.org', apiPort: '8000', sessionPort: '8443', username: 'ada', clientPrivateKey: 'PEM', serverPublicKey: pem };
const refuse = async (): Promise<Response> => { throw new TypeError('Failed to fetch'); };
const base = async (browser: StandBrowser): Promise<unknown> => { const { data, error } = await browser.call('getUiBase'); return data ?? error; };

void test('the pages leave plain HTTP once the certificate is accepted', async () => {
  let accepted = false;
  const browser = new StandBrowser({ local: { sealskinConfig: FILE }, fetch: (url) => (accepted || url.startsWith('http:') ? answer(url) : refuse()) });
  assert.equal(await base(browser), 'http://seal.example.org:8000');
  accepted = true;
  assert.equal(await base(browser), 'https://seal.example.org:8443');
});

void test('Firefox asks no server over plain HTTP, and offers it to nobody', async () => {
  const seen: string[] = [];
  const browser = new StandBrowser({
    kind: 'firefox',
    local: { sealskinConfig: FILE, sealskinHttpsSeen: { 'seal.example.org:8443': true } },
    fetch: (url) => { seen.push(url); return url.startsWith('https:') ? refuse() : answer(url); },
  });
  assert.match(String(await base(browser)), /^Could not connect to https:\/\/seal\.example\.org:8443\.(?!.*:8000)/);
  assert.deepEqual([...new Set(seen.map((url) => new URL(url).origin))], ['https://seal.example.org:8443', 'https://seal.example.org:8000']);
});
