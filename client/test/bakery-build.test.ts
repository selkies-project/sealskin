/**
 * Following the Bakery's builds over a connection that drops, on the options page's markup.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { openPage, settle } from './page-dom.ts';

const recipe = { id: 'r1', name: 'Tools', base_app_id: 'gimp', base_name: 'GIMP', version: 1, mode: 'guided', steps: [], versions: [{ version: 1 }] };
const baked = (state: string): object => ({ app_id: 'a1', app_name: 'GIMP tools', recipe_id: 'r1', version: 1, enabled: true, status: { state, build: 'b1', built_at: 1 } });
// The page's own does not keep a test running past a second, for which Node 22 ends it.
const after = setTimeout;
const page = openPage('options.html', {});
page.get('#Bakery').classList.add('active');
const wait = (ms: number): Promise<void> => new Promise((resolve) => { after(resolve, ms); });

void test('a build is followed over a lost answer to what became of it', async () => {
  const list = (state: string): object => ({ available: true, recipes: [recipe], apps: [baked(state)], families: {}, others: [] });
  page.answers['/api/admin/bakery'] = list('building');
  const { openBakery } = await import('../src/ui/bakery.ts');
  await openBakery({ t: (key) => key, apps: () => [{ id: 'gimp', name: 'GIMP', provider_config: { image: 'gimp:1' } }], refreshApps: () => Promise.resolve() });
  const lost = (): never => { throw new Error('network changed'); };
  page.answers['/api/admin/bakery/builds/b1?after=0'] = lost;
  page.get('#bk-table [data-act="log"]').click();
  await settle();
  assert.doesNotMatch(page.get('#bk-panel-state').textContent, /listFailed/);
  page.answers['/api/admin/bakery'] = lost;
  page.answers['/api/admin/bakery/builds/b1?after=0'] = { state: 'ready', next: 1, lines: ['done'] };
  await wait(1100);
  await settle();
  assert.match(page.get('#bk-panel-state').textContent, /listBaked/);
  // The list missed its answer, and asks again.
  assert.match(page.get('#bk-table').textContent, /stateBuilding/);
  page.answers['/api/admin/bakery'] = list('ready');
  await wait(4600);
  await settle();
  assert.match(page.get('#bk-table').textContent, /stateReady/);
});

void test('an image that cannot be read is not being read for good', async () => {
  page.answers['/api/admin/bakery/base/gimp'] = () => { throw new Error('no such image'); };
  page.get('#bk-table [data-act="edit"]').click();
  await settle();
  assert.match(page.get('#bk-base').textContent, /baseUnknown.*gimp:1/);
});
