/**
 * The web app's own dialogs hold the focus while they are open and give it
 * back, over a frame whose page focuses a field as it loads.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { overlays } from '../src/lib/overlay.ts';

let blurred: () => void = () => {};

/** As much of an element as a dialog asks of one. */
class Part {
  hidden = false;
  inert = false;
  isConnected = true;
  focus(): void { Object.assign(globalThis.document, { activeElement: this }); }
}
const body = new Part();
Object.assign(globalThis, { HTMLElement: Part, document: { body, activeElement: body }, window: { addEventListener(_type: string, listener: () => void) { blurred = listener; } } });

/** A stand-in as the element it stands for. */
function as(part: Part): HTMLElement;
function as(part: unknown): unknown { return part; }

void test('the focus stays in an open dialog and goes back to what opened it', async () => {
  const [rail, frame, dialog, first, avatar] = Array.from({ length: 5 }, () => new Part());
  dialog.hidden = true;
  const { open, close, dismiss } = overlays([as(rail), as(frame)], as(frame));
  avatar.focus();
  open(as(dialog), as(first));
  assert.deepEqual([dialog.hidden, rail.inert, frame.inert, document.activeElement === as(first)], [false, true, true, true]);
  frame.focus();
  blurred();
  await new Promise((resolve) => { setTimeout(resolve); });
  assert.ok(document.activeElement === as(first), 'the page that loaded does not keep it');
  close(as(dialog));
  assert.deepEqual([dialog.hidden, rail.inert, frame.inert, document.activeElement === as(avatar)], [true, false, false, true]);
  frame.focus();
  blurred();
  await new Promise((resolve) => { setTimeout(resolve); });
  assert.ok(document.activeElement === as(frame), 'nothing is open');

  body.focus();
  open(as(dialog), as(first));
  dismiss();
  assert.ok(dialog.hidden && document.activeElement === as(frame), 'nothing had it before');

  avatar.focus();
  open(as(dialog), as(first));
  avatar.isConnected = false;
  dismiss();
  assert.ok(document.activeElement === as(frame), 'what had it before is gone');
});
