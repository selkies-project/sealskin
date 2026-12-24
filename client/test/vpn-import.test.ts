/**
 * The form that adds a VPN profile, on a stand-in page.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { settle, standPage } from './stand-page.ts';

void test('what was typed for a mesh does not hold up a profile of another type', async () => {
  const { error, warn } = console;
  // The stand-in host serves no language file, so the page says its keys.
  Object.assign(console, { error() {}, warn() {} });
  try {
    const { element } = standPage('options.html', {
      '/api/admin/status': { username: 'ada', is_admin: true, settings: {} },
      '/api/ui/template_schema': { sections: [], settings: [] },
    });
    await import('../src/ui/options.ts');
    await settle();
    const kind = element('vpn-import-kind');
    const plane = element('vpn-import-control-url');
    kind.value = 'tailscale';
    kind.send('change');
    assert.equal(plane.disabled, false);
    // An address without its scheme fails the form's check, shown or hidden, unless the field is disabled.
    plane.value = 'headscale.lan';
    kind.value = 'wireguard';
    kind.send('change');
    assert.equal(plane.disabled, true);
  } finally {
    Object.assign(console, { error, warn });
  }
});
