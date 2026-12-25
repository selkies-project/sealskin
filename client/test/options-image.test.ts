/**
 * The dialog that checks an application's image for an update and pulls it.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { openOptions, openSection } from './options-page.ts';
import { held, settle } from './page-dom.ts';

const app = (id: string): object => ({ id, name: id, image_sha: 'a'.repeat(64), auto_update: false, provider_config: { image: `${id}:1` } });
const page = await openOptions({ '/api/admin/apps/installed': [app('one'), app('two')] });
await openSection(page, 'InstalledApps');
const check = (id: string): string => `POST /api/admin/apps/installed/${id}/check_update`;
const open = (id: string): void => page.get(`.check-update-btn[data-appid="${id}"]`).click();
const modal = page.get('#image-update-modal');

void test('the dialog says what was found for the application it names', async () => {
  const slow = held();
  page.answers[check('one')] = slow.answer;
  page.answers[check('two')] = { current_sha: 'two', update_available: false };
  open('one');
  await settle();
  modal.style.display = 'none';
  open('two');
  await settle();
  slow.give({ current_sha: 'one', update_available: true });
  await settle();
  assert.equal(page.find('#pull-latest-image-btn').length, 0, 'two has no update to pull');
  assert.match(page.get('#image-update-modal-body').textContent, /upToDate/);
});

void test('the Close button a pull ends on closes, and is gone the next time', async () => {
  page.answers[check('one')] = { current_sha: 'one', update_available: true };
  page.answers['POST /api/admin/apps/installed/one/pull_latest'] = { new_sha: 'new' };
  open('one');
  await settle();
  page.get('#pull-latest-image-btn').click();
  await settle();
  page.get('#image-update-modal-footer .close-button').click();
  assert.equal(modal.style.display, 'none');
  open('two');
  assert.equal(page.get('#image-update-modal-footer').children.length, 0);
});
