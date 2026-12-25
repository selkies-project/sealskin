/**
 * A session opened in the web app's own tab while the page still sends a
 * file: the page's own code on the small document.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { fields } from '../src/lib/narrow.ts';
import { openPage, settle, until } from './page-dom.ts';

// The page has no language file here, so it says its keys.
Object.assign(console, { error() {}, warn() {} });
const opened: unknown[] = [];
const page = openPage('home.html', {
  '/api/admin/status': { username: 'ada', settings: {}, vpns: [] }, '/api/applications': [],
  '/api/sessions': [{ session_id: 's1', app_id: 'paint', app_name: 'Paint', session_url: '/s1/', own_origin: false, created_at: Date.now() / 1000 }],
  '/api/dashboard': { boards: [], widgets: [], policy: { customize: true, links: true }, user_types: [] },
  hold: (payload: unknown) => (fields(payload).held ? new Promise(() => {}) : {}),
  focusSession: (payload: unknown) => { opened.push(payload); return {}; },
});
Object.assign(window, { matchMedia: () => ({ matches: true, addEventListener() {} }) });
Object.assign(globalThis, { matchMedia: window.matchMedia });
await import('../src/ui/home.ts');
await until(() => page.find('[data-session-id="s1"]').length > 0);
const { whileSending } = await import('../src/lib/api.ts');

void test('a session takes the tab of a running upload only when the user says so', async () => {
  const asked: unknown[] = [];
  let answer = false;
  Object.assign(window, { confirm: (question: string) => { asked.push(question); return answer; } });
  let done = (): void => {};
  const upload = whileSending(() => new Promise<void>((resolve) => { done = resolve; }));
  const open = async (): Promise<void> => {
    page.get('[data-session-id="s1"] button[data-action]').click();
    await settle();
  };
  await open();
  assert.deepEqual([asked, opened.length], [['shell.host.leaveUpload'], 0]);
  answer = true;
  await open();
  assert.deepEqual([asked.length, opened.length], [2, 1]);
  done();
  await upload;
  await open();
  assert.deepEqual([asked.length, opened.length], [2, 2], 'nothing is asked once it is sent');
});
