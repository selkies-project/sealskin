/**
 * The groups the users table shows: the ones the server judges a user by.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { groupsHeld } from '../src/lib/user-groups.ts';

const known = new Map([
  ['staff', { sso_groups: ['employees', '/company/it'] }],
  ['players', { sso_groups: [] }],
  ['guests', {}],
]);

void test('a user the identity provider puts in a group is shown in it', () => {
  assert.deepEqual(groupsHeld([], ['employees'], known), ['staff']);
  assert.deepEqual(groupsHeld([], ['players'], known), ['players']);
});

void test('a group path matches with and without its leading slash', () => {
  assert.deepEqual(groupsHeld([], ['company/it'], known), ['staff']);
  assert.deepEqual(groupsHeld([], [' /players '], known), ['players']);
});

void test('the groups the settings name come first, each once, and only those that exist', () => {
  assert.deepEqual(groupsHeld(['guests', 'gone', 'staff'], ['employees', 'players'], known), ['guests', 'staff', 'players']);
});

void test('a user no group has is in none', () => {
  assert.deepEqual(groupsHeld([], ['', 'unknown'], known), []);
});
