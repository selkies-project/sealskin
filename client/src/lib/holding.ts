/**
 * A button that waits for the server's answer to what it sent.
 * @module
 */

/**
 * Run what a button does with the button held down, so a second click sends nothing while the first is answered.
 * @param button The button; one already held does nothing.
 * @param work What it does.
 */
export async function holding(button: HTMLButtonElement, work: () => Promise<unknown>): Promise<void> {
  if (button.disabled) return;
  const focused = document.activeElement === button;
  button.disabled = true;
  try {
    await work();
  } finally {
    button.disabled = false;
    // The browser takes the focus from a held button, which would send the keyboard back to the top of the page.
    if (focused && (document.activeElement === document.body || document.activeElement === button)) button.focus();
  }
}
