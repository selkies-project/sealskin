/**
 * The tabs the extension remembers for sessions: each session's own, in the
 * browser's one run, however many it notes at once. Runs after `npm run build`.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { StandBrowser, settle } from './stand-background.ts';

const FIRST = '0f8fad5b-d9cb-469f-a165-70867728950e';
const SECOND = '7c9e6679-7425-40de-944b-e07fc1f90ae7';
const config = { serverIp: 'seal.example.org', sessionPort: 8443, applicationKey: 'ssk_a_b' };
const open = (id: string) => ({ sessionId: id, session_url: `/${id}/` });
const listed = (id: string) => ({ session: { session_id: id, session_url: `/${id}/` } });
const deleted = async (): Promise<Response> => new Response(null, { status: 204 });

for (const kind of ['chrome', 'firefox'] as const) {
  void test(`${kind}: after a restart no tab with the number of a session's is taken for it`, async () => {
    const browser = new StandBrowser({ kind, local: { sealskinConfig: config }, fetch: deleted });
    await browser.call('createTabAndTrack', open(FIRST));
    browser.restart();
    const mail = browser.open('https://mail.example.org/');
    await browser.call('focusOrCreateTab', listed(FIRST));
    assert.equal(browser.active, 0);
    assert.equal(browser.tabs.size, 2);
    browser.restart();
    browser.open(mail.url);
    await browser.call('closeSession', { sessionId: FIRST });
    assert.deepEqual([...browser.tabs.values()].map(({ url }) => url), [mail.url]);
  });

  void test(`${kind}: a tab the user went elsewhere in is the session's no more`, async () => {
    const browser = new StandBrowser({ kind, local: { sealskinConfig: config }, fetch: deleted });
    await browser.call('createTabAndTrack', open(FIRST));
    browser.tabs.set(1, { id: 1, url: 'https://mail.example.org/', windowId: 1 });
    await browser.call('closeSession', { sessionId: FIRST });
    assert.equal(browser.tabs.size, 1);
  });
}

void test('a background started again after a rest still knows the tab of a session', async () => {
  const browser = new StandBrowser({ local: { sealskinConfig: config } });
  await browser.call('createTabAndTrack', open(FIRST));
  browser.wake();
  await browser.call('focusOrCreateTab', listed(FIRST));
  assert.deepEqual([browser.active, browser.tabs.size], [1, 1]);
});

void test('an update amid an open session takes over the tab an earlier release noted, and no other', async () => {
  const browser = new StandBrowser({ local: { sealskinConfig: config }, fetch: deleted });
  const { id } = browser.open(`https://seal.example.org:8443/${FIRST}/`);
  // Chrome keeps the address of its own pages, such as a new tab's, from an extension.
  const fresh = browser.open('');
  browser.local.sessionTabMap = { [FIRST]: id, [SECOND]: fresh.id, gone: 9 };
  browser.wake();
  await browser.call('focusOrCreateTab', listed(FIRST));
  assert.deepEqual([browser.active, browser.tabs.size], [id, 2]);
  await browser.call('closeSession', { sessionId: SECOND });
  assert.ok(browser.tabs.has(fresh.id));
  await browser.call('closeSession', { sessionId: FIRST });
  assert.deepEqual([...browser.tabs.keys()], [fresh.id]);
  assert.ok(!('sessionTabMap' in browser.local));
});

void test('sessions opened at once, or while another closes, keep their tabs', async () => {
  let end: () => void = () => {};
  const browser = new StandBrowser({
    local: { sealskinConfig: config },
    fetch: () => new Promise((resolve) => { end = () => { resolve(new Response(null, { status: 204 })); }; }),
  });
  await Promise.all([FIRST, SECOND].map((id) => browser.call('createTabAndTrack', open(id))));
  await browser.call('focusOrCreateTab', listed(FIRST));
  await browser.call('focusOrCreateTab', listed(SECOND));
  assert.equal(browser.tabs.size, 2);

  const third = FIRST.replace('0', '1');
  const closing = browser.call('closeSession', { sessionId: FIRST });
  await settle();
  await browser.call('createTabAndTrack', open(third));
  end();
  await closing;
  await browser.call('focusOrCreateTab', listed(third));
  assert.equal(browser.tabs.size, 2);
});

void test('the background opens the session of a launch whose popup closed meanwhile, and only then', async () => {
  let ready: (answer: Response) => void = () => {};
  const browser = new StandBrowser({ local: { sealskinConfig: config }, fetch: () => new Promise((resolve) => { ready = resolve; }) });
  const launched = async (closes: boolean, url = '/api/launch/simple', tab?: object): Promise<string[]> => {
    browser.popup = true;
    const answer = browser.call('secureFetch', { url, options: { method: 'POST', body: '{}' } }, tab);
    await settle();
    if (closes) browser.popup = false;
    ready(Response.json({ session_id: FIRST, session_url: `/${FIRST}/` }));
    assert.equal((await answer).success, true);
    return [...browser.tabs.values()].map((tab) => tab.url);
  };
  assert.deepEqual(await launched(false), [], 'the popup opens it itself');
  assert.deepEqual(await launched(true, '/api/homedirs'), [], 'no launch');
  assert.deepEqual(await launched(true, '/api/launch/simple', { id: 7 }), [], 'a page in a tab opens it itself');
  assert.deepEqual(await launched(true), [`https://seal.example.org:8443/${FIRST}/`]);
  await browser.call('focusOrCreateTab', listed(FIRST));
  assert.deepEqual([browser.active, browser.tabs.size], [1, 1], 'and knows its tab');
});
