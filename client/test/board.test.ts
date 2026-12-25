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
const answers: Record<string, unknown> = {
  storageGet: { home_layout: { active: 'one', own: [
    { id: 'one', name: 'One', tiles: [{ id: 'n1', kind: 'widget', type: 'notes', w: 3, h: 2, config: { text: '' } }] },
    { id: 'two', name: 'Two', tiles: [{ id: 'apps', kind: 'apps', y: 0, name: 'Tools' }] },
    { id: 'three', name: 'Three', tiles: [{ id: 'apps', kind: 'apps', y: 0 }] },
  ] } },
  storageSet: (sent: unknown) => { kept.push(structuredClone(fields(fields(sent).items).home_layout)); },
  '/api/admin/status': { settings: {} }, '/api/applications': [], '/api/sessions': [],
  '/api/dashboard': { boards: [], widgets: [], policy: { customize: true, links: true }, user_types: ['notes'] },
};
const { element } = standPage('home.html', answers);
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
