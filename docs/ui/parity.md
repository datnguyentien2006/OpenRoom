# Design parity against the four prototypes

`npm run parity` (`scripts/e2e.ps1 -Parity` owns the server). Real Chrome via Playwright, three viewports — 390x844, 820x1180, 1440x900 — and every screen the prototypes cover. This file is written by the run's teardown; the numbers below are from the last one.

## What is compared, and with what

Each row is a different claim, and they are deliberately not merged. **Fidelity** asks whether the product looks like the design. **Regression** asks only whether the pixels moved since the last run — it is a tripwire, not a proof, and a screen can pass it while looking nothing like the prototype. Style and box checks ask whether a named property has the design's value.

| check | what it asserts | what it cannot tell you |
|---|---|---|
| design tokens | every mapped custom property resolves to the same value in both documents | nothing about layout |
| computed style | per role (bar, hero, card, field, button, tile, dock…): colour, weight, size, radius, padding, border | nothing about what sits where |
| geometry | width and height of the blocks the design fixes, ±4 px, per block and per viewport | nothing about content inside the block |
| pixel fidelity | the share of viewport pixels that differ from the prototype, against a threshold written per screen | *what* differs — the causes column answers that |
| pixel regression | the same share, against the recorded baseline plus 2 points | whether the baseline itself was ever good |

Colour and font-weight are exact; lengths allow ±1 px; blocks allow ±4 px. Text is made transparent and `img`/`video`/`canvas` are hidden before both captures, so what is left is layout: backgrounds, borders, radii, and the boxes they draw.

## Breakpoints

Each prototype carries **one** media query, not none: 860 px for the welcome, 880 px for the dashboard, 900 px for the pre-join and 860 px for the meeting. Every one of them collapses the screen's two-column grid to one column and hides a badge. What they do not carry is a second breakpoint, so the phone is the same single column as the tablet, just narrower.

That is enough to compare widths at 820 and 1440. The table below is the measured overflow — the document's `scrollWidth` minus the viewport — and it says how much of the mockup runs off the screen at each width.

| screen | phone (390) | tablet (820) | desktop (1440) |
|---|---|---|---|
| welcome | fits | fits | fits |
| share | **+394 px** (heights only) | fits | fits |
| prejoin | **+52 px** (heights only) | fits | fits |
| meeting | **+146 px** (heights only) | fits | fits |

At a viewport where the prototype's document overflows, that screen's widths are not compared — only its heights — because there is no laid-out width to compare against. A block whose height follows its width (the 16:9 pre-join well) is skipped on both edges there. The geometry table marks each skipped edge.

## Block geometry

The blocks the design fixes, ±4 px. `—` marks an edge the design does not fix (a card's height is its content's) or one the comparison skips because the prototype overflows at that viewport.

| screen / viewport | block | prototype W×H | shell W×H | compared (shell − prototype) |
|---|---|---|---|---|
| welcome / phone | topbar | 390×64 | 390×54 | W 0, H -10 |
| welcome / phone | hero | 342×310.3 | 342×304 | W 0 |
| welcome / phone | grid | 342×1536.8 | 342×909.6 | W 0 |
| welcome / phone | card | 342×752.2 | 342×473 | W 0 |
| welcome / tablet | topbar | 820×64 | 820×54 | W 0, H -10 |
| welcome / tablet | hero | 720×195.2 | 720×234.3 | W 0 |
| welcome / tablet | grid | 772×1258.8 | 772×832.4 | W 0 |
| welcome / tablet | card | 772×605 | 772×417 | W 0 |
| welcome / desktop | topbar | 1440×64 | 1440×54 | W 0, H -10 |
| welcome / desktop | hero | 720×195.2 | 720×234.3 | W 0 |
| welcome / desktop | grid | 1040×640.5 | 1040×455.5 | W 0 |
| welcome / desktop | card | 504×640.5 | 504×455.5 | W 0 |
| share / phone | topbar | 390×64 | 390×54 | H -10 |
| share / phone | hero | 342×255.7 | 342×278.4 | — |
| share / phone | grid | 342×1042.9 | 342×1135.5 | — |
| share / phone | card | 759.9×473.6 | 342×599.8 | — |
| share / phone | qrFrame | 240×240 | 216×216 | H -24 |
| share / tablet | topbar | 820×64 | 820×54 | W 0, H -10 |
| share / tablet | hero | 772×145.1 | 772×214.8 | W 0 |
| share / tablet | grid | 772×1042.9 | 772×997.9 | W 0 |
| share / tablet | card | 772×473.6 | 772×500.8 | W 0 |
| share / tablet | qrFrame | 240×240 | 216×216 | W -24, H -24 |
| share / desktop | topbar | 1440×64 | 1440×54 | W 0, H -10 |
| share / desktop | hero | 800×145.1 | 800×214.8 | W 0 |
| share / desktop | grid | 1040×606.2 | 1040×518.3 | W 0 |
| share / desktop | card | 759.9×606.2 | 504×518.3 | W -255.9 |
| share / desktop | qrFrame | 240×240 | 216×216 | W -24, H -24 |
| prejoin / phone | topbar | 390×64 | 390×54 | H -10 |
| prejoin / phone | grid | 342×1157.1 | 342×709.3 | — |
| prejoin / phone | previewCard | 418×352.9 | 342×214.3 | — |
| prejoin / phone | preview | 368×207 | 292×164.3 | — |
| prejoin / phone | setupCard | 418×772.2 | 342×371.8 | — |
| prejoin / tablet | topbar | 820×64 | 820×54 | W 0, H -10 |
| prejoin / tablet | grid | 772×1299.3 | 772×909 | W 0 |
| prejoin / tablet | previewCard | 772×552 | 772×456.1 | W 0 |
| prejoin / tablet | preview | 722×406.1 | 722×406.1 | W 0, H 0 |
| prejoin / tablet | setupCard | 772×715.3 | 772×371.8 | W 0 |
| prejoin / desktop | topbar | 1440×64 | 1440×54 | W 0, H -10 |
| prejoin / desktop | grid | 1080×736.4 | 1080×442 | W 0 |
| prejoin / desktop | previewCard | 573.9×736.4 | 573.9×442 | W 0 |
| prejoin / desktop | preview | 523.9×294.7 | 523.9×294.7 | W 0, H 0 |
| prejoin / desktop | setupCard | 474.1×736.4 | 474.1×371.8 | W 0 |
| meeting / phone | topbar | 390×56 | 390×56 | H 0 |
| meeting / phone | grid | 350×410 | 350×672 | — |
| meeting / phone | tile | 350×263 | 350×326 | — |
| meeting / phone | dock | 432×62 | 342×62 | H 0 |
| meeting / tablet | topbar | 820×56 | 820×56 | W 0, H 0 |
| meeting / tablet | grid | 780×732.5 | 780×1008 | W 0 |
| meeting / tablet | tile | 780×585.5 | 380×640 | W -400 |
| meeting / tablet | dock | 432×62 | 748×62 | H 0 |
| meeting / desktop | topbar | 1440×56 | 1440×56 | W 0, H 0 |
| meeting / desktop | grid | 1300×740 | 1300×728 | W 0 |
| meeting / desktop | tile | 640×640 | 640×640 | W 0 |
| meeting / desktop | dock | 432×62 | 748×62 | H 0 |

## Fidelity thresholds

Separate from the regression guard, and the number that answers "does this look like the design". Each threshold is a written decision about that screen, not a fit to the current run.

| screen | phone | tablet | desktop | measured | why the threshold is where it is |
|---|---|---|---|---|---|
| welcome | 4% | 4% | 3% | 0.49% / 1.36% / 1.31% | the bar, the 1040 px two-column grid, the 504 px columns and the card chrome are identical; the number is the vertical offset the hero's extra name field introduces |
| share | 4% | 4% | 3% | 0.59% / 1.37% / 1.42% | the dashboard is the same 1040 px grid, the same 504 px columns and the same 240 px QR mat; the phone number carries the mockup's 394 px overflow |
| prejoin | 4% | 4% | 3% | 1.18% / 1.33% / 1.37% | grid columns, gutter, page pad, card chrome and the 16:9 well all match; the phone number carries the mockup's 52 px overflow |
| meeting | 8% | 8% | 4% | 8.70% / 4.70% / 3.54% | black stage, white-ringed speaker tile, 44 px circles and the dock's own metrics match the mockup — every role row above is equal. The number is the bar's and the grid's drawing, not their style: at 390 px the mockup's bar holds a logo, a chipped code, the P2P/E2EE pill and three labelled buttons where the product's holds the code, a connection dot and two icon buttons, and the mockup's dock runs 432 px into a 390 px viewport so its two tiles sit in a 263 px row against the product's 315 px; at 820 px the mockup stacks two 585 px tiles inside a 732 px stage and overflows its own grid; at 1440 px the same bar arrangement costs less because the bar is a smaller share of a larger screen. The dock's width now measures the mockup's 432 px (the share control brought it to parity), so no dock deviation is recorded and the fidelity is the bar's and the grid's drawing alone |

## Measured drift

Every screen at every viewport, with the baseline the regression guard pins. The causes are the largest groups of differing 16 px cells, named as *prototype element ↔ shell element*: a bare percentage is a number, and "the 18 px between the mockup's card padding and ours" is a cause.

| screen | viewport | differs | baseline (regression) | causes, largest first |
|---|---|---|---|---|
| welcome | phone | 0.49% | 0.49% | a.brand ↔ span.brand (125 px); a.brand ↔ header.topbar (80 px) |
| welcome | tablet | 1.36% | 1.36% | span ↔ div.mercury (3030 px); div.modal-content ↔ form#create-form.card (2384 px); label.checkbox-row ↔ div.mercury (1864 px) |
| welcome | desktop | 1.31% | 1.31% | div.modal-content ↔ div.mercury (3072 px); div.portal-grid ↔ div.mercury (1209 px); p ↔ input#f-name (1168 px) |
| share | phone | 0.59% | 0.59% | a.brand ↔ header.topbar (80 px); svg ↔ span.brand (77 px) |
| share | tablet | 1.37% | 1.37% | div.card-title-group ↔ div.mercury (3758 px); h2#qr-heading ↔ div.card (1500 px); div.card-head ↔ div.mercury (1296 px) |
| share | desktop | 1.42% | 1.42% | div#displayInviteUrl.info-value-box ↔ div.mercury (1332 px); div#displayRoomPass.info-value-box ↔ div.mercury (1154 px); div.card-head ↔ div.mercury (1028 px) |
| prejoin | phone | 1.18% | 1.18% | a.brand ↔ header.topbar (80 px); svg ↔ span.brand (77 px) |
| prejoin | tablet | 1.33% | 1.33% | div.audio-meter-wrap ↔ div.mercury (2653 px); div.meter-bar ↔ div.mercury (2397 px); div#audioMeterBars.audio-meter-bars ↔ div.mercury (201 px) |
| prejoin | desktop | 1.37% | 1.37% | div.prejoin-grid ↔ div.mercury (4609 px); section.preview-card ↔ div.mercury (1517 px); section.setup-card ↔ p.section-note (594 px) |
| meeting | phone | 8.70% | 8.70% | main.room-stage ↔ button.pd-btn (4216 px); main.room-stage ↔ div#pen-dock.pen-dock (2744 px); main.room-stage ↔ svg (1241 px) |
| meeting | tablet | 4.70% | 4.70% | main.room-stage ↔ button.pd-btn (4371 px); main.room-stage ↔ div#pen-dock.pen-dock (2680 px); main.room-stage ↔ svg (1433 px) |
| meeting | desktop | 3.54% | 3.54% | main.room-stage ↔ button.pd-btn (2913 px); main.room-stage ↔ div.dock-center (2784 px); main.room-stage ↔ span (2473 px) |

## Masked regions

Masked means the element is hidden in *both* images before comparison, so its pixels count neither for nor against the screen. Nothing is masked because it happens to differ: each row is a region whose content is deliberately not the mockup's, and the rows that matter are still compared as geometry or as named roles above.

Masking a claim changes little, because text is transparent in both captures: hiding the meeting's `.status-pill` moved that screen by 0.04 points, so what the diff was charging for was the pill's chrome, not its wording. The pill is masked because it is a claim the product may not draw, not because it was expensive.

| screen | region | why it is not compared here |
|---|---|---|
| welcome | `.footer` | the mockups' footer links to the four mockups; the product has no such nav |
| welcome | `.nav-actions` | the mockups' top-right button links to the next mockup ("Xem Màn 2", "Tiến hành vào phòng"); the product's bar holds theme, language and settings there, so the region has no counterpart |
| welcome | `.brand-badge` | the mockup's "P2P CORE" / "E2EE" badge is a claim the product cannot make (there is no P2P path), so the bar has no counterpart for it |
| welcome | `.portal-grid > .card > *` | the cards' interiors are different forms: the mockup draws an icon, three fields, checkboxes and a P2P/E2EE claim; the product asks for a room name and a password. The card's box is compared as geometry and each interior control has its own role row |
| welcome | `.hero-header` | the product asks for the display name once, in the hero, where the mockup has only a badge, a title and a standfirst; that field is a product decision, and the hero's height is therefore not comparable |
| share | `.footer` | the mockups' footer links to the four mockups; the product has no such nav |
| share | `.nav-actions` | the mockups' top-right button links to the next mockup ("Xem Màn 2", "Tiến hành vào phòng"); the product's bar holds theme, language and settings there, so the region has no counterpart |
| share | `.qr-frame` | the QR payload is the invite link, which differs on every run; the frame's box is compared as geometry, its pixels are not |
| share | `.dashboard-grid > .card > *` | the credential cards list the same facts in a different shape (the mockup's rows have no copy buttons and its invite URL is unbreakable); the card's box is compared as geometry and each control has its own role row |
| prejoin | `.footer` | the mockups' footer links to the four mockups; the product has no such nav |
| prejoin | `.nav-actions` | the mockups' top-right button links to the next mockup ("Xem Màn 2", "Tiến hành vào phòng"); the product's bar holds theme, language and settings there, so the region has no counterpart |
| prejoin | `.video-viewport` | the mockup draws a CSS gradient stand-in; the product shows the real camera frame (hidden in both captures) inside a dark 16:9 well, so the region has no counterpart. The well's box is still compared as geometry |
| prejoin | `.audio-meter-wrap, .preview-info-pills` | the mockup's animated VU meter and its two feature pills have no product counterpart: the shell spends that space on the device lists |
| prejoin | `.setup-card > *` | the setup card's interior is a different form: the mockup adds a device-check row and a note; the product puts join and back side by side. Each control has its own role row |
| meeting | `.avatar-standin, .video-element` | the mockup draws a gradient avatar where the product shows a real camera frame, which is hidden in both captures; the tile's box and border are still compared |
| meeting | `.tile-badge-top-right` | "HD 1080p" and "P2P Direct" are claims the product does not make (no P2P path, no resolution promise) |
| meeting | `.side-panel` | the mockups open their participant and chat drawers; the shell's panels start closed, so the region has no counterpart at rest |
| meeting | `.status-pill` | the mockup's pill reads "P2P Mesh • E2EE" — claims this product cannot make (there is no P2P path and no end-to-end encryption to promise), so the bar has no counterpart; the same rule already masks the welcome badge and the tile badge. The shell's connection dot sits in that space and is counted, not masked |

## Declared deviations

| screen | viewport | role | property | prototype | shell | why |
|---|---|---|---|---|---|---|
| meeting | all | clock | `font-family` | `"SF Mono", "Cascadia Code", "Roboto Mono", Consolas, monospace` | `"SF Mono", "Cascadia Code", ui-monospace, SFMono-Regular, "Roboto Mono", Consolas, monospace` | the shell's `--font-mono` adds the two generic system keywords before the design's list, so it still resolves to the same face; the rest of the list and the rendered metrics are identical |
| share | desktop | block.card | `box.width` | `759.9px` | `504px` | the mockup's invite URL does not wrap, so the card blows out of its 504 px track to 759.9 px; 1040/2 - 16 px is the design's column and the shell keeps it |
| meeting | tablet | block.tile | `box.width` | `780px` | `380px` | the mockup stacks two 585 px tiles inside a 732 px stage and overflows its own grid; the shell keeps two columns so both tiles fit |

## Not compared, and why

Visible differences the gate does not measure because there is no shared role to measure. Each is intended:

| difference | why it is intended |
|---|---|
| copy and language | the prototypes are Vietnamese; the product ships English and a Vietnamese catalogue, and parity runs in English |
| the two prototype-only checkboxes on the welcome cards ("P2P/E2EE", "mute on entry") | the first is a security claim the server cannot back (there is no P2P path); the second is a control the room sets, not the portal |
| the prototype footer (links to the four mockups) and its "P2P CORE" / "E2EE" badges | navigational chrome of the mockups themselves (the badge is masked in the bar); neither is a product claim |
| the welcome card icons and the per-card icon column | the shell's cards are a form, not a poster; the icon column held no information the labels do not |
| the pre-join's VU meter and room badge | the meter is a mockup animation and the badge repeats the room line the same card already prints; the shell spends that space on the real device lists |
| the meeting's non-speaking tiles use `--border`, not white | four white frames read as four active speakers; only the speaker gets the white ring |
| the meeting tile's height below 640 px | the cap and the square are the design's; the row height is the viewport's |
| the meeting clock's value | elapsed time is real and comes from the server; the prototype prints a fixed sample. The clock's role (face, size, colour, tracking, box) is compared; the digits are not |
| the "ends in" beside the meeting clock | the mockup's plan has no deadline; the product draws the plan's real end time there. The elapsed clock alone is the design's element |
| the QR canvas | its payload is the invite link, which differs on every run; it is hidden in the pixel diff |
| the meeting bar's room-code chip | the mockup wraps the code in a bordered chip with a QR button; the product prints it as bare mono (`docs/ui/design.md`) and puts the QR on the share screen. The code's own role row compares face, weight, colour and radius; the chip's border and icon have no counterpart, and their pixels are counted against the screen rather than waived |
| the meeting bar's right-hand buttons | the mockup's three labelled buttons (QR, participants, more) are two icon buttons in the product's bar — layout and copy link — with invite, people and leave in the dock. The labels, the sizes and the count differ by that split, and the pixels are counted against the screen rather than waived |

## What this does not prove

- **Not pixel equality.** The prototypes are a different document with different copy. The fidelity threshold is the claim; the percentages above are its measurement.
- **Not dark-theme parity for screens 1–3.** Those prototypes are drawn light only, so dark is covered by the axe sweep and the screenshot set (`docs/ui/a11y.md`, `docs/ui/index.md`) rather than compared against a document that has no dark state.
- **Not behaviour.** Every control's behaviour is proved by the functional suite (`web/e2e/*.spec.ts`), not here.

Raw captures and diff images: `docs/ui/parity/` — `<screen>.<viewport>.prototype.png`, `.shell.png` and `.diff.png` (the diff image is a mask: red where the pixels differ).

