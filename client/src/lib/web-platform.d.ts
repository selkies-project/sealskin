/**
 * What browsers offer that the ES2022 and DOM typings do not carry: newer
 * than some engines a page runs in, so the modules ask for each before they
 * use it.
 * @module
 */

interface Uint8ArrayConstructor {
  /** The bytes of a base64 text. */
  fromBase64?(text: string): Uint8Array<ArrayBuffer>;
}

/** What the system opens an installed web app with. */
interface LaunchParams {
  readonly files: readonly FileSystemFileHandle[];
}

/** Where an installed web app takes what the system opens it with. */
interface LaunchQueue {
  setConsumer(consumer: (params: LaunchParams) => unknown): void;
}

interface Window {
  /** The manifest's file handlers, in an installed web app. */
  readonly launchQueue?: LaunchQueue;
}
