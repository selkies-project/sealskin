/**
 * The Chrome extension's streamed download: a file of any name, taken from
 * the server no faster than the browser saves it. Runs after `npm run build`.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { StandBrowser, settle } from './stand-background.ts';

const config = { serverIp: 'seal.example.org', sessionPort: 8443, applicationKey: 'ssk_a_b' };

/** A browser whose server holds a file of these chunks, and the chunks it was asked for. */
function holding(chunks: string[]): { browser: StandBrowser; asked: number[] } {
  const asked: number[] = [];
  const browser = new StandBrowser({
    local: { sealskinConfig: config },
    fetch: async (url) => {
      const index = Number(new URL(url).searchParams.get('chunk_index'));
      asked.push(index);
      return Response.json({ chunk_data_b64: btoa(chunks[index]), is_last_chunk: index === chunks.length - 1 });
    },
  });
  return { browser, asked };
}

const address = (filename: string): string => `/download-stream?${new URLSearchParams({ home: 'work', path: `/${filename}`, filename })}`;

void test('a file is saved under its name in any script', async () => {
  for (const filename of ['한국어 보고서.txt', 'a "b" 100%.txt', 'été 🦭.txt', "it's.txt"]) {
    const answer = await holding(['hello']).browser.request(address(filename));
    const [, encoded] = /filename\*=UTF-8''([^;']+)$/.exec(answer.headers.get('Content-Disposition') ?? '') ?? [];
    assert.equal(decodeURIComponent(encoded), filename);
    assert.equal(await answer.text(), 'hello');
  }
});

void test('the chunks come as they are saved, an empty one in between passed over', async () => {
  const { browser, asked } = holding(['a', '', 'b', 'c', 'd', 'e', 'f']);
  const answer = await browser.request(address('long.bin'));
  await settle();
  assert.ok(asked.length <= 1, `${asked.length} chunks before any was saved`);
  assert.equal(await answer.text(), 'abcdef');
  assert.deepEqual(asked, [0, 1, 2, 3, 4, 5, 6]);
});
