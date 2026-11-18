// Pre-join: the step between "I want to be in that meeting" and being in it.
//
// The local preview, the microphone/camera choice and the mute-on-entry toggles
// all happen here, before the signalling socket exists — so nothing is sent and
// nothing is joined until the person chooses to. A failed capture is reported
// and the join still works, as a receiver.

import { byId, setError, setText } from "../dom";
import { setIcon } from "../icons";
import { t } from "../i18n";
import { showView, goBack } from "../nav";
import * as media from "../media";
import { fillDeviceSelect, getPreferred, setPreferred } from "../devices";
import { joinRoom } from "../api";
import { credentialFor, getDisplayName, saveCredential } from "../session";

export type PrejoinSession = { room: string; passcode: string };

let session: PrejoinSession | null = null;
let micOn = true;
let camOn = true;

export const getPrejoinSession = (): PrejoinSession | null => session;

export function initPrejoin(deps: { onJoined: () => void }): void {
  byId("b-prejoin-back").addEventListener("click", () => {
    void closePrejoin();
  });
  byId("b-join-now").addEventListener("click", () => {
    void joinNow(deps);
  });
  byId("p-mic").addEventListener("click", () => {
    micOn = !micOn;
    const track = media.micTrack();
    if (track) track.enabled = micOn;
    paintToggles();
  });
  byId("p-cam").addEventListener("click", () => {
    camOn = !camOn;
    const track = media.camTrack();
    if (track) track.enabled = camOn;
    paintToggles();
  });
  for (const id of ["sel-mic", "sel-cam"]) {
    byId<HTMLSelectElement>(id).addEventListener("change", () => {
      setPreferred(id === "sel-mic" ? "audioinput" : "videoinput", byId<HTMLSelectElement>(id).value);
      void preview();
    });
  }
}

export async function openPrejoin(room: string, passcode: string): Promise<void> {
  session = { room, passcode };
  micOn = true;
  camOn = true;
  setError("prejoin-error", null);
  setText("prejoin-room", room);
  showView("view-prejoin");
  await preview();
}

/**
 * The join itself: POST for a credential, and only then hand over to the
 * meeting. Doing it here rather than on the meeting's socket is what makes a
 * wrong passcode, a locked room or a full meeting an answer on *this* screen —
 * with the preview still running — instead of a socket that silently fails to
 * open after the person has already committed.
 *
 * A tab that already holds a credential for this room (a refresh, a return
 * from the share screen) presents it, so re-entering does not mint a second
 * seat for the same person.
 */
async function joinNow(deps: { onJoined: () => void }): Promise<void> {
  if (!session) return;
  const button = byId<HTMLButtonElement>("b-join-now");
  button.disabled = true;
  byId("join-spinner").hidden = false;
  setText("join-now-label", t("prejoin.joining"));
  setError("prejoin-error", null);

  const name = getDisplayName();
  const held = credentialFor(session.room);
  if (held) {
    // This tab already holds a credential for this room, and a credential is a
    // seat: the socket re-attaches it (ADR-0016). That covers the creator
    // entering their own room, a return from the share screen, and a reload.
    // Posting to join here would mint a *second* pair for the same person and
    // leave the first seat behind with nobody on it.
    enterMeeting(deps);
    return;
  }
  try {
    const issued = await joinRoom(session.room, {
      display_name: name,
      passcode: session.passcode,
    });
    saveCredential({
      room_id: issued.room_id,
      participant_id: issued.participant_id,
      token: issued.token,
      display_name: name,
      passcode: session.passcode,
    });
  } catch (error) {
    byId("join-spinner").hidden = true;
    setText("join-now-label", t("prejoin.join"));
    button.disabled = false;
    setError("prejoin-error", (error as Error).message);
    return;
  }
  enterMeeting(deps);
}

/** Hand the preview's stream over and show the meeting. */
function enterMeeting(deps: { onJoined: () => void }): void {
  // The preview stops consuming the stream: the meeting takes it over.
  byId<HTMLVideoElement>("preview-video").srcObject = null;
  deps.onJoined();
}

async function preview(): Promise<void> {
  const join = byId<HTMLButtonElement>("b-join-now");
  join.disabled = true;
  byId("join-spinner").hidden = false;
  setText("join-now-label", t("prejoin.starting"));

  const stream = await media.acquire({
    video: true,
    audio: true,
    deviceId: { video: getPreferred("videoinput"), audio: getPreferred("audioinput") },
  });

  // Device labels are only readable once capture is permitted; fill them now.
  await fillDeviceSelect(byId<HTMLSelectElement>("sel-mic"), "audioinput");
  await fillDeviceSelect(byId<HTMLSelectElement>("sel-cam"), "videoinput");

  if (stream) {
    if (media.micTrack()) media.micTrack()!.enabled = micOn;
    if (media.camTrack()) media.camTrack()!.enabled = camOn;
    byId<HTMLVideoElement>("preview-video").srcObject = stream;
    byId("prejoin-error").hidden = true;
  } else {
    byId<HTMLVideoElement>("preview-video").srcObject = null;
    const banner = byId("prejoin-error");
    banner.hidden = false;
    banner.textContent = t("room.captureFailed", { error: media.getCaptureError() ?? "" });
  }

  byId("join-spinner").hidden = true;
  setText("join-now-label", t(stream ? "prejoin.join" : "prejoin.joinReceiver"));
  join.disabled = false;
  paintToggles();
}

function paintToggles(): void {
  const failed = media.getLocalStream() === null;
  paintToggle("p-mic", !micOn, "mic", "micOff", failed);
  paintToggle("p-cam", !camOn, "camera", "cameraOff", failed);
  const preview = byId<HTMLVideoElement>("preview-video");
  preview.hidden = !camOn;
  byId("preview-off").hidden = camOn;
  if (failed) {
    preview.hidden = true;
    byId("preview-off").hidden = false;
  }
}

function paintToggle(
  id: string,
  off: boolean,
  onIcon: "mic" | "camera",
  offIcon: "micOff" | "cameraOff",
  disabled: boolean,
): void {
  const el = byId<HTMLButtonElement>(id);
  el.disabled = disabled;
  el.classList.toggle("off", off);
  el.setAttribute("aria-pressed", String(off));
  const slot = el.querySelector<HTMLElement>("[data-icon]");
  if (slot) setIcon(slot, off ? offIcon : onIcon);
}

async function closePrejoin(): Promise<void> {
  media.releaseStream();
  session = null;
  goBack("view-welcome");
}
