/**
 * What a screen reader is told of the controls the options page draws.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { openOptions, openSection } from './options-page.ts';
import { settle, type Element_ } from './page-dom.ts';

const page = await openOptions({
  '/api/admin/data': { admins: [{ username: 'root', public_key: 'k' }], users: [{ username: 'ada', public_key: 'k', settings: {} }], groups: [] },
  '/api/admin/branding': [{ name: 'SealSkin', links: [{ name: 'Wiki', url: 'https://wiki.example.org' }], apps: [{ client: 'chrome', url: '', enabled: true }] }],
  '/api/admin/vpn': ['wireguard', 'openvpn'].map((kind) => ({ id: kind, name: kind, kind, users: ['all'], groups: ['all'], published: [], endpoints: [{ id: 'a', label: 'Oslo', host: 'a.example.org', port: 51820 }] })),
  '/api/admin/cluster': { nodes: [{ id: 'n1', name: 'one', pool: 'default', approved: true, alive: true }], pools: { default: { cost: 1 } }, settings: {} },
});
/** The controls of a part of the page that have neither text, a label, nor a name. */
const nameless = (part: string): string[] => page.find(`${part} button, ${part} input, ${part} select, ${part} textarea`)
  .filter((control: Element_) => control.type !== 'hidden' && !control.hidden && !control.textContent.replace(/\s/g, '').replace(/^\d+$/, '') || control.tagName === 'SELECT')
  .filter((control) => !control.getAttribute('aria-label') && !control.getAttribute('aria-labelledby') && !control.title && !control.closest('label')
    && !(control.id && page.find(`label[for="${control.id}"]`).length))
  .map((control) => control.outerHTML.slice(0, 160));

void test('every control of the drawn tables and forms has a name', async () => {
  for (const section of ['Users', 'Admins', 'AppStore', 'Branding', 'Cluster', 'Vpn']) {
    await openSection(page, section);
    if (section !== 'Vpn') assert.deepEqual(nameless(`#${section}`), [], section);
  }
  for (const kind of ['wireguard', 'openvpn']) {
    page.get(`#vpnProfiles-table [data-vpnid="${kind}"][data-action="edit"]`).click();
    await settle();
    assert.deepEqual(nameless('#vpn-endpoints'), [], kind);
  }
});

void test('the section shown is the current one', async () => {
  await openSection(page, 'Users');
  assert.deepEqual(page.find('.nav-link[aria-current]').map((link) => link.dataset.tabname), ['Users']);
});
