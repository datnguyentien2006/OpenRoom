// Section C of the churn/memory round: where a 20-person meeting spends the
// browser's CPU.
//
// One real Chromium client runs the shipped TypeScript UI through the
// anonymous flow and receives 19 streams from the Rust load generator
// (`spikes/s6-load --api-base`, which joins the same room over the product's
// own signalling). The SFU is the shipped one, the layer policy is the
// shipped one, and nothing in the page is stubbed.
//
// What it answers: the upper bound of what any frontend rewrite could save.
// The denominator is the browser's total CPU across its processes (renderer,
// GPU, video decode), the numerator is the JS time the trace charges to our
// own bundle. Both come from the browser itself, via CDP.
//
// Run it:
//   $env:OPENROOM_CLIENTLOAD="1"; .\scripts\e2e.ps1 -Spec clientload.spec.ts
//
// It is skipped unless OPENROOM_CLIENTLOAD is set, because ten minutes of tracing
// has no business inside the ordinary gate.
import { expect, test, CDPSession } from "@playwright/test";
import { spawn, ChildProcess } from "node:child_process";
import fs from "node:fs";
import path from "node:path";

import { accountId, createRoom, poll, roster, signIn, tiles } from "./helpers";

const ENABLED = process.env.OPENROOM_CLIENTLOAD === "1";
const PUBLISHERS = Number(process.env.OPENROOM_CLIENTLOAD_PEERS ?? 19);
const MINUTES = Number(process.env.OPENROOM_CLIENTLOAD_MINUTES ?? 10);
const TRACE_SECONDS = Number(process.env.OPENROOM_CLIENTLOAD_TRACE_SECONDS ?? 60);
const ROOT_WSL = (() => {
  const w = path.resolve(process.cwd(), "..").replace(/\\/g, "/");
  const m = w.match(/^([A-Za-z]):\/(.*)$/);
  return m ? "/mnt/" + m[1].toLowerCase() + "/" + m[2] : w;
})();
const LOADER = `${ROOT_WSL}/spikes/s6-load/target/release/s6-load`;
const ASSETS = `${ROOT_WSL}/spikes/s6-load/assets`;
const DISTRO = process.env.OPENROOM_WSL_DISTRO ?? "Ubuntu-24.04";

test.skip(!ENABLED, "set OPENROOM_CLIENTLOAD=1 to run the 10-minute client-load audit");
test.setTimeout((MINUTES + 6) * 60_000);

type Metrics = Record<string, number>;
type ProcInfo = { type: string; id: number; cpuTime: number; name?: string };

async function metrics(cdp: CDPSession): Promise<Metrics> {
  const { metrics: m } = await cdp.send("Performance.getMetrics");
  const out: Metrics = {};
  for (const e of m as Array<{ name: string; value: number }>) out[e.name] = e.value;
  return out;
}

async function procs(cdp: CDPSession): Promise<ProcInfo[]> {
  const { processInfo } = await cdp.send("SystemInfo.getProcessInfo");
  return processInfo as ProcInfo[];
}

/** Read a tracing stream to completion. `IO.read` marks whether each chunk is
 *  base64 (it is only base64 when the protocol says so), so the flag decides
 *  how the string becomes bytes. */
async function readStream(cdp: CDPSession, handle: string): Promise<Buffer> {
  const parts: Buffer[] = [];
  for (;;) {
    const chunk = (await cdp.send("IO.read", { handle, size: 4 * 1024 * 1024 })) as {
      data: string;
      base64Encoded?: boolean;
      eof: boolean;
    };
    parts.push(Buffer.from(chunk.data, chunk.base64Encoded ? "base64" : "latin1"));
    if (chunk.eof) break;
    if (parts.reduce((n, b) => n + b.length, 0) > 512 * 1024 * 1024) break;
  }
  return Buffer.concat(parts);
}

function mainThreadOf(events: any[]): { pid: number; tid: number } | null {
  for (const e of events) {
    if (e.ph === "M" && (e.name === "thread_name" || e.name === "ThreadName")) {
      if (e.args?.name === "CrRendererMain") return { pid: e.pid, tid: e.tid };
    }
  }
  return null;
}

type Split = {
  window_s: number;
  task_ms: number;
  script_ms: number;
  style_ms: number;
  layout_ms: number;
  paint_ms: number;
  other_ms: number;
};

/** Self time per script URL from the trace's own JS events, in milliseconds.
 *
 * `FunctionCall` and `EvaluateScript` nest: a parent's duration contains its
 * children's, so summing durations would charge the same milliseconds once per
 * stack frame. Charging the interval between consecutive boundaries to the
 * innermost active event gives exclusive time, and the per-URL numbers then add
 * up to the traced JS time.
 *
 * Events with no source URL land under the empty key. That bucket is not noise:
 * it holds script that has no URL to report — code injected with
 * `page.evaluate` (this file's own frame and long-task counters) and anything
 * an embedder runs from a string. It has to stay out of the page's own total,
 * or the harness would be measuring itself.
 */
function jsSelfTimeByUrl(
  events: any[],
  main: { pid: number; tid: number },
): { byUrl: Map<string, number>; anonymous: Map<string, number> } {
  type Ev = { ts: number; dur: number; url: string; fn: string };
  const evs: Ev[] = [];
  for (const e of events) {
    if (e.ph !== "X" || !e.dur || e.pid !== main.pid || e.tid !== main.tid) continue;
    if (e.name !== "FunctionCall" && e.name !== "EvaluateScript") continue;
    const url = e.args?.data?.url;
    evs.push({
      ts: e.ts,
      dur: e.dur,
      url: typeof url === "string" ? url : "",
      fn: e.args?.data?.functionName ?? "",
    });
  }
  evs.sort((a, b) => a.ts - b.ts);
  const bounds: Array<{ t: number; enter: boolean; ev: Ev }> = [];
  for (const ev of evs) {
    bounds.push({ t: ev.ts, enter: true, ev });
    bounds.push({ t: ev.ts + ev.dur, enter: false, ev });
  }
  // At equal timestamps, exits precede entries: an event that ends exactly
  // where the next begins is not its parent.
  bounds.sort((a, b) => a.t - b.t || Number(a.enter) - Number(b.enter));
  const stack: Ev[] = [];
  const byUrl = new Map<string, number>();
  const anonymous = new Map<string, number>();
  for (let i = 0; i < bounds.length; i += 1) {
    const b = bounds[i]!;
    if (i > 0 && stack.length > 0) {
      const dt = (b.t - bounds[i - 1]!.t) / 1000;
      if (dt > 0) {
        const top = stack[stack.length - 1]!;
        byUrl.set(top.url, (byUrl.get(top.url) ?? 0) + dt);
        if (!top.url) {
          const fn = top.fn || "(anonymous)";
          anonymous.set(fn, (anonymous.get(fn) ?? 0) + dt);
        }
      }
    }
    if (b.enter) {
      stack.push(b.ev);
    } else {
      const at = stack.lastIndexOf(b.ev);
      if (at >= 0) stack.splice(at, 1);
    }
  }
  return { byUrl, anonymous };
}

/** The main thread's split, in milliseconds, over the whole window.
 *
 * Script/style/layout come from the browser's own Performance counters, which
 * cover the entire window. Paint and compositing are not in those counters as
 * useful numbers, so they are timed from the trace — and the trace only covers
 * one minute. The trace slice is scaled to the window before the two are
 * mixed; without that, paint would be understated by window/trace.
 */
function splitOf(
  before: Metrics,
  after: Metrics,
  tracePaintMs: number,
  windowS: number,
  traceS: number,
): Split {
  const d = (k: string) => Math.max(0, (after[k] ?? 0) - (before[k] ?? 0)) * 1000;
  const task = d("TaskDuration");
  const script = d("ScriptDuration");
  const style = d("RecalcStyleDuration");
  const layout = d("LayoutDuration");
  const paint = traceS > 0 ? (tracePaintMs * windowS) / traceS : tracePaintMs;
  return {
    window_s: windowS,
    task_ms: task,
    script_ms: script,
    style_ms: style,
    layout_ms: layout,
    paint_ms: paint,
    other_ms: Math.max(0, task - script - style - layout - paint),
  };
}

test("20-person meeting: where the browser spends its CPU", async ({ page, context }) => {
  await signIn(page, accountId("load"));
  const room = await createRoom(page);
  expect(room, "room id from the share screen").toBeTruthy();

  // The 19 publishers join the same room through the product's own API, so
  // the SFU sees real members and the browser's `wanted` list is built by the
  // server from the roster, exactly as it is for a person joining.
  const loader: ChildProcess = spawn(
    "wsl.exe",
    [
      "-d",
      DISTRO,
      "--",
      LOADER,
      "--api-base",
      "http://127.0.0.1:8080",
      "--room-id",
      room,
      "--peers",
      String(PUBLISHERS),
      "--seconds",
      String(MINUTES * 60 + 180),
      "--fps",
      "30",
      // Real H.264/Opus, not the synthetic payloads: the page must decode
      // these, and a tile only counts when a picture comes out.
      "--video-q",
      `${ASSETS}/video-q.json`,
      "--video-h",
      `${ASSETS}/video-h.json`,
      "--audio",
      `${ASSETS}/audio.json`,
    ],
    { stdio: ["ignore", "pipe", "pipe"] },
  );
  let loaderErr = "";
  loader.stderr?.on("data", (b: Buffer) => {
    loaderErr += b.toString();
    if (loaderErr.length > 20_000) loaderErr = loaderErr.slice(-20_000);
  });
  loader.on("exit", (code) => {
    if (code !== 0 && loaderErr) console.error(`loader exited ${code}: ${loaderErr}`);
  });

  try {
    // Wait for the room to fill: every publisher joined and the browser has a
    // decoded frame from each. `ready` is the tile's decoded-frame count.
    const filled = await poll(
      async () => ({
        members: (await roster(page)).length,
        live: (await tiles(page)).filter((t) => t.ready > 0).length,
      }),
      (s) => s.members >= PUBLISHERS + 1 && s.live >= PUBLISHERS + 1,
      180_000,
      `${PUBLISHERS + 1} participants with a decoded frame`,
    );
    expect(filled.live).toBeGreaterThanOrEqual(PUBLISHERS + 1);

    const cdp = await context.newCDPSession(page);
    // Browser-domain commands (process CPU) are refused on a page session.
    const cdpBrowser = await context.browser()!.newBrowserCDPSession();
    await cdp.send("Performance.enable");

    // The one thing the page cannot be asked about afterwards: long tasks.
    // Recorded by a PerformanceObserver, which costs nothing per task because
    // it only fires when one happens — no per-frame callback, so the probe does
    // not show up in the script time it is supposed to be measuring.
    await page.evaluate(() => {
      const w = window as unknown as { __cl?: { long: number[] } };
      w.__cl = { long: [] };
      new PerformanceObserver((list) => {
        for (const e of list.getEntries()) w.__cl?.long.push(e.duration);
      }).observe({ entryTypes: ["longtask"] });
    });

    const before = await metrics(cdp);
    const procBefore = await procs(cdpBrowser);
    const heapSeries: number[] = [before.JSHeapUsedSize ?? 0];

    // One representative minute of tracing, taken in the middle of the
    // ten-minute window rather than over all of it: ten minutes of
    // devtools.timeline on a 20-tile page is hundreds of megabytes, and the
    // per-minute counters below cover the whole window anyway.
    const heapTimer = setInterval(async () => {
      try {
        heapSeries.push((await metrics(cdp)).JSHeapUsedSize ?? 0);
      } catch {
        /* the session is gone at teardown; the series is a sample, not a contract */
      }
    }, 30_000);

    // The traced minute sits inside the measured window, so the two waits
    // around it split what is left of the window: MINUTES means MINUTES, and
    // every rate below divides by the elapsed time CDP actually reports.
    const traceMs = Math.min(TRACE_SECONDS * 1000, (MINUTES * 60_000) / 2);
    const sideMs = Math.max(5_000, (MINUTES * 60_000 - traceMs) / 2);

    await page.waitForTimeout(sideMs);

    await cdp.send("Tracing.start", {
      categories:
        "devtools.timeline,disabled-by-default-devtools.timeline,blink.user_timing,v8,v8.execute",
      transferMode: "ReturnAsStream",
    });
    const traced = new Promise<any>((resolve) => cdp.once("Tracing.tracingComplete", resolve));
    const traceStart = Date.now();
    await page.waitForTimeout(traceMs);
    const traceWallS = (Date.now() - traceStart) / 1000;
    await cdp.send("Tracing.end");
    const { stream } = await traced;
    const raw = await readStream(cdp, stream as string);
    // Debugging hook: keep the raw trace when asked. It is tens to hundreds of
    // megabytes, so it is never written by default.
    const traceFile = process.env.OPENROOM_CLIENTLOAD_TRACE;
    if (traceFile) {
      fs.writeFileSync(traceFile, raw);
      console.log(`raw trace: ${traceFile} (${(raw.length / 1e6).toFixed(1)} MB)`);
    }

    await page.waitForTimeout(sideMs);

    const after = await metrics(cdp);
    const procAfter = await procs(cdpBrowser);
    const counter = await page.evaluate(() => {
      const w = window as unknown as { __cl?: { long: number[] } };
      const long = w.__cl?.long ?? [];
      return {
        longCount: long.length,
        longTotal: long.reduce((n, v) => n + v, 0),
        longMax: long.reduce((n, v) => Math.max(n, v), 0),
        longOver200: long.filter((v) => v > 200).length,
      };
    });
    clearInterval(heapTimer);
    heapSeries.push(after.JSHeapUsedSize ?? 0);

    // --- trace: paints on the main thread, long tasks, and the split -------
    const trace = JSON.parse(raw.toString("utf8"));
    const events: any[] = trace.traceEvents ?? trace;
    const main = mainThreadOf(events);
    let paintMs = 0;
    let rasterMs = 0;
    let compositeMs = 0;
    const longTasks: number[] = [];
    if (main) {
      for (const e of events) {
        if (e.ph !== "X" || e.pid !== main.pid || e.tid !== main.tid || !e.dur) continue;
        const ms = e.dur / 1000;
        switch (e.name) {
          case "Paint":
          case "PaintImage":
            paintMs += ms;
            break;
          case "RasterTask":
            rasterMs += ms;
            break;
          case "CompositeLayers":
            compositeMs += ms;
            break;
          case "RunTask":
            if (ms >= 50) longTasks.push(ms);
            break;
          default:
            break;
        }
      }
    }

    const wallS = (after.Timestamp ?? 0) - (before.Timestamp ?? 0) || MINUTES * 60;
    const split = splitOf(before, after, paintMs + rasterMs + compositeMs, wallS, traceWallS);

    // --- CPU per process ---------------------------------------------------
    const cpuByType: Record<string, number> = {};
    for (const p of procAfter) {
      const prior = procBefore.find((q) => q.id === p.id);
      const d = Math.max(0, p.cpuTime - (prior?.cpuTime ?? p.cpuTime));
      const key = p.type === "utility" ? `utility:${p.name ?? "?"}` : p.type;
      cpuByType[key] = (cpuByType[key] ?? 0) + d;
    }
    const browserCpuS = Object.values(cpuByType).reduce((n, v) => n + v, 0);

    // --- our script's share of the JS time --------------------------------
    // The shell is one bundle served at /main.js (esbuild minifies it, so
    // functions inside it carry that URL with one-letter names).
    const isOurScript = (url: string): boolean => {
      try {
        return /\/main\.js$/.test(new URL(url).pathname);
      } catch {
        return false;
      }
    };
    const { byUrl: jsByUrl, anonymous: jsAnonymous } = main
      ? jsSelfTimeByUrl(events, main)
      : { byUrl: new Map<string, number>(), anonymous: new Map<string, number>() };
    let tracedJsMs = 0;
    let tracedOursMs = 0;
    for (const [url, ms] of jsByUrl) {
      tracedJsMs += ms;
      if (url && isOurScript(url)) tracedOursMs += ms;
    }
    // A zero here would mean the trace carried no JS at all, and every share
    // below would be a division by nothing: fail loudly instead of writing a
    // result that says "0.0%".
    expect(
      tracedJsMs,
      `the trace saw JS on the main thread (${tracedJsMs.toFixed(1)} ms)`,
    ).toBeGreaterThan(0);
    const shareOfTracedJs = tracedOursMs / tracedJsMs;
    // The trace covers one minute; the estimate is that rate applied to the
    // whole window. Applied as a rate rather than as a share of `script_ms`
    // because the two cover different spans, and because the traced total also
    // contains whatever the renderer runs without a URL. Milliseconds of our
    // own per second has neither problem — and tracing inflates durations, so
    // this errs high, which is the direction a bound wants.
    const ourScriptS = traceWallS > 0 ? (tracedOursMs / traceWallS) * (wallS / 1000) : 0;

    const result = {
      generated_at: new Date().toISOString(),
      room,
      publishers: PUBLISHERS,
      participants: PUBLISHERS + 1,
      window_s: Math.round(wallS * 10) / 10,
      trace_window_s: traceWallS,
      tiles: (await tiles(page)).length,
      long_tasks: {
        count: counter.longCount,
        total_ms: counter.longTotal,
        max_ms: counter.longMax,
        over_200ms: counter.longOver200,
        from_trace_60s: longTasks.length,
        per_minute: counter.longCount / (wallS / 60),
      },
      js_heap_kb: {
        start: heapSeries[0] / 1024,
        end: heapSeries[heapSeries.length - 1] / 1024,
        peak: Math.max(...heapSeries) / 1024,
      },
      main_thread: {
        ...split,
        shares: {
          script: split.script_ms / split.task_ms || 0,
          style: split.style_ms / split.task_ms || 0,
          layout: split.layout_ms / split.task_ms || 0,
          paint: split.paint_ms / split.task_ms || 0,
          other: split.other_ms / split.task_ms || 0,
        },
      },
      processes_cpu_s: cpuByType,
      browser_cpu_s: browserCpuS,
      browser_cores: browserCpuS / wallS,
      our_script: {
        traced_js_ms: tracedJsMs,
        traced_ours_ms: tracedOursMs,
        share_of_traced_js: shareOfTracedJs,
        estimated_s_in_window: ourScriptS,
        share_of_browser_cpu: browserCpuS > 0 ? ourScriptS / browserCpuS : 0,
        // Script the trace could not attribute to a URL. Nothing of ours is in
        // here — the bundle has a URL — but code the embedder evaluates from a
        // string (Playwright's own helpers, any `new Function`) lands in this
        // bucket, so it is named rather than silently folded into the total.
        not_ours_ms: tracedJsMs - tracedOursMs,
        not_ours_top: [...jsAnonymous.entries()]
          .sort((a, b) => b[1] - a[1])
          .slice(0, 5)
          .map(([fn, ms]) => ({ fn, self_ms: Math.round(ms * 10) / 10 })),
      },
      top_script_urls: [...jsByUrl.entries()]
        .filter(([url]) => url)
        .sort((a, b) => b[1] - a[1])
        .slice(0, 8)
        .map(([url, ms]) => ({ url, self_ms: Math.round(ms * 10) / 10 })),
    };

    const stamp = new Date().toISOString().replace(/[:.]/g, "-");
    const out = path.resolve(process.cwd(), "..", "docs", "perf", "raw", `clientload-${stamp}.json`);
    fs.mkdirSync(path.dirname(out), { recursive: true });
    fs.writeFileSync(out, JSON.stringify(result, null, 2));
    console.log(`client-load audit written to ${out}\n${JSON.stringify(result.main_thread.shares, null, 2)}`);
  } finally {
    loader.kill();
  }
});