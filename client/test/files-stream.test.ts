/**
 * A download the shell streams to disk, as the file manager tells of it.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { settle, Stand, standPage } from './stand-page.ts';

// The page has no language file here, so it says its keys.
Object.assign(console, { error() {}, warn() {} });
const asked: unknown[] = [];
const { element } = standPage('files.html', {
  hello: { shell: 'web', locale: 'en', capabilities: { streamDownload: true }, config: { serverIp: 'seal.example.org', sessionPort: 443, username: 'ada', userSettings: {} } },
  '/api/homedirs': { home_dirs: ['work'] },
  downloadFile: (payload: unknown) => { asked.push(payload); return {}; },
});
await import('../src/ui/files.ts');
await settle();

void test('a download that streams is told of before its first bytes', async () => {
  const [row, name, link] = [new Stand('tr'), new Stand(), new Stand('button')];
  Object.assign(link.dataset, { view: 'files', homedir: 'work' });
  link.near.set('.nav-link', link);
  element('homedir-sidebar').send('click', link);
  Object.assign(row.dataset, { path: '/a.txt', isDir: 'false' });
  name.near = new Map([['tr', row], ['.file-item-name', name]]);
  element('file-list-body').send('click', name);
  await settle();
  assert.deepEqual(asked, [{ home: 'work', path: '/a.txt', filename: 'a.txt' }]);
  const toast = Stand.appended.findLast((node) => node.className.startsWith('status-toast'));
  assert.equal(toast?.className, 'status-toast success');
});
