/**
 * The part of `node:assert/strict` the tests use, for a page.
 * @module
 */
import { fields, isRecord } from '../../../src/lib/narrow.ts';

class AssertionError extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'AssertionError';
  }
}

const show = (value: unknown): string => {
  try {
    return value instanceof Uint8Array ? `Uint8Array [${[...value].join(', ')}]` : JSON.stringify(value) ?? String(value);
  } catch {
    return String(value);
  }
};

/**
 * Whether two values are deep-equal as `assert.deepStrictEqual` holds them,
 * as far as the tests compare: primitives, arrays, and plain objects.
 * @param a One value.
 * @param b The other.
 * @returns True where they are.
 */
function same(a: unknown, b: unknown): boolean {
  if (Object.is(a, b)) return true;
  if (!isRecord(a) || !isRecord(b)) return false;
  if (Object.getPrototypeOf(a) !== Object.getPrototypeOf(b)) return false;
  const keys = Object.keys(a);
  if (keys.length !== Object.keys(b).length) return false;
  return keys.every((key) => Object.hasOwn(b, key) && same(a[key], b[key]));
}

function ok(value: unknown, message?: string): asserts value {
  if (!value) throw new AssertionError(message ?? `The expression evaluated to a falsy value: ${show(value)}`);
}

function equal(actual: unknown, expected: unknown, message?: string): void {
  if (!Object.is(actual, expected)) throw new AssertionError(message ?? `Expected values to be strictly equal: ${show(actual)} !== ${show(expected)}`);
}

function deepEqual(actual: unknown, expected: unknown, message?: string): void {
  if (!same(actual, expected)) throw new AssertionError(message ?? `Expected values to be strictly deep-equal: ${show(actual)} !== ${show(expected)}`);
}

function match(string: unknown, pattern: RegExp, message?: string): void {
  if (typeof string !== 'string' || !pattern.test(string)) throw new AssertionError(message ?? `The input did not match ${pattern}: ${show(string)}`);
}

/**
 * Whether a rejection satisfies what `rejects` was given.
 * @param error What the promise rejected with.
 * @param expected A class, a validating function, a pattern for the message, or fields to hold.
 * @returns True where it does.
 */
function accepts(error: unknown, expected: unknown): boolean {
  if (expected === undefined) return true;
  if (expected instanceof RegExp) return expected.test(String(fields(error).message ?? error));
  if (typeof expected === 'function' && expected.prototype !== undefined && /^class\s/.test(Function.prototype.toString.call(expected))) {
    return error instanceof expected;
  }
  if (typeof expected === 'function') return Reflect.apply(expected, undefined, [error]) === true;
  return Object.entries(fields(expected)).every(([key, value]) => same(fields(error)[key], value));
}

async function rejects(promise: Promise<unknown> | (() => Promise<unknown>), expected?: unknown, message?: string): Promise<void> {
  let error: unknown;
  try {
    await (typeof promise === 'function' ? promise() : promise);
  } catch (caught) {
    error = caught;
    if (!accepts(error, expected)) throw new AssertionError(message ?? `The rejection is not the one expected: ${String(error)}`);
    return;
  }
  throw new AssertionError(message ?? 'Missing expected rejection');
}

export default { AssertionError, ok, equal, deepEqual, match, rejects };
