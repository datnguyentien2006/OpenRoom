// Text: one place, two catalogs, no literals in components.
//
// `applyI18n()` walks the DOM once and fills every `data-i18n*` slot; dynamic
// strings call `t()` directly. A key missing from the active catalog falls back
// to English, then to the key itself, so a half-translated screen degrades to
// readable English instead of showing raw keys.

import { en } from "./catalog.en";
import { vi } from "./catalog.vi";

export type Lang = "en" | "vi";

const catalogs: Record<Lang, Record<string, string>> = { en, vi };
const LANG_KEY = "zr.lang";

function detect(): Lang {
  try {
    const saved = localStorage.getItem(LANG_KEY);
    if (saved === "en" || saved === "vi") return saved;
  } catch {
    /* storage unavailable: fall through to the navigator hint */
  }
  return navigator.language?.toLowerCase().startsWith("vi") ? "vi" : "en";
}

let lang: Lang = detect();

export const getLang = (): Lang => lang;

export function setLang(next: Lang): void {
  lang = next;
  try {
    localStorage.setItem(LANG_KEY, next);
  } catch {
    /* best effort */
  }
  document.documentElement.lang = next;
  applyI18n(document);
  // Screens with dynamic copy (the control bar) repaint on this.
  document.dispatchEvent(new CustomEvent("zr:lang"));
}

export function t(key: string, params?: Record<string, string | number>): string {
  const active = catalogs[lang];
  const raw = active?.[key] ?? en[key] ?? key;
  if (!params) return raw;
  return raw.replace(/\{(\w+)\}/g, (whole, name: string) => {
    const value = params[name];
    return value === undefined ? whole : String(value);
  });
}

/** Fill every translated slot in `root`. Idempotent; call after a language change. */
export function applyI18n(root: ParentNode = document): void {
  for (const el of root.querySelectorAll<HTMLElement>("[data-i18n]")) {
    const key = el.dataset.i18n;
    if (key) el.textContent = t(key);
  }
  for (const el of root.querySelectorAll<HTMLElement>("[data-i18n-placeholder]")) {
    const key = el.dataset.i18nPlaceholder;
    if (key) el.setAttribute("placeholder", t(key));
  }
  for (const el of root.querySelectorAll<HTMLElement>("[data-i18n-title]")) {
    const key = el.dataset.i18nTitle;
    if (key) el.setAttribute("title", t(key));
  }
  for (const el of root.querySelectorAll<HTMLElement>("[data-i18n-aria-label]")) {
    const key = el.dataset.i18nAriaLabel;
    if (key) el.setAttribute("aria-label", t(key));
  }
}
