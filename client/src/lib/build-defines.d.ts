/**
 * The constants `build.mjs` defines in every bundle. A module run from its
 * source, as the tests run them, has none of them, so each is read behind a
 * `typeof` check.
 * @module
 */

/** The target a bundle is built for: `ui`, `extension`, or `mobile`. */
declare const __SHELL_TARGET__: string | undefined;
/** The version of the tree the bundle was built from. */
declare const __UI_VERSION__: string | undefined;
/** The emitted language files by language code, each a path relative to the page. */
declare const __I18N_FILES__: Record<string, string> | undefined;

/**
 * The context menu titles by language code and then by menu, which the build
 * writes from `background.contextMenu` of every language and aliases this
 * name to.
 */
declare module 'sealskin-i18n/context-menu' {
  export const contextMenuTitles: Readonly<Record<string, Readonly<Record<string, string>>>>;
}
