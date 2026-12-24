/**
 * A launch from the dashboard that cannot start, on a stand-in page: what was
 * typed and the tile are back as they were.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { settle, Stand, standPage } from './stand-page.ts';

void test('a launch whose session could not be opened is taken back', async () => {
  const { error, warn } = console;
  // The stand-in host serves no language file, so the page says its keys.
  Object.assign(console, { error() {}, warn() {} });
  try {
    const { element, calls } = standPage('home.html', {
      '/api/admin/status': { settings: { persistent_storage: true }, session_isolation: true },
      '/api/applications': [{ id: 'firefox', name: 'Firefox', home_directories: true, url_support: true }],
      '/api/homedirs': { home_dirs: ['auto-firefox'] },
      '/api/sessions': [],
    }, ['checkSessionOrigin', 'reserveTab']);
    const board = element('board');
    const tile = new Stand();
    tile.dataset.app = 'firefox';
    const play = new Stand('button');
    play.near = new Map([['.app-tile[data-app]', tile], ['.app-tile', tile], ['.quick', play]]);
    board.inside.set('.tile-grid .app-tile[data-app]', [tile]);

    await import('../src/ui/home.ts');
    await settle();
    const search = element('hero-input');
    search.value = 'https://example.org/';
    search.send('input');
    assert.equal(element('context-bar').hidden, false);
    board.send('click', play);
    await settle(2);
    assert.equal(tile.classes.has('busy'), true);
    assert.equal(element('context-bar').hidden, true, 'another launch would open it too');
    await settle();
    assert.equal(tile.classes.has('busy'), false);
    assert.equal(element('context-bar').hidden, false);
    assert.equal(search.value, 'https://example.org/');
    assert.deepEqual(calls.filter(({ url }) => url.startsWith('/api/launch/')), []);
  } finally {
    Object.assign(console, { error, warn });
  }
});
