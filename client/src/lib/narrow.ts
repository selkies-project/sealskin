/**
 * Narrowing in place of type assertions. A value whose type the code cannot
 * know (a parsed answer, a stored value, a posted message, a caught error) is
 * checked at the point it arrives and handed on typed, or not at all.
 * @module
 */

/** A value read field by field, each field still to be checked. */
export type Fields = Record<string, unknown>;

/**
 * Whether a value is an object to read fields from.
 * @param value Anything.
 * @returns True for a non-null object, arrays included.
 */
export function isRecord(value: unknown): value is Fields {
  return typeof value === 'object' && value !== null;
}

/**
 * A value as an object to read fields from, or an empty one.
 * @param value Anything.
 * @returns `value` when it is an object, else a fresh empty object.
 */
export function fields(value: unknown): Fields {
  return isRecord(value) ? value : {};
}

/**
 * A value when it is a string.
 * @param value Anything.
 * @returns `value`, or undefined when it is not a string.
 */
export function stringOr(value: unknown): string | undefined {
  return typeof value === 'string' ? value : undefined;
}

/**
 * A value when it is a number.
 * @param value Anything.
 * @returns `value`, or undefined when it is not a number.
 */
export function numberOr(value: unknown): number | undefined {
  return typeof value === 'number' ? value : undefined;
}

/**
 * A value as a list.
 * @param value Anything.
 * @returns `value` when it is an array, else a fresh empty one.
 */
export function listOf(value: unknown): unknown[] {
  return Array.isArray(value) ? value : [];
}

/**
 * A value as a list of objects to read fields from.
 * @param value Anything.
 * @returns The entries of `value` that are objects, in a fresh list; none where it is no array.
 */
export function recordsOf(value: unknown): Fields[] {
  return listOf(value).filter(isRecord);
}

/**
 * The message a caught value carries, where it carries one.
 * @param err The value a `catch` received.
 * @returns Its `message` when that is a string, else undefined.
 */
export function messageOf(err: unknown): string | undefined {
  return isRecord(err) ? stringOr(err.message) : undefined;
}

/**
 * Whether a value is an HTML element of a tag, read from its `tagName` as an
 * element of another frame has it too.
 * @param value Anything.
 * @param tag The tag, lowercase: `button`, `input`, `img`.
 * @returns True for an element of that tag.
 */
export function isTag<K extends keyof HTMLElementTagNameMap>(value: unknown, tag: K): value is HTMLElementTagNameMap[K] {
  return isRecord(value) && typeof value.tagName === 'string' && value.tagName.toLowerCase() === tag;
}

/**
 * Whether a value is an element, read from the `classList` and
 * `parentElement` every element has, so one of another frame counts, as does
 * a test's stand-in for one.
 * @param value Anything.
 * @returns True for an element.
 */
export function isElement(value: unknown): value is Element {
  return isRecord(value) && isRecord(value.classList) && 'parentElement' in value;
}
