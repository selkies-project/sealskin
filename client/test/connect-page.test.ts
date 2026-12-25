/**
 * The connection page the shells bundle, on a stand-in document and host.
 * Runs after `npm run build`.
 * @module
 */
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { test } from 'node:test';

const PAGE = fs.readFileSync(new URL('../src/shell/connect.html', import.meta.url), 'utf8');

void test('every button of the page reads in the language of the user', () => {
  const bare = [...PAGE.matchAll(/<button\b([^>]*)>\s*([^<\s][^<]*)/g)].filter(([, attributes]) => !attributes.includes('data-i18n="')).map(([, , text]) => text);
  assert.deepEqual(bare, []);
});
