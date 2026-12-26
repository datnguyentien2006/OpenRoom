// Screen-share tiers and the adaptive, hysteretic policy that moves a live share
// between them. Pure by construction: no DOM, no browser globals, no
// `RTCPeerConnection` — so the decision logic is unit-testable in Node
// (`web/e2e/screen-tier.spec.ts`) without a browser or a server.
//
// The share defaults to the smooth rung — 1080p at 30 fps — and walks down a
// single ladder when the sender's own transport says the path cannot carry it,
// then walks back up when it can. 30 fps on a 60 Hz panel is a clean 2:1 cadence
// (33.3 ms per frame), so a frame lands on every second VSync with no pulldown
// judder; 60 fps was dropped because it saturated the encoder and the receiver
// for no gain in smoothness. The ladder degrades in the order that costs the
// viewer least: first the resolution (1080p30 -> 720p30, which keeps a steady
// 30 fps), then the frame rate as a last resort (720p30 -> 720p15) so a very weak
// path stays connected and readable instead of collapsing to a tiny blurry tile.
// The policy is deliberately sticky (downSamples/upSamples + cooldown) so a
// single bad second degrades the share instead of flapping it.

export type ScreenTier = "1080p30" | "720p30" | "720p15";

/** The capture size each tier holds the source at. */
export const TIER_SIZE: Record<ScreenTier, { width: number; height: number }> = {
  "1080p30": { width: 1920, height: 1080 },
  "720p30": { width: 1280, height: 720 },
  "720p15": { width: 1280, height: 720 },
};

/** The sender's frame-rate ceiling each tier asks of the encoder. */
export const TIER_FPS: Record<ScreenTier, number> = {
  "1080p30": 30,
  "720p30": 30,
  "720p15": 15,
};

/**
 * The sender's bitrate ceiling each tier asks of the encoder. Sized to a crisp
 * 1080p30 scrolling-text surface: 6 Mbit/s carries 1080p30, 2.5 Mbit/s carries
 * 720p30, and 1.2 Mbit/s carries the 720p15 floor. The top rung is half the old
 * 60 fps ceiling (12 Mbit/s); the lower two are tuned below half (3 -> 2.5, 3 ->
 * 1.2 Mbit/s) because they also drop the frame rate.
 */
export const TIER_BITRATE: Record<ScreenTier, number> = {
  "1080p30": 6_000_000,
  "720p30": 2_500_000,
  "720p15": 1_200_000,
};

/** The ladder, best rung first. */
export const TIER_LADDER: readonly ScreenTier[] = ["1080p30", "720p30", "720p15"];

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
  /**
   * Below this send-side estimate the current rung is a step-down vote. Keyed by
   * rung, because each rung must be judged against what *it* needs: one absolute
   * floor either demotes a lower rung that is already meeting its own rate or
   * leaves it on a path it cannot fill. Absent at the floor, which has nowhere
   * lower to go.
   */
  stepDownBelowBps: Partial<Record<ScreenTier, number>>;
  /** At or above this estimate (with no quality limitation) a step-up vote from
   * that rung. Absent at the top rung. */
  stepUpAboveBps: Partial<Record<ScreenTier, number>>;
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
  // The 1080p30 sender's `targetBitrate` rose 2.59 -> 4.35 Mbit/s across the
  // 58 s Step 6B window (the receipt's publisher table), so an estimate under 3
  // Mbit/s is below what the top rung actually asks and is a step-down vote. At
  // 720p30 the share asks 2.5 Mbit/s, so 1.8 Mbit/s is that rung's floor.
  // Recovery is judged against the rung above: four healthy votes from 720p30
  // need enough for the top rung, and a 5 Mbit/s recovery floor sits above the
  // measured peak and below the 6 Mbit/s ceiling — a floor at the ceiling could
  // never be met from 720p30, stranding the share one rung down for good.
  stepDownBelowBps: { "1080p30": 3_000_000, "720p30": 1_800_000 },
  stepUpAboveBps: { "720p30": 5_000_000, "720p15": 2_200_000 },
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
 *  - WEAK (a step-down vote): the send-side estimate is below this rung's
 *    `stepDownBelowBps`,
 *    or the encoder is bandwidth-limited and running below `lowFps`.
 *  - HEALTHY (a step-up vote): the estimate is at or above this rung's
 *    `stepUpAboveBps` and
 *    the encoder reports no quality limitation.
 *  - Any other informative sample is neutral and resets BOTH streaks to 0.
 *  - A rung change is allowed only when its streak has reached its threshold AND
 *    `nowMs - lastChangeMs >= cooldownMs`. A step moves exactly one rung, so
 *    recovery is `720p15 -> 720p30 -> 1080p30` and the ladder never jumps.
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

  constructor(policy: TierPolicy = DEFAULT_TIER_POLICY, start: ScreenTier = "1080p30") {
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

    const downBelow = this.policy.stepDownBelowBps[this.current];
    const upAbove = this.policy.stepUpAboveBps[this.current];
    const weak =
      (bitrate != null && downBelow !== undefined && bitrate < downBelow) ||
      (reason === "bandwidth" && fps != null && fps < this.policy.lowFps);
    const healthy =
      bitrate != null && upAbove !== undefined && bitrate >= upAbove && reason === "none";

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
 * below the tier keeps its own size. A 1920x1080 source is 1.0 at 1080p30 and
 * 1.5 at the 720p rungs; a 2560x1440 source is 1440/1080 at 1080p30 and 2.0 at
 * 720p; a 960x540 source is 1.0 at every rung. Non-positive dimensions (an
 * unknown capture size) return 1, which leaves the source untouched.
 */
export function tierScale(tier: ScreenTier, width: number, height: number): number {
  if (!(width > 0) || !(height > 0)) return 1;
  const size = TIER_SIZE[tier];
  return Math.max(1, width / size.width, height / size.height);
}

/**
 * Whether a live share should switch to the motion-preserving fallback.
 *
 * At the floor rung (`720p15`) there is no lower tier to step to, so a
 * bandwidth-limited encoder still below the floor's own frame-rate ceiling
 * (`TIER_FPS["720p15"]`, 15 fps — the floor's "below floor fps" state) would
 * otherwise hold 1280x720 under `maintain-resolution` and drop to a ~1 fps
 * slideshow. Only that exact evidence returns true: the floor tier, a
 * `"bandwidth"` quality limitation, and a measured frame rate below the floor's
 * fps ceiling. The caller then lets the encoder trade resolution for frame rate
 * (`balanced`). Healthy samples (including 20 fps), other rungs, unknown
 * limitations and absent frame rates all return false, so an ordinary share
 * keeps `maintain-resolution` unchanged.
 */
export function preferMotion(tier: ScreenTier, sample: TierSample): boolean {
  return (
    tier === "720p15" &&
    sample.qualityLimitationReason === "bandwidth" &&
    sample.framesPerSecond != null &&
    sample.framesPerSecond < TIER_FPS["720p15"]
  );
}
