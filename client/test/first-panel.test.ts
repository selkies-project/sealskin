/**
 * Who the web app tells to wait for an administrator, and who it asks for
 * root's key.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { asksRootKey, onlyWaits } from '../src/lib/first-panel.ts';

void test('a held user a proxy signs in reaches the root key field by #root alone', () => {
  const held = { via: 'proxy', held: true };
  assert.equal(onlyWaits(held, '#root'), false);
  assert.equal(asksRootKey(held, '#root'), true);
  for (const hash of ['', '#', '#rooted']) {
    assert.equal(onlyWaits(held, hash), true);
    assert.equal(asksRootKey(held, hash), false);
  }
});

void test('a held user of an identity provider waits on every address, and has a sign-out', () => {
  for (const via of ['oidc', 'saml']) {
    for (const hash of ['', '#root']) {
      assert.equal(onlyWaits({ via, held: true }, hash), true);
      assert.equal(asksRootKey({ via, held: true }, hash), false);
    }
  }
});

void test('no one else waits', () => {
  assert.equal(onlyWaits({ via: 'proxy', held: false }, ''), false);
  assert.equal(asksRootKey({ via: 'proxy', held: false }, '#root'), true);
  assert.equal(onlyWaits(null, '#root'), false);
  assert.equal(asksRootKey(null, '#root'), false);
});
