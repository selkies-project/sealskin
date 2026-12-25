/**
 * The upload page says so when its file could not be handed over, and takes
 * another file in place of the one picked.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { Stand, settle, standPage } from './stand-page.ts';

void test('a file that could not be handed over is said to be, and another can take its place', async () => {
  const { element } = standPage('upload.html', {}, ['setContext']);
  let toasts = 0;
  const picks: Stand[] = [];
  Object.assign(document.body, { appendChild() { toasts += 1; } });
  Object.assign(Stand.prototype, { append() {}, click(this: Stand) { picks.push(this); } });
  await import('../src/ui/upload.ts');
  await settle();
  const pick = (name: string): void => {
    Object.assign(element('file-input'), { files: [new File(['x'], name)] });
    element('file-input').send('change');
  };
  pick('wrong.txt');
  element('other-file-btn').send('click');
  assert.ok(picks.at(-1) === element('file-input'), 'the button opens the picker');
  pick('right.txt');
  assert.equal(element('selected-filename').textContent, 'right.txt');
  element('confirm-upload-btn').send('click');
  await settle(60);
  assert.equal(toasts, 1);
  assert.equal(element('confirm-upload-btn').disabled, false);
});
