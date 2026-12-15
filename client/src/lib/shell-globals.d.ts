/**
 * What the shells' runtimes put on the page that the DOM typings do not
 * carry: the extension API of Chrome and Firefox, as far as the lib modules
 * reach it, and Capacitor's bridge in the mobile app. Each is absent
 * elsewhere, so the modules ask for it by `typeof` before they use it.
 * @module
 */

/** The extension API, where the page is an extension's. */
declare const chrome: {
  runtime: {
    /** The extension's id; absent on a page that is no extension's. */
    id?: string;
    /** The address of a file of the extension. */
    getURL(path: string): string;
  };
};

interface Window {
  /** Capacitor's bridge, in the mobile app's WebView. */
  Capacitor?: {
    getPlatform?: () => string;
  };
}
