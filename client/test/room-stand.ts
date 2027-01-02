/**
 * The collaboration room's page on a stand-in page, with a stand-in socket
 * and no camera or microphone, as `room-name.test.ts` opens it.
 * @module
 */
import { fields } from '../src/lib/narrow.ts';
import { settle, Stand, standPage } from './stand-page.ts';

/** The page's elements, and the addresses its buttons copied. */
export const room = { element: standPage('room/room.html', {}).element, copied: [] as string[] };

/** A socket of the page, as the server would hold it. */
export class Socket {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSING = 2;
  static readonly CLOSED = 3;
  static all: Socket[] = [];
  readyState = 0;
  sent: unknown[] = [];
  onopen = (): void => {};
  onmessage: (event: object) => void = () => {};
  onclose: (event: object) => void = () => {};
  constructor() { Socket.all.push(this); }
  send(data: unknown): void { if (typeof data === 'string') this.sent.push(JSON.parse(data)); }
  close(): void { this.readyState = 3; }
  /** The connection is made. */
  open(): void { this.readyState = 1; this.onopen(); }
  /** The server says something. */
  say(message: object): void { this.onmessage({ data: JSON.stringify(message) }); }
  /** The server closes it. */
  end(code: number): void { this.readyState = 3; this.onclose({ code }); }
  /** The connection is lost. */
  lose(): void { this.end(1006); }
}

/** The socket the page opened last. */
export const latest = (): Socket => Socket.all[Socket.all.length - 1];

/**
 * Open the page for a visitor.
 * @param visitor What the server puts on it.
 */
export async function openRoom(visitor: object): Promise<void> {
  Object.assign(console, { log() {}, info() {}, warn() {}, error() {} });
  const refused = (): Promise<never> => Promise.reject(Object.assign(new Error('Permission denied'), { name: 'NotAllowedError' }));
  const clipboard = { writeText: (text: string) => { room.copied.push(text); return Promise.resolve(); } };
  Object.defineProperty(globalThis, 'navigator', { value: { onLine: true, language: 'en', mediaDevices: { getUserMedia: refused }, clipboard }, configurable: true });
  const kept = new Map<string, string>();
  Object.assign(fields(globalThis).window ?? {}, { COLLAB_DATA: visitor, history: {}, matchMedia: () => ({ matches: false, addEventListener() {} }), addEventListener() {} });
  Object.assign(globalThis, {
    WebSocket: Socket,
    MutationObserver: class { observe() {} },
    OffscreenCanvas: class { getContext() { return null; } },
    localStorage: { getItem: (key: string) => kept.get(key) ?? null, setItem: (key: string, value: string) => kept.set(key, value) },
    requestAnimationFrame: () => 1, cancelAnimationFrame() {},
  });
  // By an address made here: the room is built with typings of its own, which the tests are not.
  await import(new URL('../src/ui/room/room.ts', import.meta.url).href);
  const page: unknown = document;
  if (page instanceof Stand) page.send('DOMContentLoaded');
  await settle(20);
}
