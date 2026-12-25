/**
 * The form that adds a VPN profile, on a stand-in page.
 * @module
 */
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { test } from 'node:test';

import { settle, Stand, standPage } from './stand-page.ts';

/** The form's rows, with the classes its markup gives them. */
const form = /<form id="vpn-import-form"[^]*?<\/form>/.exec(fs.readFileSync(new URL('../src/ui/options.html', import.meta.url), 'utf8'))?.[0] ?? '';
const rows = form.split(/<div class="field(?=[ "])/).slice(1).map((markup) => ({
  markup, row: new Stand(), classes: markup.slice(0, markup.indexOf('"')).trim().split(' '),
}));
const rowOf = (id: string): Stand => rows.find(({ markup }) => markup.includes(`id="${id}"`))?.row ?? assert.fail(`no row has #${id}`);

void test('each type is asked for its own, and what was typed for a mesh does not hold up another', async () => {
  const { error, warn } = console;
  // The stand-in host serves no language file, so the page says its keys.
  Object.assign(console, { error() {}, warn() {} });
  try {
    const { element } = standPage('options.html', {
      '/api/admin/status': { username: 'ada', is_admin: true, settings: {} },
      '/api/ui/template_schema': { sections: [], settings: [] },
    });
    Object.assign(document, {
      querySelectorAll: (selector: string) => rows.filter(({ classes }) => classes.some((name) => selector === `#vpn-import-form .${name}`)).map(({ row }) => row),
    });
    await import('../src/ui/options.ts');
    await settle();
    const kind = element('vpn-import-kind');
    const shown = (): string[] => ['vpn-import-file', 'vpn-import-username', 'vpn-import-join-key'].filter((id) => !rowOf(id).hidden);
    const plane = element('vpn-import-control-url');
    kind.value = 'tailscale';
    kind.send('change');
    assert.deepEqual(shown(), ['vpn-import-join-key']);
    assert.equal(plane.disabled, false);
    // An address without its scheme fails the form's check, shown or hidden, unless the field is disabled.
    plane.value = 'headscale.lan';
    kind.value = 'wireguard';
    kind.send('change');
    assert.deepEqual(shown(), ['vpn-import-file']);
    assert.equal(plane.disabled, true);
  } finally {
    Object.assign(console, { error, warn });
  }
});
