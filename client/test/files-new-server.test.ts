/**
 * The file manager of an account that has no home directory yet: the page's own
 * code on a stand-in page.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { settle, standPage } from './stand-page.ts';

// The page has no language file here, so it says its keys.
Object.assign(console, { error() {}, warn() {} });

void test('the file manager of an account without a home opens on the shared files', async () => {
  const { element, calls } = standPage('files.html', {
    hello: { shell: 'web', locale: 'en', capabilities: {}, config: { serverIp: 'seal.example.org', sessionPort: 443, username: 'newcomer', userSettings: {} } },
    '/api/homedirs': { home_dirs: [] },
  });
  await import('../src/ui/files.ts');
  await settle(100);
  assert.ok(calls.some(({ url }) => url.startsWith('/api/files/list/_sealskin_shared_files')), calls.map(({ url }) => url).join(' '));
  assert.doesNotMatch(element('file-list-body').innerHTML, /noHomeDirs/);
});
