/**
 * The elements of a page, looked up typed, and values on their way into one.
 * A page's script and its markup are written together, so an element the
 * markup holds is asked for by its id and its tag and is there, and one a
 * page may lack is asked for with `findById`.
 * @module
 */

import { isTag } from './narrow.ts';

/**
 * An element the page's markup holds.
 * @param id The element's id.
 * @param tag Its tag, lowercase, where the caller needs more than any element has.
 * @returns The element.
 * @throws Error Where the page has no such element, which its markup rules out.
 */
export function byId(id: string): HTMLElement;
export function byId<K extends keyof HTMLElementTagNameMap>(id: string, tag: K): HTMLElementTagNameMap[K];
export function byId<K extends keyof HTMLElementTagNameMap>(id: string, tag?: K): HTMLElement {
  const found = document.getElementById(id);
  if (!found || (tag !== undefined && !isTag(found, tag))) throw new Error(`This page has no ${tag || 'element'} #${id}.`);
  return found;
}

/**
 * An element the page may hold.
 * @param id The element's id.
 * @param tag Its tag, lowercase, where the caller needs more than any element has.
 * @returns The element, or null where the page has none of that id and tag.
 */
export function findById(id: string): HTMLElement | null;
export function findById<K extends keyof HTMLElementTagNameMap>(id: string, tag: K): HTMLElementTagNameMap[K] | null;
export function findById<K extends keyof HTMLElementTagNameMap>(id: string, tag?: K): HTMLElement | null {
  const found = document.getElementById(id);
  return found && (tag === undefined || isTag(found, tag)) ? found : null;
}

/**
 * What an input or a text area shows for a value assigned to it: the value's
 * text, and nothing for null, as the DOM's own conversion has it.
 * @param value What is assigned.
 * @returns The text the control takes.
 */
export function inputText(value: unknown): string {
  return value === null ? '' : String(value);
}

/**
 * What an element shows for a value assigned to its `textContent`: the
 * value's text, and nothing for null or undefined, as the DOM's own
 * conversion has it.
 * @param value What is assigned.
 * @returns The text the element takes.
 */
export function textOf(value: unknown): string {
  return value === null || value === undefined ? '' : String(value);
}
