/**
 * Saving a recipe from the Bakery's editor, on a stand-in page.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { settle, standPage } from './stand-page.ts';

void test('a double click on Save and bake keeps one new recipe', async () => {
  const recipe = { id: 'r1', name: 'Tools', base_app_id: 'gimp', version: 1, mode: 'guided', family: '', steps: [], dockerfile: '', files: [], versions: [{ version: 1, saved_at: 1 }] };
  const { element, calls } = standPage('options.html', {
    '/api/admin/bakery': { available: true, recipes: [], apps: [], families: {}, others: [] },
    '/api/admin/bakery/recipes': recipe,
    '/api/admin/bakery/base/gimp': { image: 'gimp' },
    '/api/admin/bakery/preview/gimp': { dockerfile: '', blocks: [], problems: [] },
  });
  const { openBakery } = await import('../src/ui/bakery.ts');
  await openBakery({ t: (key) => key, apps: () => [{ id: 'gimp', name: 'GIMP' }], refreshApps: () => Promise.resolve() });
  element('bk-new').send('click');
  await settle();
  element('bk-name').value = 'Tools';
  element('bk-name').send('input');
  element('bk-base-app').value = 'gimp';
  element('bk-base-app').send('change');
  await settle();
  element('bk-bake').send('click');
  await settle(2);
  element('bk-bake').send('click');
  element('bk-save').send('click');
  await settle();
  const made = calls.filter(({ method, url }) => method === 'POST' && url === '/api/admin/bakery/recipes');
  assert.equal(made.length, 1);
  assert.equal(element('bk-bake').disabled, false, 'the editor can save again');
});
