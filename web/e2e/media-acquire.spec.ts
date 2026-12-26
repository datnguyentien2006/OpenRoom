// Capture-acquisition and screen-tuning contracts, unit-tested in Node.
//
// Proves the two Web fixes that a live WSL-only venue cannot fail loudly on:
//  - `acquire()` requests audio and video independently, so a busy/denied
//    camera cannot take the microphone down with it (and vice-versa);
//  - `tuneScreenSender()` passes the floor-rung motion preference through to
//    `degradationPreference` (`balanced` vs `maintain-resolution`).
//
// Playwright only hosts the runner here: no page, no server, no browser.

import { test, expect } from "@playwright/test";
import * as media from "../src/media";
import { preferMotion } from "../src/screen-tier";

type FakeTrack = { kind: string; enabled: boolean; stop(): void };

class FakeStream {
  constructor(private readonly list: FakeTrack[] = []) {}
  getTracks(): FakeTrack[] {
    return this.list;
  }
  getAudioTracks(): FakeTrack[] {
    return this.list.filter((t) => t.kind === "audio");
  }
  getVideoTracks(): FakeTrack[] {
    return this.list.filter((t) => t.kind === "video");
  }
}

type Calls = Array<{ audio?: unknown; video?: unknown }>;

function installCapture(getUserMedia: (c: Calls[number]) => Promise<FakeStream>): {
  calls: Calls;
  stopped: string[];
} {
  const calls: Calls = [];
  const stopped: string[] = [];
  const track = (kind: string): FakeTrack => ({
    kind,
    enabled: true,
    stop: () => {
      stopped.push(kind);
    },
  });
  Object.defineProperty(globalThis, "navigator", {
    configurable: true,
    value: {
      mediaDevices: {
        getUserMedia: async (c: Calls[number]) => {
          calls.push(c);
          const stream = await getUserMedia(c);
          // Wrap tracks so releaseStream's stop() calls are observable.
          return new FakeStream(
            stream.getTracks().map((t) => {
              const replacement = track(t.kind);
              replacement.stop = () => {
                stopped.push(t.kind);
              };
              return replacement;
            }),
          );
        },
      },
    },
  });
  (globalThis as unknown as { MediaStream: typeof FakeStream }).MediaStream = FakeStream;
  return { calls, stopped };
}

test("acquire keeps the microphone when the camera is busy and reports the failure", async () => {
  const { calls, stopped } = installCapture(async (c) => {
    if (c.audio) return new FakeStream([{ kind: "audio", enabled: true, stop() {} }]);
    const err = new Error("Could not start video source");
    err.name = "NotReadableError";
    throw err;
  });
  media.releaseStream();

  const stream = await media.acquire({ audio: true, video: true });
  expect(stream, "the microphone side must still produce a stream").not.toBeNull();
  expect(media.getLocalStream()).toBe(stream);
  expect(media.micTrack()?.kind).toBe("audio");
  expect(media.camTrack()).toBeUndefined();
  expect(media.getCaptureError(), "the camera failure is reported").toContain("NotReadableError");
  expect(calls.length, "audio and video were requested independently").toBe(2);
  expect(calls.some((c) => c.audio), "an audio-only request was made").toBe(true);
  expect(calls.some((c) => c.video), "a video-only request was made").toBe(true);

  media.releaseStream();
  expect(stopped, "releaseStream stops the surviving track").toEqual(["audio"]);
  expect(media.getLocalStream()).toBeNull();
});

test("acquire keeps the camera when the microphone is unavailable", async () => {
  const { calls, stopped } = installCapture(async (c) => {
    if (c.video) return new FakeStream([{ kind: "video", enabled: true, stop() {} }]);
    const err = new Error("Requested device not found");
    err.name = "NotFoundError";
    throw err;
  });
  media.releaseStream();

  const stream = await media.acquire({ audio: true, video: true });
  expect(stream, "the camera side must survive a missing microphone").not.toBeNull();
  expect(media.camTrack()?.kind).toBe("video");
  expect(media.micTrack()).toBeUndefined();
  expect(media.getCaptureError()).toContain("NotFoundError");
  expect(calls.length).toBe(2);

  media.releaseStream();
  expect(stopped).toEqual(["video"]);
});

test("acquire returns null and records the error only when both sides fail", async () => {
  installCapture(async () => {
    const err = new Error("Permission denied");
    err.name = "NotAllowedError";
    throw err;
  });
  media.releaseStream();
  expect(await media.acquire({ audio: true, video: true })).toBeNull();
  expect(media.getLocalStream()).toBeNull();
  expect(media.getCaptureError()).toContain("NotAllowedError");
});

test("tuneScreenSender maps the motion flag to degradationPreference and keeps the tier caps", async () => {
  let captured: {
    degradationPreference?: string;
    encodings?: Array<{ maxBitrate?: number; maxFramerate?: number; scaleResolutionDownBy?: number }>;
  } | null = null;
  const sender = {
    getParameters: () => ({ encodings: [{}] }),
    setParameters: async (p: typeof captured) => {
      captured = p;
    },
    track: null,
  };
  await media.tuneScreenSender(sender as unknown as RTCRtpSender, "720p15", true);
  expect(captured?.degradationPreference).toBe("balanced");
  expect(captured?.encodings?.[0]?.maxFramerate).toBe(15);
  expect(captured?.encodings?.[0]?.maxBitrate).toBe(1_200_000);

  await media.tuneScreenSender(sender as unknown as RTCRtpSender, "720p15", false);
  expect(captured?.degradationPreference).toBe("maintain-resolution");

  // The policy (`preferMotion`) is what gates the fallback: even a
  // bandwidth-limited low-fps sample above the floor rung keeps
  // maintain-resolution, and only the floor takes motion.
  const starved = { qualityLimitationReason: "bandwidth", framesPerSecond: 5 };
  expect(preferMotion("1080p30", starved)).toBe(false);
  await media.tuneScreenSender(
    sender as unknown as RTCRtpSender,
    "1080p30",
    preferMotion("1080p30", starved),
  );
  expect(captured?.degradationPreference, "non-floor tiers never take the motion fallback").toBe(
    "maintain-resolution",
  );
  expect(captured?.encodings?.[0]?.maxFramerate).toBe(30);
});
