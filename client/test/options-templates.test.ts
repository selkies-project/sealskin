/**
 * The application template editor.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { openOptions, openSection } from './options-page.ts';
import { settle } from './page-dom.ts';

const page = await openOptions({ '/api/admin/apps/templates': [{ name: 'Default', settings: {} }, { name: 'Kiosk', settings: { TITLE: 'Kiosk' } }] });

void test('a new template does not take the place of one with its name', async () => {
  await openSection(page, 'AppTemplates');
  page.get('#template-name-input').type_('Kiosk');
  page.get('#save-template-btn').click();
  await settle();
  assert.equal(page.calls.filter(({ method, url }) => method === 'POST' && url === '/api/admin/apps/templates').length, 0);
  assert.equal(page.get('#template-name-input').value, 'Kiosk');
  page.get('#template-select').type_('Kiosk');
  page.get('#save-template-btn').click();
  await settle();
  assert.equal(page.calls.filter(({ method, url }) => method === 'POST' && url === '/api/admin/apps/templates').length, 1, 'the loaded one is saved as before');
});
