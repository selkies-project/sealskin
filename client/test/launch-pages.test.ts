/**
 * The two pages that show a launch tell a screen reader of a failure, which
 * they show in an element hidden until then, and mark the stage it came at.
 * @module
 */
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { test } from 'node:test';

import { createLaunchView } from '../src/lib/launch-view.ts';
import { standPage } from './stand-page.ts';

for (const page of ['launching.html', 'open.html']) {
  void test(`${page} reads out why a launch failed`, () => {
    assert.match(fs.readFileSync(new URL(`../src/ui/${page}`, import.meta.url), 'utf8'), /<p id="error"[^>]* role="alert"/);
  });
}

void test('the stage a launch failed at is not ticked as reached', () => {
  const { element } = standPage('launching.html', {});
  const view = createLaunchView((key) => key, (id) => document.getElementById(id) ?? assert.fail(id));
  const marks = (): string[] => element('steps').children.map((step) => step.className);
  view.show('starting');
  view.show('image');
  assert.deepEqual(marks(), ['', 'current']);
  view.fail('no image for this processor');
  assert.deepEqual(marks(), ['', 'failed']);
});
