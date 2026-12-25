/**
 * What the options page asks for again and again, and for how long.
 * @module
 */
import assert from 'node:assert/strict';
import { test, mock } from 'node:test';

import { openOptions, openSection } from './options-page.ts';
import { held, settle } from './page-dom.ts';

const app = (pulling: boolean): object => ({ id: 'web', name: 'Web', provider_config: { image: 'web:1' }, ...(pulling ? { pull_status: 'pulling' } : {}) });
const page = await openOptions({ '/api/admin/apps/installed': [app(true)] });
/** The page's intervals now, each run by hand. */
const running = new Set<() => void>();
mock.method(globalThis, 'setInterval', (run: () => void) => { running.add(run); return run; });
mock.method(globalThis, 'clearInterval', (run: () => void) => { running.delete(run); });
const tick = async (): Promise<void> => { [...running].forEach((run) => { run(); }); await settle(); };

void test('a pull is watched to its end over an answer that was lost', async () => {
  await openSection(page, 'InstalledApps');
  assert.equal(page.find('#installed-apps-table .spinner-small').length, 1);
  page.answers['/api/admin/apps/installed'] = () => { throw new Error('network changed'); };
  await tick();
  page.answers['/api/admin/apps/installed'] = [app(false)];
  await tick();
  assert.equal(page.find('#installed-apps-table .spinner-small').length, 0);
  assert.equal(running.size, 0);
});

void test('a section left before it had answered is not watched', async () => {
  for (const [section, address, answer] of [['WebLaboratory', '/api/admin/lab', { session: null }], ['ProotApps', '/api/admin/proot/catalogs', [{ id: 'c', name: 'c', apps: [], state: 'syncing' }]]] as const) {
    const late = held();
    page.answers[address] = late.answer;
    await openSection(page, section);
    await openSection(page, 'Config');
    late.give(answer);
    await settle();
    assert.equal(running.size, 0, section);
  }
});
