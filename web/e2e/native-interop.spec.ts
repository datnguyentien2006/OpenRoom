// Item 1 — the native client receives a REAL Chrome publisher.
//
// The sibling suites in this directory are browser-to-browser. This one puts
// the shipped Rust client on the *receiving* end: Chrome (the installed one,
// via Playwright) captures fake media and publishes H.264 simulcast (rids q
// and h) plus an Opus tone into the product SFU; `openroom-desktop`, running in
// WSL, joins the same room as a receiver and decodes both. The verdict is read
// from the decode report the client writes (`OPENROOM_BUDGET_PROBE`), not from
// "no exception": frames decoded, errors, keyframe requests, audio decoded.
//
// Opt-in, so the default browser gate is unchanged:
//
//   $env:OPENROOM_INTEROP='1'; .\scripts\e2e.ps1 -Spec native-interop.spec.ts
//
// The browser is the *installed Chrome* on Windows (`channel: "chrome"` in
// playwright.config.ts), driven headless with `--use-fake-device-for-media-
// stream`; media flows over UDP from Chrome (Windows) to openroomd (WSL) at the
// WSL eth0 address the server advertises. The native client is a Linux binary
// in the same WSL instance, so it reaches openroomd on `localhost`.
//
// Deliberately NOT asserted here: per-layer packetization internals (FU-A,
// STAP-A, in-band SPS/PPS). If the receive fails, the failure *name* is
// diagnosed from the client log and the decode report, and reported — that is
// the point of the drill.

import { test, expect } from "@playwright/test";
import { spawn, spawnSync } from "node:child_process";
import { existsSync, readFileSync, rmSync } from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import * as h from "./helpers";

const ROOT_WIN = path.resolve(process.cwd(), "..");
const ROOT_WSL = process.env.OPENROOM_REPO_WSL ?? toWsl(ROOT_WIN);
const DISTRO = process.env.OPENROOM_WSL_DISTRO ?? "Ubuntu-24.04";
const CLIENT =
  process.env.OPENROOM_DESKTOP_BIN ?? "/home/usertiendat/openroom-target/release/openroom-desktop";
// The client's own measurement window in seconds. Long enough to cross two
// forced rid switches and still report a settled decode.
const WINDOW_S = Number(process.env.OPENROOM_INTEROP_WINDOW ?? "60");

function toWsl(p: string): string {
  const q = p.replace(/\\/g, "/");
  const m = q.match(/^([A-Za-z]):\/(.*)$/);
  return m ? `/mnt/${m[1].toLowerCase()}/${m[2]}` : q;
}

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

test("the native client decodes a real Chrome publisher (H.264 simulcast + Opus) through the SFU", async ({
  browser,
}) => {
  // Opt-in: this drill needs the WSL desktop binary and a live openroomd, so it is
  // not part of the default browser gate. Run it with:
  //   $env:OPENROOM_INTEROP='1'; .\scripts\e2e.ps1 -Spec native-interop.spec.ts
  test.skip(
    !process.env.OPENROOM_INTEROP,
    "opt-in interop drill (set OPENROOM_INTEROP=1); needs the WSL desktop client and openroomd",
  );
  const server = process.env.OPENROOM_BASE_URL ?? "http://localhost:8080";
  const ctx = await browser.newContext();
  const alice = await ctx.newPage();
  const recvName = `NativeRecv${Date.now().toString(36)}`;
  const probeWin = path.join(os.tmpdir(), `zr-native-interop-${Date.now()}.json`);
  const probeWsl = toWsl(probeWin);
  rmSync(probeWin, { force: true });

  const pair = { room: "", name: recvName, close: async () => ctx.close() };
  let native: ReturnType<typeof spawn> | undefined;

  try {
    await h.signIn(alice, `e2epub${Date.now().toString(36)}`);
    const room = await h.createRoom(alice);
    pair.room = room;
    console.log(`publisher up in room ${room}`);

    // The SFU must be forwarding alice's two rids before the client joins, so
    // the subscriber's offer is drawn against a publisher that is really live.
    await h.poll(
      async () => h.sfuStats(alice),
      (s) => (s.per_pub ?? []).some((p) => p.video_frames > 30),
      30_000,
      "the Chrome publisher's video reaching the SFU",
    );

    // The directive names "2 simulcast rids, H.264 + Opus": the publisher's own
    // encoder table is where the two layers are visible, so they are asserted
    // here rather than left to the reader's faith.
    const pub = await h.pubStats(alice);
    const rids = [...new Set(pub.map((p) => p.rid).filter((r): r is string => !!r))].sort();
    console.log(`publisher rids: ${rids.join(", ")} (${pub.map((p) => `${p.rid}:${p.frames}`).join(" ")})`);
    expect(rids, "the publisher encodes two simulcast rids").toEqual(["h", "q"]);

    // Launch the native receiver inside WSL. It joins `room`, subscribes to
    // alice, decodes in software and writes the probe when its window closes.
    const cmd =
      `export PATH="$HOME/.cargo/bin:$PATH"; cd ${ROOT_WSL} || exit 1; ` +
      `OPENROOM_SERVER='${server}' OPENROOM_ROOM='${room}' OPENROOM_NAME='${recvName}' ` +
      `OPENROOM_BUDGET_COMMIT='interop' OPENROOM_BUDGET_MACHINE='wsl2-lavapipe' ` +
      `OPENROOM_BUDGET_PROBE='${probeWsl}' OPENROOM_BUDGET_SCREEN='meeting' ` +
      `OPENROOM_BUDGET_SECONDS='${WINDOW_S}' WGPU_BACKEND=vulkan ` +
      `exec '${CLIENT}' > /tmp/openroom-native-interop.log 2>&1`;
    native = spawn("wsl", ["-d", DISTRO, "--", "bash", "-lc", cmd], { stdio: "ignore" });
    native.on("error", (e) => console.log(`native spawn error: ${e.message}`));

    // The receiver's seat, from the room roster. Its public id is what the
    // switch API and the SFU's per-subscriber table are keyed by.
    const recvId = await h.poll(
      async () => (await h.roster(alice)).find((r) => r.name === recvName)?.participant_id,
      (id) => !!id,
      30_000,
      "the native client's seat to appear in the roster",
    );
    console.log(`native receiver seated as ${recvId}`);

    // Wait until the SFU is actually forwarding frames to the receiver's route.
    await h.poll(
      async () => h.sfuStats(alice),
      (s) => ((s.per_sub ?? []).find((x) => x.label === recvId)?.sent_frames ?? 0) > 30,
      40_000,
      "the SFU forwarding video to the native receiver",
    );

    const switchTo = async (to: "q" | "h") => {
      const r = await h.apiJson(alice, `/api/rooms/${encodeURIComponent(room)}/switch`, {
        participant_id: recvId,
        to,
      });
      return { status: r.status, changed: (r.json as { changed?: number })?.changed ?? 0 };
    };

    const sfu0 = await h.sfuStats(alice);
    const mine0 = (sfu0.per_sub ?? []).find((x) => x.label === recvId);
    const sent0 = mine0?.sent_frames ?? 0;
    const sw0 = mine0?.switches ?? 0;

    // A forced layer switch, mid-window: the receiver is decoding while the SFU
    // changes the layer it is handed. `changed` is the SFU's own account of it.
    const down = await switchTo("q");
    console.log(`forced switch -> q: ${JSON.stringify(down)}`);
    await sleep(10_000);
    const up = await switchTo("h");
    console.log(`forced switch -> h: ${JSON.stringify(up)}`);
    await sleep(4_000);
    // Read the SFU's per-subscriber counters *before* the client closes its
    // window: a disconnected seat leaves the table, and a missing row would
    // read as "nothing was forwarded" rather than "the receiver left".
    const sfuMid = await h.sfuStats(alice);
    const mineMid = (sfuMid.per_sub ?? []).find((x) => x.label === recvId);

    // Wait for the client to close its window and write the probe.
    const deadline = Date.now() + (WINDOW_S + 90) * 1000;
    while (!existsSync(probeWin) && Date.now() < deadline) await sleep(1000);

    if (!existsSync(probeWin)) {
      const log = spawnSync("wsl", ["-d", DISTRO, "--", "tail", "-40", "/tmp/openroom-native-interop.log"], {
        encoding: "utf8",
      });
      throw new Error(
        `the native client never wrote ${probeWin}\n--- client log ---\n${log.stdout}`,
      );
    }

    const probe = JSON.parse(readFileSync(probeWin, "utf8")) as {
      media?: {
        decode?: { video?: { software?: { frames?: number; units?: number; errors?: number } }; audio?: { software?: { frames?: number; units?: number; errors?: number } }; keyframe_requests?: number; gaps?: number };
        mix?: { frames_mixed?: number; starved_frames?: number };
        per_slot?: Array<{ label: string; offered: number; skipped: number }>;
      };
      rss?: Record<string, number>;
    };
    const dec = probe.media?.decode;
    const v = dec?.video?.software ?? {};
    const a = dec?.audio?.software ?? {};
    console.log(
      `decode report: video ${v.frames} frames / ${v.units} units / ${v.errors} errors, ` +
        `audio ${a.frames} frames / ${a.units} units / ${a.errors} errors, ` +
        `${dec?.keyframe_requests} plis, ${dec?.gaps} gaps, ` +
        `mix ${probe.media?.mix?.frames_mixed} frames / ${probe.media?.mix?.starved_frames} starved; ` +
        `sfu switches ${sfu0.switches_total}->${sfuMid.switches_total}, ` +
        `forwarded to receiver ${sent0}->${mineMid?.sent_frames} (${sw0}->${mineMid?.switches} switches)`,
    );

    // -- the report's own numbers --------------------------------------------
    expect(probe.media, "the meeting ran: a media snapshot was published").toBeTruthy();
    expect(v.frames ?? 0, "video frames the native decoder produced").toBeGreaterThan(60);
    expect(v.errors ?? 0, "video decode errors").toBe(0);
    expect(a.frames ?? 0, "Opus frames the native decoder produced").toBeGreaterThan(30);
    expect(a.errors ?? 0, "audio decode errors").toBe(0);
    // -- the switch was real and the receiver rode through it ----------------
    expect(
      (sfuMid.switches_total ?? 0) - sfu0.switches_total,
      "the SFU switched the route at least twice (the two forced switches)",
    ).toBeGreaterThanOrEqual(2);
    expect(
      (mineMid?.switches ?? 0) - sw0,
      "the receiver's route carried the two forced switches",
    ).toBeGreaterThanOrEqual(2);
    expect(
      (mineMid?.sent_frames ?? 0) - sent0,
      "the SFU kept forwarding video to the native receiver across the switches",
    ).toBeGreaterThan(50);
    expect(dec?.keyframe_requests ?? -1, "the report carries a keyframe-request count").toBeGreaterThanOrEqual(
      0,
    );
  } finally {
    if (native && native.exitCode === null) {
      spawnSync("wsl", ["-d", DISTRO, "--", "pkill", "-f", "release/openroom-desktop"]);
      native.kill();
    }
    await pair.close();
    rmSync(probeWin, { force: true });
  }
});
