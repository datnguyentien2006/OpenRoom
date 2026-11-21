# Phone test checklist — Android Chrome and iOS Safari

The share screen draws a QR code; a phone is what scans it. This is the check
that the QR decodes to the right link, that the link takes a phone into the room,
that camera and microphone permissions behave, and that audio and video actually
cross between a phone and the desktop client. It is a **human, on-hardware**
check; nothing in the automated gate can scan a code with a camera lens.

**Status: BLOCKED, and it is blocked twice over — read §1 before scheduling a
phone.** Both blockers are the same ones `docs/network/second-device.md` records
for any second device, and neither is something this session can fix alone.

## 1. What must be true first (both of these)

| # | Requirement | Why | Where it is written |
|---|---|---|---|
| B1 | The phone can **route** to the server | WSL2 is in NAT mode: its `172.19.x.x` is on a host-only switch the phone cannot address, and the media plane puts that same address into SDP (`http.advertise`), so ICE would fail even if the page loaded | `docs/network/second-device.md` §"What the machine actually looks like" — options **A** (mirrored networking) or **C** (native Windows `zoomd`) unblock it; both need your approval or the MSVC toolchain |
| B2 | The page is a **secure context** | `getUserMedia` (camera + microphone) is refused on a plain `http://` page except on `localhost`. A phone opening `http://192.168.100.189:8080` is **not** `localhost`, so Chrome/Safari will block the prompt and the phone joins with no A/V | this file, §4 — either serve the room over the repo's TLS (`scripts/install-ca.ps1`, port 8443) with a certificate whose SAN covers the LAN address, or accept the phone-side flag workaround |

If B1 is unmet the link loads nothing; if only B2 is unmet the link loads, the
phone joins, and **silently has no camera or microphone** — the failure that
looks like a bug in the room rather than in the browser's security model. Check
B2 first when "the call connects but I can't be heard".

## 2. Before you touch the phone (on the desktop)

| # | Do | Expect |
|---|---|---|
| 1 | Start the server so the phone's link names the **reachable** host, not loopback: `ZR_SERVER=https://192.168.100.189:8443` (or whatever `advertise` is after B1 is fixed) | The client's share screen shows a link beginning with that host, not `127.0.0.1` |
| 2 | In the native client, **Start a meeting** | The share screen appears: room ID, passcode, link, and a **200 px QR code** on the right |
| 3 | Point the desktop's own camera at the QR (or use any QR *reader* that shows the decoded text) and read the string **without opening it** | It must read `<base>/#join=<room>&passcode=<pass>`, with the room and passcode matching the two fields on screen, byte for byte. A room ID containing `#`, `?`, `/`, `&` or a space is percent-encoded (`%23`, `%3F`, …) — that is correct, not a corruption (`link.rs`) |

Step 3 is the test the QR *is* a QR: a code that decodes to a plausible-looking
but different link is the failure this step exists to catch, and it is invisible
if you scan straight into a join.

## 3. Join from the phone

| # | Do | Expect |
|---|---|---|
| 4 | Open the decoded link in the phone's browser | The welcome screen loads with the room ID and passcode **prefilled** — the fragment is read locally and never sent to the server, so the passcode is not in any request log |
| 5 | Tap join | The phone lands in the room and appears in the roster |
| 6 | Grant the camera and microphone prompts | Two prompts (or one combined). **Deny once and re-check:** the phone should join anyway, with its own tile showing the camera-off state rather than failing to join |
| 7 | Confirm the phone's own tile | Its camera preview is live on the phone screen |

## 4. Audio and video across (the direction that works at M2)

The native client is a **receiver at M2** — it subscribes and plays, and
publishes nothing yet (`docs/audio-listening-checklist.md` §5; the send path is
M3). So the testable crossing is **phone → desktop**, plus phone ↔ another
browser if you have one:

| # | Do | Expect |
|---|---|---|
| 8 | Speak into the phone; listen on the desktop | Your voice comes out of the desktop's speaker (this is the real end-to-end audio path, and it also exercises the WSLg speaker if the desktop is the WSL client) |
| 9 | Point the phone at something; watch the desktop | The desktop's tile for the phone shows live video, updating, not frozen |
| 10 | With a second browser participant, speak **both ways** | Each side hears the other — this proves the phone is a full two-way participant even though the desktop is not |
| 11 | Native client → phone | **Not expected at M2.** The phone will not see or hear the desktop client until the M3 send path lands; if you expect it, you will read a correct silence as a bug |

## 5. What to report back

```
server host in the link:                 QR decodes to the screen's room/passcode:  y/n
prefilled on open:                       joined:   y/n
camera prompt: grant/deny/blocked        mic prompt: grant/deny/blocked
own tile live:                           phone -> desktop audio audible:  y/n
phone -> desktop video live:             phone <-> second browser two-way:  y/n
secure context (B2) satisfied by:  TLS / flag / NOT satisfied
anything that felt wrong:
```

## 6. Known limits going in, so a failed step is not re-found twice

- **iOS Safari needs the same secure context**, and its camera/mic prompts are
  per-site and sticky: a denied site stays denied until you clear it in
  Settings → Safari → Advanced → Website Data. A "prompt never appeared" on iOS
  is usually a previous denial, not a code bug.
- **The QR is only as good as the base URL it was built from.** A client started
  against loopback draws a QR that no phone can use; step 1 exists because that
  is the most likely way to fail this checklist.
- **`advertise` and the page host must agree with the ICE candidates.** Even with
  B1 fixed, a link on `192.168.100.189` beside SDP candidates on `172.19.x.x`
  connects signalling and then carries no media — the second half of B1.
- **No TURN.** This is a LAN test on one network; across networks it needs the
  Phase-2 TURN work, and a phone on cellular will not join.
- **Nothing here changes the server, the web client or the trust store.** If B2
  is solved with the dev CA, that is `scripts/install-ca.ps1`, which is a
  documented, revertible step — not a new trust decision.
