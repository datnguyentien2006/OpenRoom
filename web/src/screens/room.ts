// In-meeting: tiles, roster, controls, connection state, leaving.
//
// One activity-equivalent view, assembled from regions (header, stage,
// control bar) rather than a monolith. The layout is modelled on the structure
// the UI study found (docs/ui/apk-ui-study.md): a grouped control bar with an
// overflow, panels that overlay the stage, and a destructive action behind a
// confirmation. Controls the server cannot yet honour are present but
// disabled and labelled "not wired yet" — never faked.

import { byId, clear, h, setError, setText } from "../dom";
import { icon, type IconName, setIcon } from "../icons";
import { t } from "../i18n";
import { announce } from "../a11y";
import { showView } from "../nav";
import { getMe } from "../session";
import * as media from "../media";
import * as signal from "../signal";
import { addTile, attachRemoteAudio, clearRemoteTiles, setTileFlags, setTileLabel } from "../components/tile";
import { clearBanner, setBanner } from "../components/banner";
import { closeDialog, openDialog } from "../components/dialog";
import { setPanelOpen, togglePanel } from "../components/panel";
import { button } from "../components/button";
import { openSettings } from "./settings";

let roster: signal.RosterEntry[] = [];
let room: string | null = null;
let remotes: media.Remote[] = [];
let tileIndex = new Map<string, number>();
let layout: "gallery" | "speaker" = "gallery";
let micOn = true;
let camOn = true;
let bannerTimer: number | null = null;

export const getRoster = (): signal.RosterEntry[] => roster;

export function initRoom(): void {
  byId("b-mic").addEventListener("click", () => toggleMic());
  byId("b-cam").addEventListener("click", () => toggleCam());
  byId("b-leave").addEventListener("click", () => openDialog(byId<HTMLDialogElement>("dlg-leave"), "b-leave-cancel"));
  byId("b-leave-cancel").addEventListener("click", () => closeDialog(byId<HTMLDialogElement>("dlg-leave")));
  byId("b-leave-confirm").addEventListener("click", () => {
    closeDialog(byId<HTMLDialogElement>("dlg-leave"));
    leaveRoom();
  });
  byId("b-people").addEventListener("click", () => togglePanel());
  byId("b-close-people").addEventListener("click", () => setPanelOpen(false));
  byId("b-layout").addEventListener("click", () => {
    layout = layout === "gallery" ? "speaker" : "gallery";
    paintLayout();
  });
  byId("b-copy").addEventListener("click", () => void copyLink());
  byId("b-more").addEventListener("click", () => {
    buildMoreMenu();
    openDialog(byId<HTMLDialogElement>("dlg-more"));
  });
  byId("b-more-close").addEventListener("click", () => closeDialog(byId<HTMLDialogElement>("dlg-more")));

  media.setMediaEvents({
    onLocal: () => undefined,
    onRemoteVideo: (trackId, stream, index) => {
      const key = `remote-${trackId}`;
      addTile(byId("tiles"), {
        key,
        label: remotes[index]?.name ?? "remote",
        stream,
        muted: false,
      });
      tileIndex.set(key, index);
      paintFlags();
      paintLayout();
    },
    onRemoteAudio: (track) => {
      attachRemoteAudio(byId("tiles"), track, (error) => setError("room-error", t("room.playbackBlocked", { error })));
    },
    onResubscribe: () => {
      clearRemoteTiles(byId("tiles"));
      tileIndex = new Map();
    },
    onAudioBlocked: (error) => setError("room-error", t("room.playbackBlocked", { error })),
  });

  // Dynamic control labels follow the language.
  document.addEventListener("zr:lang", () => {
    paintMicCam();
    paintLayout();
  });
  paintMicCam();
  paintLayout();
}

export async function enterRoom(id: string, passcode: string): Promise<void> {
  room = id;
  roster = [];
  remotes = [];
  tileIndex = new Map();
  setError("room-error", null);
  clearBanner();
  setText("room-id", id);
  setConn("connecting");
  setPanelOpen(false);
  layout = "gallery";
  byId("tiles").replaceChildren();
  byId("stage-empty").hidden = true;
  showView("view-room");

  signal.connect(id, passcode, {
    onOpen: () => setConn("connected"),
    onClose: () => {
      if (!room) return;
      setConn("closed");
      setBanner(t("room.socketClosed"), "danger");
    },
    onError: (message) => setRoomError(message),
    onMessage: (msg) => {
      void onServer(msg);
    },
  });

  const stream = media.getLocalStream();
  if (stream) {
    micOn = media.micTrack()?.enabled ?? true;
    camOn = media.camTrack()?.enabled ?? true;
    addTile(byId("tiles"), { key: "local", label: getMe()?.display_name ?? "", stream, muted: true });
  } else {
    // The receiver case: capture failed before joining. Say why, keep the room.
    micOn = false;
    camOn = false;
    setError("room-error", t("room.captureFailed", { error: media.getCaptureError() ?? "" }));
  }
  paintMicCam();
  paintFlags();
  paintLayout();

  try {
    await media.publish(id);
  } catch (error) {
    setRoomError((error as Error).message);
  }
}

async function onServer(msg: signal.ServerMsg): Promise<void> {
  switch (msg.type) {
    case "joined":
      roster = msg.roster;
      renderRoster();
      await syncSubscriber();
      sendLocalState();
      break;
    case "peer_joined":
      if (!roster.some((p) => p.user_id === msg.entry.user_id)) roster.push(msg.entry);
      renderRoster();
      await syncSubscriber();
      announce(
        roster.length <= 1 ? t("room.countOne") : t("room.count", { n: roster.length }),
      );
      break;
    case "peer_left":
      roster = roster.filter((p) => p.user_id !== msg.user_id);
      renderRoster();
      await syncSubscriber();
      break;
    case "media_state": {
      const entry = roster.find((p) => p.user_id === msg.user_id);
      if (entry) {
        entry.mic_muted = msg.mic_muted;
        entry.camera_off = msg.camera_off;
        renderRoster();
        paintFlags();
      }
      break;
    }
    case "room_ended":
      leaveRoom(t("room.ended"));
      break;
    case "removed":
      leaveRoom(t("room.removedByHost"));
      break;
    case "expiry_warning":
      announce(t("room.expiring", { minutes: msg.minutes_left }));
      break;
    case "role_changed": {
      const entry = roster.find((p) => p.user_id === msg.user_id);
      if (entry) {
        entry.role = msg.role;
        renderRoster();
      }
      break;
    }
    case "room_locked":
      break;
    case "error":
      setRoomError(`${msg.code}: ${msg.message}`);
      break;
    case "pong":
      break;
  }
}

async function syncSubscriber(): Promise<void> {
  if (!room) return;
  remotes = roster
    .filter((p) => p.user_id !== getMe()?.user_id)
    .map((p) => ({ user_id: p.user_id, name: p.name }));
  await media.syncSubscriber(room, remotes);
  paintFlags();
}

function toggleMic(): void {
  const track = media.micTrack();
  if (!track) return;
  track.enabled = !track.enabled;
  micOn = track.enabled;
  paintMicCam();
  paintFlags();
  sendLocalState();
}

function toggleCam(): void {
  const track = media.camTrack();
  if (!track) return;
  track.enabled = !track.enabled;
  camOn = track.enabled;
  paintMicCam();
  paintFlags();
  sendLocalState();
}

function sendLocalState(): void {
  signal.send({ type: "media_state", mic_muted: !micOn, camera_off: !camOn });
}

function paintMicCam(): void {
  paintControl("b-mic", "mic", "micOff", !micOn, "room.micOff", "room.mic");
  paintControl("b-cam", "camera", "cameraOff", !camOn, "room.camOff", "room.cam");
  const disabled = media.getLocalStream() === null;
  byId<HTMLButtonElement>("b-mic").disabled = disabled;
  byId<HTMLButtonElement>("b-cam").disabled = disabled;
}

function paintControl(
  id: string,
  onIcon: IconName,
  offIcon: IconName,
  off: boolean,
  offLabel: string,
  onLabel: string,
): void {
  const el = byId<HTMLButtonElement>(id);
  el.classList.toggle("off", off);
  el.setAttribute("aria-pressed", String(off));
  const slot = el.querySelector<HTMLElement>("[data-icon]");
  if (slot) setIcon(slot, off ? offIcon : onIcon);
  const label = el.querySelector<HTMLElement>(".ctl-label");
  if (label) label.textContent = t(off ? offLabel : onLabel);
  el.setAttribute("aria-label", t(off ? offLabel : onLabel));
}

function paintFlags(): void {
  const local = document.getElementById("tile-local");
  if (local) setTileFlags(local, { micMuted: !micOn, camOff: !camOn });
  for (const [key, index] of tileIndex) {
    const wrap = document.getElementById(`tile-${key}`);
    // The tile's position indexes the subscriber's remote list; the flags live
    // on the roster entry for that same member.
    const member = roster.find((p) => p.user_id === remotes[index]?.user_id);
    if (!wrap || !member) continue;
    setTileLabel(wrap, member.name || member.user_id);
    setTileFlags(wrap, { micMuted: member.mic_muted, camOff: member.camera_off });
  }
}

function paintLayout(): void {
  const tiles = byId("tiles");
  tiles.dataset["layout"] = layout;
  const btn = byId<HTMLButtonElement>("b-layout");
  btn.setAttribute("aria-pressed", String(layout === "speaker"));
  const slot = btn.querySelector<HTMLElement>("[data-icon]");
  if (slot) setIcon(slot, layout === "speaker" ? "speaker" : "gallery");
  const label = t(layout === "speaker" ? "room.layoutSpeaker" : "room.layoutGallery");
  btn.setAttribute("title", label);
  btn.setAttribute("aria-label", label);

  const all = [...tiles.querySelectorAll<HTMLElement>(".tile")];
  for (const tile of all) tile.classList.remove("primary");
  if (layout === "speaker") {
    const primary =
      all.find((tile) => tile.id.startsWith("tile-remote")) ?? all.find((tile) => tile.id === "tile-local");
    primary?.classList.add("primary");
  }
}

function renderRoster(): void {
  const list = byId("roster");
  clear(list);
  for (const person of roster) {
    const isMe = person.user_id === getMe()?.user_id;
    const flags = h("span", { class: "flags" });
    if (person.mic_muted) flags.append(icon("micOff", { title: t("room.muted") }));
    if (person.camera_off) flags.append(icon("cameraOff", { title: t("room.camOffFlag") }));
    const roleLabels: Record<string, string> = {
      host: t("room.role.host"),
      cohost: t("room.role.cohost"),
      guest: t("room.role.guest"),
    };
    list.append(
      h(
        "li",
        {},
        icon("user"),
        h("span", { class: "who" }, person.name || person.user_id, isMe ? ` (${t("room.you")})` : ""),
        h("span", { class: "badge", text: roleLabels[person.role] ?? person.role }),
        flags,
      ),
    );
  }
  updateCount();
}

function updateCount(): void {
  const n = roster.length;
  setText("p-count", n <= 1 ? t("room.countOne") : t("room.count", { n }));
  byId("stage-empty").hidden = n !== 1;
}

function setConn(state: "connecting" | "connected" | "reconnecting" | "closed"): void {
  const el = byId("conn");
  el.className = state === "connected" ? "badge ok" : state === "closed" ? "badge danger" : "badge warn";
  el.textContent = t(`conn.${state}`);
}

function setRoomError(message: string): void {
  setError("room-error", message);
}

async function copyLink(): Promise<void> {
  const url = `${location.origin}${location.pathname}?room=${encodeURIComponent(room ?? "")}`;
  try {
    await navigator.clipboard.writeText(url);
    flashMessage(t("room.copied"), "info");
  } catch {
    setRoomError(url);
  }
}

function flashMessage(message: string, kind: "info" | "warn" | "danger"): void {
  if (bannerTimer !== null) window.clearTimeout(bannerTimer);
  setBanner(message, kind);
  bannerTimer = window.setTimeout(() => clearBanner(), 2500);
}

function buildMoreMenu(): void {
  const shells: Array<{ key: string; icon: IconName }> = [
    { key: "room.raiseHand", icon: "hand" },
    { key: "room.reactions", icon: "reaction" },
    { key: "room.polls", icon: "poll" },
    { key: "room.whiteboard", icon: "whiteboard" },
    { key: "room.hostTools", icon: "shield" },
    { key: "room.dialpad", icon: "dialpad" },
    { key: "room.invite", icon: "invite" },
  ];
  const items = shells.map((entry) =>
    h(
      "li",
      { dataset: { notwired: "1" }, title: t("room.notWiredBody") },
      icon(entry.icon),
      h("span", { class: "who", text: t(entry.key) }),
      h("span", { class: "badge notwired", text: t("common.notWired") }),
    ),
  );
  const settings = button({ labelKey: "nav.settings", icon: "settings", showText: true, variant: "ghost" });
  settings.addEventListener("click", () => {
    closeDialog(byId<HTMLDialogElement>("dlg-more"));
    openSettings();
  });
  items.push(h("li", {}, settings));
  byId("more-list").replaceChildren(...items);
}

function leaveRoom(notice?: string): void {
  signal.close();
  media.teardown();
  room = null;
  roster = [];
  remotes = [];
  tileIndex = new Map();
  if (bannerTimer !== null) window.clearTimeout(bannerTimer);
  bannerTimer = null;
  clearBanner();
  byId("tiles").replaceChildren();
  setError("room-error", null);
  byId("stage-empty").hidden = true;
  setText("p-count", "");
  setText("conn", "");
  // `reset`: the meeting is over, so "back" from settings must not reopen an
  // empty room view.
  showView("view-lobby", { reset: true });
  setError("lobby-error", notice ?? null);
}
