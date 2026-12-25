/**
 * The dialog that installs an application and edits an installed one.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { fields } from '../src/lib/narrow.ts';
import { openOptions, openSection } from './options-page.ts';
import { held, settle } from './page-dom.ts';

const OFFICE = {
  id: 'office', name: 'Office', source: 'A store that is gone', source_app_id: 'office', url: 'https://office.example.org', provider: 'docker', logo: '', users: ['all'], groups: ['all'],
  home_directories: true, auto_update: false, app_template: 'Default', browser_policy: null,
  provider_config: { image: 'office:1', port: 8443, type: 'app', extensions: ['odt', 'docx'], env: [{ name: 'LANG', value: 'ko_KR.UTF-8' }], docker_overrides: { shm_size: '2g' }, nvidia_support: false, dri3_support: true, url_support: false, open_support: true, autostart: true },
};
const page = await openOptions({ '/api/admin/apps/installed': [OFFICE], 'PUT /api/admin/apps/installed/office': OFFICE });

void test('an edit of one field leaves what the dialog does not show as it was', async () => {
  await openSection(page, 'InstalledApps');
  page.get('#installed-apps-table button.warning').click();
  page.get('#install-auto-update').click();
  page.get('#app-install-form button[type="submit"]').click();
  await settle();
  const sent = page.calls.filter(({ method }) => method === 'PUT').map(({ body }) => fields(body));
  assert.equal(sent.length, 1);
  assert.equal(sent[0].auto_update, true);
  assert.equal(sent[0].url, OFFICE.url);
  const { custom_autostart_script_b64: x11, custom_autostart_wayland_script_b64: wayland, ...config } = fields(sent[0].provider_config);
  assert.deepEqual([x11, wayland], ['', '']);
  assert.deepEqual(config, OFFICE.provider_config);
});

void test('an autostart script keeps its letters, whatever their alphabet', async () => {
  await openSection(page, 'InstalledApps');
  page.get('#installed-apps-table button.warning').click();
  const script = '# 한글 입력기 “fcitx”\nfcitx5 &\n';
  page.get('#install-autostart-script').type_(script);
  page.calls.length = 0;
  page.get('#app-install-form button[type="submit"]').click();
  await settle();
  const sent = page.calls.find(({ method }) => method === 'PUT');
  const kept = fields(fields(sent?.body).provider_config).custom_autostart_script_b64;
  assert.equal(Buffer.from(String(kept), 'base64').toString(), script);
  // Shown again as it was written, and one an earlier version kept a byte to a letter as it was read then.
  for (const [held, shown] of [[String(kept), script], [btoa('echo déjà'), 'echo déjà']]) {
    page.answers['/api/admin/apps/installed'] = [{ ...OFFICE, provider_config: { ...OFFICE.provider_config, custom_autostart_script_b64: held } }];
    page.get('#app-install-form button[type="submit"]').click();
    await settle();
    page.get('#installed-apps-table button.warning').click();
    assert.equal(page.get('#install-autostart-script').value, shown);
  }
});

void test('a save that is answered late leaves the dialog opened since, and its section', async () => {
  const slow = held();
  page.answers['PUT /api/admin/apps/installed/office'] = slow.answer;
  await openSection(page, 'InstalledApps');
  page.get('#installed-apps-table button.warning').click();
  page.get('#app-install-form button[type="submit"]').click();
  await settle();
  page.get('#app-install-modal .close-button').click();
  await openSection(page, 'AppStore');
  page.get('#add-manual-app-btn').click();
  page.get('#install-app-name').value = 'Paint';
  slow.give(OFFICE);
  await settle();
  assert.equal(page.get('#app-install-modal').style.display, 'block');
  assert.equal(page.get('#install-app-name').value, 'Paint');
  assert.ok(page.get('.nav-link[data-tabname="AppStore"]').classList.contains('active'));
});

void test('an icon replaced in the dialog shows when it is opened again', async () => {
  const own = { ...OFFICE, logo: '/api/app_icon/office' };
  page.answers['/api/admin/apps/installed'] = [own];
  page.answers['PUT /api/admin/apps/installed/office'] = own;
  await openSection(page, 'InstalledApps');
  page.get('#installed-apps-table button.warning').click();
  // The first save makes the icon known, the last one replaces it.
  for (const picture of ['b2xk', 'b2xk', 'bmV3']) {
    page.answers['/api/app_icon/office'] = { icon_data_b64: picture };
    page.get('#app-install-form button[type="submit"]').click();
    await settle();
    page.get('#installed-apps-table button.warning').click();
    await settle();
    assert.equal(page.get('#install-icon-preview').src, `data:image/png;base64,${picture}`);
  }
});
