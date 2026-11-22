// Copy with a way out when the modern API is unavailable.
//
// `navigator.clipboard` needs a secure context and, on some browsers, a
// permission. A LAN origin over plain HTTP has neither, and an older browser may
// not expose the API at all. The fallback is the classic hidden-textarea +
// `execCommand("copy")` path; if even that is refused the caller selects the
// value so a manual copy is one keystroke away.

export type CopyOutcome = "copied" | "manual";

export async function copyText(text: string): Promise<CopyOutcome> {
  if (!text) throw new Error("nothing to copy");
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return "copied";
    }
  } catch {
    // Denied or unavailable: the legacy path below is the next attempt.
  }
  if (legacyCopy(text)) return "copied";
  return "manual";
}

function legacyCopy(text: string): boolean {
  const area = document.createElement("textarea");
  area.value = text;
  area.setAttribute("readonly", "");
  area.style.position = "fixed";
  area.style.top = "0";
  area.style.left = "-9999px";
  area.style.opacity = "0";
  document.body.append(area);
  try {
    area.select();
    area.setSelectionRange(0, text.length);
    return document.execCommand("copy");
  } catch {
    return false;
  } finally {
    area.remove();
  }
}

/** Select an element's contents so the person can copy it by hand. */
export function selectText(el: HTMLElement): void {
  const range = document.createRange();
  range.selectNodeContents(el);
  const selection = window.getSelection();
  selection?.removeAllRanges();
  selection?.addRange(range);
}