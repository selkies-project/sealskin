/**
 * A dashboard's tiles moved and resized where the first column is on the
 * right: the home page's own code on the small document, its grid given a
 * place and a direction.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { openPage, Sent, settle, type Element_ } from './page-dom.ts';

// The page has no language file here, so it says its keys.
Object.assign(console, { error() {}, warn() {} });
const page = openPage('home.html', {
  '/api/admin/status': { settings: {}, vpns: [] }, '/api/applications': [], '/api/sessions': [], '/api/homedirs': { home_dirs: [] },
  '/api/dashboard': { boards: [{ id: 'main', name: 'Main', tiles: [{ id: 'l1', kind: 'link', name: 'Wiki', url: 'https://wiki.example.org/', x: 0, y: 0, w: 2, h: 1 }] }], widgets: [], policy: { customize: true, links: true }, user_types: [] },
});
let direction = 'ltr';
// Twelve columns of 100 px without a gap, from 40 px on; a tile is where its style says, in the page's direction.
Object.assign(globalThis, { getComputedStyle: () => ({ direction, columnGap: '0px', getPropertyValue: () => '' }) });
const box = (left: number, top: number, width: number, height: number): object => ({ left, top, width, height, right: left + width, bottom: top + height });
const placed = (tile: Element_): [number, number] => {
  const [, x, w] = /(\d+) \/ span (\d+)/.exec(tile.style.gridColumn) ?? [];
  return [Number(x) - 1, Number(w)];
};
function lay(): Element_ {
  const tile = page.get('.tile-grid [data-tile="l1"]');
  const grid = page.get('.tile-grid');
  Object.assign(grid, { getBoundingClientRect: () => box(40, 0, 1200, 104), setPointerCapture() {} });
  Object.assign(tile, { getBoundingClientRect: () => { const [x, w] = placed(tile); return box(direction === 'rtl' ? 1240 - (x + w) * 100 : 40 + x * 100, 0, w * 100, 104); }, cloneNode: () => Object.assign(document.createElement('div'), { animate: () => ({ finished: Promise.resolve() }) }) });
  return tile;
}
await import('../src/ui/home.ts');
while (!page.find('.tile-grid [data-tile="l1"]').length) await settle();
page.get('#edit-button').click();
while (!page.find('.tile-resize').length) await settle();
Object.assign(page.get('#board'), { setPointerCapture() {} });
Object.assign(window, { getSelection: () => null });

/** Drag an element by so many pixels. */
async function drag(from: Element_, by: number): Promise<void> {
  const at = { button: 0, pointerId: 1, clientY: 50 };
  // The first step takes it off its place; the way to go is counted from there.
  from.dispatchEvent(new Sent('pointerdown', { ...at, clientX: 600 }));
  from.dispatchEvent(new Sent('pointermove', { ...at, clientX: 600 + Math.sign(by) * 8 }));
  from.dispatchEvent(new Sent('pointermove', { ...at, clientX: 600 + by }));
  from.dispatchEvent(new Sent('pointerup', { ...at, clientX: 600 + by }));
  await settle();
}

for (const [way, sign] of [['ltr', 1], ['rtl', -1]] as const) {
  void test(`a tile goes where the pointer takes it, ${way}`, async () => {
    direction = way;
    const before = placed(lay())[0];
    await drag(page.get('.tile-grid [data-tile="l1"]'), sign * 300);
    assert.equal(placed(lay())[0], before + 3);
    await drag(page.get('.tile-grid [data-tile="l1"]'), sign * -200);
    assert.equal(placed(lay())[0], before + 1);
    await drag(page.get('.tile-grid [data-tile="l1"]'), sign * -100);
  });
  void test(`a tile grows toward the pointer that has its corner, ${way}`, async () => {
    direction = way;
    const before = placed(lay())[1];
    await drag(page.get('.tile-grid [data-tile="l1"] .tile-resize'), sign * 200);
    assert.equal(placed(lay())[1], before + 2);
    await drag(page.get('.tile-grid [data-tile="l1"] .tile-resize'), sign * -200);
    assert.equal(placed(lay())[1], before);
  });
}
