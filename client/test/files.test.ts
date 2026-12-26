/**
 * The file manager: the page's own code on a stand-in page.
 * @module
 */
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { before, test } from 'node:test';

import { fields } from '../src/lib/narrow.ts';
import { asking, confirmed, settle, Stand, standPage } from './stand-page.ts';

/** The names a folder of the stand-in server holds, by the start of its listing's address, and how long that takes to say. */
const folders = new Map<string, { names: string[]; ms: number }>();
const listing = (home: string, path: string, page = 1): string => `/api/files/list/${home}?${new URLSearchParams({ path, page: String(page), per_page: '100' }).toString()}`;
const answers: Record<string, unknown> = {
  '/api/cluster': { clustered: false },
  '/api/homedirs': { home_dirs: ['play', 'work'] },
};

/** Put files in a folder of the stand-in server. */
function folder(home: string, path: string, names: string[], ms = 0): void {
  const at = listing(home, path);
  folders.set(at, { names, ms });
  answers[at] = async () => {
    const held = folders.get(at);
    await settle(held?.ms ?? 0);
    const items = (held?.names ?? []).map((name) => ({ name, path: path + name, is_dir: false, size: 1, mtime: 1 }));
    return { items, page: 1, per_page: 100, total: items.length };
  };
}

folder('play', '/', ['play.txt']);
folder('work', '/', ['work.txt']);
const { element, calls } = standPage('files.html', answers);
const { error, warn } = console;
/** Click a link of the sidebar. */
function openHome(home: string): void {
  const link = new Stand('button');
  Object.assign(link.dataset, { view: 'files', homedir: home });
  link.near.set('.nav-link', link);
  element('homedir-sidebar').send('click', link);
}
/** Click a folder's name in the list. */
function openFolder(path: string, type = 'click', more: object = {}, isDir = true): void {
  const row = new Stand('tr');
  Object.assign(row.dataset, { path, isDir: String(isDir) });
  const name = new Stand();
  name.near = new Map([['tr', row], ['.file-item-name', name]]);
  element('file-list-body').send(type, name, more);
}

before(async () => {
  // The stand-in host serves no language file, so the page says its keys.
  Object.assign(console, { error() {}, warn() {} });
  await import('../src/ui/files.ts');
  await settle();
  Object.assign(console, { error, warn });
});

void test('a home opened while another is still being listed shows its own files', async () => {
  folder('work', '/', ['work.txt'], 60);
  openHome('work');
  await settle(20);
  openHome('play');
  await settle(150);
  assert.match(element('file-list-body').innerHTML, /play\.txt/);
  assert.doesNotMatch(element('file-list-body').innerHTML, /work\.txt/);
  assert.ok(calls.length);
});

void test('a folder whose name begins like the shared files is not taken for them', async () => {
  folder('work', '/Desktop/files-old', ['old.txt']);
  openHome('work');
  await settle(100);
  openFolder('/Desktop/files-old');
  await settle();
  assert.match(element('file-list-body').innerHTML, /old\.txt/);
  answers['/api/files/list/_sealskin_shared_files?path=%2Freports&page=1&per_page=100'] = { items: [{ name: 'shared.txt', path: '/reports/shared.txt' }], page: 1, per_page: 100, total: 1 };
  openFolder('/Desktop/files/reports');
  await settle();
  assert.match(element('file-list-body').innerHTML, /shared\.txt/);
});

/** Let the user pick files for an input of the page. */
function pick(input: string, files: File[]): void {
  element(input).files = files;
  element(input).send('change');
}
const finished = (): unknown[] => calls.filter(({ url }) => url.startsWith('/api/files/upload_to_dir/')).map(({ url, body }) => [url.split('/').pop(), fields(body).path, fields(body).filename]);

void test('more files than the server takes at once all arrive', async () => {
  let open = 0;
  answers['/api/upload/initiate'] = () => {
    if (open >= 16) return Promise.reject(new Error('Too many uploads in progress; finish or wait for one.'));
    open += 1;
    return { upload_id: 'u' };
  };
  answers['/api/files/upload_to_dir/work'] = () => { open -= 1; };
  openHome('work');
  await settle(100);
  // An empty file has no chunk, which keeps the stand-in's reading out of it.
  pick('file-upload-input', Array.from({ length: 40 }, (_, index) => new File([], `${index}.txt`)));
  await settle(1000);
  assert.equal(finished().length, 40);
});

void test('a folder goes to the home it was dropped on, whatever is opened while its folders are made', async () => {
  answers['/api/files/create_folder/work'] = async () => settle(60);
  const before = finished().length;
  openHome('work');
  await settle(100);
  const file = Object.defineProperty(new File([], 'a.txt'), 'webkitRelativePath', { value: 'reports/a.txt' });
  pick('folder-upload-input', [file]);
  openHome('play');
  await settle(300);
  assert.deepEqual(finished().slice(before), [['work', '/reports/', 'a.txt']]);
});

void test('a folder still being read when another home is opened goes to the one it was dropped on', async () => {
  const before = finished().length;
  openHome('work');
  await settle(100);
  const entry = { isFile: true, isDirectory: false, name: 'a.txt', file: (give: (file: File) => void) => { setTimeout(give, 60, new File([], 'a.txt')); } };
  const area: unknown = document.querySelector('.file-content-area');
  assert.ok(area instanceof Stand);
  area.send('drop', undefined, { dataTransfer: { items: [{ webkitGetAsEntry: () => entry }] } });
  openHome('play');
  await settle(300);
  assert.deepEqual(finished().slice(before), [['work', '/', 'a.txt']]);
});

void test('uploads started apart share the window until the last one ends', async () => {
  answers['/api/upload/initiate'] = async () => { await settle(60); return { upload_id: 'u' }; };
  openHome('work');
  await settle(100);
  pick('file-upload-input', [new File([], 'a.txt')]);
  await settle(40);
  pick('file-upload-input', [new File([], 'b.txt')]);
  assert.match(element('upload-progress-list').innerHTML, /a\.txt[^]*b\.txt/);
  await settle(45);
  assert.equal(element('close-upload-modal-btn').hidden, true, 'the second is still on its way');
  await settle(150);
  assert.equal(element('close-upload-modal-btn').hidden, false);
});

void test('the browser and the shell ask before a running upload is left, and not once it has ended, however it did', async () => {
  const told: unknown[] = [];
  const agrees: ((data: object) => void)[] = [];
  answers.hold = ({ held }: { held: unknown }) => {
    told.push(held);
    return held ? new Promise((resolve) => { agrees.push(resolve); }) : {};
  };
  answers['/api/upload/initiate'] = async () => { await settle(60); return { upload_id: 'u' }; };
  openHome('work');
  await settle(100);
  pick('file-upload-input', [new File([], 'a.txt'), new File([], 'b.txt')]);
  await settle(30);
  assert.deepEqual([told, asking.size], [[true], 1]);
  await settle(200);
  assert.deepEqual([told, asking.size], [[true, false], 0]);
  answers['/api/upload/initiate'] = () => Promise.reject(new Error('Too large.'));
  pick('file-upload-input', [new File([], 'c.txt')]);
  await settle(100);
  assert.deepEqual([told, asking.size], [[true, false, true, false], 0]);
  // Once the user agreed to leave, the browser does not ask again.
  answers['/api/upload/initiate'] = async () => { await settle(200); return { upload_id: 'u' }; };
  pick('file-upload-input', [new File([], 'd.txt')]);
  await settle(20);
  assert.equal(asking.size, 1);
  agrees.at(-1)?.({});
  await settle(30);
  assert.deepEqual([told.slice(4), asking.size], [[true, false], 0]);
  await settle(300);
  assert.equal(told.length, 6);
});

void test('an upload is canceled between its pieces, and what is waiting never begins', async () => {
  delete answers.hold;
  const before = finished().length;
  answers['/api/upload/initiate'] = async () => { await settle(60); return { upload_id: 'u' }; };
  openHome('work');
  await settle(100);
  const sent = (): number => calls.filter(({ url }) => url === '/api/upload/initiate').length;
  const begun = sent();
  pick('file-upload-input', Array.from({ length: 9 }, (_, index) => new File([], `${index}.txt`)));
  await settle(20);
  assert.deepEqual([element('cancel-upload-btn').hidden, element('close-upload-modal-btn').hidden], [false, true]);
  element('cancel-upload-btn').send('click');
  await settle(200);
  assert.deepEqual([sent() - begun, finished().length - before], [4, 0]);
  assert.deepEqual([element('cancel-upload-btn').hidden, element('close-upload-modal-btn').hidden], [true, false]);
  // Closed, and the next upload is not canceled with it.
  element('close-upload-modal-btn').send('click');
  assert.equal(element('upload-progress-modal').style.display, 'none');
  pick('file-upload-input', [new File([], 'next.txt')]);
  await settle(200);
  assert.equal(finished().length - before, 1);
});

/** Node reads files, but has no `FileReader`. */
class Reader {
  result = '';
  onload = (): void => {};
  readAsDataURL(blob: Blob): void {
    void blob.arrayBuffer().then((bytes) => { this.result = `data:;base64,${Buffer.from(bytes).toString('base64')}`; this.onload(); });
  }
}
Object.assign(globalThis, { FileReader: Reader });
/** How often an address of the stand-in server was asked for. */
const asked = (url: string): number => calls.filter((call) => call.url === url).length;
const statuses = (): string[] => calls.filter(({ url }) => url === '/api/upload/chunk' || url.startsWith('/api/files/upload_to_dir')).map(({ url }) => url.split('/')[3]);

/** The state shown of the one file in the upload window. */
function shownStatus(): string {
  const list = element('upload-progress-list');
  const [row] = /data-upload-id="[\w-]+"/.exec(list.innerHTML) ?? [];
  return list.querySelector(`[${row}]`).querySelector('.status').textContent;
}

void test('a chunk on a slow uplink and a large file being put together are waited for', async () => {
  answers['/api/upload/initiate'] = { upload_id: 'u' };
  openHome('work');
  await settle(100);
  const { setTimeout: later } = globalThis;
  // Minutes pass in moments: each of the two answers takes five.
  Object.assign(globalThis, { setTimeout: (run: () => void, ms: number) => later(run, ms >= 60_000 ? ms / 3000 : ms) });
  const slow = (): Promise<object> => new Promise((resolve) => { later(resolve, 100, {}); });
  answers['/api/upload/chunk'] = slow;
  answers['/api/files/upload_to_dir/work'] = slow;
  const before = statuses().length;
  try {
    pick('file-upload-input', [new File(['slow'], 'slow.txt')]);
    await settle(400);
  } finally {
    globalThis.setTimeout = later;
  }
  assert.deepEqual(statuses().slice(before), ['chunk', 'upload_to_dir']);
  assert.equal(shownStatus(), 'files.uploadStatus.completed');
});

void test('a proxy that finds no server for a moment does not end an upload, and a refusal does', async () => {
  const { setTimeout: later } = globalThis;
  Object.assign(globalThis, { setTimeout: (run: () => void, ms: number) => later(run, ms >= 1000 ? ms / 100 : ms) });
  const last = '/api/files/upload_to_dir/work';
  const sent = async (url: string, failures: string[]): Promise<[string, number]> => {
    Object.assign(answers, { '/api/upload/initiate': { upload_id: 'u' }, '/api/upload/chunk': {}, [last]: {} });
    const answer = answers[url];
    answers[url] = () => { const failure = failures.shift(); return failure ? Promise.reject(new Error(failure)) : answer; };
    const before = asked(url);
    pick('file-upload-input', [new File(['a'], 'a.txt')]);
    await settle(400);
    return [shownStatus(), asked(url) - before];
  };
  try {
    for (const url of ['/api/upload/initiate', '/api/upload/chunk', last]) {
      assert.deepEqual(await sent(url, ['HTTP error! status: 502 - Bad Gateway', 'HTTP error! status: 503 - ']), ['files.uploadStatus.completed', 3], url);
      assert.deepEqual(await sent(url, ['HTTP error! status: 413 - {"detail":"Too large."}']), ['files.uploadStatus.error', 1], url);
      assert.deepEqual(await sent(url, Array.from({ length: 9 }, () => 'HTTP error! status: 502 - ')), ['files.uploadStatus.error', 5], url);
    }
    // The server is still putting the file together, and would begin again.
    assert.deepEqual(await sent(last, ['HTTP error! status: 504 - ']), ['files.uploadStatus.error', 1]);
  } finally {
    globalThis.setTimeout = later;
  }
});

void test('a download read into memory goes on where a proxy found no server for a moment', async () => {
  const url = `/api/files/download/chunk/work?${new URLSearchParams({ path: '/work.txt', chunk_index: '0' }).toString()}`;
  let tries = 0;
  answers[url] = () => (++tries < 2 ? Promise.reject(new Error('HTTP error! status: 502 - ')) : { chunk_data_b64: btoa('work'), is_last_chunk: true });
  const saved: Stand[] = [];
  Object.assign(Stand.prototype, { click(this: Stand) { saved.push(this); } });
  openFolder('/work.txt', 'click', {}, false);
  await settle(1200);
  assert.deepEqual([asked(url), saved.length], [2, 1]);
});

void test('a chunk that is stuck on its way does not hold the canceling up', async () => {
  answers['/api/upload/chunk'] = () => new Promise(() => {});
  pick('file-upload-input', [new File(['stuck'], 'stuck.txt')]);
  await settle(60);
  element('cancel-upload-btn').send('click');
  await settle(30);
  assert.equal(element('close-upload-modal-btn').hidden, false);
  assert.equal(shownStatus(), 'files.uploadStatus.canceled');
});

void test('an upload that is canceled or fails gives its place up, and one being put together keeps it', async () => {
  const freed = (id: string): number => asked(`/api/upload/${id}`);
  let ids = 0;
  answers['/api/upload/initiate'] = async () => { await settle(40); return { upload_id: `gone-${++ids}` }; };
  answers['/api/upload/chunk'] = () => new Promise(() => {});
  // Canceled while it begins, and with a chunk on its way.
  for (const wait of [10, 80]) {
    pick('file-upload-input', [new File(['x'], 'x.txt')]);
    await settle(wait);
    element('cancel-upload-btn').send('click');
    await settle(80);
  }
  answers['/api/upload/chunk'] = () => Promise.reject(new Error('HTTP error! status: 413 - '));
  pick('file-upload-input', [new File(['x'], 'x.txt')]);
  await settle(100);
  answers['/api/upload/chunk'] = () => ({});
  const place = `/api/files/upload_to_dir/work`;
  const before = answers[place];
  answers[place] = () => Promise.reject(new Error('HTTP error! status: 504 - '));
  pick('file-upload-input', [new File(['x'], 'x.txt')]);
  await settle(100);
  if (before) answers[place] = before; else delete answers[place];
  assert.deepEqual([1, 2, 3, 4].map((id) => freed(`gone-${id}`)), [1, 1, 1, 0]);
});

/** Tick a file of the list. */
function select(path: string): void {
  const box = new Stand('input');
  Object.assign(box, { type: 'checkbox', checked: true });
  box.dataset.path = path;
  element('file-list-body').send('change', box);
}
const toast = (): string => String(Stand.appended.findLast((node) => node.className.startsWith('status-toast'))?.className);

void test('a deletion is told as done once the server has made it, and as failed where it could not', async () => {
  const at = listing('work', '/');
  folder('work', '/', ['old.txt']);
  openHome('work');
  await settle(100);
  let asked = 0;
  answers['/api/files/delete/work'] = { message: 'Deletion task started.', task_id: 'd1' };
  answers['/api/files/delete_status/d1'] = () => (++asked < 2 ? { status: 'processing', message: null } : { status: 'completed', message: '' });
  select('/old.txt');
  element('delete-selected-btn').focus();
  element('delete-selected-btn').send('click');
  await settle(20);
  confirmed();
  await settle(100);
  const listed = (): number => calls.filter(({ url }) => url === at).length;
  const early = listed();
  await settle(600);
  assert.equal(asked, 2);
  assert.equal(listed(), early + 1, 'the folder is listed again once the files are gone');
  assert.match(toast(), /success/);
  assert.ok(Stand.focused === element('select-all-check'), 'the button is gone, the focus is not');

  answers['/api/files/delete_status/d1'] = { status: 'error', message: 'Directory cannot be deleted because of perms' };
  select('/old.txt');
  element('delete-selected-btn').send('click');
  await settle(20);
  confirmed();
  await settle(100);
  assert.match(toast(), /error/);

  // A node that did not answer in time leaves the end unknown.
  answers['/api/files/delete_status/d1'] = async () => { await settle(10); throw new Error('HTTP error! status: 404 - {"detail":"Task not found."}'); };
  const toasts = (): number => Stand.appended.filter((node) => node.className.startsWith('status-toast')).length;
  const told = toasts();
  select('/old.txt');
  element('delete-selected-btn').send('click');
  await settle(20);
  confirmed();
  await settle(100);
  assert.equal(toasts(), told + 1, 'that it began, and not that it is done');
});

void test('a page whose files are all gone gives way to the last one', async () => {
  const items = (count: number): object[] => Array.from({ length: count }, (_, index) => ({ name: `many${index}.txt`, path: `/many${index}.txt` }));
  answers[listing('work', '/')] = { items: items(100), page: 1, per_page: 100, total: 101 };
  answers[listing('work', '/', 2)] = { items: items(1), page: 2, per_page: 100, total: 101 };
  openHome('play');
  openHome('work');
  await settle();
  const next = Object.assign(new Stand('button'), { dataset: { page: '2' } });
  next.near.set('button', next);
  element('pagination-controls').send('click', next);
  await settle();
  answers[listing('work', '/')] = { items: items(100), page: 1, per_page: 100, total: 100 };
  answers[listing('work', '/', 2)] = { items: [], page: 2, per_page: 100, total: 100 };
  element('pagination-controls').send('click', next);
  await settle();
  assert.match(element('file-list-body').innerHTML, /many99\.txt/);
});

void test('the keyboard stays in an open window, and is back where it was once Escape closed it', () => {
  const [opener, modal] = [element('new-folder-btn'), element('new-folder-modal')];
  const controls = [element('new-folder-name'), new Stand('button')];
  modal.inside.set('a[href], button, input, select, textarea, [tabindex]:not([tabindex="-1"])', controls);
  const page: unknown = document;
  const press = (more: object): void => { if (page instanceof Stand) page.send('keydown', opener, more); };
  opener.focus();
  opener.send('click');
  assert.equal(modal.style.display, 'block');
  assert.ok(Stand.focused === controls[0], 'the first control has the focus');
  press({ key: 'Tab', shiftKey: true });
  assert.ok(Stand.focused === controls[1], 'back from the first control to the last');
  press({ key: 'Tab', shiftKey: false });
  assert.ok(Stand.focused === controls[0], 'on from the last control to the first');
  press({ key: 'Escape' });
  assert.equal(modal.style.display, 'none');
  assert.ok(Stand.focused === opener, 'the focus is back where it was');
});

void test('a folder opens with the keyboard, and its name and box are named for a screen reader', async () => {
  answers[listing('work', '/keys/')] = { items: [{ name: 'a "b".txt', path: '/keys/a "b".txt' }], page: 1, per_page: 100, total: 1 };
  openHome('work');
  await settle();
  openFolder('/keys/', 'keydown', { key: 'Enter' });
  await settle();
  const list = element('file-list-body').innerHTML;
  assert.match(list, /type="checkbox"[^>]* aria-label="a &quot;b&quot;\.txt"/);
  assert.match(list, /class="file-item-name" role="button" tabindex="0"/);
});

void test('what the page tells in passing is told to a screen reader too', () => {
  const at = Stand.appended.findIndex((node) => node.attributes.get('aria-live') === 'polite');
  const said = Stand.appended.findIndex((node) => node.className.startsWith('status-toast'));
  assert.ok(at >= 0 && at < said, 'the live region is there before the first words');
  assert.ok(Stand.appended[said].parentElement === Stand.appended[at], 'the toast is in the live region');
  const css = fs.readFileSync(new URL('../src/ui/css/options.css', import.meta.url), 'utf8');
  assert.match(css, new RegExp(`body > \\.${Stand.appended[at].className} \\{ position: static; z-index: auto; \\}`), 'and over an open window');
});

void test('a folder takes every name the server does', () => {
  const markup = fs.readFileSync(new URL('../src/ui/files.html', import.meta.url), 'utf8');
  const pattern = /id="new-folder-name"[^>]*pattern="([^"]+)"/.exec(markup)?.[1] ?? '';
  // As a browser reads the attribute.
  const taken = new RegExp(`^(?:${pattern})$`, 'v');
  for (const name of ['보고서', 'My documents', 'Übung (2)', '100% & more', '.config']) assert.ok(taken.test(name), name);
  for (const name of ['a/b', 'a\\b', '']) assert.ok(!taken.test(name), name);
});

void test('a share whose address could not be copied shows it', async () => {
  Object.defineProperty(globalThis, 'navigator', { value: { clipboard: { writeText: () => Promise.reject(new Error('NotAllowedError')) } }, configurable: true });
  const copy = new Stand('button');
  copy.dataset.url = 'https://seal.example.org/share/1';
  copy.near = new Map([['tr', new Stand('tr')], ['.copy-url-btn', copy]]);
  element('shares-list-body').send('click', copy);
  await settle(20);
  assert.equal(element('dialog-modal-value').value, 'https://seal.example.org/share/1');
});
