/**
 * The dialogs of the options page, with the keyboard and with a drag.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { openOptions, openSection } from './options-page.ts';
import { Sent, settle } from './page-dom.ts';

const page = await openOptions({ '/api/admin/data': { admins: [], users: [{ username: 'alice', settings: {} }], groups: [] } });
const modal = page.get('#user-edit-modal');
const edit = page.get('#users-table button.warning');
const open = async (): Promise<void> => {
  edit.focus();
  edit.click();
  await settle();
};

void test('a dialog takes the focus, closes on Escape, and gives the focus back', async () => {
  await openSection(page, 'Users');
  await open();
  assert.equal(modal.contains(page.focused()), true);
  page.press('Escape');
  await settle();
  assert.equal(modal.style.display, 'none');
  assert.ok(page.focused() === edit, 'the focus is back on the button');
});

void test('every dialog says what it is, and has a button that closes it', () => {
  for (const dialog of page.find('.modal')) {
    assert.equal(dialog.getAttribute('role'), 'dialog', dialog.id);
    page.get(`#${dialog.id} #${String(dialog.getAttribute('aria-labelledby'))}`);
    page.get(`#${dialog.id} .modal-header button.close-button[aria-label]`);
  }
});

void test('a selection dragged out of a field leaves the dialog open', async () => {
  await open();
  page.get('#editUser-session_hours').dispatchEvent(new Sent('mousedown'));
  // The browser gives the click to what holds both ends of the drag.
  modal.dispatchEvent(new Sent('click'));
  assert.equal(modal.style.display, 'block');
  modal.dispatchEvent(new Sent('mousedown'));
  modal.dispatchEvent(new Sent('click'));
  assert.equal(modal.style.display, 'none');
});
