/**
 * A page's own markup as a small document, for the pages whose code builds
 * tables and forms from markup of its own and finds its way in them: enough
 * of the DOM to parse it, select in it, and send events up through it. It
 * lays nothing out, and checks of a form only what it requires and its patterns.
 * Compare its elements with `===` inside `assert.ok`: an `assert.equal` that
 * fails writes out both with all they hang on, which takes gigabytes.
 * @module
 */
import fs from 'node:fs';
import { BroadcastChannel as BroadcastChannel_ } from 'node:worker_threads';

import { fields } from '../src/lib/narrow.ts';

const VOID = new Set(['area', 'br', 'col', 'hr', 'img', 'input', 'link', 'meta', 'source']);
const ENTITIES: Record<string, string> = { amp: '&', lt: '<', gt: '>', quot: '"', '#39': "'", '#039': "'", times: '×', nbsp: ' ', laquo: '«', raquo: '»' };
const decoded = (text: string): string => text.replace(/&([#\w]+);/g, (whole, name: string) => ENTITIES[name] ?? whole);
const dashed = (name: string): string => name.replace(/[A-Z]/g, (letter) => `-${letter.toLowerCase()}`);

type Listener = (event: Sent) => unknown;

/** An event on its way up from its target. */
export class Sent {
  type: string;
  target: Element_ | null = null;
  isTrusted = false;
  key = '';
  stopped = false;
  defaultPrevented = false;
  constructor(type: string, more: object = {}) { this.type = type; Object.assign(this, more); }
  preventDefault(): void { this.defaultPrevented = true; }
  stopPropagation(): void { this.stopped = true; }
}

const watchers = new Map<Element_, Set<() => void>>();
let focused: Element_ | null = null;
const giveFocus = (element: Element_ | null): void => { focused = element; };

/** An element of the page. */
export class Element_ {
  tagName: string;
  parentElement: Element_ | null = null;
  nodes: (Element_ | string)[] = [];
  attributes = new Map<string, string>();
  listeners = new Map<string, Set<Listener>>();
  checked = false;
  selected = false;
  onsubmit: Listener | null = null;
  oninput: Listener | null = null;
  files: File[] = [];
  scrollTop = 0;
  scrollHeight = 0;
  clientHeight = 0;
  clientWidth = 1200;
  returned = '';
  readonly style: Record<string, string>;
  readonly dataset: Record<string, string>;
  #value: string | null = null;
  constructor(tag: string) {
    this.tagName = tag.toUpperCase();
    this.style = new Proxy<Record<string, string>>({}, {
      get: (held, name) => (name === 'setProperty' || name === 'removeProperty' ? (key: string, value = '') => { held[key] = value; } : held[String(name)] ?? ''),
      set: (held, name, value) => { held[String(name)] = String(value); watchers.get(this)?.forEach((tell) => { tell(); }); return true; },
    });
    this.dataset = new Proxy<Record<string, string>>({}, {
      get: (_, name) => this.attributes.get(`data-${dashed(String(name))}`),
      set: (_, name, value) => { this.attributes.set(`data-${dashed(String(name))}`, String(value)); return true; },
      has: (_, name) => this.attributes.has(`data-${dashed(String(name))}`),
      deleteProperty: (_, name) => { this.attributes.delete(`data-${dashed(String(name))}`); return true; },
      ownKeys: () => [...this.attributes.keys()].filter((name) => name.startsWith('data-')).map((name) => name.slice(5).replace(/-(\w)/g, (_, letter: string) => letter.toUpperCase())),
      getOwnPropertyDescriptor: (_, name) => ({ configurable: true, enumerable: true, value: this.attributes.get(`data-${dashed(String(name))}`) }),
    });
  }

  // --- What it holds
  get children(): Element_[] { return this.nodes.filter((node) => node instanceof Element_); }
  get firstElementChild(): Element_ | null { return this.children[0] ?? null; }
  /** A template holds its own nodes here. */
  get content(): Element_ { return this; }
  get previousElementSibling(): Element_ | null { const all = this.parentElement?.children ?? []; return all[all.indexOf(this) - 1] ?? null; }
  get all(): Element_[] { return this.children.flatMap((child) => [child, ...child.all]); }
  get textContent(): string { return this.nodes.map((node) => (node instanceof Element_ ? node.textContent : node)).join(''); }
  set textContent(text: unknown) { this.replaceChildren(String(text)); }
  get innerHTML(): string { return this.nodes.map((node) => (node instanceof Element_ ? node.outerHTML : node)).join(''); }
  set innerHTML(markup: string) { this.replaceChildren(...parse(markup)); }
  get outerHTML(): string { return `<${this.tagName.toLowerCase()}${[...this.attributes].map(([name, value]) => ` ${name}="${value}"`).join('')}>${this.innerHTML}</${this.tagName.toLowerCase()}>`; }
  append(...given: unknown[]): void {
    for (const node of given) {
      if (node instanceof Element_) { node.remove(); node.parentElement = this; this.nodes.push(node); } else this.nodes.push(String(node));
    }
  }
  prepend(...given: unknown[]): void { const kept = this.nodes; this.nodes = []; this.append(...given); this.nodes.push(...kept.filter((node) => !this.nodes.includes(node))); }
  appendChild(node: Element_): Element_ { this.append(node); return node; }
  add(option: Element_): void { this.append(option); }
  insertBefore(node: Element_, before: Element_ | null): void { this.append(node); if (before) { this.nodes.pop(); this.nodes.splice(this.nodes.indexOf(before), 0, node); } }
  insertAdjacentHTML(_where: string, markup: string): void { this.append(...parse(markup)); }
  replaceChildren(...given: unknown[]): void { this.children.forEach((child) => { child.parentElement = null; }); this.nodes = []; this.append(...given); }
  replaceWith(node: Element_): void { const { parentElement } = this; if (!parentElement) return; parentElement.nodes[parentElement.nodes.indexOf(this)] = node; node.parentElement = parentElement; this.parentElement = null; }
  remove(): void { if (this.parentElement) this.parentElement.nodes = this.parentElement.nodes.filter((node) => node !== this); this.parentElement = null; }
  contains(other: Element_ | null): boolean { return other === this || (other !== null && this.all.includes(other)); }
  get isConnected(): boolean { return this.tagName === 'HTML' || Boolean(this.parentElement?.isConnected); }

  // --- Its attributes
  getAttribute(name: string): string | null { return this.attributes.get(name) ?? null; }
  setAttribute(name: string, value: string): void { this.attributes.set(name, String(value)); if (name === 'checked') this.checked = true; if (name === 'selected') this.selected = true; }
  removeAttribute(name: string): void { this.attributes.delete(name); }
  #flag(name: string, on: boolean): void { if (on) this.attributes.set(name, ''); else this.attributes.delete(name); }
  get id(): string { return this.getAttribute('id') ?? ''; }
  set id(id: string) { this.setAttribute('id', id); }
  get type(): string { return this.getAttribute('type') ?? (this.tagName === 'BUTTON' ? 'submit' : 'text'); }
  set type(kind: string) { this.setAttribute('type', kind); }
  get title(): string { return this.getAttribute('title') ?? ''; }
  set title(text: string) { this.setAttribute('title', text); }
  get placeholder(): string { return this.getAttribute('placeholder') ?? ''; }
  set placeholder(text: string) { this.setAttribute('placeholder', text); }
  get src(): string { return this.getAttribute('src') ?? ''; }
  set src(address: string) { this.setAttribute('src', address); }
  get hidden(): boolean { return this.attributes.has('hidden'); }
  set hidden(on: boolean) { this.#flag('hidden', on); }
  get disabled(): boolean { return this.attributes.has('disabled'); }
  set disabled(on: boolean) { this.#flag('disabled', on); }
  get required(): boolean { return this.attributes.has('required'); }
  set required(on: boolean) { this.#flag('required', on); }
  get readOnly(): boolean { return this.attributes.has('readonly'); }
  set readOnly(on: boolean) { this.#flag('readonly', on); }
  get open(): boolean { return this.attributes.has('open'); }
  set open(on: boolean) { this.#flag('open', on); }
  get className(): string { return this.getAttribute('class') ?? ''; }
  set className(names: string) { this.setAttribute('class', names); }
  get classList(): { add(name: string): void; remove(name: string): void; contains(name: string): boolean; toggle(name: string, on?: boolean): boolean } {
    const names = new Set(this.className.split(/\s+/).filter(Boolean));
    const keep = (): void => { this.className = [...names].join(' '); };
    return {
      add: (name) => { names.add(name); keep(); },
      remove: (name) => { names.delete(name); keep(); },
      contains: (name) => names.has(name),
      toggle: (name, on = !names.has(name)) => { if (on) names.add(name); else names.delete(name); keep(); return on; },
    };
  }

  // --- A control's value
  get options(): Element_[] { return this.all.filter((element) => element.tagName === 'OPTION'); }
  get selectedOptions(): Element_[] {
    const picked = this.options.filter((option) => option.selected);
    if (this.attributes.has('multiple')) return picked;
    return this.#value === null || this.options.some((option) => option.value === this.#value) ? (picked.length ? picked.slice(-1) : this.options.slice(0, 1)) : [];
  }
  get selectedIndex(): number { return this.options.indexOf(this.selectedOptions[0]); }
  set selectedIndex(at: number) { this.options.forEach((option, index) => { option.selected = index === at; }); }
  get text(): string { return this.textContent; }
  get value(): string {
    if (this.tagName === 'SELECT') return this.selectedOptions[0]?.value ?? '';
    if (this.tagName === 'OPTION') return this.getAttribute('value') ?? this.textContent;
    return this.#value ?? (this.tagName === 'TEXTAREA' ? this.textContent.replace(/^\n/, '') : this.getAttribute('value') ?? (this.type === 'checkbox' ? 'on' : ''));
  }
  set value(value: unknown) {
    const text = String(value);
    if (this.tagName === 'OPTION') { this.setAttribute('value', text); return; }
    if (this.tagName === 'SELECT') this.options.forEach((option) => { option.selected = option.value === text; });
    this.#value = text;
  }
  reset(): void {
    this.all.forEach((element) => {
      element.#value = null;
      element.checked = element.attributes.has('checked');
      element.selected = element.attributes.has('selected');
    });
    this.dispatchEvent(new Sent('reset'));
  }
  checkValidity(): boolean {
    return [this, ...this.all].every((element) => {
      const pattern = element.getAttribute('pattern');
      return element.disabled || (element.value === '' ? !element.required : pattern === null || new RegExp(`^(?:${pattern})$`, 'v').test(element.value));
    });
  }
  reportValidity(): boolean { return this.checkValidity(); }
  select(): void {}

  // --- Finding
  matches(selector: string): boolean { return parts(selector).some((path) => fits(this, path)); }
  closest(selector: string): Element_ | null { return this.matches(selector) ? this : this.parentElement?.closest(selector) ?? null; }
  querySelectorAll(selector: string): Element_[] { return this.all.filter((element) => element.matches(selector)); }
  querySelector(selector: string): Element_ | null { return this.all.find((element) => element.matches(selector)) ?? null; }

  // --- Events
  addEventListener(type: string, listener: Listener): void { this.listeners.set(type, (this.listeners.get(type) ?? new Set()).add(listener)); }
  removeEventListener(type: string, listener: Listener): void { this.listeners.get(type)?.delete(listener); }
  dispatchEvent(event: Sent): boolean {
    event.target ??= this;
    if (event.type === 'submit') this.onsubmit?.(event);
    if (event.type === 'input') this.oninput?.(event);
    [...this.listeners.get(event.type) ?? []].forEach((listener) => { listener(event); });
    if (!event.stopped) (this.parentElement ?? (this.tagName === 'HTML' ? page?.window : null))?.dispatchEvent(event);
    return !event.defaultPrevented;
  }
  /** Click it as a user would: a disabled control takes no click, and a form's button submits the form. */
  click(): void {
    if (this.disabled || this.closest('button')?.disabled) return;
    if (this.type === 'checkbox' && this.tagName === 'INPUT') {
      this.checked = !this.checked;
      this.dispatchEvent(new Sent('input'));
      this.dispatchEvent(new Sent('change'));
    }
    this.dispatchEvent(new Sent('click'));
    if (this.tagName === 'BUTTON' && this.type === 'submit') this.closest('form')?.dispatchEvent(new Sent('submit'));
  }
  /** Give it a value as a user would. */
  type_(value: string): void { this.value = value; this.dispatchEvent(new Sent('input')); this.dispatchEvent(new Sent('change')); }
  focus(): void { if (this.isConnected && !this.disabled) giveFocus(this); }
  blur(): void { if (focused === this) giveFocus(null); }
  /** How often it was brought into view. */
  brought = 0;
  scrollIntoView(): void { this.brought += 1; }
  getClientRects(): object[] { return [{}]; }
  getBoundingClientRect(): object { return { left: 0, top: 0, right: 0, bottom: 0, width: 0, height: 0 }; }
}

/** One step of a selector: how it hangs on the step before, and what the element must be. */
interface Step { direct: boolean; tests: ((element: Element_) => boolean)[] }

const known = new Map<string, Step[][]>();
function parts(selector: string): Step[][] {
  const kept = known.get(selector);
  if (kept) return kept;
  const made = selector.split(/,(?![^(]*\))/).map((path) => {
    const steps: Step[] = [];
    let direct = false;
    for (const [word] of path.trim().matchAll(/>|(?:\[[^\]]*\]|\([^)]*\)|[^\s>[(])+/g)) {
      if (word === '>') { direct = true; continue; }
      const tests: Step['tests'] = [];
      for (const [whole, tag, id, name, key, wanted, not, state] of word.matchAll(/^([a-zA-Z][\w-]*)|#([\w-]+)|\.([\w-]+)|\[([\w-]+)(?:="?([^"\]]*)"?)?\]|:not\(([^)]*)\)|:([\w-]+)|\*/g)) {
        if (tag) tests.push((element) => element.tagName === tag.toUpperCase());
        else if (id) tests.push((element) => element.id === id);
        else if (name) tests.push((element) => element.classList.contains(name));
        else if (key) tests.push((element) => (wanted === undefined ? element.attributes.has(key) : element.getAttribute(key) === wanted));
        else if (not) tests.push((element) => !element.matches(not));
        else if (state === 'checked') tests.push((element) => element.checked || element.selected);
        else if (state === 'disabled') tests.push((element) => element.disabled);
        else if (whole !== '*') throw new Error(`The small document knows no ${whole}.`);
      }
      steps.push({ direct, tests });
      direct = false;
    }
    return steps;
  });
  known.set(selector, made);
  return made;
}

function fits(element: Element_, path: Step[]): boolean {
  const step = path.at(-1);
  if (!step || !step.tests.every((test) => test(element))) return false;
  const rest = path.slice(0, -1);
  if (!rest.length) return true;
  for (let up = element.parentElement; up; up = step.direct ? null : up.parentElement) if (fits(up, rest)) return true;
  return false;
}

function parse(markup: string): (Element_ | string)[] {
  const top = new Element_('template');
  let at = top;
  for (const [, comment, end, tag, attributes, text] of markup.matchAll(/(<!--[\s\S]*?-->|<!DOCTYPE[^>]*>)|<\/([\w-]+)\s*>|<([\w-]+)((?:\s+[^\s=>/]+(?:\s*=\s*(?:"[^"]*"|'[^']*'|[^\s>]+))?)*)\s*\/?>|([^<]+|<)/gi)) {
    if (comment) continue;
    if (end) {
      for (let up: Element_ | null = at; up && up !== top; up = up.parentElement) if (up.tagName === end.toUpperCase()) { at = up.parentElement ?? top; break; }
    } else if (tag) {
      if (at.tagName === tag.toUpperCase() && ['OPTION', 'LI', 'TR', 'TD'].includes(at.tagName)) at = at.parentElement ?? top;
      const made = new Element_(tag);
      for (const [, name, quoted, single, bare] of attributes.matchAll(/([^\s=>/]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+)))?/g)) made.setAttribute(name, decoded(quoted ?? single ?? bare ?? ''));
      for (const [, name, value] of (made.getAttribute('style') ?? '').matchAll(/([\w-]+)\s*:\s*([^;]+)/g)) made.style[name.replace(/-(\w)/g, (_, letter: string) => letter.toUpperCase())] = value.trim();
      at.append(made);
      if (!VOID.has(tag.toLowerCase())) at = made;
    } else if (text) {
      at.append(decoded(text));
    }
  }
  const { nodes } = top;
  top.children.forEach((child) => { child.parentElement = null; });
  return nodes;
}

/** A call of the server the page made. */
export interface Call { method: string; url: string; body: unknown }
/** What the server answers a call: a value, or what a function of the call returns, late or never where it says so; what it throws is the failure. */
export type Answers = Record<string, unknown>;

/** The page's root and its window. */
let page: { window: Element_ } | null = null;

/** The page under test. */
export interface Page {
  /** The one element a selector finds. */
  get(selector: string): Element_;
  find(selector: string): Element_[];
  calls: Call[];
  answers: Answers;
  /** Send an event to the window's own listeners, as a key pressed anywhere. */
  press(key: string): void;
  focused(): Element_ | null;
}

/**
 * Stand a page of the web app up on its own markup, in place of a browser's.
 * @param file The page's file under `src/ui`.
 * @param answers What the server answers, by `METHOD address`, or by the address for any method, and the shell, by the request's type; the test may change it.
 * @returns The page.
 */
export function openPage(file: string, answers: Answers): Page {
  const root = new Element_('html');
  const markup = fs.readFileSync(new URL(`../src/ui/${file}`, import.meta.url), 'utf8');
  root.append(...(parse(markup).filter((node) => node instanceof Element_)[0]?.nodes ?? []));
  const body = root.querySelector('body') ?? new Element_('body');
  const calls: Call[] = [];
  const frame = new Element_('window');
  page = { window: frame };
  let hear: (event: object) => void = () => {};
  const origin = 'https://seal.example.org';
  const parent = {
    postMessage(message: unknown) {
      const { sealskin, id, type, payload } = fields(message);
      const tell = (ok: boolean, data: unknown): void => { spoke = performance.now(); setTimeout(() => { spoke = performance.now(); hear({ data: { sealskin, id, ok, data, error: ok ? '' : String(fields(data).message) }, source: parent, origin }); }, 1); };
      if (type === 'hello') { tell(true, { shell: 'web', locale: 'en', capabilities: {}, config: { serverIp: 'seal.example.org', sessionPort: 443, username: 'ada', userSettings: {} }, ...fields(answers.hello) }); return; }
      if (type !== 'secureFetch') {
        // The shell's own answers are listed by the request's type.
        const given = answers[String(type)];
        Promise.resolve(typeof given === 'function' ? Reflect.apply(given, undefined, [payload]) : given).then((data) => { tell(true, data ?? {}); }, (error: unknown) => { tell(false, error); });
        return;
      }
      const { url, options } = fields(payload);
      const { method, body: sent } = fields(options);
      const call = { method: String(method), url: String(url), body: typeof sent === 'string' ? JSON.parse(sent) as unknown : undefined };
      calls.push(call);
      const given = answers[`${call.method} ${call.url}`] ?? answers[call.url];
      Promise.resolve(call).then((made): unknown => (typeof given === 'function' ? Reflect.apply(given, undefined, [made]) : given)).then((data) => { tell(true, data ?? null); }, (error: unknown) => { tell(false, error); });
    },
  };
  const document = Object.assign(root, {
    documentElement: root, body, head: root.querySelector('head') ?? new Element_('head'), baseURI: `${origin}/ui/${file}`,
    getElementById: (id: string) => root.all.find((element) => element.id === id) ?? null,
    createElement: (tag: string) => new Element_(tag),
    createTextNode: (text: string) => text,
  });
  Object.defineProperty(document, 'activeElement', { get: () => (focused?.isConnected ? focused : body) });
  const address = { origin, protocol: 'https:', hostname: 'seal.example.org', port: '', pathname: `/ui/${file}`, search: '', href: document.baseURI };
  const kept = new Map<string, string>();
  const storage = { getItem: (key: string) => kept.get(key) ?? null, setItem: (key: string, value: string) => { kept.set(key, value); }, removeItem: (key: string) => { kept.delete(key); } };
  const [every, after] = [setInterval, setTimeout];
  Object.assign(frame, {
    parent, location: address, matchMedia: () => ({ matches: false, addEventListener() {} }),
    addEventListener(type: string, listener: Listener) { if (type === 'message') hear = (event) => { listener(Object.assign(new Sent('message'), event)); }; else Element_.prototype.addEventListener.call(frame, type, listener); },
  });
  Object.assign(globalThis, {
    window: frame, document, location: address, HTMLElement: Element_, Element: Element_, Event: Sent,
    Option: function (text: string, value: string) { const option = new Element_('option'); option.append(text); option.setAttribute('value', value); return option; },
    CSS: { escape: (text: string) => text },
    getComputedStyle: () => ({ getPropertyValue: () => '' }),
    ResizeObserver: class { observe() {} disconnect() {} },
    MutationObserver: class {
      #tell: () => void;
      #held: Element_ | null = null;
      constructor(tell: () => void) { this.#tell = () => { queueMicrotask(tell); }; }
      observe(element: Element_) { this.#held = element; watchers.set(element, (watchers.get(element) ?? new Set()).add(this.#tell)); }
      disconnect() { if (this.#held) watchers.get(this.#held)?.delete(this.#tell); }
    },
    localStorage: storage, sessionStorage: storage,
    fetch: (address_: string | URL) => Promise.resolve(new Response(JSON.stringify(answers[`GET ${new URL(String(address_)).pathname}`] ?? {}))),
    setInterval: (run: () => void, wait: number) => every(run, wait).unref(),
    // A request the test leaves unanswered does not keep it running.
    setTimeout: (run: () => void, wait: number) => (wait > 1000 ? after(run, wait).unref() : after(run, wait)),
    BroadcastChannel: class extends BroadcastChannel_ { constructor(name: string) { super(name); this.unref(); } },
  });
  const get = (selector: string): Element_ => {
    const found = root.querySelector(selector);
    if (!found) throw new Error(`${file} shows no ${selector}`);
    return found;
  };
  return {
    get, calls, answers,
    find: (selector) => root.querySelectorAll(selector),
    press: (key) => { (focused?.isConnected ? focused : body).dispatchEvent(new Sent('keydown', { key })); },
    focused: () => focused,
  };
}

/** When the page and its server last had a word with each other. */
let spoke = 0;

/**
 * Let the page and its server answer each other until both have been quiet.
 * @param ms For how long.
 */
export async function settle(ms = 25): Promise<void> {
  spoke = performance.now();
  while (performance.now() - spoke < ms) await new Promise((resolve) => { setTimeout(resolve, 5); });
}

/**
 * Wait for what the page draws once its modules and its language are read, which on a busy machine outlasts any quiet.
 * @param done Whether it is there; ten seconds at most.
 */
export async function until(done: () => boolean): Promise<void> {
  for (let tries = 0; tries < 1000 && !done(); tries++) await new Promise((resolve) => { setTimeout(resolve, 10); });
  await settle();
}

/** An answer that comes when the test says so. */
export function held(): { answer: () => Promise<unknown>; give: (data: unknown) => void; fail: (message: string) => void } {
  const { promise, resolve, reject } = Promise.withResolvers<unknown>();
  return { answer: () => promise, give: resolve, fail: (message) => { reject(new Error(message)); } };
}
