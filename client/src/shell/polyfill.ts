/**
 * Minimal `chrome.*` polyfill for the shells that run the background in a
 * page: the mobile app's outer window and the web app.
 *
 * Only what `background.ts` touches when it runs outside a browser extension:
 * local storage with change events, runtime messaging wired to
 * `window.handleMessage`, tab opening through `hooks.openExternal`,
 * `action.openPopup` (shows the served popup in the frame), and inert stubs
 * for the extension-only APIs. Served pages never see this object; they use
 * the bridge.
 * @module
 */

/** What a shell does for the polyfill it installs. */
export interface PolyfillHooks {
  /** Opens a URL in a tab, Custom Tab, or SFSafariViewController. */
  openExternal: (url: string) => Promise<void>;
  /** Closes the tab `openExternal` opened for a URL, where the shell can. */
  closeExternal?: (url: string) => void;
  /** Shows the popup page in the frame. */
  openPopup: () => void;
}

/** What hears of a change to the store: the items changed, and the store's name. */
type StorageListener = (changes: StoredItems, namespace: string) => void;

/**
 * Put the polyfill on the window as `chrome`.
 * @param hooks What the shell does for it.
 * @returns The polyfill.
 */
export function installPolyfill(hooks: PolyfillHooks) {
  const noopListener = { addListener() {}, removeListener() {}, hasListener() { return false; } };
  const storageListeners = new Set<StorageListener>();

  const parse = (value: string | null): unknown => {
    if (value === null || value === undefined) return undefined;
    try { return JSON.parse(value); } catch (e) { return value; }
  };

  const local = {
    get(keys: string | string[] | StoredItems | null | undefined, cb?: (items: StoredItems) => void): Promise<StoredItems> {
      const result: StoredItems = {};
      if (keys === null || keys === undefined) {
        for (let i = 0; i < localStorage.length; i++) {
          const k = localStorage.key(i);
          if (k !== null) result[k] = parse(localStorage.getItem(k));
        }
      } else {
        const list = Array.isArray(keys) ? keys : (typeof keys === 'object' ? Object.keys(keys) : [keys]);
        list.forEach((k) => {
          const v = parse(localStorage.getItem(k));
          if (v !== undefined) result[k] = v;
        });
      }
      if (cb) cb(result);
      return Promise.resolve(result);
    },
    set(items: StoredItems, cb?: () => void): Promise<void> {
      const changes: StoredItems = {};
      Object.keys(items).forEach((k) => {
        changes[k] = { oldValue: parse(localStorage.getItem(k)), newValue: items[k] };
        localStorage.setItem(k, JSON.stringify(items[k]));
      });
      storageListeners.forEach((l) => l(changes, 'local'));
      if (cb) cb();
      return Promise.resolve();
    },
    remove(keys: string | string[], cb?: () => void): Promise<void> {
      const changes: StoredItems = {};
      (Array.isArray(keys) ? keys : [keys]).forEach((k) => {
        const old = parse(localStorage.getItem(k));
        if (old !== undefined) changes[k] = { oldValue: old, newValue: undefined };
        localStorage.removeItem(k);
      });
      if (Object.keys(changes).length) storageListeners.forEach((l) => l(changes, 'local'));
      if (cb) cb();
      return Promise.resolve();
    },
    clear(cb?: () => void): Promise<void> {
      localStorage.clear();
      if (cb) cb();
      return Promise.resolve();
    },
  };

  const tabUrls = new Map<number, string>();
  const tabs = {
    async create(props: { url: string }): Promise<ChromeTab> {
      await hooks.openExternal(props.url);
      // A tab the shell cannot reach again is not remembered: its session opens at an address made anew.
      if (!hooks.closeExternal) return {};
      const id = Date.now();
      tabUrls.set(id, props.url);
      return { id };
    },
    async update(id: number, props?: { url?: string }): Promise<ChromeTab> {
      const url = (props && props.url) || tabUrls.get(id);
      if (!url) throw new Error(`No tab with id ${id}.`);
      if (props && props.url) tabUrls.set(id, props.url);
      await hooks.openExternal(url);
      return { id, windowId: 1 };
    },
    async remove(id: number): Promise<void> {
      const url = tabUrls.get(id);
      if (hooks.closeExternal && url !== undefined) hooks.closeExternal(url);
      tabUrls.delete(id);
    },
    query: async (): Promise<ChromeTab[]> => [],
  };

  const chromeLike = {
    runtime: {
      id: 'sealskin-mobile',
      lastError: null,
      getURL: (p: string) => p,
      getManifest: () => ({ version: 'mobile', manifest_version: 3 }),
      sendMessage(message: unknown, options?: ((response: unknown) => void) | Record<string, unknown>, callback?: (response: unknown) => void): void {
        const cb = typeof options === 'function' ? options : callback;
        if (typeof window.handleMessage === 'function') {
          window.handleMessage(message, { id: 'mobile-shell' }, (response) => { if (cb) cb(response); });
        } else if (cb) {
          cb({ success: false, error: 'Background not loaded' });
        }
      },
      onMessage: {
        addListener(cb: ChromeMessageListener) { window.handleMessage = cb; },
        removeListener() { window.handleMessage = null; },
        hasListener() { return typeof window.handleMessage === 'function'; },
      },
      onInstalled: noopListener,
      onStartup: noopListener,
    },
    storage: {
      local,
      onChanged: {
        addListener: (cb: StorageListener) => storageListeners.add(cb),
        removeListener: (cb: StorageListener) => storageListeners.delete(cb),
        hasListener: (cb: StorageListener) => storageListeners.has(cb),
      },
    },
    tabs,
    windows: { update: async () => ({}) },
    action: {
      openPopup: async () => hooks.openPopup(),
      setBadgeText() {},
      setTitle() {},
      setIcon() {},
    },
    contextMenus: { create() {}, removeAll() {}, onClicked: noopListener },
    downloads: null,
    i18n: { getUILanguage: () => navigator.language || 'en-US', getMessage: (m: string) => m },
  };

  window.chrome = chromeLike;
  return chromeLike;
}
