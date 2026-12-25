/**
 * The buttons of the options page that make something, clicked twice while the server takes its time.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { openOptions, openSection } from './options-page.ts';
import { held, settle } from './page-dom.ts';

const base = { id: 'web', name: 'Web', users: ['all'], groups: ['all'], source: 'rig', source_app_id: 'web', provider_config: { image: 'web:1' } };
const page = await openOptions({
  '/api/admin/apps/installed': [base],
  '/api/admin/proot/catalogs': [],
  '/api/admin/proot/remote?remote=owner%2Fapps&refresh=false': [],
  '/api/admin/browser-policies': { policies: [], paths: {} },
  '/api/admin/browser-policies/catalog/chromium?lang=en': { policies: [], groups: [] },
  '/api/admin/browser-policies/catalog/firefox?lang=en': { policies: [], groups: [] },
  '/api/admin/collaboration-profiles': { profiles: [] },
  '/api/admin/lab': { session: null },
});

/** Click a button twice, the second time before the answer, and count what was asked of the server. */
async function twice(button: string, address: string): Promise<number> {
  const late = held();
  page.answers[`POST ${address}`] = late.answer;
  const asked = page.calls.length;
  page.get(button).click();
  await settle();
  page.get(button).click();
  await settle();
  late.fail('refused');
  await settle();
  assert.equal(page.get(button).disabled, false, `${button} can be used again after a refusal`);
  return page.calls.slice(asked).filter(({ method, url }) => method === 'POST' && url === address).length;
}

void test('an application is installed once', async () => {
  await openSection(page, 'AppStore');
  page.get('#add-manual-app-btn').click();
  page.get('#install-app-name').type_('My own');
  assert.equal(await twice('#app-install-form button[type="submit"]', '/api/admin/apps/installed'), 1);
  assert.equal(page.get('#install-app-name').value, 'My own', 'what was typed is still there');
});

void test('an administrator is made once', async () => {
  await openSection(page, 'Admins');
  page.get('#newAdminUsername').type_('grace');
  assert.equal(await twice('#add-admin-form button[type="submit"]', '/api/admin/admins'), 1);
});

void test('a catalog is made once', async () => {
  await openSection(page, 'ProotApps');
  page.get('#proot-new-catalog-btn').click();
  await settle();
  page.get('#proot-catalog-name').type_('Editors');
  assert.equal(await twice('#proot-save-btn', '/api/admin/proot/catalogs'), 1);
});

void test('a browser policy is made once', async () => {
  await openSection(page, 'BrowserPolicies');
  page.get('#bp-new').click();
  await settle();
  page.get('#bp-name').type_('School');
  assert.equal(await twice('#bp-save', '/api/admin/browser-policies'), 1);
});

void test('a collaboration profile is made once', async () => {
  await openSection(page, 'CollaborationProfiles');
  page.get('#cp-new').click();
  page.get('#cp-name').type_('Quiet');
  assert.equal(await twice('#cp-save', '/api/admin/collaboration-profiles'), 1);
});

void test('a meta-app is made once', async () => {
  await openSection(page, 'WebLaboratory');
  page.get('#wlab-base-app-select').type_('web');
  page.get('#wlab-app-name').type_('Web for class');
  assert.equal(await twice('#wlab-update-btn', '/api/admin/apps/meta'), 1);
  assert.equal(page.get('#wlab-app-name').value, 'Web for class');
});
