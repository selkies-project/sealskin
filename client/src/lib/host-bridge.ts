/**
 * Host side of the shell bridge (protocol version 1).
 *
 * A host page (extension popup/options/host page, or the mobile outer window)
 * owns one iframe showing either the bundled connect page or a served page.
 * The page sends `{sealskin: 1, id, type, payload}` through `postMessage`; this
 * module validates the sender, dispatches to a handler and replies with
 * `{sealskin: 1, id, ok: true, data}` or `{sealskin: 1, id, ok: false, error}`.
 *
 * Privileged work is relayed to the background through `transport(message)`,
 * which resolves with the background's `{success, data|error}` reply:
 *   - extension: `chrome.runtime.sendMessage`
 *   - mobile:    `window.handleMessage` (background runs in the outer window)
 *
 * See docs/content/architecture.md ("The bridge") for the contract.
 * @module
 */

import type { Capabilities, HelloInfo } from './bridge.ts';
import { storePendingFile, takePendingFile } from './context-store.ts';
import { fields, isRecord, type Fields } from './narrow.ts';
import { detectPlatform } from './platform.ts';

export const BRIDGE_VERSION = 1;

const SHELL: string = typeof __SHELL_TARGET__ !== 'undefined' ? __SHELL_TARGET__ : 'extension';
const SHELL_VERSION: string = typeof __UI_VERSION__ !== 'undefined' ? __UI_VERSION__ : 'dev';

/** A message for the background: the request's type and its payload. */
export interface BackgroundMessage {
  type: string;
  payload: unknown;
}

/** Sends a message to the background and resolves with its `{success, data|error}` reply. */
export type Transport = (message: BackgroundMessage) => Promise<unknown>;

/**
 * Call the background through the transport and unwrap its reply.
 * @param transport Sends the message.
 * @param type The request's type.
 * @param payload Its payload.
 * @returns The reply's `data`.
 * @throws Error The background's own, with a refused handshake's `code`, or one for a transport that answered nothing.
 */
export async function callBackground(transport: Transport, type: string, payload: unknown = {}): Promise<unknown> {
  const reply = await transport({ type, payload });
  if (!reply) throw new Error(`No response from background for '${type}'`);
  const answer = fields(reply);
  if (answer.success === false) {
    const error = new Error(String(answer.error || `Background request '${type}' failed`));
    // A refused E2EE handshake's code (`lib/e2ee.ts`), which the host shows a panel of its own by.
    if (typeof answer.code === 'string') Object.assign(error, { code: answer.code });
    throw error;
  }
  return answer.data;
}

/** What a host page gives the bridge it creates. */
export interface HostOptions {
  /** `extension`, `mobile`, or `web`; the build target by default. */
  shell?: string;
  /** The single framed page. */
  iframe: HTMLIFrameElement;
  /** Sends a message to the background, resolves its reply. */
  transport: Transport;
  /** Called with the page's hello payload the first time it arrives. */
  onReady?: (payload: unknown) => void;
  /** Called when the page's bridge version differs. */
  onHelloMismatch?: (payload: unknown) => void;
  /** Opens a page of the shell, implemented by the host page. */
  openPage: (page: unknown, params?: object) => void;
  /** Opens a file natively (mobile). */
  saveBlob?: (blob: unknown, filename: unknown) => Promise<unknown> | void;
  /** Mobile: reads a QR code with the camera, empty when closed. */
  scanCode?: (instructions: string) => Promise<string>;
  /** The web app's streamed download. */
  streamDownload?: (home: unknown, path: unknown, filename: unknown) => Promise<unknown> | void;
  /**
   * Web app tab reservation; with `launch` (`{id, app, logo, room}`) the tab shows the launching page, and a throw
   * refuses the launch.
   */
  reserveTab?: (reserve: boolean, launch?: unknown) => Promise<unknown> | void;
  /** Web app: whether the launch's tab is the session's. */
  adoptLaunch?: (launchId: unknown, sessionId: unknown) => boolean;
  /** Web app: closes the tab of a session about to end, where it holds one. */
  closeTab?: (sessionId: unknown) => void;
  /** Web app: the framed page is growing a session over itself, or gave up. */
  onLeave?: (leaving: boolean) => void;
  /** The framed page began sending a file, which leaving it would lose, or is done with it. The first is answered when the page may be left. */
  onHold?: (held: boolean) => Promise<void> | void;
  /** Closes the popup (extension) or does nothing. */
  close?: () => void;
  /** True while the bundled connect page is framed. */
  isConnectPage?: () => boolean;
}

/** The bridge a host page holds. */
export interface Host {
  /**
   * Set the origin the framed page is expected to come from. `null` accepts
   * only the extension/app origin (used for the bundled connect page).
   */
  setExpectedOrigin(origin: string | null): void;
  /** Stop answering the framed page. */
  destroy(): void;
}

/** What answers one type of request, from its payload. */
type Handler = (payload: Fields) => unknown;

/**
 * Create the host bridge.
 * @param options The frame, the way to the background, and what the host page does itself.
 * @returns The bridge.
 */
export function createHost(options: HostOptions): Host {
  const { iframe, transport } = options;
  const shell = options.shell || SHELL;
  const platform = detectPlatform(shell);
  let expectedOrigin: string | null = null;
  let helloSeen = false;
  // Every page opens with its own `hello`, so the count of them names the page a request came from.
  let greeted = 0;
  // The files the user handed the shell by address (a link, media, or a download it took);
  // fetchBlob reads these alone with the shell's host permissions, never one a page names.
  const handedFiles = new Set<unknown>();
  const onConnectPage = (): boolean => Boolean(options.isConnectPage && options.isConnectPage());
  // The connect page's draft holds the private key, which a served page never sees.
  const DRAFT_KEY = 'sealskinPendingConfig';
  const namesDraft = (keys: unknown): boolean => new Array<unknown>().concat(keys || []).includes(DRAFT_KEY);

  const capabilities: Capabilities = {
    streamDownload: Boolean(options.streamDownload) || (shell === 'extension' && platform === 'chrome'),
    nativeFileOpen: shell === 'mobile',
    scanCode: Boolean(options.scanCode),
    contextMenus: shell === 'extension',
    tabs: shell === 'extension',
  };

  const handlers: Record<string, Handler | undefined> = {
    async hello(payload): Promise<HelloInfo> {
      const config = await callBackground(transport, 'getPublicConfig');
      const info: HelloInfo = {
        bridge: BRIDGE_VERSION,
        shell,
        platform,
        shellVersion: SHELL_VERSION,
        locale: navigator.language || 'en-US',
        capabilities,
        config: isRecord(config) ? {
          serverIp: config.serverIp,
          apiPort: config.apiPort,
          sessionPort: config.sessionPort,
          username: config.username,
          searchEngineUrl: config.searchEngineUrl,
          userSettings: config.userSettings,
          clustered: config.clustered,
        } : null,
      };
      if (!helloSeen) {
        helloSeen = true;
        if (payload.bridge !== BRIDGE_VERSION && options.onHelloMismatch) {
          options.onHelloMismatch(payload);
        } else if (options.onReady) {
          options.onReady(payload);
        }
      }
      return info;
    },

    // The web app's background answers this with a plain call under the sign-in cookie.
    secureFetch({ url, options: fetchOptions }) {
      return callBackground(transport, 'secureFetch', { url, options: fetchOptions || {} });
    },

    async getContext() {
      const context = await callBackground(transport, 'getContext');
      if (isRecord(context) && context.hasFile) {
        const file = await takePendingFile();
        delete context.hasFile;
        if (file) context.file = file;
      }
      if (isRecord(context) && context.action === 'file' && context.targetUrl) handedFiles.add(context.targetUrl);
      return context;
    },

    async setContext({ context, openPopup = true }) {
      if (isRecord(context) && context.action === 'file' && context.targetUrl) {
        throw new Error('A page hands over a file itself, not its address.');
      }
      let toStore = context;
      if (isRecord(context) && context.file instanceof Blob) {
        await storePendingFile(context.file);
        const rest = { ...context };
        delete rest.file;
        toStore = { ...rest, hasFile: true };
      }
      await callBackground(transport, 'setContext', { context: toStore });
      if (openPopup) {
        if (shell !== 'extension') {
          options.openPage('popup');
        } else {
          await callBackground(transport, 'openPopup');
        }
      }
      return {};
    },

    async fetchBlob({ url }) {
      // Host pages carry the extension's host permissions, so cross-origin
      // fetches of link targets and media work here (not in the served page).
      if (!handedFiles.has(url)) throw new Error('Only a file handed to the shell can be fetched.');
      const response = await fetch(String(url));
      if (!response.ok) throw new Error(`Failed to fetch file data: ${response.statusText}`);
      return response.blob();
    },

    openSession({ sessionId, sessionUrl, launchId }) {
      // The web app's launching page takes its own tab to the session.
      if (launchId && options.adoptLaunch && options.adoptLaunch(launchId, sessionId)) return {};
      return callBackground(transport, 'createTabAndTrack', { sessionId, session_url: sessionUrl });
    },

    focusSession({ session }) {
      return callBackground(transport, 'focusOrCreateTab', { session });
    },

    async leaving({ leaving }) {
      if (options.onLeave) options.onLeave(leaving !== false);
      return {};
    },

    async hold({ held }) {
      if (options.onHold) await options.onHold(held === true);
      return {};
    },

    closeSession({ sessionId }) {
      options.closeTab?.(sessionId);
      return callBackground(transport, 'closeSession', { sessionId });
    },

    async reserveTab({ reserve, launch }) {
      if (options.reserveTab) await options.reserveTab(reserve !== false, launch);
      return {};
    },

    async checkSessionOrigin() {
      if (!(await callBackground(transport, 'sessionOrigin'))) throw new Error('noSessionOrigin');
      return {};
    },

    async openPage({ page, params }) {
      options.openPage(page, params && typeof params === 'object' ? params : undefined);
      return {};
    },

    openExternal({ url }) {
      return callBackground(transport, 'openExternal', { url });
    },

    async downloadFile({ home, path, filename }) {
      if (!capabilities.streamDownload) throw new Error('Streaming download is not available in this shell.');
      if (options.streamDownload) {
        await options.streamDownload(home, path, filename);
        return {};
      }
      const params = new URLSearchParams({ home: String(home), path: String(path), filename: String(filename) });
      const a = document.createElement('a');
      a.href = chrome.runtime.getURL(`/download-stream?${params.toString()}`);
      document.body.appendChild(a);
      a.click();
      a.remove();
      return {};
    },

    async saveBlob({ blob, filename }) {
      if (!options.saveBlob) throw new Error('Native file open is not available in this shell.');
      await options.saveBlob(blob, filename);
      return {};
    },

    // Connect page only: the camera reads the application key the web app shows.
    async scanCode({ instructions }) {
      if (!options.scanCode) throw new Error('Scanning is not available in this shell.');
      if (!onConnectPage()) throw new Error('scanCode is only accepted from the connect page.');
      return { text: await options.scanCode(typeof instructions === 'string' ? instructions : '') };
    },

    async storageGet({ keys }) {
      const items = await callBackground(transport, 'storageGet', { keys: keys === undefined ? null : keys });
      if (isRecord(items) && !onConnectPage()) delete items[DRAFT_KEY];
      return items;
    },

    storageSet({ items }) {
      if (!onConnectPage() && namesDraft(Object.keys(items || {}))) throw new Error('Only the connect page keeps a draft.');
      return callBackground(transport, 'storageSet', { items });
    },

    storageRemove({ keys }) {
      if (!onConnectPage() && namesDraft(keys)) throw new Error('Only the connect page keeps a draft.');
      return callBackground(transport, 'storageRemove', { keys });
    },

    updateConfig(partial) {
      return callBackground(transport, 'updateConfig', partial || {});
    },

    // Connect page only: the full config including the private key, and whether it came from a key file just imported.
    saveConfig({ config, keyFile, trial }) {
      if (!(options.isConnectPage && options.isConnectPage())) {
        throw new Error('saveConfig is only accepted from the connect page.');
      }
      return callBackground(transport, 'saveConfig', { config, keyFile: keyFile === true, trial: trial === true });
    },

    getConnectConfig() {
      if (!(options.isConnectPage && options.isConnectPage())) {
        throw new Error('getConnectConfig is only accepted from the connect page.');
      }
      return callBackground(transport, 'getFullConfig');
    },

    clearConfig() {
      if (!(options.isConnectPage && options.isConnectPage())) {
        throw new Error('clearConfig is only accepted from the connect page.');
      }
      return callBackground(transport, 'clearConfig');
    },

    async close() {
      if (options.close) options.close();
      return {};
    },
  };

  function reply(page: number, msg: Fields, body: Fields): void {
    // The frame's window outlives its page, and the next page may wait under the same id.
    if (page !== greeted || !iframe.contentWindow) return;
    // Without a served page's origin the frame holds the bundled connect page, on this page's own origin.
    iframe.contentWindow.postMessage({ sealskin: BRIDGE_VERSION, id: msg.id, ...body }, expectedOrigin || location.origin);
  }

  async function onMessage(event: MessageEvent<unknown>): Promise<void> {
    const msg = event.data;
    if (!isRecord(msg) || msg.sealskin !== BRIDGE_VERSION || typeof msg.id !== 'number' || !msg.type) return;
    if (event.source !== iframe.contentWindow) return;
    if (event.origin !== (expectedOrigin || location.origin)) return;
    if (msg.type === 'hello') greeted += 1;
    const page = greeted;
    const handler = typeof msg.type === 'string' ? handlers[msg.type] : undefined;
    if (!handler) {
      reply(page, msg, { ok: false, error: `Unknown bridge request '${String(msg.type)}'` });
      return;
    }
    try {
      const data = await handler(fields(msg.payload || {}));
      reply(page, msg, { ok: true, data });
    } catch (error) {
      reply(page, msg, { ok: false, error: isRecord(error) && error.message ? error.message : String(error) });
    }
  }

  window.addEventListener('message', onMessage);

  return {
    setExpectedOrigin(origin) {
      expectedOrigin = origin;
      helloSeen = false;
    },
    destroy() {
      window.removeEventListener('message', onMessage);
    },
  };
}
