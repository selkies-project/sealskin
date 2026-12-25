/**
 * The credentials of an OpenVPN profile in its editor.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { fields } from '../src/lib/narrow.ts';
import { openOptions, openSection } from './options-page.ts';
import { settle } from './page-dom.ts';

const profile = { id: 'v', name: 'Office', kind: 'openvpn', users: ['all'], groups: ['all'], published: [], has_credentials: true, endpoints: [{ id: 'a', label: 'a', host: 'a.example.org', port: 1194, proto: 'udp' }] };
const page = await openOptions({ '/api/admin/vpn': [profile], 'PUT /api/admin/vpn/v': profile });

void test('a new password is not dropped for want of the user name, nor the kept one lost for a new name', async () => {
  await openSection(page, 'Vpn');
  page.get('#vpnProfiles-table [data-action="edit"]').click();
  await settle();
  const sent = (): unknown[] => page.calls.filter(({ method }) => method === 'PUT').map(({ body }) => body);
  const save = async (username: string, password: string): Promise<void> => {
    page.get('#vpn-username').type_(username);
    page.get('#vpn-password').type_(password);
    page.get('#vpn-save-btn').click();
    await settle();
  };
  await save('', 'new');
  assert.equal(sent().length, 0);
  assert.equal(page.get('#vpn-password').value, 'new', 'and is still in its field');
  await save('ada', '');
  assert.equal(sent().length, 0);
  await save('ada', 'new');
  const [{ username, password }] = sent().map(fields);
  assert.deepEqual([username, password], ['ada', 'new']);
});

void test('a profile is saved without either', async () => {
  page.calls.length = 0;
  page.get('#vpnProfiles-table [data-action="edit"]').click();
  await settle();
  page.get('#vpn-save-btn').click();
  await settle();
  const [body] = page.calls.filter(({ method }) => method === 'PUT').map((call) => fields(call.body));
  assert.equal('username' in body, false);
});
