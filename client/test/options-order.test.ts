/**
 * Lists that follow a choice, answered in another order than they were asked for.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { openOptions, openSection } from './options-page.ts';
import { held, settle } from './page-dom.ts';

const remote = (name: string): string => `/api/admin/proot/remote?remote=${encodeURIComponent(name)}&refresh=false`;
const page = await openOptions({ '/api/admin/proot/catalogs': [], [remote('owner/apps')]: [] });

void test('the audit log shows what was searched for last, and turns one page at a time', async () => {
  const audit = '/api/admin/cluster/audit';
  const events = (name: string): object => ({ events: Array.from({ length: 50 }, () => ({ time: '2026-01-01T00:00:00Z', event: name })), total: 120, days: [] });
  page.answers[`${audit}?offset=0&limit=50`] = events('all');
  await openSection(page, 'Audit');
  const slow = held();
  page.answers[`${audit}?q=lo&offset=0&limit=50`] = slow.answer;
  page.answers[`${audit}?q=login&offset=0&limit=50`] = events('login');
  page.get('#audit-search').type_('lo');
  await settle(330);
  page.get('#audit-search').type_('login');
  await settle(330);
  slow.give(events('logout'));
  await settle();
  assert.match(page.get('#audit-table tbody').textContent, /login/);
  assert.doesNotMatch(page.get('#audit-table tbody').textContent, /logout/);

  page.answers[`${audit}?q=login&offset=50&limit=50`] = events('second page');
  page.answers[`${audit}?q=login&offset=100&limit=50`] = events('third page');
  const next = page.get('#audit-pagination [data-page="next"]');
  next.focus();
  next.click();
  next.click();
  await settle();
  assert.match(page.get('#audit-table tbody').textContent, /second page/);
  assert.ok(page.focused() === page.get('#audit-pagination [data-page="next"]'), 'the button keeps the focus');
});

void test('the apps shown are those of the remote loaded last', async () => {
  await openSection(page, 'ProotApps');
  page.get('#proot-new-catalog-btn').click();
  await settle();
  const slow = held();
  page.answers[remote('slow/apps')] = slow.answer;
  page.answers[remote('fast/apps')] = [{ name: 'fast', full_name: 'Fast' }];
  for (const name of ['slow/apps', 'fast/apps']) {
    page.get('#proot-remote').type_(name);
    page.get('#proot-remote-form button[type="submit"]').click();
    await settle();
  }
  slow.give([{ name: 'late', full_name: 'Late' }]);
  await settle();
  assert.deepEqual(page.find('#proot-remote-grid [data-name]').map((card) => card.dataset.name), ['fast']);
});

void test('the usage shown is that of the period chosen last', async () => {
  const usage = '/api/admin/cluster/usage?period=';
  const slow = held();
  page.answers[`${usage}month`] = slow.answer;
  page.answers[`${usage}day`] = { hours: { today: 1 } };
  const period = page.get('#cluster-usage-period');
  period.type_('month');
  await settle();
  period.type_('day');
  await settle();
  slow.give({ hours: { ages: 700 } });
  await settle();
  assert.match(page.get('#cluster-usage-table tbody').textContent, /today/);
});
