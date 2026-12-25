/**
 * The browser policy editor's JSON boxes.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { openOptions, openSection } from './options-page.ts';
import { settle } from './page-dom.ts';

const list = '/api/admin/browser-policies';
const page = await openOptions({
  [list]: { policies: [], paths: {} },
  [`POST ${list}`]: { id: 'p' },
  [`${list}/catalog/chromium?lang=en`]: { policies: [{ name: 'Bookmarks', title: 'Bookmarks', description: '', common: 1, schema: {}, example: [{ name: 'Wiki' }] }], groups: [] },
  [`${list}/catalog/firefox?lang=en`]: { policies: [], groups: [] },
});
const saves = (): number => page.calls.filter(({ method, url }) => method === 'POST' && url === list).length;

/** Tick the policy and break its JSON, which holds a save back. */
async function broken(): Promise<void> {
  await openSection(page, 'BrowserPolicies');
  page.get('#bp-new').click();
  await settle();
  page.get('#bp-name').type_('School');
  page.get('#bp-body input[type="checkbox"]').click();
  page.get('#bp-body textarea').type_('[{');
  page.get('#bp-save').click();
  await settle();
}

void test('a policy taken out does not hold the save back by its text', async () => {
  await broken();
  assert.equal(saves(), 0, 'text that does not parse is not saved');
  page.get('#bp-body input[type="checkbox"]').click();
  page.get('#bp-save').click();
  await settle();
  assert.equal(saves(), 1);
});

void test('nor does one whose text the example replaced', async () => {
  await broken();
  page.get('#bp-body .bp-extras button').click();
  page.get('#bp-save').click();
  await settle();
  assert.equal(saves(), 2);
});
