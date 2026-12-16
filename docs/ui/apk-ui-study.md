# APK UI study — abstract screen structure (clean-room)

Study question, method and evidence live in the Craft Anything ledger at
`openroom-ui.cany/` (brief, plan, findings, 24 evidence records; exported bundle
`openroom-ui.cany/ui-study-evidence.json`). Findings `fnd_1`…`fnd_7` are the
source of everything below.

**What this document is.** An abstract description of how the studied app
organises its screens, navigation, controls and states — written from the
structure the study found, not from anything the app ships. It is the input to
the OpenRoom web UI.

**Clean-room boundary (what was read, what was deliberately not taken).**
*Read:* the manifest's component list, class and package names, and the
existence/role of UI classes. *Not taken, not copied anywhere:* any drawable,
icon, font, layout XML, string text, colour value, exact dimension, animation,
trade dress or Zoom logo/wordmark, and no decompiled code. Every visual in the
OpenRoom UI — palette, type, icons, spacing, copy — is designed independently
(see ADR-0013 and ADR-0014). No resource content is reproduced in this file or
in `openroom-ui.cany/`; the ledger records identifiers and structure only.

---

## 1. Screen inventory (abstract)

The app is a large suite; the study reduced it to the screens a meeting product
needs, grouped by role. Sizes are qualitative.

| # | Screen | Role | Notes |
|---|--------|------|-------|
| S0 | Launcher / entry | cold start, resume, deep link | resolves to the main shell; also a "join by URL" entry |
| S1 | Sign in | authenticate | one of several auth screen states, not the only one |
| S1b | Register / create account | authenticate | separate screen with its own validation |
| S1c | Password recovery + set/reset password | authenticate | separate screens |
| S1d | Verification / device approval / second factor | authenticate | optional, reached only when the account demands it |
| S2 | Home shell | the signed-in hub | **one tabbed container**, not a stack of screens; tabs switch feature areas (meet / messaging / phone / more) |
| S3 | Pre-join (A/V preview) | decide before entering | local preview, device choice, join controls |
| S3w | Waiting room | admitted? | a *state of the join flow*, not a separate top-level destination; local preview + messages while waiting |
| S3f | Join failure | report a refused join | its own screen, not an inline toast |
| S4 | In-meeting | the meeting itself | one container whose content is assembled from parts (see §3) |
| S4p | In-meeting settings | adjust while in the meeting | distinct from global settings |
| S5 | Settings | configure | top-level, with nested option sub-screens |
| S6 | Post-meeting | after the call | end message / feedback, then back to the hub |
| S6b | Leave / end panel | confirm departure | a panel with an explicit choice (leave for me vs end for everyone) |
| S7 | Invite / share | bring others in | reached from home and from in-meeting |
| S8 | Schedule / meeting info | plan and inspect | home-side, not part of the live call |

Reachable-from-meeting surfaces (drawn in §3.3): chat, participants, raise-hand
list, reactions, screen-share, dial pad, polls, activity center, search.

**S0/S1 note.** Cold start (S0) does not show a "home" until there is a
session: the launcher resolves through a small plugin indirection to whichever
main shell applies. The rebuild collapses this: if there is no session, the
first screen is Sign in; the plugin indirection is not modelled.

## 2. Navigation graph (abstract)

```
        cold start
            |
        [S0 entry] --deep link(join)---------------------+
            |                                             |
       session? --no--> [S1 sign in] --+                  |
            |                          | auth variants:   |
           yes                 [S1b register]             |
            |                  [S1c recover/set pw]      |
            |                  [S1d verify/2FA]          |
            v                          |                 |
        [S2 home shell: tabs] <--------+-----------------+
            |   |   |
     create |   |   | join(id or URL)
            |   |   v
            |   | [S3 pre-join] --admission--> [S3w waiting room] --admitted-->
            |   |       |                                                 |
            |   |       | refused                                         v
            |   |       +--> [S3f failure] --> back to [S2]        [S4 in-meeting]
            |   |                                                       |  |  |
            |   +--invite--> [S7 invite] --> back to [S2]              |  |  +--[S4p in-meeting settings]
            +--schedule--> [S8 schedule/info] --> back to [S2]         |  |
                                                                       |  +--[S6b leave/end panel]--> confirm -->
                                                                       |        [S6 post-meeting] --> [S2]
                                                                       |
                                          reachable surfaces (overlays): chat, participants,
                                          raise hand, reactions, share, dial pad, polls...
```

Properties the graph encodes, and which the rebuild keeps:

- **The join flow is linear and gated**: pre-join → (waiting room) → meeting.
  Admission is not the client's decision; the client shows a waiting state and
  waits for the host.
- **The home shell is a tab container**, so "which tab" is local UI state, not a
  navigation destination — switching tabs must not tear down the session.
- **Leaving is a confirm step**, not an immediate action on the button.
- **Failure has a destination** (a failure screen), not just a message.

## 3. In-meeting layout and control grouping

### 3.1 Regions

The meeting screen is assembled, not monolithic. Four regions:

1. **Status/banner strip** (top): meeting identity and transient states
   (connecting, reconnecting, share-in-progress).
2. **Stage** (centre): the tiles. Two arrangements: a **gallery** of equal
   tiles, and a **speaker** arrangement with one dominant tile plus a filmstrip.
   The same region serves screen-share as a special case.
3. **Self view**: a movable small tile of your own camera, distinct from the
   stage.
4. **Control bar** (bottom): the primary actions, grouped and variable by role
   and state.

### 3.2 Control grouping (the part most worth modelling)

The study found the controls are **grouped, not a flat row**, and the grouping
is role- and state-dependent:

- **Audio group**: microphone toggle; the same control expands to a device
  chooser (pick microphone/speaker, test).
- **Video group**: camera toggle; expands to background/effects.
- **Share group**: start/stop share; expands to which surface to share.
- **Participation group**: participants, chat, raise hand, reactions.
- **Host group** (conditional): security (lock, waiting room), host tools,
  polls — present only for the host/co-host.
- **Overflow ("more")**: everything that doesn't fit at the current width —
  the bar sheds controls *into* the overflow at narrow widths rather than
  wrapping.
- **Leave** (separated): deliberately set apart from the others and guarded by
  a confirm, because it is destructive.

Two structural rules to carry over: (a) a control that has a natural sub-choice
opens a **sheet/menu**, it does not navigate away; (b) the bar is
**responsive** — at small widths the secondary groups move into overflow.

### 3.3 Reachable surfaces

Chat, participants, raise hand and reactions are **overlays/panels over the
stage**, not separate screens: the meeting keeps running underneath. The study
shows chat exists in two flavours — out-of-meeting and **in-meeting** — and the
in-meeting one is a panel. Participants is a list with per-row state (muted,
raising hand, role) and host actions per row. Reactions are a small palette of
ephemeral, self-clearing gestures. Raise hand is a queue the host can read.

## 4. State variations (the matrix the UI must express)

| State | Where it shows | What changes |
|-------|----------------|--------------|
| Microphone muted / camera off | control bar + every tile of that person | control shows "off"; the person's tile shows a muted/off indicator instead of/over the picture |
| Someone is speaking | their tile, gallery ordering | an active-speaker emphasis; gallery order follows the speaker |
| Screen share active | stage | share content becomes the stage; gallery shrinks to a filmstrip |
| Waiting for admission | join flow | a waiting state with local preview; no meeting controls |
| Locked / passcode required | join + pre-join | join is refused with a reason; the controls to enter are disabled |
| Connecting / reconnecting | banner | transient, non-blocking; controls may be disabled while it lasts |
| Host vs participant | control bar + participant rows | host-only groups appear; participant rows gain host actions |
| Raised hand | participant row + a queue | a persistent indicator on the row until lowered |
| Leaving / ended | leave panel → post-meeting | destructive confirm; then the end/feedback screen |
| Empty / error | stage + panels | an explicit empty state (no one else yet) and a clear error state, never a blank stage |

## 5. What the rebuild models vs. deliberately differs

**Modelled (structure):** the screen set S1–S6; the tabbed home shell; the
gated linear join flow with a pre-join preview and a waiting state; the
four-region in-meeting layout; grouped + role/state-dependent controls with an
overflow; panels-over-stage for chat/participants/raise-hand/reactions; the
leave confirm; the state matrix in §4.

**Deliberately different:** the visuals, palette, iconography and copy (ours,
per ADR-0013/0014); the launcher/plugin indirection (collapsed to sign-in);
the phone/SIP and clips subsystems (out of scope); multi-account and
enterprise administration; and — for the features the backend does not have yet —
reactions, polls, host controls and whiteboard ship as **disabled shells labelled
"not wired yet"**, not as faked behaviour, while in-meeting chat, raise hand, the
participants panel and screen share are wired end to end. The
rebuild also uses a single web shell where the app is native, so some native-only
affordances (background effects, PiP window) are not modelled this pass.
