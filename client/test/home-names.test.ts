/**
 * The home directories the dashboard launches applications of other alphabets
 * with, for a user who has the one they shared and whose list of homes could
 * not be read at first.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { fields } from '../src/lib/narrow.ts';
import { settle, Stand, standPage } from './stand-page.ts';

void test('a home the user has is not taken for a missing one when the list was refused', async () => {
  const { error, warn } = console;
  // The stand-in host serves no language file, so the page says its keys.
  Object.assign(console, { error() {}, warn() {} });
  try {
    let down = true;
    const { element, calls } = standPage('home.html', {
      '/api/admin/status': { settings: { persistent_storage: true }, session_isolation: false },
      '/api/applications': [{ id: 'paint', name: '그림판', home_directories: true }],
      '/api/homedirs': () => (down ? Promise.reject(new Error('busy')) : { home_dirs: ['auto-'] }),
      '/api/sessions': [],
      '/api/launch/simple': { session_id: '1', session_url: '/1/' },
    });
    const board = element('board');
    const tile = new Stand();
    tile.dataset.app = 'paint';
    const play = new Stand('button');
    play.near = new Map([['.app-tile[data-app]', tile], ['.app-tile', tile], ['.quick', play]]);
    board.inside.set('.tile-grid .app-tile[data-app]', [tile]);
    const sent = (address: string, how = 'POST'): unknown[] => calls.filter(({ url, method }) => url === address && method === how).map(({ body }) => body);

    await import('../src/ui/home.ts');
    await settle();
    board.send('click', play);
    await settle();
    assert.equal(sent('/api/launch/simple').length, 0, 'nothing starts while the homes are not known');
    down = false;
    board.send('click', play);
    await settle();
    assert.equal(fields(sent('/api/launch/simple')[0]).home_name, 'auto-');
    assert.deepEqual(sent('/api/homedirs'), [], 'no home is made');
  } finally {
    Object.assign(console, { error, warn });
  }
});
