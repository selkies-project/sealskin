/**
 * The file manager: the page's own code on a stand-in page.
 * @module
 */
import assert from 'node:assert/strict';
import { before, test } from 'node:test';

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
