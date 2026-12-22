/**
 * What differs between two versions of a Bakery recipe, field by field: a
 * list by its items, a script or a Dockerfile by its lines. A step is the
 * same one in both versions by its id, so one that moved shows in the order
 * of the steps and not as another step.
 * @module
 */

import { fields, isRecord, listOf, recordsOf, stringOr, type Fields } from './narrow.ts';

/** A line of a difference; `at` counts from 0 in the version that holds it, the later one for a line in both. */
export interface Row {
  mark: 'same' | 'added' | 'removed' | 'gap';
  text: string;
  at: number;
}

/** A field that differs. */
export interface Change {
  /** A field of the recipe or a step, or an option of the step. */
  field: string;
  rows: Row[];
  /** Whether the field is text of several lines rather than a value or a list. */
  text: boolean;
}

/** What differs in the recipe itself, or in one of its steps. */
export interface Part {
  step: Fields | null;
  state: 'added' | 'removed' | 'changed';
  changes: Change[];
}

/** How a value that is not shown as it is kept reads: a switch, a choice, or a step in the order of the steps. */
export type Say = (field: string, value: unknown) => string;

/** The most pairs of lines compared; past it, what differs is shown whole. */
const MOST_PAIRS = 4_000_000;
/** The unchanged lines kept around a changed one. */
const CONTEXT = 3;
// `action` holds a choice in every kind of step and means one in a download alone.
const CHOICES = new Set(['mode', 'family', 'action', 'category', 'kit', 'placement', 'packs']);

/**
 * The lines two texts share and the ones each has alone, by their longest common subsequence.
 * @param before The earlier lines.
 * @param after The later lines.
 * @returns Every line of both, in order; of a replaced run, the removed lines first.
 */
export function lineDiff(before: readonly string[], after: readonly string[]): Row[] {
  let start = 0;
  while (start < before.length && start < after.length && before[start] === after[start]) start++;
  let end = 0;
  while (end < before.length - start && end < after.length - start && before[before.length - 1 - end] === after[after.length - 1 - end]) end++;
  const rows: Row[] = after.slice(0, start).map((text, at) => ({ mark: 'same', text, at }));
  const left = before.length - end;
  const right = after.length - end;
  const width = right - start + 1;
  let i = start;
  let j = start;
  if ((left - start) * (right - start) <= MOST_PAIRS) {
    // The length of the longest subsequence common to what follows each pair of lines.
    const common = new Uint32Array((left - start + 1) * width);
    const cell = (a: number, b: number): number => (a - start) * width + b - start;
    for (let a = left - 1; a >= start; a--) {
      for (let b = right - 1; b >= start; b--) {
        common[cell(a, b)] = before[a] === after[b] ? common[cell(a + 1, b + 1)] + 1 : Math.max(common[cell(a + 1, b)], common[cell(a, b + 1)]);
      }
    }
    while (i < left && j < right) {
      if (before[i] === after[j]) {
        rows.push({ mark: 'same', text: after[j], at: j });
        i++;
        j++;
      } else if (common[cell(i + 1, j)] >= common[cell(i, j + 1)]) {
        rows.push({ mark: 'removed', text: before[i], at: i });
        i++;
      } else {
        rows.push({ mark: 'added', text: after[j], at: j });
        j++;
      }
    }
  }
  for (; i < left; i++) rows.push({ mark: 'removed', text: before[i], at: i });
  for (; j < right; j++) rows.push({ mark: 'added', text: after[j], at: j });
  return rows.concat(after.slice(right).map((text, at) => ({ mark: 'same', text, at: right + at })));
}

/**
 * The changed rows with a few unchanged ones around them, a `gap` standing for each run left out.
 * @param rows Every row, as `lineDiff` gives them.
 * @returns The rows to show.
 */
export function withContext(rows: readonly Row[]): Row[] {
  const near = new Set<number>();
  rows.forEach((row, index) => {
    if (row.mark === 'same') return;
    for (let at = index - CONTEXT; at <= index + CONTEXT; at++) near.add(at);
  });
  return rows.flatMap((row, index): Row[] => {
    if (near.has(index)) return [row];
    return index === 0 || near.has(index - 1) ? [{ mark: 'gap', text: '', at: row.at }] : [];
  });
}

/** A field's value as lines; none for one left empty. */
function linesOf(field: string, value: unknown, say: Say): string[] {
  if (field === 'family') return [say(field, value ?? '')];
  if (value === undefined || value === null || value === '') return [];
  if (Array.isArray(value)) {
    return listOf(value).map((item) => {
      if (!isRecord(item)) return CHOICES.has(field) ? say(field, item) : String(item);
      return field === 'files' ? `${String(item.name)} (sha256:${(stringOr(item.hash) ?? '').slice(0, 12)})` : `${String(item.name)}=${String(item.value)}`;
    });
  }
  if (typeof value === 'boolean' || CHOICES.has(field)) return [say(field, value)];
  return String(value).split('\n');
}

function changesIn(before: Fields, after: Fields, names: Iterable<string>, say: Say): Change[] {
  return [...new Set(names)].flatMap((field) => {
    const [old, now] = [linesOf(field, before[field], say), linesOf(field, after[field], say)];
    const rows = lineDiff(old, now);
    if (rows.every((row) => row.mark === 'same')) return [];
    return [{ field, rows: withContext(rows), text: [before[field], after[field]].some((value) => typeof value === 'string' && value.includes('\n')) }];
  });
}

/** A step's own fields and its options as one record, without what names it and what the order of the steps shows. */
function flat(step: Fields | undefined): Fields {
  const unread = ['id', 'kind', 'enabled', 'options', ...(step?.kind === 'download' ? [] : ['action'])];
  const own = Object.entries(step ?? {}).filter(([name]) => !unread.includes(name));
  return { ...Object.fromEntries(own), ...fields(step?.options) };
}

const keyOf = (step: Fields): string => `${String(step.kind)} ${String(step.id)}`;

/** What differs in one step; of a step in one version alone, what it sets. */
function stepPart(before: Fields | undefined, after: Fields | undefined, say: Say): Part[] {
  const [old, now] = [flat(before), flat(after)];
  // Every step holds these two, off where they mean nothing: a whole step is shown without them.
  const idle = (name: string): boolean => !(before && after) && ['executable', 'extract'].includes(name) && !old[name] && !now[name];
  const names = [...Object.keys(now), ...Object.keys(old)].filter((name) => !idle(name));
  const changes = changesIn(old, now, names, say);
  if (before && after && !changes.length) return [];
  let state: Part['state'] = 'changed';
  if (!before) state = 'added';
  else if (!after) state = 'removed';
  return [{ step: after ?? before ?? null, state, changes }];
}

/**
 * Compare two versions of a recipe.
 * @param before The earlier version's content.
 * @param after The later version's.
 * @param say How a value that is not shown as it is kept reads.
 * @returns What differs: the recipe's own fields first, then each step in the later version's order, then the steps it lacks. Empty where the two build the same.
 */
export function compareRecipes(before: Fields, after: Fields, say: Say): Part[] {
  const [old, now] = [recordsOf(before.steps), recordsOf(after.steps)];
  const own = changesIn(before, after, ['mode', 'family'], say);
  const order = (steps: Fields[]): string[] => steps.map((step) => `${keyOf(step)} ${String(step.enabled !== false)}`);
  const moved = lineDiff(order(old), order(now));
  if (moved.some((row) => row.mark !== 'same')) {
    const rows = moved.map((row) => ({ ...row, text: `${row.at + 1}. ${say('step', (row.mark === 'removed' ? old : now)[row.at])}` }));
    own.push({ field: 'steps', rows: withContext(rows), text: false });
  }
  own.push(...changesIn(before, after, ['dockerfile', 'files'], say));
  const held = new Map(old.map((step) => [keyOf(step), step]));
  const kept = new Set(now.map(keyOf));
  return [
    ...(own.length ? [{ step: null, state: 'changed', changes: own } satisfies Part] : []),
    ...now.flatMap((step) => stepPart(held.get(keyOf(step)), step, say)),
    ...old.filter((step) => !kept.has(keyOf(step))).flatMap((step) => stepPart(step, undefined, say)),
  ];
}
