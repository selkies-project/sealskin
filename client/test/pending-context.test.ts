/**
 * What the user hands the extension waits for its popup: after the background
 * was ended for being idle, and the latest before any earlier. Runs after
 * `npm run build`.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { StandBrowser, settle } from './stand-background.ts';

const LINK = 'https://example.org/a';

for (const kind of ['chrome', 'firefox'] as const) {
  void test(`${kind}: a link sent to the extension is there when the popup opens after a rest`, async () => {
    const browser = new StandBrowser({ kind });
    browser.click('sealskin-open-url', { linkUrl: LINK });
    await settle();
    assert.equal(browser.popups, 1);
    browser.wake();
    assert.deepEqual((await browser.call('getContext')).data, { action: 'url', targetUrl: LINK });
    assert.equal((await browser.call('getContext')).data, null);
  });

  void test(`${kind}: the popup takes what was sent last`, async () => {
    const browser = new StandBrowser({ kind });
    await browser.call('setContext', { context: { action: 'file', filename: 'old.txt', hasFile: true } });
    browser.click('sealskin-open-url', { linkUrl: LINK });
    await settle();
    assert.deepEqual((await browser.call('getContext')).data, { action: 'url', targetUrl: LINK });
    browser.wake();
    assert.equal((await browser.call('getContext')).data, null);
  });
}
