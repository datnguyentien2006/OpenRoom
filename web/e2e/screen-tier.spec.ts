// The screen-tier decision logic, unit-tested in Node.
//
// This is a Playwright test file only so it runs with the rest of the gate; it
// opens no page, drives no server and touches no browser. `screen-tier.ts` is
// pure by construction, which is exactly what lets its hysteresis be proven
// here with timestamps the real 1 s poll would take minutes to produce.
//
// The negative proofs are the point: a step-down must NOT happen one sample
// early, a step-up must NOT happen inside the cooldown, and absent stats must
// NOT count as a vote in either direction.

import { test, expect } from "@playwright/test";
import {
  DEFAULT_TIER_POLICY,
  ScreenTierController,
  TIER_SIZE,
  tierScale,
  type TierSample,
} from "../src/screen-tier";

/** A step-down vote under the default policy (below 2.5 Mbit/s). */
const WEAK: TierSample = { availableOutgoingBitrate: 2_000_000 };

/** A step-up vote under the default policy (>= 4 Mbit/s, no limitation). */
const HEALTHY: TierSample = { availableOutgoingBitrate: 5_000_000, qualityLimitationReason: "none" };

test("starts at 1080p and exposes the tier sizes and default policy", () => {
  expect(new ScreenTierController().tier).toBe("1080p");
  expect(new ScreenTierController(undefined, "720p").tier).toBe("720p");

  expect(TIER_SIZE["1080p"]).toEqual({ width: 1920, height: 1080 });
  expect(TIER_SIZE["720p"]).toEqual({ width: 1280, height: 720 });

  expect(DEFAULT_TIER_POLICY).toEqual({
    stepDownBelowBps: 2_500_000,
    stepUpAboveBps: 4_000_000,
    lowFps: 15,
    downSamples: 3,
    upSamples: 4,
    cooldownMs: 5_000,
  });
});

test("tierScale maps a capture size to the tier's scaleResolutionDownBy", () => {
  // A 1080p source is held at 1.0 for 1080p and shrunk 1.5x for 720p.
  expect(tierScale("1080p", 1920, 1080)).toBe(1);
  expect(tierScale("720p", 1920, 1080)).toBe(1.5);

  // A source already at or below the tier is never enlarged.
  expect(tierScale("1080p", 960, 540)).toBe(1);
  expect(tierScale("720p", 960, 540)).toBe(1);

  // A 1440p source scales by the larger axis ratio at each tier.
  expect(tierScale("1080p", 2560, 1440)).toBeCloseTo(1440 / 1080, 10);
  expect(tierScale("720p", 2560, 1440)).toBe(2);

  // Non-positive / unknown dimensions leave the source untouched.
  expect(tierScale("720p", 0, 0)).toBe(1);
  expect(tierScale("720p", -1920, 1080)).toBe(1);
  expect(tierScale("720p", 1920, 0)).toBe(1);
});

test("a weak share steps down only on the third vote (downSamples)", () => {
  const c = new ScreenTierController();
  c.observe(WEAK, 0);
  // Two weak votes *after* the 5 s cooldown from the first sample has elapsed:
  // if `downSamples` were 1 or 2 this would already have stepped down, so the
  // threshold (not the cooldown) is what holds the tier here.
  expect(c.observe(WEAK, 6_000), "two weak votes must not step down").toBe("1080p");
  // The third vote is what moves it.
  expect(c.observe(WEAK, 6_500)).toBe("720p");
});

test("a healthy share steps up only on the fourth vote after the cooldown (upSamples)", () => {
  const c = new ScreenTierController(DEFAULT_TIER_POLICY, "720p");
  c.observe(HEALTHY, 0);
  // A single healthy sample must not step back up.
  expect(c.tier, "one healthy vote must not step up").toBe("720p");
  c.observe(HEALTHY, 3_000);
  // Three healthy votes with the cooldown already elapsed at t=6 s: if
  // `upSamples` were 3 this would already have stepped up, so the threshold is
  // what holds the tier here.
  expect(c.observe(HEALTHY, 6_000), "three healthy votes must not step up").toBe("720p");
  expect(c.observe(HEALTHY, 6_500)).toBe("1080p");
});

test("no flapping: a healthy sample inside the cooldown does not step up", () => {
  const c = new ScreenTierController();
  c.observe(WEAK, 0);
  c.observe(WEAK, 3_000);
  expect(c.observe(WEAK, 6_000)).toBe("720p"); // stepped down at t=6000
  // Right after the change, a healthy vote is inside the cooldown: stay 720p.
  expect(c.observe(HEALTHY, 7_000)).toBe("720p");
});

test("no flapping: a weak burst inside the cooldown does not step back down", () => {
  const c = new ScreenTierController(DEFAULT_TIER_POLICY, "720p");
  c.observe(HEALTHY, 0);
  c.observe(HEALTHY, 3_000);
  c.observe(HEALTHY, 6_000);
  expect(c.observe(HEALTHY, 9_000)).toBe("1080p"); // stepped up at t=9000
  // A weak burst all inside the cooldown from the step-up must not flap.
  c.observe(WEAK, 10_000);
  c.observe(WEAK, 11_000);
  expect(c.observe(WEAK, 12_000)).toBe("1080p");
});

test("a non-informative sample neither votes nor resets a streak", () => {
  const c = new ScreenTierController();
  c.observe(WEAK, 0); // real vote 1
  c.observe(WEAK, 1_000); // real vote 2
  // Absent in three shapes: `{}`, explicit nulls, and one missing field.
  c.observe({}, 5_000);
  c.observe({ qualityLimitationReason: null, framesPerSecond: null }, 6_000);
  c.observe({ availableOutgoingBitrate: null }, 7_000);
  // The cooldown has elapsed, yet only two real votes are in: still 1080p. Had
  // an absent sample counted as a weak vote, this would already be 720p.
  expect(c.tier, "absent stats must not count as weak votes").toBe("1080p");
  // The third real vote steps down: the streak the absent samples left alone
  // has reached downSamples (had they reset it, this would stay 1080p).
  expect(c.observe(WEAK, 8_000)).toBe("720p");
});

test("a sample between the thresholds is neither weak nor healthy", () => {
  // 3 Mbit/s with ql=none sits between stepDownBelowBps (2.5M) and
  // stepUpAboveBps (4M): a neutral sample.
  const NEUTRAL: TierSample = { availableOutgoingBitrate: 3_000_000, qualityLimitationReason: "none" };

  const neutralOnly = new ScreenTierController();
  neutralOnly.observe(NEUTRAL, 0);
  neutralOnly.observe(NEUTRAL, 3_000);
  neutralOnly.observe(NEUTRAL, 6_000);
  expect(neutralOnly.tier, "neutral samples are not step-up votes").toBe("1080p");

  // A neutral sample also clears a down streak: two weak votes, then a neutral
  // one, then a weak one is only one vote, not three.
  const reset = new ScreenTierController();
  reset.observe(WEAK, 0); // weak 1
  reset.observe(WEAK, 1_000); // weak 2
  reset.observe(NEUTRAL, 5_000); // neutral resets both streaks
  reset.observe(WEAK, 6_000); // weak 1 again
  expect(reset.tier, "a neutral sample must reset the streak").toBe("1080p");
  expect(reset.observe(WEAK, 7_000)).toBe("1080p"); // weak 2, still short of 3
});

test("a bandwidth-limited low-frame-rate sample is a step-down vote", () => {
  // The bitrate alone would look healthy, but the encoder says bandwidth is the
  // limit and the frame rate has collapsed: that is a weak vote.
  const c = new ScreenTierController();
  const limited: TierSample = {
    availableOutgoingBitrate: 5_000_000,
    qualityLimitationReason: "bandwidth",
    framesPerSecond: 8,
  };
  c.observe(limited, 0);
  c.observe(limited, 3_000);
  expect(c.tier).toBe("1080p");
  expect(c.observe(limited, 6_000)).toBe("720p");
});