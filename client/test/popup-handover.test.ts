/**
 * What the launcher was opened with goes along to a running session the user
 * picks instead of a second one: the page's own code on a stand-in page.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { confirmed, settle, Stand, standPage } from './stand-page.ts';

void test('a link the launcher was opened with goes to the running session chosen', async () => {
  // The stand-in host serves no language file, so the page says its keys.
  Object.assign(console, { error() {}, warn() {} });
  let refusal: string | null = "The session's application opens no addresses.";
  const brought: unknown[] = [];
  const { element, calls } = standPage('popup.html', {
    getContext: { action: 'url', targetUrl: 'https://example.org/' },
    '/api/admin/status': { settings: { persistent_storage: true }, session_isolation: false },
    '/api/applications': [{ id: 'firefox', name: 'Firefox', home_directories: true, url_support: true }, { id: 'gimp', name: 'GIMP' }],
    '/api/homedirs': { home_dirs: ['work'] },
    // GIMP opens no addresses, and the server says so.
    '/api/sessions': [{ session_id: 's1', app_id: 'gimp', app_name: 'GIMP', home: 'work', created_at: 1 }],
    '/api/sessions/s1/open_url': () => (refusal ? Promise.reject(new Error(refusal)) : {}),
    focusSession: (asked: object) => { brought.push(asked); return {}; },
  });
  await import('../src/ui/popup.ts');
  await settle();
  const openRunning = async (): Promise<void> => {
    element('homeDirectory').value = 'work';
    element('launch-btn').send('click');
    await settle();
    confirmed();
    await settle();
  };
  const handed = (): unknown[] => calls.filter(({ url }) => url === '/api/sessions/s1/open_url').map(({ body }) => body);

  await openRunning();
  assert.deepEqual(handed(), [{ url: 'https://example.org/' }]);
  assert.equal(brought.length, 0, 'a session that does not take the link does not come forward without it');

  refusal = null;
  await openRunning();
  assert.equal(handed().length, 2);
  assert.equal(brought.length, 1);
  assert.deepEqual(calls.filter(({ url }) => url.startsWith('/api/launch/')), []);
});

void test('the launcher has every word from the language files', () => {
  const headers = Stand.appended.filter(({ className }) => className === 'app-section-header').map(({ textContent }) => textContent);
  assert.deepEqual(headers, ['popup.launchView.recommended', 'popup.launchView.allApps']);
  const card = Stand.appended.find(({ className }) => className === 'session-card');
  assert.match(card?.innerHTML ?? '', /web\.home\.started/);
  assert.doesNotMatch(card?.innerHTML ?? '', /Started| session"/);
});

void test('an application is picked with the keyboard', () => {
  const cards = Stand.appended.filter(({ className }) => className === 'app-card-popup');
  assert.deepEqual(cards.map((card) => card.attributes.get('role')), ['button', 'button']);
  const gimp = cards.find((card) => card.dataset.appid === 'gimp');
  const page: unknown = document;
  if (page instanceof Stand) page.inside.set('.app-card-popup', cards);
  gimp?.send('keydown', gimp, { key: 'Enter' });
  assert.deepEqual(cards.map((card) => card.attributes.get('aria-pressed')), ['false', 'true']);
});
