// Small accessibility utilities: live announcements, focus moves, toolbar keys.

/**
 * Announce a short status to screen readers through the polite live region.
 * The text is cleared first so repeating the same message is announced again.
 */
export function announce(message: string): void {
  const live = document.getElementById("sr-live");
  if (!live) return;
  live.textContent = "";
  window.setTimeout(() => {
    live.textContent = message;
  }, 30);
}

/** Move focus to a heading (tabindex="-1") when a screen becomes active. */
export function focusHeading(id: string): void {
  const el = document.getElementById(id);
  if (el) el.focus();
}

/**
 * Arrow-key navigation inside a `role="toolbar"`. Focus is moved among the
 * enabled controls; Tab order is left untouched so the toolbar stays a single
 * stop from the surrounding page.
 */
export function toolbarKeys(container: HTMLElement): void {
  container.addEventListener("keydown", (event) => {
    const keys = ["ArrowRight", "ArrowLeft", "Home", "End"];
    if (!keys.includes(event.key)) return;
    const controls = [...container.querySelectorAll<HTMLElement>("button:not([disabled])")];
    if (controls.length === 0) return;
    const current = controls.indexOf(document.activeElement as HTMLElement);
    let next = current;
    if (event.key === "Home") next = 0;
    else if (event.key === "End") next = controls.length - 1;
    else if (event.key === "ArrowRight") next = (current + 1 + controls.length) % controls.length;
    else next = (current - 1 + controls.length) % controls.length;
    event.preventDefault();
    controls[next]?.focus();
  });
}
