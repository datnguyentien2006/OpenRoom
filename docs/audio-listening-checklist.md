# Audio listening checklist — the native client's speaker, by ear

For you to run by hand. Every other check in this project counts frames; none of
them can tell us whether the mix *sounds* right, whether the buffer depth is
audible as a delay, or whether WSLg's audio path survives a real meeting. This is
that check, and it needs a human with speakers or headphones.

Three things are being checked, in order of how much they can fail:

1. **The machine can make a sound at all** (WSLg PulseAudio → cpal → speaker).
2. **The client's own audio path** — 20 decoded-synthetic streams summed by the
   mixer, played to the default device — with xruns, latency and CPU as numbers.
3. **The real path**: real Opus from a real publisher, decoded and mixed by the
   native client, out of the speaker. This is the one that can only be heard.

Everything runs inside WSL, because that is where the native client and the only
sound device this project can reach both are. Nothing here touches Windows audio,
the web client, or the trust store.

## 0. What has to be true before you start

| Check | Command (inside WSL) | Expect |
|---|---|---|
| The packages are installed | `dpkg -l libasound2-dev libasound2-plugins alsa-utils pulseaudio-utils \| grep ^ii` | four lines, all `ii` (logged in `docs/system-changes.md`) |
| ALSA is routed to WSLg's PulseAudio | `cat ~/.asoundrc` | the `pcm.!default { type pulse }` bridge (also in `system-changes.md`) |
| A sound server is reachable | `pactl info \| head -3` | `Server String:` naming a server, protocol version lines |
| There is a sink and a source | `pactl list short sinks; pactl list short sources` | `RDPSink …` and `RDPSource …` |
| ALSA-only clients can hear | `aplay -D default /usr/share/sounds/alsa/Front_Center.wav` | a voice saying "Front Center" from the Windows side |
| ALSA-only clients can record | `arecord -D default -f S16_LE -r 48000 -c 1 -d 3 /tmp/mic.wav && aplay /tmp/mic.wav` | you hear yourself, three seconds late |

If `aplay` says "no such device" the bridge is missing; if it hangs, WSLg's
PulseAudio server is not up (restart WSL with `wsl --shutdown` from Windows).

## 1. The device drill (no network, ~1 minute)

Build the one binary that talks to the device. The feature is **off by default**
so a headless machine still builds; the drill and the client are the only things
that need it.

```bash
bash scripts/wsl-cargo.sh build --release -p zoom-client-media --features audio-device --example audio_device
BIN=$HOME/zoomrs-target/release/examples/audio_device

$BIN caps        # what the device reports
$BIN tone 2      # two seconds of 440 Hz
$BIN mic 5       # a level meter; speak or tap the desk
```

| # | Do | Expect |
|---|---|---|
| 1 | `$BIN caps` | `output:` and `input:` lines naming `Default Audio Device`, `48000 Hz, 2 ch, F32`. A `none (…)` on the output line means stop here. |
| 2 | `$BIN tone 2`, headphones on | A steady, quiet 440 Hz tone for two seconds, no clicks at start or end. The line after it must read `device underruns 1..2` — the callbacks that fire between opening the stream and the first buffer are expected; anything in the dozens is a real x-run. |
| 3 | `$BIN mic 5`, speak normally | The `level` bars move with your voice and fall to near-zero between words; `peak block RMS` should be roughly `0.01–0.2`. Silence for the whole five seconds means WSLg is not carrying the Windows input — enable the Windows input device (Settings → System → Sound → Input) and re-run. |

**How loud the tone should be**: the drill writes at 0.2 full scale, so it is
deliberately quiet but clearly audible. If you hear nothing at all, the problem
is the device, not the mix — go back to step 0.

## 2. The 20-stream mix, 10 minutes (the acceptance measurement)

This is the long one, and it is the milestone's own acceptance: 20 synthetic
participants, each a distinct sine, summed by the mixer and played continuously
for ten minutes.

```bash
$BIN mix 10
```

Headphones on — twenty summed sines are loud and unpleasant, and they are what
the acceptance asks for. While it runs, watch the number of tones: distinct
frequencies (200 Hz to 960 Hz in 40 Hz steps) should all be audible, and no tone
should drop out or buzz for the whole ten minutes.

Record the four lines it prints:

```
mix done: N ticks over ___s wall; device underruns ___, backend errors ___
mixer: ___ frames mixed, ___ starved, ___ dropped, ___ clipped
output latency: peak ___ ms (___ frames ring depth / device rate)
cpu: ___s over ___s wall = ___ of one core
```

What the numbers mean, so a wrong one is recognisable:

- **device underruns** — the ring ran dry during a device callback. A handful at
  the start is the expected startup transient; growth over ten minutes means the
  producer is not keeping up.
- **starved / dropped** are the mixer's own counters, and are *not* the same
  thing: `starved` counts frames no queued stream could fill (the silence between
  two speakers, normal), `dropped` counts frames thrown away because a stream
  outran the device's 200 ms bound (not normal for 20 steady streams).
- **output latency** should sit at the drill's target depth — 160 ms with the
  shipped settings — and must stay inside the mixer's 200 ms bound.
- **cpu** is the whole process, and should be well under one core: this is a sum
  of 20 preallocated queues, not 20 decodes.

## 3. The real path: a real publisher, out of the native client's speaker

The drill proves the device. This proves the product path — network, jitter
buffer, Opus decode, mixer, speaker — with audio that came off the wire.

### 3a. With a real publisher (the meaningful one)

On Windows, in one terminal:

```powershell
cd C:\Zoom-Rust
.\scripts\e2e.ps1 -Serve          # builds the web shell, starts zoomd, prints the URL
```

In Chrome, open the URL, register, **Start a meeting**, and join. On the pre-join
screen allow the microphone and camera. You are now the publisher; whatever you
say is what the native client should play back.

In WSL, build the client *with the feature* and run it against that room:

```bash
bash scripts/wsl-cargo.sh build --release -p zoom-desktop --features audio-device
ZR_SERVER=http://127.0.0.1:8080 ZR_ROOM=<the room id> ZR_NAME=Listen \
  $HOME/zoomrs-target/release/zoom-desktop
```

| # | Do | Expect |
|---|---|---|
| 4 | Let the meeting screen come up | The Chrome tile appears as a live video tile; its log line says `audio output device opened` with the rate and channel count |
| 5 | **Headphones on**, talk into the Windows microphone | Your voice comes out of the WSL client's speaker, roughly a third of a second behind the Windows window — audible delay, no echo (headphones), no robotic artefacts, no dropouts over a minute of continuous speech |
| 6 | Stop talking for ten seconds, then talk again | The first syllable is not clipped and does not "pop" on; that is the jitter buffer and the mixer's silence handling |
| 7 | Watch a full minute | No clicks, no buzzing, no drift from speech to robotic. A repeating buzz is the rail (`clipped` in the mixer counters) or a starved stream being repeated; note which. |

### 3b. With the loopback harness (no microphone, no Chrome)

If you cannot get to a microphone, the same path runs end to end on loopback
with three synthetic publishers replaying a checked-in 440 Hz Opus stream:

```bash
bash scripts/desktop-meeting-run.sh build                       # zoomd + s6-load once
bash scripts/wsl-cargo.sh build --release -p zoom-desktop --features audio-device
bash scripts/desktop-meeting-run.sh run /tmp/listen-probe.json 200 listen 3 120
```

You should hear a **steady 440 Hz tone for about two minutes**. It is one tone,
not three, because all three publishers replay the same fixture — that is the
fixture's design (`audio.opus`, a tone), not a bug.

## 4. What to report back

Copy this and fill it in. The failures and the "felt wrong" lines are worth more
than the passes:

```
caps output/input:                       tone audible (step 2):   y/n
mic meter moved (step 3):                peak block RMS:
mix 10 min: underruns ___  starved ___  dropped ___  clipped ___
            output latency ___ ms      cpu ___ of one core
tones audible in the mix (distinct?):    dropouts/buzz over 10 min:
3a: tile live ___  log line ___  voice audible ___  delay (s) ___
    artefacts / clipping / drift:
3b: tone audible for the full window:    x-runs heard as clicks:  y/n
anything that felt wrong:
```

## 5. Known limits going in, so you do not spend time re-finding them

- **The client receives only.** At M2 the native client publishes no audio and no
  video, so this is one-way: what you hear is the publisher. Its own microphone
  is exercised by step 3 of the drill (`$BIN mic`) and becomes a product path
  when the capture traits land (M3).
- **The drill's 20 streams are synthetic and deliberately not music.** They are
  distinct sines so a dropout is audible; judging "does it sound good" needs
  real content, which is 3a.
- **WSLg's microphone is the Windows default input device**, not a separate one,
  and it goes through RDP like the speaker. Its own latency is not the mixer's.
- **The output latency is a buffer depth, not a clock offset.** 160 ms of buffer
  is what keeps the device fed through a scheduler hiccup; it is added to the
  network delay, not instead of it.
- **A sleeping host is a failed run.** If Windows sleeps, WSLg's audio server
  stops and every later number in that run is meaningless; re-run rather than
  reasoning about it.
- **No device backend on Windows yet.** The desktop crate's device is cpal's ALSA
  host; the Windows build exists but has no audio output path (the Media
  Foundation adapter is M3, `docs/desktop-manual-checklist.md`).

## 6. When you are done

Delete the delegated sudo rule when you have no more sudo work for this
milestone — it is a standing grant, and it should not outlive the task that
needed it:

```bash
# What it currently permits (read it first):
sudo -n -l | grep NOPASSWD
# /etc/sudoers.d/zoomrs-apt — granted for the VA-API packages only:
#   (root) NOPASSWD: /usr/bin/apt-get install -y mesa-va-drivers vainfo mesa-utils vulkan-tools
sudo rm -f /etc/sudoers.d/zoomrs-apt
```

Note what that rule does **not** cover: the audio packages in step 0 were
installed with your own sudo, so removing the file does not affect them.

Nothing else in this checklist needs elevated rights, and `~/.asoundrc` is a
user-level file (deleting it reverts ALSA to having no default device — the
undo is in `docs/system-changes.md`).
