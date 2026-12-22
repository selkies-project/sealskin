/**
 * The comparison of two recipe versions: the line diff itself, and which
 * fields and steps of a recipe it says differ.
 * @module
 */
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { compareRecipes, lineDiff, withContext, type Row } from '../src/lib/recipe-diff.ts';

const SIGNS = { same: ' ', added: '+', removed: '-', gap: '~' };
const shown = (rows: Row[]): string[] => rows.map((row) => SIGNS[row.mark] + row.text);
const say = (field: string, value: unknown): string => {
  if (field !== 'step') return `${field}:${String(value)}`;
  assert.ok(value instanceof Object && 'kind' in value && 'enabled' in value);
  return `${String(value.kind)}${value.enabled ? '' : ' off'}`;
};
const step = (id: string, kind: string, more: Record<string, unknown> = {}): Record<string, unknown> => ({
  id, kind, note: '', enabled: true, packages: [], files: [], dest: '', executable: false, extract: false, url: '', sha256: '', action: 'save', env: [], script: '', text: '', options: {}, ...more,
});
const recipe = (steps: unknown[], more: Record<string, unknown> = {}): Record<string, unknown> => ({ mode: 'guided', family: '', steps, dockerfile: '', files: [], ...more });
/** What a comparison says, a line for every step and field. */
const said = (before: Record<string, unknown>, after: Record<string, unknown>): unknown[] => compareRecipes(before, after, say)
  .map((part) => [part.step ? part.step.id : '', part.state, ...part.changes.map((change) => [change.field, ...shown(change.rows)])]);

void test('a replaced line is removed, then added, and the lines around it stay', () => {
  assert.deepEqual(shown(lineDiff(['a', 'b', 'c', 'd'], ['a', 'x', 'c', 'd', 'e'])), [' a', '-b', '+x', ' c', ' d', '+e']);
  assert.deepEqual(lineDiff(['a', 'b'], ['b']), [{ mark: 'removed', text: 'a', at: 0 }, { mark: 'same', text: 'b', at: 0 }]);
  assert.deepEqual(lineDiff([], []), []);
});

void test('the rows give both versions back, whatever changed', () => {
  let seed = 7;
  const next = (below: number): number => { seed = (seed * 48271) % 2147483647; return seed % below; };
  for (let run = 0; run < 500; run++) {
    const lines = (): string[] => Array.from({ length: next(12) }, () => 'abc'[next(3)]);
    const [before, after] = [lines(), lines()];
    const rows = lineDiff(before, after);
    assert.deepEqual(rows.filter((row) => row.mark !== 'added').map((row) => row.text), before);
    assert.deepEqual(rows.filter((row) => row.mark !== 'removed').map((row) => row.text), after);
    for (const row of rows) assert.equal((row.mark === 'removed' ? before : after)[row.at], row.text);
  }
});

void test('texts too long to compare line by line show the changed run whole', () => {
  const lines = (name: string): string[] => ['first', ...Array.from({ length: 2500 }, (_, at) => `${name} ${at}`), 'last'];
  const rows = lineDiff(lines('old'), lines('new'));
  assert.equal(rows.length, 5002);
  assert.deepEqual([rows[0].mark, rows[1].mark, rows[2501].mark, rows[5001].mark], ['same', 'removed', 'added', 'same']);
});

void test('unchanged lines far from a change are left out', () => {
  const lines = Array.from({ length: 20 }, (_, at) => String(at));
  assert.deepEqual(shown(withContext(lineDiff(lines, lines.with(10, 'x')))), ['~', ' 7', ' 8', ' 9', '-10', '+x', ' 11', ' 12', ' 13', '~']);
});

void test('versions that build the same have no difference', () => {
  const same = recipe([step('a', 'run', { script: 'true' })], { files: [{ name: 'motd', hash: 'ab', size: 1 }] });
  assert.deepEqual(said(same, structuredClone(same)), []);
});

void test('a step differs by its own fields and options, an unset one by nothing', () => {
  const before = recipe([step('a', 'run', { script: 'one\ntwo' }), step('b', 'env', { env: [{ name: 'A', value: '1' }] }), step('c', 'docker', { options: { version: '', compose: true } })]);
  const after = recipe([step('a', 'run', { script: 'one\n2' }), step('b', 'env', { env: [{ name: 'A', value: '2' }] }), step('c', 'docker', { options: { version: '27', compose: false } })]);
  assert.deepEqual(said(before, after), [
    ['a', 'changed', ['script', ' one', '-two', '+2']],
    ['b', 'changed', ['env', '-A=1', '+A=2']],
    ['c', 'changed', ['version', '+27'], ['compose', '-compose:true', '+compose:false']],
  ]);
});

void test('a step that moved, was left out, came, or went shows in the order of the steps', () => {
  const [a, b, c] = [step('a', 'packages', { packages: ['jq'] }), step('b', 'run', { script: 'true' }), step('c', 'download', { url: 'https://example.com/x' })];
  assert.deepEqual(said(recipe([a, b]), recipe([b, a])), [['', 'changed', ['steps', '-1. packages', ' 1. run', '+2. packages']]]);
  assert.deepEqual(said(recipe([a, b]), recipe([a, { ...b, enabled: false }])), [['', 'changed', ['steps', ' 1. packages', '-2. run', '+2. run off']]]);
  assert.deepEqual(said(recipe([a, b]), recipe([b, c])), [
    ['', 'changed', ['steps', '-1. packages', ' 1. run', '+2. download']],
    ['c', 'added', ['url', '+https://example.com/x'], ['action', '+action:save']],
    ['a', 'removed', ['packages', '-jq']],
  ]);
});

void test('the recipe itself differs by its mode, distribution, Dockerfile, and files', () => {
  const before = recipe([], { files: [{ name: 'motd', hash: '0'.repeat(64), size: 1 }] });
  const after = recipe([], { mode: 'dockerfile', family: 'debian', dockerfile: 'ARG BASE_IMAGE\n', files: [{ name: 'motd', hash: '1'.repeat(64), size: 1 }] });
  assert.deepEqual(said(before, after), [['', 'changed',
    ['mode', '-mode:guided', '+mode:dockerfile'],
    ['family', '-family:', '+family:debian'],
    ['dockerfile', '+ARG BASE_IMAGE', '+'],
    ['files', '-motd (sha256:000000000000)', '+motd (sha256:111111111111)'],
  ]]);
});
