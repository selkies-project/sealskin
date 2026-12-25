/**
 * A connection on trial: the one before it is found again where the page that
 * tried it is closed before the server has answered. Runs after `npm run build`.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { fields } from '../src/lib/narrow.ts';
import { StandBrowser } from './stand-background.ts';

const OLD = { serverIp: 'seal.example.org', username: 'ada', clientPrivateKey: 'PEM' };
const tried = (serverIp: string): object => ({ config: { serverIp, applicationKey: 'ssk_aa_bb' }, trial: true });
const server = async (browser: StandBrowser): Promise<unknown> => fields((await browser.call('getPublicConfig')).data).serverIp;

void test('the next page finds the connection that worked', async () => {
  const browser = new StandBrowser({ local: { sealskinConfig: OLD } });
  await browser.call('saveConfig', tried('silent.example.org'));
  await browser.call('saveConfig', tried('other.example.org'));
  assert.equal(fields(browser.local.sealskinConfig).serverIp, 'other.example.org');
  browser.restart();
  assert.equal(await server(browser), 'seal.example.org');
  assert.deepEqual(browser.local, { sealskinConfig: OLD });
});

void test('a connection the server took stays', async () => {
  const browser = new StandBrowser({ local: { sealskinConfig: OLD } });
  await browser.call('saveConfig', tried('new.example.org'));
  await browser.call('saveConfig', { config: { serverIp: 'new.example.org', username: 'ada' } });
  assert.equal(await server(browser), 'new.example.org');
});
