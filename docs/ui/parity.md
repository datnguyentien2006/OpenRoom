# Design parity against the four prototypes

`npm run parity` (`scripts/e2e.ps1 -Parity` owns the server). Real Chrome via Playwright, three viewports — 390x844, 820x1180, 1440x900 — and every screen the prototypes cover.

The prototypes are standalone Vietnamese mockups: different copy, a different DOM, and controls the product does not ship. A whole-page diff would therefore measure the translation, not the design, so the gate compares four things that are meant to be identical and records the rest:

| check | what it asserts |
|---|---|
| design tokens | each mapped token resolves to the same value in the prototype and the shell |
| computed style | per role (top bar, hero, card, field, button, tile, dock…): colour, size, weight, radius, padding, border |
| geometry | the height of the roles whose box is the design (bars, inputs, buttons), ±4 px |
| pixel diff | both pages with text and media suppressed, compared with pixelmatch; the ratio is recorded below and asserted against `parity/baseline.json` |

Colour and font-weight are exact; lengths allow ±1 px; boxes allow ±4 px.

Boxes are compared by height only. The prototypes have no responsive layout — at 390 px they still lay out their 759.86 px dashboard column and 418 px pre-join tracks and overflow the viewport — so a width comparison would measure the mockups' missing breakpoints rather than the design.

## Declared deviations

| screen | role | property | prototype | shell | why |
|---|---|---|---|---|---|
| meeting | dockButton | `height` | `44px` | `52px` | the dock's controls are labelled, so they are taller than the prototypes' icon-only circles |
| meeting | dockButton | `border-radius` | `50%` | `10px` | a labelled button is a rounded rectangle; a circle cannot hold a label |
| meeting | dockDanger | `border-radius` | `50%` | `10px` | a labelled button is a rounded rectangle; a circle cannot hold a label |

## Not compared, and why

These are visible differences the gate does not measure because there is no shared role to measure. Each is intended:

| difference | why it is intended |
|---|---|
| copy and language | the prototypes are Vietnamese; the product ships English and a Vietnamese catalogue, and parity runs in English |
| the two prototype-only checkboxes on the welcome cards ("P2P/E2EE", "mute on entry") | the first is a security claim the server cannot back; `mute_mode` exists but is not surfaced on this screen yet |
| the prototype footer (links to the four mockups) and its "P2P CORE" / "E2EE" badges | navigational chrome of the mockups themselves, and claims the product does not make |
| the welcome card icons and the per-card icon column | the shell's cards are a form, not a poster; the icon column held no information the labels do not |
| the room dashboard's device selects, and the meeting's timer / chat panel / QR modal | those surfaces are either not wired or live in the overflow, which ships them disabled and labelled (see `controls.spec.ts`) |
| the pre-join's VU meter and room badge | the meter is a mockup animation and the badge repeats the room line the same card already prints; the shell spends that space on the real device lists |
| the meeting's non-speaking tiles use `--border`, not white | four white frames read as four active speakers; only the speaker gets the white ring |
| the QR canvas | its payload is the invite link, which is different on every run; it is hidden in the pixel diff |

## Pixel diff

Text and media are hidden before the capture, so what remains is the layout: backgrounds, borders, radii, and the boxes they draw. The percentage is **not** a similarity score — it counts structural drift between two documents with different content. It is asserted against `parity/baseline.json` with 2 percentage points of slack so a future change to the stylesheet fails the gate instead of passing unnoticed.

| screen | viewport | mismatched pixels |
|---|---|---|
| welcome | phone | 7.50% |
| welcome | tablet | 9.79% |
| welcome | desktop | 5.21% |
| share | phone | 8.73% |
| share | tablet | 3.92% |
| share | desktop | 3.17% |
| prejoin | phone | 18.66% |
| prejoin | tablet | 8.33% |
| prejoin | desktop | 21.90% |
| meeting | phone | 4.13% |
| meeting | tablet | 2.27% |
| meeting | desktop | 1.74% |

## What this does not prove

- **Not pixel equality.** The prototypes are a different document with different copy; the pixel row above is a drift detector, and the style and box rows are the parity claim.
- **Not dark-theme parity for screens 1–3.** Those prototypes are drawn light only, so dark is covered by the axe sweep and the screenshot set (`docs/ui/a11y.md`, `docs/ui/index.md`) rather than compared against a document that has no dark state.
- **Not behaviour.** Every control's behaviour is proved by the functional suite (`web/e2e/*.spec.ts`), not here.

Raw captures and diff images: `docs/ui/parity/` — `<screen>.<viewport>.prototype.png`, `.shell.png` and `.diff.png`.

