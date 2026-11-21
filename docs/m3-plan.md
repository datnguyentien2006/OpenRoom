# M3 plan - the send path (the operator's directive, verbatim)

This file is the operator's Part B directive, copied **word for word** from the
message that closed M2 (`docs/system-changes.md` has the M2 half). It is kept
here, unedited, so a restarted session resumes from the file rather than from a
summary: the M2 session was told to stop after Part A and wait for an explicit
"go" before M4, and this is the text that "go" will refer to.

Do not treat this file as a plan *I* wrote. It is the operator's, including its
ordering and its gates. Numbers, licences and UNVERIFIED markings go into the
repo documents named below as each step lands.

---

PART B: M3 SEND PATH (then STOP and wait for my "go" before M4)
 - ADR-0030 codecs, with licences and patent notes (no GPL/x264, no bundled ffmpeg): H.264 encode through
   openh264 (Cisco: the patent grant applies to Cisco's binaries, not to a build from source; state what we
   ship) or another option; Opus through libopus; echo cancellation: choose by MEASUREMENT on a synthetic
   echo path (delay 50 to 200 ms, gain, noise): ERLE of at least 20 dB with no audible near-end damage, or
   adopt a headset-only mode with a visible warning. List every non-Rust dependency in
   docs/desktop-rust-inventory.md.
 - Capture traits with a synthetic source first (animated video, tone); the v4l2 adapter and the Windows
   Media Foundation adapter behind cfg, compile-checked only: WSL2 has no webcam and Windows execution has
   no venue, so mark them UNVERIFIED and extend docs/desktop-manual-checklist.md for me.
 - Simulcast encode q (180p) and h (360p) as the server policy expects; keyframe on PLI (rate-limited);
   bitrate limits from config; mic mute/camera off; host-mute compliance (follow the server's mute mode);
   leave/rejoin.
 - Gate: a real Chrome receives the native client's video and audio through the SFU (getStats: frames
   decoded, expected resolution, totalAudioEnergy growing from the synthetic tone), both rids, and a rid
   switch after a PLI. Measure the encode cost: CPU-ms per frame per layer and the total send-path CPU on
   top of the 20-participant receive cost, on lavapipe and on the hardware renderer.
 - The governor includes the encode cost in its budget; no budget relaxed silently.

Rules unchanged: small commits, no history rewrite, sensitive-pattern scan before pushing, no E2EE/P2P
claims, do not touch SAC, the trust store or .wslconfig without my explicit approval, no sudo outside the
allowed commands, do not touch the web client or its gates beyond what is logged.

OVERRIDE: do PART A ONLY, then STOP after the M2 closure report and wait for my "go". Do NOT start Part B,
even if items 1 to 3 pass. Before you stop, copy the text of Part B (the M3 send path, as given in my
message) verbatim into docs/m3-plan.md and commit it, so a restarted session can resume from the files.
