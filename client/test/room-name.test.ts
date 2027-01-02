/**
 * The collaboration room for a guest whose name the server settles.
 * @module
 */
import assert from 'node:assert/strict';
import { before, test } from 'node:test';

import { latest, openRoom, room } from './room-stand.ts';
import { settle } from './stand-page.ts';

const { element } = room;

before(() => openRoom({ sessionId: 's', userRole: 'viewer', userToken: 'kim', userPermission: 'participant', rules: {} }));

void test('a guest goes by the name the server took', async () => {
  latest().open();
  element('username-input').value = 'Kim';
  element('username-form').send('submit');
  await settle(20);
  latest().say({ type: 'state_update', viewers: [{ token: 'kim', username: 'Kim (2)', permission: 'participant', online: true }] });
  assert.equal(element('local-user-container').querySelector('.username').textContent, 'Kim (2)');
});
