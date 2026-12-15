/**
 * What holds a recording to an answer (`lib/match.ts`), checked on its own:
 * a suite whose comparison let a difference through would pass against any
 * server.
 * @module
 */

import assert from 'node:assert/strict';
import { test } from 'node:test';

import { at, differences, kindOf, masked, merge } from './lib/match.ts';

const UUID = '0b0e7c1e-6d0f-4c58-9b55-2f5f0c8f6a11';

void test('an answer equal to its recording holds', () => {
  const answer = { status: 200, body: { name: 'a', list: [1, { deep: null }], flag: false } };
  assert.deepEqual(differences(structuredClone(answer), answer), []);
});

void test('a changed value, a missing key, an extra key, and a longer list are each a difference', () => {
  const expected = { status: 200, body: { detail: 'Not found.', list: [1, 2], kept: true } };
  assert.deepEqual(differences(expected, { status: 404, body: { detail: 'Not found.', list: [1, 2], kept: true } }), ['/status: expected 200, got 404']);
  assert.deepEqual(differences(expected, { status: 200, body: { detail: 'Not found', list: [1, 2], kept: true } }), ['/body/detail: expected "Not found.", got "Not found"']);
  assert.deepEqual(differences(expected, { status: 200, body: { detail: 'Not found.', list: [1, 2] } }), ['/body/kept: missing']);
  assert.deepEqual(differences(expected, { status: 200, body: { detail: 'Not found.', list: [1, 2], kept: true, more: 1 } }), ['/body/more: not expected, got 1']);
  assert.deepEqual(differences(expected, { status: 200, body: { detail: 'Not found.', list: [1, 2, 3], kept: true } }), ['/body/list: expected 2 item(s), got 3']);
  assert.deepEqual(differences({ a: null }, { a: 0 }), ['/a: expected null, got 0']);
  assert.deepEqual(differences({ a: [] }, { a: {} }), ['/a: expected a list, got {}']);
  assert.deepEqual(differences({ a: {} }, { a: [] }), ['/a: expected an object, got []']);
});

void test('a matcher takes a value of its form and no other', () => {
  assert.deepEqual(differences({ id: '<<uuid>>', at: '<<time>>', n: '<<number>>' }, { id: UUID, at: Date.now() / 1000, n: 3 }), []);
  assert.deepEqual(differences({ id: '<<uuid>>' }, { id: 'not-an-id' }), ['/id: expected <<uuid>>, got "not-an-id"']);
  assert.deepEqual(differences({ at: '<<time>>' }, { at: 12 }), ['/at: expected <<time>>, got 12']);
  assert.deepEqual(differences({ n: '<<number>>' }, { n: '3' }), ['/n: expected <<number>>, got "3"']);
  assert.deepEqual(differences({ any: '<<any>>' }, { any: { whatever: [1] } }), []);
  assert.deepEqual(differences({ any: '<<any>>' }, {}), ['/any: missing']);
  assert.deepEqual(differences({ word: '<<nothing>>' }, { word: '<<nothing>>' }), [], 'a string that names no matcher is a string');
});

void test('two runs become one recording: what both gave is kept, what differs is its matcher', () => {
  const now = Date.now() / 1000;
  const first = { id: UUID, name: 'a', made: now, list: [{ token: `${'q'.repeat(21)}_`, digest: 'ab'.repeat(16) }], n: 1 };
  const second = { id: '7c9e6679-7425-40de-944b-e07fc1f90ae7', name: 'a', made: now + 9, list: [{ token: 'z'.repeat(22), digest: 'cd'.repeat(16) }], n: 2 };
  assert.deepEqual(merge(first, second), { id: '<<uuid>>', name: 'a', made: '<<time>>', list: [{ token: '<<token>>', digest: '<<hex>>' }], n: '<<number>>' });
  assert.equal(kindOf('q'.repeat(22), 'z'.repeat(22)), 'token', 'no padded form has this length');
  assert.equal(kindOf(`${'q'.repeat(23)}+`, 'z'.repeat(24)), 'base64');
  assert.equal(kindOf(`${'q'.repeat(22)}==`, 'z'.repeat(24)), 'base64');
  assert.equal(kindOf('q'.repeat(24), 'z'.repeat(24)), 'opaque', 'letters and digits alone at a padded length show neither alphabet');
  assert.equal(kindOf(`/public/dl/${'q'.repeat(21)}`, `/public/dl/${'z'.repeat(21)}`), 'string', 'a path is no base64');
  assert.deepEqual(differences({ t: '<<opaque>>' }, { t: `${'q'.repeat(21)}-` }), []);
  assert.deepEqual(differences({ t: '<<opaque>>' }, { t: `${'q'.repeat(20)}+=` }), []);
  assert.equal(kindOf(UUID, UUID), 'uuid');
  assert.equal(kindOf('x', 3), 'any');
});

void test('runs that differ in shape are no recording until the part that moves is masked', () => {
  assert.throws(() => merge({ list: [1] }, { list: [1, 2] }), /mask it/);
  assert.throws(() => merge({ a: 1 }, { b: 1 }), /capture the key that moves, or mask the object/);
  assert.throws(() => merge({ a: { b: 1 } }, { a: 'text' }), /mask it/);
  const masks = { '/list': 'any', '/rows/*/id': 'uuid' };
  const one = masked({ list: [1], rows: [{ id: UUID, n: 1 }] }, masks);
  const two = masked({ list: [1, 2], rows: [{ id: 'x', n: 1 }] }, masks);
  assert.deepEqual(merge(one, two), { list: '<<any>>', rows: [{ id: '<<uuid>>', n: 1 }] });
  assert.throws(() => masked({}, { '/a': 'no-such-kind' }), /No matcher named/);
});

void test('a pointer reads the value it names', () => {
  const document = { a: { b: [{ c: 'd' }] } };
  assert.equal(at(document, '/a/b/0/c'), 'd');
  assert.equal(at(document, ''), document);
  assert.equal(at(document, '/a/x/y'), undefined);
});
