/**
 * The cluster's settings, drawn again while they are being edited.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { openOptions, openSection } from './options-page.ts';
import { settle } from './page-dom.ts';

const cluster = (settings: object): object => ({
  nodes: [{ id: 'n1', name: 'one', pool: 'default', approved: true, alive: true, gpus: [], roles: [] }, { id: 'n2', name: 'two', pool: 'default', approved: false, pending: true, gpus: [], roles: [] }],
  pools: { default: { cost: 1 }, far: { cost: 1 } }, store: {}, written_settings: Object.keys(settings), secret_set: {}, kubernetes: true, signin: { enabled: {}, urls: {} },
  settings: { oidc_issuer: '', sso_groups_claim: 'groups', kubernetes_session_overlay: '', files_sync: 'auto', ...settings },
});
const page = await openOptions({ '/api/admin/cluster': cluster({}) });
const setting = (name: string): string => `#cluster-setting-${name}`;

void test('approving a node leaves the overlay being typed', async () => {
  await openSection(page, 'Cluster');
  page.answers['PUT /api/admin/cluster/nodes/n2'] = { id: 'n2' };
  page.get(setting('kubernetes_session_overlay')).type_('spec:\n  nodeSelector: {}');
  page.get('#cluster-nodes-table [data-action="approve"]').click();
  await settle();
  assert.equal(page.get(setting('kubernetes_session_overlay')).value, 'spec:\n  nodeSelector: {}');
});

void test('a setting nobody touched here shows, and keeps, what another administrator wrote', async () => {
  await openSection(page, 'SignIn');
  page.get(setting('oidc_issuer')).type_('https://id.example.org');
  page.answers['/api/admin/cluster'] = cluster({ sso_groups_claim: 'roles' });
  await openSection(page, 'SignIn');
  assert.equal(page.get(setting('sso_groups_claim')).value, 'roles');
  assert.equal(page.get(setting('oidc_issuer')).value, 'https://id.example.org');
  page.answers['PUT /api/admin/cluster/settings'] = {};
  page.answers['/api/admin/cluster'] = cluster({ sso_groups_claim: 'roles', oidc_issuer: 'https://id.example.org/' });
  page.get('[data-card="oidc"] button[type="submit"]').click();
  await settle();
  assert.equal(page.get(setting('oidc_issuer')).value, 'https://id.example.org/', 'the saved card shows what the server kept');
});

void test('a node whose move to a pool is refused is shown in the pool it is in', async () => {
  await openSection(page, 'Cluster');
  page.answers['PUT /api/admin/cluster/nodes/n1'] = () => { throw new Error('refused'); };
  page.get('#cluster-nodes-table select[data-node="n1"]').type_('far');
  await settle();
  assert.equal(page.get('#cluster-nodes-table select[data-node="n1"]').value, 'default');
});
