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
// GPU, video decode), the numerator is the time the profile attributes to our
// own bundled script. Both come from the browser itself, via CDP.
//
// Run it:
//   $env:ZR_CLIENTLOAD="1"; .\scripts\e2e.ps1 -Spec clientload.spec.ts
//
// It is skipped unless ZR_CLIENTLOAD is set, because ten minutes of tracing
// has no business inside the ordinary gate.
import { expect, test, CDPSession } from "@playwright/test";
import { spawn, ChildProcess } from "node:child_process";
import fs from "node:fs";
import path from "node:path";

import { accountId, createRoom, poll, roster, signIn, tiles } from "./helpers";

const ENABLED = process.env.ZR_CLIENTLOAD === "1";
const PUBLISHERS = Number(process.env.ZR_CLIENTLOAD_PEERS ?? 19);
const MINUTES = Number(process.env.ZR_CLIENTLOAD_MINUTES ?? 10);
const TRACE_SECONDS = Number(process.env.ZR_CLIENTLOAD_TRACE_SECONDS ?? 60);
const LOADER = "/mnt/c/Zoom-Rust/spikes/s6-load/target/release/s6-load";
const DISTRO = process.env.ZR_WSL_DISTRO ?? "Ubuntu-24.04";

test.skip(!ENABLED, "set ZR_CLIENTLOAD=1 to run the 10-minute client-load audit");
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

/** Read a tracing stream to completion. Each chunk is base64 on its own, so
 *  they are decoded separately and concatenated as bytes. */
async function readStream(cdp: CDPSession, handle: string): Promise<Buffer> {
  const parts: Buffer[] = [];
  for (;;) {
    const chunk = (await cdp.send("IO.read", { handle, size: 4 * 1024 * 1024 })) as {
      data: string;
      eof: boolean;
    };
    parts.push(Buffer.from(chunk.data, "base64"));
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

/** Self time per URL, in milliseconds, from a V8 sampling profile. A node's
 *  self time is the sum of the sample intervals charged to it. */
function selfTimeByUrl(profile: any): Map<string, number> {
  const byId = new Map<number, { url: string; fn: string }>();
  for (const node of profile.nodes) {
    byId.set(node.id, {
      url: node.callFrame?.url ?? "",
      fn: node.callFrame?.functionName ?? "",
    });
  }
  const out = new Map<string, number>();
  const samples: number[] = profile.samples ?? [];
  const deltas: number[] = profile.timeDeltas ?? [];
  for (let i = 0; i < samples.length; i += 1) {
    const node = byId.get(samples[i]);
    if (!node) continue;
    const url = node.url || "(native)";
    // timeDeltas[i] is the interval that ended at sample i.
    out.set(url, (out.get(url) ?? 0) + (deltas[i] ?? 0) / 1000);
  }
  return out;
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

function splitOf(before: Metrics, after: Metrics, tracePaintMs: number, windowS: number): Split {
  const d = (k: string) => Math.max(0, (after[k] ?? 0) - (before[k] ?? 0)) * 1000;
  const task = d("TaskDuration");
  const script = d("ScriptDuration");
  const style = d("RecalcStyleDuration");
  const layout = d("LayoutDuration");
  const paint = tracePaintMs;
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

    // Per-thread counters for the whole window.
    await page.evaluate(() => {
      const w = window as unknown as {
        __cl?: { raf: number; long: number[] };
      };
      w.__cl = { raf: 0, long: [] };
      const tick = () => {
        if (!w.__cl) return;
        w.__cl.raf += 1;
        requestAnimationFrame(tick);
      };
      requestAnimationFrame(tick);
      new PerformanceObserver((list) => {
        for (const e of list.getEntries()) w.__cl?.long.push(e.duration);
      }).observe({ entryTypes: ["longtask"] });
    });

    const before = await metrics(cdp);
    const procBefore = await procs(cdpBrowser);
    const heapSeries: number[] = [before.JSHeapUsedSize ?? 0];

    // One representative minute of tracing + profiling, taken in the middle
    // of the ten-minute window rather than over all of it: ten minutes of
    // devtools.timeline on a 20-tile page is hundreds of megabytes, and the
    // per-minute counters below cover the whole window anyway.
    const heapTimer = setInterval(async () => {
      try {
        heapSeries.push((await metrics(cdp)).JSHeapUsedSize ?? 0);
      } catch {
        /* the session is gone at teardown; the series is a sample, not a contract */
      }
    }, 30_000);

    await page.waitForTimeout((MINUTES * 60_000) / 2);

    await cdp.send("Profiler.enable");
    await cdp.send("Profiler.setSamplingInterval", { interval: 2000 });
    await cdp.send("Profiler.start");
    await cdp.send("Tracing.start", {
      categories:
        "devtools.timeline,disabled-by-default-devtools.timeline,blink.user_timing,v8,v8.execute",
      transferMode: "ReturnAsStream",
    });
    const traced = new Promise<any>((resolve) => cdp.once("Tracing.tracingComplete", resolve));
    const traceStart = Date.now();
    await page.waitForTimeout(TRACE_SECONDS * 1000);
    const traceWallS = (Date.now() - traceStart) / 1000;
    await cdp.send("Tracing.end");
    const { stream } = await traced;
    const raw = await readStream(cdp, stream as string);
    const { profile } = (await cdp.send("Profiler.stop")) as { profile: any };
    await cdp.send("Profiler.disable");

    await page.waitForTimeout((MINUTES * 60_000) / 2);

    const after = await metrics(cdp);
    const procAfter = await procs(cdpBrowser);
    const counter = await page.evaluate(() => {
      const w = window as unknown as { __cl?: { raf: number; long: number[] } };
      const c = w.__cl ?? { raf: 0, long: [] };
      const long = c.long ?? [];
      return {
        raf: c.raf,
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
    const split = splitOf(before, after, paintMs + rasterMs + compositeMs, MINUTES * 60);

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
    const byUrl = selfTimeByUrl(profile);
    let oursMs = 0;
    let jsTotalMs = 0;
    const topUrls: Array<[string, number]> = [];
    for (const [url, ms] of byUrl) {
      if (url === "(native)") continue;
      jsTotalMs += ms;
      topUrls.push([url, ms]);
      if (/\/assets\/|localhost:8080\/(src|dist)\//.test(url) && url.endsWith(".js")) oursMs += ms;
    }
    topUrls.sort((a, b) => b[1] - a[1]);
    const ourShareOfJs = jsTotalMs > 0 ? oursMs / jsTotalMs : 0;
    const ourScriptS = (ourShareOfJs * (split.script_ms / 1000));

    const result = {
      generated_at: new Date().toISOString(),
      room,
      publishers: PUBLISHERS,
      participants: PUBLISHERS + 1,
      window_s: MINUTES * 60,
      trace_window_s: traceWallS,
      tiles: (await tiles(page)).length,
      fps_raf: counter.raf / (MINUTES * 60),
      long_tasks: {
        count: counter.longCount,
        total_ms: counter.longTotal,
        max_ms: counter.longMax,
        over_200ms: counter.longOver200,
        from_trace_60s: longTasks.length,
        per_minute: counter.longCount / MINUTES,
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
      browser_cores: browserCpuS / (MINUTES * 60),
      our_script: {
        self_ms_in_trace: oursMs,
        js_self_ms_in_trace: jsTotalMs,
        share_of_js: ourShareOfJs,
        estimated_s_in_window: ourScriptS,
        share_of_browser_cpu: browserCpuS > 0 ? ourScriptS / browserCpuS : 0,
      },
      top_script_urls: topUrls.slice(0, 8).map(([url, ms]) => ({ url, self_ms: Math.round(ms) })),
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