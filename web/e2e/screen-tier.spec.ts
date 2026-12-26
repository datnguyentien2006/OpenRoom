// The screen-tier decision logic, unit-tested in Node.
//
// This is a Playwright test file only so it runs with the rest of the gate; it
// opens no page, drives no server and touches no browser. `screen-tier.ts` is
// pure by construction, which is exactly what lets its hysteresis be proven
// here with timestamps the real 1 s poll would take minutes to produce.
//
// The negative proofs are the point: a step-down must NOT happen one sample
// early, a step-up must NOT happen inside the cooldown, absent stats must NOT
// count as a vote in either direction, and the ladder must move exactly ONE rung
// per change (never skipping the 720p30 catch-rung on the way down or up).

import { test, expect } from "@playwright/test";
import {
  DEFAULT_TIER_POLICY,
  ScreenTierController,
  TIER_BITRATE,
  TIER_FPS,
  TIER_LADDER,
  TIER_SIZE,
  preferMotion,
  tierScale,
  type TierSample,
} from "../src/screen-tier";

/** A step-down vote at the top rung (below 3 Mbit/s). */
const WEAK: TierSample = { availableOutgoingBitrate: 2_000_000 };

/** A step-down vote at 720p30, whose own floor is 1.8 Mbit/s. */
const FAINT: TierSample = { availableOutgoingBitrate: 1_000_000 };

/** A step-up vote under the default policy (>= 5 Mbit/s, no limitation). */
const HEALTHY: TierSample = { availableOutgoingBitrate: 10_000_000, qualityLimitationReason: "none" };

test("starts at 1080p30 and exposes the ladder, sizes, fps, bitrates and policy", () => {
  expect(new ScreenTierController().tier).toBe("1080p30");
  expect(new ScreenTierController(undefined, "720p30").tier).toBe("720p30");

  // 60 fps is gone: the smooth default is 1080p30, and the ladder trades
  // resolution before it trades the frame rate, so a weak path stays a steady
  // 30 fps down to 720p and only the floor halves it.
  expect(TIER_LADDER).toEqual(["1080p30", "720p30", "720p15"]);

  expect(TIER_SIZE["1080p30"]).toEqual({ width: 1920, height: 1080 });
  expect(TIER_SIZE["720p30"]).toEqual({ width: 1280, height: 720 });
  expect(TIER_SIZE["720p15"]).toEqual({ width: 1280, height: 720 });

  expect(TIER_FPS["1080p30"]).toBe(30);
  expect(TIER_FPS["720p30"]).toBe(30);
  expect(TIER_FPS["720p15"]).toBe(15);

  // Half the old 60 fps ceilings: 6 Mbit/s carries 1080p30 scrolling text.
  expect(TIER_BITRATE["1080p30"]).toBe(6_000_000);
  expect(TIER_BITRATE["720p30"]).toBe(2_500_000);
  expect(TIER_BITRATE["720p15"]).toBe(1_200_000);

  expect(DEFAULT_TIER_POLICY).toEqual({
    stepDownBelowBps: { "1080p30": 3_000_000, "720p30": 1_800_000 },
    stepUpAboveBps: { "720p30": 5_000_000, "720p15": 2_200_000 },
    lowFps: 24,
    downSamples: 3,
    upSamples: 4,
    cooldownMs: 5_000,
  });
});

test("tierScale maps a capture size to the tier's scaleResolutionDownBy", () => {
  // The 1080p rung holds a 1080p source at 1.0; both 720p rungs shrink it 1.5x.
  expect(tierScale("1080p30", 1920, 1080)).toBe(1);
  expect(tierScale("720p30", 1920, 1080)).toBe(1.5);
  expect(tierScale("720p15", 1920, 1080)).toBe(1.5);

  // A source already at or below the tier is never enlarged.
  expect(tierScale("1080p30", 960, 540)).toBe(1);
  expect(tierScale("720p30", 960, 540)).toBe(1);

  // A 1440p source scales by the larger axis ratio at each tier.
  expect(tierScale("1080p30", 2560, 1440)).toBeCloseTo(1440 / 1080, 10);
  expect(tierScale("720p30", 2560, 1440)).toBe(2);

  // Non-positive / unknown dimensions leave the source untouched.
  expect(tierScale("720p30", 0, 0)).toBe(1);
  expect(tierScale("720p30", -1920, 1080)).toBe(1);
  expect(tierScale("720p30", 1920, 0)).toBe(1);
});

test("a weak share walks down 1080p30 -> 720p30 -> 720p15, one rung at a time", () => {
  const c = new ScreenTierController();
  c.observe(WEAK, 0);
  // Two weak votes with the cooldown already elapsed: the threshold, not the
  // cooldown, holds the top rung.
  expect(c.observe(WEAK, 6_000), "two weak votes must not step down").toBe("1080p30");
  expect(c.observe(WEAK, 6_500), "the third weak vote steps one rung").toBe("720p30");
  // 2 Mbit/s is no longer weak at 720p30 (that rung asks 2.5 Mbit/s and its
  // floor is 1.8 Mbit/s), so the walk to the floor uses a 1 Mbit/s path.
  c.observe(FAINT, 7_000);
  c.observe(FAINT, 8_000);
  expect(c.observe(FAINT, 9_000), "inside the cooldown the middle rung holds").toBe("720p30");
  // Cooldown elapsed at t=11500, so the first post-change vote after it steps
  // the floor (the votes at t=7000/8000/9000 landed inside the cooldown).
  expect(c.observe(FAINT, 11_500), "the ladder steps a second rung").toBe("720p15");
  // At the floor, further weakness cannot go lower.
  expect(c.observe(FAINT, 20_000), "the floor never drops below 720p15").toBe("720p15");
});

test("each rung is judged against its own rate, so a mid-rung neither ratchets nor stalls", () => {
  // A 720p30 share on a 3 Mbit/s path: 3 M carries the rung's 2.5 Mbit/s ask,
  // so the sample is neutral and the rung holds. Under the previous one
  // absolute 4 Mbit/s floor this share would have voted itself down to 720p15
  // and stayed there.
  const hold = new ScreenTierController(DEFAULT_TIER_POLICY, "720p30");
  const threeM: TierSample = {
    availableOutgoingBitrate: 3_000_000,
    qualityLimitationReason: "none",
    framesPerSecond: 30,
  };
  for (let t = 0; t < 8; t += 1) {
    expect(hold.observe(threeM, t * 1_000), "3 Mbit/s holds the 720p30 rung").toBe("720p30");
  }

  // And recovery is reachable: 5 Mbit/s is a recovery floor above the measured
  // peak (4.35 Mbit/s) and below the top rung's 6 Mbit/s ceiling, so four
  // healthy votes climb back up.
  const up = new ScreenTierController(DEFAULT_TIER_POLICY, "720p30");
  const fiveM: TierSample = { availableOutgoingBitrate: 5_000_000, qualityLimitationReason: "none" };
  up.observe(fiveM, 0);
  up.observe(fiveM, 3_000);
  up.observe(fiveM, 6_000);
  expect(up.observe(fiveM, 6_500), "5 Mbit/s recovers from 720p30 to the top rung").toBe("1080p30");

  // The floor has no step-down floor to trip and no lower rung to reach.
  const floor = new ScreenTierController(DEFAULT_TIER_POLICY, "720p15");
  expect(floor.observe({ availableOutgoingBitrate: 400_000 }, 1_000)).toBe("720p15");
});

test("a healthy share recovers 720p15 -> 720p30 -> 1080p30, one rung at a time", () => {
  const c = new ScreenTierController(DEFAULT_TIER_POLICY, "720p15");
  c.observe(HEALTHY, 0);
  c.observe(HEALTHY, 3_000);
  expect(c.observe(HEALTHY, 6_000), "three healthy votes must not step up").toBe("720p15");
  expect(c.observe(HEALTHY, 6_500), "the fourth healthy vote steps one rung").toBe("720p30");
  // Cooldown from the change at t=6500: the next votes inside it do nothing.
  c.observe(HEALTHY, 7_000);
  c.observe(HEALTHY, 8_000);
  expect(c.observe(HEALTHY, 9_000), "inside the cooldown the middle rung holds").toBe("720p30");
  expect(c.observe(HEALTHY, 11_500), "recovery climbs the last rung").toBe("1080p30");
  expect(c.observe(HEALTHY, 20_000), "the ceiling never rises above 1080p30").toBe("1080p30");
});

test("no flapping: a healthy sample inside the cooldown does not step back up", () => {
  const c = new ScreenTierController();
  c.observe(WEAK, 0);
  c.observe(WEAK, 6_000);
  expect(c.observe(WEAK, 6_500)).toBe("720p30"); // stepped down at t=6500
  // Right after the change, a healthy vote is inside the cooldown: stay put.
  expect(c.observe(HEALTHY, 7_000)).toBe("720p30");
});

test("no flapping: a weak burst inside the cooldown does not step back down", () => {
  const c = new ScreenTierController(DEFAULT_TIER_POLICY, "720p30");
  c.observe(HEALTHY, 0);
  c.observe(HEALTHY, 3_000);
  c.observe(HEALTHY, 6_000);
  expect(c.observe(HEALTHY, 6_500)).toBe("1080p30"); // stepped up at t=6500
  // A weak burst all inside the cooldown from the step-up must not flap.
  c.observe(WEAK, 7_000);
  c.observe(WEAK, 8_000);
  expect(c.observe(WEAK, 9_000)).toBe("1080p30");
});

test("a settled share offers no change on a steady-state sample", () => {
  const c = new ScreenTierController();
  // Between the thresholds: neither a step-down nor a step-up vote. The tier
  // cannot move, so `pollScreenTier`'s `after !== before` guard never calls
  // setParameters — a steady share must not reset its encoder once a second.
  const steady: TierSample = {
    availableOutgoingBitrate: 5_000_000,
    qualityLimitationReason: "none",
    framesPerSecond: 30,
  };
  for (let t = 0; t < 10; t += 1) {
    expect(c.observe(steady, t * 1_000), "a neutral sample must not move the tier").toBe("1080p30");
  }
});

test("a non-informative sample neither votes nor resets a streak", () => {
  const c = new ScreenTierController();
  c.observe(WEAK, 0); // real vote 1
  c.observe(WEAK, 1_000); // real vote 2
  // Absent in three shapes: `{}`, explicit nulls, and one missing field.
  c.observe({}, 5_000);
  c.observe({ qualityLimitationReason: null, framesPerSecond: null }, 6_000);
  c.observe({ availableOutgoingBitrate: null }, 7_000);
  // The cooldown has elapsed, yet only two real votes are in: still 1080p30. Had
  // an absent sample counted as a weak vote, this would already be 720p30.
  expect(c.tier, "absent stats must not count as weak votes").toBe("1080p30");
  // The third real vote steps down: the streak the absent samples left alone
  // has reached downSamples (had they reset it, this would stay 1080p30).
  expect(c.observe(WEAK, 8_000)).toBe("720p30");
});

test("a sample between the thresholds is neither weak nor healthy", () => {
  // 4.5 Mbit/s with ql=none sits between the top rung's floor (3 Mbit/s) and
  // its recovery floor (none, it is already the top): a neutral sample.
  const NEUTRAL: TierSample = { availableOutgoingBitrate: 4_500_000, qualityLimitationReason: "none" };

  const neutralOnly = new ScreenTierController();
  neutralOnly.observe(NEUTRAL, 0);
  neutralOnly.observe(NEUTRAL, 3_000);
  neutralOnly.observe(NEUTRAL, 6_000);
  expect(neutralOnly.tier, "neutral samples are not step-up votes").toBe("1080p30");

  // A neutral sample also clears a down streak: two weak votes, then a neutral
  // one, then a weak one is only one vote, not three.
  const reset = new ScreenTierController();
  reset.observe(WEAK, 0); // weak 1
  reset.observe(WEAK, 1_000); // weak 2
  reset.observe(NEUTRAL, 5_000); // neutral resets both streaks
  reset.observe(WEAK, 6_000); // weak 1 again
  expect(reset.tier, "a neutral sample must reset the streak").toBe("1080p30");
  expect(reset.observe(WEAK, 7_000)).toBe("1080p30"); // weak 2, still short of 3
});

test("a bandwidth-limited low-frame-rate sample is a step-down vote", () => {
  // The bitrate alone would look healthy, but the encoder says bandwidth is the
  // limit and the frame rate has collapsed: that is a weak vote.
  const c = new ScreenTierController();
  const limited: TierSample = {
    availableOutgoingBitrate: 10_000_000,
    qualityLimitationReason: "bandwidth",
    framesPerSecond: 8,
  };
  c.observe(limited, 0);
  c.observe(limited, 3_000);
  expect(c.tier).toBe("1080p30");
  expect(c.observe(limited, 6_000)).toBe("720p30");
});

test("preferMotion is true only at the floor, under bandwidth limitation, below floor fps", () => {
  // The floor rung with the encoder bandwidth-limited and collapsed to 5 fps:
  // there is no lower rung, so the encoder may trade resolution for motion.
  expect(
    preferMotion("720p15", { qualityLimitationReason: "bandwidth", framesPerSecond: 5 }),
  ).toBe(true);
  // 20 fps is not a collapsed share: it keeps maintain-resolution.
  expect(
    preferMotion("720p15", { qualityLimitationReason: "bandwidth", framesPerSecond: 20 }),
  ).toBe(false);
  // Exactly at the floor's fps ceiling (15) is not below it.
  expect(
    preferMotion("720p15", { qualityLimitationReason: "bandwidth", framesPerSecond: TIER_FPS["720p15"] }),
  ).toBe(false);
  // Not bandwidth-limited: a healthy floor share keeps maintain-resolution.
  expect(preferMotion("720p15", { qualityLimitationReason: "none", framesPerSecond: 5 })).toBe(
    false,
  );
  // Above the floor there is still a lower rung to step to.
  expect(preferMotion("720p30", { qualityLimitationReason: "bandwidth", framesPerSecond: 5 })).toBe(
    false,
  );
  expect(preferMotion("1080p30", { qualityLimitationReason: "bandwidth", framesPerSecond: 5 })).toBe(
    false,
  );
  // Missing frame rate or an empty sample never guesses.
  expect(preferMotion("720p15", { qualityLimitationReason: "bandwidth", framesPerSecond: null })).toBe(
    false,
  );
  expect(preferMotion("720p15", { qualityLimitationReason: "bandwidth" })).toBe(false);
  expect(preferMotion("720p15", {})).toBe(false);
});
