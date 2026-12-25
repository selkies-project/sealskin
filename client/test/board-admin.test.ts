/**
 * An administrator's tools for the shared dashboards and the widget library.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { fields, recordsOf, type Fields } from '../src/lib/narrow.ts';
import { Element_, openPage, settle } from './page-dom.ts';

const page = openPage('home.html', {});
/** What the server keeps, which another administrator may change behind this page. */
const kept: { boards: Fields[]; widgets: Fields[] } = { boards: [], widgets: [] };
let shown: Element_ | null = null;
let confirmed: () => Promise<unknown> = () => Promise.resolve();
const board = (id: string): Fields => ({ id, name: id, groups: ['all'], users: [], tiles: [] });

const host = {
  locale: 'en',
  fetch: (url: string, options?: { method?: string; body?: string }): Promise<unknown> => {
    const list = url.endsWith('/boards') ? 'boards' : 'widgets';
    if (options?.method === 'PUT') kept[list] = recordsOf(fields(JSON.parse(String(options.body)))[list]);
    return Promise.resolve({ ...structuredClone(kept), types: ['api', 'clock', 'weather'], groups: [], secrets: [], config: { url: 'https://nas.example.org', mappings: [] } });
  },
  notify() {}, layout: () => ({ boards: {} }), saveLayout: () => Promise.resolve(), apps: () => [],
};
const input = (name: string, value: unknown = ''): string => `<input type="text" name="${name}" value="${String(value).replace(/"/g, '&quot;')}">`;
const { attachAdmin } = await import('../src/ui/board-admin.ts');
attachAdmin({
  t: (key) => key, host, input,
  openWindow: ({ body, onConfirm }) => {
    shown?.remove();
    const made = new Element_('aside');
    made.id = 'window';
    made.innerHTML = body;
    page.get('body').append(made);
    shown = made;
    const window = document.getElementById('window');
    if (!(window instanceof HTMLElement)) throw new Error('no window');
    confirmed = async () => { await onConfirm?.(window, () => {}); };
    return window;
  },
  closeWindow() {}, field: (label, control) => control,
  select: (name, choices, value) => `<select name="${name}">${choices.map(([choice, label]) => `<option value="${String(choice)}"${choice === value ? ' selected' : ''}>${String(label)}</option>`).join('')}</select>`,
  render() {}, server: () => ({}), active: () => ({}), tiles: () => [], setTiles() {}, shared: () => null, setShared() {}, selectBoard() {}, setEditing() {},
  pickFile: () => Promise.resolve(null), attach() {}, reload: () => Promise.resolve(),
});
const press = async (selector: string): Promise<void> => {
  page.get(selector).click();
  await settle();
};

void test('ordering the dashboards keeps one another administrator made since', async () => {
  kept.boards = [board('one'), board('two')];
  await press('#admin-manage');
  kept.boards = [board('one'), board('two'), board('theirs')];
  await press('#window [data-id="two"] [data-row="up"]');
  assert.deepEqual(kept.boards.map(({ id }) => id), ['two', 'one', 'theirs']);
});

void test('saving a widget keeps the others, and the library is read when it is opened', async () => {
  kept.widgets = [{ id: 'w1', name: 'Clock', type: 'clock', config: {} }];
  await press('#admin-widgets');
  await press('#window [data-id="w1"] [data-row="edit"]');
  kept.widgets.push({ id: 'theirs', name: 'Theirs', type: 'clock', config: {} });
  page.get('#window [name="name"]').type_('Wall clock');
  await confirmed();
  assert.equal(kept.widgets[0].name, 'Wall clock');
  assert.deepEqual(kept.widgets.map(({ id }) => id), ['w1', 'theirs']);
});
