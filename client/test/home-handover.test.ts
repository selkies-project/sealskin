/**
 * What is being opened on the dashboard goes along to a running session the
 * user picks instead of a second one: the page's own code on a stand-in page.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { confirmed, settle, Stand, standPage } from './stand-page.ts';

void test('a link goes to the running session chosen over a new one', async () => {
  // The stand-in host serves no language file, so the page says its keys.
  Object.assign(console, { error() {}, warn() {} });
  const answers: Record<string, unknown> = {
    '/api/admin/status': { settings: { persistent_storage: true }, session_isolation: false },
    '/api/applications': [{ id: 'firefox', name: 'Firefox', home_directories: true, url_support: true }, { id: 'gimp', name: 'GIMP', home_directories: true }],
    '/api/homedirs': { home_dirs: ['auto-firefox'] },
    '/api/sessions': [{ session_id: 's1', app_id: 'firefox', app_name: 'Firefox', home: 'auto-firefox', created_at: 1 }],
    '/api/sessions/s1/open_url': () => Promise.reject(new Error('Nothing in the session took the address.')),
  };
  const { element, calls } = standPage('home.html', answers);
  const tile = new Stand();
  tile.dataset.app = 'firefox';
  const play = new Stand('button');
  play.near = new Map([['.app-tile[data-app]', tile], ['.app-tile', tile], ['.quick', play]]);
  await import('../src/ui/home.ts');
  await settle();
  const search = element('hero-input');
  const openIt = async (): Promise<void> => {
    search.value = 'https://example.org/a?b=1';
    search.send('input');
    element('board').send('click', play);
    await settle();
    confirmed();
    await settle();
  };

  await openIt();
  const handed = (): unknown[] => calls.filter(({ url }) => url === '/api/sessions/s1/open_url').map(({ body }) => body);
  assert.deepEqual(handed(), [{ url: 'https://example.org/a?b=1' }]);
  assert.equal(element('context-bar').hidden, false, 'a link the session did not take is still there');

  // Another application on the same home, one that opens no addresses: the server says so.
  answers['/api/sessions'] = [{ session_id: 's1', app_id: 'gimp', app_name: 'GIMP', home: 'auto-firefox', created_at: 1 }];
  await openIt();
  assert.equal(handed().length, 2);
  assert.equal(element('context-bar').hidden, false);

  answers['/api/sessions/s1/open_url'] = {};
  await openIt();
  assert.equal(handed().length, 3);
  assert.equal(element('context-bar').hidden, true);
  assert.deepEqual(calls.filter(({ url }) => url.startsWith('/api/launch/')), []);
});
