/**
 * The uploaded icons of the home page's applications, over a search and a
 * change of one: the page's own code on the small document.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { openPage, settle, until } from './page-dom.ts';

// The page has no language file here, so it says its keys.
Object.assign(console, { error() {}, warn() {} });
const page = openPage('home.html', {
  '/api/admin/status': { username: 'ada', settings: {}, vpns: [] },
  '/api/applications': ['Paint', 'Print', 'Piano'].map((name) => ({ id: name.toLowerCase(), name, logo: `/api/app_icon/${name.toLowerCase()}` })),
  '/api/sessions': [], '/api/dashboard': { boards: [], widgets: [], policy: { customize: true, links: true }, user_types: [] },
  '/api/app_icon/paint': { icon_data_b64: 'b2xk' }, '/api/app_icon/print': { icon_data_b64: 'cHJpbnQ=' },
});
await import('../src/ui/home.ts');
await until(() => page.find('#app-grid [data-app] img').length === 3);
const asked = (id: string): number => page.calls.filter(({ url }) => url === `/api/app_icon/${id}`).length;
const shown = (id: string): string => page.get(`#app-grid [data-app="${id}"] img`).src;
const search = async (term: string): Promise<void> => {
  page.get('#hero-input').type_(term);
  await settle();
};

void test('a search fetches no icon again at each letter', async () => {
  assert.equal(shown('paint'), 'data:image/png;base64,b2xk');
  const before = asked('paint');
  for (const term of ['p', 'pa', 'pai', '']) await search(term);
  assert.equal(shown('paint'), 'data:image/png;base64,b2xk');
  assert.equal(asked('paint'), before);
});

void test('an icon that did not come is asked for again', async () => {
  const before = asked('piano');
  await search('pi');
  assert.equal(asked('piano'), before + 1);
});

void test('an icon replaced since shows', async (context) => {
  page.answers['/api/app_icon/paint'] = { icon_data_b64: 'bmV3' };
  context.mock.method(Date, 'now', () => new Date().getTime() + 61_000);
  await search('pa');
  assert.equal(shown('paint'), 'data:image/png;base64,bmV3');
});
