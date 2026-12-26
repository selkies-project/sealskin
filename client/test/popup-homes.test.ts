/**
 * The launcher every extension shows is the server's page, a 0.5.3
 * extension's too, so both ways in name an application's home alike.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { autoHomeName } from '../src/lib/homes.ts';
import { fields } from '../src/lib/narrow.ts';
import { settle, standPage } from './stand-page.ts';

void test('the launcher gives a new user\'s application the home the dashboard gives it', async () => {
  const { error, warn } = console;
  // The stand-in host serves no language file, so the page says its keys.
  Object.assign(console, { error() {}, warn() {} });
  try {
    const own = autoHomeName('그림판', []);
    const { element, calls } = standPage('popup.html', {
      '/api/admin/status': { settings: { persistent_storage: true }, session_isolation: false },
      '/api/applications': [{ id: 'paint', name: '그림판', home_directories: true }],
      '/api/homedirs': { home_dirs: ['work'] },
      '/api/sessions': [],
      '/api/launch/simple': { session_id: '1', session_url: '/1/' },
    });
    await import('../src/ui/popup.ts');
    await settle();
    element('homeDirectory').value = 'auto';
    element('launch-btn').send('click');
    await settle();
    const posted = calls.filter(({ method, url }) => method === 'POST' && ['/api/homedirs', '/api/launch/simple'].includes(url)).map(({ body }) => fields(body).home_name);
    assert.deepEqual(posted, [own, own]);
  } finally {
    Object.assign(console, { error, warn });
  }
});
