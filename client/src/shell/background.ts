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
import { pastGateway } from '../lib/api-error.ts';
import { attachmentHeaders } from '../lib/attachment.ts';
import { arrayBufferToBase64, generateJwtNative } from '../lib/crypto-utils.ts';
import { HandshakeRefused, connect as e2eeConnect, serverKeyId, unpin } from '../lib/e2ee.ts';
import { hasNamesUnder, namedBy, probeSessionOrigin } from '../lib/session-origin.ts';
import { localeOf } from '../lib/locale.ts';
import { fetchOverPage, type PlainRequest } from '../lib/page-fetch.ts';
import { sessionAddress, webAddress } from '../lib/tab-address.ts';
import { detectPlatform } from '../lib/platform.ts';
import { fields, isRecord, messageOf, numberOr, stringOr, type Fields } from '../lib/narrow.ts';
// Context menu titles per language. The build generates this module from
// `background.contextMenu` of src/i18n/*.json (see build.ts); it is bundled
// because the menus are registered before any page could fetch a language file.
import { contextMenuTitles } from 'sealskin-i18n/context-menu';
// The web app signs in with a cookie and calls the plain API of its own origin.
const WEB = typeof __SHELL_TARGET__ !== 'undefined' && __SHELL_TARGET__ === 'ui';
const EXTENSION = typeof __SHELL_TARGET__ === 'undefined' || __SHELL_TARGET__ === 'extension';
// What this shell calls itself to the server when it signs in with an application key.
const CLIENT = detectPlatform(typeof __SHELL_TARGET__ !== 'undefined' ? __SHELL_TARGET__ : 'extension');
/**
 * Whether the plain http API port may stand in where https fails: until the
 * user accepts the certificate, that is. Firefox takes no accepted certificate
 * for an extension's requests, so there it would be the connection for good.
 */
const PLAIN_HTTP = CLIENT !== 'firefox';
// Thrown where a session's own origin cannot be reached; the pages translate it.
const NO_SESSION_ORIGIN = 'noSessionOrigin';
/** The same of a session from before the server's isolation was turned off, which a new start puts within reach. */
const OLD_SESSION_ORIGIN = 'oldSessionOrigin';

/** This background's scope where it is a service worker, or null. */
const worker = typeof ServiceWorkerGlobalScope !== 'undefined' && self instanceof ServiceWorkerGlobalScope ? self : null;

/** The extension's pages that run the host (`host.ts`), which makes a request for the service worker. */
const HOST_PAGES = ['/host.html', '/popup.html', '/options.html'];

/** A request to the server: a page's where Chrome refuses the worker a certificate the user accepted. */
const serverFetch = (url: string, init: PlainRequest): Promise<Response> => (worker ? fetchOverPage(worker.clients, url, init, HOST_PAGES) : fetch(url, init));

/** The launch context waiting for the popup; see `contextStore`. */
let pendingContext: unknown = null;

/** The stored connection, each field as the store holds it. */
type Config = Fields;

/** An E2EE session agreed with the server at `baseUrl`. */
interface Session {
  key: CryptoKey;
  id: string;
  baseUrl: string;
  /** The connection it was agreed over, whose user signs its requests. */
  config: Config;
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

/**
 * Where the tab of each session is kept, by session id: a tab's number means
 * another tab in the browser's next run, so with this run where it can be.
 */
const TABS_KEY = 'sessionTabMap';
const tabStore = sessionStore || chrome.storage.local;
let tabsKept: Promise<unknown> = adoptTabs();

/**
 * Take over the tabs an earlier release noted in the lasting storage, so an
 * update amid open sessions opens none twice. Their numbers may be of an
 * earlier run of the browser: a tab counts only where its address is seen to
 * name the session.
 */
async function adoptTabs(): Promise<void> {
  if (!sessionStore) return;
  const { [TABS_KEY]: left } = await chrome.storage.local.get(TABS_KEY);
  if (!left) return;
  const map = { ...fields((await sessionStore.get(TABS_KEY))[TABS_KEY]) };
  for (const [sessionId, tabId] of Object.entries(fields(left))) {
    if (typeof tabId !== 'number' || sessionId in map) continue;
    const tab = await chrome.tabs.get?.(tabId).catch(() => null);
    if (tab?.url?.includes(sessionId)) map[sessionId] = tabId;
  }
  await sessionStore.set({ [TABS_KEY]: map });
  await chrome.storage.local.remove(TABS_KEY);
}

/**
 * Keep the tab of a session, or forget it. One change follows another: made
 * at once, the later would write the map without the earlier.
 * @param sessionId The session.
 * @param tabId Its tab; none to forget it.
 */
function keepSessionTab(sessionId: string, tabId?: number): Promise<unknown> {
  tabsKept = tabsKept.catch(() => {}).then(async () => {
    const map = { ...fields((await tabStore.get(TABS_KEY))[TABS_KEY]) };
    if (tabId) map[sessionId] = tabId;
    else delete map[sessionId];
    await tabStore.set({ [TABS_KEY]: map });
  });
  return tabsKept;
}

/**
 * The tab a session was opened in, where it still shows the session, whose
 * address carries its id. A browser that has no word yet on a tab's address,
 * or keeps it to itself, is taken at the number.
 * @param sessionId The session.
 * @returns The tab's id, or undefined where the user closed it or went elsewhere in it.
 */
async function sessionTab(sessionId: string): Promise<number | undefined> {
  await tabsKept.catch(() => {});
  const tabId = numberOr(fields((await tabStore.get(TABS_KEY))[TABS_KEY])[sessionId]);
  if (!tabId || !chrome.tabs.get) return tabId;
  try {
    const { url, pendingUrl } = await chrome.tabs.get(tabId);
    return !url || url === 'about:blank' || url.includes(sessionId) || pendingUrl?.includes(sessionId) ? tabId : undefined;
  } catch (e) {
    return undefined;
  }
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
 * instead, and except in Firefox (`PLAIN_HTTP`). A server this client has
 * completed the second handshake version with is pinned by its key in
 * `chrome.storage.local`, out of the bridge's reach, and from then on, like a
 * server whose key file says `"e2ee": 2`, must answer in that version.
 * @param config The stored connection.
 * @returns The session.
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
      fetch: serverFetch,
      crypto,
    });
    console.log(`[SealSkin E2EE] Handshake version ${agreed.version}${agreed.kem ? ' with ML-KEM-768 and RSA' : ' with RSA'}.`);
    if (!agreed.id) throw new Error('Handshake failed: the server named no session.');
    return { key: agreed.key, id: agreed.id, baseUrl, config };
  };

  const server = serverOf(config);
  const held = PLAIN_HTTP && server !== null && await httpsSeen(server) && !(await plainHttpAllowed(server));
  const endpoints = [];
  if (sessionPort) endpoints.push(`https://${serverIp}:${sessionPort}`);
  // A proxy may serve the API port over https, which is all Firefox reaches it by.
  if (!held) endpoints.push(`${PLAIN_HTTP ? 'http' : 'https'}://${serverIp}:${apiPort}`);

  let lastError: unknown;
  let refused: HandshakeRefused | null = null;
  const failures: string[] = [];
  for (const url of endpoints) {
    try {
      const agreed = await tryHandshake(url);
      console.log(`[SealSkin E2EE] Handshake successful using ${url}`);
      if (server && url.startsWith('https://')) await markHttpsSeen(server);
      return agreed;
    } catch (e) {
      console.warn(`[SealSkin E2EE] Handshake failed on ${url}:`, e);
      lastError = e;
      if (e instanceof HandshakeRefused) refused = e;
      if (PLAIN_HTTP || url === endpoints[0]) failures.push(describeNetworkError(url, e));
    }
  }
  // A refused answer is the server's (or something posing as it), not the connection's: no plain-HTTP offer for it.
  if (refused) throw refused;
  if (failures.length) throw new Error(`${held ? HTTPS_HELD : ''}${failures.join(' ')}`);
  throw lastError || new Error('Handshake failed on all attempted ports.');
}

/** How long a page waits to hear whether https answers by now. */
const HTTPS_CHECK_MS = 1500;

/** Leave a session over plain http once https answers: the user has accepted the certificate since. */
async function leavePlainHttp(config: Config | null): Promise<void> {
  const server = serverOf(config);
  if (!server || !session?.baseUrl.startsWith('http:')) return;
  const left = session;
  const answered = serverFetch(`https://${server}/api/ui/version`, { credentials: 'omit' }).then(() => true, () => false);
  if (await Promise.race([answered, sleep(HTTPS_CHECK_MS)]) && session === left) session = null;
}

async function getConfig(): Promise<Config | null> {
  const { sealskinConfig } = await chrome.storage.local.get('sealskinConfig');
  return isRecord(sealskinConfig) ? sealskinConfig : null;
}

/** What a session stands on: with any of it changed, the session is another connection's. */
const CONNECTION = ['serverIp', 'apiPort', 'sessionPort', 'serverPublicKey', 'e2ee', 'username', 'clientPrivateKey'];

/** The session in use, agreed first where there is none; again where the connection changed meanwhile. */
async function ensureSession(): Promise<Session> {
  while (!session) {
    const config = await getConfig();
    if (!config) throw new Error('Extension is not configured.');
    const agreed = await performHandshake(config);
    const now = await getConfig();
    if (now && CONNECTION.every((name) => now[name] === config[name])) session = agreed;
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
  // An answer of the server's may tell of a fetch of its own that failed.
  if (msg.startsWith('HTTP error!')) return false;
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
      const response = await serverFetch(`${base}${url}`, { ...options, headers, credentials: 'omit' });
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
        const jwt = await generateJwtNative(String(currentSession.config.clientPrivateKey), String(currentSession.config.username), currentSession.id);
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

      const response = await serverFetch(fullUrl, { ...options, headers, body });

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

const SESSION_PATH = /^\/[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}\//i;
const ROOM_PATH = /^\/room\/[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}(?:[/?]|$)/i;
// A web sign-in's collaboration room is served on its session's own origin too.
const opensOnOwnOrigin = (sessionUrl: string): boolean => SESSION_PATH.test(sessionUrl) || (WEB && ROOM_PATH.test(sessionUrl));

// The web app keeps the names sessions open on in memory: pages on its origin can rewrite its storage.
let webSessionNames = '';
// Whether the server serves a web sign-in's sessions on origins of their own (`session_isolation`).
// The extension and the apps go by what the server says of each session (`own_origin`): one of an
// application key is served as a web sign-in's is, one of a key file from the server's own origin.
let webSessionIsolation = false;

/** Keep the names the server's status gives sessions, which the probe tries first, and whether sessions have their own origins. */
async function noteSessionNames(status: unknown): Promise<void> {
  if (!isRecord(status) || typeof status.session_domain !== 'string') return;
  if (WEB) {
    webSessionNames = namedBy(status);
    webSessionIsolation = Boolean(status.session_isolation);
    return;
  }
  const names = namedBy(status);
  const { sealskinSessionNames } = await chrome.storage.local.get('sealskinSessionNames');
  if (sealskinSessionNames !== names) await chrome.storage.local.set({ sealskinSessionNames: names });
}

async function sessionNames(): Promise<string> {
  if (WEB) return webSessionNames;
  const { sealskinSessionNames } = await chrome.storage.local.get('sealskinSessionNames');
  return stringOr(sealskinSessionNames) || '';
}
const sessionOriginProbes = new Map<string, Promise<string | null>>();

/**
 * The names under which this browser reaches sessions apart from the web app
 * (see `probeSessionOrigin`), probed once per server and the names it gives; a probe that found none runs again at the next ask. A
 * session opened there shares no storage, cookies, or service workers with
 * the web app, nor with other sessions on a name of its own, and one opened on the shared
 * origin is served as it always was; the web app opens a session on its own
 * origin or not at all.
 * @param config The stored connection.
 * @returns The names, or null for the shared origin.
 */
async function sessionOriginNames(config: Config | null): Promise<string | null> {
  const { serverIp: host, sessionPort: port } = config || {};
  if (typeof host !== 'string' || !host || !isPort(port) || !port) return null;
  const key = `${host}:${port}|${await sessionNames()}`;
  let probe = sessionOriginProbes.get(key);
  if (!probe) {
    probe = probeSessionOrigin(host, port, key.split('|')[1]);
    sessionOriginProbes.set(key, probe);
    void probe.then((names) => { if (!names) sessionOriginProbes.delete(key); });
  }
  return probe;
}

/** Whether a stored port is one: the connect page stores its text, and a key file may hold a number. */
function isPort(value: unknown): value is string | number {
  return typeof value === 'string' || typeof value === 'number';
}

function sessionHref(config: Config, sessionId: unknown, sessionUrl: unknown, names: unknown): string {
  return sessionAddress(config.serverIp, config.sessionPort, sessionId, sessionUrl, names);
}

// --- Pending launch context ---------------------------------------------------

/**
 * Where a context waits besides the memory, in the extension alone: the
 * browser ends an idle background, a service worker or an event page, within
 * a minute, and the popup may open later. It is for this run of the browser.
 */
const contextStore = EXTENSION ? sessionStore || chrome.storage.local : null;
const CONTEXT_KEY = 'sealskinContext';

/** Hold a context for the popup in place of any before it: in memory at once, so a popup opened in the same click finds it. */
async function setPendingContext(context: unknown): Promise<void> {
  pendingContext = context || null;
  if (context) await contextStore?.set({ [CONTEXT_KEY]: context });
  else await contextStore?.remove(CONTEXT_KEY);
}

async function takePendingContext(): Promise<unknown> {
  const held = pendingContext;
  pendingContext = null;
  if (!contextStore) return held;
  const stored = held ? null : (await contextStore.get(CONTEXT_KEY))[CONTEXT_KEY];
  await contextStore.remove(CONTEXT_KEY);
  return held || stored || null;
}

/** Hold a context the user made in the browser itself and open the popup on it, or leave it waiting where the browser opens none. */
function openWith(context: Fields): void {
  setPendingContext(context).catch((e: unknown) => { console.warn('[SealSkin] The context is held in memory alone:', e); });
  // Asked for within the click, which is when Firefox opens a popup.
  chrome.action.openPopup?.().catch((e: unknown) => { console.log('[SealSkin] The popup waits for the user:', messageOf(e)); });
}

// --- Message handling ---------------------------------------------------------

/** What answers one type of message, from its payload and the page that sent it. */
type Handler = (payload: Fields, sender: unknown) => Promise<unknown>;

/**
 * Open a session in a tab of its own, at the origin that serves it, and remember the tab.
 * @param sess The session: `session_id`, `session_url`, and `own_origin`, which a
 *   running session keeps where the server's isolation was turned off since. The web app goes by the server's
 *   isolation as well: a session nobody opened yet may be listed without an origin of its own.
 * @throws Error `noSessionOrigin` where there is no name to open it under, `oldSessionOrigin` where a session started now needs none.
 */
async function openSessionTab(sess: Fields): Promise<void> {
  const config = await getConfig();
  if (!config) throw new Error('Extension is not configured.');
  const own = WEB ? (sess.own_origin === true || webSessionIsolation) && opensOnOwnOrigin(String(sess.session_url)) : sess.own_origin;
  let names = own ? await sessionOriginNames(config) : null;
  if (own && !names) {
    // The server serves such a session on its own origin alone. A tab there still says what is in the way, a certificate say.
    if (WEB && !webSessionIsolation) throw new Error(OLD_SESSION_ORIGIN);
    if (WEB || !hasNamesUnder(String(config.serverIp))) throw new Error(NO_SESSION_ORIGIN);
    names = `*.${String(config.serverIp)}`;
  }
  const newTab = await chrome.tabs.create({ url: sessionHref(config, sess.session_id, sess.session_url, names) });
  if (newTab && newTab.id) await keepSessionTab(String(sess.session_id), newTab.id);
}

/** The connection that worked, while another is tried in its place. */
const BEFORE_KEY = 'sealskinConfigBefore';

async function keepBefore(): Promise<void> {
  const config = await getConfig();
  if (config && !(await chrome.storage.local.get(BEFORE_KEY))[BEFORE_KEY]) await chrome.storage.local.set({ [BEFORE_KEY]: config });
}

/** A page that starts while a connection is on trial finds the one before it again: the page that tried is gone, or saves the new one whole once it is taken. */
async function endTrial(): Promise<void> {
  const { [BEFORE_KEY]: before } = await chrome.storage.local.get(BEFORE_KEY);
  if (!before) return;
  await chrome.storage.local.set({ sealskinConfig: before });
  session = null;
  await chrome.storage.local.remove(BEFORE_KEY);
}

/** Whether a message came from the popup, which has closed since; false where the browser does not say. */
async function fromClosedPopup(sender: unknown): Promise<boolean> {
  if (fields(sender).tab || !chrome.runtime.getContexts) return false;
  return !(await chrome.runtime.getContexts({ contextTypes: ['POPUP'] })).length;
}

const handlers: Record<string, Handler | undefined> = {
  async secureFetch(payload, sender) {
    const url = String(payload.url);
    const options = fetchOptions(payload.options);
    const data = await secureFetchInBackground(url, options);
    // The popup closes with the first click beside it, and nobody is left to open the session it launched.
    if (options.method === 'POST' && url.startsWith('/api/launch/') && await fromClosedPopup(sender)) await openSessionTab(fields(data));
    if (url.split('?')[0] === '/api/admin/status') {
      await noteSessionNames(data);
      // Probed while the user picks an application, the session origin is known by the launch.
      if (WEB && webSessionIsolation) getConfig().then(sessionOriginNames).catch(() => {});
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
    await leavePlainHttp(config);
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
    return sessionOriginNames(await getConfig());
  },

  async getPublicConfig() {
    await endTrial();
    const config = await getConfig();
    if (!config) return null;
    const publicConfig = { ...config };
    delete publicConfig.clientPrivateKey;
    delete publicConfig.applicationKey;
    // The host learns that a key is held, never the key.
    return { ...publicConfig, applicationKeyHeld: Boolean(config.applicationKey) };
  },

  async getFullConfig() {
    await endTrial();
    const { sealskinConfig, sealskinPendingConfig } = await chrome.storage.local.get(['sealskinConfig', 'sealskinPendingConfig']);
    return { config: sealskinConfig || null, pendingConfig: sealskinPendingConfig || null };
  },

  // `keyFile`: the connect page took the configuration from a key file just imported, which lifts the
  // server's E2EE pin (`lib/e2ee.ts`): the file's `e2ee` says what the server is taken at from now on.
  // `trial`: the connect page has yet to hear whether the server takes it, so the one before it is kept.
  async saveConfig({ config, keyFile, trial }) {
    if (!isRecord(config)) throw new Error('Invalid configuration.');
    if (trial === true) await keepBefore();
    else await chrome.storage.local.remove(BEFORE_KEY);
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
    await chrome.storage.local.remove(['sealskinConfig', 'sealskinPendingConfig', BEFORE_KEY]);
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
    await openSessionTab({ session_id: sessionId, session_url });
    return {};
  },

  async focusOrCreateTab(payload) {
    const sess = fields(payload.session);
    const tabId = await sessionTab(String(sess.session_id));

    if (tabId) {
      try {
        const updatedTab = await chrome.tabs.update(tabId, { active: true });
        if (updatedTab && chrome.windows && chrome.windows.update) {
          await chrome.windows.update(updatedTab.windowId, { focused: true });
        }
        return {};
      } catch (e) {
        console.log(`Tab ${tabId} could not be focused, will create a new one. Error: ${messageOf(e)}`);
      }
    }

    await openSessionTab(sess);
    return {};
  },

  async closeSession(payload) {
    const sessionId = String(payload.sessionId);
    const tabId = await sessionTab(sessionId);
    if (tabId) {
      try {
        await chrome.tabs.remove(tabId);
      } catch (e) { /* tab already gone */ }
    }
    await secureFetchInBackground(`/api/sessions/${sessionId}`, { method: 'DELETE' });
    await keepSessionTab(sessionId);
    return {};
  },

  async openExternal({ url }) {
    await chrome.tabs.create({ url: webAddress(url) });
    return {};
  },
};

/** Under the 30 s of no activity after which a browser ends an extension's background, whatever it still waits for. */
const AWAKE_MS = 20000;
let answering = 0;
let awake: ReturnType<typeof setInterval> | undefined;

/**
 * Run a message's handler, the background kept from ending until it answers: a
 * launch may take minutes. Only a call of the extension's API counts as activity.
 * @param run The handler's call.
 * @returns What it returns.
 */
async function whileAwake(run: () => Promise<unknown>): Promise<unknown> {
  answering += 1;
  awake ??= setInterval(() => { void chrome.runtime.getPlatformInfo?.(); }, AWAKE_MS);
  try {
    return await run();
  } finally {
    answering -= 1;
    if (!answering) {
      clearInterval(awake);
      awake = undefined;
    }
  }
}

/**
 * Dispatch one message. Works both as a `chrome.runtime.onMessage` listener and
 * as `window.handleMessage` on mobile. Always answers.
 */
const handleMessage: ChromeMessageListener = (request, sender, sendResponse) => {
  const handler = isRecord(request) && typeof request.type === 'string' ? handlers[request.type] : undefined;
  if (!isRecord(request) || !handler) {
    sendResponse({ success: false, error: `Unknown message type: ${isRecord(request) ? request.type : request}` });
    return false;
  }
  void (async () => {
    try {
      const data = await whileAwake(() => handler(fields(request.payload), sender));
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
  const lang = localeOf(chrome.i18n?.getUILanguage?.() ?? 'en')?.language ?? 'en';
  const table = contextMenuTitles[lang] || contextMenuTitles.en;
  return table[key] || contextMenuTitles.en[key];
}

/**
 * The name of the file an address leads to, as a reader would write it.
 * @param url The address, or nothing for a click that carried none.
 * @returns The name; one made up where the address has none.
 */
function getFilenameFromUrl(url: string | undefined): string {
  // The picture is in the address itself, whose type gives the extension an application is picked by.
  const [, subtype] = /^data:\w+\/(?:x-)?([\w-]+)/i.exec(url ?? '') ?? [];
  if (subtype) return `file_from_url.${subtype}`;
  try {
    const { pathname } = new URL(String(url));
    const name = pathname.substring(pathname.lastIndexOf('/') + 1);
    try {
      // An encoded slash is a letter of the name to the server it came from, and no part of a file's name here.
      return decodeURIComponent(name).replace(/[/\\\p{Cc}]/gu, '_') || 'file_from_url';
    } catch (e) {
      return name;
    }
  } catch (e) {
    console.warn('Could not parse URL to get filename:', url);
    return 'unknown_file';
  }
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
    if (worker) {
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
      void whileAwake(awaitDownload);
      return;
    }

    let context: Fields | null = null;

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

    if (context) openWith(context);
  });
}

/** How long "Send next download" waits for one. */
const INTERCEPT_MS = 60000;
const INTERCEPT_KEY = 'interceptNextDownload';

/** Wait for the next download, the badge saying so until it comes or the wait is over. */
async function awaitDownload(): Promise<void> {
  const timestamp = Date.now();
  chrome.action.setBadgeText({ text: '...' });
  await chrome.storage.local.set({ [INTERCEPT_KEY]: { active: true, timestamp } });
  await sleep(INTERCEPT_MS);
  // Asked for again meanwhile, the wait is the later one's to end.
  if (fields((await chrome.storage.local.get(INTERCEPT_KEY))[INTERCEPT_KEY]).timestamp === timestamp) await endInterception();
}

async function endInterception(): Promise<void> {
  chrome.action.setBadgeText({ text: '' });
  await chrome.storage.local.remove(INTERCEPT_KEY);
}

const downloads = chrome.downloads;
if (downloads && downloads.onDeterminingFilename) {
  downloads.onDeterminingFilename.addListener((downloadItem, suggest) => {
    void (async () => {
      const asked = (await chrome.storage.local.get(INTERCEPT_KEY))[INTERCEPT_KEY];
      if (asked) await endInterception();
      // What a page made in itself (`blob:`) nobody else can fetch: canceled, it would be lost.
      if (isRecord(asked) && Date.now() - Number(asked.timestamp) < INTERCEPT_MS && !downloadItem.url.startsWith('blob:')) {
        await downloads.cancel(downloadItem.id);
        openWith({ action: 'file', targetUrl: downloadItem.url, filename: downloadItem.filename });
      } else suggest();
    })();
    return true;
  });
}

if (worker) {
  self.addEventListener('fetch', (event) => {
    const url = new URL(event.request.url);
    if (url.protocol === 'chrome-extension:' && url.pathname === '/download-stream') {
      event.respondWith(handleStreamingDownload(event.request));
    }
  });
}

/**
 * Answer the file manager's download with the file as the browser takes it:
 * each chunk is asked for once the one before it is on its way to the disk.
 */
function handleStreamingDownload(request: Request): Response {
  const { searchParams } = new URL(request.url);
  const home = searchParams.get('home');
  const path = String(searchParams.get('path'));
  let index = 0;
  const stream = new ReadableStream<Uint8Array>({
    async pull(controller) {
      try {
        // A pull that hands over nothing is not repeated, so an empty chunk is passed over here.
        for (let sent = false; !sent;) {
          const params = new URLSearchParams({ path, chunk_index: String(index++) });
          const chunk = await whileAwake(() => pastGateway(() => secureFetchInBackground(`/api/files/download/chunk/${home}?${params}`)));
          if (!isRecord(chunk)) throw new TypeError('The server answered no chunk.');
          if (typeof chunk.chunk_data_b64 === 'string' && chunk.chunk_data_b64) {
            controller.enqueue(Uint8Array.from(atob(chunk.chunk_data_b64), (c) => c.charCodeAt(0)));
            sent = true;
          }
          if (chunk.is_last_chunk) {
            controller.close();
            sent = true;
          }
        }
      } catch (error) {
        console.error('[SealSkin BG] Streaming download failed:', error);
        controller.error(error);
      }
    },
  });
  return new Response(stream, { headers: attachmentHeaders(searchParams.get('filename') || path.split('/').pop() || 'file') });
}
