// The part of `node:assert/strict` the tests use, for a page.

class AssertionError extends Error {
  constructor(message) {
    super(message);
    this.name = 'AssertionError';
  }
}

const show = (value) => {
  try {
    return value instanceof Uint8Array ? `Uint8Array [${[...value].join(', ')}]` : JSON.stringify(value) ?? String(value);
  } catch {
    return String(value);
  }
};

function same(a, b) {
  if (Object.is(a, b)) return true;
  if (typeof a !== 'object' || typeof b !== 'object' || a === null || b === null) return false;
  if (Object.getPrototypeOf(a) !== Object.getPrototypeOf(b)) return false;
  const keys = Object.keys(a);
  if (keys.length !== Object.keys(b).length) return false;
  return keys.every((key) => Object.hasOwn(b, key) && same(a[key], b[key]));
}

function ok(value, message) {
  if (!value) throw new AssertionError(message ?? `The expression evaluated to a falsy value: ${show(value)}`);
}

function equal(actual, expected, message) {
  if (!Object.is(actual, expected)) throw new AssertionError(message ?? `Expected values to be strictly equal: ${show(actual)} !== ${show(expected)}`);
}

function deepEqual(actual, expected, message) {
  if (!same(actual, expected)) throw new AssertionError(message ?? `Expected values to be strictly deep-equal: ${show(actual)} !== ${show(expected)}`);
}

function match(string, pattern, message) {
  if (typeof string !== 'string' || !pattern.test(string)) throw new AssertionError(message ?? `The input did not match ${pattern}: ${show(string)}`);
}

/** Whether a rejection satisfies what `rejects` was given: a class, a validating function, or a pattern for the message. */
function accepts(error, expected) {
  if (expected === undefined) return true;
  if (expected instanceof RegExp) return expected.test(String(error?.message ?? error));
  if (typeof expected === 'function' && expected.prototype !== undefined && /^class\s/.test(Function.prototype.toString.call(expected))) {
    return error instanceof expected;
  }
  if (typeof expected === 'function') return expected(error) === true;
  return Object.entries(expected).every(([key, value]) => same(error?.[key], value));
}

async function rejects(promise, expected, message) {
  let error;
  try {
    await (typeof promise === 'function' ? promise() : promise);
  } catch (caught) {
    error = caught;
    if (!accepts(error, expected)) throw new AssertionError(message ?? `The rejection is not the one expected: ${error}`);
    return;
  }
  throw new AssertionError(message ?? 'Missing expected rejection');
}

export default { AssertionError, ok, equal, deepEqual, match, rejects };
