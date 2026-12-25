/**
 * Installing an application, choosing a catalog's, and opening a recipe's step with the keyboard alone.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { openOptions, openSection } from './options-page.ts';
import { settle, type Element_ } from './page-dom.ts';

const store = { name: 'one', url: 'https://one.example.org/apps.yml' };
const page = await openOptions({
  '/api/admin/apps/stores': [store],
  '/api/admin/apps/installed': [{ id: 'web', name: 'Web', provider_config: {} }],
  [`/api/admin/apps/available?url=${encodeURIComponent(store.url)}&store_name=one`]: [{ id: 'gimp', name: 'GIMP', provider_config: {} }],
  '/api/admin/proot/catalogs': [],
  '/api/admin/proot/remote?remote=owner%2Fapps&refresh=false': [{ name: 'vim', full_name: 'Vim' }],
  '/api/admin/bakery': { available: true, recipes: [], apps: [], families: {}, others: [] },
});
/** Press a key on an element a keyboard can reach. */
const press = async (element: Element_, key: string): Promise<void> => {
  assert.equal(element.getAttribute('tabindex'), '0');
  element.focus();
  page.press(key);
  await settle();
};

void test('Enter on a store’s application opens its installation', async () => {
  await openSection(page, 'AppStore');
  await press(page.get('.app-card'), 'Enter');
  assert.equal(page.get('#app-install-modal').style.display, 'block');
  assert.equal(page.get('#install-app-name').value, 'GIMP');
  page.press('Escape');
});

void test('a space on an application puts it into a catalog', async () => {
  await openSection(page, 'ProotApps');
  page.get('#proot-new-catalog-btn').click();
  await settle();
  await press(page.get('#proot-remote-grid [data-name="vim"]'), ' ');
  assert.equal(page.get('#proot-remote-grid [data-name="vim"]').getAttribute('aria-pressed'), 'true');
  assert.equal(page.find('#proot-selected .chip').length, 1);
});

void test('a step of a recipe is opened and closed', async () => {
  await openSection(page, 'Bakery');
  page.get('#bk-new').click();
  await settle();
  page.get('#bk-add [data-kind="packages"]').click();
  const title = (): Element_ => page.get('#bk-steps .bk-step-title');
  assert.equal(title().getAttribute('aria-expanded'), 'true');
  await press(title(), 'Enter');
  assert.equal(title().getAttribute('aria-expanded'), 'false');
  await press(title(), 'Enter');
  assert.equal(title().getAttribute('aria-expanded'), 'true');
});
