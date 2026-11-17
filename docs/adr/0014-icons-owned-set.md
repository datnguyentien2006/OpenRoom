# ADR-0014 — Icons: an owned 24×24 stroke set, no third-party icon dependency

**Status:** accepted (2026-11-17)
**Decision owner:** operator
**Supersedes:** none

## Context

The shell needs roughly thirty glyphs: microphone and camera (on and off),
people, chat, share, leave, layout, link, settings, theme, language, and the
"not wired yet" menu entries. Two options were on the table: take a permissive
icon set (Lucide/MIT, Feather/MIT, Material Symbols/Apache-2.0) or draw the
glyphs this product actually uses.

The constraint that decided it is the one the UI study produced
([`../ui/apk-ui-study.md`](../ui/apk-ui-study.md)): model the *structure* of the
studied screens, and make the visuals, palette, iconography and copy ours. An
icon set is a visual identity; importing one wholesale imports someone else's.

## Decision

- **`web/src/icons.ts` is the entire icon set**: 24×24, `fill="none"`,
  `stroke="currentColor"`, `stroke-width: 1.7`, round caps and joins.
- Glyphs are inline SVG strings, injected by `icon(name)` and hydrated into
  `[data-icon]` slots by `hydrateIcons()`.
- Icons are **decorative by default** (`aria-hidden="true"`); the control that
  holds one carries the accessible name through `aria-label` or visible text.
  `icon(name, { title })` produces a labelled image only when the glyph *is* the
  content.
- The set is additive: a screen that needs a glyph adds it to `ICONS`, and the
  `IconName` union makes a typo a compile error.

## Consequences

**Good**

- No licence file, no attribution requirement, no sprite fetch, no icon font to
  load: the glyphs are bytes inside the bundle that already ships.
- One visual language, drawn to this product's weights, and trivially themable
  because every glyph inherits `currentColor` (light and dark come free).
- The accessible-name rule is enforced at the call site, where the control is,
  rather than by an icon library's defaults.

**Costs / risks**

- **We own the drawing.** A glyph that reads poorly at 18 px is ours to redraw;
  the set will never be as complete as a 1 500-icon library.
- Coverage is deliberately narrow. If a future screen needs a category we have
  not drawn (say, file-type badges), the choice is draw-or-adopt, and adopting
  would reopen this ADR.
- Stroke geometry is consistent by convention, not by a build-time validator.
  A new glyph is reviewed by eye; `icons.ts` documents the grid it must match.

## Revisit triggers

1. A screen needs an icon category where drawing our own would be a week of
   work rather than an afternoon — adopt a set then, and record the licence.
2. Accessibility feedback that a specific glyph is not recognisable at the sizes
   it ships in.