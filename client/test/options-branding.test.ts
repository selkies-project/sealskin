/**
 * Saving the branding with something in the form that it does not take.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { fields, recordsOf } from '../src/lib/narrow.ts';
import { openOptions, openSection } from './options-page.ts';
import { settle } from './page-dom.ts';

const brand = { name: 'SealSkin', accent: '#8b7cf6', links: [], apps: [], hosts: [], groups: [], logo_link: '', wallpaper_fit: 'cover', wallpaper_blur: 0, wallpaper_dim: 0 };
const page = await openOptions({ 'GET /api/admin/branding': [brand], 'PUT /api/admin/branding': {} });
const saved = async (): Promise<unknown[]> => {
  page.calls.length = 0;
  page.get('#branding-save-btn').click();
  await settle();
  return page.calls.filter(({ method }) => method === 'PUT').map(({ body }) => body);
};

void test('a color that is none is not saved as the one before it', async () => {
  await openSection(page, 'Branding');
  page.get('#brand-accent-text').type_('#f00');
  assert.deepEqual(await saved(), []);
  page.get('#brand-accent-text').type_('#ff0000');
  assert.equal(fields((await saved())[0]).accent, '#ff0000');
});

void test('half a link is asked about, and an empty row is none', async () => {
  page.get('#brand-add-link').click();
  page.get('#brand-add-link').click();
  const row = (field: string): string => `#brand-links-table [data-at="0"] [data-field="${field}"]`;
  page.get(row('name')).type_('Wiki');
  assert.deepEqual(await saved(), []);
  page.get(row('url')).type_('https://wiki.example.org');
  assert.deepEqual(recordsOf(fields((await saved())[0]).links).map(({ name }) => name), ['Wiki']);
});

void test('another brand is shown only once this one is finished', async () => {
  page.get('#brand-add').click();
  const which = page.get('#brand-which');
  assert.equal(which.value, '1');
  which.type_('0');
  page.get('#brand-add-link').click();
  page.get('#brand-links-table [data-at="0"] [data-field="name"]').type_('Wiki');
  which.type_('1');
  assert.equal(which.value, '0');
  page.get('#brand-links-table [data-at="0"] [data-field="url"]').type_('https://wiki.example.org');
  which.type_('1');
  assert.equal(which.value, '1');
});
