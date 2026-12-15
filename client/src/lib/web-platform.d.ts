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

interface Window {
  /** WebKit's name for `AudioContext`, where it has no other. */
  readonly webkitAudioContext?: typeof AudioContext;
}

/** A track's frames as a stream: mediacapture-transform's processor. */
interface MediaStreamTrackProcessor<T> {
  readonly readable: ReadableStream<T>;
}

/**
 * The processor on a page: Chromium's alone, for audio and video, where the
 * standard has it in a dedicated worker only.
 */
declare const MediaStreamTrackProcessor: {
  new (init: { track: MediaStreamTrack }): MediaStreamTrackProcessor<VideoFrame | AudioData>;
} | undefined;

/** A track fed with frames written to it: Chromium's generator, which is a track rather than having one. */
interface MediaStreamTrackGenerator extends MediaStreamTrack {
  readonly writable: WritableStream<VideoFrame>;
}

declare const MediaStreamTrackGenerator: {
  new (init: { kind: 'video' }): MediaStreamTrackGenerator;
} | undefined;

/** The Keyboard Lock API's half of the keyboard: which keys the page takes from the system. */
interface Keyboard {
  lock?(keyCodes?: string[]): Promise<void>;
  unlock?(): void;
}

/** The Audio Session API: what kind of audio a page plays and records, which WebKit sets the device's routing by. */
interface AudioSession {
  type: string;
}

interface Navigator {
  readonly keyboard?: Keyboard;
  readonly audioSession?: AudioSession;
}
