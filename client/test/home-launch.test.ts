/**
 * The dashboard's launches, from the click on a tile to the server: the
 * page's own code on a stand-in page.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { fields } from '../src/lib/narrow.ts';
import { settle, Stand, standPage } from './stand-page.ts';

void test('a double click on a tile launches its application once', async () => {
  const { error, warn } = console;
  // The stand-in host serves no language file, so the page says its keys.
  Object.assign(console, { error() {}, warn() {} });
  try {
    const { element, calls } = standPage('home.html', {
      '/api/admin/status': { settings: { persistent_storage: true }, session_isolation: false },
      '/api/applications': [{ id: 'gimp', name: 'GIMP', home_directories: true }],
      '/api/homedirs': { home_dirs: ['auto-gimp'] },
      '/api/sessions': [],
      '/api/launch/simple': { session_id: '1', session_url: '/1/' },
    });
    const board = element('board');
    const tile = new Stand();
    tile.dataset.app = 'gimp';
    const play = new Stand('button');
    play.near = new Map([['.app-tile[data-app]', tile], ['.app-tile', tile], ['.quick', play]]);
    board.inside.set('.tile-grid .app-tile[data-app]', [tile]);
    const launches = (): unknown[] => calls.filter(({ url }) => url === '/api/launch/simple').map(({ body }) => body);

    await import('../src/ui/home.ts');
    await settle();
    board.send('click', play);
    await settle(2);
    board.send('click', play);
    await settle();
    assert.equal(launches().length, 1);
    assert.equal(fields(launches()[0]).home_name, 'auto-gimp');
    board.send('click', play);
    await settle();
    assert.equal(launches().length, 2, 'the tile is free again once its launch has ended');
  } finally {
    Object.assign(console, { error, warn });
  }
});
