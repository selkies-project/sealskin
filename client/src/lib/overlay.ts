/**
 * The dialogs a shell's page opens over its frame: the focus stays in one
 * while it is open, whatever the page in the frame does, and goes back to
 * where it was.
 * @module
 */

/** The dialogs of one page. */
export interface Overlays {
  /** Open a dialog with the focus on a control of it. */
  open(overlay: HTMLElement, first: HTMLElement): void;
  /** Close a dialog, where it is open. */
  close(overlay: HTMLElement): void;
  /** Close whichever is open. */
  dismiss(): void;
}

/**
 * Manage a page's dialogs.
 * @param behind What they stand over, out of reach of the keyboard and of a screen reader meanwhile.
 * @param frame The frame among it, which takes the focus where nothing had it before.
 * @returns The dialogs.
 */
export function overlays(behind: HTMLElement[], frame: HTMLElement): Overlays {
  let shown: { overlay: HTMLElement; first: HTMLElement; opener: Element | null } | null = null;
  // A page that loads in the frame focuses a field of its own, which an inert frame does not keep it from.
  window.addEventListener('blur', () => {
    // The frame's own call has to end first, or it takes the keys though the button shows the focus.
    setTimeout(() => { if (document.activeElement === frame) shown?.first.focus(); });
  });
  const close = (overlay: HTMLElement): void => {
    if (shown?.overlay !== overlay) return;
    const { opener } = shown;
    shown = null;
    overlay.hidden = true;
    for (const element of behind) element.inert = false;
    (opener instanceof HTMLElement && opener !== document.body && opener.isConnected ? opener : frame).focus();
  };
  return {
    open(overlay, first) {
      shown = { overlay, first, opener: shown?.opener ?? document.activeElement };
      for (const element of behind) element.inert = true;
      overlay.hidden = false;
      first.focus();
    },
    close,
    dismiss() { if (shown) close(shown.overlay); },
  };
}
