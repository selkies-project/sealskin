/**
 * The keyboard's place in lists that are drawn anew.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { openOptions, openSection } from './options-page.ts';
import { settle } from './page-dom.ts';

const user = (index: number): object => ({ username: `user${index}`, settings: {} });
const endpoint = (id: string): object => ({ id, label: id, host: `${id}.example.org`, port: 51820, public_key: 'k' });
const page = await openOptions({
  '/api/admin/data': { admins: [], users: [1, 2, 3, 4, 5, 6, 7].map(user), groups: [] },
  '/api/admin/vpn': [{ id: 'v', name: 'Office', kind: 'wireguard', users: ['all'], groups: ['all'], published: [], endpoints: [endpoint('a'), endpoint('b')] }],
  '/api/admin/apps/installed': [{ id: 'web', name: 'Web', provider_config: {} }],
  '/api/admin/bakery': { available: true, recipes: [], apps: [], families: {}, others: [] },
  '/api/admin/browser-policies': { policies: [], paths: {} },
  '/api/admin/browser-policies/catalog/chromium?lang=en': { policies: [{ name: 'Homepage', title: 'Homepage', description: '', common: 1, schema: { type: 'string' } }], groups: [] },
  '/api/admin/browser-policies/catalog/firefox?lang=en': { policies: [], groups: [] },
});
const click = (selector: string): void => {
  const element = page.get(selector);
  element.focus();
  element.click();
};
// Elements are compared as such: a report of two unlike ones would hold the whole page.
const focusedIs = (selector: string): void => assert.ok(page.focused() === page.get(selector), `the focus is on ${selector}`);

void test('an endpoint ticked keeps the focus on its box', async () => {
  await openSection(page, 'Vpn');
  page.get('#vpnProfiles-table [data-action="edit"]').click();
  await settle();
  click('[data-endpoint="b"]');
  focusedIs('[data-endpoint="b"]');
});

void test('turning a table’s pages keeps the focus on its buttons', async () => {
  await openSection(page, 'Users');
  click('#users-pagination [data-page="next"]');
  // The last page: there is no next, and the way back takes the focus.
  focusedIs('#users-pagination [data-page="prev"]');
});

void test('a step moved, and a step switched off, keep the focus on their buttons', async () => {
  await openSection(page, 'Bakery');
  page.get('#bk-new').click();
  await settle();
  for (const kind of ['packages', 'env', 'files']) page.get(`#bk-add [data-kind="${kind}"]`).click();
  const last = page.find('#bk-steps .bk-step').at(-1);
  const id = String(last?.dataset.id);
  click(`#bk-steps [data-id="${id}"] [data-move="-1"]`);
  focusedIs(`#bk-steps [data-id="${id}"] [data-move="-1"]`);
  click(`#bk-steps [data-id="${id}"] [data-enable]`);
  focusedIs(`#bk-steps [data-id="${id}"] [data-enable]`);
});

void test('a policy ticked keeps the focus on its box', async () => {
  await openSection(page, 'BrowserPolicies');
  page.get('#bp-new').click();
  await settle();
  click('#bp-body input[type="checkbox"]');
  focusedIs('#bp-body .bp-row input[type="checkbox"]');
});
