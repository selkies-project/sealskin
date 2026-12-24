/**
 * A launch from the extension's popup and the app, on a stand-in page.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { settle, standPage } from './stand-page.ts';

void test('a launch goes on where its options cannot be remembered', async () => {
  const { error, warn } = console;
  // The stand-in host serves no language file, so the page says its keys.
  Object.assign(console, { error() {}, warn() {} });
  try {
    const { element, calls } = standPage('popup.html', {
      '/api/admin/status': { settings: {}, session_isolation: false },
      '/api/applications': [{ id: 'gimp', name: 'GIMP' }],
      '/api/sessions': [],
      '/api/launch/simple': { session_id: '1', session_url: '/1/' },
    }, ['storageSet']);
    await import('../src/ui/popup.ts');
    await settle();
    element('launch-btn').send('click');
    await settle();
    assert.equal(calls.filter(({ url }) => url === '/api/launch/simple').length, 1);
  } finally {
    Object.assign(console, { error, warn });
  }
});
