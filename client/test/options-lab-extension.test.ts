/**
 * The App Laboratory of the extension: an application being saved stays in the form.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { fields } from '../src/lib/narrow.ts';
import { openOptions, openSection } from './options-page.ts';
import { held, settle } from './page-dom.ts';

const b64 = (text: string): string => Buffer.from(text).toString('base64');
const meta = (id: string): object => ({
  id, name: id, is_meta_app: true, base_app_id: 'web', users: [`users of ${id}`], groups: ['all'], logo: `/api/app_icon/${id}`,
  provider_config: { custom_autostart_script_b64: b64(`script of ${id}`) },
});
const page = await openOptions({
  hello: { shell: 'extension', platform: 'chrome' },
  '/api/admin/apps/installed': [{ id: 'web', name: 'Web', logo: '/api/app_icon/web', provider_config: {} }, meta('one'), meta('two'), meta('three')],
  '/api/app_icon/three': { icon_data_b64: b64('icon of three') },
  'PUT /api/admin/apps/installed/one': meta('one'),
  'PUT /api/admin/apps/installed/two': meta('two'),
});

void test('a save that waits for the icon holds the choice of another application', async () => {
  const slow = held();
  page.answers['/api/app_icon/one'] = slow.answer;
  await openSection(page, 'AppLaboratory');
  const apps = page.get('#lab-app-select');
  apps.type_('one');
  await settle();
  page.get('#lab-app-users').type_('alice');
  page.get('#lab-update-btn').click();
  await settle();
  assert.equal(apps.disabled, true);
  slow.give({ icon_data_b64: 'T05F' });
  await settle();
  assert.equal(page.calls.filter(({ method }) => method === 'PUT').length, 1);
  assert.equal(apps.disabled, false);
});

void test('an application edited while another is saved comes into the form after the save', async () => {
  const slow = held();
  page.answers['/api/app_icon/two'] = slow.answer;
  const apps = page.get('#lab-app-select');
  apps.type_('two');
  await settle();
  page.get('#lab-app-users').type_('alice');
  page.get('#lab-update-btn').click();
  await settle();
  await openSection(page, 'InstalledApps');
  page.get('#installed-apps-table [data-tree="web"]').click();
  await settle();
  const edit = page.find('#installed-apps-table button.warning').find(({ dataset }) => dataset.appid === 'three');
  assert.ok(edit);
  edit.click();
  await settle();
  assert.equal(page.get('#lab-app-name').value, 'two');
  slow.give({ icon_data_b64: b64('icon of two') });
  await settle();
  const saved = page.calls.filter(({ method }) => method === 'PUT').at(-1);
  assert.equal(saved?.url, '/api/admin/apps/installed/two');
  const sent = fields(saved.body);
  assert.deepEqual(
    { users: sent.users, logo: sent.logo, script: fields(sent.provider_config).custom_autostart_script_b64 },
    { users: ['alice'], logo: b64('icon of two'), script: b64('script of two') },
  );
  assert.equal(page.get('#lab-app-name').value, 'three');
  assert.equal(page.get('#lab-app-users').value, 'users of three');
});

void test('an application edited while a new one is made does not take its place', async () => {
  const slow = held();
  page.answers['/api/app_icon/web'] = slow.answer;
  page.answers['POST /api/admin/apps/meta'] = meta('four');
  page.answers['POST /api/admin/launch/meta_customize'] = { session_url: '/s-1/?token=t' };
  await openSection(page, 'AppLaboratory');
  page.get('#lab-app-select').type_('new');
  await settle();
  page.get('#lab-base-app-select').type_('web');
  page.get('#lab-app-name').type_('four');
  page.get('#lab-launch-btn').click();
  await settle();
  await openSection(page, 'InstalledApps');
  page.find('#installed-apps-table button.warning').find(({ dataset }) => dataset.appid === 'two')?.click();
  await settle();
  assert.equal(page.get('#lab-app-name').value, 'four');
  slow.give({ icon_data_b64: b64('icon of web') });
  await settle();
  const made = fields(page.calls.find(({ method, url }) => method === 'POST' && url === '/api/admin/apps/meta')?.body);
  assert.deepEqual([made.name, made.logo], ['four', b64('icon of web')]);
  assert.equal(page.get('#lab-app-select').disabled, false);
});
