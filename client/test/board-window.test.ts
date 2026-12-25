/**
 * The dashboard's window, closed before the server has answered it: the
 * home page's own code on the small document.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { held, openPage, settle, until } from './page-dom.ts';

// The page has no language file here, so it says its keys.
Object.assign(console, { error() {}, warn() {} });
const library = { boards: [], widgets: [{ id: 'w1', name: 'Clock', type: 'clock', config: {} }], types: ['clock'], groups: [], secrets: [] };
const page = openPage('home.html', {
  '/api/admin/status': { username: 'ada', is_admin: true, settings: { is_admin: true }, vpns: [] },
  '/api/applications': [], '/api/sessions': [], '/api/homedirs': { home_dirs: [] },
  '/api/dashboard': { boards: [], widgets: [], policy: { customize: true, links: true }, user_types: [] },
  'GET /api/admin/dashboards': library,
});
await import('../src/ui/home.ts');
await until(() => page.find('#board-tabs .board-tab').length > 0);
const press = async (selector: string): Promise<void> => {
  page.get(selector).click();
  await settle();
};

void test('a window closed before its answer takes neither the next one nor what is typed there', async () => {
  const slow = held();
  page.answers['PUT /api/admin/dashboards/widgets'] = slow.answer;
  await press('#edit-button');
  await press('#admin-widgets');
  await press('#board-window [data-row="edit"]');
  await press('#board-window [data-role="confirm"]');
  await press('#board-window [data-role="close"]');
  await press('[data-act="new-page"]');
  page.get('#board-window [name="name"]').value = 'Reports';
  slow.give(library);
  await settle();
  assert.equal(page.find('#board-window [name="name"]')[0]?.value, 'Reports');
});

void test('the widget library read after a save opens over no window opened meanwhile', async () => {
  await press('#board-window [data-role="close"]');
  await press('#admin-widgets');
  await press('#board-window [data-row="edit"]');
  const slow = held();
  page.answers['PUT /api/admin/dashboards/widgets'] = () => {
    page.answers['GET /api/admin/dashboards'] = slow.answer;
    return library;
  };
  await press('#board-window [data-role="confirm"]');
  assert.equal(page.get('#board-window [data-role="confirm"]').disabled, true);
  await press('#board-window [data-role="close"]');
  await press('[data-act="new-page"]');
  page.get('#board-window [name="name"]').value = 'Reports';
  page.answers['GET /api/admin/dashboards'] = library;
  slow.give(library);
  await settle();
  assert.equal(page.find('#board-window [name="name"]')[0]?.value, 'Reports');
});

void test('a page whose keeping ends late closes no other window', async () => {
  const slow = held();
  page.answers.storageSet = slow.answer;
  await press('#board-window [data-role="confirm"]');
  await press('#board-window [data-role="close"]');
  await press('#admin-widgets');
  slow.give({});
  await settle();
  assert.equal(page.find('#board-window .admin-rows').length, 1);
});
