/**
 * The dashboard's own tiles across its pages: the page's own code on a
 * stand-in page.
 * @module
 */
import assert from 'node:assert/strict';
import { before, test } from 'node:test';

import { fields, listOf } from '../src/lib/narrow.ts';
import { settle, Stand, standPage } from './stand-page.ts';

const kept: unknown[] = [];
const profiles: unknown[] = [];
const answers: Record<string, unknown> = {
  storageGet: { home_layout: { active: 'one', own: [
    { id: 'one', name: 'One', tiles: [{ id: 'n1', kind: 'widget', type: 'notes', w: 3, h: 2, config: { text: '' } }] },
    { id: 'two', name: 'Two', tiles: [{ id: 'apps', kind: 'apps', y: 0, name: 'Tools' }] },
    { id: 'links', name: 'Links', tiles: [{ id: 'l1', kind: 'link', name: 'Wiki', url: 'https://wiki.example.org/', open: 'isolated', app: 'firefox', vpn: 'office' }] },
    { id: 'three', name: 'Three', tiles: [{ id: 'apps', kind: 'apps', y: 0 }] },
  ] } },
  storageSet: (sent: unknown) => {
    const items = fields(fields(sent).items);
    if (items.home_layout) kept.push(structuredClone(items.home_layout));
    if (items.simple_launch_profile) profiles.push(structuredClone(items.simple_launch_profile));
  },
  '/api/admin/status': { settings: {}, vpns: [{ id: 'office', name: 'Office', endpoints: [] }] }, '/api/applications': [{ id: 'firefox', name: 'Firefox', url_support: true }], '/api/sessions': [],
  '/api/launch/url': { session_id: '1', session_url: '/1/' },
  '/api/dashboard': { boards: [], widgets: [], policy: { customize: true, links: true }, user_types: ['notes'] },
};
const { element, calls } = standPage('home.html', answers);
/** The note's body, empty until the page writes its text area into it. */
const area = new Stand('textarea');
const body = Object.assign(new Stand(), { querySelector: (): Stand | null => (body.innerHTML ? area : null) });
Object.assign(element('board'), { querySelector: (selector: string): Stand => (selector.endsWith('.widget-body') ? body : new Stand()) });

before(async () => {
  // The stand-in host serves no language file, so the page says its keys.
  Object.assign(console, { error() {}, warn() {} });
  await import('../src/ui/home.ts');
  await settle();
});

/** Go to one of the dashboard's pages by its tab. */
function openTab(id: string): void {
  const tab = new Stand('button');
  tab.dataset.board = id;
  tab.near.set('[data-board]', tab);
  element('board-tabs').send('click', tab);
}
const notes = (): unknown => fields(fields(listOf(fields(listOf(fields(kept.at(-1)).own)[0]).tiles)[0]).config).text;

void test('a note typed just before another page is opened is kept', async () => {
  assert.match(body.innerHTML, /textarea/, 'the note is on the page');
  area.value = 'call back at nine';
  area.send('input');
  openTab('two');
  await settle(700);
  assert.equal(notes(), 'call back at nine');
});

void test('the title a page gives the applications does not follow to the next page', () => {
  const title = element('apps-section').querySelector('h2');
  openTab('two');
  assert.equal(title?.textContent, 'Tools');
  openTab('three');
  assert.equal(title?.textContent, 'web.home.applications');
});

void test('a link through a VPN does not make its application leave that way from then on', async () => {
  openTab('links');
  const tile = new Stand('button');
  tile.dataset.tile = 'l1';
  tile.near.set('.tile-grid [data-tile]', tile);
  element('board').send('click', tile);
  await settle(300);
  assert.deepEqual(calls.filter(({ url }) => url === '/api/launch/url').map(({ body: sent }) => fields(sent).vpn), ['office']);
  assert.equal(fields(fields(fields(profiles.at(-1)).apps).firefox).vpn, null);
});

void test('every field of a tile\'s form is named by its label', () => {
  element('edit-add-tile').send('click');
  const form = Stand.appended.findLast(({ id }) => id === 'board-window')?.querySelector('.kind-fields').innerHTML ?? '';
  const controls = [...form.matchAll(/<(?:input|select|textarea)\b[^>]*>/g)].map(([tag]) => tag).filter((tag) => !tag.includes('type="hidden"'));
  assert.ok(controls.length >= 3);
  for (const tag of controls) {
    const label = /aria-labelledby="([^"]+)"/.exec(tag)?.[1];
    assert.ok(label && form.includes(`<label id="${label}"`), tag);
  }
});

void test('Enter that ends a word of an input method opens nothing', () => {
  const search = element('hero-input');
  search.value = 'fire';
  search.send('input');
  element('drawer').hidden = true;
  search.send('keydown', search, { key: 'Enter', isComposing: true });
  // Safari's, told after the composition has ended.
  search.send('keydown', search, { key: 'Enter', isComposing: false, keyCode: 229 });
  assert.equal(element('drawer').hidden, true);
  search.send('keydown', search, { key: 'Enter', isComposing: false });
  assert.equal(element('drawer').hidden, false);
});

void test('Enter in the search box opens the launch window of the one application left, and launches nothing', async () => {
  const launches = (): number => calls.filter(({ url }) => url.startsWith('/api/launch/')).length;
  const before = launches();
  const search = element('hero-input');
  search.value = 'fire';
  search.send('input');
  element('drawer').hidden = true;
  let stopped = false;
  search.send('keydown', search, { key: 'Enter', preventDefault() { stopped = true; } });
  // The key's own action goes to what has the focus once the page has heard the key.
  if (!stopped) Stand.focused?.send('click');
  await settle();
  assert.deepEqual([element('drawer').hidden, launches() - before], [false, 0]);
});

/** The board's window that was opened last. */
const boardWindow = (): Stand => {
  const found = Stand.appended.findLast(({ id }) => id === 'board-window');
  if (!found) throw new Error('no window');
  return found;
};
/** Open the window that asks a new page's name, and type one. */
function askPage(name: string): { win: Stand; confirm: () => void } {
  const item = new Stand('button');
  item.dataset.act = 'new-page';
  item.near.set('[data-act]', item);
  element('edit-menu').send('click', item);
  const win = boardWindow();
  Object.assign(win.querySelector('[name="name"]'), { tagName: 'INPUT', value: name });
  const button = win.querySelector('[data-role="confirm"]');
  button.near.set('[data-role="confirm"]', button);
  return { win, confirm: () => { if (!button.disabled) win.send('click', button); } };
}

void test('a page confirmed twice while it is kept is made once', async () => {
  const { confirm } = askPage('Reports');
  confirm();
  confirm();
  await settle();
  const own = listOf(fields(kept.at(-1)).own).map((page) => fields(page).name);
  assert.deepEqual(own.filter((name) => name === 'Reports'), ['Reports']);
});
