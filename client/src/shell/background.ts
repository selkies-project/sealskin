/**
 * SealSkin shell background script.
 *
 * Runs as the extension's background (MV3 service worker on Chrome, background
 * page on Firefox) and, in the mobile app and the web app, inside the host
 * window on top of the polyfill in `polyfill.ts`. It owns everything privileged:
 *
 *  - the E2EE handshake and encrypted fetch (`secureFetchInBackground`)
 *  - JWT signing with the stored private key
 *  - with an application key, in their place, plain HTTPS calls to the
 *    session port carrying the key as a bearer and this client's name (`keyFetch`)
 *  - in the web app, plain same-origin calls under the sign-in cookie
 *  - context menus, "send next download" interception, badge
 *  - the session-to-tab map and tab focus/close, and the origin a session opens on
 *  - the pending launch context handed to the popup
 *  - the Chrome streaming-download fetch handler
 *
 * Served pages never talk to it directly; the host page (`host.ts`) relays
 * bridge requests through `chrome.runtime.sendMessage` (or `window.handleMessage`
 * on mobile). Every handler always answers with `{success, data|error}`.
 * @module
 */

import type { FetchOptions } from '../lib/bridge.ts';
import { arrayBufferToBase64, generateJwtNative } from '../lib/crypto-utils.ts';
import { HandshakeRefused, connect as e2eeConnect, serverKeyId, unpin } from '../lib/e2ee.ts';
import { probeSessionOrigin } from '../lib/session-origin.ts';
import { detectPlatform } from '../lib/platform.ts';
import { fields, isRecord, messageOf, numberOr, stringOr, type Fields } from '../lib/narrow.ts';
// Context menu titles per language. The build generates this module from
// `background.contextMenu` of src/i18n/*.json (see build.mjs); it is bundled
// because the menus are registered before any page could fetch a language file.
import { contextMenuTitles } from 'sealskin-i18n/context-menu';
// The web app signs in with a cookie and calls the plain API of its own origin.
const WEB = typeof __SHELL_TARGET__ !== 'undefined' && __SHELL_TARGET__ === 'ui';
// What this shell calls itself to the server when it signs in with an application key.
const CLIENT = detectPlatform(typeof __SHELL_TARGET__ !== 'undefined' ? __SHELL_TARGET__ : 'extension');
// Thrown where the web app cannot reach a session's own origin; the pages translate it.
const NO_SESSION_ORIGIN = 'noSessionOrigin';

const isServiceWorker = typeof ServiceWorkerGlobalScope !== 'undefined' && self instanceof ServiceWorkerGlobalScope;

/** Pending launch context kept in memory (Firefox, mobile, and File payloads). */
let pendingContext: unknown = null;

/** The stored connection, each field as the store holds it. */
type Config = Fields;

/** An E2EE session agreed with the server at `baseUrl`. */
interface Session {
  key: CryptoKey;
  id: string;
  baseUrl: string;
}

/** The session in use, or null until a call needs one and after anything that ends it. */
let session: Session | null = null;

/**
 * Servers (`<address>:<session port>`) that have answered over https. The
 * plain http API port is a stage before a self-signed certificate is
 * accepted; once https has worked, a failure there is a certificate to accept
 * again (browsers forget the exception after a while) or something on the
 * path blocking the port, so the served pages are not framed over http again
 * until the user says so (`allowPlainHttp`, for the rest of the browser
 * session). Kept apart from the configuration and out of the bridge's reach.
 */
const HTTPS_SEEN_KEY = 'sealskinHttpsSeen';
const HTTP_ALLOWED_KEY = 'sealskinHttpAllowed';
/** Prefix of the handshake failure the host answers with its held-https panel. */
const HTTPS_HELD = 'https-held: ';
// The session store outlives the service worker but not the browser; the mobile shell has none.
const sessionStore = chrome.storage && chrome.storage.session;
const httpAllowedInMemory: Record<string, boolean> = {};

function serverOf(config: Config | null): string | null {
  return config && config.serverIp && config.sessionPort ? `${config.serverIp}:${config.sessionPort}` : null;
}

async function httpsSeen(server: string): Promise<boolean> {
  const { [HTTPS_SEEN_KEY]: seen } = await chrome.storage.local.get(HTTPS_SEEN_KEY);
  return Boolean(isRecord(seen) && seen[server]);
}

async function markHttpsSeen(server: string): Promise<void> {
  const { [HTTPS_SEEN_KEY]: seen } = await chrome.storage.local.get(HTTPS_SEEN_KEY);
  if (isRecord(seen) && seen[server]) return;
  await chrome.storage.local.set({ [HTTPS_SEEN_KEY]: { ...fields(seen), [server]: true } });
}

async function plainHttpAllowed(server: string): Promise<boolean> {
  if (!sessionStore) return Boolean(httpAllowedInMemory[server]);
  const { [HTTP_ALLOWED_KEY]: allowed } = await sessionStore.get(HTTP_ALLOWED_KEY);
  return Boolean(isRecord(allowed) && allowed[server]);
}

async function allowPlainHttpFor(server: string): Promise<void> {
  httpAllowedInMemory[server] = true;
  if (!sessionStore) return;
  const { [HTTP_ALLOWED_KEY]: allowed } = await sessionStore.get(HTTP_ALLOWED_KEY);
  await sessionStore.set({ [HTTP_ALLOWED_KEY]: { ...fields(allowed), [server]: true } });
}

/** Storage keys the served pages may read and write through the bridge. */
const STORAGE_ALLOWED_EXACT = new Set(['simple_launch_profile', 'home_layout', 'sealskinPendingConfig']);
const STORAGE_ALLOWED_PREFIX = 'workflow_profile_';

function isAllowedStorageKey(key: unknown): key is string {
  return typeof key === 'string' && (STORAGE_ALLOWED_EXACT.has(key) || key.startsWith(STORAGE_ALLOWED_PREFIX));
}

/** The tab each session was opened in, by session id. */
async function getSessionTabMap(): Promise<Fields> {
  const result = await chrome.storage.local.get('sessionTabMap');
  return fields(result.sessionTabMap);
}

async function saveSessionTabMap(map: Fields): Promise<void> {
  await chrome.storage.local.set({ sessionTabMap: map });
}

async function encryptAesGcm(key: CryptoKey, data: string): Promise<{ iv: string; ciphertext: string }> {
  const iv = crypto.getRandomValues(new Uint8Array(12));
  const encodedData = new TextEncoder().encode(data);
  const ciphertext = await crypto.subtle.encrypt({
    name: 'AES-GCM',
    iv: iv
  }, key, encodedData);
  return {
    iv: arrayBufferToBase64(iv.buffer),
    ciphertext: arrayBufferToBase64(ciphertext)
  };
}

/**
 * Decrypt an answer's envelope. Its two fields are decoded as whatever the
 * answer held there, so one that is no envelope fails in `atob`, which
 * `secureFetchInBackground` takes for a session the server no longer knows.
 */
async function decryptAesGcm(key: CryptoKey, iv: unknown, ciphertext: unknown): Promise<string> {
  const ivBuffer = Uint8Array.from(atob(String(iv)), c => c.charCodeAt(0));
  const ciphertextBuffer = Uint8Array.from(atob(String(ciphertext)), c => c.charCodeAt(0));
  const decrypted = await crypto.subtle.decrypt({
    name: 'AES-GCM',
    iv: ivBuffer
  }, key, ciphertextBuffer);
  return new TextDecoder().decode(decrypted);
}

/**
 * Establish the E2EE session (`lib/e2ee.ts`). Tries the https session port
 * first and falls back to the plain http API port (Chrome allows E2EE over
 * http for servers with a self-signed certificate that has not been accepted
 * yet), except for a server that has answered over https before
 * (`HTTPS_SEEN_KEY`): its failure is reported with the HTTPS_HELD prefix
 * instead. A server this client has completed the second handshake version
 * with is pinned by its key in `chrome.storage.local`, out of the bridge's
 * reach, and from then on, like a server whose key file says `"e2ee": 2`,
 * must answer in that version.
 * @param config The stored connection.
 * @returns The session, which is the one in use from here on.
 * @throws HandshakeRefused For an answer the handshake refuses.
 * @throws Error With the HTTPS_HELD prefix where plain http waits for the user, else what each port failed with.
 */
async function performHandshake(config: Config): Promise<Session> {
  console.log('[SealSkin E2EE] Performing handshake...');
  const { serverIp, apiPort, sessionPort, serverPublicKey } = config;

  if (!serverIp || !apiPort || typeof serverPublicKey !== 'string' || !serverPublicKey) {
    throw new Error('Server IP, API Port, or Server Public Key is not configured.');
  }

  const tryHandshake = async (baseUrl: string): Promise<Session> => {
    const agreed = await e2eeConnect({
      baseUrl,
      serverPublicKey,
      keyFileVersion: config.e2ee,
      storage: chrome.storage.local,
      fetch: (url, init) => fetch(url, init),
      crypto,
    });
    console.log(`[SealSkin E2EE] Handshake version ${agreed.version}${agreed.kem ? ' with ML-KEM-768 and RSA' : ' with RSA'}.`);
    if (!agreed.id) throw new Error('Handshake failed: the server named no session.');
    return { key: agreed.key, id: agreed.id, baseUrl };
  };

  const server = serverOf(config);
  const held = server !== null && await httpsSeen(server) && !(await plainHttpAllowed(server));
  const endpoints = [];
  if (sessionPort) endpoints.push(`https://${serverIp}:${sessionPort}`);
  if (!held) endpoints.push(`http://${serverIp}:${apiPort}`);

  let lastError: unknown;
  let refused: HandshakeRefused | null = null;
  const failures: string[] = [];
  for (const url of endpoints) {
    try {
      const agreed = await tryHandshake(url);
      session = agreed;
      console.log(`[SealSkin E2EE] Handshake successful using ${url}`);
      if (server && url.startsWith('https://')) await markHttpsSeen(server);
      return agreed;
    } catch (e) {
      console.warn(`[SealSkin E2EE] Handshake failed on ${url}:`, e);
      lastError = e;
      if (e instanceof HandshakeRefused) refused = e;
      failures.push(describeNetworkError(url, e));
    }
  }
  // A refused answer is the server's (or something posing as it), not the connection's: no plain-HTTP offer for it.
  if (refused) throw refused;
  if (failures.length) throw new Error(`${held ? HTTPS_HELD : ''}${failures.join(' ')}`);
  throw lastError || new Error('Handshake failed on all attempted ports.');
}

async function getConfig(): Promise<Config | null> {
  const { sealskinConfig } = await chrome.storage.local.get('sealskinConfig');
  return isRecord(sealskinConfig) ? sealskinConfig : null;
}

/** The session in use, agreed first where there is none; again where the connection changed meanwhile. */
async function ensureSession(): Promise<Session> {
  while (!session) {
    const sealskinConfig = await getConfig();
    if (!sealskinConfig) throw new Error('Extension is not configured.');
    await performHandshake(sealskinConfig);
  }
  return session;
}

/** Retry schedule (ms) for network-level failures such as ERR_NETWORK_CHANGED. */
const NETWORK_RETRY_DELAYS_MS = [1000, 2000, 3000, 4000];

/**
 * True for errors thrown by fetch() itself (no HTTP response): DNS/TLS
 * failures, connection resets, and Chrome's ERR_NETWORK_CHANGED, which fires
 * on the docker host whenever a session container brings up an interface.
 */
function isNetworkError(error: unknown): boolean {
  if (!error) return false;
  if (error instanceof TypeError) return true;
  const msg = String(messageOf(error) || error);
  return /Failed to fetch|NetworkError|network changed|ERR_NETWORK|ERR_CONNECTION|Load failed|ECONN|^Could not connect to/i.test(msg);
}

/**
 * Turn an opaque fetch failure into something a user can act on. Browsers do
 * not expose TLS details to scripts, so an https failure is described with
 * the likely causes (expired or untrusted certificate, server down).
 */
function describeNetworkError(baseUrl: string | null, error: unknown): string {
  const msg = String(messageOf(error) || error);
  if (!isNetworkError(error)) return msg;
  if (msg.startsWith('Could not connect to')) return msg;
  if (baseUrl && baseUrl.startsWith('https://')) {
    return `Could not connect to ${baseUrl}. The server may be down, or its TLS certificate may be expired, untrusted, or for a different host name. Open ${baseUrl} in a browser tab to check the certificate.`;
  }
  return `Could not connect to ${baseUrl}. The server may be down, the port may not be reachable, or your network changed. (${msg})`;
}

const sleep = (ms: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms));

/**
 * The options of an API call as a message carries them (`FetchOptions` of
 * `lib/bridge.ts`): the method, the headers, and the body, each where it is
 * of its type.
 */
function fetchOptions(value: unknown): FetchOptions {
  const { method, headers, body } = fields(value);
  const options: FetchOptions = {};
  if (typeof method === 'string') options.method = method;
  if (isRecord(headers)) options.headers = Object.fromEntries(Object.entries(headers).map(([name, held]) => [name, String(held)]));
  if (typeof body === 'string') options.body = body;
  return options;
}

/**
 * The web app's API call: JSON as it is, on this origin, under the sign-in
 * cookie. No `X-Session-ID` goes with it, which is how the server tells it
 * from an encrypted call.
 */
async function plainFetch(url: string, options: FetchOptions = {}): Promise<unknown> {
  const headers = { ...options.headers };
  // One key per logical request so a retried POST is executed once server-side.
  if ((options.method || 'GET').toUpperCase() !== 'GET') headers['X-Idempotency-Key'] = crypto.randomUUID();
  if (options.body) headers['Content-Type'] = 'application/json';
  for (let attempt = 0; ; attempt++) {
    try {
      const response = await fetch(url, { ...options, headers, credentials: 'same-origin' });
      const text = response.status === 204 ? '' : await response.text();
      if (!response.ok) throw new Error(`HTTP error! status: ${response.status} - ${text}`);
      return text ? JSON.parse(text) : null;
    } catch (error) {
      if (!isNetworkError(error)) throw error;
      if (attempt >= NETWORK_RETRY_DELAYS_MS.length) throw new Error(describeNetworkError(location.origin, error), { cause: error });
      await sleep(NETWORK_RETRY_DELAYS_MS[attempt]);
    }
  }
}

/**
 * The address a configuration with an application key reaches the server at: HTTPS on the session
 * port, under `/companion/`, the lane a reverse proxy that signs users in lets through for the apps.
 */
const keyBase = (config: Config): string => `https://${config.serverIp}:${config.sessionPort || config.apiPort || '443'}/companion`;

/**
 * The companion apps' API call with an application key: JSON as it is over
 * HTTPS to the session port, the key as a bearer, this client's name beside
 * it. No handshake and no envelope; TLS alone protects it, so the plain
 * `http://` fallback of the key-file clients does not exist here.
 */
async function keyFetch(url: string, options: FetchOptions, config: Config): Promise<unknown> {
  const headers: Record<string, string> = { ...options.headers, Authorization: `Bearer ${config.applicationKey}`, 'X-SealSkin-App': CLIENT };
  // One key per logical request so a retried POST is executed once server-side.
  if ((options.method || 'GET').toUpperCase() !== 'GET') headers['X-Idempotency-Key'] = crypto.randomUUID();
  if (options.body) headers['Content-Type'] = 'application/json';
  const base = keyBase(config);
  for (let attempt = 0; ; attempt++) {
    try {
      const response = await fetch(`${base}${url}`, { ...options, headers, credentials: 'omit' });
      const text = response.status === 204 ? '' : await response.text();
      if (!response.ok) throw new Error(`HTTP error! status: ${response.status} - ${text}`);
      return text ? JSON.parse(text) : null;
    } catch (error) {
      if (!isNetworkError(error)) throw error;
      if (attempt >= NETWORK_RETRY_DELAYS_MS.length) throw new Error(describeNetworkError(base, error), { cause: error });
      await sleep(NETWORK_RETRY_DELAYS_MS[attempt]);
    }
  }
}

/**
 * Encrypted API call. Adds the user's JWT to every `/api/` request except the
 * handshake (the pages no longer sign anything themselves).
 * @param url Path beginning with `/api/`.
 * @param options The method, the headers, and the body.
 * @returns The decrypted JSON body, or null for an empty answer.
 */
async function secureFetchInBackground(url: string, options: FetchOptions = {}): Promise<unknown> {
  if (WEB) return plainFetch(url, options);
  const keyConfig = await getConfig();
  if (keyConfig && keyConfig.applicationKey) return keyFetch(url, options, keyConfig);
  // One key per logical request so a retried POST is executed once server-side.
  const idempotencyKey = (options.method || 'GET').toUpperCase() === 'GET' ? null : crypto.randomUUID();
  let sessionRetried = false;
  let networkRetries = 0;
  for (;;) {
    let baseUrlForError = session ? session.baseUrl : null;
    try {
      const sealskinConfig = await getConfig();
      if (!sealskinConfig || !sealskinConfig.serverIp || !sealskinConfig.apiPort) {
        throw new Error('Extension is not configured.');
      }

      const currentSession = await ensureSession();
      if (url.startsWith('/api/') && !url.startsWith('/api/handshake')) {
        const jwt = await generateJwtNative(String(sealskinConfig.clientPrivateKey), String(sealskinConfig.username), currentSession.id);
        options.headers = {
          ...options.headers,
          'Authorization': `Bearer ${jwt}`
        };
      }

      baseUrlForError = currentSession.baseUrl;
      const fullUrl = `${currentSession.baseUrl}${url}`;
      const headers: Record<string, string> = { ...options.headers, 'X-Session-ID': currentSession.id };
      if (idempotencyKey) headers['X-Idempotency-Key'] = idempotencyKey;
      let body = options.body;

      if (body) {
        const encryptedPayload = await encryptAesGcm(currentSession.key, body);
        body = JSON.stringify(encryptedPayload);
        headers['Content-Type'] = 'application/json';
      }

      const response = await fetch(fullUrl, { ...options, headers, body });

      if (response.status === 204 || response.status === 200 && response.headers.get('Content-Length') === '0') {
        return null;
      }

      const responseText = await response.text();

      if (!response.ok) {
        throw new Error(`HTTP error! status: ${response.status} - ${responseText}`);
      }

      const encryptedResponse = fields(JSON.parse(responseText));
      const decryptedData = await decryptAesGcm(currentSession.key, encryptedResponse.iv, encryptedResponse.ciphertext);
      return JSON.parse(decryptedData);

    } catch (error) {
      console.log('[SealSkin SecureFetchInBackground]', error);
      const message = String(messageOf(error) || error);
      const isSessionError = message.includes('atob') ||
        message.includes('decryption') ||
        message.includes('HTTP error! status: 400');

      if (isSessionError && !sessionRetried) {
        sessionRetried = true;
        console.log('[SealSkin] Detected session error, resetting session and retrying...');
        session = null;
        continue;
      }
      if (isNetworkError(error) && networkRetries < NETWORK_RETRY_DELAYS_MS.length) {
        const delay = NETWORK_RETRY_DELAYS_MS[networkRetries++];
        console.log(`[SealSkin] Network error, retrying in ${delay}ms (${networkRetries}/${NETWORK_RETRY_DELAYS_MS.length})...`);
        await sleep(delay);
        continue;
      }
      if (isNetworkError(error)) {
        throw new Error(describeNetworkError(baseUrlForError, error), { cause: error });
      }
      throw error;
    }
  }
}

function getSessionUrlBase(config: Config): string | null {
  if (!config.serverIp || !config.sessionPort) return null;
  return `https://${config.serverIp}:${config.sessionPort}`;
}

const SESSION_PATH = /^\/[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}\//i;
const ROOM_PATH = /^\/room\/[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}(?:[/?]|$)/i;
// A web sign-in's collaboration room is served on its session's own origin too.
const opensOnOwnOrigin = (sessionUrl: string): boolean => SESSION_PATH.test(sessionUrl) || (WEB && ROOM_PATH.test(sessionUrl));

// The web app keeps the session domain in memory: pages on its origin can rewrite its storage.
let webSessionDomain = '';
// Whether the server serves a web sign-in's sessions on origins of their own (`session_isolation`).
// A key-file or application-key client's session is served from the server's origin either way,
// however the server is named, so the extension and the apps open their launches there.
let webSessionIsolation = false;

/** Keep the session domain the server's status names, which the probe tries first, and whether sessions have their own origins. */
async function noteSessionDomain(status: unknown): Promise<void> {
  if (!isRecord(status) || typeof status.session_domain !== 'string') return;
  if (WEB) {
    webSessionDomain = status.session_domain;
    webSessionIsolation = Boolean(status.session_isolation);
    return;
  }
  const { sealskinSessionDomain } = await chrome.storage.local.get('sealskinSessionDomain');
  if (sealskinSessionDomain !== status.session_domain) await chrome.storage.local.set({ sealskinSessionDomain: status.session_domain });
}

async function sessionDomain(): Promise<string> {
  if (WEB) return webSessionDomain;
  const { sealskinSessionDomain } = await chrome.storage.local.get('sealskinSessionDomain');
  return stringOr(sealskinSessionDomain) || '';
}
const sessionOriginProbes = new Map<string, Promise<string | null>>();

/**
 * The name under which this browser reaches a session's own origin,
 * `<session id>.<suffix>` (see `probeSessionOrigin`), probed once per server
 * and session domain; a probe that found none runs again at the next ask. A
 * session opened on its own origin shares no storage, cookies, or service
 * workers with the web app or other sessions, and one opened on the shared
 * origin is served as it always was; the web app opens a session on its own
 * origin or not at all.
 * @param config The stored connection.
 * @returns The suffix, or null for the shared origin.
 */
async function sessionOriginSuffix(config: Config | null): Promise<string | null> {
  const { serverIp: host, sessionPort: port } = config || {};
  if (typeof host !== 'string' || !host || !isPort(port) || !port) return null;
  const key = `${host}:${port}|${await sessionDomain()}`;
  let probe = sessionOriginProbes.get(key);
  if (!probe) {
    probe = probeSessionOrigin(host, port, key.split('|')[1]);
    sessionOriginProbes.set(key, probe);
    void probe.then((suffix) => { if (!suffix) sessionOriginProbes.delete(key); });
  }
  return probe;
}

/** Whether a stored port is one: the connect page stores its text, and a key file may hold a number. */
function isPort(value: unknown): value is string | number {
  return typeof value === 'string' || typeof value === 'number';
}

function sessionHref(config: Config, sessionId: unknown, sessionUrl: unknown, suffix: unknown): string {
  if (!suffix) return `${getSessionUrlBase(config)}${sessionUrl}`;
  return `https://${sessionId}.${suffix}:${config.sessionPort}${sessionUrl}`;
}

// --- Pending launch context ---------------------------------------------------

/** True when the context can round-trip through chrome.storage (no File). */
function isJsonSafeContext(context: unknown): boolean {
  return !isRecord(context) || !(context.file instanceof Blob);
}

async function setPendingContext(context: unknown): Promise<void> {
  pendingContext = context || null;
  if (context && isServiceWorker && isJsonSafeContext(context)) {
    await chrome.storage.local.set({ sealskinContext: context });
  } else if (isServiceWorker) {
    await chrome.storage.local.remove('sealskinContext');
  }
}

async function takePendingContext(): Promise<unknown> {
  if (pendingContext) {
    const ctx = pendingContext;
    pendingContext = null;
    if (isServiceWorker) await chrome.storage.local.remove('sealskinContext');
    return ctx;
  }
  const data = await chrome.storage.local.get('sealskinContext');
  if (data.sealskinContext) {
    await chrome.storage.local.remove('sealskinContext');
    return data.sealskinContext;
  }
  return null;
}

// --- Message handling ---------------------------------------------------------

/** What answers one type of message, from its payload. */
type Handler = (payload: Fields) => Promise<unknown>;

const handlers: Record<string, Handler | undefined> = {
  async secureFetch(payload) {
    const url = String(payload.url);
    const data = await secureFetchInBackground(url, fetchOptions(payload.options));
    if (url.split('?')[0] === '/api/admin/status') {
      await noteSessionDomain(data);
      // Probed while the user picks an application, the session origin is known by the launch.
      if (WEB && webSessionIsolation) getConfig().then(sessionOriginSuffix).catch(() => {});
    }
    return data;
  },

  async getUiBase() {
    if (WEB) return location.origin;
    const config = await getConfig();
    if (config && config.applicationKey) {
      // The key is tried first, so the host learns of a dormant or revoked key before any page does.
      await keyFetch('/api/admin/status', { method: 'POST', body: '{}' }, config);
      return keyBase(config);
    }
    const currentSession = await ensureSession();
    return currentSession.baseUrl;
  },

  // The user's word, from the host's held-https panel, for the rest of the browser session.
  async allowPlainHttp() {
    const server = serverOf(await getConfig());
    if (server) await allowPlainHttpFor(server);
    session = null;
    return {};
  },

  // The web app asks ahead of a launch, so the answer is known by the click.
  async sessionOrigin() {
    return sessionOriginSuffix(await getConfig());
  },

  async getPublicConfig() {
    const config = await getConfig();
    if (!config) return null;
    const publicConfig = { ...config };
    delete publicConfig.clientPrivateKey;
    delete publicConfig.applicationKey;
    // The host learns that a key is held, never the key.
    return { ...publicConfig, applicationKeyHeld: Boolean(config.applicationKey) };
  },

  async getFullConfig() {
    const { sealskinConfig, sealskinPendingConfig } = await chrome.storage.local.get(['sealskinConfig', 'sealskinPendingConfig']);
    return { config: sealskinConfig || null, pendingConfig: sealskinPendingConfig || null };
  },

  // `keyFile`: the connect page took the configuration from a key file just imported, which lifts the
  // server's E2EE pin (`lib/e2ee.ts`): the file's `e2ee` says what the server is taken at from now on.
  async saveConfig({ config, keyFile }) {
    if (!isRecord(config)) throw new Error('Invalid configuration.');
    await chrome.storage.local.set({ sealskinConfig: config });
    session = null;
    if (keyFile === true && typeof config.serverPublicKey === 'string' && config.serverPublicKey) {
      // A key that does not parse is reported by the handshake that follows.
      const keyId = await serverKeyId(crypto.subtle, config.serverPublicKey).catch(() => null);
      if (keyId) await unpin(chrome.storage.local, keyId);
    }
    return {};
  },

  async clearConfig() {
    await chrome.storage.local.remove(['sealskinConfig', 'sealskinPendingConfig']);
    session = null;
    return {};
  },

  async updateConfig(partial) {
    const config = await getConfig();
    if (!config) throw new Error('Extension is not configured.');
    if (partial.searchEngineUrl !== undefined) config.searchEngineUrl = partial.searchEngineUrl;
    if (partial.userSettings !== undefined) config.userSettings = partial.userSettings;
    await chrome.storage.local.set({ sealskinConfig: config });
    return {};
  },

  async getContext() {
    return takePendingContext();
  },

  async setContext({ context }) {
    await setPendingContext(context);
    return {};
  },

  async storageGet({ keys }) {
    if (keys === null || keys === undefined) {
      const all = await chrome.storage.local.get(null);
      const result: StoredItems = {};
      for (const key of Object.keys(all)) {
        if (isAllowedStorageKey(key)) result[key] = all[key];
      }
      return result;
    }
    const list = (Array.isArray(keys) ? keys : [keys]).filter(isAllowedStorageKey);
    return list.length ? chrome.storage.local.get(list) : {};
  },

  async storageSet(payload) {
    const items = fields(payload.items);
    const filtered: StoredItems = {};
    for (const key of Object.keys(items)) {
      if (isAllowedStorageKey(key)) filtered[key] = items[key];
    }
    if (Object.keys(filtered).length) await chrome.storage.local.set(filtered);
    return {};
  },

  async storageRemove({ keys }) {
    const list = (Array.isArray(keys) ? keys : [keys]).filter(isAllowedStorageKey);
    if (list.length) await chrome.storage.local.remove(list);
    return {};
  },

  async openPopup() {
    if (chrome.action && chrome.action.openPopup) await chrome.action.openPopup();
    return {};
  },

  async createTabAndTrack({ sessionId, session_url }) {
    const config = await getConfig();
    if (!config) throw new Error('Extension is not configured.');
    const own = WEB && webSessionIsolation && opensOnOwnOrigin(String(session_url));
    const suffix = own ? await sessionOriginSuffix(config) : null;
    // The server serves a web sign-in's session on its own origin alone.
    if (WEB && own && !suffix) throw new Error(NO_SESSION_ORIGIN);
    const newTab = await chrome.tabs.create({ url: sessionHref(config, sessionId, session_url, suffix) });
    const map = await getSessionTabMap();
    if (newTab && newTab.id) {
      map[String(sessionId)] = newTab.id;
      await saveSessionTabMap(map);
    }
    return {};
  },

  async focusOrCreateTab(payload) {
    const sess = fields(payload.session);
    const sessionId = String(sess.session_id);
    const map = await getSessionTabMap();
    const tabId = numberOr(map[sessionId]);

    if (tabId) {
      try {
        const updatedTab = await chrome.tabs.update(tabId, { active: true });
        if (updatedTab && chrome.windows && chrome.windows.update) {
          await chrome.windows.update(updatedTab.windowId, { focused: true });
        }
        return {};
      } catch (e) {
        console.log(`Tab ${tabId} could not be focused, will create a new one. Error: ${messageOf(e)}`);
        delete map[sessionId];
        await saveSessionTabMap(map);
      }
    }

    const config = await getConfig();
    if (!config) throw new Error('Extension is not configured.');
    const own = WEB ? webSessionIsolation && opensOnOwnOrigin(String(sess.session_url)) : sess.own_origin;
    const probed = own ? await sessionOriginSuffix(config) : null;
    if (WEB && own && !probed) throw new Error(NO_SESSION_ORIGIN);
    const suffix = own ? probed || config.serverIp : null;
    const newTab = await chrome.tabs.create({ url: sessionHref(config, sess.session_id, sess.session_url, suffix) });
    if (newTab && newTab.id) {
      map[sessionId] = newTab.id;
      await saveSessionTabMap(map);
    }
    return {};
  },

  async closeSession(payload) {
    const sessionId = String(payload.sessionId);
    const map = await getSessionTabMap();
    const tabId = numberOr(map[sessionId]);
    if (tabId) {
      try {
        await chrome.tabs.remove(tabId);
      } catch (e) { /* tab already gone */ }
    }
    await secureFetchInBackground(`/api/sessions/${sessionId}`, { method: 'DELETE' });
    delete map[sessionId];
    await saveSessionTabMap(map);
    return {};
  },

  async openExternal({ url }) {
    await chrome.tabs.create({ url: String(url) });
    return {};
  },
};

/**
 * Dispatch one message. Works both as a `chrome.runtime.onMessage` listener and
 * as `window.handleMessage` on mobile. Always answers.
 */
const handleMessage: ChromeMessageListener = (request, _sender, sendResponse) => {
  const handler = isRecord(request) && typeof request.type === 'string' ? handlers[request.type] : undefined;
  if (!isRecord(request) || !handler) {
    sendResponse({ success: false, error: `Unknown message type: ${isRecord(request) ? request.type : request}` });
    return false;
  }
  void (async () => {
    try {
      const data = await handler(fields(request.payload));
      sendResponse({ success: true, data });
    } catch (error) {
      // A refused handshake keeps its code, which the host shows a panel of its own by.
      sendResponse({ success: false, error: messageOf(error), ...(error instanceof HandshakeRefused ? { code: error.code } : {}) });
    }
  })();
  return true;
};

if (typeof chrome !== 'undefined' && chrome.runtime && chrome.runtime.onMessage) {
  chrome.runtime.onMessage.addListener(handleMessage);
}

if (typeof window !== 'undefined') {
  window.handleMessage = handleMessage;
}

chrome.storage.onChanged.addListener((changes, namespace) => {
  if (namespace === 'local' && changes.sealskinConfig) {
    session = null;
  }
});

// --- Context Menu and Download Logic -----------------------------------------

function contextMenuLabel(key: string): string {
  const lang = (chrome.i18n && chrome.i18n.getUILanguage ? chrome.i18n.getUILanguage() : 'en').split('-')[0];
  const table = contextMenuTitles[lang] || contextMenuTitles.en;
  return table[key] || contextMenuTitles.en[key];
}

const contextMenus = chrome.contextMenus;
if (chrome.runtime && chrome.runtime.onInstalled && contextMenus && contextMenus.create) {
  chrome.runtime.onInstalled.addListener(() => {
    contextMenus.create({
      id: 'sealskin-open-url',
      title: contextMenuLabel('openUrl'),
      contexts: ['link']
    });
    contextMenus.create({
      id: 'sealskin-open-file',
      title: contextMenuLabel('openFile'),
      contexts: ['link']
    });
    contextMenus.create({
      id: 'sealskin-send-media',
      title: contextMenuLabel('sendMedia'),
      contexts: ['image', 'video', 'audio']
    });
    contextMenus.create({
      id: 'sealskin-search-selection',
      title: contextMenuLabel('searchText'),
      contexts: ['selection']
    });
    if (isServiceWorker) {
      contextMenus.create({
        id: 'sealskin-intercept-next-download',
        title: contextMenuLabel('sendDownload'),
        contexts: ['page', 'selection']
      });
    }
  });
}

if (contextMenus && contextMenus.onClicked) {
  contextMenus.onClicked.addListener((info) => {
    const {
      menuItemId,
      linkUrl,
      srcUrl,
      selectionText
    } = info;
    if (menuItemId === 'sealskin-intercept-next-download') {
      void chrome.storage.local.set({
        'interceptNextDownload': {
          active: true,
          timestamp: Date.now()
        }
      });
      chrome.action.setBadgeText({
        text: '...'
      });
      return;
    }

    let context: Fields | null = null;

    // A click that carries no address names its file as one that does not parse.
    const getFilenameFromUrl = (url: string | undefined): string => {
      try {
        const pathname = new URL(String(url)).pathname;
        return pathname.substring(pathname.lastIndexOf('/') + 1) || 'file_from_url';
      } catch (e) {
        console.warn('Could not parse URL to get filename:', url);
        return 'unknown_file';
      }
    };

    if (menuItemId === 'sealskin-open-url') {
      context = {
        action: 'url',
        targetUrl: linkUrl
      };
    } else if (menuItemId === 'sealskin-open-file') {
      context = {
        action: 'file',
        targetUrl: linkUrl,
        filename: getFilenameFromUrl(linkUrl)
      };
    } else if (menuItemId === 'sealskin-send-media') {
      context = {
        action: 'file',
        targetUrl: srcUrl,
        filename: getFilenameFromUrl(srcUrl)
      };
    } else if (menuItemId === 'sealskin-search-selection') {
      context = {
        action: 'search',
        selectionText: selectionText
      };
    }

    if (context) {
      if (isServiceWorker) {
        void chrome.storage.local.set({
          'sealskinContext': context
        }, () => void chrome.action.openPopup?.());
      } else {
        pendingContext = context;
        void chrome.action.openPopup?.();
      }
    }
  });
}

const downloads = chrome.downloads;
if (downloads && downloads.onDeterminingFilename) {
  downloads.onDeterminingFilename.addListener((downloadItem, suggest) => {
    void (async () => {
      const data = await chrome.storage.local.get('interceptNextDownload');
      const interceptConfig = data.interceptNextDownload;
      if (isRecord(interceptConfig) && interceptConfig.active && (Date.now() - Number(interceptConfig.timestamp) < 60000)) {
        await chrome.storage.local.remove('interceptNextDownload');
        chrome.action.setBadgeText({
          text: ''
        });
        await downloads.cancel(downloadItem.id);
        await chrome.storage.local.set({
          'sealskinContext': {
            action: 'file',
            targetUrl: downloadItem.url,
            filename: downloadItem.filename
          }
        });
        void chrome.action.openPopup?.();
      } else suggest();
    })();
    return true;
  });
}

if (isServiceWorker) {
  self.addEventListener('fetch', (event) => {
    const url = new URL(event.request.url);
    if (url.protocol === 'chrome-extension:' && url.pathname === '/download-stream') {
      event.respondWith(handleStreamingDownload(event.request));
    }
  });
}

async function handleStreamingDownload(request: Request): Promise<Response> {
  const url = new URL(request.url);
  const home = url.searchParams.get('home');
  const path = String(url.searchParams.get('path'));
  const filename = url.searchParams.get('filename') || path.split('/').pop();

  try {
    const stream = new ReadableStream({
      async start(controller) {
        let chunkIndex = 0;
        let isLastChunk = false;
        try {
          while (!isLastChunk) {
            const params = new URLSearchParams({ path, chunk_index: String(chunkIndex) });
            const apiUrl = `/api/files/download/chunk/${home}?${params.toString()}`;
            const response = await secureFetchInBackground(apiUrl, { method: 'GET' });
            if (!isRecord(response)) throw new TypeError('The server answered no chunk.');

            if (typeof response.chunk_data_b64 === 'string' && response.chunk_data_b64) {
              const binaryString = atob(response.chunk_data_b64);
              const len = binaryString.length;
              const bytes = new Uint8Array(len);
              for (let i = 0; i < len; i++) {
                bytes[i] = binaryString.charCodeAt(i);
              }
              controller.enqueue(bytes);
            }
            isLastChunk = Boolean(response.is_last_chunk);
            chunkIndex++;
          }
          controller.close();
        } catch (error) {
          console.error('[SealSkin BG] Streaming download failed:', error);
          controller.error(error);
        }
      }
    });

    return new Response(stream, {
      headers: { 'Content-Disposition': `attachment; filename="${filename}"`, 'Content-Type': 'application/octet-stream' }
    });
  } catch (error) {
    console.error('[SealSkin BG] Failed to create download stream response:', error);
    return new Response(`Streaming download failed: ${messageOf(error)}`, { status: 500 });
  }
}
