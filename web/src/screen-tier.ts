// Screen-share resolution tiers and the adaptive, hysteretic policy that moves
// a live share between them. Pure by construction: no DOM, no browser globals,
// no `RTCPeerConnection` — so the decision logic is unit-testable in Node
// (`web/e2e/screen-tier.spec.ts`) without a browser or a server.
//
// The share defaults to 1080p and only steps down to 720p when the sender's own
// transport says the path cannot carry it, then steps back up when it can. The
// policy is deliberately sticky (downSamples/upSamples + cooldown) so a single
// bad second degrades resolution instead of flapping it.

export type ScreenTier = "1080p" | "720p";

/** The capture size each tier holds the source at. */
export const TIER_SIZE: Record<ScreenTier, { width: number; height: number }> = {
  "1080p": { width: 1920, height: 1080 },
  "720p": { width: 1280, height: 720 },
};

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
  /** Consecutive weak votes needed before stepping 1080p -> 720p. */
  downSamples: number;
  /** Consecutive healthy votes needed before stepping 720p -> 1080p. */
  upSamples: number;
  /** Minimum time between two tier changes. */
  cooldownMs: number;
};

export const DEFAULT_TIER_POLICY: TierPolicy = {
  stepDownBelowBps: 2_500_000,
  stepUpAboveBps: 4_000_000,
  lowFps: 15,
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
 *  - A change is allowed only when its streak has reached its threshold AND
 *    `nowMs - lastChangeMs >= cooldownMs`.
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

  constructor(policy: TierPolicy = DEFAULT_TIER_POLICY, start: ScreenTier = "1080p") {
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
    if (this.current === "1080p" && this.downStreak >= this.policy.downSamples && cooled) {
      this.current = "720p";
      this.downStreak = 0;
      this.upStreak = 0;
      this.lastChangeMs = nowMs;
    } else if (this.current === "720p" && this.upStreak >= this.policy.upSamples && cooled) {
      this.current = "1080p";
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
 * below the tier keeps its own size. A 1920x1080 source is 1.0 at 1080p and 1.5
 * at 720p; a 2560x1440 source is 1440/1080 at 1080p and 2.0 at 720p; a 960x540
 * source is 1.0 at both. Non-positive dimensions (an unknown capture size) return
 * 1, which leaves the source untouched.
 */
export function tierScale(tier: ScreenTier, width: number, height: number): number {
  if (!(width > 0) || !(height > 0)) return 1;
  const size = TIER_SIZE[tier];
  return Math.max(1, width / size.width, height / size.height);
}
