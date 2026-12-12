/**
 * The shell host's panels for a configured client whose connection fails: a
 * refused E2EE handshake has a panel of its own, with no certificate advice
 * and no "Open server", while a server that cannot be reached keeps the
 * unreachable panel. The host runs on a small stand-in document, with the
 * English strings the build emits. Runs after `npm run build`.
 */
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { test } from 'node:test';

const PAGE = new URL('../dist/extension/host.html', import.meta.url);
assert.ok(fs.existsSync(PAGE), 'build the client first (npm run build)');
const EN = JSON.parse(fs.readFileSync(new URL('../src/i18n/en.json', import.meta.url), 'utf8')).shell.host;

class Element {
  constructor(tag) {
    this.tagName = tag.toUpperCase();
    this.children = [];
    this.listeners = {};
    this.dataset = {};
    this.hidden = false;
    this.className = '';
    this.textContent = '';
    this.classList = { add() {}, remove() {} };
  }

  appendChild(child) { this.children.push(child); return child; }
  // As the DOM's `append`: a string becomes a text node, never markup.
  append(...children) {
    for (const child of children) {
      this.children.push(typeof child === 'string' ? Object.assign(new Element('#text'), { textContent: child }) : child);
    }
  }
  before() {}
  remove() {}
  setAttribute() {}
  addEventListener(type, listener) { (this.listeners[type] ||= []).push(listener); }
  get childElementCount() { return this.children.length; }
  set innerHTML(_html) { this.children = []; }
}

/** Every element under `root`, depth first. */
function walk(root) {
  return [root, ...root.children.flatMap(walk)];
}

const panel = new Element('div');
const iframe = new Element('iframe');
iframe.contentWindow = { postMessage() {} };
let onWindowMessage = null;
globalThis.__SHELL_TARGET__ = 'mobile'; // the host module starts no host of its own
globalThis.__I18N_FILES__ = { en: 'i18n/en.js' };
globalThis.location = { search: '', origin: 'chrome-extension://sealskin' };
globalThis.window = {
  addEventListener(type, listener) { if (type === 'message') onWindowMessage = listener; },
  removeEventListener() {},
};
globalThis.document = {
  baseURI: PAGE.href,
  body: { dataset: { page: 'options' }, appendChild() {} },
  documentElement: { classList: { add() {}, remove() {} } },
  getElementById: (id) => ({ 'host-panel': panel, 'app-frame': iframe })[id] || null,
  createElement: (tag) => new Element(tag),
  querySelector: () => null,
};
const { initHost } = await import('../src/shell/host.js');
const { HandshakeRefused, REFUSED_OLDER } = await import('../src/lib/e2ee.js');

const CONFIG = { serverIp: '127.0.0.1', apiPort: '8000', sessionPort: '8443', username: 'admin' };
const OLDER = new HandshakeRefused('The server answered with the first handshake version.', REFUSED_OLDER);
const ANSWER = new HandshakeRefused('Handshake failed: Server signature verification failed.');
// What the background answers for a call that failed (`handleMessage` in `shell/background.js`).
const failed = (error) => ({ success: false, error: error.message, ...(error instanceof HandshakeRefused ? { code: error.code } : {}) });

/** Start a host whose background answers `getUiBase` with `uiBase` and `secureFetch` with `fetched`, and wait for a panel other than loading. */
async function host({ uiBase, fetched = { success: true, data: {} } }) {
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

async function settled(done) {
  for (let i = 0; i < 200 && !done(); i++) await new Promise((resolve) => setTimeout(resolve, 10));
  assert.ok(done(), 'the host did not settle');
}

function shown() {
  const all = walk(panel);
  return {
    title: (all.find((el) => el.tagName === 'H2') || {}).textContent,
    texts: all.filter((el) => el.tagName === 'P' || el.tagName === 'CODE').map((el) => el.textContent),
    buttons: all.filter((el) => el.tagName === 'BUTTON').map((el) => el.textContent),
  };
}

test('a server answering an older handshake than the client takes shows the refused panel, not the unreachable one', async () => {
  await host({ uiBase: failed(OLDER) });
  const { title, texts, buttons } = shown();
  assert.equal(panel.hidden, false);
  assert.equal(title, EN.refusedOlderTitle);
  assert.deepEqual(texts, [EN.refusedOlderBody, '127.0.0.1:8443', OLDER.message, EN.refusedOlderCauses, EN.refusedRecover]);
  assert.deepEqual(buttons, [EN.changeConnection, EN.retry]);
  assert.ok(!texts.includes(EN.selfSigned) && !buttons.includes(EN.openServer));
});

test('an answer that fails a check shows the refused panel with its own reason', async () => {
  await host({ uiBase: failed(ANSWER) });
  const { title, texts, buttons } = shown();
  assert.equal(title, EN.refusedAnswerTitle);
  assert.deepEqual(texts, [EN.refusedAnswerBody, '127.0.0.1:8443', ANSWER.message, EN.refusedAnswerCauses, EN.refusedRecover]);
  assert.deepEqual(buttons, [EN.changeConnection, EN.retry]);
});

test('a server that cannot be reached keeps the unreachable panel and its certificate advice', async () => {
  await host({ uiBase: failed(new Error('Could not reach https://127.0.0.1:8443.')) });
  const { title, texts, buttons } = shown();
  assert.equal(title, EN.unreachableTitle);
  assert.ok(texts.includes(EN.selfSigned));
  assert.deepEqual(buttons, [EN.retry, EN.openServer, EN.changeConnection]);
});

test('a page name the host does not serve opens the launcher, and never reaches the frame', async () => {
  document.body.dataset.page = '../../api/admin/status';
  try {
    await host({ uiBase: { success: true, data: 'https://127.0.0.1:8443' } });
    assert.match(iframe.src, /^https:\/\/127\.0\.0\.1:8443\/ui\/popup\.html/);
  } finally {
    document.body.dataset.page = 'options';
  }
});

test('a refused handshake under a served page takes the frame over', async () => {
  await host({ uiBase: { success: true, data: 'https://127.0.0.1:8443' }, fetched: failed(OLDER) });
  assert.equal(iframe.hidden, false);
  assert.match(iframe.src, /^https:\/\/127\.0\.0\.1:8443\/ui\/options\.html/);
  await onWindowMessage({
    data: { sealskin: 1, id: 1, type: 'secureFetch', payload: { url: '/api/admin/status', options: { method: 'GET' } } },
    source: iframe.contentWindow,
    origin: 'https://127.0.0.1:8443',
  });
  assert.equal(iframe.hidden, true);
  assert.equal(shown().title, EN.refusedOlderTitle);
});
