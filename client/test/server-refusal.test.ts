/**
 * What the server answers is told as it says it, also where its words are
 * those of a browser that did not reach it. Runs after `npm run build`.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { StandBrowser, settle } from './stand-background.ts';

void test('a store the server could not fetch is no server out of reach', async () => {
  const detail = "Failed to fetch app store from URL 'https://apps.example.org/a.yml': timed out";
  let asked = 0;
  const browser = new StandBrowser({
    local: { sealskinConfig: { serverIp: 'seal.example.org', sessionPort: '8443', applicationKey: 'ssk_aa_bb' } },
    fetch: async () => { asked += 1; return Response.json({ detail }, { status: 400 }); },
  });
  let answer: Record<string, unknown> = {};
  void browser.call('secureFetch', { url: '/api/admin/apps/available', options: { method: 'GET' } }).then((given) => { answer = given; });
  await settle(200);
  assert.equal(asked, 1);
  assert.match(String(answer.error), /^HTTP error! status: 400 - .*Failed to fetch app store/);
});
