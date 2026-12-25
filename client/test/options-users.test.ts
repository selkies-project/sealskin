/**
 * The dialogs of one user, opened for another before the first has answered.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { openOptions, openSection } from './options-page.ts';
import { held, settle } from './page-dom.ts';

const user = (username: string): object => ({ username, public_key: '', settings: { persistent_storage: true } });
const page = await openOptions({
  '/api/admin/data': { admins: [], users: [user('alice'), user('bob')], groups: [] },
  '/api/admin/users/bob/keys': [{ id: 'k-bob', name: 'Phone of Bob', state: 'active' }],
  '/api/admin/users/bob/homedirs': { home_dirs: ['bobs'] },
});
await openSection(page, 'Users');
const button = (username: string, action: string): void => page.get(`#users-table button${action}[data-username="${username}"]`).click();

void test('the keys in the dialog are those of the user it names', async () => {
  const slow = held();
  page.answers['/api/admin/users/alice/keys'] = slow.answer;
  button('alice', '[data-action="keys"]');
  await settle();
  button('bob', '[data-action="keys"]');
  await settle();
  slow.give([{ id: 'k-alice', name: 'Phone of Alice', state: 'active' }]);
  await settle();
  assert.equal(page.get('#user-keys-modal').dataset.username, 'bob');
  assert.deepEqual(page.find('#user-keys-table [data-keyid]').map((key) => key.dataset.keyid), ['k-bob']);
});

void test('a key revoked late does not take the place of the next user’s', async () => {
  const list = [{ id: 'k-alice', name: 'Phone of Alice', state: 'active' }];
  page.answers['/api/admin/users/alice/keys'] = list;
  button('alice', '[data-action="keys"]');
  await settle();
  const revoked = held();
  page.answers['DELETE /api/admin/users/alice/keys/k-alice'] = revoked.answer;
  page.get('#user-keys-table [data-keyid="k-alice"]').click();
  await settle();
  const slow = held();
  page.answers['/api/admin/users/bob/keys'] = slow.answer;
  button('bob', '[data-action="keys"]');
  await settle();
  revoked.give(null);
  await settle();
  slow.give([{ id: 'k-bob', name: 'Phone of Bob', state: 'active' }]);
  await settle();
  assert.equal(page.get('#user-keys-modal').dataset.username, 'bob');
});

void test('keys that cannot be read do not open the dialog on the last user’s', async () => {
  page.get('#user-keys-modal').style.display = 'none';
  page.answers['/api/admin/users/alice/keys'] = () => { throw new Error('unreachable'); };
  button('alice', '[data-action="keys"]');
  await settle();
  assert.equal(page.get('#user-keys-modal').style.display, 'none');
});

void test('the homes in the dialog are those of the user it names', async () => {
  const slow = held();
  page.answers['/api/admin/users/alice/homedirs'] = slow.answer;
  button('alice', '.secondary:not([data-action])');
  await settle();
  button('bob', '.secondary:not([data-action])');
  await settle();
  slow.give({ home_dirs: ['alices'] });
  await settle();
  assert.deepEqual(page.find('#user-homedirs-table [data-homedir-name]').map((home) => home.dataset.homedirName), ['bobs']);
});

void test('a save that is answered late leaves the dialog of the next user open', async () => {
  const slow = held();
  page.answers['PUT /api/admin/users/alice'] = slow.answer;
  button('alice', '.warning');
  page.get('#user-edit-form button[type="submit"]').click();
  await settle();
  page.get('#user-edit-modal .close-button').click();
  button('bob', '.warning');
  slow.give({});
  await settle();
  assert.equal(page.get('#editUsername').value, 'bob');
  assert.equal(page.get('#user-edit-modal').style.display, 'block');
  page.answers['PUT /api/admin/users/bob'] = {};
  page.get('#user-edit-form button[type="submit"]').click();
  await settle();
  assert.equal(page.get('#user-edit-modal').style.display, 'none', 'its own save closes it');
});
