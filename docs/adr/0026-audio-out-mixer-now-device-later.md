# ADR-0026 — Audio out: the mixer now, the device behind the trait

**Status:** accepted (2026-11-20), **amended 2026-11-21** — the OS device landed
behind a default-off `audio-device` feature, which supersedes the "deferred to
M3" decision in point 3 (see *Amendment — the device landed* below). The mixer
(`crates/openroom-client-media/src/mixer.rs`) and [`NullDevice`] were implemented and
tested the day this was accepted; the re-check that pointed at M3 is kept below
as the record of why.
**Decision owner:** operator model of the M2 milestone
([`../desktop-architecture.md`](../desktop-architecture.md) §4 lists "audio out"
as M2 content).
**Relates to:** [0009](0009-media-codec.md) decides the codec (Opus);
[0023](0023-native-desktop-client.md) sets the client's native-dependency
posture and the inventory this ADR keeps honest; [0025](0025-opus-in-rust-not-libopus.md)
is the sibling decision — and the asymmetry with it is the point of this one.

## Context

M2 needs audio *out*: a decoded Opus stream per remote participant has to become
sound. Since M0 the shape has been fixed — `openroom-client-media::playback::Playback`
is the device seam, and the crate's own doc calls the policy half "a mixer that
takes one decoded Opus stream per remote participant … out to one device".

Audio decode landed ([ADR-0025](0025-opus-in-rust-not-libopus.md)) and produces
`audio::Pcm`. What was missing is everything after it.

## What the two halves are, and why they are not the same problem

- **The mixer is an algorithm.** Sum N streams, bound the latency, clamp the
  sum. It has no device, it is deterministic, and it can be tested on a machine
  with no sound card — which is exactly the testable part, and exactly the part
  where the product's audio policy lives ("everybody can be heard at once").
- **The device is an OS interface.** There is no *format* to reimplement, in the
  way Opus's RFC was reimplementable in Rust: ALSA, PipeWire and WASAPI are
  kernel/servers reachable only through their own APIs. ADR-0025's reasoning —
  "prefer the pure-Rust implementation when it exists" — has no analogue here,
  because on the other side of the seam there is a C library or a syscall and
  nothing else. That asymmetry is the finding, not a preference.

## The environment, measured this session

*(The numbers below are the state at accept time. They stopped being true on
2026-11-21, when the operator installed the ALSA development packages and the
WSLg PulseAudio bridge — see the amendment at the end. They are kept because they
are why the device was deferred, and a deferral is only honest if its reason is
written down.)*

The development and CI machine is a headless WSL2 Ubuntu 24.04:

```
dpkg -l | grep libasound          -> (nothing)
ls /usr/include/alsa/asoundlib.h  -> (absent)
pkg-config --exists alsa          -> no
ls /usr/lib/x86_64-linux-gnu/libpulse.so* -> (absent); no pactl, no pw-cli
ls /dev/snd                       -> timer only; no card
sudo -n true                      -> "a password is required"
```

Consequences, stated plainly:

- `cpal` (MIT, the obvious choice) is Rust, but on Linux it links `alsa-sys` →
  `libasound.so` and its build script runs `pkg-config --exists alsa`. With no
  `libasound2-dev` and no root to install it, **it cannot be compiled here**, let
  alone run. `rodio` is layered on `cpal` and inherits the same build.
- There is no daemon to talk to either: no PulseAudio, no PipeWire, and no card
  behind them.
- SDL2 with its `bundled` feature compiles its own C, so it would build — but it
  is a large C dependency reaching the same OS API, needs `cmake`, and still has
  no device to open at runtime. It buys nothing this ADR wants.
- The Windows half cannot be compiled on this host at all (the M0 finding: the
  Application Control policy refuses freshly built build scripts, os error 4551).

So an OS device backend added now would be code that **no step of the gate can
compile, run or measure**, on a project whose stated rule is that numbers are
measured rather than assumed.

## Decision

1. **The mixer is M2's audio-out deliverable, and it is implemented and tested
   now.** [`mixer::Mixer`][MIXER] is the policy: it **sums** every participant (two people
   talking is both of them, not one), treats a stream with nothing queued as
   **silence rather than a stall** (the device buffer is always filled from
   whoever has data), keeps latency **bounded** at `MAX_QUEUED_MS` (200 ms),
   and clamps the sum at the **rail**, counting
   the samples it clamps instead of wrapping or overflowing. Gain is per
   participant, applied at mix time so a level change is immediate, and a muted
   participant is still drained so unmuting is not a burst. Conversion to the
   device's rate and channel count happens once, on the way in.

2. **`playback::NullDevice` is the `Playback` implementation for a machine with
   no sound card.** It is not a stub standing in for a working device: it is what
   the audio thread runs on this operator's WSL and on CI, so the mixer and the
   thread run under real timing with a real sink even where nothing is heard. The
   app never grows a `cfg` or an `Option` at the call site.

3. **The OS device is deferred to M3, and the reason is the missing device, not
   the missing code.** *Superseded 2026-11-21; see the amendment below.* M3
   already needs one (capture needs a card, and an echo canceller needs the output
   it is cancelling), so the backend lands in the milestone that can actually
   verify it. The inventory records the candidate and its licence; the choice
   between a uniform `cpal` and per-OS backends is made there, against a machine
   with a card.

## Amendment — the device landed, behind a feature (2026-11-21)

M2 item 2 ("real audio through WSLg") needed to *hear* the mixer, which made the
missing device the blocker rather than a deferral, so point 3 was reversed on its
own reasoning: the reason was the machine, and the machine changed.

What is true now:

- `libasound2-dev` and `libasound2-plugins` are installed (logged in
  [`../system-changes.md`](../system-changes.md)), so `cpal`'s ALSA host builds
  and links.
- WSLg still presents no ALSA card. Audio reaches the Windows host through WSLg's
  PulseAudio server, and a **user-level** `~/.asoundrc` routes ALSA's default PCM
  and control device to libasound2-plugins' `pulse` plugin. Nothing system-wide is
  changed.
- [`crate::device`](../../crates/openroom-client-media/src/device.rs) implements both
  seams with cpal: `CpalPlayback` for [`Playback`][PLAYBACK], `CpalCapture` for the
  new `AudioCapture` trait. It is compiled **only** with `--features audio-device`,
  which is off by default: on Linux it needs `libasound2-dev` at build time, and a
  headless machine must still build and test. The default build and its tests are
  unchanged.
- `crates/openroom-desktop/src/media.rs` opens that device and hands it the mix, so a
  meeting is audible; if the device cannot be opened, the null sink takes over and
  the meeting is silent rather than broken.
- Measured on this host, 20 summed streams at 48 kHz stereo for ten minutes: the
  numbers are in the M2 closure report
  ([`../perf/m2-closure.md`](../perf/m2-closure.md)).
  [`../audio-listening-checklist.md`](../audio-listening-checklist.md) is the
  by-ear check, for the operator.

What the original decision got right, and is now load-bearing:

- **The seam paid for itself.** `Playback` was not rewritten: the device is its
  second implementation, so making the client audible was one `cfg`, one new
  module and two lines in the media thread — not a change to the mixer, the
  pipeline or the screens.
- **The licence question is answered by shipping it behind a flag.** `cpal` (MIT)
  wraps ALSA (**LGPL-2.1+**), and a build that must not carry LGPL simply does not
  turn the feature on. `../desktop-rust-inventory.md` records the row as shipped
  and feature-gated rather than planned.
- **The device ring's depth is a device decision, not a mixer one.** The mixer
  bounds one stream's queue at `MAX_QUEUED_MS` (200 ms); how deep the *device* ring
  is kept is the backend's call, and both the drill and the media thread keep one
  tick plus headroom (160 ms). A deeper ring buys tolerance for a late wake-up and
  costs latency; that trade belongs with whoever writes the device.

Still absent, and unchanged by this amendment: no echo canceller and no reference
signal for one (M3), and no limiter with a release time — the rail is a clamp, and
a clamp is audibly awful exactly when it is wrong. *(Updated 2026-11-23: the
canceller now exists — the pure-Rust `Nlms` in
`crates/openroom-client-media/src/aec.rs`, decided by measurement in
[ADR-0030](0030-m3-codecs-and-send-path-budget.md); at the time it was
*experimental and library-side*. Since the Track 1B acceptance (2026-11-27) the
send path wires the pure-Rust AEC3 by default.)*

[PLAYBACK]: ../../crates/openroom-client-media/src/playback.rs

## Consequences

- M2's "audio out" is half done and said so: the **policy half is done and
  tested**; the **device half is decided but unbuilt**, with this ADR as the
  record rather than a silent gap. The `Playback` trait is unchanged, so nothing
  about finishing it later is a rewrite. *(Superseded 2026-11-21: the device half
  is now built, feature-gated and measured — see the amendment. The trait is still
  unchanged.)*
- The M2 gate — the decode-report split — is untouched by this: it counts decode
  paths, and both codecs already report theirs.
- The native inventory gains one *planned* entry
  (`libasound`/PipeWire/WASAPI) with its licence, and the Linux candidate's
  licence is **LGPL-2.1+**, which is more restrictive than anything currently in
  the table. That is a real reason the device choice is deferred rather than
  guessed: it is a licensing decision as much as a technical one, and it belongs
  with the milestone that links it. *(Updated 2026-11-21: the row now reads
  **shipped, feature-gated** — the LGPL surface exists only in a build that turns
  the feature on, which is how the licence question was actually answered.)*
- What is *not* done and is recorded as such: no echo canceller and no reference
  signal for one (M3), no limiter with a release time (the rail is a clamp), and
  no measurement of mixer cost per participant (it belongs with M2's CPU/RSS
  numbers next to the decode cost). *(2026-11-21: the mixer's cost is now
  measured as a 20-stream mix in the M2 closure report; a per-participant
  breakdown is still open and is M3's, with the encode cost it will sit beside.)
  (2026-11-23: the canceller now exists — the pure-Rust `Nlms` in
  `crates/openroom-client-media/src/aec.rs`, decided by measurement in
  [ADR-0030](0030-m3-codecs-and-send-path-budget.md); the send path's reference
  feed to it is still to come.)*
- Verification for the machine that has a card, so "deferred" cannot quietly
  become "forgotten": the M3 backend is accepted when `cargo test -p
  openroom-client-media` passes with the device compiled in **and** the M2/M5 soak
  hears all participants on one speaker, and when the new shared object appears
  in `ldd` and in the inventory's table in the same commit. *(2026-11-21: the
  first and third of those now hold — `cargo clippy --features audio-device` and
  the crate's tests pass with the device in, and `libasound` is in the inventory.
  The soak listening test is what
  `docs/audio-listening-checklist.md` hands to the operator, and remains theirs to
  run.)*

[`NullDevice`]: ../../crates/openroom-client-media/src/playback.rs
[MIXER]: ../../crates/openroom-client-media/src/mixer.rs
