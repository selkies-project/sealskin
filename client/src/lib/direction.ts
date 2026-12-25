/**
 * The writing direction of the languages the pages are translated into, and
 * names of the other direction inside their sentences.
 * @module
 */

/** The languages written from right to left, by their primary subtag. */
const RIGHT_TO_LEFT: ReadonlySet<string> = new Set(['ar', 'fa', 'he', 'ur']);

/**
 * Whether a language is written from right to left.
 * @param lang Its primary subtag, such as `ar`.
 * @returns Whether it is.
 */
export const isRightToLeft = (lang: string): boolean => RIGHT_TO_LEFT.has(lang);

/**
 * Mark the page as in a language: a screen reader's voice, the font, how words break, and the side lines start on.
 * @param lang The language's primary subtag.
 */
export function markLanguage(lang: string): void {
  if (typeof document === 'undefined' || !document.documentElement) return;
  document.documentElement.lang = lang;
  document.documentElement.dir = isRightToLeft(lang) ? 'rtl' : 'ltr';
}

const FIRST_STRONG_ISOLATE = '\u2068';
const POP_ISOLATE = '\u2069';

/**
 * A value as it goes into a right-to-left sentence: one with Latin letters is
 * set apart, or the sentence would pull its dots, brackets, and slashes to its
 * wrong end and join it to a Latin word beside it.
 * @param value What fills a placeholder.
 * @returns The value, between the marks of an isolate where it needs them.
 */
export const isolated = (value: string): string => (/[A-Za-z]/.test(value) ? FIRST_STRONG_ISOLATE + value + POP_ISOLATE : value);

/**
 * A translated string as data: a name to be kept has no marks of the sentence it was made as.
 * @param text The string.
 * @returns The string without the marks `isolated` sets.
 */
export const withoutIsolates = (text: string): string => text.replace(/[\u2068\u2069]/g, '');
