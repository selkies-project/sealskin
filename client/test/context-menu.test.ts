/**
 * The extension's items in the browser's context menu speak the browser's language.
 * Runs after `npm run build`.
 * @module
 */
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { test } from 'node:test';

import { fields } from '../src/lib/narrow.ts';
import { StandBrowser } from './stand-background.ts';

for (const [language, file] of [['fil', 'fil'], ['tl', 'fil'], ['pt-BR', 'pt'], ['xx', 'en']] as const) {
  void test(`a browser in ${language} gets the menu of ${file}.json`, () => {
    const strings = fields(JSON.parse(fs.readFileSync(new URL(`../src/i18n/${file}.json`, import.meta.url), 'utf8')));
    const titles = fields(fields(strings.background).contextMenu);
    const browser = new StandBrowser({ language });
    browser.install();
    assert.equal(browser.titles[0], titles.openUrl);
    assert.equal(browser.titles.length, 5);
  });
}
