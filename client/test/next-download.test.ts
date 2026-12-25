/**
 * "Send next download": the badge says the extension waits for one as long
 * as it does, and a download it could not fetch again is left to the
 * browser. Runs after `npm run build`.
 * @module
 */
import assert from 'node:assert/strict';
import { mock, test } from 'node:test';

import { StandBrowser } from './stand-background.ts';

const turns = async (): Promise<void> => { for (let i = 0; i < 20; i++) await new Promise((resolve) => { setImmediate(resolve); }); };

void test('the wait ends after a minute, on the badge too', async () => {
  mock.timers.enable({ apis: ['setTimeout', 'setInterval', 'Date'] });
  try {
    const browser = new StandBrowser();
    browser.click('sealskin-intercept-next-download');
    await turns();
    mock.timers.tick(30000);
    assert.equal(browser.badge, '...');
    // Asked for again, it waits a minute from then.
    browser.click('sealskin-intercept-next-download');
    await turns();
    mock.timers.tick(40000);
    await turns();
    assert.equal(browser.badge, '...');
    mock.timers.tick(20000);
    await turns();
    assert.equal(browser.badge, '');
  } finally {
    mock.timers.reset();
  }
});

void test('a wait the browser was closed in ends at the next download', async () => {
  const browser = new StandBrowser({ local: { interceptNextDownload: { active: true, timestamp: Date.now() - 61000 } } });
  browser.badge = '...';
  assert.equal(await browser.download({ id: 1, url: 'https://example.org/a.pdf', filename: 'a.pdf' }), true);
  assert.equal(browser.badge, '');
});

void test('the next download goes to the popup, and one made in a page to the disk', async () => {
  for (const [url, taken] of [['https://example.org/a.pdf', true], ['blob:https://example.org/0f8fad5b', false]] as const) {
    const browser = new StandBrowser({ local: { interceptNextDownload: { active: true, timestamp: Date.now() } } });
    assert.equal(await browser.download({ id: 7, url, filename: 'a.pdf' }), !taken);
    assert.deepEqual([browser.canceled, browser.popups, browser.badge], taken ? [[7], 1, ''] : [[], 0, '']);
    assert.deepEqual((await browser.call('getContext')).data, taken ? { action: 'file', targetUrl: url, filename: 'a.pdf' } : null);
  }
});
