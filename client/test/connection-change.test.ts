/**
 * A connection changed while the extension still shakes hands with the server
 * before it: the calls that follow go to the new one, as its user. Runs after
 * `npm run build`.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { arrayBufferToBase64, generateRsaKeyPair, pemToArrayBuffer } from '../src/lib/crypto-utils.ts';
import { fromBase64 } from '../src/lib/e2ee.ts';
import { fields } from '../src/lib/narrow.ts';
import { StandBrowser, settle } from './stand-background.ts';

const { subtle } = crypto;
const user = await generateRsaKeyPair();
const server = await generateRsaKeyPair();
const signKey = await subtle.importKey('pkcs8', pemToArrayBuffer(server.privateKey), { name: 'RSA-PSS', hash: 'SHA-256' }, false, ['sign']);
const unwrapKey = await subtle.importKey('pkcs8', pemToArrayBuffer(server.privateKey), { name: 'RSA-OAEP', hash: 'SHA-256' }, false, ['decrypt']);

const config = (serverIp: string, username: string) => ({
  serverIp, username, apiPort: '8000', sessionPort: '8443', serverPublicKey: server.publicKey, clientPrivateKey: user.privateKey,
});

/** Servers that answer the first handshake version, whose key exchange waits at `held`, and the calls each was sent. */
function servers(held: string) {
  const calls: string[] = [];
  let release: () => void = () => {};
  const gate = new Promise<void>((resolve) => { release = resolve; });
  const keys = new Map<string, CryptoKey>();
  const fetch = async (url: string, init: RequestInit = {}): Promise<Response> => {
    const { hostname, pathname } = new URL(url);
    if (pathname.endsWith('/initiate')) {
      const nonce = crypto.getRandomValues(new Uint8Array(32));
      return Response.json({ nonce: arrayBufferToBase64(nonce.buffer), signature: arrayBufferToBase64(await subtle.sign({ name: 'RSA-PSS', saltLength: 32 }, signKey, nonce)) });
    }
    if (pathname.endsWith('/exchange')) {
      const { encrypted_session_key } = fields(JSON.parse(String(init.body)));
      const raw = await subtle.decrypt({ name: 'RSA-OAEP' }, unwrapKey, fromBase64(String(encrypted_session_key)));
      keys.set(hostname, await subtle.importKey('raw', raw, 'AES-GCM', false, ['encrypt']));
      if (hostname === held) await gate;
      return Response.json({ session_id: `s-${hostname}` });
    }
    const [, claims] = String(fields(init.headers).Authorization).split('.');
    calls.push(`${hostname}${pathname} by ${String(fields(JSON.parse(atob(claims))).sub)}`);
    const key = keys.get(hostname);
    assert.ok(key);
    const iv = crypto.getRandomValues(new Uint8Array(12));
    const ciphertext = await subtle.encrypt({ name: 'AES-GCM', iv }, key, new TextEncoder().encode('{}'));
    return Response.json({ iv: arrayBufferToBase64(iv.buffer), ciphertext: arrayBufferToBase64(ciphertext) });
  };
  return { fetch, calls, release: () => { release(); } };
}

void test('a call after a new connection was saved goes to it, whatever handshake was under way', async () => {
  const { fetch, calls, release } = servers('old.example.org');
  const browser = new StandBrowser({ local: { sealskinConfig: config('old.example.org', 'ada') }, fetch });
  const before = browser.call('getUiBase');
  await settle(200);
  await browser.call('saveConfig', { config: config('new.example.org', 'grace') });
  release();
  assert.equal((await before).data, 'https://new.example.org:8443');
  assert.equal((await browser.call('secureFetch', { url: '/api/homedirs', options: {} })).success, true);
  assert.deepEqual(calls, ['new.example.org/api/homedirs by grace']);
});

void test('a handshake under way when the connection is cleared leaves none', async () => {
  const { fetch, calls, release } = servers('old.example.org');
  const browser = new StandBrowser({ local: { sealskinConfig: config('old.example.org', 'ada') }, fetch });
  const before = browser.call('getUiBase');
  await settle(200);
  await browser.call('clearConfig');
  release();
  assert.equal((await before).success, false);
  assert.deepEqual(calls, []);
});
