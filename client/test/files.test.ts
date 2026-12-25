/**
 * The file manager: the page's own code on a stand-in page.
 * @module
 */
import assert from 'node:assert/strict';
import { before, test } from 'node:test';

import { fields } from '../src/lib/narrow.ts';
import { settle, Stand, standPage } from './stand-page.ts';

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
function openFolder(path: string): void {
  const row = new Stand('tr');
  Object.assign(row.dataset, { path, isDir: 'true' });
  const name = new Stand();
  name.near = new Map([['tr', row], ['.file-item-name', name]]);
  element('file-list-body').send('click', name);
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
