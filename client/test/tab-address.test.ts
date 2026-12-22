/**
 * The addresses the shells open tabs at: a session's stays on its origin and a
 * page's link opens only over HTTP(S), whatever the served page hands over.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { sessionAddress, webAddress } from '../src/lib/tab-address.ts';

const ID = '0f8fad5b-d9cb-469f-a165-70867728950e';

void test('a session opens at its path on the session port', () => {
  assert.equal(sessionAddress('10.0.0.5', 8443, ID, `/${ID}/?access_token=t`, null), `https://10.0.0.5:8443/${ID}/?access_token=t`);
  assert.equal(sessionAddress('10.0.0.5', '8443', ID, `/room/${ID}?access_token=t&token=c`, ''), `https://10.0.0.5:8443/room/${ID}?access_token=t&token=c`);
  assert.equal(sessionAddress('[::1]', 8443, ID, `/${ID}/`, null), `https://[::1]:8443/${ID}/`);
});

void test('a session on its own origin opens under its id', () => {
  assert.equal(sessionAddress('10.0.0.5', 8443, ID, `/${ID}/?access_token=t`, '*.sessions.example.org'), `https://${ID}.sessions.example.org:8443/${ID}/?access_token=t`);
});

void test('a session opens on the one name sessions share', () => {
  assert.equal(sessionAddress('10.0.0.5', 8443, ID, `/${ID}/?access_token=t`, 'sessions.example.org'), `https://sessions.example.org:8443/${ID}/?access_token=t`);
});

void test('a session path that would leave the origin is refused', () => {
  for (const path of ['@evil.example:9443/x', '//evil.example/x', '/\\evil.example/x', 'evil', 'https://evil.example/', '']) {
    let opened: string;
    try {
      opened = sessionAddress('10.0.0.5', 8443, ID, path, null);
    } catch {
      continue;
    }
    assert.equal(new URL(opened).origin, 'https://10.0.0.5:8443', `${path} -> ${opened}`);
  }
  assert.throws(() => sessionAddress('10.0.0.5', 8443, ID, '@evil.example:9443/x', null));
});

void test('a session id that is not one is refused where it names the origin', () => {
  for (const id of ['evil.example/#', 'evil.example:1@x', `${ID}.evil.example/`, '']) {
    assert.throws(() => sessionAddress('10.0.0.5', 8443, id, `/${ID}/`, '*.sessions.example.org'), id);
  }
});

void test('a page link opens over HTTP(S) only', () => {
  assert.equal(webAddress('https://example.org/a?b'), 'https://example.org/a?b');
  assert.equal(webAddress('http://10.0.0.5:8000/ui/'), 'http://10.0.0.5:8000/ui/');
  for (const url of ['file:///etc/passwd', 'chrome://settings/', 'view-source:https://example.org/', 'javascript:alert(1)', 'foo://bar/baz', 'data:text/html,x', '/relative']) {
    assert.throws(() => webAddress(url), url);
  }
});

void test('a session opens nowhere without a configured server', () => {
  assert.throws(() => sessionAddress(undefined, 8443, ID, `/${ID}/`, null));
  assert.throws(() => sessionAddress('10.0.0.5', '', ID, `/${ID}/`, null));
});
