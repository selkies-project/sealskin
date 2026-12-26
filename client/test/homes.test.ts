/**
 * The names of the home directories applications get by themselves.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { autoHomeName } from '../src/lib/homes.ts';

void test('a new user has a home for each application, whatever its name is written in', () => {
  const names = ['그림판', '메모장', 'Калькулятор', '電卓', '그림판 2', '메모장 2'];
  const homes: string[] = [];
  for (const name of names) homes.push(autoHomeName(name, homes));
  assert.equal(new Set(homes).size, names.length);
  for (const home of homes) assert.match(home, /^auto-[a-z0-9-]*-[0-9a-f]{8}$/, 'a name the server takes');
  assert.deepEqual(names.map((name) => autoHomeName(name, homes)), homes, 'the same one the next time');
});

void test('names that differ only in letters a directory cannot have get homes of their own', () => {
  const homes: string[] = [];
  for (const name of ['Café', 'Cafè', 'Caf그']) homes.push(autoHomeName(name, homes));
  assert.equal(new Set(homes).size, 3);
  for (const home of homes) assert.match(home, /^auto-caf-[0-9a-f]{8}$/);
});

void test('a user with the home such applications shared keeps it for all of them', () => {
  assert.equal(autoHomeName('그림판', ['auto-', 'work']), 'auto-');
  assert.equal(autoHomeName('메모장', ['auto-', 'work']), 'auto-');
  assert.equal(autoHomeName('Café', ['auto-caf']), 'auto-caf');
});

void test('an application goes on with its own home when the shared one is made later', () => {
  const own = autoHomeName('그림판', []);
  assert.equal(autoHomeName('그림판', [own, 'auto-']), own);
});

void test('a name in ASCII letters is the home\'s name as before', () => {
  for (const homes of [[], ['auto-gimp-2-10']]) assert.equal(autoHomeName('GIMP 2_10!', homes), 'auto-gimp-2-10');
});
