/**
 * A page to run a page's own code on: a stand-in document made of the ids in
 * its markup, framed by a stand-in host that answers the bridge.
 * @module
 */
import fs from 'node:fs';

import { fields, messageOf } from '../src/lib/narrow.ts';

/** The page's elements by id: its markup's, and those of the markup its code writes. */
const ids = new Map<string, Stand>();
const markIds = (markup: string): void => {
  for (const [, tag, id] of markup.matchAll(/<(\w+)\b[^>]*?\bid="([\w-]+)"/g)) ids.set(id, new Stand(tag));
};

/** As much of an element as the page asks of one. */
export class Stand {
  /** Everything put on the page or in an element of it since, in order. */
  static appended: Stand[] = [];
  /** The element that has the focus. */
  static focused: Stand | null = null;
  tagName: string;
  className = '';
  id = '';
  dataset: Record<string, string> = {};
  style: { setProperty(): void; removeProperty(): void; display?: string } = { setProperty() {}, removeProperty() {} };
  hidden = false;
  files: unknown[] = [];
  disabled = false;
  value = '';
  textContent = '';
  children: Stand[] = [];
  options: Stand[] = [];
  parentElement: Stand | null = null;
  firstElementChild: Stand | null = null;
  clientWidth = 1200;
  isConnected = true;
  /** What this element's `closest` and `querySelectorAll` answer, by selector. */
  near = new Map<string, Stand>();
  inside = new Map<string, Stand[]>();
  classes = new Set<string>();
  classList = {
    add: (name: string) => this.classes.add(name),
    remove: (name: string) => this.classes.delete(name),
    contains: (name: string) => this.classes.has(name),
    toggle: (name: string, on: boolean) => { if (on) this.classes.add(name); else this.classes.delete(name); },
  };
  #listeners = new Map<string, ((event: object) => void)[]>();
  #parts = new Map<string, Stand>();
  #markup = '';
  constructor(tagName = 'div') { this.tagName = tagName.toUpperCase(); }
  get innerHTML() { return this.#markup; }
  set innerHTML(markup: string) {
    this.#markup = markup;
    markIds(markup);
    // A part looked up by its role alone is of the tag the markup gives it.
    for (const [, tag, role] of markup.matchAll(/<(\w+)\b[^>]*?\b(data-role="[\w-]+")/g)) if (!this.#parts.has(`[${role}]`)) this.#parts.set(`[${role}]`, new Stand(tag));
  }
  addEventListener(type: string, listener: (event: object) => void) { this.#listeners.set(type, [...(this.#listeners.get(type) ?? []), listener]); }
  removeEventListener(type: string, listener: (event: object) => void) { this.#listeners.set(type, (this.#listeners.get(type) ?? []).filter((other) => other !== listener)); }
  /** Send an event through the element, from the part of it a user would touch, with what else the event says. */
  send(type: string, target: Stand = this, more: object = {}) {
    if (this.disabled) return;
    for (const listener of this.#listeners.get(type) ?? []) listener({ type, target, preventDefault() {}, stopPropagation() {}, ...more });
  }
  closest(selector: string) { return this.near.get(selector) ?? null; }
  querySelectorAll(selector: string) { return this.inside.get(selector) ?? []; }
  querySelector(selector: string) {
    const named = ids.get(selector.slice(1));
    if (selector.startsWith('#') && named) return named;
    // Of the tag the selector ends on, where it names one.
    const part = this.#parts.get(selector) ?? new Stand(/(?:^|[\s>])([a-z]\w*)[^\s>]*$/.exec(selector)?.[1]);
    this.#parts.set(selector, part);
    return part;
  }
  contains(other: Stand | null) { return other !== null && [...this.inside.values()].some((parts) => parts.includes(other)); }
  matches() { return false; }
  getClientRects() { return [{}]; }
  append(...children: unknown[]) { for (const child of children) if (child instanceof Stand) this.appendChild(child); }
  prepend() {}
  appendChild(child: Stand) {
    Stand.appended.push(child);
    child.parentElement = this;
  }
  attributes = new Map<string, string>();
  setAttribute(name: string, value: string) { this.attributes.set(name, value); }
  getAttribute() { return null; }
  insertBefore() {}
  replaceChildren(...children: Stand[]) { this.children = children; }
  remove() {}
  focus() { Stand.focused = this; }
  scrollIntoView() {}
  select() {}
}

/** A call of the server a page made. */
interface Call {
  method: string;
  url: string;
  body: unknown;
}

/** What has the browser ask before the page is left. */
export const asking = new Set<object>();

/** Whether an answer is worked out from the call. */
const isAnswering = (answer: unknown): answer is (call: object) => unknown => typeof answer === 'function';

/**
 * Stand the globals of a page up, in place of a browser's.
 * @param page The page's file under `src/ui`.
 * @param answers What the server answers, by address, and the shell, by the request's type: a value, or a function of the call that returns one or a promise of it, a rejection being the error's message.
 * @param refused The bridge requests the host refuses, by type.
 * @returns The page's elements by id, and the calls it makes.
 */
export function standPage(page: string, answers: Record<string, unknown>, refused: string[] = []): { element: (id: string) => Stand; calls: Call[] } {
  ids.clear();
  markIds(fs.readFileSync(new URL(`../src/ui/${page}`, import.meta.url), 'utf8'));
  const element = (id: string): Stand => {
    const found = ids.get(id);
    if (!found) throw new Error(`${page} has no #${id}`);
    return found;
  };
  const calls: Call[] = [];
  let answered: (event: object) => void = () => {};
  const parent = {
    postMessage(message: unknown) {
      const { sealskin, id, type, payload } = fields(message);
      const url = String(fields(payload).url);
      let data: unknown = {};
      if (type === 'hello') data = { shell: 'web', locale: 'en', capabilities: {}, config: { serverIp: 'seal.example.org', username: 'ada', userSettings: {} } };
      // What the shell keeps, and what it opened the page with.
      const shells = answers[String(type)];
      if (shells !== undefined) data = isAnswering(shells) ? shells(fields(payload)) : shells;
      if (type === 'secureFetch') {
        const { method, body } = fields(fields(payload).options);
        const sent: unknown = typeof body === 'string' ? JSON.parse(body) : undefined;
        const call = { method: String(method), url, body: sent };
        calls.push(call);
        const answer = answers[url] ?? null;
        data = isAnswering(answer) ? answer(call) : answer;
      }
      const reply = (outcome: object): void => { answered({ data: { sealskin, id, ...outcome }, source: parent, origin: 'https://seal.example.org' }); };
      const refuse = refused.includes(String(type));
      const outcome = Promise.resolve(data).then((value) => ({ ok: !refuse, data: value, error: 'refused' }), (error: unknown) => ({ ok: false, error: messageOf(error) }));
      setTimeout(() => { void outcome.then(reply); }, 5);
    },
  };
  const document = Object.assign(new Stand(), {
    documentElement: new Stand('html'), body: new Stand('body'), head: new Stand('head'), baseURI: `https://seal.example.org/ui/${page}`,
    getElementById: (id: string) => ids.get(id) ?? null,
    createElement: (tag: string) => Object.assign(new Stand(tag), { content: new Stand() }),
  });
  Object.defineProperty(document, 'activeElement', { get: () => Stand.focused });
  const address = { origin: 'https://seal.example.org', pathname: `/ui/${page}`, search: '', href: document.baseURI };
  const kept = new Map<string, string>();
  const every = setInterval;
  Object.assign(globalThis, {
    window: { parent, location: address, matchMedia: () => ({ matches: true }), addEventListener(type: string, listener: (event: object) => void) { if (type === 'message') answered = listener; if (type === 'beforeunload') asking.add(listener); },
      removeEventListener(_type: string, listener: (event: object) => void) { asking.delete(listener); } },
    document, location: address, HTMLElement: Stand,
    CSS: { escape: (text: string) => text },
    getComputedStyle: () => ({ getPropertyValue: () => '' }),
    matchMedia: () => ({ matches: true }),
    ResizeObserver: class { observe() {} },
    sessionStorage: { getItem: (key: string) => kept.get(key) ?? null, setItem: (key: string, value: string) => kept.set(key, value), removeItem: (key: string) => kept.delete(key) },
    setInterval: (run: () => void, wait: number) => every(run, wait).unref(),
  });
  return { element, calls };
}

/** Let the page and its host answer each other for a while. */
export const settle = (ms = 150): Promise<void> => new Promise((resolve) => { setTimeout(resolve, ms); });

/** Press the confirming button of the dialog the page opened last. */
export function confirmed(): void {
  const button = new Stand('button');
  button.near.set('[data-role="confirm"]', button);
  Stand.appended.findLast((node) => node.className.includes('dialog-modal'))?.send('click', button);
}
