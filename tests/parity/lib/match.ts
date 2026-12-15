/**
 * What a recorded answer is held to, and how a recording is made.
 *
 * An expectation is the answer's own JSON with two kinds of string standing
 * for what a run cannot repeat: `${name}`, a value an earlier step captured
 * or the run itself knows (a port, the state directory), put back before the
 * comparison; and `<<kind>>`, a matcher for a value no run repeats (an id, a
 * time, a key), which checks the value's form. Everything else is compared as
 * it is, key by key and in order.
 *
 * A recording is made from two runs on servers of their own: a value both
 * runs gave is kept, one they differ in becomes the matcher both values fit,
 * and answers of different shape are a recording nobody can hold a server to,
 * which fails until the scenario masks the part that moves.
 * @module
 */

import { isRecord } from '../../../client/src/lib/narrow.ts';

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const ISO_TIME = /^\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(\.\d+)?(Z|[+-]\d{2}:?\d{2})?$/;

/** Seconds or milliseconds since the epoch that fall within a year of now. */
function isTime(value: unknown): boolean {
  if (typeof value !== 'number') return false;
  const seconds = value > 1e11 ? value / 1000 : value;
  return Math.abs(seconds - Date.now() / 1000) < 366 * 86400;
}

/** The matchers, each a check of a value's form; the more telling come first, since `kindOf` takes the first that fits. */
const MATCHERS: Readonly<Record<string, (value: unknown) => boolean>> = {
  uuid: (value) => typeof value === 'string' && UUID.test(value),
  time: isTime,
  'iso-time': (value) => typeof value === 'string' && ISO_TIME.test(value),
  pem: (value) => typeof value === 'string' && /^-----BEGIN [A-Z ]+-----\n[\s\S]+\n-----END [A-Z ]+-----\n?$/.test(value),
  key: (value) => typeof value === 'string' && /^ssk_[0-9a-f]+_[A-Za-z0-9_-]+(@[^\s@]+)?$/.test(value),
  jwt: (value) => typeof value === 'string' && /^[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+$/.test(value),
  hex: (value) => typeof value === 'string' && /^([0-9a-f]{2}){4,}$/i.test(value),
  base64: (value) => typeof value === 'string' && value.length >= 16 && value.length % 4 === 0 && /^[A-Za-z0-9+/]+={0,2}$/.test(value),
  token: (value) => typeof value === 'string' && value.length >= 16 && /^[A-Za-z0-9_-]+$/.test(value),
  opaque: (value) => typeof value === 'string' && value.length >= 16 && /^[A-Za-z0-9+/_-]+={0,2}$/.test(value),
  number: (value) => typeof value === 'number',
  string: (value) => typeof value === 'string',
  // What a request that failed validation is told: a list or a sentence whose wording is the framework's own.
  validation: (value) => Array.isArray(value) || typeof value === 'string',
  any: () => true,
};

/** The kind a `<<kind>>` string names, or undefined for any other value. */
export function matcherOf(expected: unknown): string | undefined {
  if (typeof expected !== 'string') return undefined;
  const kind = /^<<([a-z0-9-]+)>>$/.exec(expected)?.[1];
  return kind !== undefined && kind in MATCHERS ? kind : undefined;
}

/**
 * The most telling matcher every one of the values fits. `base64` is the
 * padded form, whose length is a multiple of four, and `token` the unpadded
 * one of the other alphabet, so a value's length tells most of them apart.
 * Random text of letters and digits alone at such a length fits both and
 * shows neither: it is `opaque`, since a recording that guessed would refuse
 * the next run's value, the first to hold a character of the other alphabet.
 */
export function kindOf(...values: unknown[]): string {
  // A path is text of its own: one of letters and digits alone would pass for base64.
  if (values.every((value) => typeof value === 'string' && value.startsWith('/'))) return 'string';
  const kind = Object.keys(MATCHERS).find((name) => name !== 'opaque' && values.every((value) => MATCHERS[name](value))) ?? 'any';
  return kind === 'base64' && values.every((value) => MATCHERS.token(value)) ? 'opaque' : kind;
}

const show = (value: unknown): string => {
  const text = JSON.stringify(value) ?? 'nothing';
  return text.length > 200 ? `${text.slice(0, 200)}...` : text;
};

/**
 * Where an answer departs from what is expected of it.
 * @param expected The expectation, its `${name}` strings already put back.
 * @param actual What the server answered.
 * @param at The JSON pointer of the two values, for the report.
 * @returns A line per difference; none where the answer holds.
 */
export function differences(expected: unknown, actual: unknown, at = ''): string[] {
  const kind = matcherOf(expected);
  if (kind !== undefined) return MATCHERS[kind](actual) ? [] : [`${at || '/'}: expected <<${kind}>>, got ${show(actual)}`];
  if (Array.isArray(expected)) {
    if (!Array.isArray(actual)) return [`${at || '/'}: expected a list, got ${show(actual)}`];
    const found: string[] = expected.length === actual.length ? [] : [`${at || '/'}: expected ${expected.length} item(s), got ${actual.length}`];
    expected.slice(0, actual.length).forEach((item, index) => found.push(...differences(item, actual[index], `${at}/${index}`)));
    return found;
  }
  if (isRecord(expected)) {
    if (!isRecord(actual) || Array.isArray(actual)) return [`${at || '/'}: expected an object, got ${show(actual)}`];
    const found: string[] = [];
    for (const name of Object.keys(expected)) {
      if (name in actual) found.push(...differences(expected[name], actual[name], `${at}/${name}`));
      else found.push(`${at}/${name}: missing`);
    }
    for (const name of Object.keys(actual)) if (!(name in expected)) found.push(`${at}/${name}: not expected, got ${show(actual[name])}`);
    return found;
  }
  return Object.is(expected, actual) ? [] : [`${at || '/'}: expected ${show(expected)}, got ${show(actual)}`];
}

/**
 * One recording out of two runs' answers.
 * @param first The answer of the first run.
 * @param second The answer of the second.
 * @param at The JSON pointer of the two values, for the error.
 * @returns The first answer, with a matcher wherever the second differs.
 * @throws Error Where the answers differ in shape.
 */
export function merge(first: unknown, second: unknown, at = ''): unknown {
  if (matcherOf(first) !== undefined) return first;
  if (Array.isArray(first) && Array.isArray(second)) {
    if (first.length !== second.length) throw new Error(`${at || '/'}: a list of ${first.length} in one run and ${second.length} in the other; mask it`);
    return first.map((item, index) => merge(item, second[index], `${at}/${index}`));
  }
  if (isRecord(first) && isRecord(second) && !Array.isArray(first) && !Array.isArray(second)) {
    const names = Object.keys(first);
    if (names.length !== Object.keys(second).length || names.some((name) => !(name in second))) {
      throw new Error(`${at || '/'}: keys ${show(names)} in one run and ${show(Object.keys(second))} in the other; capture the key that moves, or mask the object`);
    }
    return Object.fromEntries(names.map((name) => [name, merge(first[name], second[name], `${at}/${name}`)]));
  }
  if (Object.is(first, second)) return first;
  if (isRecord(first) || isRecord(second)) throw new Error(`${at || '/'}: ${show(first)} in one run and ${show(second)} in the other; mask it`);
  return `<<${kindOf(first, second)}>>`;
}

/**
 * A value with the parts a scenario masks replaced by their matchers.
 * @param value An answer's document.
 * @param masks Matcher kinds by JSON pointer, where `*` stands for any one key or index.
 * @returns The masked copy.
 * @throws Error For a kind there is no matcher of.
 */
export function masked(value: unknown, masks: Readonly<Record<string, string>>): unknown {
  let result = value;
  for (const [pointer, kind] of Object.entries(masks)) {
    if (!(kind in MATCHERS)) throw new Error(`No matcher named '${kind}' (mask of ${pointer}).`);
    result = replaceAt(result, pointer.split('/').slice(1), `<<${kind}>>`);
  }
  return result;
}

function replaceAt(value: unknown, path: string[], replacement: string): unknown {
  if (path.length === 0) return replacement;
  const [head, ...rest] = path;
  if (Array.isArray(value)) return value.map((item: unknown, index) => (head === '*' || head === String(index) ? replaceAt(item, rest, replacement) : item));
  if (isRecord(value)) return Object.fromEntries(Object.entries(value).map(([name, item]) => [name, head === '*' || head === name ? replaceAt(item, rest, replacement) : item]));
  return value;
}

/** The value at a JSON pointer, or undefined where the document has none. */
export function at(value: unknown, pointer: string): unknown {
  let found = value;
  for (const name of pointer.split('/').slice(1)) {
    if (!isRecord(found)) return undefined;
    found = found[name];
  }
  return found;
}
