/**
 * Translation runtime for the served pages and the shells.
 *
 * Language files are emitted by the build as ES modules, one per language,
 * each exporting its dictionary already deep-merged over English. The build
 * injects `__I18N_FILES__`, a map from language code to the emitted path
 * relative to the page, so a page imports exactly one:
 *
 *   import { loadTranslator, applyTranslations } from '../lib/i18n.ts';
 *   const t = await loadTranslator(navigator.language);
 *   applyTranslations(document.body, t);
 * @module
 */

import { localeOf } from './locale.ts';
import { isRecord, isTag, type Fields } from './narrow.ts';

/**
 * A language's strings as `t` names them: the string at a dotted key, with
 * its `{name}` placeholders filled from `variables`, or the key itself where
 * the dictionary has none.
 */
export type Translator = (key: string, variables?: Record<string, unknown>) => string;

const FILES: Record<string, string> = typeof __I18N_FILES__ !== 'undefined' ? __I18N_FILES__ : {};
const cache = new Map<string, Promise<Fields>>();

/**
 * The product name `{brand}` stands for in the strings: the `application-name`
 * meta a served page carries (`app.branding`), or SealSkin in a shell's own pages.
 */
export const BRAND: string = (typeof document !== 'undefined' && document.querySelector('meta[name="application-name"]')?.getAttribute('content')) || 'SealSkin';

/**
 * Reduce a locale to a supported language code.
 * @param locale A locale such as `pt-BR`, `en_US`, or `fil`.
 * @returns A key of the emitted language files, `en` if unknown.
 */
function resolveLanguage(locale: string): string {
  const base = localeOf(locale)?.language ?? 'en';
  return Object.prototype.hasOwnProperty.call(FILES, base) ? base : 'en';
}

function lookup(dict: Fields, key: string): unknown {
  return key.split('.').reduce<unknown>((obj, k) => (isRecord(obj) && obj[k] !== undefined) ? obj[k] : undefined, dict);
}

/**
 * What a key names, as the string its caller draws. Nearly every key names a
 * string. One that names a block of the dictionary, a list of lines or a
 * whole namespace, is handed back as it is, for the page that asked for it
 * by that key to read as the block it knows it to be; nothing here can tell
 * which a caller meant, so this is where such a block passes as the
 * translator's string.
 * @param block What the dictionary holds at the key.
 * @returns The same value, typed as the translator's answer.
 */
function asTranslated(block: unknown): string;
function asTranslated(block: unknown): unknown {
  return block;
}

/**
 * Build the `t` function over one dictionary: `{count, plural, one {..} other {..}}`
 * with the categories the language has (`few` and `many` in Russian, for one),
 * `#` standing for the count, then `{name}` substitution.
 * @param dict The language's strings.
 * @param lang The language, whose plural rules pick the category.
 * @returns The translator.
 */
function makeT(dict: Fields, lang?: string): Translator {
  let pluralRules: Intl.PluralRules | null = null;
  try {
    pluralRules = new Intl.PluralRules(lang || 'en');
  } catch (e) { /* an unknown language tag: one and other */ }
  return (key, variables = {}) => {
    const value = lookup(dict, key);
    if (value === undefined) {
      console.warn(`Translation key not found: ${key}`);
      return key;
    }
    if (typeof value !== 'string') {
      return asTranslated(value);
    }
    let processedText = value.replace(/\{(\w+),\s*plural,((?:[^{}]|\{(?:[^{}]|\{[^{}]*\})*\})*)\}/g, (match: string, varName: string, rulesStr: string) => {
      if (!Object.prototype.hasOwnProperty.call(variables, varName)) return match;
      const count = variables[varName];
      const rules: Record<string, string | undefined> = {};
      const ruleRegex = /\b(\w+)\s*\{((?:[^{}]|{[^{}]*})*)\}/g;
      let ruleMatch: RegExpExecArray | null;
      while ((ruleMatch = ruleRegex.exec(rulesStr)) !== null) {
        rules[ruleMatch[1]] = ruleMatch[2];
      }
      const category = pluralRules ? pluralRules.select(Number(count)) : 'other';
      let chosen = rules[category];
      // A `one` that spells its number out is for 1 alone, whatever else the language counts as one.
      if (category === 'one' && count !== 1 && chosen !== undefined && !/#|\{/.test(chosen)) chosen = undefined;
      chosen = chosen ?? (count === 1 ? rules.one : undefined) ?? rules.other ?? rules.many;
      return chosen === undefined ? match : chosen.replace(/#/g, String(count));
    });
    const filled: Record<string, unknown> = { brand: BRAND, ...variables };
    for (const placeholder in filled) {
      const regex = new RegExp(`\\{${placeholder}\\}`, 'g');
      const substitution = String(filled[placeholder]);
      processedText = processedText.replace(regex, () => substitution);
    }
    return processedText;
  };
}

async function importLanguage(lang: string): Promise<Fields> {
  const cached = cache.get(lang);
  if (cached) return cached;
  const rel = FILES[lang];
  if (!rel) throw new Error(`No translation file for '${lang}'`);
  const url = new URL(rel, document.baseURI);
  const promise = import(url.href).then((module: unknown) => {
    const dict = isRecord(module) ? module.default : undefined;
    if (!isRecord(dict)) throw new Error(`No translations in ${url.href}`);
    return dict;
  });
  cache.set(lang, promise);
  return promise;
}

/** Say which language the page is in, which decides the voice of a screen reader, the font and how words break. */
function markLanguage(lang: string): void {
  if (typeof document !== 'undefined' && document.documentElement) document.documentElement.lang = lang;
}

/**
 * Load the dictionary for a locale and return its `t` function, the page marked as in its language.
 *
 * Unknown locales and files that fail to load fall back to English; if
 * English itself cannot be loaded the returned `t` echoes keys so the page
 * still renders.
 * @param locale The locale to translate into.
 * @returns The translator.
 */
export async function loadTranslator(locale: string): Promise<Translator> {
  const lang = resolveLanguage(locale);
  try {
    const dict = await importLanguage(lang);
    markLanguage(lang);
    return makeT(dict, lang);
  } catch (e) {
    console.error(e);
    if (lang !== 'en') {
      try {
        return makeT(await importLanguage('en'), 'en');
      } catch (e2) {
        console.error(e2);
      }
    }
    return makeT({});
  }
}

/** Whether an element shows a tooltip, as every HTML element does from its `title`. */
function hasTitle(el: Element): el is HTMLElement {
  return 'title' in el;
}

/**
 * Apply `data-i18n`, `data-i18n-placeholder`, `data-i18n-title`, and `data-i18n-aria-label` attributes.
 * @param scope Element or document to translate.
 * @param t Translator from `loadTranslator`.
 * @param opts `html` writes a `data-i18n` string as markup.
 */
export function applyTranslations(scope: ParentNode, t: Translator, { html = false }: { html?: boolean } = {}): void {
  scope.querySelectorAll('[data-i18n]').forEach((el) => {
    const value = t(el.getAttribute('data-i18n') ?? '');
    if (html) el.innerHTML = value; else el.textContent = value;
  });
  scope.querySelectorAll('[data-i18n-placeholder]').forEach((el) => {
    const value = t(el.getAttribute('data-i18n-placeholder') ?? '');
    if (isTag(el, 'input') || isTag(el, 'textarea')) el.placeholder = value;
  });
  scope.querySelectorAll('[data-i18n-title]').forEach((el) => {
    const value = t(el.getAttribute('data-i18n-title') ?? '');
    if (hasTitle(el)) el.title = value;
  });
  scope.querySelectorAll('[data-i18n-aria-label]').forEach((el) => {
    el.setAttribute('aria-label', t(el.getAttribute('data-i18n-aria-label') ?? ''));
  });
}
