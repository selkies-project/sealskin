/**
 * What **Test** says of an OpenID Connect provider, on a stand-in page.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { settle, Stand, standPage } from './stand-page.ts';

void test('the refresh token scope is advised only after a sign-in that came back without a refresh token', async () => {
  const { error, warn } = console;
  // The stand-in host serves no language file, so the page says its keys.
  Object.assign(console, { error() {}, warn() {} });
  try {
    const answer = { ok: true, offline_access: 'offered', short_sign_in: false };
    const { element } = standPage('options.html', {
      '/api/admin/status': { username: 'ada', is_admin: true, settings: {} },
      '/api/ui/template_schema': { sections: [], settings: [] },
      '/api/admin/cluster': { nodes: [], pools: {}, settings: {}, written_settings: [] },
      '/api/admin/cluster/signin/test': answer,
    });
    Object.assign(location, { search: '?section=SignIn' });
    await import('../src/ui/options.ts');
    await settle();
    const button = new Stand('button');
    button.dataset.test = 'oidc';
    button.near.set('button[data-test]', button);
    const said = async (): Promise<string[]> => {
      element('signin-cards').send('click', button);
      await settle();
      return element('signin-result-oidc').children.map((line) => line.textContent);
    };
    const advice = 'options.signin.refreshHint';
    const before = await said();
    assert.ok(before.length > 0 && !before.includes(advice));
    answer.short_sign_in = true;
    assert.ok((await said()).includes(advice));
  } finally {
    Object.assign(console, { error, warn });
  }
});
