/**
 * An application key as it is pasted: with the line breaks of the message it
 * came in, and for a server at any kind of address.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { addressHost, parseAddress, splitKey } from '../src/lib/app-key.ts';

void test('a key broken over lines is the key', () => {
  assert.deepEqual(splitKey(' ssk_aa_bb\r\ncc@seal.example.org:8443\n'), { key: 'ssk_aa_bbcc', address: 'seal.example.org:8443' });
  assert.deepEqual(splitKey('ssk_aa_bb'), { key: 'ssk_aa_bb', address: '' });
});

void test('an address can be asked at as it was split', () => {
  for (const [typed, origin] of [
    ['seal.example.org', 'https://seal.example.org'],
    ['https://seal.example.org:8443/ui/', 'https://seal.example.org:8443'],
    ['192.0.2.7:8443', 'https://192.0.2.7:8443'],
    ['[2001:db8::7]:8443', 'https://[2001:db8::7]:8443'],
    ['2001:db8::7', 'https://[2001:db8::7]'],
  ]) {
    const parsed = parseAddress(typed);
    assert.ok(parsed, typed);
    assert.equal(new URL(`https://${parsed.host}:${parsed.port}`).origin, origin);
  }
  for (const typed of ['', 'seal.example.org:port', ':8443']) assert.equal(parseAddress(typed), null, typed);
});

void test('a key file may name its server by a bare IPv6 address', () => {
  assert.deepEqual(['2001:db8::7', '[2001:db8::7]', 'seal.example.org'].map(addressHost), ['[2001:db8::7]', '[2001:db8::7]', 'seal.example.org']);
});
