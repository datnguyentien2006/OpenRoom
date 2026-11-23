// In-meeting: tiles, roster, controls, connection state, leaving.
//
// One activity-equivalent view, assembled from regions (header, stage,
// control bar) rather than a monolith. The layout is modelled on the structure
// the UI study found (docs/ui/apk-ui-study.md): a grouped control bar with an
// overflow, panels that overlay the stage, and a destructive action behind a
// confirmation. Controls the server cannot yet honour are present but
// disabled and labelled "not wired yet" â€” never faked.

import { byId, clear, h, setError, setText } from "../dom";
import { icon, type IconName, setIcon } from "../icons";
import { t } from "../i18n";
import { announce } from "../a11y";
import { showView } from "../nav";
import { clearCredential, credentialFor, getMe } from "../session";
import * as media from "../media";
import * as signal from "../signal";
import { addTile, attachRemoteAudio, clearRemoteTiles, setTileFlags, setTileLabel } from "../components/tile";
import { clearBanner, setBanner } from "../components/banner";
import { closeDialog, openDialog } from "../components/dialog";
import { setPanelOpen, togglePanel } from "../components/panel";
import { button } from "../components/button";
import { openSettings } from "./settings";
import { inviteLink } from "./share";
import { drawQr } from "../qr";

let roster: signal.RosterEntry[] = [];
let room: string | null = null;
let remotes: media.Remote[] = [];
let tileIndex = new Map<string, number>();
let layout: "gallery" | "speaker" = "gallery";
let micOn = true;
let camOn = true;
let locked = false;
/// The room's host-mute policy, from the join frame (ADR-0018). Allow is the
/// product default; the value below is replaced by `joined` before any frame.
let muteMode: signal.MuteMode = "allow";
/// This participant's mic is down because a host forced it.
let hostMuted = false;
let removeTarget: signal.RosterEntry | null = null;
let bannerTimer: number | null = null;
let clockTimer: number | null = null;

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
  byId("b-lock").addEventListener("click", () => void toggleLock());
  byId("b-remove-cancel").addEventListener("click", () => closeDialog(byId<HTMLDialogElement>("dlg-remove")));
  byId("b-remove-confirm").addEventListener("click", () => {
    const target = removeTarget;
    removeTarget = null;
    closeDialog(byId<HTMLDialogElement>("dlg-remove"));
    if (target) void moderate("remove", target.participant_id);
  });
  byId("b-layout").addEventListener("click", () => {
    layout = layout === "gallery" ? "speaker" : "gallery";
    paintLayout();
  });
  byId("b-copy").addEventListener("click", () => void copyLink());
  byId("b-share").addEventListener("click", () => openInvite());
  byId("b-copy-invite").addEventListener("click", () => void copyLink());
  byId("b-invite-close").addEventListener("click", () => closeDialog(byId<HTMLDialogElement>("dlg-invite")));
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

export async function enterRoom(id: string): Promise<void> {
  const held = credentialFor(id);
  if (!held) {
    // No credential means the join never happened (or storage was wiped). Send
    // the person back to the form rather than opening a socket that cannot be
    // admitted.
    showView("view-welcome", { reset: true });
    setError("welcome-error", t("err.joinAgain"));
    return;
  }
  room = id;
  roster = [];
  remotes = [];
  tileIndex = new Map();
  setError("room-error", null);
  clearBanner();
  setText("room-id", id);
  setConn("connecting");
  setPanelOpen(false);
  byId("lock-badge").hidden = true;
  layout = "gallery";
  locked = false;
  muteMode = "allow";
  hostMuted = false;
  removeTarget = null;
  byId("tiles").replaceChildren();
  byId("stage-empty").hidden = true;
  showView("view-room");

  signal.connect(id, held.token, {
    onOpen: () => {
      setConn("connected");
      // The socket opening *is* the seat: the server redeems the join
      // credential in `ws_handler` before it completes the upgrade, so an offer
      // sent from here can never outrun the seat. Publishing straight from
      // `enterRoom` did, and a 403 there was silent — the person saw themselves
      // and nobody else ever saw them.
      void media.publish(id).catch((error) => setRoomError((error as Error).message));
    },
    onClose: () => {
      if (!room) return;
      setConn("closed");
      setBanner(t("room.socketClosed"), "danger");
    },
    onError: (message) => setRoomError(message),
    onRefused: () => {
      // The server never opened the socket, so this credential is not a seat
      // here: the room outlived its state (a restart), the tab came back with
      // something stale, or the person was removed. Drop it and send them
      // through the door again — minting is the only way back in.
      room = "";
      clearCredential();
      showView("view-welcome", { reset: true });
      setError("welcome-error", t("err.joinAgain"));
    },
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
}

async function onServer(msg: signal.ServerMsg): Promise<void> {
  switch (msg.type) {
    case "joined":
      roster = msg.roster;
      muteMode = msg.mute_mode;
      hostMuted = msg.you.host_muted;
      startClock(msg.started_at, msg.server_now, msg.ends_at);
      // A seat that comes back host-muted (a crash restart, a second tab)
      // must not announce an open mic on the way in: under allow mode that
      // would undo the host's action the moment the socket opened.
      if (hostMuted) {
        const track = media.micTrack();
        if (track) track.enabled = false;
        micOn = false;
      }
      renderRoster();
      await syncSubscriber();
      sendLocalState();
      paintMicCam();
      paintFlags();
      break;
    case "peer_joined":
      if (!roster.some((p) => p.participant_id === msg.entry.participant_id)) roster.push(msg.entry);
      renderRoster();
      await syncSubscriber();
      announce(
        roster.length <= 1 ? t("room.countOne") : t("room.count", { n: roster.length }),
      );
      break;
    case "peer_left":
      roster = roster.filter((p) => p.participant_id !== msg.participant_id);
      renderRoster();
      await syncSubscriber();
      break;
    case "media_state": {
      const entry = roster.find((p) => p.participant_id === msg.participant_id);
      if (entry) {
        entry.mic_muted = msg.mic_muted;
        entry.camera_off = msg.camera_off;
        entry.host_muted = msg.host_muted;
        renderRoster();
        paintFlags();
      }
      // A host mute is a directive, not a suggestion: my own capture state
      // complies with the room's truth (the server enforces it on the media
      // plane regardless). My own echoes agree by construction, so this only
      // ever bites when the room says muted while my track says open.
      if (msg.participant_id === getMe()?.participant_id) {
        hostMuted = msg.host_muted;
        const track = media.micTrack();
        if (track && track.enabled === msg.mic_muted) {
          track.enabled = !msg.mic_muted;
          micOn = !msg.mic_muted;
        }
        // Painted even when the mic flag did not change: in allow mode the
        // same mute means a live control, in strict a disabled one.
        paintMicCam();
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
    case "roster":
      // A snapshot, not a delta: the room's truth at the moment the server
      // changed a role. Applying it wholesale means a missed or late frame
      // can never leave a stale badge behind.
      roster = msg.roster;
      renderRoster();
      break;
    case "room_locked":
      locked = msg.locked;
      paintLock();
      announce(t(msg.locked ? "room.lockedAnnounce" : "room.unlockedAnnounce"));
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
    .filter((p) => p.participant_id !== getMe()?.participant_id)
    .map((p) => ({ participant_id: p.participant_id, name: p.name }));
  await media.syncSubscriber(room, remotes);
  paintFlags();
}

function toggleMic(): void {
  // Strict mode: the mic is the host's until they release it; the control is
  // rendered disabled, and this guard keeps the rule true if it is reached
  // anyway (keyboard, a stale re-render).
  if (hostMuted && muteMode === "strict") return;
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
  // A forced mic is not the participant's to switch in strict mode: the
  // control reads "Muted by host" and does not accept a click. In allow mode
  // the host's mute is a starting point, so the normal control stays live.
  const forcedDown = hostMuted && muteMode === "strict";
  paintControl(
    "b-mic",
    "mic",
    "micOff",
    !micOn || forcedDown,
    forcedDown ? "room.mutedByHost" : "room.micOff",
    "room.mic",
  );
  paintControl("b-cam", "camera", "cameraOff", !camOn, "room.camOff", "room.cam");
  const disabled = media.getLocalStream() === null || forcedDown;
  byId<HTMLButtonElement>("b-mic").disabled = disabled;
  byId<HTMLButtonElement>("b-cam").disabled = media.getLocalStream() === null;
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
  // The dock is icon-only, so the name has to live in the attributes: the
  // accessible name *and* the hover tooltip carry the same state-bearing word.
  const name = t(off ? offLabel : onLabel);
  el.setAttribute("aria-label", name);
  el.title = name;
}

/** `hh:mm:ss`, hours uncapped: a meeting that runs past a day says so. */
function hms(secs: number): string {
  const h = Math.floor(secs / 3600);
  const m = Math.floor((secs % 3600) / 60);
  const s = secs % 60;
  return [h, m, s].map((n) => String(n).padStart(2, "0")).join(":");
}

/**
 * The meeting clock: elapsed time since the room was opened.
 *
 * Both facts come from the server, in the `joined` frame: `started_at` is the
 * room's creation time and `server_now` is the server's clock at that moment.
 * The pair is turned into an offset against `Date.now()`, so a browser whose
 * clock is wrong still counts the meeting correctly, and the number survives a
 * reload because it is the room's age, not this tab's.
 *
 * `ends_at` is the plan's deadline or `null` when the plan has none. Unset
 * means the limit is not drawn at all — an "unlimited" badge would be a limit
 * the product does not have.
 */
function startClock(startedAt: number, serverNow: number, endsAt: number | null): void {
  stopClock();
  // A server that predates these fields sends neither, and a clock is not worth
  // painting "NaN:NaN:NaN" over: no facts, no clock.
  if (!Number.isFinite(startedAt) || !Number.isFinite(serverNow)) return;
  // Positive when the browser's clock is behind the server's.
  const skewMs = serverNow * 1000 - Date.now();
  const clock = byId("room-clock");
  const elapsed = byId("room-elapsed");
  const limit = byId("room-limit");
  const paint = (): void => {
    const nowMs = Date.now() + skewMs;
    const age = hms(Math.max(0, Math.floor((nowMs - startedAt * 1000) / 1000)));
    setText("room-elapsed", age);
    clock.setAttribute("aria-label", t("room.elapsed", { time: age }));
    if (endsAt === null) {
      limit.hidden = true;
      return;
    }
    const left = hms(Math.max(0, Math.floor((endsAt * 1000 - nowMs) / 1000)));
    setText("room-limit", t("room.endsIn", { time: left }));
    limit.hidden = false;
  };
  paint();
  clock.hidden = false;
  clockTimer = window.setInterval(paint, 1000);
}

function stopClock(): void {
  if (clockTimer !== null) window.clearInterval(clockTimer);
  clockTimer = null;
}

function paintFlags(): void {
  const local = document.getElementById("tile-local");
  if (local) setTileFlags(local, { micMuted: !micOn, camOff: !camOn });
  for (const [key, index] of tileIndex) {
    const wrap = document.getElementById(`tile-${key}`);
    // The tile's position indexes the subscriber's remote list; the flags live
    // on the roster entry for that same member.
    const member = roster.find((p) => p.participant_id === remotes[index]?.participant_id);
    if (!wrap || !member) continue;
    setTileLabel(wrap, member.name || member.participant_id);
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
  const me = roster.find((p) => p.participant_id === getMe()?.participant_id);
  for (const person of roster) {
    const isMe = person.participant_id === getMe()?.participant_id;
    const flags = h("span", { class: "flags" });
    if (person.mic_muted) flags.append(icon("micOff", { title: t("room.muted") }));
    if (person.camera_off) flags.append(icon("cameraOff", { title: t("room.camOffFlag") }));
    const roleLabels: Record<string, string> = {
      host: t("room.role.host"),
      cohost: t("room.role.cohost"),
      guest: t("room.role.guest"),
    };
    const row = h(
      "li",
      {},
      icon("user"),
      h("span", { class: "who" }, person.name || person.participant_id, isMe ? ` (${t("room.you")})` : ""),
      h("span", { class: "badge", text: roleLabels[person.role] ?? person.role }),
      flags,
    );
    // Moderation actions live on the row they act on, and appear exactly when
    // this member may use them (the server enforces the same matrix; the UI
    // mirrors it so a guest sees an honest, quiet list).
    if (me && mayModerate(me, person)) {
      row.append(memberActions(me, person));
    }
    list.append(row);
  }
  paintLock();
  updateCount();
}

/**
 * The moderation matrix, read-side (ADR: the full matrix lives in zoom-domain
 * and is enforced there; this mirror only decides which buttons render):
 * the host may act on everyone but themself; a co-host may act on guests
 * only. Role changes re-render the roster, so the buttons follow promotions
 * and revocations.
 */
function mayModerate(me: signal.RosterEntry, target: signal.RosterEntry): boolean {
  if (me.participant_id === target.participant_id) return false;
  if (me.role === "host") return true;
  if (me.role === "cohost") return target.role === "guest";
  return false;
}

function memberActions(me: signal.RosterEntry, person: signal.RosterEntry): HTMLElement {
  const wrap = h("span", { class: "row-actions" });
  const name = person.name || person.participant_id;
  const add = (action: string, glyph: IconName, labelKey: string, coHost = true): void => {
    const label = t(labelKey, { name });
    const btn = h("button", {
      class: "icon-btn mini",
      type: "button",
      dataset: { action, target: person.participant_id },
      title: label,
      "aria-label": label,
    });
    btn.append(icon(glyph));
    btn.addEventListener("click", () => {
      if (action === "remove") {
        // Destructive to the target: behind a confirmation, like leaving.
        removeTarget = person;
        byId("dlg-remove-title").textContent = t("room.removeTitle", { name });
        openDialog(byId<HTMLDialogElement>("dlg-remove"), "b-remove-cancel");
        return;
      }
      void moderate(action, person.participant_id, coHost);
    });
    wrap.append(btn);
  };
  if (me.role === "host") {
    if (person.role !== "host") add("host", "user", "room.makeHost");
    // The row's label already says which way the click goes; the body has to
    // agree, or "revoke" would appoint again.
    add(
      "cohost",
      "shield",
      person.role === "cohost" ? "room.revokeCohost" : "room.makeCohost",
      person.role !== "cohost",
    );
  }
  // A member the host muted gets the release instead (ADR-0018). The label says
  // what the click actually does — grant the mic back, not switch it on — and
  // the body has to agree. The control is offered only for a *host* mute: a
  // release clears the host's rule, it never reaches into a participant's own
  // self-mute, and it never opens their microphone; they unmute themselves. A
  // strict-mode participant is therefore not a dead end.
  if (person.host_muted) add("release", "mic", "room.releaseMember");
  else add("mute", "micOff", "room.muteMember");
  add("remove", "leave", "room.removeMember");
  return wrap;
}

/**
 * POST one moderation action. The server's answer is the verdict: a role
 * action returns the room's roster after the change, and the actor applies it
 * at once rather than waiting for its own fan-out frame (the other windows
 * still learn from that frame). Actions whose outcome is a media flag (mute)
 * or a removal arrive through the fan-out alone.
 */
async function moderate(action: string, target: string, coHost = true): Promise<void> {
  if (!room) return;
  const path = `/api/rooms/${encodeURIComponent(room)}/${action === "cohost" ? "co-host" : action}`;
  const body =
    action === "cohost" ? { participant_id: target, co_host: coHost } : { participant_id: target };
  const res = await fetch(path, {
    method: "POST",
    headers: {
      "content-type": "application/json",
      authorization: `Bearer ${credentialFor(room)?.token ?? ""}`,
    },
    body: JSON.stringify(body),
  });
  if (!res.ok) {
    setRoomError(t("room.actionRefused", { status: res.status }));
    return;
  }
  const answer = (await res.json()) as { roster?: signal.RosterEntry[] };
  if (answer.roster) {
    roster = answer.roster;
    renderRoster();
  }
}

async function toggleLock(): Promise<void> {
  if (!room) return;
  const res = await fetch(`/api/rooms/${encodeURIComponent(room)}/lock`, {
    method: "POST",
    headers: {
      "content-type": "application/json",
      authorization: `Bearer ${credentialFor(room)?.token ?? ""}`,
    },
    body: JSON.stringify({ locked: !locked }),
  });
  if (!res.ok) setRoomError(t("room.actionRefused", { status: res.status }));
}

/** The lock control and its badge: state from the server's fan-out. */
function paintLock(): void {
  const badge = byId("lock-badge");
  badge.hidden = !locked;
  const btn = byId<HTMLButtonElement>("b-lock");
  btn.hidden = !mayModerateRoom();
  btn.setAttribute("aria-pressed", String(locked));
  const label = t(locked ? "room.unlockRoom" : "room.lockRoom");
  btn.title = label;
  btn.setAttribute("aria-label", label);
}

function mayModerateRoom(): boolean {
  const me = roster.find((p) => p.participant_id === getMe()?.participant_id);
  return me?.role === "host" || me?.role === "cohost";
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

/** The invite link for this room, with the passcode in the fragment. */
function currentLink(): string {
  if (!room) return "";
  return inviteLink(room, credentialFor(room)?.passcode ?? "");
}

/** Open the in-meeting invite: the same link and QR as the share screen. */
function openInvite(): void {
  const link = currentLink();
  setText("invite-link", link);
  drawQr(byId<HTMLCanvasElement>("invite-qr"), link);
  openDialog(byId<HTMLDialogElement>("dlg-invite"), "b-invite-close");
}

async function copyLink(): Promise<void> {
  const url = currentLink();
  if (!url) return;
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
  // The overflow lists what the room does not implement. Every row is a real
  // `disabled` button carrying the visible label, so the control is inert in
  // the DOM as well as on screen — the dock holds only controls that act, and a
  // tool that does nothing never sits in the meeting's primary surface looking
  // available.
  const shells: Array<{ key: string; icon: IconName }> = [
    { key: "room.raiseHand", icon: "hand" },
    { key: "room.reactions", icon: "reaction" },
    { key: "room.chat", icon: "chat" },
    { key: "room.shareScreen", icon: "monitor" },
    { key: "room.polls", icon: "poll" },
    { key: "room.whiteboard", icon: "whiteboard" },
    { key: "room.hostTools", icon: "shield" },
    { key: "room.dialpad", icon: "dialpad" },
  ];
  const items = shells.map((entry) =>
    h(
      "li",
      {},
      h(
        "button",
        {
          type: "button",
          class: "more-item",
          disabled: true,
          dataset: { notwired: "1" },
          title: t("room.notWiredBody"),
        },
        icon(entry.icon),
        h("span", { class: "who", text: t(entry.key) }),
        h("span", { class: "badge notwired", text: t("common.notWired") }),
      ),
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
  stopClock();
  byId("room-clock").hidden = true;
  room = null;
  roster = [];
  remotes = [];
  tileIndex = new Map();
  locked = false;
  removeTarget = null;
  if (bannerTimer !== null) window.clearTimeout(bannerTimer);
  bannerTimer = null;
  clearBanner();
  byId("tiles").replaceChildren();
  setError("room-error", null);
  byId("lock-badge").hidden = true;
  byId("stage-empty").hidden = true;
  setText("p-count", "");
  setText("conn", "");
  // `reset`: the meeting is over, so "back" from settings must not reopen an
  // empty room view.
  showView("view-welcome", { reset: true });
  setError("welcome-error", notice ?? null);
}

