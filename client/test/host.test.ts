/**
 * The shell host's panels for a configured client whose connection fails: a
 * refused E2EE handshake has a panel of its own, with no certificate advice
 * and no "Open server", while a server that cannot be reached keeps the
 * unreachable panel. The host runs on a small stand-in document, with the
 * English strings the build emits. Runs after `npm run build`.
 * @module
 */
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { mock, test } from 'node:test';

import { fields, stringOr } from '../src/lib/narrow.ts';

const PAGE = new URL('../dist/extension/host.html', import.meta.url);
assert.ok(fs.existsSync(PAGE), 'build the client first (npm run build)');
const HOST = fields(fields(fields(JSON.parse(fs.readFileSync(new URL('../src/i18n/en.json', import.meta.url), 'utf8'))).shell).host);
/**
 * An English string of the host.
 * @param key Its key under `shell.host`.
 * @returns The string, or undefined where `en.json` has none.
 */
const en = (key: string): string | undefined => stringOr(HOST[key]);

/** A message the window's listener is handed, as far as the host reads one. */
interface WindowMessage {
  data: unknown;
  source: unknown;
  origin: string;
}
type Listener = (event: WindowMessage) => unknown;

/** What holds the focus of the stand-in document. */
let focused: unknown = null;
const setFocus = (element: unknown): void => { focused = element; };

class Element {
  tagName: string;
  children: Element[] = [];
  listeners: Record<string, Listener[]> = {};
  dataset: Record<string, string> = {};
  hidden = false;
  className = '';
  textContent = '';
  classList = { add() {}, remove() {} };
  src = '';
  contentWindow?: { postMessage(message: unknown): void; location: { replace(url: string): void } };

  constructor(tag: string) {
    this.tagName = tag.toUpperCase();
  }

  appendChild(child: Element): Element { this.children.push(child); return child; }
  // As the DOM's `append`: a string becomes a text node, never markup.
  append(...children: (Element | string)[]): void {
    for (const child of children) {
      this.children.push(typeof child === 'string' ? Object.assign(new Element('#text'), { textContent: child }) : child);
    }
  }
  before(): void {}
  remove(): void {}
  setAttribute(): void {}
  contains(other: unknown): boolean { return walk(this).some((el) => el === other); }
  focus(): void { setFocus(this); }
  addEventListener(type: string, listener: Listener): void { (this.listeners[type] ||= []).push(listener); }
  get childElementCount(): number { return this.children.length; }
  set innerHTML(_html: string) { this.children = []; }
}

/**
 * Every element under an element.
 * @param root Where to start.
 * @returns `root` and its descendants, depth first.
 */
function walk(root: Element): Element[] {
  return [root, ...root.children.flatMap(walk)];
}

const panel = new Element('div');
const iframe = new Element('iframe');
const replaced: string[] = [];
/** What the host answered the framed page's calls. */
const answered: unknown[] = [];
iframe.contentWindow = { postMessage(message) { answered.push(message); }, location: { replace(url) { replaced.push(url); } } };
let onWindowMessage: Listener | null = null;
const byId: Record<string, Element> = { 'host-panel': panel, 'app-frame': iframe };
Object.assign(globalThis, {
  __SHELL_TARGET__: 'mobile', // the host module starts no host of its own
  __I18N_FILES__: { en: 'i18n/en.js' },
  location: { search: '', origin: 'chrome-extension://sealskin' },
  window: {
    addEventListener(type: string, listener: Listener) { if (type === 'message') onWindowMessage = listener; },
    removeEventListener() {},
  },
  document: {
    baseURI: PAGE.href,
    body: { dataset: { page: 'options' }, appendChild() {} },
    documentElement: { classList: { add() {}, remove() {} } },
    getElementById: (id: string) => byId[id] || null,
    createElement: (tag: string) => new Element(tag),
    querySelector: () => null,
    get activeElement() { return focused; },
  },
});
const { initHost } = await import('../src/shell/host.ts');
const { HandshakeRefused, REFUSED_OLDER } = await import('../src/lib/e2ee.ts');

const CONFIG = { serverIp: '127.0.0.1', apiPort: '8000', sessionPort: '8443', username: 'admin' };
const OLDER = new HandshakeRefused('The server answered with the first handshake version.', REFUSED_OLDER);
const ANSWER = new HandshakeRefused('Handshake failed: Server signature verification failed.');
// What the background answers for a call that failed (`handleMessage` in `shell/background.ts`).
const failed = (error: Error) => ({ success: false, error: error.message, ...(error instanceof HandshakeRefused ? { code: error.code } : {}) });

/**
 * Start a host whose background answers `getUiBase` and `secureFetch` as
 * given, and wait for a panel other than loading.
 * @param answers What the background answers each.
 * @param answers.uiBase Its answer to `getUiBase`.
 * @param answers.fetched Its answer to `secureFetch`.
 * @returns The host started.
 */
async function host({ uiBase, fetched = { success: true, data: {} } }: { uiBase: unknown; fetched?: unknown }) {
  iframe.hidden = true;
  iframe.src = '';
  panel.children = [];
  const started = initHost({
    shell: 'extension',
    transport: async ({ type }) => {
      if (type === 'getPublicConfig') return { success: true, data: CONFIG };
      if (type === 'getUiBase') return uiBase;
      if (type === 'secureFetch') return fetched;
      return { success: true, data: {} };
    },
  });
  await settled(() => !iframe.hidden || walk(panel).some((el) => el.tagName === 'H2'));
  return started;
}

/**
 * Wait for a condition, two seconds at most.
 * @param done The condition.
 * @throws AssertionError Where it does not come to hold.
 */
async function settled(done: () => boolean): Promise<void> {
  for (let i = 0; i < 200 && !done(); i++) await new Promise((resolve) => setTimeout(resolve, 10));
  assert.ok(done(), 'the host did not settle');
}

/**
 * What the panel shows.
 * @returns Its title, its paragraphs' and code's texts, and its buttons' labels.
 */
function shown() {
  const all = walk(panel);
  return {
    title: all.find((el) => el.tagName === 'H2')?.textContent,
    texts: all.filter((el) => el.tagName === 'P' || el.tagName === 'CODE').map((el) => el.textContent),
    buttons: all.filter((el) => el.tagName === 'BUTTON').map((el) => el.textContent),
  };
}

void test('a server answering an older handshake than the client takes shows the refused panel, not the unreachable one', async () => {
  await host({ uiBase: failed(OLDER) });
  const { title, texts, buttons } = shown();
  assert.equal(panel.hidden, false);
  assert.equal(title, en('refusedOlderTitle'));
  assert.deepEqual(texts, [en('refusedOlderBody'), '127.0.0.1:8443', OLDER.message, en('refusedOlderCauses'), en('refusedRecover')]);
  assert.deepEqual(buttons, [en('changeConnection'), en('retry')]);
  assert.ok(!texts.some((text) => text === en('selfSigned')) && !buttons.some((label) => label === en('openServer')));
});

void test('an answer that fails a check shows the refused panel with its own reason', async () => {
  await host({ uiBase: failed(ANSWER) });
  const { title, texts, buttons } = shown();
  assert.equal(title, en('refusedAnswerTitle'));
  assert.deepEqual(texts, [en('refusedAnswerBody'), '127.0.0.1:8443', ANSWER.message, en('refusedAnswerCauses'), en('refusedRecover')]);
  assert.deepEqual(buttons, [en('changeConnection'), en('retry')]);
});

void test('a server that cannot be reached keeps the unreachable panel and its certificate advice', async () => {
  await host({ uiBase: failed(new Error('Could not reach https://127.0.0.1:8443.')) });
  const { title, texts, buttons } = shown();
  assert.equal(title, en('unreachableTitle'));
  assert.ok(texts.some((text) => text === en('selfSigned')));
  assert.deepEqual(buttons, [en('retry'), en('openServer'), en('changeConnection')]);
});

void test('a page name the host does not serve opens the launcher, and never reaches the frame', async () => {
  document.body.dataset.page = '../../api/admin/status';
  try {
    await host({ uiBase: { success: true, data: 'https://127.0.0.1:8443' } });
    assert.match(iframe.src, /^https:\/\/127\.0\.0\.1:8443\/ui\/popup\.html/);
  } finally {
    document.body.dataset.page = 'options';
  }
});

void test('a refused handshake under a served page takes the frame over', async () => {
  await host({ uiBase: { success: true, data: 'https://127.0.0.1:8443' }, fetched: failed(OLDER) });
  assert.equal(iframe.hidden, false);
  assert.match(iframe.src, /^https:\/\/127\.0\.0\.1:8443\/ui\/options\.html/);
  assert.ok(onWindowMessage, 'the host listens for messages');
  await onWindowMessage({
    data: { sealskin: 1, id: 1, type: 'secureFetch', payload: { url: '/api/admin/status', options: { method: 'GET' } } },
    source: iframe.contentWindow,
    origin: 'https://127.0.0.1:8443',
  });
  assert.equal(iframe.hidden, true);
  assert.equal(shown().title, en('refusedOlderTitle'));
});

void test('the web app turns the frame with no history beside its own address', async () => {
  iframe.src = '';
  const pages: string[] = [];
  initHost({
    shell: 'web',
    launcher: 'home',
    connect() {},
    onPageChange: (page) => { pages.push(page); },
    transport: async ({ type }) => ({ success: true, data: type === 'getPublicConfig' ? CONFIG : 'https://127.0.0.1:8443' }),
  });
  await settled(() => pages.length > 0);
  assert.deepEqual(pages, ['options']);
  assert.deepEqual([replaced, iframe.src], [['https://127.0.0.1:8443/ui/options.html'], '']);
});

void test('a page that is sending a file is left when the user says so, and by nothing else', async () => {
  const pages: string[] = [];
  let connects = 0;
  const started = initHost({
    shell: 'web',
    launcher: 'home',
    connect() { connects += 1; },
    onPageChange: (page) => { pages.push(page); },
    transport: async ({ type }) => ({ success: true, data: type === 'getPublicConfig' ? CONFIG : 'https://127.0.0.1:8443' }),
  });
  await settled(() => pages.length > 0);
  const hold = (held: boolean): unknown => onWindowMessage?.({ data: { sealskin: 1, id: 1, type: 'hold', payload: { held } }, source: iframe.contentWindow, origin: 'https://127.0.0.1:8443' });
  const answers: boolean[] = [];
  const asked: unknown[] = [];
  Object.assign(window, { confirm: (question: string) => { asked.push(question); return answers.shift(); } });
  assert.equal(started.openPage('home'), true);
  await settled(() => pages.length === 2);
  assert.equal(asked.length, 0);
  let told = false;
  void Promise.resolve(hold(true)).then(() => { told = true; });
  answers.push(false, true);
  assert.equal(started.openPage('files'), false);
  await new Promise((resolve) => { setTimeout(resolve, 20); });
  assert.deepEqual([started.currentPage(), told, asked], ['home', false, [en('leaveUpload')]]);
  assert.equal(started.openPage('files'), true);
  await settled(() => told);
  assert.equal(pages.length, 2, 'the frame turns once the page has let go');
  await hold(false);
  await settled(() => pages.length === 3);
  // One that does not let go is left all the same.
  void hold(true);
  answers.push(true);
  assert.equal(started.openPage('home'), true);
  await settled(() => pages.length === 4);
  void hold(true);
  await hold(false);
  assert.deepEqual([started.openPage('files'), asked.length], [true, 3]);
  await settled(() => pages.length === 5);
  // The connection page takes the frame before the page's answer is through.
  void Promise.resolve(hold(true)).then(() => hold(false));
  assert.equal(started.openPage('connect'), true);
  await settled(() => connects > 0);
  assert.deepEqual([connects, asked.length], [1, 3]);
});

void test('a panel taller than the window scrolls from its top', () => {
  const rule = (selector: string): string => new RegExp(`(?:^|\\})\\s*(?:/\\*[^*]*\\*/\\s*)?${selector}\\s*\\{([^}]*)\\}`, 'm').exec(fs.readFileSync(new URL('host.css', PAGE), 'utf8'))?.[1] ?? '';
  assert.match(rule('#host-panel'), /overflow: auto/);
  // Centering by the flex container would leave the top out of reach.
  assert.doesNotMatch(rule('#host-panel'), /align-items|justify-content/);
  assert.match(rule('\\.host-box'), /margin: auto/);
});

void test('every text of the panels is a string the languages have', () => {
  const source = fs.readFileSync(new URL('../src/shell/host.ts', import.meta.url), 'utf8');
  // A panel's detail is a failure's own message or a string of the table, never a sentence written in place.
  assert.deepEqual([...source.matchAll(/showPanel\('\w+', '([^']+)'\)/g)].map(([, text]) => text), []);
  assert.ok(en('slowBody'));
});

void test('a server that does not answer can be left for another connection, and does not come back over it', async () => {
  iframe.src = '';
  let fail: (answer: unknown) => void = () => {};
  mock.timers.enable({ apis: ['setTimeout'] });
  try {
    initHost({
      shell: 'extension',
      transport: ({ type }) => (type === 'getUiBase' ? new Promise((resolve) => { fail = resolve; }) : Promise.resolve({ success: true, data: CONFIG })),
    });
    for (let i = 0; i < 50; i++) await new Promise((resolve) => { setImmediate(resolve); });
    const change = walk(panel).find((el) => el.textContent === en('changeConnection'));
    assert.ok(change?.hidden, 'not offered while the server may still answer');
    mock.timers.tick(5000);
    assert.equal(change.hidden, false);
    change.listeners.click[0]({ data: null, source: null, origin: '' });
    assert.equal(iframe.src, 'connect.html');
    fail(failed(new Error('Could not reach https://127.0.0.1:8443.')));
    for (let i = 0; i < 20; i++) await new Promise((resolve) => { setImmediate(resolve); });
    assert.deepEqual([panel.hidden, iframe.hidden], [true, false]);
  } finally {
    mock.timers.reset();
  }
});

void test('the focus stays in the panel a button of it brings, and goes to the page that takes its place', async () => {
  let base: unknown = failed(new Error('Could not reach https://127.0.0.1:8443.'));
  const started = initHost({
    shell: 'extension',
    transport: async ({ type }) => (type === 'getUiBase' ? base : { success: true, data: CONFIG }),
  });
  const title = (): string | undefined => walk(panel).find((el) => el.tagName === 'H2')?.textContent;
  await settled(() => title() === en('unreachableTitle'));
  focused = walk(panel).find((el) => el.textContent === en('retry'));
  await started.boot();
  assert.equal(title(), en('unreachableTitle'));
  assert.ok(focused === panel.children[0], 'the focus is in the panel');
  base = { success: true, data: 'https://127.0.0.1:8443' };
  await started.boot();
  await onWindowMessage?.({ data: { sealskin: 1, id: 1, type: 'hello', payload: { bridge: 1 } }, source: iframe.contentWindow, origin: 'https://127.0.0.1:8443' });
  assert.ok(focused === iframe, 'the focus is in the page');
});

void test('the host knows whether there is a connection to go back to, reached or not', async () => {
  let config: unknown = CONFIG;
  const started = initHost({
    shell: 'mobile',
    transport: async ({ type }) => ({ success: true, data: type === 'getPublicConfig' ? config : 'https://127.0.0.1:8443', ...(type === 'getUiBase' ? { success: false, error: 'Could not reach it.' } : {}) }),
  });
  await settled(() => walk(panel).some((el) => el.tagName === 'H2'));
  started.openPage('connect');
  assert.deepEqual([started.currentPage(), started.connected()], ['connect', true]);
  config = null;
  started.openPage('popup');
  await settled(() => started.currentPage() === 'connect');
  assert.equal(started.connected(), false);
});

void test('a server held to HTTPS has its panel, and a page is told the reason without the prefix that is for the host', async () => {
  const why = 'Could not connect to https://127.0.0.1:8443.';
  const held = failed(new Error(`https-held: ${why}`));
  await host({ uiBase: held });
  assert.equal(shown().title, en('heldTitle'));
  assert.deepEqual(shown().texts, [en('heldBody'), why]);
  for (const [page, origin] of [['connect', 'chrome-extension://sealskin'], ['options', 'https://127.0.0.1:8443']]) {
    document.body.dataset.page = page;
    try {
      await host({ uiBase: { success: true, data: 'https://127.0.0.1:8443' }, fetched: held });
      answered.length = 0;
      await onWindowMessage?.({ data: { sealskin: 1, id: 1, type: 'secureFetch', payload: { url: '/api/admin/status', options: { method: 'POST' } } }, source: iframe.contentWindow, origin });
      assert.deepEqual(answered.map((answer) => fields(answer).error), [why], page);
    } finally {
      document.body.dataset.page = 'options';
    }
  }
});
