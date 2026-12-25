/**
 * Ids on pages served over plain HTTP, where a browser has no
 * `crypto.randomUUID`: the launcher and the dashboard, as built, on a stand-in
 * page. Runs after `npm run build`.
 * @module
 */
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { test } from 'node:test';

import { randomUuid } from '../src/lib/uuid.ts';
import { fields } from '../src/lib/narrow.ts';
import { settle, standPage } from './stand-page.ts';

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
const UI = new URL('../dist/ui/', import.meta.url);
Object.defineProperty(crypto, 'randomUUID', { value: undefined });

/** Open a page and hand back what it posts to an address once `act` has used it. */
async function posted(page: string, url: string, answers: object, act: (element: ReturnType<typeof standPage>['element']) => void) {
  const { element, calls } = standPage(page, { '/api/admin/status': { username: 'ada', is_admin: true, settings: {} }, ...answers });
  const [, script] = /<script type="module" src="([^"]+)"/.exec(fs.readFileSync(new URL(page, UI), 'utf8')) ?? [];
  await import(new URL(script, UI).href);
  await settle();
  act(element);
  await settle();
  return calls.filter((call) => call.method === 'POST' && call.url === url).map((call) => fields(call.body));
}

void test('every id is a random UUID of its own', () => {
  const ids = Array.from({ length: 1000 }, randomUuid);
  for (const id of ids) assert.match(id, UUID);
  assert.equal(new Set(ids).size, ids.length);
});

void test('a page over plain HTTP launches and installs an application', async () => {
  const { error, warn } = console;
  // The stand-in host serves no language file, so the page says its keys.
  Object.assign(console, { error() {}, warn() {} });
  try {
    const [launch] = await posted('popup.html', '/api/launch/simple', { '/api/applications': [{ id: 'gimp', name: 'GIMP' }], '/api/sessions': [] }, (element) => element('launch-btn').send('click'));
    assert.match(String(launch?.launch_id), UUID);
    const [installed] = await posted('options.html', '/api/admin/apps/installed', { '/api/ui/template_schema': { sections: [], settings: [] } }, (element) => element('app-install-form').send('submit'));
    assert.match(String(installed?.id), UUID);
  } finally {
    Object.assign(console, { error, warn });
  }
});

void test('no served page asks a browser for what plain HTTP leaves out', () => {
  const src = new URL('../src/', import.meta.url);
  const asking = fs.globSync(['ui/**/*.ts', 'lib/**/*.ts'], { cwd: src }).filter((file) => fs.readFileSync(new URL(file, src), 'utf8').includes('crypto.randomUUID('));
  assert.deepEqual(asking, []);
});
