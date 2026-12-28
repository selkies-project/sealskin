/**
 * The limits a cluster gave a session that are too low for a desktop, in the
 * launch's answer and in the administrator's list of sessions.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { openOptions, openSection } from './options-page.ts';

const LOW = { cpu: '100m', memory: '1Gi' };
const session = { app_name: 'MATE', app_logo: '', created_at: 1 };
const page = await openOptions({ '/api/admin/sessions': [{ username: 'ann', sessions: [{ ...session, session_id: 'a', low_limits: LOW }, { ...session, session_id: 'b' }] }] });
const { lowLimits, postLaunch } = await import('../src/lib/launch-answer.ts');

void test('the limits read as one line, and none as nothing', () => {
  assert.equal(lowLimits(LOW), 'CPU 100m, RAM 1Gi');
  assert.equal(lowLimits({ memory: '512Mi' }), 'RAM 512Mi');
  assert.equal(lowLimits(undefined), '');
});

void test('a launch a proxy gave up on still answers its limits', async () => {
  const answer = await postLaunch('/api/launch/simple', { launch_id: 'l' }, (url) => {
    if (url === '/api/launch/simple') return Promise.reject(Object.assign(new Error('gateway'), { status: 504 }));
    return Promise.resolve({ stage: 'ready', session_id: 's', session_url: '/s/', own_origin: false, low_limits: LOW });
  });
  assert.deepEqual(answer, { session_id: 's', session_url: '/s/', own_origin: false, low_limits: LOW });
});

void test('the administrator sees which session the cluster limited', async () => {
  await openSection(page, 'Sessions');
  assert.equal(page.find('.admin-sessions-table .stop-session-btn').length, 2);
  assert.equal(page.find('.admin-sessions-table .session-low-limits').length, 1);
});
