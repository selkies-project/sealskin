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

/** Every string of a dictionary under its whole key. */
const flat = (block: unknown, under = ''): [string, string][] => Object.entries(fields(block))
  .flatMap(([key, value]) => (typeof value === 'string' ? [[`${under}${key}`, value] satisfies [string, string]] : flat(value, `${under}${key}.`)));
/** The values a string takes, in a plural or a choice too. */
const taken = (text: string): string => [...new Set([...text.matchAll(/\{(\w+)[,}]/g)].map(([, name]) => name))].sort().join();

void test('every language has every string, with the values the English one takes', () => {
  const english = new Map(flat(EN));
  const faults: string[] = [];
  for (const name of fs.readdirSync(new URL('i18n/', SRC)).filter((file) => file.endsWith('.json') && file !== 'en.json')) {
    const words = new Map(flat(JSON.parse(read(`i18n/${name}`))));
    for (const [key, text] of english) {
      const said = words.get(key);
      if (said === undefined) faults.push(`${name} lacks ${key}`);
      else if (taken(said) !== taken(text)) faults.push(`${name} ${key} takes ${taken(said)}, not ${taken(text)}`);
    }
  }
  assert.deepEqual(faults, []);
});

void test('the options page says nothing in English alone', () => {
  // What a person reads, written into the markup or handed to a message as it is.
  const said = [...read('ui/options.ts').matchAll(/(?:displayStatus\((?:[^)]*\) \+ )?'[^']*|>\s*[A-Z][a-z]+[a-z .!]*<\/(?:button|td|p|option)>)/g)].map(([text]) => text);
  assert.deepEqual(said, []);
});

void test('every client the server names a key’s use by has words', () => {
  // The companion apps, the web app, which touches the key it signs in with, and the rest.
  for (const client of ['chrome', 'firefox', 'android', 'ios', 'web', 'other']) assert.ok(known(`options.users.clients.${client}`), client);
});
