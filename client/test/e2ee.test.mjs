/**
 * The E2EE handshake (`src/lib/e2ee.js`) against a server written here with
 * WebCrypto, which answers as the server's `app.e2ee` does and lets a test
 * change what goes between them; and the derivation against the vector the
 * server's tests share (`server/tests/e2ee_v2_vector.json`).
 *
 * The ML-KEM-768 cases need a Node whose WebCrypto has it (26 and later) and
 * are skipped elsewhere; CI runs this file on Node 22 and on Node 26, and
 * `browserstack/` bundles it for the real browsers BrowserStack runs.
 */

import assert from 'node:assert/strict';
import fs from 'node:fs';
import { test } from 'node:test';

import {
  HandshakeRefused, MARK, ML_KEM_768, REFUSED_ANSWER, REFUSED_OLDER, connect, derive, fromBase64, handshake, isPinned,
  mlKemAvailable, parseNonce, pin, serverKeyId, toBase64, transcript, unpin,
} from '../src/lib/e2ee.js';

const subtle = globalThis.crypto.subtle;
const VECTOR = JSON.parse(fs.readFileSync(new URL('../../server/tests/e2ee_v2_vector.json', import.meta.url), 'utf8'));
const HAS_ML_KEM = await mlKemAvailable(subtle);
const needsMlKem = { skip: HAS_ML_KEM ? false : 'this runtime has no ML-KEM-768 in WebCrypto' };
const BASE = 'https://sealskin.test';

const hex = (bytes) => Array.from(bytes, (byte) => byte.toString(16).padStart(2, '0')).join('');
const concat = (...parts) => Uint8Array.from(parts.flatMap((part) => [...part]));

/** A server of one RSA key that answers version 1, or version 2 with ML-KEM-768 where Node has it. */
class Server {
  static async create({ version = 2 } = {}) {
    const server = new Server();
    server.version = version;
    const pair = await subtle.generateKey(
      { name: 'RSA-OAEP', modulusLength: 2048, publicExponent: new Uint8Array([1, 0, 1]), hash: 'SHA-256' }, true, ['encrypt', 'decrypt']);
    const pkcs8 = await subtle.exportKey('pkcs8', pair.privateKey);
    server.der = new Uint8Array(await subtle.exportKey('spki', pair.publicKey));
    server.pem = `-----BEGIN PUBLIC KEY-----\n${toBase64(server.der).replace(/.{64}/g, '$&\n')}\n-----END PUBLIC KEY-----\n`;
    server.decryptKey = pair.privateKey;
    server.signKey = await subtle.importKey('pkcs8', pkcs8, { name: 'RSA-PSS', hash: 'SHA-256' }, false, ['sign']);
    server.pending = new Map();
    server.keys = new Map();
    // What a test puts between the client and the server: the requests on the way in, the answers on the way out.
    server.onRequest = (path, body) => body;
    server.onAnswer = (path, answer) => answer;
    server.fetch = server.fetch.bind(server);
    return server;
  }

  async sign(bytes) {
    return new Uint8Array(await subtle.sign({ name: 'RSA-PSS', saltLength: 32 }, this.signKey, bytes));
  }

  async fetch(url, init) {
    const path = new URL(url).pathname;
    const body = this.onRequest(path, init.body ? JSON.parse(init.body) : undefined);
    try {
      const answer = this.onAnswer(path, path.endsWith('/initiate') ? await this.initiate(body) : await this.exchange(body));
      return { ok: true, json: async () => answer, text: async () => JSON.stringify(answer) };
    } catch (error) {
      return { ok: false, json: async () => ({ detail: error.message }), text: async () => error.message };
    }
  }

  async initiate(body) {
    if (this.version === 1) {
      const nonce = globalThis.crypto.getRandomValues(new Uint8Array(32));
      return { nonce: toBase64(nonce), signature: toBase64(await this.sign(nonce)) };
    }
    const clientRandom = body && body.client_random ? fromBase64(body.client_random) : new Uint8Array(32);
    const offered = body && (body.kem || []).includes(ML_KEM_768) ? 1 : 0;
    const selected = offered && HAS_ML_KEM ? 1 : 0;
    let pair = null;
    let kemKey = new Uint8Array(0);
    if (selected) {
      pair = await subtle.generateKey({ name: ML_KEM_768 }, false, ['encapsulateBits', 'decapsulateBits']);
      kemKey = new Uint8Array(await subtle.exportKey('raw-public', pair.publicKey));
    }
    const handshakeId = globalThis.crypto.getRandomValues(new Uint8Array(16));
    const hash = selected ? new Uint8Array(await subtle.digest('SHA-256', kemKey)) : new Uint8Array(32);
    const nonce = concat(MARK, clientRandom, globalThis.crypto.getRandomValues(new Uint8Array(32)), handshakeId, [offered, selected], hash);
    this.pending.set(toBase64(handshakeId), { nonce, pair, kemKey });
    const answer = { nonce: toBase64(nonce), signature: toBase64(await this.sign(nonce)), handshake_id: toBase64(handshakeId) };
    if (selected) answer.kem_public_key = toBase64(kemKey);
    return answer;
  }

  async exchange(body) {
    const wrapped = fromBase64(body.encrypted_session_key);
    const opened = new Uint8Array(await subtle.decrypt({ name: 'RSA-OAEP' }, this.decryptKey, wrapped));
    const id = `session-${this.keys.size + 1}`;
    if (!body.handshake_id) {
      this.keys.set(id, opened);
      return { session_id: id };
    }
    const pending = this.pending.get(body.handshake_id);
    this.pending.delete(body.handshake_id);
    if (!pending) throw new Error('unknown handshake');
    let kemSecret = new Uint8Array(0);
    const kemCiphertext = body.kem_ciphertext ? fromBase64(body.kem_ciphertext) : new Uint8Array(0);
    if (pending.pair) {
      kemSecret = new Uint8Array(await subtle.decapsulateBits({ name: ML_KEM_768 }, pending.pair.privateKey, kemCiphertext));
    }
    const { key, confirm } = await derive(subtle, concat(kemSecret, opened), transcript(pending.nonce, this.der, pending.kemKey, kemCiphertext, wrapped));
    this.keys.set(id, key);
    return { session_id: id, confirm: toBase64(confirm) };
  }

  /** Whether the session `id` holds the same key as the client's `key`: what one seals, the other opens. */
  async agrees(id, key) {
    const iv = globalThis.crypto.getRandomValues(new Uint8Array(12));
    const sealed = await subtle.encrypt({ name: 'AES-GCM', iv }, key, new TextEncoder().encode('same key'));
    const mine = await subtle.importKey('raw', this.keys.get(id), 'AES-GCM', false, ['decrypt']);
    return new TextDecoder().decode(await subtle.decrypt({ name: 'AES-GCM', iv }, mine, sealed)) === 'same key';
  }
}

const shake = (server, options = {}) => handshake({
  baseUrl: BASE, serverPublicKey: server.pem, requireV2: false, fetch: server.fetch, crypto: globalThis.crypto, ...options,
});

for (const name of ['hybrid', 'rsa_only']) {
  test(`the ${name} derivation is the one the server's tests hold`, async () => {
    const v = Object.fromEntries(Object.entries(VECTOR).filter(([k, x]) => typeof x === 'string' && k !== 'about').map(([k, x]) => [k, fromBase64(x)]));
    const expected = VECTOR[name];
    const hybrid = name === 'hybrid';
    const nonce = fromBase64(expected.nonce);
    const parts = parseNonce(nonce);
    assert.deepEqual([hex(parts.clientRandom), hex(parts.serverRandom), hex(parts.handshakeId)], [hex(v.client_random), hex(v.server_random), hex(v.handshake_id)]);
    assert.deepEqual([parts.offered, parts.selected], [expected.offered, expected.selected]);
    const kemKey = hybrid ? v.kem_public_key : new Uint8Array(0);
    assert.equal(hex(parts.kemKeyHash), hybrid ? hex(new Uint8Array(await subtle.digest('SHA-256', kemKey))) : hex(new Uint8Array(32)));
    const record = transcript(nonce, v.server_key, kemKey, hybrid ? v.kem_ciphertext : new Uint8Array(0), v.wrapped);
    assert.equal(hex(new Uint8Array(await subtle.digest('SHA-256', record))), expected.transcript_sha256);
    const { key, confirm } = await derive(subtle, hybrid ? concat(v.ml_kem_secret, v.rsa_secret) : v.rsa_secret, record);
    assert.deepEqual([toBase64(key), toBase64(confirm)], [expected.key, expected.confirm]);
  });
}

test('a nonce without the mark is a server before version 2', () => {
  assert.equal(parseNonce(new Uint8Array(32)), null);
  assert.equal(parseNonce(new Uint8Array(130)), null);
});

test('ML-KEM-768 is offered exactly where WebCrypto has it', () => {
  assert.equal(HAS_ML_KEM, typeof subtle.encapsulateBits === 'function');
});

test('a server of version 2 agrees with a client that has ML-KEM-768 over it and RSA', needsMlKem, async () => {
  const server = await Server.create();
  const result = await shake(server);
  assert.deepEqual([result.version, result.kem], [2, true]);
  assert.ok(await server.agrees(result.id, result.key));
});

test('a client without ML-KEM-768 agrees over RSA alone in version 2', async () => {
  const server = await Server.create();
  const result = await shake(server, { kem: false });
  assert.deepEqual([result.version, result.kem], [2, false]);
  assert.ok(await server.agrees(result.id, result.key));
});

test('a server before version 2 is taken in version 1 by a client that has not met version 2 from it', async () => {
  const server = await Server.create({ version: 1 });
  const result = await shake(server);
  assert.equal(result.version, 1);
  assert.ok(await server.agrees(result.id, result.key));
});

/** A refusal with the code the shells show its panel by. */
const refused = (code) => (error) => error instanceof HandshakeRefused && error.code === code;

test('a version 1 answer is refused where version 2 is required', async () => {
  const server = await Server.create({ version: 1 });
  await assert.rejects(shake(server, { requireV2: true }), refused(REFUSED_OLDER));
  assert.equal(server.keys.size, 0);
});

test('a signed answer to another opening is refused', async () => {
  const server = await Server.create();
  server.onRequest = (path, body) => (path.endsWith('/initiate') ? { ...body, client_random: toBase64(new Uint8Array(32)) } : body);
  await assert.rejects(shake(server, { kem: false }), HandshakeRefused);
});

test('an offer changed on the way is refused', async () => {
  const server = await Server.create();
  server.onRequest = (path, body) => (path.endsWith('/initiate') ? { ...body, kem: [ML_KEM_768] } : body);
  await assert.rejects(shake(server, { kem: false }), HandshakeRefused);
});

test('an offer of ML-KEM-768 stripped on the way is refused', needsMlKem, async () => {
  const server = await Server.create();
  server.onRequest = (path, body) => (path.endsWith('/initiate') ? { ...body, kem: [] } : body);
  await assert.rejects(shake(server), HandshakeRefused);
});

test('an ML-KEM key other than the one signed is refused', needsMlKem, async () => {
  const server = await Server.create();
  const other = await subtle.generateKey({ name: ML_KEM_768 }, true, ['encapsulateBits', 'decapsulateBits']);
  const swapped = toBase64(new Uint8Array(await subtle.exportKey('raw-public', other.publicKey)));
  server.onAnswer = (path, answer) => (path.endsWith('/initiate') ? { ...answer, kem_public_key: swapped } : answer);
  await assert.rejects(shake(server), HandshakeRefused);
});

test('a nonce whose signature does not hold is refused', async () => {
  const server = await Server.create();
  server.onAnswer = (path, answer) => {
    if (!path.endsWith('/initiate')) return answer;
    const nonce = fromBase64(answer.nonce);
    nonce[100] ^= 1;
    return { ...answer, nonce: toBase64(nonce) };
  };
  await assert.rejects(shake(server, { kem: false }), refused(REFUSED_ANSWER));
});

test('a confirmation of another key is refused', async () => {
  const server = await Server.create();
  server.onAnswer = (path, answer) => (path.endsWith('/exchange') ? { ...answer, confirm: toBase64(new Uint8Array(32)) } : answer);
  await assert.rejects(shake(server, { kem: false }), refused(REFUSED_ANSWER));
});

test('a missing confirmation is refused', async () => {
  const server = await Server.create();
  server.onAnswer = (path, answer) => (path.endsWith('/exchange') ? { session_id: answer.session_id } : answer);
  await assert.rejects(shake(server, { kem: false }), HandshakeRefused);
});

/** Storage as `chrome.storage.local` answers, in memory. */
function memoryStorage() {
  const kept = {};
  return { get: async (key) => ({ [key]: kept[key] }), set: async (items) => Object.assign(kept, items) };
}

const configured = (server, storage, options = {}) => connect({
  baseUrl: BASE, serverPublicKey: server.pem, storage, fetch: server.fetch, crypto: globalThis.crypto, kem: false, ...options,
});

test('a server a client has completed version 2 with is refused when it answers in version 1', async () => {
  const storage = memoryStorage();
  const server = await Server.create();
  assert.equal((await configured(server, storage)).version, 2);
  assert.equal(await isPinned(storage, await serverKeyId(subtle, server.pem)), true);
  // The same key, answering as a server before version 2 does, or as a replay of its old answers.
  server.version = 1;
  await assert.rejects(configured(server, storage), refused(REFUSED_OLDER));
  assert.equal(server.keys.size, 1);
});

test('a key file imported again lifts the pin, and the file says what the server is taken at', async () => {
  const storage = memoryStorage();
  const server = await Server.create();
  const other = await Server.create();
  const id = await serverKeyId(subtle, server.pem);
  assert.equal((await configured(server, storage)).version, 2);
  await pin(storage, await serverKeyId(subtle, other.pem));
  server.version = 1;
  await assert.rejects(configured(server, storage), refused(REFUSED_OLDER));
  // What the extension's background does when the connect page saves a key file just imported.
  await unpin(storage, id);
  await unpin(storage, id);
  assert.equal(await isPinned(storage, id), false);
  assert.equal(await isPinned(storage, await serverKeyId(subtle, other.pem)), true);
  // A file that asks for version 2 is still refused by a server before it; one written before `e2ee` is taken.
  await assert.rejects(configured(server, storage, { keyFileVersion: 2 }), refused(REFUSED_OLDER));
  assert.equal((await configured(server, storage)).version, 1);
  // And a server back on version 2 is pinned again.
  server.version = 2;
  assert.equal((await configured(server, storage)).version, 2);
  assert.equal(await isPinned(storage, id), true);
});

test('a client that has not met version 2 takes version 1, and pins nothing for it', async () => {
  const storage = memoryStorage();
  const server = await Server.create({ version: 1 });
  assert.equal((await configured(server, storage)).version, 1);
  assert.equal(await isPinned(storage, await serverKeyId(subtle, server.pem)), false);
  assert.equal((await configured(server, storage)).version, 1);
});

test('a key file that asks for version 2 refuses version 1 from the start', async () => {
  const server = await Server.create({ version: 1 });
  await assert.rejects(configured(server, memoryStorage(), { keyFileVersion: 2 }), HandshakeRefused);
  assert.equal(server.keys.size, 0);
});

test('a server is pinned by its key once, and only it', async () => {
  const storage = memoryStorage();
  const server = await Server.create();
  const other = await Server.create();
  const id = await serverKeyId(subtle, server.pem);
  assert.match(id, /^[0-9a-f]{64}$/);
  assert.equal(await isPinned(storage, id), false);
  await pin(storage, id);
  await pin(storage, id);
  assert.equal(await isPinned(storage, id), true);
  assert.equal(await isPinned(storage, await serverKeyId(subtle, other.pem)), false);
});
