# ADR-0009 — Media codec: H.264 + Opus, one video codec per room

**Status:** accepted (2026-11-17)
**Decision owner:** operator (D4); evidence added by the S1 spike
**Supersedes:** none

## Context

The product must carry video and audio between browsers and a Rust SFU without
transcoding. Two constraints shape the choice:

1. **One video codec per room.** Mixing codecs across simulcast layers or across
   participants would force either per-receiver transcoding or a re-encode path,
   both of which break the CPU budget and the "payload-level forwarding" property
   that makes an SFU cheap.
2. **Browser support must be universal**, because a meeting product cannot ask a
   participant to install anything.

## Decision

- Video: **H.264 baseline-compatible** (`profile-level-id=42001f`,
  `packetization-mode=1` observed), negotiated as the *first* payload type in the
  SFU's answer. VP8 stays enabled in the config as a fallback for endpoints
  without an H.264 encoder; a room still settles on exactly one codec.
- Audio: **Opus** (48 kHz, in-band FEC). G.711 stays off.
- No transcoding anywhere in the media path. The SFU rewrites RTP headers and
  forwards payloads.
- The SFU's payload-type ordering is configuration, not a client preference — see
  the S1 finding below. Clients may *ask* for H.264; the answer decides.

## Evidence (measured, not assumed)

S1 spike, [`../perf/s1-sfu-spike.md`](../perf/s1-sfu-spike.md):

| Observation | Result |
|---|---|
| Chrome 157 with `setCodecPreferences(H.264)` against default str0m config | negotiated **VP8** — client preference was ignored |
| Same client, SFU config reordered to put H.264 first | negotiated **H.264**, 4/4 sessions, 0 packet loss |
| H.264 encode in headless Chrome on this machine (no real camera) | works — 496 frames encoded, 419/406/418 decoded by three subscribers |
| H.264 forwarding, 100 subscribers, 251.7 Mbps | 0 loss, 0.27 cores, 248 MB RSS |

The "one codec per room" rule is also why the SFU maps a publisher's
`PayloadParams` onto each subscriber's negotiated payload type
(`Writer::match_params`) instead of copying the payload type through: two
subscribers can legitimately have different PT numbers for the same codec.

## Consequences

**Good**

- Payload-level forwarding stays possible; CPU cost per stream is header
  rewriting + SRTP, not encoding.
- H.264 hardware encode/decode is present on the devices that matter (browsers,
  phones, laptops), so CPU on the endpoints stays low.
- H.264 is the codec every WebRTC implementation is required to support.

**Costs / risks**

- **Licensing.** H.264 carries patent-pool obligations (MPEG LA / Access
  Advance / Via LA). A product that ships an H.264 *encoder* needs a licence;
  forwarding encoded payloads is a different question that needs a lawyer, not an
  engineer. Flagged, not resolved.
- H.264 has no royalty-free story, unlike VP8/VP9/AV1. If licensing proves
  unacceptable, the fallback ordering is VP8 (already enabled) and the change is
  a config reorder plus one measurement run — not an architecture change.
- Simulcast with H.264 has less browser-side tooling than VP8 (no SVC, fewer
  layers empirically). If S5 (simulcast/layer policy) shows H.264 simulcast is
  not viable, the decision must be revisited *here*, with measurements, and
  A/V sync and rid-scoped keyframe requests re-tested. That is the trigger this
  ADR exists to catch.
- AV1 is deliberately not adopted: encode cost and browser support are still
  uneven, and it buys nothing for a forward-only SFU.

## Revisit triggers

1. S5 shows H.264 simulcast cannot sustain the 100×25 layer budget.
2. H.264 licensing terms turn out incompatible with distribution.
3. A target device class lacks an H.264 hardware encoder and software encoding
   pushes endpoint CPU past the budget.