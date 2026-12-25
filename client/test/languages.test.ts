/**
 * The session locale a launcher picks for a browser's.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { defaultLanguage, supportedLangs } from '../src/lib/languages.ts';

const picked = (...tags: string[]): string[] => tags.map((tag) => defaultLanguage(tag).replace('.UTF-8', ''));

void test('a script in a locale is not its region', () => {
  assert.deepEqual(picked('zh-Hant-TW', 'zh-Hant-HK', 'zh-Hans-CN', 'zh-Hant', 'sr-Latn-RS', 'pa-Arab-PK'), ['zh_TW', 'zh_HK', 'zh_CN', 'zh_TW', 'sr_RS', 'pa_PK']);
  // The region writes it otherwise.
  assert.deepEqual(picked('zh-MO', 'zh-Hans-HK'), ['zh_TW', 'zh_CN']);
});

void test('a language without a region is that of most who speak it', () => {
  assert.deepEqual(picked('nl', 'sv', 'tr', 'el', 'ca', 'en', 'ko', 'zh', 'pt', 'es'), ['nl_NL', 'sv_SE', 'tr_TR', 'el_GR', 'ca_ES', 'en_US', 'ko_KR', 'zh_CN', 'pt_BR', 'es_ES']);
  assert.deepEqual(picked('de-LI', 'pt-AO', 'es-419', 'en-KR'), ['de_DE', 'pt_BR', 'es_ES', 'en_US']);
});

void test('a language under another name is known', () => {
  assert.deepEqual(picked('no', 'nb-NO', 'iw', 'tl'), ['nb_NO', 'nb_NO', 'he_IL', 'fil_PH']);
});

void test('every locale a session has is picked for itself', () => {
  const own = Object.values(supportedLangs).filter((name) => name !== 'tl_PH.UTF-8');
  assert.deepEqual(own.map((name) => defaultLanguage(name)), own);
});

void test('what is no locale is English', () => {
  assert.deepEqual(picked('', 'C', 'en-US@posix', '한국어', 'xx-YY'), ['en_US', 'en_US', 'en_US', 'en_US', 'en_US']);
});
