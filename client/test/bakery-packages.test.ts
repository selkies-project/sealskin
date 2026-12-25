/**
 * Names typed into the lists of a recipe's steps, on the options page's markup.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { fields, listOf } from '../src/lib/narrow.ts';
import { openPage, settle } from './page-dom.ts';

const step = { id: 's1', kind: 'packages', packages: ['git'] };
const recipe = { id: 'r1', name: 'Tools', base_app_id: 'gimp', base_name: 'GIMP', version: 1, mode: 'guided', steps: [step], versions: [{ version: 1 }] };
const page = openPage('options.html', {
  '/api/admin/bakery': { available: true, recipes: [recipe], apps: [], families: {}, others: [] },
  '/api/admin/bakery/base/gimp': { image: 'gimp:1' },
  '/api/admin/bakery/preview/gimp': { dockerfile: '', blocks: [], problems: [] },
  'PUT /api/admin/bakery/recipes/r1': { ...recipe, version: 2 },
});
page.get('#Bakery').classList.add('active');
const { openBakery } = await import('../src/ui/bakery.ts');
await openBakery({ t: (key) => key, apps: () => [{ id: 'gimp', name: 'GIMP', provider_config: { image: 'gimp:1' } }], refreshApps: () => Promise.resolve() });
page.get('#bk-table [data-act="edit"]').click();
await settle();
const saved = (): unknown[] => page.calls.filter(({ method }) => method === 'PUT').flatMap(({ body }) => listOf(fields(body).steps).map((sent) => fields(sent).packages));

void test('a package typed and not confirmed is in the recipe saved', async () => {
  page.get('#bk-steps [data-toggle]').click();
  page.get('#bk-steps [data-chip-input]').value = 'htop, vim';
  page.get('#bk-save').click();
  await settle();
  assert.deepEqual(saved(), [['git', 'htop', 'vim']]);
  assert.equal(page.get('#bk-steps [data-chip-input]').value, '', 'it stands among the others now');
});

void test('it survives what draws the steps anew, a name found by it standing in for it', () => {
  const list = (): string[] => page.find('#bk-steps [data-drop-chip]').map((chip) => chip.dataset.value);
  page.get('#bk-steps [data-chip-input]').value = 'curl';
  page.get('#bk-steps [data-enable]').click();
  assert.deepEqual(list(), ['git', 'htop', 'vim', 'curl']);
  page.get('#bk-steps [data-chip-input]').value = 'emac';
  page.get('#bk-steps [data-results]').innerHTML = '<button type="button" data-add-chip="emacs">emacs</button>';
  page.get('#bk-steps [data-add-chip]').click();
  assert.deepEqual(list(), ['git', 'htop', 'vim', 'curl', 'emacs']);
});
