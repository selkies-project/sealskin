/**
 * An application's own address, `/app/<id>/`, and the origin its session
 * opens on.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { settle, standPage } from './stand-page.ts';

// The stand-in host serves no language file, so the page says its keys.
Object.assign(console, { error() {}, warn() {} });

const ID = '568bdf47-ce20-4fc4-88ff-8aeeffc97722';

/** Open the address on a server, and say where the page went and what it asked for. */
async function visit(name: string, status: object, sessions: object[], reached: (url: string) => boolean): Promise<{ went: string[]; asked: string[]; said: string }> {
  const { element } = standPage('open.html', {});
  const went: string[] = [];
  const asked: string[] = [];
  const answers: Record<string, unknown> = {
    '/api/admin/status': { settings: {}, ...status },
    '/api/applications': [{ id: 'paint', name: 'Paint' }],
    '/api/sessions': sessions,
    '/api/launch/simple': { session_id: ID, session_url: `/${ID}/?access_token=tok` },
  };
  const location = { href: 'https://seal.example.org:8443/app/paint/?home=cleanroom', origin: 'https://seal.example.org:8443', hostname: 'seal.example.org', port: '8443', pathname: '/app/paint/', search: '?home=cleanroom', replace: (url: string) => { went.push(url); }, assign() {} };
  Object.assign(globalThis, {
    location,
    fetch: (address: string | URL) => {
      const url = String(address);
      asked.push(url);
      if (url.endsWith('/sealskin-origin')) return reached(url) ? Promise.resolve(new Response('sealskin')) : Promise.reject(new TypeError('no such name'));
      return Promise.resolve(answers[url] === undefined ? new Response('{}', { status: 404 }) : new Response(JSON.stringify(answers[url])));
    },
  });
  await import(`../src/ui/open.ts?${name}`);
  await settle();
  return { went, asked, said: element('error').textContent };
}

void test('a session opens on its own origin where the server serves it there', async () => {
  const isolated = { session_isolation: true, session_domain: 'seal.example.org' };
  const own = `https://${ID}.seal.example.org:8443/${ID}/?access_token=tok`;
  const running = [{ session_id: ID, app_id: 'paint', home: 'cleanroom', session_url: `/${ID}/?access_token=tok`, created_at: 1 }];
  assert.deepEqual((await visit('launched', isolated, [], () => true)).went, [own]);
  assert.deepEqual((await visit('running', isolated, running, () => true)).went, [own]);
});

void test('a session opens on the web app\'s origin where the server keeps it there', async () => {
  const { went, asked } = await visit('shared', { session_isolation: false }, [], () => false);
  assert.deepEqual(went, [`https://seal.example.org:8443/${ID}/?access_token=tok`]);
  assert.equal(asked.some((url) => url.endsWith('/sealskin-origin')), false);
});

void test('a running session opens on the origin it was started for after isolation was turned off', async () => {
  const running = [{ session_id: ID, app_id: 'paint', home: 'cleanroom', session_url: `/${ID}/?access_token=tok`, own_origin: true, created_at: 1 }];
  const off = { session_isolation: false };
  assert.deepEqual((await visit('kept', off, running, () => true)).went, [`https://${ID}.seal.example.org:8443/${ID}/?access_token=tok`]);
  const { went, said } = await visit('kept-unreachable', off, running, () => false);
  assert.deepEqual(went, []);
  assert.match(said, /oldSessionOrigin/, 'a new start is what helps');
  const [shared] = running;
  assert.deepEqual((await visit('kept-shared', off, [{ ...shared, own_origin: false }], () => true)).went, [`https://seal.example.org:8443/${ID}/?access_token=tok`]);
});

void test('no session is started that this browser could not open', async () => {
  const { went, asked, said } = await visit('unreachable', { session_isolation: true }, [], () => false);
  assert.deepEqual(went, []);
  assert.equal(asked.includes('/api/launch/simple'), false);
  assert.match(said, /noSessionOrigin/);
});
