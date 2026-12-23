// The share control's face: the small state machine behind #b-screen.
//
// The control is icon-only, so its face is carried entirely by attributes
// (aria-label/title, aria-pressed, disabled). Keeping the mapping pure means
// every branch - idle, starting, sharing and the stop in flight - is pinned by
// a test that fails if a branch is reverted, rather than by eyeballing a
// button whose glyph never changes.

export type ShareFace = "idle" | "starting" | "sharing" | "stop";

export interface ShareFaceView {
  face: ShareFace;
  /** Catalog key for the control's name. */
  labelKey: string;
  /** `aria-pressed`: whether this seat is presenting (or stopping a share). */
  pressed: boolean;
  /** Whether the control refuses a press in this face. */
  disabled: boolean;
}

const FACES: Record<ShareFace, Omit<ShareFaceView, "face">> = {
  idle: { labelKey: "room.shareScreenStart", pressed: false, disabled: false },
  starting: { labelKey: "room.shareStarting", pressed: false, disabled: true },
  sharing: { labelKey: "room.shareScreenStop", pressed: true, disabled: false },
  stop: { labelKey: "room.shareStopping", pressed: true, disabled: true },
};

/**
 * Resolve the face from the three flags the room keeps.
 *
 * Precedence matters: a stop in flight outranks a live share (the button must
 * not invite a second stop), which outranks a start in flight (the share only
 * becomes live after the publish).
 */
export function shareFace(state: { sharing: boolean; starting: boolean; stopping: boolean }): ShareFaceView {
  const face: ShareFace = state.stopping
    ? "stop"
    : state.sharing
      ? "sharing"
      : state.starting
        ? "starting"
        : "idle";
  return { face, ...FACES[face] };
}
