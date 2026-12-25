/**
 * The side a page's lines start on: Arabic from the right, every other
 * language from the left, by stylesheets that name the start and the end of
 * a line rather than the left and the right of the window.
 * @module
 */
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { test } from 'node:test';

import { getTranslator } from '../src/ui/room/translation.ts';

const SRC = new URL('../src/', import.meta.url).pathname;
const LANGUAGES = fs.readdirSync(path.join(SRC, 'i18n')).map((file) => file.slice(0, -5));
const files = (ending: RegExp): string[] => fs.readdirSync(SRC, { recursive: true }).map(String).filter((file) => ending.test(file));
const source = (file: string): string => fs.readFileSync(path.join(SRC, file), 'utf8');

const root = { lang: 'en', dir: '' };
Object.assign(globalThis, {
  document: { baseURI: import.meta.url, querySelector: () => null, documentElement: root },
  __I18N_FILES__: Object.fromEntries(LANGUAGES.map((lang) => [lang, `data:text/javascript,export default ${encodeURIComponent(source(`i18n/${lang}.json`))}`])),
});
const { loadTranslator } = await import('../src/lib/i18n.ts');
const { withoutIsolates } = await import('../src/lib/direction.ts');
/** The marks around a name set apart in a sentence of the other direction. */
const apart = (name: string): string => `\u2068${name}\u2069`;

void test('a page runs the way its language is written', async () => {
  for (const lang of LANGUAGES) {
    await loadTranslator(lang);
    assert.deepEqual([root.lang, root.dir], [lang, lang === 'ar' ? 'rtl' : 'ltr']);
  }
});

void test('a Latin name keeps its own order in an Arabic sentence', async () => {
  const arabic = await loadTranslator('ar');
  assert.equal(arabic('options.pinned.confirmRemove', { name: 'C++' }), `هل تريد إزالة السلوك المثبت لـ '${apart('C++')}'؟`);
  assert.equal(arabic('options.status.appDeleted', { name: 'المتصفح' }), "تم حذف التطبيق 'المتصفح'.", 'an Arabic one needs nothing');
  assert.equal((await loadTranslator('de'))('options.vpn.editTitle', { name: 'C++' }).includes(apart('C++')), false);
  assert.ok(getTranslator('ar').t('systemMessages.userLeft', { username: 'C++' }).includes(apart('C++')), 'in the room too');
  assert.ok(!getTranslator('ko').t('systemMessages.userLeft', { username: 'C++' }).includes(apart('C++')));
});

void test('a name made as a sentence is kept without the marks', async () => {
  const arabic = await loadTranslator('ar');
  assert.equal(withoutIsolates(arabic('web.board.copyOf', { name: 'C++' })), 'C++ (نسخة)');
  for (const file of files(/\.ts$/)) {
    for (const [line] of source(file).matchAll(/^.*name:.*\bcopyOf\b.*$/gm)) assert.match(line, /withoutIsolates\(/, file);
  }
});

/** The declarations that name a side of the window on purpose, by file: a pattern of `selector { declaration`, and why. */
const PHYSICAL: Record<string, [RegExp, string][]> = {
  'ui/css/home.css': [
    [/^\.(shot|zoom-ghost) \.logo \{ left/, 'centered'], [/^\.drawer\.window \{ (left|right)/, 'centered'],
    [/li::before \{ border-left/, 'a check mark'], [/\.customize .* output \{ float/, 'a float has no logical form in every browser; the other side has a rule of its own'],
  ],
  'ui/css/launching.css': [[/li::before \{ border-left/, 'a check mark']],
  'ui/css/mobile-overrides.css': [[/^html\.shell-mobile body \{ padding/, 'the notch of the device']],
  'shell/mobile/mobile.css': [[/^body\[data-page="popup"\] \{ padding/, 'the notch of the device']],
  'ui/room/room.css': [
    [/gamepad|\.mk-icon/, 'the bar, which keeps its places'], [/^\.video-toggle-handle \{ left/, 'centered'], [/^\.drag-ghost \{ left/, 'placed from script'],
    [/^#(chat-dock|chat-peek|start-menu-modal|people-panel|chat-tab\.unread::after) \{/, 'above the bar\'s ends'],
  ],
};
const SIDED = /^(?:left|right|(?:margin|padding|border)-(?:left|right)(?:-\w+)?|border-(?:top|bottom)-(?:left|right)-radius|text-align: (?:left|right)|float: \w+|(?:margin|padding): (?!(\S+) (\S+) \S+ \2$)(?:[^\s(]|\([^)]*\))+(?: (?:[^\s(]|\([^)]*\))+){3}$)/;

/** Every declaration of a stylesheet as `selector { declaration`. */
function declarations(css: string): string[] {
  const found: string[] = [];
  for (const [, selector, body] of css.replace(/\/\*[\s\S]*?\*\//g, '').matchAll(/([^{};]+)\{([^{}]*)\}/g)) {
    for (const declaration of body.split(';')) if (declaration.trim()) found.push(`${selector.trim().replace(/\s+/g, ' ')} { ${declaration.trim().replace(/\s+/g, ' ')}`);
  }
  return found;
}

void test('no stylesheet names a side of the window but where it must', () => {
  const sided = (text: string): boolean => SIDED.test(text.slice(text.indexOf('{ ') + 2));
  for (const probe of ['a { left: 0', 'a { margin-right: 1px', 'a { padding: 0 1px 0 2px', 'a { text-align: right']) assert.ok(sided(probe), probe);
  for (const probe of ['a { padding: 0 1px 2px 1px', 'a { inset-inline-start: 0', 'a { text-align: start', 'a { padding: calc(1px + 2px) 0 3px']) assert.ok(!sided(probe), probe);
  for (const file of files(/\.css$/)) {
    const said = declarations(source(file)).filter((text) => sided(text) && !text.startsWith('[dir="rtl"]'));
    const allowed = PHYSICAL[file] ?? [];
    assert.deepEqual(said.filter((text) => !allowed.some(([pattern]) => pattern.test(text))), [], file);
    for (const [pattern] of allowed) assert.ok(said.some((text) => pattern.test(text)), `${file} needs no ${String(pattern)}`);
  }
});

void test('no element\'s own style names a side of the window', () => {
  for (const file of files(/\.(html|ts)$/)) {
    for (const [, style] of source(file).matchAll(/style="([^"]*)"/g)) {
      assert.deepEqual(style.split(';').map((text) => text.trim().replace(/\s+/g, ' ')).filter((text) => SIDED.test(text)), [], file);
    }
  }
});

void test('what is for right to left alone reaches no other page, and every page has it', () => {
  for (const file of files(/\.css$/)) {
    for (const [rule] of source(file).replace(/\/\*[\s\S]*?\*\//g, '').matchAll(/[^{};]+(?=\{)/g)) {
      if (rule.trim().startsWith('@')) continue;
      const selectors = rule.split(/,(?![^(]*\))/).map((selector) => selector.trim());
      const alone = selectors.filter((selector) => selector.startsWith('[dir="rtl"]'));
      if (file.endsWith('rtl.css')) assert.equal(alone.length, selectors.length, rule);
      else if (alone.length && alone.length < selectors.length) assert.match(rule, /\.tree-toggle\.open i/, `${file} says of every page what it says of a right-to-left one`);
    }
  }
  const reaches = (file: string): boolean => file.endsWith('ui/css/rtl.css')
    || [...source(file).matchAll(/@import "([^"]+)"/g)].some(([, next]) => reaches(path.join(path.dirname(file), next)));
  for (const page of files(/\.html$/)) {
    const sheets = [...source(page).matchAll(/<link rel="stylesheet" href="([^"]+)"/g)].map(([, sheet]) => sheet).filter((sheet) => !sheet.includes('vendor/'));
    if (sheets.length) assert.ok(sheets.some((sheet) => reaches(path.join(path.dirname(page), sheet))), page);
  }
});
