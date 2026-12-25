/**
 * The collaboration room's camera, microphone, socket and invitations: the
 * page's own code on a stand-in page, with a stand-in socket and devices.
 * @module
 */
import assert from 'node:assert/strict';
import { before, test } from 'node:test';

import { fields, recordsOf } from '../src/lib/narrow.ts';
import { settle, Stand, standPage } from './stand-page.ts';

const { element } = standPage('room/room.html', {});

/** A socket of the page, as the server would hold it. */
class Socket {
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
  /** The connection is lost. */
  lose(): void { this.readyState = 3; this.onclose({ code: 1006 }); }
}
const latest = (): Socket => Socket.all[Socket.all.length - 1];

/** A camera's or microphone's track. */
class Track {
  static all: Track[] = [];
  kind: string;
  readyState = 'live';
  enabled = true;
  constructor(kind: string) { this.kind = kind; Track.all.push(this); }
  stop(): void { this.readyState = 'ended'; }
}
/** What the browser has to offer, and what it was asked for. */
const devices = { camera: true, known: '', asked: [] as unknown[] };
const mediaDevices = {
  getUserMedia(asked: unknown): Promise<object> {
    devices.asked.push(asked);
    const { audio, video } = fields(asked);
    for (const kind of [audio, video]) {
      const wanted = fields(fields(kind).deviceId).exact;
      if (wanted && wanted !== devices.known) return Promise.reject(Object.assign(new Error(''), { name: 'OverconstrainedError' }));
    }
    if (video && !devices.camera) return Promise.reject(Object.assign(new Error('Permission denied'), { name: 'NotAllowedError' }));
    const tracks = [...(audio ? [new Track('audio')] : []), ...(video ? [new Track('video')] : [])];
    const of = (kind: string): Track[] => tracks.filter((track) => track.kind === kind);
    return Promise.resolve({ getTracks: () => tracks, getAudioTracks: () => of('audio'), getVideoTracks: () => of('video') });
  },
  enumerateDevices: () => Promise.resolve([]),
};
const network = { onLine: true };
const windowListeners = new Map<string, () => void>();
const kept = new Map<string, string>([['collab_preferredMicId', 'unplugged']]);
const invite = Object.assign(new Stand('button'), { textContent: 'Collaborator Invite Link', dataset: { permission: 'participant' } });
const node = { connect() {}, disconnect() {} };

before(async () => {
  Object.assign(console, { log() {}, info() {}, warn() {}, error() {} });
  Object.defineProperty(globalThis, 'navigator', { value: Object.assign(network, { language: 'en', mediaDevices, clipboard: { writeText: () => Promise.resolve() } }), configurable: true });
  Object.assign(fields(globalThis).window ?? {}, {
    COLLAB_DATA: { sessionId: 's', userRole: 'controller', userToken: 'me', rules: {}, participantJoinUrl: '/join' },
    history: {}, AudioContext: class {}, matchMedia: () => ({ matches: false, addEventListener() {} }),
    addEventListener(type: string, listener: () => void) { windowListeners.set(type, listener); },
  });
  Object.assign(globalThis, {
    WebSocket: Socket,
    MutationObserver: class { observe() {} },
    OffscreenCanvas: class { getContext() { return null; } },
    localStorage: { getItem: (key: string) => kept.get(key) ?? null, setItem: (key: string, value: string) => kept.set(key, value) },
    requestAnimationFrame: () => 1, cancelAnimationFrame() {},
    // Without WebCodecs the page sends the microphone as it is, which needs little of a browser.
    AudioContext: class { state = 'running'; destination = node; createMediaStreamSource() { return node; } createAnalyser() { return node; } createScriptProcessor() { return node; } close() { return Promise.resolve(); } },
  });
  Object.assign(fields(globalThis).window ?? {}, { AudioContext: fields(globalThis).AudioContext });
  element('invite-tile').inside.set('.invite-copy', [invite]);
  // By an address made here: the room is built with typings of its own, which the tests are not.
  await import(new URL('../src/ui/room/room.ts', import.meta.url).href);
  const page: unknown = document;
  if (page instanceof Stand) page.send('DOMContentLoaded');
  latest().open();
  await settle(20);
});

const told = (action: string): unknown[] => recordsOf(latest().sent).filter((message) => message.action === action).map(({ state }) => state);
const live = (): number => Track.all.filter(({ readyState }) => readyState === 'live').length;

void test('a microphone chosen once and unplugged since gives way to the one there is', async () => {
  devices.camera = false;
  element('toggle-mic-btn').send('click');
  await settle(20);
  assert.deepEqual(told('audio_state'), [true]);
});

void test('the camera is asked for again where the room was joined without one', async () => {
  devices.camera = true;
  element('toggle-video-btn').send('click');
  await settle(20);
  assert.deepEqual(told('video_state'), [true]);
});

void test('looking at the settings leaves no camera or microphone running', async () => {
  const running = live();
  element('settings-btn').send('click');
  await settle(20);
  assert.equal(live(), running);
});

void test('a room reconnected to is told that camera and microphone are on', async () => {
  latest().lose();
  await settle(1100);
  assert.equal(Socket.all.length, 2);
  latest().open();
  await settle(20);
  assert.deepEqual([told('audio_state'), told('video_state')], [[true], [true]]);
});

void test('a network that is away uses up no attempt, and the room is back with it', () => {
  network.onLine = false;
  const sockets = Socket.all.length;
  for (let round = 0; round < 20; round++) {
    latest().lose();
    windowListeners.get('online')?.();
  }
  network.onLine = true;
  assert.equal(Socket.all.length, sockets + 20);
});

void test('the room says with the buttons whether camera and microphone are on, and closes its settings on Escape', () => {
  for (const id of ['toggle-mic-btn', 'toggle-video-btn']) assert.equal(element(id).attributes.get('aria-pressed'), 'true', id);
  element('settings-btn').focus();
  element('settings-btn').send('click');
  assert.equal(element('settings-modal-overlay').classes.has('hidden'), false);
  const page: unknown = document;
  if (page instanceof Stand) page.send('keydown', page, { key: 'Escape' });
  assert.equal(element('settings-modal-overlay').classes.has('hidden'), true);
  assert.ok(Stand.focused === element('settings-btn'), 'the focus is back on the button');
});

void test('Escape closes the start menu from the button that opened it and from within', () => {
  const [button, menu] = [element('start-menu-btn'), element('start-menu-modal')];
  for (const from of [button, menu]) {
    menu.classes.delete('hidden');
    from.send('keydown', from, { key: 'Escape' });
    assert.ok(menu.classes.has('hidden'));
    assert.ok(Stand.focused === button);
  }
});

void test('an invitation copied twice keeps the name of its button', async () => {
  invite.send('click');
  await settle(20);
  assert.notEqual(invite.textContent, 'Collaborator Invite Link');
  invite.send('click');
  await settle(1300);
  assert.equal(invite.textContent, 'Collaborator Invite Link');
});
