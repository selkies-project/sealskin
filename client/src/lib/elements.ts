/**
 * The elements of a page, looked up typed, and values on their way into one.
 * A page's script and its markup are written together, so an element the
 * markup holds is asked for by its id and its tag and is there, and one a
 * page may lack is asked for with `findById`.
 * @module
 */

import { isElement, isTag } from './narrow.ts';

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

/**
 * The nearest element around an event's target that matches a selector.
 * @param event The event.
 * @param selector What the element matches.
 * @param tag Its tag, lowercase, where the caller needs more than any element has.
 * @returns The element, or null where the target is no element or sits in none that matches.
 */
export function closestTo(event: Event, selector: string): HTMLElement | null;
export function closestTo<K extends keyof HTMLElementTagNameMap>(event: Event, selector: string, tag: K): HTMLElementTagNameMap[K] | null;
export function closestTo<K extends keyof HTMLElementTagNameMap>(event: Event, selector: string, tag?: K): HTMLElement | null {
  const found = isElement(event.target) ? event.target.closest(selector) : null;
  return found instanceof HTMLElement && (tag === undefined || isTag(found, tag)) ? found : null;
}

/**
 * The first element under a root that matches a selector, which the markup holds.
 * @param root Where to look: the document, or an element.
 * @param selector What the element matches.
 * @param tag Its tag, lowercase, where the caller needs more than any element has.
 * @returns The element.
 * @throws Error Where the root holds none, which the markup rules out.
 */
export function query(root: ParentNode, selector: string): HTMLElement;
export function query<K extends keyof HTMLElementTagNameMap>(root: ParentNode, selector: string, tag: K): HTMLElementTagNameMap[K];
export function query<K extends keyof HTMLElementTagNameMap>(root: ParentNode, selector: string, tag?: K): HTMLElement {
  const found = root.querySelector(selector);
  if (!(found instanceof HTMLElement) || (tag !== undefined && !isTag(found, tag))) throw new Error(`This page has no ${selector}.`);
  return found;
}

/**
 * Every HTML element under a root that matches a selector.
 * @param root Where to look: the document, or an element.
 * @param selector What the elements match.
 * @param tag Their tag, lowercase, where the caller needs more than any element has; others are left out.
 * @returns The elements, in document order.
 */
export function queryAll(root: ParentNode, selector: string): HTMLElement[];
export function queryAll<K extends keyof HTMLElementTagNameMap>(root: ParentNode, selector: string, tag: K): HTMLElementTagNameMap[K][];
export function queryAll<K extends keyof HTMLElementTagNameMap>(root: ParentNode, selector: string, tag?: K): HTMLElement[] {
  const found = [...root.querySelectorAll(selector)].filter((element) => element instanceof HTMLElement);
  return tag === undefined ? found : found.filter((element) => isTag(element, tag));
}

/**
 * The value of the control an event happened on.
 * @param event An event of an input, a select, or a text area.
 * @returns The control's value, and nothing where the event's target is no control.
 */
export function valueIn(event: Event): string {
  const { target } = event;
  return isTag(target, 'input') || isTag(target, 'select') || isTag(target, 'textarea') ? target.value : '';
}

/**
 * Whether the checkbox an event happened on is ticked.
 * @param event An event of a checkbox.
 * @returns Its `checked`, and false where the event's target is no input.
 */
export function checkedIn(event: Event): boolean {
  return isTag(event.target, 'input') && event.target.checked;
}

/** A control of a form: what holds a value under a name. */
export type Control = HTMLInputElement | HTMLSelectElement | HTMLTextAreaElement;

/**
 * A form's control of a name.
 * @param root The form, or a part of it.
 * @param name The control's name.
 * @returns The control, or null where the form holds none of that name.
 */
export function named(root: ParentNode, name: string): Control | null {
  const found = root.querySelector(`[name="${name}"]`);
  return isTag(found, 'input') || isTag(found, 'select') || isTag(found, 'textarea') ? found : null;
}

/**
 * A control a page wrote into a form.
 * @param root The form, or a part of it.
 * @param name The control's name.
 * @returns The control.
 * @throws Error Where the form holds none of that name.
 */
export function control(root: ParentNode, name: string): Control {
  const found = named(root, name);
  if (!found) throw new Error(`The form has no ${name}.`);
  return found;
}

/** The code of a key an input method has taken for itself. */
const TAKEN_KEY = 229;

/**
 * Whether a key press is an input method's own, one that takes a word it has composed, say.
 * @param event The press.
 * @returns True also in Safari, which ends the composition before it tells of the key that ended it.
 */
export function composing(event: KeyboardEvent): boolean {
  return event.isComposing || event.keyCode === TAKEN_KEY;
}
