/**
 * The keyboard's place in a list that is drawn anew: what was focused is
 * gone with the old markup, and the browser puts the next Tab at the top of
 * the page.
 * @module
 */

/** What tells an element from its like: its tag, id, and data, and the data of what it stands in. */
function placeOf(element: HTMLElement, container: HTMLElement): string {
  const names = [element.tagName, element.id, JSON.stringify(element.dataset)];
  for (let up = element.parentElement; up && up !== container; up = up.parentElement) if (Object.keys(up.dataset).length) names.push(JSON.stringify(up.dataset));
  return names.join('\n');
}

/**
 * Draw a list, and give the focus back to the control that stands where the focused one stood.
 * @param container What the list is drawn into.
 * @param draw Draws it.
 */
export function keepFocus(container: HTMLElement, draw: () => void): void {
  const held = document.activeElement;
  if (!(held instanceof HTMLElement) || held === container || !container.contains(held)) {
    draw();
    return;
  }
  const alike = (place: string): HTMLElement[] => [...container.querySelectorAll(held.tagName.toLowerCase())]
    .filter((element) => element instanceof HTMLElement).filter((element) => placeOf(element, container) === place);
  const place = placeOf(held, container);
  const at = alike(place).indexOf(held);
  draw();
  if (held.isConnected) return;
  const again = alike(place)[at];
  again?.focus({ preventScroll: true });
  // A button that has nothing more to do where it is now leaves the focus to the one beside it.
  if (again && document.activeElement !== again) {
    const beside = again.parentElement?.querySelector('button:not(:disabled)');
    if (beside instanceof HTMLElement) beside.focus({ preventScroll: true });
  }
}
