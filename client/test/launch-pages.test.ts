/**
 * The two pages that show a launch tell a screen reader of a failure, which
 * they show in an element hidden until then.
 * @module
 */
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { test } from 'node:test';

for (const page of ['launching.html', 'open.html']) {
  void test(`${page} reads out why a launch failed`, () => {
    assert.match(fs.readFileSync(new URL(`../src/ui/${page}`, import.meta.url), 'utf8'), /<p id="error"[^>]* role="alert"/);
  });
}
