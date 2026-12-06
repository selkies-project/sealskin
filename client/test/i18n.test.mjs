/**
 * The translation loader over the language modules the build emits for the
 * shells: a language loads, and one that cannot be loaded reads in English.
 * Runs after `npm run build`.
 */
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { after, test } from 'node:test';
import { pathToFileURL } from 'node:url';

const source = (lang) => JSON.parse(fs.readFileSync(new URL(`../src/i18n/${lang}.json`, import.meta.url), 'utf8'));
const EN = source('en');
const DE = source('de');

const PAGE = new URL('../dist/extension/connect.html', import.meta.url);
assert.ok(fs.existsSync(PAGE), 'build the client first (npm run build)');

// A module whose default export is no dictionary.
const scratch = fs.mkdtempSync(path.join(os.tmpdir(), 'sealskin-i18n-'));
after(() => fs.rmSync(scratch, { recursive: true, force: true }));
const notCatalog = path.join(scratch, 'not-catalog.mjs');
fs.writeFileSync(notCatalog, 'export const strings = {};\n');

// What a shell page gives the loader: its address and the build's map of language files.
globalThis.document = { baseURI: PAGE.href, querySelector: () => null };
globalThis.__I18N_FILES__ = { en: 'i18n/en.js', de: 'i18n/de.js', fr: 'i18n/missing.js', ja: pathToFileURL(notCatalog).href };
const { loadTranslator } = await import('../src/lib/i18n.js');

test('a language loads from its module', async () => {
  const t = await loadTranslator('de-DE');
  assert.notEqual(DE.common.cancel, EN.common.cancel);
  assert.equal(t('common.cancel'), DE.common.cancel);
});

test('a language that fails to load reads in English', async () => {
  const silent = console.error;
  console.error = () => {};
  try {
    assert.equal((await loadTranslator('fr'))('common.cancel'), EN.common.cancel);
    assert.equal((await loadTranslator('ja'))('common.cancel'), EN.common.cancel);
  } finally {
    console.error = silent;
  }
});

test('a language the build has no file for reads in English', async () => {
  assert.equal((await loadTranslator('xx'))('common.cancel'), EN.common.cancel);
});
