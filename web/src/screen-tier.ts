// Screen-share tiers and the adaptive, hysteretic policy that moves a live share
// between them. Pure by construction: no DOM, no browser globals, no
// `RTCPeerConnection` — so the decision logic is unit-testable in Node
// (`web/e2e/screen-tier.spec.ts`) without a browser or a server.
//
// The share defaults to the best rung — 1080p at 60 fps — and walks down a
// single ladder when the sender's own transport says the path cannot carry it,
// then walks back up when it can. There are three rungs, and the ladder degrades
// in the order that costs the viewer least: first the frame rate (1080p60 ->
// 1080p30, which keeps text sharp and motion smooth enough), then the
// resolution (1080p30 -> 720p30). The policy is deliberately sticky
// (downSamples/upSamples + cooldown) so a single bad second degrades the share
// instead of flapping it.

export type ScreenTier = "1080p60" | "1080p30" | "720p30";

/** The capture size each tier holds the source at. */
export const TIER_SIZE: Record<ScreenTier, { width: number; height: number }> = {
  "1080p60": { width: 1920, height: 1080 },
  "1080p30": { width: 1920, height: 1080 },
  "720p30": { width: 1280, height: 720 },
};

/** The sender's frame-rate ceiling each tier asks of the encoder. */
export const TIER_FPS: Record<ScreenTier, number> = {
  "1080p60": 60,
  "1080p30": 30,
  "720p30": 30,
};

/**
 * The sender's bitrate ceiling each tier asks of the encoder. Sized to the
 * measured encode of a crisp 1080p scrolling-text surface: ~12 Mbit/s carries
 * 1080p60, half that carries 1080p30, and a quarter carries 720p30.
 */
export const TIER_BITRATE: Record<ScreenTier, number> = {
  "1080p60": 12_000_000,
  "1080p30": 6_000_000,
  "720p30": 3_000_000,
};

/** The ladder, best rung first. */
export const TIER_LADDER: readonly ScreenTier[] = ["1080p60", "1080p30", "720p30"];

/**
 * One poll of the sender's transport. Every field is optional and nullable on
 * purpose: `getStats()` omits members until the transport has produced them,
 * and an absent value must never be read as `0`.
 */
export type TierSample = {
  availableOutgoingBitrate?: number | null;
  qualityLimitationReason?: string | null;
  framesPerSecond?: number | null;
};

export type TierPolicy = {
  /** Below this send-side estimate a sample is a step-down vote. */
  stepDownBelowBps: number;
  /** At or above this estimate (with no quality limitation) a step-up vote. */
  stepUpAboveBps: number;
  /** Under "bandwidth" limitation, a frame rate below this is a step-down vote. */
  lowFps: number;
  /** Consecutive weak votes needed before stepping down one rung. */
  downSamples: number;
  /** Consecutive healthy votes needed before stepping up one rung. */
  upSamples: number;
  /** Minimum time between two tier changes. */
  cooldownMs: number;
};

export const DEFAULT_TIER_POLICY: TierPolicy = {
  // A 1080p60 share with the shipped `"text"` hint targets ~3.2 Mbit/s (Step 6
  // A/B: ~55 fps), so an estimate under 4 Mbit/s is too close to the requirement
  // to hold the top rung, and 8 Mbit/s is comfortably enough to climb back. The
  // band between is neutral: neither vote.
  stepDownBelowBps: 4_000_000,
  stepUpAboveBps: 8_000_000,
  lowFps: 24,
  downSamples: 3,
  upSamples: 4,
  cooldownMs: 5_000,
};

/**
 * The tier state machine.
 *
 * Rules (each sample is fed with the caller's `nowMs`):
 *  - A sample is INFORMATIVE when at least one of `availableOutgoingBitrate`,
 *    `qualityLimitationReason`, `framesPerSecond` is not null/undefined. A
 *    non-informative sample leaves the tier and BOTH streaks unchanged — absent
 *    stats are neither a vote nor a reset.
 *  - WEAK (a step-down vote): the send-side estimate is below `stepDownBelowBps`,
 *    or the encoder is bandwidth-limited and running below `lowFps`.
 *  - HEALTHY (a step-up vote): the estimate is at or above `stepUpAboveBps` and
 *    the encoder reports no quality limitation.
 *  - Any other informative sample is neutral and resets BOTH streaks to 0.
 *  - A rung change is allowed only when its streak has reached its threshold AND
 *    `nowMs - lastChangeMs >= cooldownMs`. A step moves exactly one rung, so
 *    recovery is `720p30 -> 1080p30 -> 1080p60` and the ladder never jumps.
 *
 * `lastChangeMs` seeded with the first observation's timestamp: before the first
 * change there is no change to cool down from, but the cooldown still measures
 * from when the share started being sampled, so the earliest a share can change
 * tier is `cooldownMs` after its first sample. On every change it is reset to
 * the change's timestamp. This is the simplest rule that makes the first change
 * and every later change obey one identical cooldown test.
 */
export class ScreenTierController {
  private readonly policy: TierPolicy;
  private current: ScreenTier;
  private downStreak = 0;
  private upStreak = 0;
  private lastChangeMs: number | null = null;

  constructor(policy: TierPolicy = DEFAULT_TIER_POLICY, start: ScreenTier = "1080p60") {
    this.policy = policy;
    this.current = start;
  }

  get tier(): ScreenTier {
    return this.current;
  }

  observe(sample: TierSample, nowMs: number): ScreenTier {
    if (this.lastChangeMs === null) this.lastChangeMs = nowMs;

    const informative =
      sample.availableOutgoingBitrate != null ||
      sample.qualityLimitationReason != null ||
      sample.framesPerSecond != null;
    if (!informative) return this.current;

    const bitrate = sample.availableOutgoingBitrate;
    const reason = sample.qualityLimitationReason;
    const fps = sample.framesPerSecond;

    const weak =
      (bitrate != null && bitrate < this.policy.stepDownBelowBps) ||
      (reason === "bandwidth" && fps != null && fps < this.policy.lowFps);
    const healthy =
      bitrate != null && bitrate >= this.policy.stepUpAboveBps && reason === "none";

    if (weak) {
      this.downStreak += 1;
      this.upStreak = 0;
    } else if (healthy) {
      this.upStreak += 1;
      this.downStreak = 0;
    } else {
      this.downStreak = 0;
      this.upStreak = 0;
    }

    const cooled = nowMs - this.lastChangeMs >= this.policy.cooldownMs;
    const rung = TIER_LADDER.indexOf(this.current);
    const down = TIER_LADDER[rung + 1];
    const up = TIER_LADDER[rung - 1];
    if (weak && cooled && this.downStreak >= this.policy.downSamples && down !== undefined) {
      this.current = down;
      this.downStreak = 0;
      this.upStreak = 0;
      this.lastChangeMs = nowMs;
    } else if (healthy && cooled && this.upStreak >= this.policy.upSamples && up !== undefined) {
      this.current = up;
      this.downStreak = 0;
      this.upStreak = 0;
      this.lastChangeMs = nowMs;
    }

    return this.current;
  }
}

/**
 * The `scaleResolutionDownBy` that brings a `width`x`height` capture to `tier`:
 * the larger of the two axis ratios, never below 1 so a source already at or
 * below the tier keeps its own size. A 1920x1080 source is 1.0 at both 1080p
 * rungs and 1.5 at 720p; a 2560x1440 source is 1440/1080 at 1080p and 2.0 at
 * 720p; a 960x540 source is 1.0 at every rung. Non-positive dimensions (an
 * unknown capture size) return 1, which leaves the source untouched.
 */
export function tierScale(tier: ScreenTier, width: number, height: number): number {
  if (!(width > 0) || !(height > 0)) return 1;
  const size = TIER_SIZE[tier];
  return Math.max(1, width / size.width, height / size.height);
}
