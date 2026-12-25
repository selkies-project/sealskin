/**
 * The translation loader over the language modules the build emits for the
 * shells: a language loads, and one that cannot be loaded reads in English.
 * Runs after `npm run build`.
 * @module
 */
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { after, test } from 'node:test';
import { pathToFileURL } from 'node:url';

import { fields, stringOr } from '../src/lib/narrow.ts';

/**
 * The source dictionary's word for "Cancel" in a language.
 * @param lang The language code, the name of its file under `src/i18n`.
 * @returns `common.cancel` of that file.
 */
const cancelIn = (lang: string): string | undefined =>
  stringOr(fields(fields(JSON.parse(fs.readFileSync(new URL(`../src/i18n/${lang}.json`, import.meta.url), 'utf8'))).common).cancel);
const EN = cancelIn('en');
const DE = cancelIn('de');

const PAGE = new URL('../dist/extension/connect.html', import.meta.url);
assert.ok(fs.existsSync(PAGE), 'build the client first (npm run build)');

// A module whose default export is no dictionary.
const scratch = fs.mkdtempSync(path.join(os.tmpdir(), 'sealskin-i18n-'));
after(() => fs.rmSync(scratch, { recursive: true, force: true }));
const notCatalog = path.join(scratch, 'not-catalog.mjs');
fs.writeFileSync(notCatalog, 'export const strings = {};\n');
// The shells carry few of the strings, so one language here is all of English.
const whole = path.join(scratch, 'whole.mjs');
fs.writeFileSync(whole, `export default ${fs.readFileSync(new URL('../src/i18n/en.json', import.meta.url), 'utf8')};\n`);

// What a shell page gives the loader: its address and the build's map of language files.
Object.assign(globalThis, {
  document: { baseURI: PAGE.href, querySelector: () => null, documentElement: { lang: 'en' } },
  __I18N_FILES__: { en: 'i18n/en.js', de: 'i18n/de.js', fil: 'i18n/fil.js', fr: 'i18n/missing.js', ja: pathToFileURL(notCatalog).href, nl: pathToFileURL(whole).href },
});
const { loadTranslator } = await import('../src/lib/i18n.ts');
const { getTranslator } = await import('../src/ui/room/translation.ts');

void test('a language loads from its module', async () => {
  const t = await loadTranslator('de-DE');
  assert.notEqual(DE, EN);
  assert.equal(t('common.cancel'), DE);
  assert.equal(document.documentElement.lang, 'de', 'the page says which language it is in');
});

void test('a language loads under the other names browsers give it', async () => {
  for (const tag of ['fil', 'tl', 'tl-PH', 'fil_PH']) {
    assert.equal((await loadTranslator(tag))('common.cancel'), cancelIn('fil'), tag);
    assert.equal(getTranslator(tag).lang, 'fil', `${tag} in a room`);
  }
});

void test('a language that fails to load reads in English', async () => {
  const silent = console.error;
  console.error = () => {};
  try {
    assert.equal((await loadTranslator('fr'))('common.cancel'), EN);
    assert.equal((await loadTranslator('ja'))('common.cancel'), EN);
  } finally {
    console.error = silent;
  }
});

void test('a language the build has no file for reads in English', async () => {
  assert.equal((await loadTranslator('xx'))('common.cancel'), EN);
});

void test('what follows a plural in a sentence keeps its placeholders', async () => {
  const t = await loadTranslator('nl');
  assert.equal(t('options.vpn.tunnel', { label: 'Work', node: 'alpha', sessions: 1, state: 'up' }), 'Work on alpha: 1 session (up)');
  assert.equal(t('options.vpn.tunnel', { label: 'Work', node: 'alpha', sessions: 3, state: 'up' }), 'Work on alpha: 3 sessions (up)');
});
