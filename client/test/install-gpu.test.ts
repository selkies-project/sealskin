/**
 * The kinds of GPU the install dialog saves for its one box, on a stand-in page.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { fields } from '../src/lib/narrow.ts';
import { settle, Stand, standPage } from './stand-page.ts';

void test('the GPU box keeps the kinds the application has, or its store names', async () => {
  const { error, warn } = console;
  // The stand-in host serves no language file, so the page says its keys.
  Object.assign(console, { error() {}, warn() {} });
  try {
    const { element, calls } = standPage('options.html', {
      '/api/admin/status': { username: 'ada', is_admin: true, settings: {} },
      '/api/ui/template_schema': { sections: [], settings: [] },
      '/api/admin/apps/stores': [{ name: 'Store', url: 'https://store.example.com' }],
      '/api/admin/apps/available?url=https%3A%2F%2Fstore.example.com&store_name=Store': [
        { id: 'i3', provider_config: { nvidia_support: false, dri3_support: true } },
        { id: 'blender', provider_config: { nvidia_support: true, dri3_support: true } },
        { id: 'plain', provider_config: {} },
      ],
      '/api/admin/apps/installed': [
        { id: 'mine', source_app_id: 'blender', provider_config: { nvidia_support: true, dri3_support: false } },
        { id: 'off', source_app_id: 'i3', provider_config: { nvidia_support: false, dri3_support: false } },
      ],
      '/api/admin/apps/templates': [],
    });
    // The select the page fills with the stores, the one there is selected.
    const stores = element('app-store-select');
    Object.assign(stores, { add() {}, value: 'https://store.example.com', options: [{ text: 'Store' }], selectedOptions: [{ text: 'Store' }], selectedIndex: 0 });
    Object.assign(globalThis, { Option: Stand });
    await import('../src/ui/options.ts');
    await settle();
    const saved = async (id: string, source: string, ticked: boolean): Promise<unknown[]> => {
      calls.length = 0;
      element('install-app-id').value = id;
      element('install-source-app-id').value = source;
      Object.assign(element('install-gpu-support'), { checked: ticked });
      element('app-install-form').send('submit');
      await settle(50);
      const { nvidia_support, dri3_support } = fields(fields(calls.find((call) => call.method === (id ? 'PUT' : 'POST'))?.body).provider_config);
      return [nvidia_support, dri3_support];
    };
    for (const [id, source, ticked, kinds, why] of [
      ['', 'i3', true, [false, true], 'installed as its store has it'],
      ['', 'i3', false, [false, false], 'installed without a GPU'],
      ['', 'blender', true, [true, true], 'installed for both kinds'],
      ['', 'plain', true, [true, true], 'given a GPU no one named a kind of'],
      ['mine', 'blender', true, [true, false], 'saved as it was installed'],
      ['off', 'i3', true, [false, true], 'given its GPU back'],
    ] as const) {
      assert.deepEqual(await saved(id, source, ticked), kinds, why);
    }
  } finally {
    Object.assign(console, { error, warn });
  }
});
