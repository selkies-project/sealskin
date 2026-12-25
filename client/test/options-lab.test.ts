/**
 * The App Laboratory of the web app, changing from one meta-app to another.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { fields } from '../src/lib/narrow.ts';
import { openOptions, openSection } from './options-page.ts';
import { held, settle } from './page-dom.ts';

const meta = (id: string): object => ({ id, name: id, is_meta_app: true, base_app_id: 'web', users: ['all'], groups: ['all'], logo: `/api/app_icon/${id}`, provider_config: {} });
const page = await openOptions({
  '/api/admin/apps/installed': [{ id: 'web', name: 'Web', provider_config: {} }, meta('one'), meta('two'), meta('three')],
  '/api/admin/lab': { session: null },
  '/api/app_icon/two': { icon_data_b64: 'VFdP' },
  'PUT /api/admin/apps/installed/two': meta('two'),
  'PUT /api/admin/apps/installed/three': meta('three'),
});

void test('a meta-app is saved with its own icon, whichever was chosen before it', async () => {
  const slow = held();
  page.answers['/api/app_icon/one'] = slow.answer;
  await openSection(page, 'WebLaboratory');
  const apps = page.get('#wlab-app-select');
  apps.type_('one');
  await settle();
  apps.type_('two');
  await settle();
  slow.give({ icon_data_b64: 'T05F' });
  await settle();
  assert.match(page.get('#wlab-icon-preview').src, /VFdP$/);
  page.get('#wlab-update-btn').click();
  await settle();
  const sent = page.calls.find(({ method }) => method === 'PUT');
  assert.equal(fields(sent?.body).logo, 'VFdP');
});

/** Choose an application on the Installed Apps page to edit it. */
async function edit(id: string): Promise<void> {
  await openSection(page, 'InstalledApps');
  const tree = page.find('#installed-apps-table [data-tree="web"]')[0];
  if (!page.find('#installed-apps-table button.warning').some(({ dataset }) => dataset.appid === id)) tree.click();
  await settle();
  const button = page.find('#installed-apps-table button.warning').find(({ dataset }) => dataset.appid === id);
  assert.ok(button);
  button.click();
  await settle();
}

void test('an application edited while another is saved comes into the form after the save', async () => {
  await openSection(page, 'WebLaboratory');
  const slow = held();
  page.answers['/api/app_icon/three'] = slow.answer;
  page.get('#wlab-app-select').type_('three');
  await settle();
  page.get('#wlab-app-users').type_('alice');
  page.get('#wlab-update-btn').click();
  await settle();
  await edit('two');
  assert.equal(page.get('#wlab-app-name').value, 'three');
  slow.give({ icon_data_b64: 'M0lD' });
  await settle();
  const sent = page.calls.filter(({ method }) => method === 'PUT').at(-1);
  assert.equal(sent?.url, '/api/admin/apps/installed/three');
  assert.deepEqual([fields(sent.body).users, fields(sent.body).logo], [['alice'], 'M0lD']);
  assert.equal(page.get('#wlab-app-name').value, 'two');
  assert.equal(page.get('#wlab-update-btn').disabled, false);
});

void test('an application edited while a launch fails comes into the form after it', async () => {
  const late = held();
  page.answers['PUT /api/admin/apps/installed/two'] = late.answer;
  page.get('#wlab-launch-btn').click();
  await settle();
  await edit('three');
  assert.equal(page.get('#wlab-app-name').value, 'two');
  late.fail('refused');
  await settle();
  assert.equal(page.get('#wlab-app-name').value, 'three');
  assert.equal(page.get('#wlab-launch-btn').disabled, false);
});
