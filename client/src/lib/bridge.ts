/**
 * Page side of the shell bridge (bridge protocol version 1).
 *
 * Every served page runs inside an iframe owned by a shell host: the browser
 * extension's host page, the mobile app's outer window, or the web app. The
 * page never touches `chrome.*` or `window.parent.*` directly; it sends
 * requests through this module and the host answers. A served page opened on
 * its own moves into the web app. See docs/content/architecture.md ("The
 * bridge") for the full contract.
 *
 * Usage:
 *   import { bridge } from '../lib/bridge.ts';
 *   const info = await bridge.hello();
 *   const apps = await bridge.secureFetch('/api/applications', { method: 'POST', body: '{}' });
 * @module
 */

import { isRecord, stringOr, type Fields } from './narrow.ts';
import type { Platform } from './platform.ts';

export const BRIDGE_VERSION = 1;

const REQUEST_TIMEOUT_MS = 120000;

/** What a shell can do for the pages it frames. */
export interface Capabilities {
  /** Downloads stream to disk through the shell. */
  streamDownload: boolean;
  /** A downloaded file opens in the device's own applications. */
  nativeFileOpen: boolean;
  /** The camera reads a QR code. */
  scanCode: boolean;
  contextMenus: boolean;
  tabs: boolean;
}

/** The connection a shell is configured with, without its keys. */
export interface PublicConfig {
  serverIp?: unknown;
  apiPort?: unknown;
  sessionPort?: unknown;
  username?: unknown;
  searchEngineUrl?: unknown;
  userSettings?: unknown;
  clustered?: unknown;
}

/** What a host answers `hello` with. */
export interface HelloInfo {
  bridge: number;
  /** `extension`, `mobile`, or `web`. */
  shell: string;
  platform: Platform;
  shellVersion: string;
  locale: string;
  capabilities: Capabilities;
  /** Null before the shell is connected to a server. */
  config: PublicConfig | null;
}

/** How a request waits for its answer. */
export interface RequestOptions {
  /** Milliseconds before the request rejects; 0 for no limit. */
  timeout?: number;
  /** Resolve immediately without waiting. */
  fireAndForget?: boolean;
}

/** The fetch-like options of an API call: method, headers, and a string body. */
export interface FetchOptions {
  method?: string;
  headers?: Record<string, string>;
  body?: string;
}

/** A request waiting for the host's answer. */
interface Pending {
  resolve: (data: unknown) => void;
  reject: (error: Error) => void;
  timer: ReturnType<typeof setTimeout> | null;
}

// Counted from the time, no id repeats one of the page before in this frame, whose late answers a shell of 0.5.3 still sends here.
let nextId = Date.now();
const pending = new Map<number, Pending>();
let helloInfo: HelloInfo | null = null;
let helloPromise: Promise<HelloInfo> | null = null;
let hostOrigin: string | null = null;

// The origins a shell host runs at: an extension page, the Capacitor app's local
// server (`capacitor://localhost` on iOS, `https://localhost` on Android), or the web
// app, which is this page's own origin. Replies from any other parent are ignored, so a
// page framed by a site cannot be fed them.
const SHELL_ORIGIN = /^(chrome-extension|moz-extension):\/\/[^/]+$|^(capacitor|https):\/\/localhost$/;

function isFramed(): boolean {
  try {
    return window.parent && window.parent !== window;
  } catch (e) {
    return true;
  }
}

const moving = !isFramed() && typeof __SHELL_TARGET__ !== 'undefined' && __SHELL_TARGET__ === 'ui';
if (moving) location.replace(`./?page=${(location.pathname.split('/').pop() ?? '').replace(/\.html$/, '')}`);

// A page on its way into the web app waits for the navigation instead of failing.
const unframed = (): Promise<never> => (moving
  ? new Promise<never>(() => {})
  : Promise.reject(new Error('This page must be opened from the SealSkin extension or app.')));

window.addEventListener('message', (event: MessageEvent<unknown>) => {
  const msg = event.data;
  if (!isRecord(msg) || msg.sealskin !== BRIDGE_VERSION || typeof msg.id !== 'number') return;
  if (isFramed() && event.source !== window.parent) return;
  if (event.origin !== location.origin && !SHELL_ORIGIN.test(event.origin)) return;
  const entry = pending.get(msg.id);
  if (!entry) return;
  pending.delete(msg.id);
  if (entry.timer) clearTimeout(entry.timer);
  if (!hostOrigin && event.origin && event.origin !== 'null') hostOrigin = event.origin;
  if (msg.ok) {
    entry.resolve(msg.data);
  } else {
    entry.reject(new Error(String(msg.error || 'Bridge request failed')));
  }
});

/**
 * Register a pending request and return the promise for its reply.
 * @param id Message id.
 * @param type Request type, used in the timeout error.
 * @param opts Request options (see `request`).
 * @returns Resolves with the host's reply data.
 */
function awaitReply(id: number, type: string, opts: RequestOptions): Promise<unknown> {
  return new Promise((resolve, reject) => {
    // A timeout of 0 disables the timer (long transfers such as blobs).
    const timeoutMs = opts.timeout === undefined ? REQUEST_TIMEOUT_MS : opts.timeout;
    const timer = timeoutMs > 0
      ? setTimeout(() => {
          pending.delete(id);
          reject(new Error(`Bridge request '${type}' timed out`));
        }, timeoutMs)
      : null;
    pending.set(id, { resolve, reject, timer });
  });
}

/**
 * Send the `hello` request. The host's origin is unknown until it answers,
 * so this is the only message posted without a target origin; it carries
 * nothing but protocol and version information.
 * @returns The host's answer.
 */
function sendHello(): Promise<unknown> {
  const id = nextId++;
  const reply = awaitReply(id, 'hello', { timeout: 15000 });
  window.parent.postMessage({
    sealskin: BRIDGE_VERSION,
    id,
    type: 'hello',
    payload: {
      bridge: BRIDGE_VERSION,
      uiVersion: typeof __UI_VERSION__ !== 'undefined' ? __UI_VERSION__ : 'dev',
    },
  }, '*');
  return reply;
}

/**
 * A host's answer to `hello` as the `HelloInfo` the bridge's contract makes
 * it. The answer came from the frame's parent at a shell's origin, both
 * checked where the message arrived; what it holds is the shell's to get
 * right, and a page handed anything else has no host to run under, so no
 * check here could do more than fail the page a step earlier.
 * @param answer The host's reply data.
 * @returns The same value, typed as `HelloInfo`.
 */
function asHelloInfo(answer: unknown): HelloInfo;
function asHelloInfo(answer: unknown): unknown {
  return answer;
}

/**
 * Complete the hello exchange once and cache its result.
 * @returns HelloInfo from the host.
 */
function ensureHello(): Promise<HelloInfo> {
  if (helloInfo) return Promise.resolve(helloInfo);
  if (!helloPromise) {
    helloPromise = sendHello().then(
      (answer) => {
        const info = asHelloInfo(answer);
        helloInfo = info;
        return info;
      },
      (error: unknown) => {
        helloPromise = null;
        throw error;
      },
    );
  }
  return helloPromise;
}

/**
 * Post one message to the host at its known origin.
 * @param message Bridge message.
 * @param origin The host's origin.
 * @throws Error A fixed message when the browser refuses the post, so no
 *   browser-generated text reaches the page.
 */
function post(message: unknown, origin: string): void {
  try {
    window.parent.postMessage(message, origin);
  } catch (e) {
    throw new Error('Could not reach the SealSkin shell.', { cause: e });
  }
}

/**
 * Send one message to the host and return the promise for its reply.
 * @param type Request type from the bridge contract.
 * @param payload Structured-cloneable payload.
 * @param opts Request options (see `request`).
 * @param origin The host's origin.
 * @returns The host's reply data.
 */
function send(type: string, payload: unknown, opts: RequestOptions, origin: string): Promise<unknown> {
  const id = nextId++;
  const message = { sealskin: BRIDGE_VERSION, id, type, payload };
  try {
    post(message, origin);
  } catch (e) {
    return Promise.reject(e);
  }
  return opts.fireAndForget ? Promise.resolve() : awaitReply(id, type, opts);
}

/**
 * Send one request to the host and wait for its reply.
 *
 * The first request completes the hello exchange to learn the host's origin;
 * afterwards messages are posted synchronously.
 * @param type Request type from the bridge contract.
 * @param payload Structured-cloneable payload.
 * @param opts How the request waits.
 * @returns The host's reply data.
 */
export function request(type: string, payload: unknown = {}, opts: RequestOptions = {}): Promise<unknown> {
  if (!isFramed()) return unframed();
  if (hostOrigin) return send(type, payload, opts, hostOrigin);
  return ensureHello().then(() => {
    if (!hostOrigin) {
      throw new Error('The SealSkin shell did not report a usable origin.');
    }
    return send(type, payload, opts, hostOrigin);
  });
}

export const bridge = {
  /**
   * Announce the page and receive shell information. Cached after the first
   * call so any module can read `bridge.info` synchronously afterwards.
   * @returns HelloInfo as described in the architecture doc.
   */
  hello(): Promise<HelloInfo> {
    if (!isFramed()) return unframed();
    return ensureHello();
  },

  /** The cached HelloInfo, or null before `hello`. */
  get info(): HelloInfo | null {
    return helloInfo;
  },

  /**
   * Encrypted API call through the host. The host adds the JWT where the API
   * needs it and handles the E2EE session.
   * @param url Path beginning with `/api/`.
   * @param options fetch-like options: method, headers, body (string).
   * @param opts Request options (see `request`).
   * @returns Decrypted JSON body, or null for empty responses.
   */
  secureFetch(url: string, options: FetchOptions = {}, opts: RequestOptions = {}): Promise<unknown> {
    return request('secureFetch', { url, options }, opts);
  },

  /** The pending launch context, or null; cleared on read. */
  getContext(): Promise<unknown> {
    return request('getContext');
  },

  /**
   * Store a launch context in the shell and optionally open the popup.
   * @param context Launch context (may contain a File under `file`).
   * @param openPopup Open the popup once the context is stored.
   */
  setContext(context: unknown, openPopup = true): Promise<unknown> {
    return request('setContext', { context, openPopup });
  },

  /**
   * Fetch a URL with the shell's privileges.
   * @param url The address, which the user handed the shell.
   * @returns The host's answer: the body as a Blob.
   */
  fetchBlob(url: string): Promise<unknown> {
    return request('fetchBlob', { url }, { timeout: 0 });
  },

  /**
   * Open a launched session in a tab.
   * @param launched The launch's answer: `session_id`, `session_url`, and `own_origin`.
   * @returns The host's answer, once the tab is open.
   */
  openSession(launched: Fields): Promise<unknown> {
    const { session_id, session_url, own_origin } = launched;
    // `openSession` opens at the server's own origin in the extension and the apps; what opens a
    // listed session goes by `own_origin`, in those released before a launch answered it too.
    if (own_origin === true) return this.focusSession({ session_id, session_url, own_origin });
    return request('openSession', { sessionId: String(session_id), sessionUrl: String(session_url) });
  },

  /**
   * Ask the web app's host, before a launch, whether this browser reaches a name sessions open on.
   * @returns Once it does.
   * @throws Error `noSessionOrigin` when none answers.
   */
  checkSessionOrigin(): Promise<unknown> {
    return request('checkSessionOrigin');
  },

  /**
   * Web app: take a blank tab during the click that launches a session, for
   * `openSession` to fill once the launch ends, or give it back.
   * @param reserve Take the tab, or false to give it back.
   */
  reserveTab(reserve = true): Promise<unknown> {
    return request('reserveTab', { reserve });
  },

  focusSession(session: unknown): Promise<unknown> {
    return request('focusSession', { session });
  },

  /**
   * Tell the host this page is growing a session over itself before the tab
   * goes to it, so the host can fold its frame away, or that it gave up.
   * @param leaving False where the page gave up.
   */
  leaving(leaving = true): Promise<unknown> {
    return request('leaving', { leaving }).catch(() => {});
  },

  /**
   * Have the host ask before it turns the frame from this page, which is sending a file.
   * @param held False once it is sent, or given up.
   * @returns Of a hold taken, once the user agreed to leave or it was given back; at once from a shell of 0.5.3, which asks nothing.
   */
  hold(held: boolean): Promise<unknown> {
    return request('hold', { held }, { timeout: 0 }).catch(() => {});
  },

  closeSession(sessionId: string): Promise<unknown> {
    return request('closeSession', { sessionId });
  },

  /**
   * Open a page of the shell.
   * @param page `popup`, `options`, `files`, `upload`, or `connect`.
   */
  openPage(page: string): Promise<unknown> {
    return request('openPage', { page });
  },

  openExternal(url: string): Promise<unknown> {
    return request('openExternal', { url });
  },

  downloadFile(home: string, path: string, filename: string): Promise<unknown> {
    return request('downloadFile', { home, path, filename }, { timeout: 0 });
  },

  saveBlob(blob: Blob, filename: string): Promise<unknown> {
    return request('saveBlob', { blob, filename }, { timeout: 0 });
  },
  /**
   * Open the device's camera on a QR code and read it (mobile, `capabilities.scanCode`).
   * @param instructions Line the scanner shows over the camera.
   * @returns The code's text, or an empty string when the user closed the scanner.
   */
  scanCode(instructions = ''): Promise<string> {
    return request('scanCode', { instructions }, { timeout: 0 }).then((data) => (isRecord(data) && stringOr(data.text)) || '');
  },

  storageGet(keys: unknown): Promise<unknown> {
    return request('storageGet', { keys });
  },

  storageSet(items: unknown): Promise<unknown> {
    return request('storageSet', { items });
  },

  storageRemove(keys: unknown): Promise<unknown> {
    return request('storageRemove', { keys });
  },

  updateConfig(partial: unknown): Promise<unknown> {
    return request('updateConfig', partial);
  },

  close(): Promise<unknown> {
    return request('close', {}, { fireAndForget: true });
  },
};
