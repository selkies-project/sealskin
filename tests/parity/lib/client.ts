/**
 * The clients a scenario speaks as, over the server's sockets alone.
 *
 * - `send` is one HTTP request, its answer read whole.
 * - `Sealed` is a key-file client on the API port: it hand-shakes, signs its
 *   token, and seals and opens bodies with the modules the shells ship
 *   (`client/src/lib/e2ee.ts`, `crypto-utils.ts`), so what a scenario holds
 *   the server to is what those modules send and take.
 * - `Proxy` stands where the server's Caddy does: it marks a request as the
 *   Caddyfile's `marks` do and keeps the cookies a browser would.
 * - `socket` is one WebSocket, read until it closes or goes quiet.
 * @module
 */

import { createHash, randomBytes } from 'node:crypto';
import http from 'node:http';
import type { Duplex } from 'node:stream';

import { generateJwtNative } from '../../../client/src/lib/crypto-utils.ts';
import { fromBase64, handshake, pemToDer, toBase64, type Agreed } from '../../../client/src/lib/e2ee.ts';
import { fields, isRecord, stringOr } from '../../../client/src/lib/narrow.ts';
import type { KeyFile } from './server.ts';

/** An answer, read whole. */
export interface Answer {
  status: number;
  /** Header names in lower case; `set-cookie` keeps every value. */
  headers: http.IncomingHttpHeaders;
  body: Buffer;
}

/** A request's headers, by name. */
export type Headers = Record<string, string>;

/**
 * Send one request and read its answer.
 * @param base The server's address, `http://host:port`.
 * @param method The method.
 * @param target The path and query.
 * @param headers The headers, sent as given.
 * @param body The body, if any.
 * @returns The answer.
 */
export async function send(base: string, method: string, target: string, headers: Headers = {}, body?: Buffer | string): Promise<Answer> {
  const url = new URL(base);
  return new Promise((resolve, reject) => {
    const request = http.request({ host: url.hostname, port: url.port, method, path: target, headers, agent: false }, (response) => {
      const chunks: Buffer[] = [];
      response.on('data', (chunk: Buffer) => chunks.push(chunk));
      response.on('end', () => { resolve({ status: response.statusCode ?? 0, headers: response.headers, body: Buffer.concat(chunks) }); });
      response.on('error', reject);
    });
    request.on('error', reject);
    request.end(body);
  });
}

/** The JSON an answer carries, or undefined where its body is not JSON. */
export function jsonOf(answer: Answer): unknown {
  try {
    const parsed: unknown = JSON.parse(answer.body.toString('utf8'));
    return parsed;
  } catch {
    return undefined;
  }
}

/** What `Sealed.open` may change of the handshake. */
export interface SealedOptions {
  /** Offer ML-KEM-768; by default where this Node's WebCrypto has it. */
  kem?: boolean;
  /** 1 to hand-shake as a client of the first version does. */
  version?: number;
}

/**
 * Hand-shake as the clients before version 2 do, which the shipped module no
 * longer does with a server that marks its nonces: open with no body, check
 * the signature over whatever the nonce is, and wrap the session's own key.
 * @param base The API port's address.
 * @param serverPublicKey The server's key, PEM.
 * @returns The session agreed on.
 */
async function firstVersion(base: string, serverPublicKey: string): Promise<Agreed> {
  const subtle = globalThis.crypto.subtle;
  const der = pemToDer(serverPublicKey);
  const opened = fields(jsonOf(await send(base, 'POST', '/api/handshake/initiate')));
  const verifyKey = await subtle.importKey('spki', der, { name: 'RSA-PSS', hash: 'SHA-256' }, false, ['verify']);
  if (!await subtle.verify({ name: 'RSA-PSS', saltLength: 32 }, verifyKey, fromBase64(String(opened.signature)), fromBase64(String(opened.nonce)))) {
    throw new Error('The server did not sign its first-version nonce.');
  }
  const key = await subtle.generateKey({ name: 'AES-GCM', length: 256 }, true, ['encrypt', 'decrypt']);
  const wrapKey = await subtle.importKey('spki', der, { name: 'RSA-OAEP', hash: 'SHA-256' }, false, ['encrypt']);
  const wrapped = await subtle.encrypt({ name: 'RSA-OAEP' }, wrapKey, await subtle.exportKey('raw', key));
  const exchanged = fields(jsonOf(await send(base, 'POST', '/api/handshake/exchange', { 'Content-Type': 'application/json' }, JSON.stringify({ encrypted_session_key: toBase64(wrapped) }))));
  return { key, id: stringOr(exchanged.session_id), version: 1, kem: false };
}

/** A key-file client's crypto session with a server. */
export class Sealed {
  /** What the handshake agreed on. */
  readonly agreed: Agreed;
  private readonly _base: string;
  private readonly _keyFile: KeyFile;

  private constructor(base: string, keyFile: KeyFile, agreed: Agreed) {
    this._base = base;
    this._keyFile = keyFile;
    this.agreed = agreed;
  }

  /**
   * Hand-shake with a server as the user of a key file.
   * @param base The API port's address.
   * @param keyFile The user's key file.
   * @param options What to change of the handshake.
   * @returns The session.
   */
  static async open(base: string, keyFile: KeyFile, options: SealedOptions = {}): Promise<Sealed> {
    if (options.version === 1) return new Sealed(base, keyFile, await firstVersion(base, keyFile.serverPublicKey));
    const agreed = await handshake({
      baseUrl: base,
      serverPublicKey: keyFile.serverPublicKey,
      requireV2: (keyFile.e2ee ?? 0) >= 2,
      fetch: (url, init) => fetch(url, init),
      crypto: globalThis.crypto,
      kem: options.kem,
    });
    return new Sealed(base, keyFile, agreed);
  }

  /** The headers of this session: its id, and a token of the user's signed for it. */
  async credentials(): Promise<Headers> {
    const token = await generateJwtNative(this._keyFile.privateKey, this._keyFile.username, this.agreed.id);
    return { 'X-Session-ID': this.agreed.id ?? '', Authorization: `Bearer ${token}` };
  }

  /** A document sealed for the server: the envelope a request's body is. */
  async seal(document: unknown): Promise<string> {
    const iv = globalThis.crypto.getRandomValues(new Uint8Array(12));
    const ciphertext = await globalThis.crypto.subtle.encrypt({ name: 'AES-GCM', iv }, this.agreed.key, new TextEncoder().encode(JSON.stringify(document)));
    return JSON.stringify({ iv: toBase64(iv), ciphertext: toBase64(ciphertext) });
  }

  /** The document of an answer: what its envelope holds, or the answer's own JSON where it came unsealed. */
  async unseal(answer: Answer): Promise<unknown> {
    const envelope = jsonOf(answer);
    if (!isRecord(envelope) || typeof envelope.iv !== 'string' || typeof envelope.ciphertext !== 'string') return envelope;
    const plain = await globalThis.crypto.subtle.decrypt({ name: 'AES-GCM', iv: fromBase64(envelope.iv) }, this.agreed.key, fromBase64(envelope.ciphertext));
    const document: unknown = JSON.parse(new TextDecoder().decode(plain));
    return document;
  }

  /**
   * Send a request of this session.
   * @param method The method.
   * @param target The path and query.
   * @param document The body's document, sealed on the way; none for a request without a body.
   * @param headers Headers over the session's own, which a scenario sets to send something else.
   * @param text A body sent as it is in place of a sealed document.
   * @returns The answer as it came, and the document it held.
   */
  async call(method: string, target: string, document?: unknown, headers: Headers = {}, text?: string): Promise<{ answer: Answer; document: unknown }> {
    const sealed = text ?? (document === undefined ? undefined : await this.seal(document));
    const all = { ...(await this.credentials()), ...(sealed === undefined ? {} : { 'Content-Type': 'application/json' }), ...headers };
    const answer = await send(this._base, method, target, all, sealed);
    return { answer, document: await this.unseal(answer) };
  }
}

/** The proxy's place before a server, and a browser's cookies behind it. */
export class Proxy {
  private readonly _base: string;
  private readonly _secret: () => string;
  private readonly _cookies = new Map<string, string>();

  /**
   * @param base The API port's address, which the proxy passes requests on to.
   * @param secret Reads the secret the server gave its proxy, which each start of the server makes anew.
   */
  constructor(base: string, secret: () => string) {
    this._base = base;
    this._secret = secret;
  }

  /** What the Caddyfile's `marks` put on every request, and the cookies kept. */
  marks(): Headers {
    const cookie = [...this._cookies].map(([name, value]) => `${name}=${value}`).join('; ');
    return {
      'X-SealSkin-Secret': this._secret(),
      'X-SealSkin-Remote': '127.0.0.1',
      'X-SealSkin-Client': '127.0.0.1',
      ...(cookie ? { Cookie: cookie } : {}),
    };
  }

  /**
   * Pass a request on, and keep the cookies its answer sets.
   * @param method The method.
   * @param target The path and query.
   * @param headers The request's own headers.
   * @param body The body, if any.
   * @returns The answer.
   */
  async pass(method: string, target: string, headers: Headers = {}, body?: Buffer | string): Promise<Answer> {
    const answer = await send(this._base, method, target, { ...this.marks(), ...headers }, body);
    for (const cookie of answer.headers['set-cookie'] ?? []) {
      const [pair, ...attributes] = cookie.split(';');
      const at = pair.indexOf('=');
      const name = pair.slice(0, at).trim();
      const value = pair.slice(at + 1).trim();
      const expired = attributes.some((attribute) => /^\s*max-age=0\s*$/i.test(attribute)) || value === '' || value === '""';
      if (expired) this._cookies.delete(name);
      else this._cookies.set(name, value);
    }
    return answer;
  }
}

/** What a WebSocket did before it closed or went quiet. */
export interface SocketRun {
  /** 101 where the server took the socket, else the status it refused the upgrade with. */
  status: number;
  /** The messages received, text as it came and binary as `{binary: <length>}`. */
  messages: unknown[];
  /** The close code the server sent, or null where the run ended first. */
  close: number | null;
}

/** What to do on a WebSocket. */
export interface SocketPlan {
  /** Text messages to send once the socket is open, in order. */
  send?: string[];
  /** Stop after this many messages. */
  take?: number;
  /** Stop when nothing arrived for this long. */
  quietMs?: number;
}

/** One frame out: text, masked as a client's frames are. */
function frame(text: string): Buffer {
  const payload = Buffer.from(text, 'utf8');
  const mask = randomBytes(4);
  const header = payload.length < 126
    ? Buffer.from([0x81, 0x80 | payload.length])
    : Buffer.from([0x81, 0x80 | 126, payload.length >> 8, payload.length & 0xff]);
  const masked = Buffer.from(payload.map((byte, index) => byte ^ mask[index % 4]));
  return Buffer.concat([header, mask, masked]);
}

/**
 * Open a WebSocket, send what the plan says, and read until the server
 * closes it, the plan's count is reached, or nothing arrives for its window.
 * @param base The server's address.
 * @param target The path and query.
 * @param headers The handshake's headers beside the upgrade's own.
 * @param plan What to send and when to stop.
 * @returns What the socket did.
 */
export async function socket(base: string, target: string, headers: Headers, plan: SocketPlan = {}): Promise<SocketRun> {
  const url = new URL(base);
  const key = randomBytes(16).toString('base64');
  const quietMs = plan.quietMs ?? 500;
  return new Promise((resolve, reject) => {
    const request = http.request({
      host: url.hostname,
      port: url.port,
      path: target,
      agent: false,
      headers: { Connection: 'Upgrade', Upgrade: 'websocket', 'Sec-WebSocket-Version': '13', 'Sec-WebSocket-Key': key, ...headers },
    });
    request.on('error', reject);
    request.on('response', (response) => {
      response.resume();
      resolve({ status: response.statusCode ?? 0, messages: [], close: null });
    });
    request.on('upgrade', (response, stream: Duplex, head: Buffer) => {
      const accept = createHash('sha1').update(`${key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`).digest('base64');
      if (response.headers['sec-websocket-accept'] !== accept) {
        stream.destroy();
        reject(new Error('The server answered the WebSocket handshake with another key.'));
        return;
      }
      const run: SocketRun = { status: 101, messages: [], close: null };
      let pending = head;
      let quiet: NodeJS.Timeout | undefined;
      const finish = (): void => {
        clearTimeout(quiet);
        stream.destroy();
        resolve(run);
      };
      const rest = (): void => {
        clearTimeout(quiet);
        quiet = setTimeout(finish, quietMs);
      };
      const read = (): void => {
        // A server's frames are unmasked: two bytes, an extended length, then the payload.
        while (pending.length >= 2) {
          const opcode = pending[0] & 0x0f;
          let length = pending[1] & 0x7f;
          let offset = 2;
          if (length === 126) {
            if (pending.length < 4) return;
            length = pending.readUInt16BE(2);
            offset = 4;
          } else if (length === 127) {
            if (pending.length < 10) return;
            length = Number(pending.readBigUInt64BE(2));
            offset = 10;
          }
          if (pending.length < offset + length) return;
          const payload = pending.subarray(offset, offset + length);
          pending = pending.subarray(offset + length);
          if (opcode === 0x8) {
            run.close = payload.length >= 2 ? payload.readUInt16BE(0) : 1005;
            finish();
            return;
          }
          if (opcode === 0x1) run.messages.push(payload.toString('utf8'));
          else if (opcode === 0x2) run.messages.push({ binary: payload.length });
          if (plan.take !== undefined && run.messages.length >= plan.take) {
            finish();
            return;
          }
        }
      };
      stream.on('data', (chunk: Buffer) => {
        pending = Buffer.concat([pending, chunk]);
        rest();
        read();
      });
      stream.on('close', finish);
      stream.on('error', finish);
      for (const text of plan.send ?? []) stream.write(frame(text));
      rest();
      read();
    });
    request.end();
  });
}
