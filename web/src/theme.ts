// Theme: light, dark, or follow the system. Persisted per browser.
//
// index.html applies the resolved theme before first paint (inline, to avoid a
// flash); this module is the authority after that — it owns the setting, the
// media-query listener, and the `#b-theme` affordance, which cycles
// system → light → dark.

import { byId } from "./dom";
import { icon } from "./icons";
import { t } from "./i18n";

export type Theme = "system" | "light" | "dark";

const THEME_KEY = "or.theme";
const media = window.matchMedia("(prefers-color-scheme: dark)");

function read(): Theme {
  try {
    const saved = localStorage.getItem(THEME_KEY);
    if (saved === "light" || saved === "dark" || saved === "system") return saved;
  } catch {
    /* storage unavailable */
  }
  return "system";
}

let theme: Theme = read();

export const getTheme = (): Theme => theme;

function resolved(current: Theme): "light" | "dark" {
  if (current === "system") return media.matches ? "dark" : "light";
  return current;
}

function paint(): void {
  document.documentElement.dataset["theme"] = resolved(theme);
  const button = document.getElementById("b-theme");
  if (button) {
    button.replaceChildren(icon(theme === "dark" ? "moon" : theme === "light" ? "sun" : "monitor"));
    button.setAttribute("aria-label", t("nav.theme"));
    button.setAttribute("title", `${t("settings.theme")}: ${t(`theme.${theme}`)}`);
  }
  const select = document.getElementById("set-theme") as HTMLSelectElement | null;
  if (select) select.value = theme;
  // The pen's `ink` strokes resolve `--text` at draw time, so a theme change
  // must repaint them: they keep their layer and history, only their colour
  // follows the mode.
  document.dispatchEvent(new CustomEvent("or:theme"));
}

export function setTheme(next: Theme): void {
  theme = next;
  try {
    localStorage.setItem(THEME_KEY, next);
  } catch {
    /* best effort */
  }
  paint();
}

/** Repaint the affordance when the language changes (its title is translated). */
export function refreshThemeAffordance(): void {
  paint();
}

export function initTheme(): void {
  media.addEventListener("change", () => {
    if (theme === "system") paint();
  });
  paint();
  byId("b-theme").addEventListener("click", () => {
    const order: Theme[] = ["system", "light", "dark"];
    const i = order.indexOf(theme);
    setTheme(order[(i + 1) % order.length] ?? "system");
  });
}
