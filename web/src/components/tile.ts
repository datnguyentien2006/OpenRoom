// A meeting tile: the video, the name plate, and the mute/camera indicators.
//
// Tile identity is the wrapper's id (`tile-local`, `tile-<trackId>`), which is
// what the E2E driver reads via `closest("div").id`; it is not derived from
// markup order, so the gallery can gain overlays without breaking that probe.

import { h } from "../dom";
import { icon } from "../icons";

export type TileFlags = { micMuted: boolean; camOff: boolean };

export function addTile(
  container: HTMLElement,
  opts: { key: string; label: string; stream: MediaStream; muted: boolean },
): HTMLElement {
  const id = `tile-${opts.key}`;
  const existing = document.getElementById(id);
  if (existing) {
    const video = existing.querySelector("video");
    if (video && video.srcObject !== opts.stream) video.srcObject = opts.stream;
    return existing;
  }

  const video = h("video", { autoplay: true, playsInline: true, muted: opts.muted });
  const avatar = h("div", { class: "avatar", hidden: true });
  const name = h("span", { class: "tile-name", text: opts.label });
  const flags = h("div", { class: "tile-flags", hidden: true });
  const wrap = h("div", { class: "tile", id, dataset: { key: opts.key } }, avatar, video, name, flags);
  container.append(wrap);
  video.srcObject = opts.stream;
  return wrap;
}

/** Two-letter initials for the audio-only avatar: first and last word. */
function initials(label: string): string {
  const words = label.trim().split(/\s+/).filter(Boolean);
  if (words.length === 0) return "?";
  const first = words[0] as string;
  const last = words[words.length - 1] as string;
  return (words.length === 1 ? first.slice(0, 2) : first[0]! + last[0]!).toUpperCase();
}

export function setTileLabel(wrap: HTMLElement, label: string): void {
  const name = wrap.querySelector(".tile-name");
  if (name) name.textContent = label;
  const avatar = wrap.querySelector<HTMLElement>(".avatar");
  if (avatar) avatar.textContent = initials(label);
}

export function setTileFlags(wrap: HTMLElement, flags: TileFlags): void {
  // Camera-off belongs to the wrapper, not to the icon box: the <video> is a
  // sibling of .tile-flags, so a tile that never grew a flags box would keep
  // its last decoded frame on screen as if it were live. The class is what
  // hides that frame (screens.css); the icon below only says why.
  wrap.classList.toggle("cam-off", flags.camOff);
  // The live-camera face is the prototype's silver gradient; an audio-only
  // tile is the flat tile surface with an avatar on it.
  wrap.classList.toggle("video-on", !flags.camOff);
  const avatar = wrap.querySelector<HTMLElement>(".avatar");
  if (avatar) avatar.hidden = !flags.camOff;
  const box = wrap.querySelector<HTMLElement>(".tile-flags");
  if (!box) return;
  box.replaceChildren();
  if (flags.micMuted) box.append(icon("micOff"));
  if (flags.camOff) box.append(icon("cameraOff"));
  box.hidden = !flags.micMuted && !flags.camOff;
}

export function removeTile(key: string): void {
  document.getElementById(`tile-${key}`)?.remove();
}

/** Remove every remote tile and audio element (a subscriber rebuild).
 *  `keep` is the element the browser is currently fullscreening: removing it
 *  is what exits fullscreen, so a rebuild keeps it and `addTile` swaps its
 *  stream in place. */
export function clearRemoteTiles(container: HTMLElement, keep?: HTMLElement | null): void {
  for (const el of [...container.children]) {
    if (el === keep) continue;
    const id = el.id;
    if (id.startsWith("tile-remote-") || id.startsWith("audio-")) el.remove();
  }
}

/** Attach remote audio to its own element — the subscriber answer carries no
 * msid, so `RTCTrackEvent.streams` is empty and the video tile's MediaStream
 * never holds the audio track. */
export function attachRemoteAudio(
  container: HTMLElement,
  track: MediaStreamTrack,
  onBlocked: (message: string) => void,
): HTMLAudioElement {
  const audio = h("audio", { id: `audio-${track.id}`, autoplay: true });
  audio.srcObject = new MediaStream([track]);
  container.append(audio);
  void audio.play().catch((error: Error) => onBlocked(error.message));
  return audio;
}
