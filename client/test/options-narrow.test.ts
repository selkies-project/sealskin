/**
 * The options page on a phone, as far as its markup decides it.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { openOptions, openSection } from './options-page.ts';

const page = await openOptions({ '/api/admin/apps/installed': [{ id: 'web', name: 'Web', provider_config: {} }] });

void test('a section the page opens by itself is shown in the strip of sections', async () => {
  await openSection(page, 'AppStore');
  const link = page.get('.nav-link[data-tabname="InstalledApps"]');
  assert.equal(link.brought, 0);
  page.get('#add-manual-app-btn').click();
  page.get('#app-install-form button[type="submit"]').click();
  await openSection(page, 'InstalledApps');
  assert.ok(link.brought > 0);
});

void test('the address of a store may take a line of its own', () => {
  for (const id of ['app-store-url', 'new-app-store-url']) assert.ok(page.get(`.store-row #${id}`));
});
