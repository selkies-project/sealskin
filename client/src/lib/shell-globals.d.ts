/**
 * What the shells' runtimes put on the page that the DOM typings do not
 * carry: the extension API of Chrome and Firefox as far as these sources
 * reach it, which `shell/polyfill.ts` stands in for where the background
 * runs in a page; that background's entry on the window; and Capacitor's
 * bridge in the mobile app. Each is absent elsewhere, so the modules ask for
 * it by `typeof` before they use it.
 * @module
 */

/** The listeners of one event of the extension API. */
interface ChromeEvent<Listener> {
  addListener(listener: Listener): void;
}

/** What a store of the extension API holds, by key. */
type StoredItems = Record<string, unknown>;

/** A store of the extension API: a key names one item, a list several, and null all of them. */
interface ChromeStorageArea {
  get(keys: string | string[] | null, callback?: (items: StoredItems) => void): Promise<StoredItems>;
  set(items: StoredItems, callback?: () => void): Promise<void>;
  remove(keys: string | string[], callback?: () => void): Promise<void>;
}

/** A tab, as far as the background reads one. */
interface ChromeTab {
  id?: number;
  windowId?: number;
  /** Where the browser lets the extension see it. */
  url?: string;
  /** Chrome alone: where the tab is going, before it is there. */
  pendingUrl?: string;
}

/**
 * What takes a message for the background: it answers through
 * `sendResponse`, and returns true where the answer comes later.
 */
type ChromeMessageListener = (message: unknown, sender: unknown, sendResponse: (response: unknown) => void) => boolean;

/** What a click on one of the extension's context menu items carries. */
interface ChromeMenuClick {
  menuItemId: string | number;
  linkUrl?: string;
  srcUrl?: string;
  selectionText?: string;
}

/** A download the browser is about to name. */
interface ChromeDownloadItem {
  id: number;
  url: string;
  filename: string;
}

/** The extension API. */
interface Chrome {
  runtime: {
    /** The extension's id; absent on a page that is no extension's. */
    id?: string;
    /** Why the last call failed, read inside its callback. */
    lastError?: { message?: string } | null;
    /** The address of a file of the extension. */
    getURL(path: string): string;
    /** The platform, asked for as activity; the app and the web app have none of it. */
    getPlatformInfo?(): Promise<unknown>;
    /** The extension's pages of these types that are open; older browsers, the app, and the web app do not say. */
    getContexts?(filter: { contextTypes: string[] }): Promise<unknown[]>;
    sendMessage(message: unknown, callback: (response: unknown) => void): void;
    onMessage: ChromeEvent<ChromeMessageListener>;
    onInstalled?: ChromeEvent<() => void>;
  };
  storage: {
    local: ChromeStorageArea;
    /** Outlives the service worker but not the browser; the polyfill has none. */
    session?: ChromeStorageArea;
    onChanged: ChromeEvent<(changes: StoredItems, namespace: string) => void>;
  };
  tabs: {
    create(properties: { url: string }): Promise<ChromeTab>;
    /** The polyfill, whose tabs show no address, has none. */
    get?(id: number): Promise<ChromeTab>;
    update(id: number, properties: { active?: boolean; url?: string }): Promise<ChromeTab | undefined>;
    remove(id: number): Promise<void>;
  };
  windows?: {
    update(id: number | undefined, properties: { focused: boolean }): Promise<unknown>;
  };
  action: {
    /** Absent where the browser opens no popup for an extension. */
    openPopup?(): Promise<void>;
    setBadgeText(details: { text: string }): unknown;
  };
  contextMenus?: {
    create(properties: { id: string; title: string; contexts: string[] }): unknown;
    onClicked?: ChromeEvent<(info: ChromeMenuClick) => void>;
  };
  downloads?: {
    cancel(id: number): Promise<void>;
    /** Chrome alone: the listener names the file through `suggest`, and returns true where it will later. */
    onDeterminingFilename?: ChromeEvent<(item: ChromeDownloadItem, suggest: () => void) => boolean>;
  } | null;
  i18n?: {
    getUILanguage?(): string;
  };
}

declare const chrome: Chrome;

interface Window {
  /** The extension API, or the polyfill a shell installed in its place. */
  chrome: Chrome;
  /** The background's entry, where it runs in this window (the mobile app and the web app). */
  handleMessage?: ChromeMessageListener | null;
  /** Capacitor's bridge, in the mobile app's WebView. */
  Capacitor?: {
    getPlatform?: () => string;
  };
}
