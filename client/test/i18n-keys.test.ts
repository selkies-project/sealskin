/**
 * The words the pages and shells ask for by name are in the English
 * dictionary, which every other language falls back to: a key it lacks is
 * shown to the user as it is.
 * @module
 */
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { test } from 'node:test';

import { fields } from '../src/lib/narrow.ts';

const SRC = new URL('../src/', import.meta.url);
const read = (name: string): string => fs.readFileSync(new URL(name, SRC), 'utf8');
const EN = fields(JSON.parse(read('i18n/en.json')));
const known = (key: string): boolean => key.split('.').reduce<unknown>((block, part) => fields(block)[part], EN) !== undefined;

// The pages whose `tk` names the keys of a block of its own; the room has its own dictionary.
const BLOCKS: Record<string, string> = {
  'ui/bakery.ts': 'options.bakery',
  'ui/browser-policies.ts': 'options.browserPolicies',
  'ui/collaboration-profiles.ts': 'options.collaboration',
};

void test('every key named in the sources has its words', () => {
  const files = fs.readdirSync(SRC, { recursive: true }).map(String).filter((name) => /\.(ts|html)$/.test(name) && !name.startsWith('ui/room/'));
  const missing: string[] = [];
  let asked = 0;
  for (const name of files) {
    const text = read(name);
    const keys = [...text.matchAll(/data-i18n(?:-[a-z-]+)?="([^"]+)"|\bt\('([\w.]+)'/g)].map(([, inMarkup, inCode]) => inMarkup || inCode);
    if (BLOCKS[name]) keys.push(...[...text.matchAll(/\btk\('([\w.]+)'/g)].map(([, key]) => `${BLOCKS[name]}.${key}`));
    asked += keys.length;
    missing.push(...keys.filter((key) => !known(key)).map((key) => `${name}: ${key}`));
  }
  assert.ok(asked > 1000, `only ${asked} keys found`);
  assert.deepEqual(missing, []);
});
