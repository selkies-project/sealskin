/**
 * The E2EE handshake of a key-file client, both versions the server answers
 * (server: `app.e2ee`, whose docstring is the protocol's description).
 *
 * Version 2 agrees on the session key over RSA and, where this browser's
 * WebCrypto has it, ML-KEM-768: the key is HKDF-SHA256 over both secrets,
 * salted with the transcript's SHA-256, and the server proves it holds the
 * same key before the session is used. The ML-KEM is the browser's own and
 * this client carries none: a browser without ML-KEM-768 (Safari and iOS's
 * WKWebView, Chrome on Android, Firefox unless `dom.webcrypto.encapsulation.enabled`)
 * takes version 2 over RSA alone, and offers ML-KEM from the day its WebCrypto has it. Version 1, the AES key wrapped with
 * RSA-OAEP, is taken only from a server whose nonce lacks version 2's mark,
 * and only when `requireV2` is off: the caller sets it for a server this
 * client has completed version 2 with (`isPinned`) and for a key file that
 * says `"e2ee": 2`, so an old signature replayed cannot take such a client
 * back to RSA alone. A key file imported again for the server lifts its pin
 * (`unpin`): the user's word, after a refusal, that the file now says what
 * the server answers.
 *
 * `connect` is the handshake as a configured client makes it, with the pin;
 * everything it needs comes in as arguments (`fetch`, `crypto`, the pins'
 * storage), so the tests drive it against a server of their own.
 */

const encoder = new TextEncoder();

/** Opens every nonce a server of version 2 or later signs. */
export const MARK = encoder.encode('SealSkin E2EE v2');
/** The handshake version a key file asks for, as its `e2ee`. */
export const VERSION = 2;
/** The one key encapsulation mechanism, with its bit in the nonce's `offered` and its `selected` value. */
export const ML_KEM_768 = 'ML-KEM-768';
const ML_KEM_BIT = 1;
const NONCE_BYTES = 130;
const SESSION_KEY_INFO = encoder.encode('SealSkin E2EE v2 session key');
const CONFIRM_KEY_INFO = encoder.encode('SealSkin E2EE v2 key confirmation');
/** Where the servers this client has completed version 2 with are kept, by their key's SHA-256. */
export const PIN_KEY = 'sealskinE2eeV2';

/** A refusal's `code`: the server answered in version 1, which this client no longer takes from it. */
export const REFUSED_OLDER = 'e2ee-older';
/** A refusal's `code`: the answer failed a check (its signature, what it repeats of the opening, the confirmation). */
export const REFUSED_ANSWER = 'e2ee-answer';

/** An answer that fails a check of the handshake: this client goes no further with it, in either version. */
export class HandshakeRefused extends Error {
  /**
   * @param {string} message
   * @param {string} [code] `REFUSED_OLDER` or `REFUSED_ANSWER`, which the shells show a panel by
   */
  constructor(message, code = REFUSED_ANSWER) {
    super(message);
    this.name = 'HandshakeRefused';
    this.code = code;
  }
}

export function toBase64(bytes) {
  let binary = '';
  for (const byte of new Uint8Array(bytes)) binary += String.fromCharCode(byte);
  return btoa(binary);
}

export function fromBase64(text) {
  return Uint8Array.from(atob(text), (c) => c.charCodeAt(0));
}

/** The DER SubjectPublicKeyInfo of a PEM public key. */
export function pemToDer(pem) {
  return fromBase64(pem.replace(/-----(BEGIN|END) PUBLIC KEY-----/g, '').replace(/\s/g, ''));
}

function equal(a, b) {
  const x = new Uint8Array(a);
  const y = new Uint8Array(b);
  if (x.length !== y.length) return false;
  let diff = 0;
  for (let i = 0; i < x.length; i++) diff |= x[i] ^ y[i];
  return diff === 0;
}

/**
 * The parts of a version 2 nonce, or `null` for one without the mark.
 *
 * @param {Uint8Array} nonce
 * @returns {{clientRandom: Uint8Array, serverRandom: Uint8Array, handshakeId: Uint8Array,
 *   offered: number, selected: number, kemKeyHash: Uint8Array} | null}
 */
export function parseNonce(nonce) {
  if (nonce.length !== NONCE_BYTES || !equal(nonce.subarray(0, MARK.length), MARK)) return null;
  return {
    clientRandom: nonce.subarray(16, 48),
    serverRandom: nonce.subarray(48, 80),
    handshakeId: nonce.subarray(80, 96),
    offered: nonce[96],
    selected: nonce[97],
    kemKeyHash: nonce.subarray(98, 130),
  };
}

/** The handshake's transcript: each part after its length as 4 big-endian bytes. */
export function transcript(...parts) {
  const total = parts.reduce((sum, part) => sum + 4 + part.length, 0);
  const out = new Uint8Array(total);
  const view = new DataView(out.buffer);
  let at = 0;
  for (const part of parts) {
    view.setUint32(at, part.length);
    out.set(part, at + 4);
    at += 4 + part.length;
  }
  return out;
}

/**
 * The session key and the confirmation the server sends of it.
 *
 * @param {SubtleCrypto} subtle
 * @param {Uint8Array} secret The ML-KEM secret and then the RSA one, or the RSA one alone.
 * @param {Uint8Array} record The transcript.
 * @returns {Promise<{key: Uint8Array, confirm: Uint8Array}>}
 */
export async function derive(subtle, secret, record) {
  const salt = new Uint8Array(await subtle.digest('SHA-256', record));
  const ikm = await subtle.importKey('raw', secret, 'HKDF', false, ['deriveBits']);
  const expand = (info) => subtle.deriveBits({ name: 'HKDF', hash: 'SHA-256', salt, info }, ikm, 256);
  const key = new Uint8Array(await expand(SESSION_KEY_INFO));
  const confirmKey = await subtle.importKey('raw', await expand(CONFIRM_KEY_INFO), { name: 'HMAC', hash: 'SHA-256' }, false, ['sign']);
  return { key, confirm: new Uint8Array(await subtle.sign('HMAC', confirmKey, salt)) };
}

const probes = new WeakMap();

/** Whether `subtle` makes and encapsulates to ML-KEM-768 keys; asked once per `subtle`. */
export function mlKemAvailable(subtle) {
  if (!probes.has(subtle)) {
    probes.set(subtle, (async () => {
      if (typeof subtle.encapsulateBits !== 'function') return false;
      try {
        const pair = await subtle.generateKey({ name: ML_KEM_768 }, false, ['encapsulateBits', 'decapsulateBits']);
        await subtle.encapsulateBits({ name: ML_KEM_768 }, pair.publicKey);
        return true;
      } catch {
        return false;
      }
    })());
  }
  return probes.get(subtle);
}

/** The SHA-256 of a server's key, in hex: what its pin is kept by. */
export async function serverKeyId(subtle, serverPublicKeyPem) {
  const digest = new Uint8Array(await subtle.digest('SHA-256', pemToDer(serverPublicKeyPem)));
  return Array.from(digest, (b) => b.toString(16).padStart(2, '0')).join('');
}

/** Whether this client has completed version 2 with the server of `keyId`. */
export async function isPinned(storage, keyId) {
  const { [PIN_KEY]: pins } = await storage.get(PIN_KEY);
  return Boolean(pins && pins[keyId]);
}

/** Remember that the server of `keyId` answers version 2, so nothing less is taken from it again. */
export async function pin(storage, keyId) {
  const { [PIN_KEY]: pins } = await storage.get(PIN_KEY);
  if (pins && pins[keyId]) return;
  await storage.set({ [PIN_KEY]: { ...(pins || {}), [keyId]: true } });
}

/** Forget the pin of the server of `keyId`: a key file for it was imported again, and says what it takes. */
export async function unpin(storage, keyId) {
  const { [PIN_KEY]: pins } = await storage.get(PIN_KEY);
  if (!pins || !pins[keyId]) return;
  const { [keyId]: _forgotten, ...rest } = pins;
  await storage.set({ [PIN_KEY]: rest });
}

async function postJson(fetchImpl, url, body) {
  const init = { method: 'POST' };
  if (body !== undefined) {
    init.headers = { 'Content-Type': 'application/json' };
    init.body = JSON.stringify(body);
  }
  const response = await fetchImpl(url, init);
  if (!response.ok) throw new Error(`${url.endsWith('initiate') ? 'Handshake initiation' : 'Handshake key exchange'} failed: ${await response.text()}`);
  return response.json();
}

/**
 * Hand-shake with the server at `baseUrl`.
 *
 * @param {object} options
 * @param {string} options.baseUrl
 * @param {string} options.serverPublicKey The server's key, PEM, from the key file.
 * @param {boolean} options.requireV2 Refuse a server that answers without version 2.
 * @param {typeof fetch} options.fetch
 * @param {Crypto} options.crypto
 * @param {boolean} [options.kem] Offer ML-KEM-768; by default when `crypto.subtle` has it.
 * @returns {Promise<{key: CryptoKey, id: string, version: number, kem: boolean}>}
 * @throws {HandshakeRefused} For an answer that fails a check of version 2, or a version 1
 *   answer with `requireV2`.
 */
export async function handshake({ baseUrl, serverPublicKey, requireV2, fetch: fetchImpl, crypto: cryptoImpl, kem }) {
  const subtle = cryptoImpl.subtle;
  const offerKem = kem === undefined ? await mlKemAvailable(subtle) : kem;
  const clientRandom = cryptoImpl.getRandomValues(new Uint8Array(32));
  const opened = await postJson(fetchImpl, `${baseUrl}/api/handshake/initiate`, {
    client_random: toBase64(clientRandom),
    kem: offerKem ? [ML_KEM_768] : [],
  });

  const serverDer = pemToDer(serverPublicKey);
  const verifyKey = await subtle.importKey('spki', serverDer, { name: 'RSA-PSS', hash: 'SHA-256' }, false, ['verify']);
  const nonce = fromBase64(opened.nonce);
  const signed = await subtle.verify({ name: 'RSA-PSS', saltLength: 32 }, verifyKey, fromBase64(opened.signature), nonce);
  if (!signed) throw new HandshakeRefused('Handshake failed: Server signature verification failed.');
  const wrapKey = await subtle.importKey('spki', serverDer, { name: 'RSA-OAEP', hash: 'SHA-256' }, false, ['encrypt']);

  const parts = parseNonce(nonce);
  if (!parts) {
    if (requireV2) {
      throw new HandshakeRefused('The server answered with the first handshake version, which this client takes no more from it: the server went back to an older release, or something is replaying its old answers.', REFUSED_OLDER);
    }
    const aesKey = await subtle.generateKey({ name: 'AES-GCM', length: 256 }, true, ['encrypt', 'decrypt']);
    const wrapped = await subtle.encrypt({ name: 'RSA-OAEP' }, wrapKey, await subtle.exportKey('raw', aesKey));
    const { session_id: id } = await postJson(fetchImpl, `${baseUrl}/api/handshake/exchange`, { encrypted_session_key: toBase64(wrapped) });
    return { key: aesKey, id, version: 1, kem: false };
  }

  // The answer is to this client's opening, with its offer as it was sent, and names the key it carries.
  if (!equal(parts.clientRandom, clientRandom)) throw new HandshakeRefused('The server signed another opening than this client\'s.');
  if (parts.offered !== (offerKem ? ML_KEM_BIT : 0)) throw new HandshakeRefused('The server signed another offer than this client\'s.');
  if (opened.handshake_id !== toBase64(parts.handshakeId)) throw new HandshakeRefused('The handshake id is not the one the server signed.');
  if (parts.selected !== 0 && !(parts.selected === ML_KEM_BIT && offerKem)) throw new HandshakeRefused('The server took a mechanism this client did not offer.');
  const kemKey = fromBase64(parts.selected ? opened.kem_public_key || '' : '');
  const kemKeyHash = parts.selected ? new Uint8Array(await subtle.digest('SHA-256', kemKey)) : new Uint8Array(32);
  if (!equal(kemKeyHash, parts.kemKeyHash)) throw new HandshakeRefused('The ML-KEM key is not the one the server signed.');

  const secret = cryptoImpl.getRandomValues(new Uint8Array(32));
  const wrapped = new Uint8Array(await subtle.encrypt({ name: 'RSA-OAEP' }, wrapKey, secret));
  let kemSecret = new Uint8Array(0);
  let kemCiphertext = new Uint8Array(0);
  if (parts.selected) {
    const encapsulateKey = await subtle.importKey('raw-public', kemKey, { name: ML_KEM_768 }, false, ['encapsulateBits']);
    const encapsulated = await subtle.encapsulateBits({ name: ML_KEM_768 }, encapsulateKey);
    kemSecret = new Uint8Array(encapsulated.sharedKey);
    kemCiphertext = new Uint8Array(encapsulated.ciphertext);
  }
  const body = { handshake_id: opened.handshake_id, encrypted_session_key: toBase64(wrapped) };
  if (parts.selected) body.kem_ciphertext = toBase64(kemCiphertext);
  const exchanged = await postJson(fetchImpl, `${baseUrl}/api/handshake/exchange`, body);

  const secrets = new Uint8Array(kemSecret.length + secret.length);
  secrets.set(kemSecret, 0);
  secrets.set(secret, kemSecret.length);
  const { key, confirm } = await derive(subtle, secrets, transcript(nonce, serverDer, kemKey, kemCiphertext, wrapped));
  secrets.fill(0);
  if (!exchanged.confirm || !equal(fromBase64(exchanged.confirm), confirm)) {
    throw new HandshakeRefused('The server does not hold the key this client derived.');
  }
  const aesKey = await subtle.importKey('raw', key, { name: 'AES-GCM' }, false, ['encrypt', 'decrypt']);
  key.fill(0);
  return { key: aesKey, id: exchanged.session_id, version: 2, kem: Boolean(parts.selected) };
}

/**
 * Hand-shake as a configured client does: version 2 required where the key
 * file asks for it or this client has completed version 2 with the server's
 * key, and the server pinned once it answers in version 2.
 *
 * @param {object} options As `handshake` takes them, `requireV2` aside, and:
 * @param {number} [options.keyFileVersion] The key file's `e2ee`.
 * @param {{get: Function, set: Function}} options.storage Where the pins are kept (`chrome.storage.local`).
 * @returns {Promise<{key: CryptoKey, id: string, version: number, kem: boolean}>}
 */
export async function connect({ keyFileVersion, storage, ...options }) {
  const keyId = await serverKeyId(options.crypto.subtle, options.serverPublicKey);
  const requireV2 = Number(keyFileVersion) >= VERSION || await isPinned(storage, keyId);
  const agreed = await handshake({ ...options, requireV2 });
  if (agreed.version >= VERSION) await pin(storage, keyId);
  return agreed;
}
