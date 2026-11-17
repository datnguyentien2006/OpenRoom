// A button built from options. Static buttons live in index.html; this is for
// the ones a screen generates (the overflow menu, the empty states).

import { h } from "../dom";
import { icon, type IconName } from "../icons";
import { t } from "../i18n";

export type ButtonOptions = {
  id?: string;
  labelKey: string;
  icon?: IconName;
  showText?: boolean;
  variant?: "primary" | "secondary" | "ghost" | "danger";
  onClick?: (event: MouseEvent) => void;
  disabled?: boolean;
  pressed?: boolean;
};

export function button(opts: ButtonOptions): HTMLButtonElement {
  const classes = ["btn"];
  if (opts.variant === "secondary") classes.push("btn-secondary");
  else if (opts.variant === "ghost") classes.push("btn-ghost");
  else if (opts.variant === "danger") classes.push("btn-danger");
  if (opts.icon && !opts.showText) classes.push("icon-btn");

  const el = h("button", {
    type: "button",
    class: classes.join(" "),
    id: opts.id,
    disabled: opts.disabled ?? false,
  });
  if (opts.icon) el.append(icon(opts.icon));
  if (!opts.icon || opts.showText) el.append(h("span", { text: t(opts.labelKey) }));
  else el.setAttribute("aria-label", t(opts.labelKey));
  if (opts.pressed !== undefined) el.setAttribute("aria-pressed", String(opts.pressed));
  if (opts.onClick) el.addEventListener("click", opts.onClick);
  return el;
}
