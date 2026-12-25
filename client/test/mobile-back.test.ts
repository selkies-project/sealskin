/**
 * The way back in the mobile app: a page's own button and Android's both lead
 * to the launcher, through the host, which keeps count of the page shown.
 * @module
 */
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { test } from 'node:test';

import { fields } from '../src/lib/narrow.ts';
import { settle, Stand, standPage } from './stand-page.ts';

const isPress = (value: unknown): value is (event: object) => void => typeof value === 'function';

void test('the button of the upload page has a name and asks the host for the launcher', async () => {
  const opened: unknown[] = [];
  const buttons: Stand[] = [];
  standPage('upload.html', {
    hello: { shell: 'mobile', platform: 'android', locale: 'en', capabilities: {}, config: null },
    openPage: ({ page }: { page?: unknown }) => { opened.push(page); return {}; },
  });
  const header = new Stand('header');
  Object.assign(header, { insertBefore(button: Stand) { buttons.push(button); } });
  Object.assign(document, { querySelector: () => header });
  Object.assign(globalThis.window, { history: { back() { opened.push('history'); } } });
  await import('../src/ui/upload.ts');
  await settle();
  const { onclick: press, title } = fields(buttons[0]);
  assert.ok(isPress(press));
  press({ preventDefault() {} });
  await settle(30);
  assert.deepEqual(opened, ['popup']);
  assert.equal(title, 'common.back');
});

void test('no page of the app goes back by the history, which the host does not follow', () => {
  for (const page of ['files', 'upload', 'options']) assert.doesNotMatch(fs.readFileSync(new URL(`../src/ui/${page}.ts`, import.meta.url), 'utf8'), /history\.back/);
});
