/**
 * Confirmation and notice dialogs for the served pages and the shells.
 *
 * One `.modal` the page's stylesheet already lays out (`css/options.css`, or
 * the connect page's copy of it) is built on first use and reused, so no page
 * falls back to the browser's own alert, confirm, and prompt boxes. Each call
 * resolves when the dialog closes: `confirmDialog` with whether the action was
 * confirmed, `choiceDialog` with which of two was chosen, `noticeDialog` once
 * it was read.
 *
 * `holdFocus` gives any window over a page what the keyboard needs of one:
 * the focus goes in, stays in, and goes back, and Escape closes the topmost.
 * @module
 */

import type { Translator } from './i18n.ts';
import { composing } from './elements.ts';
import { isElement, isTag } from './narrow.ts';

/** A window over the page that holds the focus. */
interface Held {
  window: HTMLElement;
  dismiss: (() => void) | undefined;
}

/** The windows open over the page, the topmost last. */
const held: Held[] = [];
let listening = false;

const FOCUSABLE = 'a[href], button, input, select, textarea, [tabindex]:not([tabindex="-1"])';

/** The controls of a window the Tab key stops at, in order. */
function stops(window: HTMLElement): HTMLElement[] {
  return [...window.querySelectorAll(FOCUSABLE)].filter(isFocusable)
    .filter((control) => !control.matches(':disabled, [tabindex="-1"]') && control.getClientRects().length > 0);
}

/** Close the topmost window on Escape, and turn Tab round at its ends. */
function onKey(event: KeyboardEvent): void {
  const top = held.at(-1);
  if (!top) return;
  if (event.key === 'Escape' && top.dismiss && !composing(event)) {
    // One key closes one window, not the page's own under it as well.
    event.preventDefault();
    event.stopPropagation();
    top.dismiss();
  } else if (event.key === 'Tab') {
    const controls = stops(top.window);
    const at = controls.findIndex((control) => control === document.activeElement);
    const inside = top.window.contains(document.activeElement);
    if (inside && (event.shiftKey ? at > 0 : at !== controls.length - 1)) return;
    event.preventDefault();
    controls.at(event.shiftKey ? -1 : 0)?.focus();
  }
}

/**
 * Give an open window the focus and keep it there until it closes.
 * @param window The window, already shown.
 * @param dismiss What Escape does; left out, the window stays open on it.
 * @param first The control to focus, else the window's first that is no close button.
 * @returns Ends the hold and gives the focus back, once the window is hidden.
 */
export function holdFocus(window: HTMLElement, dismiss?: () => void, first?: HTMLElement): () => void {
  if (!listening) document.addEventListener('keydown', onKey, true);
  listening = true;
  const previous = document.activeElement;
  const hold: Held = { window, dismiss };
  held.push(hold);
  const controls = stops(window);
  // A window with nothing to press yet takes the focus itself.
  if (controls.length === 0) window.tabIndex = -1;
  (first ?? controls.find((control) => !control.matches('.close-button, .drawer-head *')) ?? controls[0] ?? window).focus({ preventScroll: true });
  return () => {
    const at = held.indexOf(hold);
    if (at < 0) return;
    held.splice(at, 1);
    if (previous && isFocusable(previous)) previous.focus({ preventScroll: true });
  };
}

let dialog: HTMLDivElement | null = null;
/** The button pressed, or null for a dialog dismissed. */
type Choice = 'confirm' | 'other' | null;

let close: ((choice: Choice) => void) | null = null;

function build(): HTMLDivElement {
  const built = document.createElement('div');
  built.className = 'modal dialog-modal';
  built.setAttribute('role', 'dialog');
  built.setAttribute('aria-modal', 'true');
  built.setAttribute('aria-labelledby', 'dialog-modal-title');
  built.setAttribute('aria-describedby', 'dialog-modal-message');
  built.innerHTML = `
    <div class="modal-content" style="max-width: 460px;">
      <div class="modal-header">
        <h3 id="dialog-modal-title"></h3>
        <span class="close-button" data-role="dismiss" aria-hidden="true">&times;</span>
      </div>
      <p id="dialog-modal-message" style="white-space: pre-line;"></p>
      <input id="dialog-modal-value" type="text" readonly hidden style="width: 100%; font-family: var(--font-mono); font-size: 0.85rem;">
      <div class="button-group">
        <button type="button" class="secondary" data-role="dismiss"></button>
        <button type="button" class="secondary" data-role="other"></button>
        <button type="button" data-role="confirm"></button>
      </div>
    </div>`;
  built.addEventListener('click', (event) => {
    const target = isElement(event.target) ? event.target : null;
    if (event.target === built || target?.closest('[data-role="dismiss"]')) close?.(null);
    else if (target?.closest('[data-role="other"]')) close?.('other');
    else if (target?.closest('[data-role="confirm"]')) close?.('confirm');
  });
  document.body.appendChild(built);
  dialog = built;
  return built;
}

/**
 * A part of the dialog `build` wrote, by its selector.
 * @param root The dialog.
 * @param selector The part's selector.
 * @param tag The tag `build` gave it.
 * @returns The element.
 * @throws Error Where the dialog holds no such part, which `build` rules out.
 */
function part<K extends keyof HTMLElementTagNameMap>(root: Element, selector: string, tag: K): HTMLElementTagNameMap[K] {
  const found = root.querySelector(selector);
  if (!isTag(found, tag)) throw new Error(`The dialog has no ${selector}.`);
  return found;
}

/** Whether an element takes the focus, as the element a dialog opened over does. */
function isFocusable(el: Element): el is HTMLElement {
  return 'focus' in el && typeof el.focus === 'function';
}

/** What a dialog shows. */
export interface DialogOptions {
  title: string;
  message: string;
  /** Label of the confirming button. */
  confirm: string;
  /** Label of a second action beside it. */
  other?: string;
  /** Style the confirming button as destructive and focus Cancel. */
  danger?: boolean;
  /** Offer a Cancel button. */
  cancel?: boolean;
  /** Text shown in a read-only field, selected for copying. */
  value?: string;
}

/**
 * Show the dialog and resolve with the button pressed.
 * @param t Translator, for the Cancel label.
 * @param options What the dialog shows.
 * @returns The button, or null for a dialog dismissed.
 */
function open(t: Translator, { title, message, confirm, other = '', danger = false, cancel = true, value = '' }: DialogOptions): Promise<Choice> {
  const shown = dialog ?? build();
  if (close) close(null);
  const confirmButton = part(shown, '[data-role="confirm"]', 'button');
  const otherButton = part(shown, '[data-role="other"]', 'button');
  const cancelButton = part(shown, 'button[data-role="dismiss"]', 'button');
  const field = part(shown, '#dialog-modal-value', 'input');
  part(shown, '#dialog-modal-title', 'h3').textContent = title;
  part(shown, '#dialog-modal-message', 'p').textContent = message;
  confirmButton.textContent = confirm;
  confirmButton.className = danger ? 'danger' : 'primary';
  otherButton.textContent = other;
  otherButton.hidden = !other;
  cancelButton.textContent = t('common.cancel');
  cancelButton.hidden = !cancel;
  field.hidden = !value;
  field.value = value;
  shown.style.display = 'block';
  const start = value ? field : (danger && cancel ? cancelButton : confirmButton);
  const release = holdFocus(shown, () => close?.(null), start);
  start.scrollIntoView({ block: 'nearest' });
  if (value) field.select();
  return new Promise((resolve) => {
    close = (choice) => {
      close = null;
      shown.style.display = 'none';
      release();
      resolve(choice);
    };
  });
}

/**
 * Ask before an action; resolves true when the action is confirmed.
 * @param t Translator.
 * @param options What the dialog shows.
 * @returns Whether the action was confirmed.
 */
export async function confirmDialog(t: Translator, options: DialogOptions): Promise<boolean> {
  return (await open(t, options)) === 'confirm';
}

/**
 * Ask which of two actions to take, or neither.
 * @param t Translator.
 * @param options What the dialog shows, `other` labelling the second action.
 * @returns The action, or null for neither.
 */
export function choiceDialog(t: Translator, options: DialogOptions & { other: string }): Promise<Choice> {
  return open(t, options);
}

/**
 * Tell the user something; resolves once dismissed.
 * @param t Translator.
 * @param options The title, the message, and a value to copy.
 */
export async function noticeDialog(t: Translator, options: Pick<DialogOptions, 'title' | 'message' | 'value'>): Promise<void> {
  await open(t, { ...options, confirm: t('common.ok'), cancel: false });
}
