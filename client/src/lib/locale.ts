/**
 * Reading the locales browsers and shells report.
 * @module
 */

/**
 * A locale, its language under the name in use today (`fil` for `tl`, `he` for `iw`).
 * @param tag A locale such as `pt-BR`, `en_US`, or `zh-Hant-TW`.
 * @returns The locale, or null for none.
 */
export function localeOf(tag: string): Intl.Locale | null {
  // Chrome under the C locale says `en-US@posix`.
  const [known] = /^[\w-]*/.exec(tag) ?? [''];
  try {
    return new Intl.Locale(known.replaceAll('_', '-'));
  } catch (e) {
    return null;
  }
}
