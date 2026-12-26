/**
 * The extension's built background on a stand-in browser: its stores, tabs,
 * menus, and downloads, as Chrome's service worker or as Firefox's event
 * page, which is started again over the same browser as either does after it
 * was idle. Runs after `npm run build`.
 * @module
 */
import assert from 'node:assert/strict';
import fs from 'node:fs';
import vm from 'node:vm';

import { isRecord } from '../src/lib/narrow.ts';

const BACKGROUND = new URL('../dist/extension/background.js', import.meta.url);
assert.ok(fs.existsSync(BACKGROUND), 'build the client first (npm run build)');

type Listener = (...given: unknown[]) => unknown;
type Items = Record<string, unknown>;

/** A tab of the stand-in browser. */
interface Tab {
  id: number;
  url: string;
  windowId: number;
}

/** Listeners of one event, and how the browser calls them. */
class Listeners {
  held: Listener[] = [];
  addListener = (listener: Listener): void => { this.held.push(listener); };
  fire(...given: unknown[]): unknown[] {
    return this.held.map((listener) => listener(...given));
  }
}

/** A store of the extension API, which answers a turn later, as a browser's does. */
function area(items: Items, changed?: (changes: Items) => void) {
  const turn = (): Promise<void> => new Promise((resolve) => { setImmediate(resolve); });
  return {
    async get(keys: string | string[]) {
      await turn();
      return structuredClone(Object.fromEntries([keys].flat().filter((key) => key in items).map((key) => [key, items[key]])));
    },
    async set(given: Items, done?: () => void) {
      await turn();
      Object.assign(items, structuredClone(given));
      changed?.(Object.fromEntries(Object.entries(given).map(([key, newValue]) => [key, { newValue }])));
      done?.();
    },
    async remove(keys: string | string[]) {
      await turn();
      for (const key of [keys].flat()) delete items[key];
    },
  };
}

/** What a stand-in browser starts with. */
interface BrowserOptions {
  /** `chrome` runs a service worker, `firefox` an event page. */
  kind?: 'chrome' | 'firefox';
  local?: Items;
  fetch?: (url: string, init?: RequestInit) => Promise<Response>;
  /** The language the browser says its own pages are in. */
  language?: string;
  /** The pages of the extension that are open. */
  pages?: WorkerClient[];
}

/** A browser with the extension in it. */
export class StandBrowser {
  kind: string;
  local: Items;
  session: Items = {};
  tabs = new Map<number, Tab>();
  /** The tab brought forward last. */
  active = 0;
  badge = '';
  /** The titles of the context menu's items. */
  titles: string[] = [];
  language: string;
  pages: WorkerClient[];
  /** Whether the extension's popup is open. */
  popup = false;
  popups = 0;
  canceled: number[] = [];
  fetch: (url: string, init?: RequestInit) => Promise<Response>;
  #nextTab = 1;
  #messages = new Listeners();
  #menu = new Listeners();
  #downloads = new Listeners();
  #requests = new Listeners();
  #installed = new Listeners();

  constructor({ kind = 'chrome', local = {}, fetch = async () => { throw new TypeError('Failed to fetch'); }, language = 'en', pages = [] }: BrowserOptions = {}) {
    this.kind = kind;
    this.local = local;
    this.fetch = fetch;
    this.language = language;
    this.pages = pages;
    this.wake();
  }

  /** Start the background, over what the browser holds: anew where it was ended for being idle. */
  wake(): void {
    this.#messages = new Listeners();
    this.#menu = new Listeners();
    this.#downloads = new Listeners();
    this.#requests = new Listeners();
    this.#installed = new Listeners();
    const changes = new Listeners();
    const known = (id: number): Tab => {
      const tab = this.tabs.get(id);
      if (!tab) throw new Error(`No tab with id: ${id}.`);
      return tab;
    };
    const worker = this.kind === 'chrome';
    class ServiceWorkerGlobalScope {}
    const self: Items = {};
    if (worker) Object.setPrototypeOf(self, ServiceWorkerGlobalScope.prototype);
    Object.assign(self, { addEventListener: (_type: string, listener: Listener) => { this.#requests.addListener(listener); }, location: { origin: 'chrome-extension://sealskin' }, clients: { matchAll: async () => [...this.pages], get: async (id: string) => this.pages.find((page) => page.id === id) } });
    const context: Items = {
      ...(worker ? { ServiceWorkerGlobalScope } : {}),
      self,
      chrome: {
        runtime: { id: 'sealskin', onMessage: this.#messages, onInstalled: this.#installed, getPlatformInfo: async () => ({}),
          getContexts: async ({ contextTypes }: { contextTypes: string[] }) => (this.popup && contextTypes.includes('POPUP') ? [{ contextType: 'POPUP' }] : []) },
        storage: {
          local: area(this.local, (given) => { changes.fire(given, 'local'); }),
          session: area(this.session),
          onChanged: changes,
        },
        tabs: {
          create: async ({ url }: { url: string }) => this.open(url),
          get: async (id: number) => ({ ...known(id) }),
          update: async (id: number) => { this.active = known(id).id; return { ...known(id) }; },
          remove: async (id: number) => { this.tabs.delete(known(id).id); },
        },
        windows: { update: async () => ({}) },
        action: { openPopup: async () => { this.popups += 1; }, setBadgeText: ({ text }: { text: string }) => { this.badge = text; } },
        contextMenus: { create: ({ title }: { title: string }) => { this.titles.push(title); }, onClicked: this.#menu },
        downloads: { cancel: async (id: number) => { this.canceled.push(id); }, ...(worker ? { onDeterminingFilename: this.#downloads } : {}) },
        i18n: { getUILanguage: () => this.language },
      },
      console: { log() {}, warn() {}, error() {} },
      navigator: { userAgent: worker ? 'Chrome' : 'Firefox' },
      fetch: (url: string, init?: RequestInit) => this.fetch(url, init),
      crypto, URL, URLSearchParams, MessageChannel, Response, ReadableStream, Blob, AbortSignal, TextEncoder, TextDecoder, ArrayBuffer, Uint8Array, DataView, TypeError, atob, btoa,
      setTimeout: (run: () => void, wait: number) => setTimeout(run, wait), clearTimeout: (timer: NodeJS.Timeout) => { clearTimeout(timer); },
      setInterval: (run: () => void, wait: number) => setInterval(run, wait), clearInterval: (timer: NodeJS.Timeout) => { clearInterval(timer); },
    };
    if (!worker) context.window = self;
    vm.runInNewContext(fs.readFileSync(BACKGROUND, 'utf8'), context);
  }

  /** Open a tab at an address. */
  open(url: string): Tab {
    const tab = { id: this.#nextTab++, url, windowId: 1 };
    this.tabs.set(tab.id, tab);
    return { ...tab };
  }

  /** Close the browser and start it again: its tabs are gone, their ids are given anew, and what it kept for the run is lost. */
  restart(): void {
    this.tabs.clear();
    this.#nextTab = 1;
    this.session = {};
    this.wake();
  }

  /** Ask the background as the extension's popup does, or as a page of it in a tab. */
  call(type: string, payload: object = {}, tab?: object): Promise<Items> {
    return new Promise((resolve) => {
      this.#messages.fire({ type, payload }, { tab }, (answer: unknown) => { resolve(isRecord(answer) ? structuredClone(answer) : {}); });
    });
  }

  /** Have the browser say that it installed the extension. */
  install(): void {
    this.#installed.fire();
  }

  /** Click an item of the extension's context menu. */
  click(menuItemId: string, info: object = {}): void {
    this.#menu.fire({ menuItemId, ...info });
  }

  /** Start a download; resolves with whether the browser may go on with it. */
  async download(item: { id: number; url: string; filename: string }): Promise<boolean> {
    let goes = false;
    this.#downloads.fire(item, () => { goes = true; });
    await settle();
    return goes;
  }

  /** Request an address of the extension from its service worker. */
  request(path: string): Promise<Response> {
    return new Promise((resolve) => {
      this.#requests.fire({ request: { url: `chrome-extension://sealskin${path}` }, respondWith: (answer: Response | Promise<Response>) => { resolve(answer); } });
    });
  }
}

/** Let the background and its browser answer each other for a while. */
export const settle = (ms = 30): Promise<void> => new Promise((resolve) => { setTimeout(resolve, ms); });
