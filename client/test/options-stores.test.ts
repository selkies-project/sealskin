/**
 * Choosing among app stores that answer at different speeds.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { openOptions, openSection } from './options-page.ts';
import { held, settle } from './page-dom.ts';

const available = (name: string): string => `/api/admin/apps/available?url=${encodeURIComponent(`https://${name}.example.org/apps.yml`)}&store_name=${name}`;
const app = (id: string): object => ({ id, name: id, logo: '', provider: 'docker', provider_config: { image: `${id}:1`, port: 3000, type: 'app', extensions: [] } });

void test('the store chosen last is the one shown, and the source of what is installed from it', async () => {
  const slow = held();
  const page = await openOptions({
    '/api/admin/apps/stores': ['one', 'slow', 'fast'].map((name) => ({ name, url: `https://${name}.example.org/apps.yml` })),
    [available('one')]: [app('first')],
    [available('slow')]: slow.answer,
    [available('fast')]: [app('quick')],
  });
  await openSection(page, 'AppStore');
  const stores = page.get('#app-store-select');
  stores.type_('https://slow.example.org/apps.yml');
  await settle(5);
  // The first store's apps are still in view, and are still that store's.
  page.get('.app-card').click();
  assert.equal(page.get('#install-source-name').value, 'one');
  stores.type_('https://fast.example.org/apps.yml');
  await settle();
  slow.give([app('late')]);
  await settle();
  assert.deepEqual(page.find('.app-card').map((card) => card.dataset.appid), ['quick']);
  page.get('.app-card').click();
  assert.equal(page.get('#install-source-name').value, 'fast');
});
