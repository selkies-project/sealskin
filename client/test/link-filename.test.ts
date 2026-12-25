/**
 * The name a file gets that a link or a picture is sent to the extension by.
 * Runs after `npm run build`.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { fields } from '../src/lib/narrow.ts';
import { StandBrowser } from './stand-background.ts';

void test('a file is named as its address reads', async () => {
  const browser = new StandBrowser();
  for (const [address, name] of [
    ['https://example.org/a/%ED%95%9C%EA%B5%AD%EC%96%B4%20%EB%B3%B4%EA%B3%A0%EC%84%9C.pdf?v=1', '한국어 보고서.pdf'],
    ['https://example.org/50%25.txt', '50%.txt'],
    ['https://example.org/a%2Fb.txt', 'a_b.txt'],
    // No UTF-8: left as the address has it.
    ['https://example.org/%B0%A1.txt', '%B0%A1.txt'],
    ['https://example.org/', 'file_from_url'],
    ['data:image/png;base64,iVBORw0KGgo/AAAA', 'file_from_url.png'],
    ['data:image/svg+xml,%3Csvg/%3E', 'file_from_url.svg'],
  ]) {
    browser.click('sealskin-send-media', { srcUrl: address });
    assert.equal(fields((await browser.call('getContext')).data).filename, name, address);
  }
});
