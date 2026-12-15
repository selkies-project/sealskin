/**
 * Confirmation and notice dialogs for the served pages and the shells.
 *
 * One `.modal` the page's stylesheet already lays out (`css/options.css`, or
 * the connect page's copy of it) is built on first use and reused, so no page
 * falls back to the browser's own alert, confirm, and prompt boxes. Each call
 * resolves when the dialog closes: `confirmDialog` with whether the action was
 * confirmed, `noticeDialog` once it was read.
 * @module
 */

import type { Translator } from './i18n.ts';
import { isElement, isTag } from './narrow.ts';

let dialog: HTMLDivElement | null = null;
let close: ((confirmed: boolean) => void) | null = null;

function build(): HTMLDivElement {
  const built = document.createElement('div');
  built.className = 'modal dialog-modal';
  built.setAttribute('role', 'dialog');
  built.setAttribute('aria-modal', 'true');
  built.setAttribute('aria-labelledby', 'dialog-modal-title');
  built.innerHTML = `
    <div class="modal-content" style="max-width: 460px;">
      <div class="modal-header">
        <h3 id="dialog-modal-title"></h3>
        <span class="close-button" data-role="dismiss">&times;</span>
      </div>
      <p id="dialog-modal-message" style="white-space: pre-line;"></p>
      <input id="dialog-modal-value" type="text" readonly hidden style="width: 100%; font-family: var(--font-mono); font-size: 0.85rem;">
      <div class="button-group">
        <button type="button" class="secondary" data-role="dismiss"></button>
        <button type="button" data-role="confirm"></button>
      </div>
    </div>`;
  built.addEventListener('click', (event) => {
    const target = isElement(event.target) ? event.target : null;
    if (event.target === built || target?.closest('[data-role="dismiss"]')) close?.(false);
    else if (target?.closest('[data-role="confirm"]')) close?.(true);
  });
  document.addEventListener('keydown', (event) => {
    if (event.key === 'Escape' && close) close(false);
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
 * @returns Whether the confirming button was pressed.
 */
function open(t: Translator, { title, message, confirm, danger = false, cancel = true, value = '' }: DialogOptions): Promise<boolean> {
  const shown = dialog ?? build();
  if (close) close(false);
  const confirmButton = part(shown, '[data-role="confirm"]', 'button');
  const cancelButton = part(shown, 'button[data-role="dismiss"]', 'button');
  const field = part(shown, '#dialog-modal-value', 'input');
  part(shown, '#dialog-modal-title', 'h3').textContent = title;
  part(shown, '#dialog-modal-message', 'p').textContent = message;
  confirmButton.textContent = confirm;
  confirmButton.className = danger ? 'danger' : 'primary';
  cancelButton.textContent = t('common.cancel');
  cancelButton.hidden = !cancel;
  field.hidden = !value;
  field.value = value;
  const previous = document.activeElement;
  shown.style.display = 'block';
  if (value) field.select();
  else (danger && cancel ? cancelButton : confirmButton).focus();
  return new Promise((resolve) => {
    close = (confirmed) => {
      close = null;
      shown.style.display = 'none';
      if (previous && isFocusable(previous)) previous.focus();
      resolve(confirmed);
    };
  });
}

/**
 * Ask before an action; resolves true when the action is confirmed.
 * @param t Translator.
 * @param options What the dialog shows.
 * @returns Whether the action was confirmed.
 */
export function confirmDialog(t: Translator, options: DialogOptions): Promise<boolean> {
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
