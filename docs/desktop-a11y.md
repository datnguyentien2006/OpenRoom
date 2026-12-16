# Desktop client — accessibility status

**Status:** M1, first honest audit. Written against iced 0.14.0 as built in
`crates/openroom-desktop`, on the machine in
[`perf/desktop-budgets.md`](perf/desktop-budgets.md).
**Scope:** the native client only. The browser client's audit is separate
([`ui/a11y.md`](ui/a11y.md), axe-core, 90 states, no violations) and says
nothing about this app.

The desktop app ships two languages, a contrast-checked palette and keyboard
navigation between its text fields. It is **not** usable with a screen reader,
and its buttons cannot be reached from the keyboard at all. That is the
toolkit's state, not a missing afternoon of work, and the difference matters
when planning: one of those gaps is fixable here, the other is not.

## What is true today

| Area | Status | Evidence |
|---|---|---|
| Screen-reader tree | **Absent** | No `accesskit` crate anywhere in `Cargo.lock` (0 matches); `iced_winit 0.14.1` declares no accessibility dependency or feature; `winit 0.30.13` is built without its `accesskit` feature. Nothing maps a widget to an OS accessibility node, so assistive technology sees one opaque window. |
| Keyboard: text fields | **Works** | `text_input` implements the toolkit's focusable operation (`iced_widget/src/text_input.rs:691`). The app maps <kbd>Tab</kbd> / <kbd>Shift</kbd>+<kbd>Tab</kbd> to `focus_next` / `focus_previous` (`app.rs::on_key`); the toolkit does not do this by itself. The focused field draws a stronger border (`style::field`, pinned by `a_focused_field_strengthens_its_border`). |
| Keyboard: buttons, checkboxes, togglers | **Absent** | `button.rs`, `checkbox.rs` and `toggler.rs` in `iced_widget 0.14.2` contain no `focusable` implementation and no key handling (0 matches each). They cannot take focus, so <kbd>Tab</kbd> skips them and <kbd>Space</kbd>/<kbd>Enter</kbd> cannot activate them. |
| Keyboard: back out | **Works** | <kbd>Esc</kbd> leaves fullscreen first when the Stage is fullscreen (staying in the meeting), then a second <kbd>Esc</kbd> leaves the meeting; it still leaves the pre-join screen and the share screen; on welcome it does nothing (it is the root). |
| Contrast | **Tested at the token level** | `theme.rs` computes WCAG relative luminance and fails the build if muted text is under 4.5:1 in either theme. Borders, icons and the red leave control are not on that test — they are checked by eye, which is weaker than a test and is stated as such. |
| Language | **Complete** | Vietnamese and English catalogs are enums, and two tests fail if a key is missing in either or if the key sets differ (`i18n::tests`). |
| Motion | **Not addressed** | The grid animates at 30 fps with no reduced-motion setting. A user who asks the OS for less motion gets the same picture. |
| Focus indication | **Partial** | Text fields show it; buttons show hover and press states but never a focus state, because they cannot hold focus. |

## What each gap needs

1. **Screen reader support** needs AccessKit inside iced's winit integration,
   or an adapter that walks the widget tree and publishes it. Both are upstream
   work: the app cannot publish a tree the renderer does not expose. Track
   iced's releases; when the toolkit grows it, the app's work is labelling
   widgets (`text_input`'s placeholder is not a label) and testing with a real
   screen reader on Windows, which is also where the M3 capture work lands.
2. **Focusable buttons** is the same upstream shape plus a smaller local
   option: a wrapper widget that implements the focusable operation and turns
   <kbd>Space</kbd> into its message. That is worth doing if M2 needs it before
   iced does — it is a day, not a milestone, and it must be done once rather
   than per screen.
3. **Reduced motion** is local and cheap: read the platform setting and let
   the grid hold one frame when it is on. It is not done because M1's job was
   to measure the frame path, and freezing it would have changed the
   measurement.

## What was checked by hand

- <kbd>Tab</kbd> moves the focus ring through the welcome form's five fields
  in tree order and <kbd>Shift</kbd>+<kbd>Tab</kbd> back; <kbd>Enter</kbd> in
  the create/join room fields submits that card (the name field deliberately
  does not submit — both cards would then fire at once).
- The focused field's border is visibly stronger in both themes.
- Both languages render without a missing string; the catalog tests are the
  stronger form of this check.

Under WSLg the window manager's own shortcuts work (Alt+Tab window switching,
Super for the shell) — those belong to the compositor and are unaffected by
the gaps above.

## The rule for the next audit

Nothing in this file is aspirational. An entry moves from **Absent** to
**Works** when there is a test or a recorded manual check behind it, the same
rule the performance file uses for a budget: a claim without a run reads
"not measured".