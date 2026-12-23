# The design system, and where it came from

The shell's base layer is **monochrome**: white and black, one hairline weight,
one card radius. The proportions, tokens and screen skeletons are ported from
the four HTML prototypes the operator supplied in `docs/ui/prototype/`
(Vietnamese, "Monochrome & QR Powered"). That directory is reference material,
not shipped code: nothing under `web/` loads it, and `qrcode.min.js` next to it
is not the encoder the shell uses (it uses the `qrcode-generator` package — see
`THIRD-PARTY-NOTICES.md`).

On top of that base sits the **Liquid Metal × Deep Red** direction, ported from
the two redesign prototypes in `.ui-out/ui-web-desktop/`
(`desktop-ui-redesign.html`, `web-ui-redesign.html`). Like the originals, it is
an *override layer*: the base tokens keep their values and the redesign adds
material tokens and re-skins the chrome. The desktop client mirrors the same
table in `crates/openroom-desktop/src/theme.rs` and spends it in `style.rs`.

This file records what was taken, what was changed, and what was deliberately
left out, so the port is auditable rather than remembered.

## Tokens

Defined once, in `web/src/styles/base.css`; every component reads them.

| token | light | dark | used for |
|---|---|---|---|
| `--bg` | `#ffffff` | `#000000` | page |
| `--surface` | `#ffffff` | `#09090b` | cards, top bar, panels |
| `--surface-subtle` | `#f8f9fa` | `#141416` | credential boxes, inset rows |
| `--surface-2` | `#f4f4f4` | `#141416` | pressed controls, hover on a bordered button |
| `--surface-3` | `#e9e9eb` | `#1f1f22` | hover on `--surface-2` |
| `--text` | `#000000` | `#ffffff` | body and headings |
| `--text-muted` | `#555555` | `#88888e` | notes, hints, labels |
| `--border` | `#e0e0e0` | `#27272a` | every hairline |
| `--border-strong` | `#bdbdbd` | `#3f3f46` | dashed empty states |
| `--border-dark` | `#000000` | `#ffffff` | hovered card, hero badge, dialog, preview frame, speaking tile |
| `--accent` | `#000000` | `#ffffff` | the one filled button |
| `--stage` | `#000000` | `#000000` | the meeting stage |
| `--tile-bg` | `#09090b` | `#111113` | video tiles |
| `--dock` / `--dock-ink` | `rgba(18,18,20,.85)` / `#f2f2f3` | `rgba(18,18,20,.85)` / `#f2f2f3` | the in-meeting dock |

Shape: `--radius-sm: 6px` (controls), `--radius: 12px` (panels, previews),
`--radius-lg: 18px` (cards, dialogs); the redesign adds `10px` (small controls),
`16px` (inputs, popovers), `22px` (cards, drawer, modal) and `26px` (the pen
dock). Controls are 44 px, buttons 46 px, the top bar 54 px. Borders are 1.5 px
on cards, inputs and buttons; 1 px on structural hairlines.

### The redesign layer

Three materials only, exactly as in the prototype:

| token | light | dark | used for |
|---|---|---|---|
| `--red` / `--red-hi` / `--red-lo` | `#9e0f1f` / `#d02737` / `#560610` | `#c4172a` / `#f2495b` / `#600711` | the Deep Red family |
| `--lacquer` | gradient of the three reds, 46 %/53 % horizon | same formula | primary buttons, active controls, Leave, the lock state |
| `--chrome` / `--chrome-hi` | white → `#d3d3db` → white metal | `#42424b` → `#040405` → `#24242c` | secondary buttons, dock controls |
| `--glass` | translucent white | translucent black | the dock, pen dock, toolbars, pickers |
| `--edge` / `--rim` / `--glow` | metal hairline / highlight / ambient glow | same roles, dimmer | card edges, floating-bar rims, the stage's corner glows |
| `--stage-metal` | `#f0f0f3` | `#030304` | the brushed Stage backdrop |

The 46% → 53% hard stop is what makes the metal look liquid: keep those
percentages exact. `--stage` itself is unchanged; `--stage-metal` is the
redesign's backdrop, so the base token and the parity roles that pin it keep
their values.

Two rules govern the red family:

- **The reflective lacquer is Leave's alone.** Leave Room (the one irreversible
  control) keeps the deep mirror/glass gradient; every other red control -
  primary CTAs, active dock and pen toggles, checked switches, selected chips -
  is the bright signal red (`#ff1e2d`, hover `#ff3342`, active `#e61020`) with
  white ink and no dark horizon. The tokens are `red_bright*` on the desktop
  and `--red-bright*` on the web.
- **The pen is off on entry.** Joining a room never arms the pen or shows its
  dock. The meeting's Pen control (and the `P` key) toggles it: armed shows the
  floating dock and mounts the ink layer; disarmed hides the dock and unmounts
  the layer, keeping existing strokes on screen. Ink on a shared screen is
  normalised to the video content rectangle, so Fit, 1:1 and a resize keep a
  stroke on the same pixel of the picture.

Typography is **Inter** (OFL), shipped rather than assumed: the TTF files live in
`assets/fonts/` with their license, the desktop embeds them through iced's
`.font()` and the web build copies them into `dist/fonts/` (see
`web/scripts/build.mjs`).

Two deviations from the prototypes, both deliberate:

- **`--text-muted` is darker/lighter than the prototypes' `#888888`.** On white
  that grey is 3.5:1 at the sizes the fine print uses, under the 4.5:1 floor;
  `#555555` is 7.4:1 and looks the same at a glance. The meeting prototype draws
  on black, where `#888888` measures 5.5:1 — above the floor but dimmer than the
  rest of its own text — so the dark theme takes `#88888e` (5.9:1) and keeps one
  value across themes. The axe audit in `docs/ui/a11y.md` is the check.
- **`--ok` is ink, not green.** A monochrome palette has no hue to spend on
  "connected", so the connection badge is a solid ink pill and the word carries
  the state. Red stays for danger/warn because those are the states a person must
  not miss.

## What was ported

- The symmetrical welcome: hero badge, oversized title, two equal cards, the
  host's filled submit and the guest's outlined one.
- The share screen's credential boxes (44 px, mono, 650 weight, `--surface-subtle`)
  and the QR frame at 200 px inside an 18 px mat with a 2 px border.
- The pre-join preview frame with the mic/camera pill floating over it: a
  40 px circle per control on an 80 % black bar with a 14 px gutter.
- The in-meeting stage: black in both themes, 14 px tile radius, name plates and
  flags on translucent black, and a floating dock whose leave control is the one
  filled button.
- The meeting header's clock: mono, muted, tracked `0.05em`, centred in the bar
  and absent below 860 px, as the prototype draws it. Its number is the room's
  real age, counted from the server's `started_at`/`server_now` pair rather than
  from this tab, so a reload or a rejoin does not restart it; when the plan sets a
  deadline, the clock adds the time left after a hairline.
- Type: 800-weight hero (2.3 rem, 1.2 leading — 36.8 px, the prototypes' own
  measure), 750-weight headings with tight tracking, 650-weight labels, mono for
  every ID and passcode. Card titles are 1.25 rem on the welcome, 1.2 rem on the
  dashboard, and selects draw 2 px shorter than inputs, as the prototypes do.
- The redesign's **always-on pen dock**: a floating, foldable, draggable toolbar
  with seven tools, three thicknesses, six swatches and undo/redo/clear, drawing
  on a local canvas over the Stage (`web/src/pen.ts`, `pen.css`; the desktop twin
  is `crates/openroom-desktop/src/pen.rs`). Its ink is local-only and layered per
  surface (Stage, share session, whiteboard page). The desktop whiteboard
  sheet's own toolbar is reduced to Lock / Export / Close (the web sheet keeps
  its full toolbar); on the desktop the dock is the shared tool palette, so the
  board keeps every tool.

## What was not ported, and why

| In the prototypes | In the shell | Reason |
|---|---|---|
| "P2P CORE", "E2EE", "end-to-end encrypted" badges and copy | absent | The product makes no E2EE or P2P claim it cannot prove. |
| `localStorage` for name, room, passcode, host flag | `sessionStorage` for the credential only | A room credential must not outlive the tab (ADR-0019). |
| Prefilled demo values (`Alex`, `Rust-Sync#2026!@node`) | empty fields | No fake data: an empty field says what the product does not know. |
| "Scan a QR" modal with a simulate button | absent | The shell renders a QR; scanning one is a camera feature the server does not implement. |
| Meeting timer as a fixed sample (`00:14:32`) | the room's real age | The prototype's number is hard-coded; the shell counts from the room's creation time on the server, so the badge can never show a meeting that did not happen. |
| Footer link strip to the four prototypes | absent | The prototypes are documentation, not routes. |

## Checking it

- `docs/ui/parity.md` — the gate that compares the shell against the prototypes
  themselves: tokens, computed style per role, block boxes (width and height), and
  a pixel-drift baseline. This is the file that says whether the port still
  matches.
- `docs/ui/index.md` + `docs/ui/screenshots/` — 15 states × 3 viewports × 2
  themes, regenerated by `.\scripts\e2e.ps1 -Audit`.
- `docs/ui/a11y.md` — axe-core over the same states; it reports contrast, so a
  palette change that breaks AA shows up here rather than in review.
- `web/src/styles/` is five files in load order: `base`, `layout`, `components`,
  `screens`, `pen`. A token is added to `base` first; a screen file may only
  consume tokens, never introduce a raw colour. The material values are appended
  as an override layer at the end of each file, the same structure the redesign
  prototypes use.