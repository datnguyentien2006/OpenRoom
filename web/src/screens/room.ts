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
import { clearCredential, credentialFor, getCredential, getMe, saveCredential } from "../session";
import {
  breakoutAnnounce,
  breakoutClose,
  breakoutExtend,
  breakoutHelp,
  breakoutJoin,
  breakoutMove,
  breakoutOpen,
  breakoutStatus,
  joinRoom,
  setSharePolicy,
  startShare,
  stopShare,
} from "../api";
import * as breakout from "../breakout";
import * as media from "../media";
import * as wbcodec from "../whiteboard";
import * as filecodec from "../files";
import * as signal from "../signal";
import { addTile, attachRemoteAudio, clearRemoteTiles, setTileFlags, setTileLabel } from "../components/tile";
import { clearBanner, setBanner } from "../components/banner";
import { closeDialog, openDialog } from "../components/dialog";
import { isPanelOpen, setPanelOpen } from "../components/panel";
import { button } from "../components/button";
import { initPen, resetPen, togglePen } from "../pen";
import { shareFace } from "../share-face";
import { openSettings } from "./settings";
import { inviteLink } from "./share";
import { drawQr } from "../qr";
import { getPreferred, listDevices, setPreferred } from "../devices";

let roster: signal.RosterEntry[] = [];
let room: string | null = null;
/// Bumped whenever the room context ends or changes (enter, leave, breakout
/// transition): async UI flows capture it and never mutate a newer room.
let roomEpoch = 0;
let remotes: media.Remote[] = [];
/// Tile key -> which participant stream it shows. The kind is carried here
/// because a participant now has two video tiles (camera and screen) and the
/// label/flags for each differ.
let tileIndex = new Map<string, { index: number; kind: media.RemoteVideoKind }>();
let layout: "gallery" | "speaker" = "gallery";
let micOn = true;
let camOn = true;
let locked = false;
/// The room's host-mute policy, from the join frame (ADR-0018). Allow is the
/// product default; the value below is replaced by `joined` before any frame.
let muteMode: signal.MuteMode = "allow";
/// This participant's mic is down because a host forced it.
let hostMuted = false;
/// The participant presenting their screen, if any: the server's single slot.
/// A joiner learns it from `joined`; everyone else from `presenter_changed`.
let presenterId: string | null = null;
/// Who may start a share here (`all` | `host_only`), from the join frame.
let sharePolicy: signal.SharePolicy = "all";
/// This participant is presenting and the display track is live.
let sharing = false;
/// A share is being acquired/claimed/published: the control shows it busy.
let startingShare = false;
/// Re-entrancy guard: stopping the display track fires `ended`, which would
/// otherwise POST a second stop for a share that is already gone.
let stoppingShare = false;
/// The screen tile's zoom mode: letterboxed ("fit") or native pixels
/// ("native"). There is no crop mode: a share is read, never cut, so
/// fullscreen is Fit too.
let screenZoom: "fit" | "native" = "fit";
let removeTarget: signal.RosterEntry | null = null;
let bannerTimer: number | null = null;
let clockTimer: number | null = null;
/// The room-error toast's auto-dismiss timer, and whether the pointer is
/// holding it open (a hover pauses the countdown).
let roomErrorTimer: number | null = null;
/// The fullscreen HUD's idle timer (fades the pill after 2.5 s).
let hudTimer: number | null = null;
/// The pointer is resting on the annotation bar inside fullscreen: keep the
/// HUD awake while held.
let hudHover = false;
/// A press started on the annotation bar (tool click or drag grip): keeps the
/// HUD awake until its pointerup/pointercancel, even if the pointer moves off.
let hudDrag = false;
/// How long a room error stays up, and how long the HUD stays before fading.
const ROOM_ERROR_MS = 6000;
const HUD_IDLE_MS = 2500;
/// Chat lines in the server's order: the ring buffer's history, then each
/// `chat` frame. Rendered as text only, never markup.
let chatLines: signal.ChatLine[] = [];
/// The transcript cap, mirroring the server's ring buffer: a long meeting must
/// not grow the list without bound. Older lines drop first.
const CHAT_MAX_LINES = 500;
/// Unread chat: `chat` lines from another participant that arrived while the
/// Chat tab was not showing. Cleared when that tab is opened, and on leave.
let chatUnread = 0;
/// The panel's active tab.
let panelTab: "people" | "chat" = "people";
/// This participant has their hand up. Optimistic on click; the server's
/// `hand_raised` frame is the truth that follows.
let handRaised = false;
/// This participant's microphone is producing speech, from the local analyser
/// (media.ts). Drives this seat's own tile ring.
let localSpeaking = false;
/// The reaction picker pill is open. One overlay at a time: opening it closes
/// the side panel and the overflow dialog, and Esc/the dock button close it.
let reactionPickerOpen = false;
/// The badges' removal timers, so a leave clears them with the room instead of
/// letting a timeout fire into the next meeting.
const reactionTimers = new Set<number>();
/// How long a reaction badge lives: the overlay's TTL in the Rust clients
/// (`ReactionOverlayState::TTL_MS`), and the CSS animation's duration.
const REACTION_MS = 2500;
/// The overflow lane shows at most this many reactions at once (the desktop
/// lane's cap; the overlay itself caps at 32).
const REACTION_LANE_MAX = 4;

/* -- breakout state --------------------------------------------------------- */

/// The last authoritative breakout view for this seat (WS snapshot).
let bSnapshot: breakout.BreakoutSnapshot | null = null;
/// The last tree-wide update (WS `breakout_tree` or a binary state notice).
let bTree: breakout.BreakoutTreeState | null = null;
/// The transition barrier: one move at a time, deduplicated by revision.
const bBarrier = new breakout.TransitionBarrier();
/// The last breakout event, for the E2E hook.
let bLastEvent = "none";
/// Host-side pending help alerts (one per room, capped).
let bHelpQueue = new breakout.HelpQueue();
/// Ask-for-help cooldown, mirroring the server's per-room budget.
let bHelpCooldownUntil = 0;
/// Announcements already shown, keyed `session:seq` (WS and or-rel repeat).
let bAnnouncementSeen = new Set<string>();
let bToastTimer: number | null = null;
let bClockTimer: number | null = null;
/// The clock as of the last server frame: remaining/countdown at `at`.
let bClockBase: {
  remaining: number;
  countdown: number;
  phase: breakout.BreakoutPhase;
  at: number;
} | null = null;
/// Main room of the tree this tab belongs to (for fallback when a target is
/// gone); persisted per tab so a reload inside a child still knows it.
let bParentRoomId: string | null = null;
let bParentPasscode = "";
/// A move is draining/joining: suppress the old socket's close banner.
let bTransitioning = false;
/// A target room that just refused a join: do not chase it again for a minute.
let bFailedTarget: { roomId: string; until: number } | null = null;
/// The inactive tree usually precedes its move directives: wait briefly.
let bInactiveFallbackTimer: number | null = null;
/// Manual assignments kept while the setup form re-renders.
let bAssignDraft = new Map<string, number>();
/// Where the parent room id and passcode survive a reload in a child room.
const BREAKOUT_TREE_KEY = "or.breakout.tree";
/// One REST breakout bootstrap per WS connection, hosts only. Guests must
/// never call `/breakout` (the server answers 403); the WS snapshot is their
/// authority. Reset when a room is entered or left.
let breakoutRefreshDone = false;
let breakoutRefreshInFlight = false;
/// Local seat's host role on the previous roster evaluation (demotion check).
let breakoutWasHost = false;
/// Invalidates in-flight host bootstrap after a demotion / room reset.
let breakoutBootstrapGen = 0;

export const getRoster = (): signal.RosterEntry[] => roster;

/** The screen-share state the E2E hook reports (read-only). */
export const getShareState = (): {
  presenterId: string | null;
  sharePolicy: signal.SharePolicy;
  sharing: boolean;
} => ({ presenterId, sharePolicy, sharing });

export function initRoom(): void {
  byId("b-mic").addEventListener("click", () => toggleMic());
  byId("b-cam").addEventListener("click", () => toggleCam());
  byId("b-leave").addEventListener("click", () => openDialog(byId<HTMLDialogElement>("dlg-leave"), "b-leave-cancel"));
  byId("b-leave-cancel").addEventListener("click", () => closeDialog(byId<HTMLDialogElement>("dlg-leave")));
  byId("b-leave-confirm").addEventListener("click", () => {
    closeDialog(byId<HTMLDialogElement>("dlg-leave"));
    leaveRoom();
  });
  byId("b-people").addEventListener("click", () => togglePeople());
  byId("tab-people").addEventListener("click", () => setPanelTab("people"));
  byId("tab-chat").addEventListener("click", () => setPanelTab("chat"));
  byId("b-chat").addEventListener("click", () => toggleChat());
  byId("b-hand").addEventListener("click", () => toggleHand());
  byId("b-reaction").addEventListener("click", () => toggleReactionPicker());
  byId("b-pen").addEventListener("click", () => togglePen());
  initWhiteboard();
  initAnnotation();
  // The always-on pen floats over the Stage: one local layer per surface, so
  // ink over a share never lands in the whiteboard and undo stays contextual.
  const stageEl = document.querySelector<HTMLElement>(".stage");
  if (stageEl) {
    initPen({
      stage: stageEl,
      surfaceKey: () =>
        wbBoard.open
          ? `wb:${wbBoard.activePage}`
          : annState.active
            ? `share:${annState.shareSession}`
            : "stage",
      // The annotation layer already derives the video's picture rect; the pen
      // only translates it from the tile into the Stage's coordinates.
      contentRect: () => penContentRect(stageEl),
    });
  }
  initFiles();
  initBreakout();
  // The broadcast toast is fixed below the room header, the member HUD and
  // #room-banner: #room-banner is shown/changed just as the HUD appears, so
  // recompute its offset on any banner mutation (hidden, class or text) and on
  // viewport (HUD row) changes.
  new MutationObserver(() => paintBreakoutHud()).observe(byId("room-banner"), {
    attributes: true,
    attributeFilter: ["hidden", "class"],
    childList: true,
    subtree: true,
  });
  window.addEventListener("resize", () => paintBreakoutHud());
  // Esc closes the pill first, like every other overlay in the room; dialogs
  // keep their own native Esc handling.
  document.addEventListener("keydown", (event) => {
    if (event.key !== "Escape") return;
    if (reactionPickerOpen) closeReactionPicker();
    if (quickDevicesOpen) toggleQuickDevices(false);
  });
  // The two carets beside the mic/cam pills are the quick device popover's
  // doors, and a click anywhere else puts it away.
  byId("b-mic-devices").addEventListener("click", () => toggleQuickDevices());
  byId("b-cam-devices").addEventListener("click", () => toggleQuickDevices());
  document.addEventListener("click", (event) => {
    if (!quickDevicesOpen) return;
    const target = event.target as HTMLElement;
    if (target.closest("#p-quick, #b-mic-devices, #b-cam-devices")) return;
    toggleQuickDevices(false);
  });
  byId("p-quick-refresh").addEventListener("click", () => void fillQuickDevices());
  byId("p-quick-settings").addEventListener("click", () => {
    toggleQuickDevices(false);
    openSettings();
  });
  byId("p-quick-ns").addEventListener("click", () => void toggleMicSetting("p-quick-ns", "noiseSuppression"));
  byId("p-quick-aec").addEventListener("click", () => void toggleMicSetting("p-quick-aec", "echoCancellation"));
  for (const btn of document.querySelectorAll<HTMLButtonElement>("#reaction-picker [data-reaction]")) {
    btn.addEventListener("click", () => {
      const kind = Number(btn.dataset.reaction);
      if (kind >= 1 && kind <= 4) {
        showReactionBurst(kind);
        media.sendReaction(kind as 1 | 2 | 3 | 4);
      }
      closeReactionPicker();
    });
  }
  byId("chat-form").addEventListener("submit", (event) => {
    // A form submit is what the Enter key in the composer does: one path.
    event.preventDefault();
    submitChat();
  });
  byId("b-close-people").addEventListener("click", () => openDrawer(false));
  byId("b-lock").addEventListener("click", () => void toggleLock());
  byId("b-remove-cancel").addEventListener("click", () => closeDialog(byId<HTMLDialogElement>("dlg-remove")));
  byId("b-remove-confirm").addEventListener("click", () => {
    const target = removeTarget;
    removeTarget = null;
    closeDialog(byId<HTMLDialogElement>("dlg-remove"));
    if (target) void moderate("remove", target.participant_id);
  });
  byId("b-screen").addEventListener("click", () => void toggleSharing());
  byId("b-copy").addEventListener("click", () => void copyLink());
  byId("b-share").addEventListener("click", () => openInvite());
  byId("b-copy-invite").addEventListener("click", () => void copyLink());
  byId("b-invite-close").addEventListener("click", () => closeDialog(byId<HTMLDialogElement>("dlg-invite")));
  byId("b-more").addEventListener("click", () => {
    buildMoreMenu();
    openDialog(byId<HTMLDialogElement>("dlg-more"));
  });
  byId("b-more-close").addEventListener("click", () => closeDialog(byId<HTMLDialogElement>("dlg-more")));
  byId("b-fit").addEventListener("click", () => setScreenZoom("fit"));
  byId("b-fullscreen").addEventListener("click", () => void toggleScreenFullscreen());
  // The fullscreen HUD: it lives inside #tiles, so it is the one chrome the
  // browser keeps while #tiles is fullscreened. Its buttons mirror the stage
  // tools, plus 1:1 and the pen, which the stage head does not carry.
  // `#b-pen` is painted by the pen module; the HUD copy follows its state.
  const penBtn = byId("b-pen");
  byId("b-fs-exit").addEventListener("click", () => void document.exitFullscreen().catch(() => undefined));
  byId("b-fs-fit").addEventListener("click", () => setScreenZoom("fit"));
  byId("b-fs-native").addEventListener("click", () => setScreenZoom("native"));
  byId("b-fs-pen").addEventListener("click", () => {
    // The ink layer is mounted inside #tiles while fullscreen (pen.ts), so the
    // HUD's Pen arms it in place without leaving fullscreen.
    togglePen();
  });
  new MutationObserver(() => {
    byId("b-fs-pen").setAttribute("aria-pressed", penBtn.getAttribute("aria-pressed") ?? "false");
  }).observe(penBtn, { attributes: true, attributeFilter: ["aria-pressed"] });
  document.addEventListener("fullscreenchange", () => onFullscreenChange());
  document.addEventListener("mousemove", () => pokeHud());
  document.addEventListener("pointerdown", () => pokeHud());
  // A release ends only the bar's drag hold: a pointer still resting on the
  // bar keeps its hover hold (clicking a tool must not start the idle timer).
  document.addEventListener("pointerup", (event) => {
    if (!hudDrag) return;
    hudDrag = false;
    // Re-sync the hover hold with the real hit target: a captured drag can end
    // on or off the bar without firing pointerenter/pointerleave, and a mouse
    // release over the bar must keep it awake while the pointer rests there.
    if (event.pointerType !== "touch") {
      hudHover = barHitsPoint(event.clientX, event.clientY);
    }
    if (!hudHover) endHudHold();
  });
  document.addEventListener("pointercancel", () => {
    if (!hudDrag) return;
    hudDrag = false;
    if (hudHover && !(annBar?.matches(":hover") ?? false)) hudHover = false;
    endHudHold();
  });
  window.addEventListener("blur", () => {
    if (!hudHover && !hudDrag) return;
    hudHover = false;
    hudDrag = false;
    endHudHold();
  });
  // The room error is a floating toast: hover pauses its auto-dismiss, the X
  // closes it, and the timer is the only thing that ever hides it.
  const errorToast = byId("room-error");
  errorToast.addEventListener("mouseenter", () => {
    if (roomErrorTimer !== null) window.clearTimeout(roomErrorTimer);
    roomErrorTimer = null;
  });
  errorToast.addEventListener("mouseleave", () => {
    if (!errorToast.hidden) scheduleRoomErrorDismiss();
  });
  byId("b-room-error-close").addEventListener("click", () => setRoomError(null));

  const wbMediaEvents: media.MediaEvents & {
    onCanvas: (label: string, data: ArrayBuffer) => void;
    onCanvasMessage: (label: string, data: ArrayBuffer) => void;
  } = {
    onLocal: () => undefined,
    onRemoteVideo: (trackId, stream, index, kind) => {
      // The SFU's screen shape is a Camera+Screen pair for *every* wanted
      // participant, so a camera-only peer still delivers a muted, frameless
      // Screen track. Rendering that adds an empty `.tile.screen`, and the stage
      // stacks every screen tile in one grid cell (screens.css `data-layout=
      // "stage"`), so the newest empty tile paints over the presenter's real
      // share: the screen goes black on join and only returns when that peer
      // leaves. Only the presenter's screen is a tile; the rest are shape
      // placeholders with nothing to show.
      if (kind === "screen" && remotes[index]?.participant_id !== presenterId) return;
      // The screen tile is keyed on the server's presenter slot, not on the
      // track id (`remotes[index]` is a transient view that a rebuild can shift
      // under a buffered delivery). `presenterId` is stable for the whole share,
      // so a peer joining re-creates the tile under the same key. The fullscreen
      // element is the `#tiles` container (see `toggleScreenFullscreen`), which
      // no rebuild replaces, so a rebuild cannot detach it and drop the viewer.
      const key = kind === "screen" ? `remote-screen-${presenterId}` : `remote-${trackId}`;
      const member = remotes[index];
      const label =
        kind === "screen"
          ? t("room.screenOf", { name: member?.name ?? "remote" })
          : (member?.name ?? "remote");
      const wrap = addTile(byId("tiles"), { key, label, stream, muted: false });
      // The participant id on the wrapper: reactions anchor by id (a track id
      // is re-keyed by every rebuild, an id is stable for the seat).
      wrap.dataset.participant = member?.participant_id ?? "";
      wrap.classList.toggle("screen", kind === "screen");
      tileIndex.set(key, { index, kind });
      paintFlags();
      paintStage();
    },
    onRemoteAudio: (track) => {
      attachRemoteAudio(byId("tiles"), track, (error) =>
        flashMessage(t("room.playbackBlocked", { error }), "warn"),
      );
    },
    onResubscribe: () => {
      const keep = document.fullscreenElement instanceof HTMLElement ? document.fullscreenElement : null;
      clearRemoteTiles(byId("tiles"), keep);
      tileIndex = new Map();
    },
    onAudioBlocked: (error) => flashMessage(t("room.playbackBlocked", { error }), "warn"),
    onScreenEnded: () => void endLocalShare(true),
    onReaction: (event) => onReaction(event),
    // Whiteboard (Wave4-T2): validated canvas payloads off the data channels.
    // media.ts dispatches these beside onReaction; both spellings are offered
    // so the room lands whichever name the media layer settled on, and the
    // cast keeps the reaction contract above byte-identical.
    onCanvas: (label: string, data: ArrayBuffer) => onCanvasMessage(label, data),
    onCanvasMessage: (label: string, data: ArrayBuffer) => onCanvasMessage(label, data),
    // File transfer (Phase 4C): validated file payloads off the data
    // channels, and the channel-open edge that arms the offer resync.
    onFiles: (label: string, data: ArrayBuffer) => onFilesMessage(label, data),
    onChannelOpen: (label: string) => onFilesChannelOpen(label),
    // Breakout rooms: raw `or-rel` payloads; the breakout codec validates
    // them and a malformed frame is dropped inside it.
    onBreakout: (label: string, data: ArrayBuffer) => onBreakoutMessage(label, data),
  };
  media.setMediaEvents(wbMediaEvents);

  // Dynamic control labels follow the language.
  document.addEventListener("or:lang", () => {
    paintMicCam();
    paintShareControls();
    // `paintStage` also repaints the layout and the stage tools.
    paintStage();
    paintFlags();
    renderRoster();
    paintHand();
    paintReactionPicker();
    renderChatBadge();
    renderChat();
    renderFileCards();
    renderSharePanel();
    paintWbChrome();
    if (byId<HTMLDialogElement>("dlg-breakout").open) {
      renderBreakoutTitles();
      renderBreakoutAssignments();
    }
    renderBreakout();
    // The annotation bar is built in JS (the screen tile is dynamic), so a
    // language switch rebuilds it rather than repainting static slots.
    rebuildAnnBar();
  });
  paintMicCam();
  paintShareControls();
  paintLayout();
  paintHand();
  paintReactionPicker();
  renderChatBadge();
  setPanelTab("people");
  renderChat();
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
  roomEpoch += 1;
  room = id;
  roster = [];
  remotes = [];
  tileIndex = new Map();
  setRoomError(null);
  clearBanner();
  setText("room-id", id);
  setConn("connecting");
  setPanelOpen(false);
  // A fresh room starts with an empty, unread-free chat and the participants
  // tab: joining again must never show the previous room's conversation.
  chatLines = [];
  chatUnread = 0;
  panelTab = "people";
  paintPanelButtons();
  handRaised = false;
  localSpeaking = false;
  byId<HTMLInputElement>("chat-input").value = "";
  renderChat();
  renderChatBadge();
  paintHand();
  setPanelTab("people");
  byId("lock-badge").hidden = true;
  layout = "gallery";
  locked = false;
  muteMode = "allow";
  hostMuted = false;
  presenterId = null;
  sharePolicy = "all";
  sharing = false;
  startingShare = false;
  stoppingShare = false;
  screenZoom = "fit";
  removeTarget = null;
  closeReactionPicker();
  toggleQuickDevices(false);
  clearReactionSurfaces();
  resetWhiteboard();
  resetAnnotation();
  resetPen();
  resetFiles();
  enterBreakoutRoom(id);
  clearTiles();
  byId("stage-empty").hidden = true;
  byId("stage-head").hidden = true;
  byId("panel-share").hidden = true;
  byId("panel-share").replaceChildren();
  showView("view-room");

  signal.connect(id, held.token, {
    onOpen: () => {
      // A socket from the room this tab just left: its handlers must never
      // paint into the new room (a breakout move closes it mid-flight).
      if (room !== id) return;
      setConn("connected");
      // The socket opening *is* the seat: the server redeems the join
      // credential in `ws_handler` before it completes the upgrade, so an offer
      // sent after the `joined` frame can never outrun the seat. Publishing
      // here (before `joined` is processed) also let a slow RTCPeerConnection
      // block the main thread ahead of the `joined` frame, freezing the clock's
      // skew sample; it now starts from the `joined` handler below.
      setConn("connected");
    },
    onClose: () => {
      if (!room || room !== id || bTransitioning) return;
      wbAbortOutbound(true);
      setConn("closed");
      setBanner(t("room.socketClosed"), "danger");
    },
    onError: (message) => {
      if (room !== id) return;
      setRoomError(message);
    },
    onRefused: () => {
      if (room !== id) return;
      // The server never opened the socket, so this credential is not a seat
      // here: the room outlived its state (a restart), the tab came back with
      // something stale, or the person was removed. Drop it and send them
      // through the door again — minting is the only way back in.
      room = "";
      wbAbortOutbound(true);
      clearCredential();
      showView("view-welcome", { reset: true });
      setError("welcome-error", t("err.joinAgain"));
    },
    onMessage: (msg) => {
      if (room !== id) return;
      void onServer(msg);
    },
  });

  const stream = media.getLocalStream();
  if (stream) {
    // Derive each control from the track that actually exists: a partial
    // capture (mic without camera, or camera without mic) must show the missing
    // side as off rather than defaulting it to on.
    const mic = media.micTrack();
    const cam = media.camTrack();
    micOn = !!mic && mic.enabled;
    camOn = !!cam && cam.enabled;
    const localTile = addTile(byId("tiles"), {
      key: "local",
      label: getMe()?.display_name ?? "",
      stream,
      muted: true,
    });
    localTile.dataset.participant = getMe()?.participant_id ?? "";
  } else {
    // The receiver case: capture failed before joining. Say why, keep the room.
    // This is informational, not a failure of the room, so it is a warn toast
    // (auto-dismissing, dismissible) rather than the permanent red alert it
    // used to be. It stays in #room-error because the E2E contract reads it
    // there; #room-banner carries the other non-fatal warnings.
    micOn = false;
    camOn = false;
    setRoomError(t("room.captureFailed", { error: media.getCaptureError() ?? "" }), "warn");
  }
  paintMicCam();
  paintFlags();
  paintLayout();
  // Breakout bootstrap is host-only and waits for the first roster frame on
  // the attached socket: a guest must never probe `/breakout` (403 + noise).
  resetBreakoutBootstrap();
}

async function onServer(msg: signal.ServerMsg): Promise<void> {
  switch (msg.type) {
    case "joined":
      roster = msg.roster;
      muteMode = msg.mute_mode;
      hostMuted = msg.you.host_muted;
      handRaised = msg.you.hand_raised === true;
      presenterId = msg.presenter_id ?? null;
      sharePolicy = msg.share_policy ?? "all";
      startClock(msg.started_at, msg.server_now, msg.ends_at);
      // Publish after the `joined` frame is applied: the seat is attached (the
      // server completes the upgrade only for a valid credential) and a slow
      // `RTCPeerConnection` setup can no longer delay the clock's skew sample.
      if (room) {
        void media.publish(room).catch((error) => setRoomError((error as Error).message));
        media.startSpeakingLoop(onLocalSpeaking);
      }
      // A seat that comes back host-muted (a crash restart, a second tab)
      // must not announce an open mic on the way in: under allow mode that
      // would undo the host's action the moment the socket opened.
      if (hostMuted) {
        const track = media.micTrack();
        if (track) track.enabled = false;
        micOn = false;
      }
      renderRoster();
      paintHand();
      await syncSubscriber();
      sendLocalState();
      paintMicCam();
      paintFlags();
      paintShareControls();
      paintStage();
      renderSharePanel();
      maybeRefreshBreakout();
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
      // A presenter who leaves drops the slot server-side; the stage must not
      // wait for a frame that may race the roster update.
      if (presenterId === msg.participant_id) presenterId = null;
      renderRoster();
      await syncSubscriber();
      paintStage();
      paintShareControls();
      renderSharePanel();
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
      // `leaveRoom` clears the join credential after housekeeping so a rejoin
      // mints a fresh seat instead of replaying a dead one.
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
      maybeRefreshBreakout();
      break;
    case "room_locked":
      locked = msg.locked;
      paintLock();
      announce(t(msg.locked ? "room.lockedAnnounce" : "room.unlockedAnnounce"));
      break;
    case "presenter_changed": {
      const me = getMe()?.participant_id;
      const wasSharing = sharing;
      presenterId = msg.presenter_id;
      // The room ended a share this seat was still holding (a host stop, a
      // removal). The slot is already gone server-side, so release the display
      // without POSTing a second stop; `stoppingShare` keeps the track's own
      // `ended` echo from doing it either.
      if (wasSharing && msg.presenter_id !== me) {
        sharing = false;
        stoppingShare = true;
        try {
          media.releaseScreen();
          document.getElementById("tile-local-screen")?.remove();
        } finally {
          stoppingShare = false;
        }
        if (room) {
          void media
            .stopScreenPublish(room)
            .then(() => sendLocalState())
            .catch(() => undefined);
        }
        flashMessage(t("room.shareStoppedByHost"), "warn");
      }
      // A remote presenter changes the subscriber's shape: camera+screen pairs
      // per participant, or back to camera-only when the stage empties.
      await syncSubscriber();
      paintShareControls();
      paintStage();
      // The presenter badge lives on the roster row, so the list follows the
      // server's slot.
      renderRoster();
      renderSharePanel();
      break;
    }
    case "share_policy_changed":
      sharePolicy = msg.policy;
      paintShareControls();
      renderSharePanel();
      announce(t(sharePolicy === "all" ? "room.sharePolicyAll" : "room.sharePolicyHostOnly"));
      break;
    case "hand_raised": {
      const entry = roster.find((p) => p.participant_id === msg.participant_id);
      if (entry) entry.hand_raised = msg.raised;
      // The frame for this seat is the server's verdict on the click that sent
      // it; painting from it keeps the toggle honest if the two disagree.
      if (msg.participant_id === getMe()?.participant_id) {
        handRaised = msg.raised;
        paintHand();
      }
      renderRoster();
      break;
    }
    case "speaking": {
      const entry = roster.find((p) => p.participant_id === msg.participant_id);
      if (entry) entry.speaking = msg.speaking;
      // The dot is on the roster row and the ring is on the tile; both read
      // this entry, so the list is rebuilt (its own tail repaints the tiles).
      renderRoster();
      break;
    }
    case "chat":
      appendChat(msg.line);
      break;
    case "chat_history":
      chatLines = (msg.lines ?? []).slice(-CHAT_MAX_LINES);
      renderChat();
      break;
    case "breakout_snapshot":
      applyBreakoutSnapshot(msg.snapshot);
      break;
    case "breakout_move":
      onBreakoutDirective(msg.directive);
      break;
    case "breakout_tree":
      applyBreakoutTree(msg.tree);
      break;
    case "breakout_announcement":
      showBreakoutToast(msg.text, msg.session_id, msg.seq);
      break;
    case "breakout_help":
      pushBreakoutHelp({
        sessionId: msg.session_id,
        roomIndex: msg.room_index,
        requesterId: msg.requester_id,
        requesterName: msg.requester_name,
        receivedAtMs: Date.now(),
      });
      break;
    case "error":
      setRoomError(`${msg.code}: ${msg.message}`);
      break;
    case "pong":
      break;
  }
}

async function syncSubscriber(): Promise<void> {
  const target = room;
  if (!target) return;
  const epoch = roomEpoch;
  const me = getMe()?.participant_id;
  const next = roster
    .filter((p) => p.participant_id !== me)
    .map((p) => ({ participant_id: p.participant_id, name: p.name }));
  remotes = next;
  // Another participant's share is the only thing that changes this offer's
  // shape: the SFU's screen shape is a Camera-then-Screen pair for *every*
  // wanted participant, so it is requested for the whole list or not at all.
  // This seat's own share is a local tile and leaves the shape alone.
  const remoteScreen = presenterId !== null && presenterId !== me;
  try {
    await media.syncSubscriber(target, next, remoteScreen);
  } catch (error) {
    // A move/leave tore down this room's subscription: its refusal (often a
    // missing credential for the old room) is not an error in the new room.
    if (!roomStillCurrent(target, epoch)) return;
    // The rebuild is atomic: a refused offer leaves the previous subscription
    // (and its tiles) live. Report it and retry once so a transient failure
    // does not strand the room until the next roster change.
    setRoomError((error as Error).message);
    try {
      await media.syncSubscriber(target, next, remoteScreen);
    } catch (retry) {
      if (roomStillCurrent(target, epoch)) setRoomError((retry as Error).message);
      return;
    }
  }
  if (!roomStillCurrent(target, epoch)) return;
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
  // The pill around each control carries the redesign's off state (chrome with
  // a dashed red hairline); the button itself keeps its own aria-pressed.
  byId("b-mic").closest(".split-ctl")?.classList.toggle("off", !micOn || forcedDown);
  byId("b-cam").closest(".split-ctl")?.classList.toggle("off", !camOn);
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

/* -- quick device popover --------------------------------------------------- */

/// The popover is up. It shares the room's one-overlay rule with the picker.
let quickDevicesOpen = false;

/** The device rows' value for "no constraint": the same "" the selects use. */
const DEFAULT_DEVICE = "";

/**
 * Show or hide the quick device popover. Opening it closes the reaction pill,
 * the side panel and the overflow, fills the lists from `enumerateDevices`, and
 * paints the two switches from the live track's actual settings.
 */
function toggleQuickDevices(open?: boolean): void {
  quickDevicesOpen = open ?? !quickDevicesOpen;
  if (quickDevicesOpen) {
    closeReactionPicker();
    openDrawer(false);
    closeDialog(byId<HTMLDialogElement>("dlg-more"));
    void fillQuickDevices();
    paintQuickSwitches();
  }
  byId("p-quick").hidden = !quickDevicesOpen;
  for (const id of ["b-mic-devices", "b-cam-devices"]) {
    byId(id).setAttribute("aria-expanded", String(quickDevicesOpen));
  }
}

/** One row per device, the current preference checked; the default is "" . */
async function fillQuickDevices(): Promise<void> {
  const lists: Array<[string, "audioinput" | "videoinput"]> = [
    ["p-quick-mics", "audioinput"],
    ["p-quick-cams", "videoinput"],
  ];
  for (const [boxId, kind] of lists) {
    const devices = await listDevices(kind);
    const preferred = getPreferred(kind) ?? DEFAULT_DEVICE;
    // The checked row is the device the live track is actually on; without a
    // track (before capture) the remembered preference stands in for it.
    const track = kind === "audioinput" ? media.micTrack() : media.camTrack();
    const active = track?.getSettings().deviceId ?? preferred;
    const row = (value: string, label: string): HTMLElement => {
      const on = active === value;
      const el = h("button", { type: "button", class: "dev-item", title: label });
      el.classList.toggle("on", on);
      el.append(icon(on ? "check" : kind === "audioinput" ? "mic" : "camera"), h("span", { class: "dev-name", text: label }));
      el.addEventListener("click", () => void chooseDevice(kind, value));
      return el;
    };
    const rows = [row(DEFAULT_DEVICE, t("common.defaultDevice"))];
    devices.forEach((device, index) => {
      rows.push(row(device.deviceId, device.label || `${device.kind} ${index + 1}`));
    });
    byId(boxId).replaceChildren(...rows);
  }
}

/**
 * Remember the choice and, where the browser allows it, move the live track to
 * it now (`applyConstraints`); a refused constraint keeps the old device and
 * says so. The preference alone still applies to the next capture.
 */
async function chooseDevice(kind: "audioinput" | "videoinput", deviceId: string): Promise<void> {
  setPreferred(kind, deviceId);
  const track = kind === "audioinput" ? media.micTrack() : media.camTrack();
  if (track && deviceId !== DEFAULT_DEVICE) {
    try {
      await track.applyConstraints({ deviceId: { exact: deviceId } });
    } catch (error) {
      flashMessage(t("devices.applyFailed", { error: (error as Error).message }), "warn");
    }
  }
  await fillQuickDevices();
}

/** The switches mirror the live audio track, not a stored wish. */
function paintQuickSwitches(): void {
  const settings = media.micTrack()?.getSettings();
  const pairs: Array<[string, boolean | undefined]> = [
    ["p-quick-ns", settings?.noiseSuppression],
    ["p-quick-aec", settings?.echoCancellation],
  ];
  for (const [id, value] of pairs) {
    const el = byId<HTMLButtonElement>(id);
    // Unknown (no track yet) reads as off and disabled; a live track reports
    // the browser's real setting.
    const on = value === true;
    el.classList.toggle("on", on);
    el.setAttribute("aria-checked", String(on));
    el.disabled = settings === undefined;
  }
}

/** Flip one audio-processor constraint on the live microphone track. */
async function toggleMicSetting(
  id: "p-quick-ns" | "p-quick-aec",
  constraint: "noiseSuppression" | "echoCancellation",
): Promise<void> {
  const el = byId<HTMLButtonElement>(id);
  const track = media.micTrack();
  if (!track) return;
  const next = !el.classList.contains("on");
  try {
    await track.applyConstraints({ [constraint]: next });
    el.classList.toggle("on", next);
    el.setAttribute("aria-checked", String(next));
  } catch (error) {
    flashMessage(t("devices.applyFailed", { error: (error as Error).message }), "warn");
  }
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
  // The local screen preview is this seat's own capture, not a remote slot, so
  // it is not in `tileIndex` and its label needs repainting here too.
  const localScreen = document.getElementById("tile-local-screen");
  if (localScreen) setTileLabel(localScreen, t("room.screen"));
  for (const [key, slot] of tileIndex) {
    const wrap = document.getElementById(`tile-${key}`);
    // The tile's position indexes the subscriber's remote list; the flags live
    // on the roster entry for that same member.
    const member = roster.find((p) => p.participant_id === remotes[slot.index]?.participant_id);
    if (!wrap || !member) continue;
    const name = member.name || member.participant_id;
    if (slot.kind === "screen") {
      // A screen has no mic and no camera: only its label is meaningful.
      setTileLabel(wrap, t("room.screenOf", { name }));
      continue;
    }
    setTileLabel(wrap, name);
    setTileFlags(wrap, { micMuted: member.mic_muted, camOff: member.camera_off });
  }
  // A tile can arrive after the roster that names it (a re-subscribe), so the
  // presence decorations are repainted with the flags.
  paintSpeaking();
  paintHandBadges();
}

function paintLayout(): void {
  const tiles = byId("tiles");
  // A live share outranks the gallery/speaker choice: the stage belongs to the
  // screen, and the cameras move to the strip beneath it.
  tiles.dataset["layout"] = presenterId !== null ? "stage" : layout;

  const all = [...tiles.querySelectorAll<HTMLElement>(".tile")];
  for (const tile of all) tile.classList.remove("primary");
  if (layout === "speaker" && presenterId === null) {
    const primary =
      all.find((tile) => tile.id.startsWith("tile-remote") && !tile.classList.contains("screen")) ??
      all.find((tile) => tile.id === "tile-local");
    primary?.classList.add("primary");
  }
}

/* -- screen share ---------------------------------------------------------- */

/**
 * The stage: whose screen is on it, and the tools for reading one.
 *
 * `presenterId` is the server's single slot, so this is also where the
 * gallery/speaker choice steps aside — `paintLayout` reads the same field and
 * paints `data-layout="stage"` while it is set.
 */
function paintStage(): void {
  const head = byId("stage-head");
  const me = getMe()?.participant_id;
  head.hidden = presenterId === null;
  if (presenterId !== null) {
    const mine = presenterId === me;
    const name = roster.find((p) => p.participant_id === presenterId)?.name ?? t("room.screen");
    setText("stage-head-text", mine ? t("room.sharingYou") : t("room.sharingName", { name }));
  }
  paintStageTools();
  paintLayout();
  // A kept tile (see `onResubscribe`) outlives the rebuild that removes it from
  // the subscriber, so every remote screen tile that is not the current
  // presenter's must go: the room stopped sharing, or the slot moved to someone
  // else. Leaving it would paint the previous screen over the new stage.
  // Fullscreen is taken on `#tiles` (see `toggleScreenFullscreen`), a node no
  // rebuild replaces, so a screen tile coming or going cannot exit it. It is
  // given back only when the share really ends: the presenter slot is empty.
  if (presenterId === null && document.fullscreenElement !== null) {
    void document.exitFullscreen().catch(() => undefined);
  }
  const stageId = presenterId === null ? null : `tile-remote-screen-${presenterId}`;
  for (const stale of byId("tiles").querySelectorAll<HTMLElement>('.tile.screen[id^="tile-remote-screen"]')) {
    if (stale.id === stageId) continue;
    // Never detach the element the browser is fullscreening: detaching it is
    // what exits fullscreen. With the room fullscreened that is `#tiles`, not a
    // tile, but the guard keeps any fullscreen target safe.
    if (stale === document.fullscreenElement) continue;
    stale.remove();
  }
  syncAnnLayer();
}

/**
 * Why the share control is unavailable, or `null` when it can be pressed.
 *
 * The camera and the display are separate permissions: a seat whose
 * `getUserMedia` was denied is still allowed to share its screen, so the local
 * capture state is deliberately not a term here. The only honest disables are
 * a browser with no screen-capture API, another seat holding the single
 * presenter slot, and a guest in a host-only room.
 */
function shareBlockReason(): string | null {
  // An insecure context (or an old engine) has no `mediaDevices` at all; a
  // control that cannot capture should say so, not fail on click.
  if (typeof navigator.mediaDevices?.getDisplayMedia !== "function") return t("room.shareUnsupported");
  const me = roster.find((p) => p.participant_id === getMe()?.participant_id);
  // Not in the roster yet (before `joined`, or after a removal): that is "not
  // seated", not "not the host", so show the neutral start label rather than
  // the host-only message, which the roster's arrival then replaces.
  if (!me) return t("room.shareScreenStart");
  // One presenter at a time, and the stage is not preempted: a second claim is
  // refused with 409, so the control must not invite one.
  if (presenterId !== null && presenterId !== me.participant_id) return t("room.shareBusySomeone");
  if (me.role === "guest" && sharePolicy !== "all") return t("room.shareNotPermitted");
  return null;
}

function paintShareControls(): void {
  const btn = byId<HTMLButtonElement>("b-screen");
  const view = shareFace({ sharing, starting: startingShare, stopping: stoppingShare });
  btn.setAttribute("aria-pressed", String(view.pressed));
  // A live share is not a "muted" state: it gets its own accent tint rather
  // than the red the mic uses for off.
  btn.classList.toggle("sharing", sharing);
  // A live share is always the seat's own to stop; otherwise the block reason
  // (if any) is both the gate and the tooltip, so a disabled control explains
  // itself on hover instead of failing silently on click.
  const blocked = view.face === "idle" ? shareBlockReason() : null;
  btn.disabled = blocked !== null || view.disabled;
  const label = blocked ?? t(view.labelKey);
  btn.setAttribute("aria-label", label);
  btn.title = label;
  const slot = btn.querySelector<HTMLElement>("[data-icon]");
  // The screen glyph stays put in both states: the accent tint and the
  // aria-pressed flag carry "sharing", so the button never reads as "screen
  // off" while it is the one thing the room is presenting.
  if (slot) setIcon(slot, "share");
}

/** Drop a capture acquired for a share request that no longer belongs to the
 *  live room: release it only while it is still the module's screen stream, so
 *  a newer room's capture is never stopped. */
function dropStaleCapture(stream: MediaStream): void {
  if (media.getScreenStream() === stream) media.releaseScreen();
  else for (const track of stream.getTracks()) track.stop();
}

/** Whether an async flow started for `target` still belongs to the live room
 *  context (same room id, no leave/transition/enter since it started). */
function roomStillCurrent(target: string, epoch: number): boolean {
  return room === target && roomEpoch === epoch;
}

/**
 * Start or stop this seat's share.
 *
 * Order matters: the display picker is opened *before* the server's single
 * presenter slot is claimed. The picker is not instantaneous — it can sit open
 * until the person answers, or never — and a claim taken first would leave the
 * room presenting a share with no publisher behind it. A refused claim releases
 * the capture again, and a capture that yields no track never claims at all, so
 * neither is left held by a share with nothing to send.
 */
async function toggleSharing(): Promise<void> {
  if (!room) return;
  if (sharing) {
    await endLocalShare(false);
    return;
  }
  const target = room;
  const epoch = roomEpoch;
  // Whether `publishScreen` is mid-flight: a failure there leaves the publisher
  // half-rebuilt, which the catch must repair, unlike an earlier failure.
  let screenPublishing = false;
  let stream: MediaStream | null = null;
  startingShare = true;
  paintShareControls();
  try {
    stream = await media.acquireScreen();
    if (!roomStillCurrent(target, epoch)) {
      if (stream) dropStaleCapture(stream);
      return;
    }
    if (!stream) {
      flashMessage(t("room.screenCaptureCancelled"), "info");
      return;
    }
    const claim = await startShare(target);
    if (!roomStillCurrent(target, epoch)) {
      dropStaleCapture(stream);
      return;
    }
    if (!claim.ok) {
      // Nothing is publishing, so the capture is the only thing to undo.
      media.releaseScreen();
      if (claim.status === 409) flashMessage(t("room.shareBusySomeone"), "warn");
      else if (claim.status === 403) flashMessage(t("room.shareNotPermitted"), "warn");
      else flashMessage(t("room.shareFailed", { status: claim.status }), "danger");
      return;
    }
    const me = getMe()?.participant_id ?? "";
    screenPublishing = true;
    const published = await media.publishScreen(target);
    screenPublishing = false;
    if (!roomStillCurrent(target, epoch)) {
      // The room was left/transitioned while the publisher build was in
      // flight: its teardown already dropped the capture and the slot, so
      // never touch the new room's publisher, sharing flags or local stage.
      dropStaleCapture(stream);
      return;
    }
    if (!published) {
      // The capture started but the screen track never went out: end the share
      // through the same path as a stop, so the display is released and the
      // room is told exactly once.
      await endLocalShare(false);
      flashMessage(t("room.screenFailed"), "danger");
      return;
    }
    sharing = true;
    presenterId = claim.presenterId || me || null;
    showLocalScreen(stream);
    // The rebuild is a fresh publisher leg on the SFU: re-send the media state
    // so the gate is synced to this seat's live tracks instead of the last
    // pre-rebuild state.
    sendLocalState();
    announce(t("room.sharingYou"));
  } catch (error) {
    if (!roomStillCurrent(target, epoch)) {
      if (stream) dropStaleCapture(stream);
      return;
    }
    setRoomError((error as Error).message);
    if (screenPublishing) {
      // `publishScreen` closes the camera-only publisher before offering the
      // screen, so a failure between the two leaves nothing publishing.
      // `endLocalShare` releases the display, rebuilds the camera publisher and
      // tells the room, which is exactly the recovery this needs.
      await endLocalShare(false);
    } else {
      // The capture is now held before any request, so a failure this early
      // must drop it and hand back a slot this seat may have just claimed. Only
      // this seat's own id is named: the room-global `presenterId` can point at
      // another participant, and stopping *their* share is not this recovery's
      // to do. A stale target is refused as "no such participant", so naming
      // this seat is a no-op when the claim never landed.
      media.releaseScreen();
      const me = getMe()?.participant_id ?? "";
      await stopShare(target, me).catch(() => undefined);
    }
  } finally {
    if (roomStillCurrent(target, epoch)) {
      startingShare = false;
      paintShareControls();
      paintStage();
      renderSharePanel();
    }
  }
}

/** This seat's own screen, rendered locally: it never comes back from the SFU. */
function showLocalScreen(stream: MediaStream): void {
  const wrap = addTile(byId("tiles"), { key: "local-screen", label: t("room.screen"), stream, muted: true });
  wrap.classList.add("screen");
}

/**
 * End this seat's share. `fromBrowser` is the display track's own `ended` (the
 * native "Stop sharing" bar, or the captured surface disappearing), which means
 * the picture is already gone and only the room needs telling.
 *
 * This never rejects: a network-level `stopShare` failure is reported here, so
 * the four call sites (button, `ended` echo, capture failure, publish failure)
 * do not each need a `catch`.
 */
async function endLocalShare(fromBrowser: boolean): Promise<void> {
  if (!room || stoppingShare) return;
  stoppingShare = true;
  // The face flips to its stop-in-flight branch before the first await.
  paintShareControls();
  const target = room;
  const me = getMe()?.participant_id ?? "";
  const presenter = presenterId ?? me;
  try {
    // Stopping the track fires `ended`, which would otherwise call this again;
    // the guard above turns that echo into a no-op instead of a second POST.
    media.releaseScreen();
    document.getElementById("tile-local-screen")?.remove();
    sharing = false;
    if (presenterId === me) presenterId = null;
    // Rebuild the publisher camera-only: the SFU must stop holding a screen
    // m-line that no longer has a track behind it. The rebuild is a fresh
    // publisher leg, so re-send the media state once it lands.
    void media
      .stopScreenPublish(target)
      .then(() => sendLocalState())
      .catch(() => undefined);
    try {
      const stopped = await stopShare(target, presenter || me);
      if (!stopped.ok && stopped.status !== 404 && stopped.status !== 409) {
        setRoomError(t("room.stopShareFailed", { status: stopped.status }));
      }
    } catch (error) {
      // The share is already gone locally; this is only the room's copy. Report
      // it rather than rejecting into whichever caller (or `void`) is above.
      setRoomError(t("room.stopShareFailedNetwork", { error: (error as Error).message }));
    }
  } finally {
    stoppingShare = false;
    paintShareControls();
    paintStage();
    renderSharePanel();
  }
  if (fromBrowser) flashMessage(t("room.shareEnded"), "info");
}

/**
 * The people panel's share block: the room's policy for hosts and co-hosts,
 * plus the moderator's stop for someone else's live share. Guests see nothing
 * here — the policy is not theirs to read as a control.
 */
function renderSharePanel(): void {
  const box = byId("panel-share");
  box.replaceChildren();
  // The share block belongs to the participants tab: switching to Chat hides
  // it without changing the moderator rule below.
  if (!mayModerateRoom() || panelTab !== "people") {
    box.hidden = true;
    return;
  }
  box.hidden = false;
  const row = h("div", { class: "share-row" });
  row.append(h("span", { text: t("room.sharePolicy") }));
  row.append(
    button({
      labelKey: sharePolicy === "all" ? "room.sharePolicyAll" : "room.sharePolicyHostOnly",
      showText: true,
      variant: "secondary",
      pressed: sharePolicy === "host_only",
      onClick: () => void toggleSharePolicy(),
    }),
  );
  box.append(row);

  const me = getMe()?.participant_id;
  const presenter = presenterId ? roster.find((p) => p.participant_id === presenterId) : undefined;
  if (presenter && presenter.participant_id !== me) {
    const name = presenter.name || presenter.participant_id;
    const stop = h("button", {
      type: "button",
      class: "btn btn-secondary",
      text: t("room.stopPresenter", { name }),
    });
    stop.addEventListener("click", () => void moderateStopShare(presenter.participant_id));
    box.append(stop);
  }
}

async function toggleSharePolicy(): Promise<void> {
  if (!room) return;
  const next = sharePolicy === "all" ? "host_only" : "all";
  const r = await setSharePolicy(room, next);
  if (!r.ok) {
    flashMessage(t("room.actionRefused", { status: r.status }), "danger");
    return;
  }
  // The fan-out is the truth; painting from the request keeps the toggle from
  // lagging behind the click that made it.
  sharePolicy = next;
  paintShareControls();
  renderSharePanel();
}

async function moderateStopShare(participantId: string): Promise<void> {
  if (!room) return;
  try {
    const r = await stopShare(room, participantId);
    if (!r.ok) flashMessage(t("room.stopShareFailed", { status: r.status }), "danger");
  } catch (error) {
    flashMessage(t("room.stopShareFailedNetwork", { error: (error as Error).message }), "danger");
  }
}

/** Fit / 1:1 / fullscreen: only meaningful while a screen tile exists. */
function paintStageTools(): void {
  const screen = byId("tiles").querySelector<HTMLElement>(".tile.screen");
  const fit = byId<HTMLButtonElement>("b-fit");
  fit.setAttribute("aria-pressed", String(screenZoom === "fit"));
  fit.disabled = !screen;
  screen?.classList.toggle("native", screenZoom === "native");
  screen?.classList.toggle("fit", screenZoom === "fit");

  const full = byId<HTMLButtonElement>("b-fullscreen");
  const fullscreen = document.fullscreenElement !== null;
  full.setAttribute("aria-pressed", String(fullscreen));
  // Icon-only: the label goes to the attributes, never the button's text, which
  // would wipe the glyph slot.
  const fullLabel = t(fullscreen ? "room.exitFullscreen" : "room.fullscreen");
  full.setAttribute("aria-label", fullLabel);
  full.title = fullLabel;
  full.disabled = !screen && !fullscreen;

  // The HUD mirrors the same state; its Pen copy follows #b-pen's press.
  byId("b-fs-fit").setAttribute("aria-pressed", String(screenZoom === "fit"));
  byId("b-fs-native").setAttribute("aria-pressed", String(screenZoom === "native"));
  byId("b-fs-pen").setAttribute("aria-pressed", byId("b-pen").getAttribute("aria-pressed") ?? "false");
}

function setScreenZoom(zoom: "fit" | "native"): void {
  screenZoom = zoom;
  paintStageTools();
  // 1:1 changes the tile's layout (a static, scrolling picture), so the
  // annotation layer's geometry has to be re-derived from the new boxes.
  sizeAnnCanvas();
}

async function toggleScreenFullscreen(): Promise<void> {
  try {
    if (document.fullscreenElement) {
      await document.exitFullscreen();
      return;
    }
    // Fullscreen the room's tile container, never a screen tile: the container
    // outlives every subscriber rebuild, so a peer joining (whose screen track
    // arrives under a fresh tile) cannot detach the fullscreen element and drop
    // the viewer out. The CSS makes the container show the screen alone.
    await byId("tiles").requestFullscreen();
  } catch (error) {
    setRoomError(t("room.fullscreenFailed", { error: (error as Error).message }));
  }
}

/**
 * Entry and exit of fullscreen: the share stays on Fit in both directions (a
 * share is never cropped to fill, in fullscreen least of all), and the HUD
 * starts its idle countdown on entry. The browser's Esc, the HUD's Exit and
 * the stage-head button all land here.
 */
function onFullscreenChange(): void {
  const tiles = byId("tiles");
  const fullscreen = document.fullscreenElement === tiles;
  if (hudTimer !== null) window.clearTimeout(hudTimer);
  hudTimer = null;
  // Every fullscreen change drops both hold flags: the HUD chrome is attached
  // to the fullscreen surface, so no hover/drag from the old direction carries.
  hudHover = false;
  hudDrag = false;
  tiles.classList.remove("hud-idle");
  // Zoom (Fit / 1:1) is the viewer's choice and survives fullscreen in both
  // directions; only the box changes.
  if (fullscreen) pokeHud();
  paintStageTools();
  // The tile changed box and fit mode: the ink layer's picture rect follows.
  sizeAnnCanvas();
}

/** The HUD is held awake while the pointer is on the annotation bar or a press
 *  that started on it is still down. A hidden/removed bar cannot deliver its
 *  own pointerleave, so a stale hold is dropped here rather than sticking. */
function hudHeld(): boolean {
  if (hudHover || hudDrag) {
    const bar = annBar;
    if (!bar || bar.hidden || !bar.isConnected) {
      hudHover = false;
      hudDrag = false;
    }
  }
  return hudHover || hudDrag;
}

/** Drop both bar holds (bar hidden/rebuilt/removed) and hand the HUD back to
 *  the idle timer when no hold remains. */
function clearHudHold(): void {
  if (!hudHover && !hudDrag) return;
  hudHover = false;
  hudDrag = false;
  endHudHold();
}

/** Whether the pointer at viewport (x, y) is over the annotation bar. */
function barHitsPoint(x: number, y: number): boolean {
  const bar = annBar;
  if (!bar || !bar.isConnected) return false;
  const hit = document.elementFromPoint(x, y);
  return hit !== null && bar.contains(hit);
}

function holdHud(): void {
  if (hudTimer !== null) {
    window.clearTimeout(hudTimer);
    hudTimer = null;
  }
}

/** Re-arm the idle countdown once neither the hover nor the drag hold is on. */
function endHudHold(): void {
  if (hudHeld()) return;
  if (document.fullscreenElement !== null) pokeHud();
}

/** Show the fullscreen HUD and restart its 2.5 s idle countdown. */
function pokeHud(): void {
  if (document.fullscreenElement === null) return;
  const tiles = byId("tiles");
  if (document.fullscreenElement !== tiles) return;
  tiles.classList.remove("hud-idle");
  if (hudTimer !== null) {
    window.clearTimeout(hudTimer);
    hudTimer = null;
  }
  if (hudHeld()) return;
  hudTimer = window.setTimeout(() => {
    tiles.classList.add("hud-idle");
    hudTimer = null;
  }, HUD_IDLE_MS);
}

/** Empty the tile container but keep the fullscreen HUD (and a fullscreen
 *  pen layer) that lives inside it. */
function clearTiles(): void {
  const tiles = byId("tiles");
  const stage = document.querySelector<HTMLElement>(".stage");
  const keep = document.getElementById("fs-hud");
  // In fullscreen the pen layer lives inside #tiles (the fullscreen element)
  // and must stay there: a child swap fires no fullscreenchange, so parking it
  // on the Stage would leave the armed pen outside the fullscreen surface
  // (not rendered, unusable) until the viewer exits and re-enters. Windowed,
  // park it on the Stage so clearing the tile container never detaches it.
  const tilesFullscreen = document.fullscreenElement === tiles;
  for (const node of [...tiles.childNodes]) {
    if (node === keep) continue;
    if (node instanceof Element) {
      const isPen =
        node.id === "pen-canvas" ||
        node.id === "pen-dock" ||
        node.classList.contains("pen-text-host");
      if (isPen) {
        if (!tilesFullscreen) stage?.append(node);
        continue;
      }
    }
    node.remove();
  }
  if (keep && keep.parentElement !== tiles) tiles.append(keep);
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
    if (person.hand_raised) flags.append(icon("hand", { title: t("room.handRaised") }));
    if (person.speaking === true && !person.mic_muted) {
      flags.append(
        h("span", {
          class: "speaking-dot",
          role: "img",
          "aria-label": t("room.speaking"),
          title: t("room.speaking"),
        }),
      );
    }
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
    );
    // The presenter is the one member whose screen is on the stage: the roster
    // names it where the tiles already show it.
    if (presenterId !== null && person.participant_id === presenterId) {
      row.append(h("span", { class: "badge presenting", text: t("room.presenting") }));
    }
    row.append(flags);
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
  // The tiles carry the same presence state (the speaking ring, the hand
  // badge), so a roster frame repaints them too.
  paintSpeaking();
  paintHandBadges();
}

/**
 * The moderation matrix, read-side (ADR: the full matrix lives in openroom-domain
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

/* -- chat, hand and presence ------------------------------------------------ */

/** The panel's active tab: Participants or Chat. */
function setPanelTab(tab: "people" | "chat"): void {
  panelTab = tab;
  const people = tab === "people";
  byId("panel-people-body").hidden = !people;
  byId("panel-chat-body").hidden = people;
  byId("tab-people").setAttribute("aria-selected", String(people));
  byId("tab-chat").setAttribute("aria-selected", String(!people));
  renderSharePanel();
  if (!people) {
    // Opening Chat is reading the messages: the unread count is spent.
    chatUnread = 0;
    renderChatBadge();
    scrollChat();
  }
  paintPanelButtons();
}

/** The dock's Chat control: open the panel on Chat, or close it if already there. */
function toggleChat(): void {
  if (isPanelOpen() && panelTab === "chat") {
    openDrawer(false);
    return;
  }
  openDrawer(true);
  setPanelTab("chat");
}

/** The dock's Participants control: open on Participants, or close the drawer. */
function togglePeople(): void {
  if (isPanelOpen() && panelTab === "people") {
    openDrawer(false);
    return;
  }
  openDrawer(true);
  setPanelTab("people");
}

/** Show or hide the drawer, then repaint the dock's two panel toggles. */
function openDrawer(open: boolean): void {
  setPanelOpen(open);
  paintPanelButtons();
}

/** The dock's two panel toggles each read their own face, not the drawer's
 *  mere open state: Participants is pressed only on the People face, Chat only
 *  on the Chat face. */
function paintPanelButtons(): void {
  const open = isPanelOpen();
  byId("b-people").setAttribute("aria-pressed", String(open && panelTab === "people"));
  byId("b-chat").setAttribute("aria-pressed", String(open && panelTab === "chat"));
}

/** Raise or lower this participant's hand. Optimistic; the frame confirms it. */
function toggleHand(): void {
  if (!room) return;
  handRaised = !handRaised;
  paintHand();
  signal.send({ type: "set_hand", raised: handRaised });
}

/** The hand toggle's own state: pressed, tinted, and named for what it does. */
function paintHand(): void {
  const btn = byId<HTMLButtonElement>("b-hand");
  btn.setAttribute("aria-pressed", String(handRaised));
  btn.classList.toggle("on", handRaised);
  const label = t(handRaised ? "room.lowerHand" : "room.raiseHand");
  btn.setAttribute("aria-label", label);
  btn.title = label;
}

/* -- reactions (Wave 4) ----------------------------------------------------- */

/**
 * FNV-1a-64 of a participant id: the id a reaction broadcast carries for its
 * sender (`openroom_proto::datachannel::sender_id_for_participant`). BigInt
 * because the wire field is the full u64, which a Number cannot hold exactly.
 */
export function fnv1a64(text: string): bigint {
  let hash = 14695981039346656037n;
  for (const byte of new TextEncoder().encode(text)) {
    hash ^= BigInt(byte);
    hash = (hash * 1099511628211n) & 0xffffffffffffffffn;
  }
  return hash;
}

/** A gesture's icon, in the clay reaction set. */
function reactionIconName(kind: number): IconName {
  return kind === 1
    ? "reactionThumbsUp"
    : kind === 2
      ? "reactionClap"
      : kind === 3
        ? "reactionHeart"
        : "reactionLaugh";
}

/**
 * One accepted broadcast: attribute it by its sender id and draw it on that
 * participant's tile, or in the overflow lane when they have none (camera off,
 * no picture yet, or already gone). Nothing is drawn optimistically on send -
 * the SFU's broadcast, which reaches the sender too, is the only source.
 */
function onReaction(event: media.ReactionEvent): void {
  const entry = roster.find((p) => fnv1a64(p.participant_id) === event.senderId);
  if (!entry) return;
  const tile = tileFor(entry.participant_id);
  if (tile) showTileReaction(tile, event.kind);
  else showLaneReaction(entry.name || entry.participant_id, event.kind);
}

/** A floating badge on a tile, removed when its animation ends. */
function showTileReaction(tile: HTMLElement, kind: number): void {
  const badge = h("span", { class: "tile-reaction tile-react-badge" });
  badge.append(icon(reactionIconName(kind)));
  tile.append(badge);
  const timer = window.setTimeout(() => {
    badge.remove();
    reactionTimers.delete(timer);
  }, REACTION_MS);
  reactionTimers.add(timer);
}

/** The picker's click echo: the same clay glyph rising off the stage. The
 *  broadcast is still the only thing that draws a badge - this is the button's
 *  own press, not a claim that the gesture was accepted. */
function showReactionBurst(kind: number): void {
  const stage = document.querySelector<HTMLElement>(".stage");
  if (!stage) return;
  const burst = h("div", { class: "float-burst" });
  burst.append(icon(reactionIconName(kind)));
  stage.append(burst);
  const timer = window.setTimeout(() => {
    burst.remove();
    reactionTimers.delete(timer);
  }, 2700);
  reactionTimers.add(timer);
}

/** A lane row for a sender with no tile, capped to the latest few. */
function showLaneReaction(name: string, kind: number): void {
  const lane = byId("reaction-lane");
  const entry = h("div", { class: "lane-reaction lane-pill" });
  entry.append(icon(reactionIconName(kind)), h("span", { class: "lane-name", text: name }));
  lane.append(entry);
  while (lane.children.length > REACTION_LANE_MAX) lane.firstElementChild?.remove();
  const timer = window.setTimeout(() => {
    entry.remove();
    reactionTimers.delete(timer);
  }, REACTION_MS);
  reactionTimers.add(timer);
}

/** Drop every reaction surface: pending badge timers, drawn badges, the lane. */
function clearReactionSurfaces(): void {
  for (const timer of reactionTimers) window.clearTimeout(timer);
  reactionTimers.clear();
  for (const badge of document.querySelectorAll(".tile-reaction")) badge.remove();
  // The rising burst has its own removal timer: cancelling the timers above
  // would otherwise leave a burst on the Stage into the next room.
  for (const burst of document.querySelectorAll(".float-burst")) burst.remove();
  byId("reaction-lane").replaceChildren();
}

/** Open the reaction pill, or close it when it is already up. One overlay at
 * a time: opening it closes the side panel and the overflow dialog. */
function toggleReactionPicker(): void {
  if (reactionPickerOpen) {
    closeReactionPicker();
    return;
  }
  openDrawer(false);
  closeDialog(byId<HTMLDialogElement>("dlg-more"));
  reactionPickerOpen = true;
  paintReactionPicker();
}

function closeReactionPicker(): void {
  reactionPickerOpen = false;
  paintReactionPicker();
}

/** The picker's own state: shown or not, and the dock button pressed while up. */
function paintReactionPicker(): void {
  byId("reaction-picker").hidden = !reactionPickerOpen;
  byId("b-reaction").setAttribute("aria-pressed", String(reactionPickerOpen));
}

/* -- breakout rooms --------------------------------------------------------- */

/**
 * Breakout rooms on the web client.
 *
 * The server is the authority: it assigns people, stamps announcements and
 * help requests, and hands out one short-lived transition grant per move. This
 * section renders the snapshot/tree frames, decodes the `or-rel` notices, and
 * drives the transition barrier: on a move it drains the old room completely
 * (socket, media connections, whiteboard, annotation, files), waits the
 * anti-herd jitter, redeems the grant at the target room's join endpoint, and
 * re-enters the room view. A refused target falls back to Main with a toast
 * instead of stranding the tab on the lobby.
 */

function readTreeMemory(): void {
  try {
    const raw = sessionStorage.getItem(BREAKOUT_TREE_KEY);
    if (!raw) return;
    const parsed = JSON.parse(raw) as { parent?: unknown; passcode?: unknown };
    if (typeof parsed.parent === "string" && parsed.parent) bParentRoomId = parsed.parent;
    if (typeof parsed.passcode === "string") bParentPasscode = parsed.passcode;
  } catch {
    /* storage unavailable: the id-scheme fallback still works */
  }
}

function writeTreeMemory(): void {
  try {
    sessionStorage.setItem(
      BREAKOUT_TREE_KEY,
      JSON.stringify({ parent: bParentRoomId ?? "", passcode: bParentPasscode }),
    );
  } catch {
    /* best effort */
  }
}

function rememberParent(roomId: string, passcode: string | undefined): void {
  bParentRoomId = roomId;
  if (passcode !== undefined) bParentPasscode = passcode;
  writeTreeMemory();
}

/** The Main room id for this tab: remembered, else read from the child's id. */
function parentRoomFor(roomId: string): string {
  return bParentRoomId ?? breakout.parentRoomIdOf(roomId) ?? roomId;
}

/** Entering a room: keep the tree memory when it belongs to this tree. */
function enterBreakoutRoom(id: string): void {
  readTreeMemory();
  const derived = breakout.parentRoomIdOf(id);
  if (derived !== null) {
    if (bParentRoomId === null) {
      bParentRoomId = derived;
      writeTreeMemory();
    }
  } else if (bParentRoomId !== null && bParentRoomId !== id) {
    // A room that is not part of the remembered tree: the memory is stale.
    bParentRoomId = null;
    bParentPasscode = "";
    writeTreeMemory();
  }
  bSnapshot = null;
  bLastEvent = "enter";
  bAnnouncementSeen = new Set();
  if (bInactiveFallbackTimer !== null) {
    window.clearTimeout(bInactiveFallbackTimer);
    bInactiveFallbackTimer = null;
  }
  paintBreakoutTransition();
  renderBreakout();
}

/** Leaving the meeting tree for good: every breakout fact goes with it. */
function resetBreakout(): void {
  bBarrier.reset();
  bBarrier.deduplicator().reset();
  bSnapshot = null;
  bTree = null;
  bHelpQueue.clear();
  bHelpCooldownUntil = 0;
  bAnnouncementSeen = new Set();
  bLastEvent = "";
  bAssignDraft = new Map();
  bTransitioning = false;
  bFailedTarget = null;
  // The broadcast toast's CSS top is this edge + 8 px: keep it below the room
  // header even with no member HUD (paintBreakoutHud republishes the measure).
  document.documentElement.style.setProperty("--breakout-hud-bottom", `${roomHeaderBottom()}px`);
  hideBreakoutToast();
  stopBreakoutClock();
  if (bInactiveFallbackTimer !== null) {
    window.clearTimeout(bInactiveFallbackTimer);
    bInactiveFallbackTimer = null;
  }
  bParentRoomId = null;
  bParentPasscode = "";
  try {
    sessionStorage.removeItem(BREAKOUT_TREE_KEY);
  } catch {
    /* not fatal */
  }
  paintBreakoutTransition();
  renderBreakout();
}

function setBreakoutError(message: string | null): void {
  setError("breakout-error", message);
}

/* -- inbound state ---------------------------------------------------------- */

function applyBreakoutSnapshot(snap: breakout.BreakoutSnapshot): void {
  bSnapshot = snap;
  bLastEvent = `snapshot:${snap.session_id}:${snap.revision}:${snap.phase}`;
  if (room) {
    if (snap.you.room_index === 0) rememberParent(room, credentialFor(room)?.passcode || undefined);
    else if (bParentRoomId === null) {
      bParentRoomId = breakout.parentRoomIdOf(room);
      writeTreeMemory();
    }
  }
  setBreakoutClock(snap.remaining_secs, snap.countdown_secs, snap.phase);
  if (snap.you.transition) {
    const target = breakout.transitionTargetFromGrant(
      snap.you.transition,
      snap.revision,
      parentRoomFor(room ?? ""),
    );
    if (target.roomId !== room && !targetSuppressed(target.roomId)) {
      beginBreakoutTransition(target);
    }
  }
  renderBreakout();
}

/** A target that just refused a join is not chased again for a minute. */
function targetSuppressed(roomId: string): boolean {
  return bFailedTarget !== null && bFailedTarget.roomId === roomId && Date.now() < bFailedTarget.until;
}

function applyBreakoutTree(tree: breakout.BreakoutTreeState): void {
  // Frames from both transports and both sides of a move repeat; an older
  // revision of the same session never rolls the clock back.
  if (bTree !== null && tree.session_id === bTree.session_id && tree.revision < bTree.revision) {
    return;
  }
  bTree = tree;
  bLastEvent = `tree:${tree.session_id}:${tree.revision}:${tree.phase}`;
  setBreakoutClock(tree.remaining_secs, tree.countdown_secs, tree.phase);
  if (tree.active) {
    if (bInactiveFallbackTimer !== null) {
      window.clearTimeout(bInactiveFallbackTimer);
      bInactiveFallbackTimer = null;
    }
  } else if (
    bSnapshot !== null &&
    bSnapshot.you.room_index !== 0 &&
    bSnapshot.you.room_id === room &&
    !bTransitioning &&
    bInactiveFallbackTimer === null
  ) {
    // The tree goes inactive before the return-to-Main directives are
    // delivered; give them a moment, then fall back rather than sit in a
    // room the server has already reaped.
    bInactiveFallbackTimer = window.setTimeout(() => {
      bInactiveFallbackTimer = null;
      void fallbackAfterInactiveTree();
    }, 4_000);
  }
  renderBreakout();
}

async function fallbackAfterInactiveTree(): Promise<void> {
  if (!room || bTransitioning || bSnapshot === null || bSnapshot.you.room_index === 0) return;
  await fallbackToMain(parentRoomFor(room), t("breakout.noSession"));
}

function onBreakoutDirective(directive: breakout.BreakoutMoveDirective): void {
  bLastEvent = `move:${directive.session_id}:${directive.revision}:${directive.target_room_index}:${directive.reason}`;
  if (bInactiveFallbackTimer !== null) {
    window.clearTimeout(bInactiveFallbackTimer);
    bInactiveFallbackTimer = null;
  }
  const target = breakout.transitionTargetFromDirective(directive, parentRoomFor(room ?? ""));
  if (target.roomId === room || targetSuppressed(target.roomId)) return;
  beginBreakoutTransition(target);
}

/** One raw breakout payload off `or-rel`; malformed frames are dropped. */
function onBreakoutMessage(label: string, data: ArrayBuffer): void {
  const decoded = breakout.decodeBreakoutMessage(label, data);
  if (!decoded.ok) return;
  const msg = decoded.msg;
  switch (msg.type) {
    case "stateNotice": {
      bLastEvent = `notice:${msg.sessionId}:${msg.revision}:${msg.phase}`;
      applyBreakoutTree({
        active: msg.phase !== "inactive",
        session_id: msg.sessionId,
        revision: Number(msg.revision),
        phase: msg.phase,
        allow_self_select: msg.allowSelfSelect,
        remaining_secs: msg.remainingSecs,
        countdown_secs: msg.countdownSecs,
        rooms: msg.rooms.map((held) => ({
          index: held.index,
          title: held.title,
          room_id: bSnapshot?.rooms.find((view) => view.index === held.index)?.room_id ?? "",
          member_count: held.memberCount,
        })),
      });
      break;
    }
    case "announcement":
      bLastEvent = `announcement:${msg.sessionId}:${msg.seq}`;
      showBreakoutToast(msg.text, msg.sessionId, msg.seq);
      break;
    case "helpRequest":
      bLastEvent = `help:${msg.sessionId}:${msg.roomIndex}`;
      pushBreakoutHelp({
        sessionId: msg.sessionId,
        roomIndex: msg.roomIndex,
        requesterId: Number(msg.requesterId),
        requesterName: msg.requesterName,
        receivedAtMs: Date.now(),
      });
      break;
    case "moveNotice":
      // The binary notice carries no token: the WS directive / snapshot grant
      // is what starts a transition. This only records the event.
      bLastEvent = `moveNotice:${msg.sessionId}:${msg.revision}:${msg.targetRoomIndex}`;
      break;
    case "timeExtended":
      bLastEvent = `extended:${msg.sessionId}:${msg.revision}`;
      if (bClockBase) {
        setBreakoutClock(msg.newRemainingSecs, bClockBase.countdown, bClockBase.phase);
        renderBreakout();
      }
      break;
  }
}

/* -- transition barrier ----------------------------------------------------- */

function beginBreakoutTransition(target: breakout.TransitionTarget): void {
  const jitter = Math.floor(Math.random() * (breakout.MAX_ANTI_HERD_JITTER_MS + 1));
  if (!bBarrier.beginTransition(target, jitter)) return;
  roomEpoch += 1;
  bTransitioning = true;
  bLastEvent = `transition:${target.sessionId}:${String(target.revision)}:${target.roomIndex}`;
  closeBreakoutDialog();
  paintBreakoutTransition();
  // Drain the old room: socket first (no more frames into this state), then
  // the media transport, then every per-room UI store.
  signal.close();
  media.teardownForTransition();
  resetWhiteboard();
  resetAnnotation();
  resetPen();
  resetFiles();
  resetBreakoutBootstrap();
  bBarrier.markMediaStopped();
  bBarrier.markFilesCleaned();
  bBarrier.markOverlayClosed();
  pumpBreakoutBarrier();
}

/** Tick the barrier; while it waits out the jitter, wake when it ends. */
function pumpBreakoutBarrier(): void {
  for (;;) {
    const action = bBarrier.tick(performance.now());
    if (action) {
      void runBreakoutAction(action);
      return;
    }
    const phase = bBarrier.phase();
    if (phase.name === "waitingJitter") {
      const wait = Math.max(0, phase.connectAtMs - performance.now()) + 10;
      window.setTimeout(pumpBreakoutBarrier, wait);
      return;
    }
    return;
  }
}

async function runBreakoutAction(action: breakout.TransitionAction): Promise<void> {
  if (action.kind === "fallbackToMain") {
    await fallbackToMain(action.roomId, action.error);
    return;
  }
  const target = action.target;
  const name = getMe()?.display_name ?? "";
  try {
    // The grant is redeemed at the target room's ordinary join endpoint; the
    // server mints a credential for the same logical participant there.
    const issued = await joinRoom(target.roomId, {
      display_name: name,
      transition_token: target.transitionToken,
    });
    saveCredential({
      room_id: issued.room_id,
      participant_id: issued.participant_id,
      token: issued.token,
      display_name: name,
      // Main's passcode is not re-checked on a grant join, but a later
      // fallback (a plain join) needs it; keep what the tree remembered.
      passcode: target.roomIndex === 0 ? bParentPasscode : "",
    });
    await enterRoom(target.roomId);
    bBarrier.onTargetJoined();
    bTransitioning = false;
    paintBreakoutTransition();
    flashMessage(
      target.roomIndex === 0
        ? t("breakout.movedMain")
        : t("breakout.moved", { room: String(target.roomIndex) }),
      "info",
    );
  } catch (error) {
    // The target refused us (410/404/closed): do not chase it again for a
    // minute if the server keeps repeating the grant, then fall back to Main.
    bFailedTarget = { roomId: target.roomId, until: Date.now() + 60_000 };
    const next = bBarrier.onTargetFailed((error as Error).message);
    if (next) await runBreakoutAction(next);
  }
}

async function fallbackToMain(mainRoomId: string, reason: string): Promise<void> {
  const name = getMe()?.display_name ?? "";
  try {
    // Present the credential this tab holds: the server recognises the
    // logical participant by it, so the fallback neither mints a second
    // identity nor is refused with TreeFull when the tree is at its cap.
    const issued = await joinRoom(mainRoomId, {
      display_name: name,
      passcode: bParentPasscode,
      token: getCredential()?.token,
    });
    saveCredential({
      room_id: issued.room_id,
      participant_id: issued.participant_id,
      token: issued.token,
      display_name: name,
      passcode: bParentPasscode,
    });
    await enterRoom(mainRoomId);
    bTransitioning = false;
    paintBreakoutTransition();
    flashMessage(t("breakout.joinFailed", { reason }), "warn");
  } catch (error) {
    bTransitioning = false;
    paintBreakoutTransition();
    leaveRoom(t("breakout.joinFailed", { reason: `${reason}; ${(error as Error).message}` }));
  }
}

function paintBreakoutTransition(): void {
  const overlay = byId("breakout-transition");
  overlay.hidden = !bTransitioning;
  if (!bTransitioning) return;
  const target = breakout.transitionTargetOf(bBarrier.phase());
  byId("breakout-transition-title").textContent = t("breakout.movingTitle");
  byId("breakout-transition-body").textContent =
    target === null
      ? ""
      : t("breakout.movingBody", {
          from: room ?? "",
          to:
            target.roomIndex === 0
              ? t("breakout.mainRoom")
              : t("breakout.roomLabel", { k: target.roomIndex }),
        });
}

/* -- clocks ----------------------------------------------------------------- */

function setBreakoutClock(
  remaining: number,
  countdown: number,
  phase: breakout.BreakoutPhase,
): void {
  bClockBase = {
    remaining: Math.max(0, remaining),
    countdown: Math.max(0, countdown),
    phase,
    at: Date.now(),
  };
  if (bClockTimer === null) {
    bClockTimer = window.setInterval(() => {
      paintBreakoutClock();
      paintBreakoutHud();
    }, 1_000);
  }
  paintBreakoutClock();
}

function stopBreakoutClock(): void {
  if (bClockTimer !== null) {
    window.clearInterval(bClockTimer);
    bClockTimer = null;
  }
  bClockBase = null;
}

/** Remaining seconds, ticked locally between server frames. */
function breakoutNow(): { remaining: number; countdown: number; phase: breakout.BreakoutPhase } {
  if (!bClockBase) return { remaining: 0, countdown: 0, phase: "inactive" };
  const elapsed = Math.max(0, Math.floor((Date.now() - bClockBase.at) / 1000));
  return {
    remaining: Math.max(0, bClockBase.remaining - elapsed),
    countdown: Math.max(0, bClockBase.countdown - elapsed),
    phase: bClockBase.phase,
  };
}

/* -- painting --------------------------------------------------------------- */

function renderBreakout(): void {
  const snap = bSnapshot;
  // The dock control exists only where it can act: a host manages, a member
  // self-selects, and everyone else sees nothing.
  byId("b-breakout").hidden = snap === null || (!snap.is_host && !snap.active);
  const pending = bHelpQueue.len();
  const badge = byId("breakout-badge");
  badge.hidden = pending === 0;
  badge.textContent = pending > 9 ? "9+" : String(pending);
  paintBreakoutHud();
  paintBreakoutClock();
  renderBreakoutHelp();
  if (byId<HTMLDialogElement>("dlg-breakout").open) {
    paintBreakoutSections();
    renderBreakoutActive();
    renderBreakoutMemberRooms();
  }
}

/** The room header's lower edge: the breakout toast's CSS top is the published
 *  `--breakout-hud-bottom` + 8 px, so this keeps it clear of the 46 px header
 *  (`.room-header` in screens.css) in every state, HUD or not. */
function roomHeaderBottom(): number {
  const header = document.querySelector<HTMLElement>(".room-header");
  const bottom = header ? header.getBoundingClientRect().bottom : 0;
  return bottom > 0 ? bottom : 46;
}

function paintBreakoutHud(): void {
  const snap = bSnapshot;
  const inChild = snap !== null && snap.active && snap.you.room_index !== 0;
  const hud = byId("breakout-hud");
  hud.hidden = !inChild;
  // The broadcast toast floats below the header — and in a breakout room also
  // below the member HUD and any visible room banner — without overlapping
  // them: publish the lower edge so the CSS top is edge + 8 px. This never
  // touches #room-banner, so the observer on it cannot loop.
  const headerBottom = roomHeaderBottom();
  if (!inChild || snap === null) {
    // No HUD: the toast sits 8 px below the header, never over it.
    document.documentElement.style.setProperty("--breakout-hud-bottom", `${headerBottom}px`);
    return;
  }
  const hudBottom = Math.max(0, hud.getBoundingClientRect().bottom);
  const banner = byId("room-banner");
  const bannerBottom = banner.hidden ? 0 : Math.max(0, banner.getBoundingClientRect().bottom);
  document.documentElement.style.setProperty(
    "--breakout-hud-bottom",
    `${Math.max(hudBottom, bannerBottom, headerBottom)}px`,
  );
  byId("breakout-hud-room").textContent = t("breakout.roomLabel", { k: snap.you.room_index });
  const help = byId<HTMLButtonElement>("b-breakout-help");
  // The host in a room is visiting it: the help button would alert themself.
  help.hidden = snap.is_host;
  const wait = Math.ceil(Math.max(0, bHelpCooldownUntil - Date.now()) / 1000);
  help.disabled = wait > 0;
  // Icon-only: the cooldown is the label, and it lives in the attributes.
  const helpLabel = wait > 0 ? t("breakout.helpCooldown", { n: wait }) : t("breakout.askHelp");
  help.setAttribute("aria-label", helpLabel);
  help.title = helpLabel;
  byId<HTMLButtonElement>("b-breakout-return").hidden = !snap.active;
}

function paintBreakoutClock(): void {
  const now = breakoutNow();
  const closing = now.phase === "closing";
  const tone = breakout.countdownTone(closing, closing ? now.countdown : now.remaining);
  const toneClass = tone === "normal" ? "" : tone;
  const remainingText = t("breakout.remaining", { time: breakout.formatMmSs(now.remaining) });
  const countdownText = t("breakout.countdownLeft", { time: breakout.formatMmSs(now.countdown) });

  const hudTimer = byId("breakout-hud-timer");
  hudTimer.textContent = closing ? countdownText : remainingText;
  hudTimer.classList.toggle("amber", toneClass === "amber");
  hudTimer.classList.toggle("danger", toneClass === "danger");

  const remaining = byId("b-remaining");
  remaining.textContent = remainingText;
  const countdown = byId("b-countdown-left");
  countdown.hidden = !closing;
  countdown.textContent = countdownText;
  countdown.classList.toggle("amber", toneClass === "amber");
  countdown.classList.toggle("danger", toneClass === "danger");
  byId("b-phase").textContent = t(closing ? "breakout.phaseClosing" : "breakout.phaseOpen");
}

function paintBreakoutSections(): void {
  const snap = bSnapshot;
  const setup = byId("breakout-setup");
  const active = byId("breakout-active");
  const member = byId("breakout-member");
  setup.hidden = !(snap !== null && snap.is_host && !snap.active);
  active.hidden = !(snap !== null && snap.active && snap.is_host);
  member.hidden = !(snap !== null && snap.active && !snap.is_host && snap.allow_self_select);
  const note = byId("breakout-note");
  const none = setup.hidden && active.hidden && member.hidden;
  note.hidden = !none;
  if (none) {
    note.textContent =
      snap !== null && snap.active ? t("breakout.hostOnly") : t("breakout.noSession");
  }
}

/* -- setup view ------------------------------------------------------------- */

function renderBreakoutTitles(): void {
  const count = breakout.clampRoomCount(Number(byId<HTMLInputElement>("b-room-count").value));
  const box = byId("b-titles");
  const previous = [...box.querySelectorAll<HTMLInputElement>("input")].map((input) => input.value);
  box.replaceChildren(
    ...Array.from({ length: count }, (_, i) => {
      const k = i + 1;
      const label = h("label", { class: "field" });
      label.append(h("span", { text: t("breakout.roomTitle", { k }) }));
      label.append(
        h("input", {
          type: "text",
          maxlength: String(breakout.MAX_ROOM_TITLE_BYTES),
          value: previous[i] ?? "",
          placeholder: t("breakout.roomTitlePlaceholder", { k }),
          dataset: { titleRoom: String(k) },
        }),
      );
      return label;
    }),
  );
}

function renderBreakoutAssignments(): void {
  const box = byId("b-assignments");
  const mode = byId<HTMLSelectElement>("b-mode").value;
  if (mode !== "manual") {
    box.replaceChildren();
    box.hidden = true;
    return;
  }
  box.hidden = false;
  const count = breakout.clampRoomCount(Number(byId<HTMLInputElement>("b-room-count").value));
  const me = getMe()?.participant_id;
  const rows = roster
    .filter((person) => person.participant_id !== me)
    .map((person) => {
      const row = h("div", {
        class: "breakout-assign-row",
        dataset: { participant: person.participant_id, name: person.name },
      });
      row.append(h("span", { class: "who", text: person.name || person.participant_id }));
      const select = h("select", {});
      select.append(new Option(t("breakout.mainRoom"), "0"));
      for (let k = 1; k <= count; k++) {
        select.append(new Option(t("breakout.roomLabel", { k }), String(k)));
      }
      select.value = String(bAssignDraft.get(person.participant_id) ?? 0);
      select.addEventListener("change", () => {
        bAssignDraft.set(person.participant_id, Number(select.value));
      });
      row.append(select);
      return row;
    });
  box.replaceChildren(
    h("h3", { text: t("breakout.assignments") }),
    ...rows,
    h("p", { class: "hint", text: t("breakout.assignHint") }),
  );
}

async function openBreakoutRooms(): Promise<void> {
  if (!room || !bSnapshot?.is_host) return;
  const count = breakout.clampRoomCount(Number(byId<HTMLInputElement>("b-room-count").value));
  if (!breakout.isValidRoomCount(count)) {
    setBreakoutError(t("breakout.invalidCount"));
    return;
  }
  const minutes = Number(byId<HTMLInputElement>("b-duration").value);
  const duration = Math.round(minutes * 60);
  if (!Number.isFinite(duration) || duration < breakout.MIN_BREAKOUT_DURATION_SECS) {
    setBreakoutError(t("breakout.invalidDuration"));
    return;
  }
  const countdown = Math.min(
    breakout.MAX_CLOSE_COUNTDOWN_SECS,
    Math.max(0, Math.trunc(Number(byId<HTMLInputElement>("b-countdown").value) || 0)),
  );
  const titles = [...byId("b-titles").querySelectorAll<HTMLInputElement>("input")]
    .slice(0, count)
    .map((input) => input.value.trim());
  for (const title of titles) {
    if (!breakout.isValidTitle(title)) {
      setBreakoutError(t("breakout.invalidTitle"));
      return;
    }
  }
  const mode = byId<HTMLSelectElement>("b-mode").value as breakout.AssignmentMode;
  const assignments: breakout.BreakoutAssignment[] =
    mode === "manual"
      ? [...bAssignDraft]
          .filter(([, index]) => index > 0 && index <= count)
          .map(([participant_id, room_index]) => ({ participant_id, room_index }))
      : [];
  const button = byId<HTMLButtonElement>("b-breakout-open");
  button.disabled = true;
  setBreakoutError(null);
  try {
    applyBreakoutSnapshot(
      await breakoutOpen(room, {
        room_count: count,
        mode,
        duration_secs: duration,
        countdown_secs: countdown,
        titles,
        assignments,
      }),
    );
    bAssignDraft = new Map();
  } catch (error) {
    setBreakoutError(t("breakout.openFailed", { error: (error as Error).message }));
  } finally {
    button.disabled = false;
    button.textContent = t("breakout.open");
  }
}

/* -- active view ------------------------------------------------------------ */

function renderBreakoutActive(): void {
  const snap = bSnapshot;
  if (snap === null || !snap.is_host || !snap.active) return;
  const list = byId("b-room-list");
  list.replaceChildren(
    ...snap.rooms.map((entry) => {
      const here = snap.you.room_index === entry.index;
      const row = h("li", { dataset: { roomIndex: String(entry.index) } });
      row.append(
        h("span", {
          class: "breakout-room-title",
          text: entry.title || t("breakout.roomLabel", { k: entry.index }),
        }),
      );
      row.append(h("span", { class: "badge", text: t("breakout.memberCount", { n: entry.member_count }) }));
      if (here) {
        row.append(h("span", { class: "badge ok", text: t("breakout.youAreHere") }));
      } else {
        const join = h("button", {
          type: "button",
          class: "btn btn-ghost b-join",
          dataset: { joinRoom: String(entry.index) },
          text: t("breakout.join"),
        });
        join.addEventListener("click", () => void joinBreakoutRoom(entry.index));
        row.append(join);
      }
      if (entry.members.length > 0) {
        row.append(
          h("span", {
            class: "breakout-room-members",
            text: entry.members.map((person) => person.name || person.participant_id).join(", "),
          }),
        );
      }
      return row;
    }),
  );

  // Move: the people this host can see (the current room's roster plus every
  // child room's list) and the room to send them to.
  const person = byId<HTMLSelectElement>("b-move-person");
  const previousPerson = person.value;
  const people = new Map<string, string>();
  for (const held of roster) people.set(held.participant_id, held.name || held.participant_id);
  for (const entry of snap.rooms) {
    for (const held of entry.members) {
      if (!people.has(held.participant_id)) people.set(held.participant_id, held.name || held.participant_id);
    }
  }
  person.replaceChildren(
    ...[...people].map(([id, name]) => new Option(name, id)),
  );
  if (people.has(previousPerson)) person.value = previousPerson;

  const roomSelect = byId<HTMLSelectElement>("b-move-room");
  const previousRoom = roomSelect.value;
  const options = [new Option(t("breakout.mainRoom"), "0")];
  for (const entry of snap.rooms) {
    options.push(new Option(entry.title || t("breakout.roomLabel", { k: entry.index }), String(entry.index)));
  }
  roomSelect.replaceChildren(...options);
  if (previousRoom) roomSelect.value = previousRoom;
}

function renderBreakoutMemberRooms(): void {
  const snap = bSnapshot;
  if (snap === null || snap.is_host || !snap.active) return;
  byId("b-member-rooms").replaceChildren(
    ...snap.rooms.map((entry) => {
      const row = h("li", {});
      row.append(
        h("span", {
          class: "who",
          text: `${entry.title || t("breakout.roomLabel", { k: entry.index })} · ${t("breakout.memberCount", { n: entry.member_count })}`,
        }),
      );
      if (snap.you.room_index === entry.index) {
        row.append(h("span", { class: "badge ok", text: t("breakout.youAreHere") }));
      } else if (snap.allow_self_select) {
        const join = h("button", {
          type: "button",
          class: "btn btn-ghost b-join",
          dataset: { joinRoom: String(entry.index) },
          text: t("breakout.join"),
        });
        join.addEventListener("click", () => void joinBreakoutRoom(entry.index));
        row.append(join);
      }
      return row;
    }),
  );
}

function renderBreakoutHelp(): void {
  const box = byId("b-help-alerts");
  const list = byId("b-help-list");
  const entries = bHelpQueue.all();
  box.hidden = entries.length === 0;
  list.replaceChildren(
    ...entries.map((alert) => {
      const row = h("li", { dataset: { helpRoom: String(alert.roomIndex) } });
      row.append(
        h("span", {
          class: "who",
          text: t("breakout.helpAlert", {
            name: alert.requesterName || String(alert.requesterId),
            k: alert.roomIndex,
          }),
        }),
      );
      const join = h("button", {
        type: "button",
        class: "btn btn-ghost b-join",
        dataset: { joinRoom: String(alert.roomIndex) },
        text: t("breakout.joinRoom", { k: alert.roomIndex }),
      });
      join.addEventListener("click", () => void joinBreakoutRoom(alert.roomIndex));
      const dismiss = h("button", {
        type: "button",
        class: "btn btn-ghost",
        text: t("breakout.dismiss"),
      });
      dismiss.addEventListener("click", () => {
        bHelpQueue.dismissRoom(alert.roomIndex);
        renderBreakoutHelp();
        renderBreakout();
      });
      row.append(join, dismiss);
      return row;
    }),
  );
}

/* -- host and member verbs -------------------------------------------------- */

async function joinBreakoutRoom(index: number): Promise<void> {
  if (!room) return;
  try {
    await breakoutJoin(room, { room_index: index });
    if (index !== 0) bHelpQueue.dismissRoom(index);
    renderBreakoutHelp();
    renderBreakout();
    closeBreakoutDialog();
  } catch (error) {
    setBreakoutError(t("breakout.joinFailed", { reason: (error as Error).message }));
  }
}

async function returnToMainRoom(): Promise<void> {
  if (!room) return;
  try {
    await breakoutJoin(room, { room_index: 0 });
  } catch (error) {
    setRoomError(t("breakout.returnFailed", { error: (error as Error).message }));
  }
}

async function moveSelectedParticipant(): Promise<void> {
  if (!room) return;
  const participant = byId<HTMLSelectElement>("b-move-person").value;
  const target = Number(byId<HTMLSelectElement>("b-move-room").value);
  if (!participant) return;
  try {
    await breakoutMove(room, { participant_id: participant, room_index: target });
  } catch (error) {
    setBreakoutError(t("breakout.moveFailed", { error: (error as Error).message }));
  }
}

async function sendBreakoutAnnouncement(): Promise<void> {
  if (!room) return;
  const input = byId<HTMLInputElement>("b-announce-input");
  const text = input.value.trim();
  if (!breakout.isValidAnnouncement(text)) {
    setBreakoutError(t("breakout.invalidAnnouncement"));
    return;
  }
  try {
    await breakoutAnnounce(room, { text });
    input.value = "";
    flashMessage(t("breakout.announceSent"), "info");
  } catch (error) {
    setBreakoutError(t("breakout.announceFailed", { error: (error as Error).message }));
  }
}

async function extendBreakout(): Promise<void> {
  if (!room) return;
  try {
    await breakoutExtend(room, { added_secs: 300 });
  } catch (error) {
    setBreakoutError(t("breakout.extendFailed", { error: (error as Error).message }));
  }
}

async function closeAllBreakouts(): Promise<void> {
  if (!room) return;
  const countdown = Math.min(
    breakout.MAX_CLOSE_COUNTDOWN_SECS,
    Math.max(0, Math.trunc(Number(byId<HTMLInputElement>("b-close-countdown").value) || 0)),
  );
  try {
    await breakoutClose(room, { countdown_secs: countdown });
  } catch (error) {
    setBreakoutError(t("breakout.closeFailed", { error: (error as Error).message }));
  }
}

async function askBreakoutHelp(): Promise<void> {
  if (!room || bSnapshot === null || !bSnapshot.active || bSnapshot.you.room_index === 0) return;
  if (Date.now() < bHelpCooldownUntil) return;
  try {
    await breakoutHelp(room);
    // The server's cooldown is per room; the button mirrors it locally.
    bHelpCooldownUntil = Date.now() + breakout.HELP_REQUEST_COOLDOWN_MS;
    flashMessage(t("breakout.helpSent"), "info");
  } catch (error) {
    const message = (error as Error).message;
    if (message.startsWith("429")) bHelpCooldownUntil = Date.now() + breakout.HELP_REQUEST_COOLDOWN_MS;
    setRoomError(t("breakout.helpFailed", { error: message }));
  }
  paintBreakoutHud();
}

/* -- announcement toast ----------------------------------------------------- */

function showBreakoutToast(text: string, sessionId: number, seq: number): void {
  const key = `${sessionId}:${seq}`;
  if (bAnnouncementSeen.has(key)) return;
  bAnnouncementSeen.add(key);
  if (bAnnouncementSeen.size > 64) {
    const oldest = bAnnouncementSeen.values().next().value;
    if (oldest !== undefined) bAnnouncementSeen.delete(oldest);
  }
  // The toast's fixed top comes from `--breakout-hud-bottom`: re-measure the
  // HUD/banner/header right before showing it so it lands below all of them.
  paintBreakoutHud();
  byId("breakout-toast-text").textContent = text;
  byId("breakout-toast").hidden = false;
  if (bToastTimer !== null) window.clearTimeout(bToastTimer);
  bToastTimer = window.setTimeout(() => hideBreakoutToast(), breakout.BROADCAST_TOAST_MS);
}

function hideBreakoutToast(): void {
  if (bToastTimer !== null) {
    window.clearTimeout(bToastTimer);
    bToastTimer = null;
  }
  byId("breakout-toast").hidden = true;
}

/** One help alert into the host's queue (dedup per room, capped at ten). */
function pushBreakoutHelp(alert: breakout.HelpAlert): void {
  bHelpQueue.push(alert);
  renderBreakoutHelp();
  renderBreakout();
  if (bSnapshot?.is_host) {
    announce(t("breakout.helpAlert", { name: alert.requesterName, k: alert.roomIndex }));
  }
}

/* -- REST bootstrap --------------------------------------------------------- */

/** Whether the local seat is a host according to the joined roster. */
function localIsHost(): boolean {
  const me = getMe()?.participant_id;
  return !!me && roster.some((p) => p.participant_id === me && p.role === "host");
}

/** Reset the once-per-connection bootstrap guard (enter/leave). */
function resetBreakoutBootstrap(): void {
  breakoutBootstrapGen += 1;
  breakoutRefreshDone = false;
  breakoutRefreshInFlight = false;
  breakoutWasHost = false;
}

/**
 * Fetch the REST breakout snapshot for the local host, once per connection,
 * only after the socket is attached and the roster names this seat as host.
 * Promoted hosts call this when their roster role changes; guests never do.
 * A demoted host loses the cached is_host privilege immediately.
 */
function maybeRefreshBreakout(): void {
  const isHost = localIsHost();
  if (breakoutWasHost && !isHost) {
    if (bSnapshot) bSnapshot = { ...bSnapshot, is_host: false };
    breakoutRefreshDone = false;
    breakoutRefreshInFlight = false;
    breakoutBootstrapGen += 1;
    renderBreakoutTitles();
    renderBreakoutAssignments();
    renderBreakout();
    paintBreakoutTransition();
  }
  breakoutWasHost = isHost;
  if (!room || !isHost || breakoutRefreshDone || breakoutRefreshInFlight) return;
  breakoutRefreshInFlight = true;
  const gen = breakoutBootstrapGen;
  void refreshBreakout(room).finally(() => {
    if (gen === breakoutBootstrapGen) breakoutRefreshInFlight = false;
  });
}

/** Read the authoritative snapshot for `id` (the WS pushes it too; this is the
 *  reconnect-safe path and the initial paint). Hosts only, once per connection. */
async function refreshBreakout(id: string): Promise<void> {
  if (breakoutRefreshDone) return;
  const held = credentialFor(id);
  if (!held) return;
  breakoutRefreshDone = true;
  const gen = breakoutBootstrapGen;
  try {
    const snap = await breakoutStatus(id, held.token);
    // The tab may have moved to another room, or the seat was demoted, while
    // this was in flight: a stale answer must not overwrite newer state.
    if (room !== id || gen !== breakoutBootstrapGen) return;
    applyBreakoutSnapshot(snap);
  } catch {
    // Not fatal: the room still works, and the WS snapshot is the authority.
  }
}

/* -- wiring ----------------------------------------------------------------- */

function openBreakoutDialog(): void {
  renderBreakoutTitles();
  renderBreakoutAssignments();
  renderBreakoutActive();
  renderBreakoutMemberRooms();
  paintBreakoutSections();
  openDialog(byId<HTMLDialogElement>("dlg-breakout"), "b-breakout-close");
  byId("b-breakout").setAttribute("aria-pressed", "true");
}

function closeBreakoutDialog(): void {
  closeDialog(byId<HTMLDialogElement>("dlg-breakout"));
  byId("b-breakout").setAttribute("aria-pressed", "false");
}

function initBreakout(): void {
  readTreeMemory();
  byId("b-breakout").addEventListener("click", () => {
    if (byId<HTMLDialogElement>("dlg-breakout").open) closeBreakoutDialog();
    else openBreakoutDialog();
  });
  byId("b-breakout-close").addEventListener("click", () => closeBreakoutDialog());
  byId("b-breakout-toast-close").addEventListener("click", () => hideBreakoutToast());
  byId("b-breakout-help").addEventListener("click", () => void askBreakoutHelp());
  byId("b-breakout-return").addEventListener("click", () => void returnToMainRoom());
  byId("b-room-count").addEventListener("change", () => {
    renderBreakoutTitles();
    renderBreakoutAssignments();
  });
  byId("b-mode").addEventListener("change", () => renderBreakoutAssignments());
  byId("b-breakout-open").addEventListener("click", () => void openBreakoutRooms());
  byId("b-announce-form").addEventListener("submit", (event) => {
    event.preventDefault();
    void sendBreakoutAnnouncement();
  });
  byId("b-extend").addEventListener("click", () => void extendBreakout());
  byId("b-close-all").addEventListener("click", () => void closeAllBreakouts());
  byId("b-move-go").addEventListener("click", () => void moveSelectedParticipant());
  byId<HTMLDialogElement>("dlg-breakout").addEventListener("close", () => {
    byId("b-breakout").setAttribute("aria-pressed", "false");
  });
  renderBreakout();
}

/* -- hook surface (window.__or.breakout, via hook.ts) ------------------------ */

export type BreakoutHookView = {
  active: boolean;
  phase: string;
  roomIndex: number;
  roomId: string;
  isHost: boolean;
  /** A move is draining/joining: `roomIndex` may still read the old room. */
  transitioning: boolean;
  remaining: number;
  countdown: number;
  rooms: Array<{ index: number; title: string; memberCount: number }>;
  helpQueue: Array<{ roomIndex: number; requesterName: string }>;
};

/** The breakout state the E2E driver reads (a fact, not a hope). */
export const getBreakoutState = (): BreakoutHookView => {
  const snap = bSnapshot;
  const now = breakoutNow();
  return {
    active: snap?.active ?? bTree?.active ?? false,
    phase: snap?.phase ?? bTree?.phase ?? "inactive",
    roomIndex: snap?.you.room_index ?? 0,
    roomId: snap?.you.room_id ?? room ?? "",
    isHost: snap?.is_host ?? false,
    transitioning: bTransitioning,
    remaining: now.remaining,
    countdown: now.countdown,
    rooms: (snap?.rooms ?? bTree?.rooms ?? []).map((entry) => ({
      index: entry.index,
      title: entry.title,
      memberCount: entry.member_count,
    })),
    helpQueue: bHelpQueue.all().map((alert) => ({
      roomIndex: alert.roomIndex,
      requesterName: alert.requesterName,
    })),
  };
};

/** The last decoded breakout event, e.g. `move:9:12:1:host_moved`. */
export const breakoutLastEvent = (): string => bLastEvent;

/** The host's pending help alerts, oldest first. */
export const breakoutHelpQueue = (): Array<{
  roomIndex: number;
  requesterName: string;
  receivedAtMs: number;
}> =>
  bHelpQueue.all().map((alert) => ({
    roomIndex: alert.roomIndex,
    requesterName: alert.requesterName,
    receivedAtMs: alert.receivedAtMs,
  }));

/** Send the composer's text, trimming first; empty or whitespace is ignored. */
function submitChat(): void {
  const input = byId<HTMLInputElement>("chat-input");
  const text = input.value.trim();
  if (!text) return;
  signal.send({ type: "chat_send", text });
  input.value = "";
}

/** Append one line and fold it into the unread count when Chat is not showing. */
function appendChat(line: signal.ChatLine): void {
  // The join prologue can hand the same line twice: once in the `ChatHistory`
  // snapshot and once as a frame buffered before it. Ids are monotonic, so a
  // line already held is dropped rather than rendered a second time.
  if (chatLines.some((held) => held.msg_id === line.msg_id)) return;
  chatLines.push(line);
  // Append a single node rather than rebuild the list: it is a polite live
  // region, and a full rebuild would re-announce every message on each arrival.
  const list = byId("chat-list");
  list.querySelector(".chat-empty")?.remove();
  list.append(chatLineElement(line));
  // Drop the oldest line once the cap is reached, in step with the array, so
  // the DOM and `chatLines` stay the same length.
  if (chatLines.length > CHAT_MAX_LINES) {
    chatLines.shift();
    list.firstElementChild?.remove();
  }
  scrollChat();
  const me = getMe()?.participant_id;
  const showing = isPanelOpen() && panelTab === "chat";
  if (line.sender_id !== me && !showing) {
    chatUnread += 1;
    renderChatBadge();
  }
}

/** One rendered transcript line: sender and body as text only, never markup. */
function chatLineElement(line: signal.ChatLine): HTMLElement {
  const me = getMe()?.participant_id;
  const item = h("li", { class: line.sender_id === me ? "chat-line mine" : "chat-line" });
  item.append(h("span", { class: "chat-sender", text: line.sender_name || line.sender_id }));
  item.append(h("span", { class: "chat-text", text: line.text }));
  return item;
}

/** Render the whole transcript: history, a rejoin, a leave, a language change. */
function renderChat(): void {
  const list = byId("chat-list");
  clear(list);
  if (chatLines.length === 0) {
    list.append(h("li", { class: "chat-empty", text: t("room.chatEmpty") }));
  } else {
    for (const line of chatLines) list.append(chatLineElement(line));
  }
  scrollChat();
}

function scrollChat(): void {
  const list = byId("chat-list");
  list.scrollTop = list.scrollHeight;
}

/** The unread badge on the dock's Chat control. */
function renderChatBadge(): void {
  const badge = byId("chat-badge");
  badge.hidden = chatUnread === 0;
  badge.textContent = chatUnread > 9 ? "9+" : String(chatUnread);
  const btn = byId<HTMLButtonElement>("b-chat");
  const label = chatUnread > 0 ? t("room.chatUnread", { n: chatUnread }) : t("room.chat");
  btn.setAttribute("aria-label", label);
  btn.title = label;
}

/** This seat's own speaking state, from the local analyser in media.ts. */
export function onLocalSpeaking(speaking: boolean): void {
  localSpeaking = speaking;
  if (room) signal.send({ type: "speaking", speaking });
  const me = getMe()?.participant_id;
  const entry = roster.find((p) => p.participant_id === me);
  if (entry) entry.speaking = speaking;
  // Both surfaces read the roster entry: the row's dot and this seat's own
  // tile ring. Rebuilding the list repaints the tiles too.
  renderRoster();
}

/** The tile that shows a participant: this seat's local tile, or their camera. */
function tileFor(participantId: string): HTMLElement | null {
  if (participantId === getMe()?.participant_id) return document.getElementById("tile-local");
  for (const [key, slot] of tileIndex) {
    if (slot.kind !== "camera") continue;
    if (remotes[slot.index]?.participant_id === participantId) {
      return document.getElementById(`tile-${key}`);
    }
  }
  return null;
}

/**
 * The active-speaker ring. This seat's own tile is derived from the local
 * analyser (a muted mic never speaks); everyone else's is the server's
 * `speaking` frame. The `.speaking` class and its ring are the existing CSS.
 */
function paintSpeaking(): void {
  const me = getMe()?.participant_id;
  for (const person of roster) {
    const tile = tileFor(person.participant_id);
    if (!tile) continue;
    const speaks =
      person.participant_id === me
        ? localSpeaking && !person.mic_muted
        : person.speaking === true && !person.mic_muted;
    tile.classList.toggle("speaking", speaks);
  }
}

/** A hand badge on every raised participant's tile, and none on the rest. */
function paintHandBadges(): void {
  for (const person of roster) {
    const tile = tileFor(person.participant_id);
    if (!tile) continue;
    let badge = tile.querySelector<HTMLElement>(".tile-hand");
    if (person.hand_raised) {
      if (!badge) {
        badge = h("div", { class: "tile-hand", title: t("room.handRaised") });
        badge.append(icon("hand"));
        tile.append(badge);
      }
      badge.hidden = false;
    } else if (badge) {
      badge.hidden = true;
    }
  }
}

function setConn(state: "connecting" | "connected" | "reconnecting" | "closed"): void {
  const el = byId("conn");
  el.className = state === "connected" ? "badge ok" : state === "closed" ? "badge danger" : "badge warn";
  el.textContent = t(`conn.${state}`);
  // The header dot reads the connection as a quality: green when the socket is
  // live, amber while it is being (re)established, red once it is gone. The
  // text keeps its own token colour from the badge class.
  el.closest(".room-meta")?.setAttribute(
    "data-quality",
    state === "connected" ? "good" : state === "closed" ? "poor" : "fair",
  );
}

/**
 * The room error toast: one message, a close button, and a 6 s auto-dismiss
 * (paused while hovered, see initRoom). It floats, so it never takes a row
 * from the stage; `null` hides it. `kind` is the toast's own severity - a
 * non-fatal warning ("no camera, you can still hear others") is not the same
 * red as a refused share.
 */
function scheduleRoomErrorDismiss(): void {
  if (roomErrorTimer !== null) window.clearTimeout(roomErrorTimer);
  roomErrorTimer = window.setTimeout(() => {
    byId("room-error").hidden = true;
    roomErrorTimer = null;
  }, ROOM_ERROR_MS);
}

function setRoomError(message: string | null, kind: "danger" | "warn" = "danger"): void {
  const el = byId("room-error");
  if (roomErrorTimer !== null) window.clearTimeout(roomErrorTimer);
  roomErrorTimer = null;
  // A panicked clipboard copy must not leave the reaction picker stacked under
  // the error toast: one overlay at a time (0 px overlap).
  if (message !== null) closeReactionPicker();
  if (message === null) {
    el.hidden = true;
    setText("room-error-text", "");
    return;
  }
  el.classList.toggle("toast-danger", kind === "danger");
  el.classList.toggle("toast-warn", kind === "warn");
  setText("room-error-text", message);
  el.hidden = false;
  scheduleRoomErrorDismiss();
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
  // The overflow holds only controls that act: every dead "not wired" shell
  // (Polls, Host tools, Dial pad) was removed, leaving Settings as the one
  // enabled row in the same list.
  const items: HTMLElement[] = [];
  const settings = button({ labelKey: "nav.settings", icon: "settings", showText: true, variant: "ghost" });
  settings.classList.add("more-item");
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
  roomEpoch += 1;
  stopClock();
  byId("room-clock").hidden = true;
  room = null;
  roster = [];
  remotes = [];
  tileIndex = new Map();
  locked = false;
  presenterId = null;
  sharePolicy = "all";
  sharing = false;
  startingShare = false;
  stoppingShare = false;
  screenZoom = "fit";
  removeTarget = null;
  closeReactionPicker();
  toggleQuickDevices(false);
  clearReactionSurfaces();
  resetWhiteboard();
  resetAnnotation();
  resetPen();
  resetFiles();
  resetBreakout();
  resetBreakoutBootstrap();
  // No chat, no unread, no raised hand, no speaking. The speaking poll is
  // stopped inside `media.teardown()` above, with the rest of the capture.
  chatLines = [];
  chatUnread = 0;
  panelTab = "people";
  handRaised = false;
  localSpeaking = false;
  if (bannerTimer !== null) window.clearTimeout(bannerTimer);
  bannerTimer = null;
  if (hudTimer !== null) window.clearTimeout(hudTimer);
  hudTimer = null;
  hudHover = false;
  hudDrag = false;
  byId("tiles").classList.remove("hud-idle");
  clearBanner();
  clearTiles();
  setRoomError(null);
  byId("lock-badge").hidden = true;
  byId("stage-empty").hidden = true;
  byId("stage-head").hidden = true;
  byId("panel-share").hidden = true;
  byId("panel-share").replaceChildren();
  setPanelOpen(false);
  setPanelTab("people");
  byId<HTMLInputElement>("chat-input").value = "";
  renderChat();
  renderChatBadge();
  paintHand();
  setText("p-count", "");
  setText("conn", "");
  // Drop the seat's join credential: a rejoin from this tab (same room or a
  // new one) must POST a fresh `/join` ticket; a stale seat token would be
  // refused 401 on the next handshake.
  clearCredential();
  // `reset`: the meeting is over, so "back" from settings must not reopen an
  // empty room view.
  showView("view-welcome", { reset: true });
  setError("welcome-error", notice ?? null);
}

/* -- whiteboard (Wave 4) ----------------------------------------------------- */

/**
 * The board the room draws on: a 16:9 sheet per page (up to 10), committed
 * objects keyed by (author, localSeq), live remote strokes, fading lasers,
 * and per-author undo/redo. Wire truth comes only from broadcasts
 * (BoardStateBroadcast / ObjectCommitBroadcast / ...); local commits are
 * shown optimistically and reconciled by key when the broadcast lands.
 *
 * Transport note: the bytes ride the publisher data channels through
 * media.ts. The room reaches that layer through a feature-detected adapter
 * (`sendCanvas`/`sendCanvasMessage`, beside the `onCanvas` media event
 * registered in initRoom): these are the names the reactions pattern uses
 * (`sendReaction`/`onReaction`), and the adapter degrades to dropping the
 * send rather than throwing when a channel is closed or too far behind.
 */
type WbToolName = "pen" | "highlighter" | "arrow" | "rect" | "text" | "laser" | "eraser";

const WB_TOOL_NAMES: readonly WbToolName[] = ["pen", "highlighter", "arrow", "rect", "text", "laser", "eraser"];
/** The eight palette colours as packed 0xRRGGBBAA (the swatches in index.html). */
const WB_COLORS: readonly number[] = [
  0x111827ff, 0xdc2626ff, 0xea580cff, 0xd97706ff, 0x16a34aff, 0x2563ebff, 0x7c3aedff, 0xdb2777ff,
];
const WB_COLOR_KEYS: readonly string[] = [
  "wb.colorBlack",
  "wb.colorRed",
  "wb.colorOrange",
  "wb.colorAmber",
  "wb.colorGreen",
  "wb.colorBlue",
  "wb.colorViolet",
  "wb.colorPink",
];
/** Send cadence for stroke deltas and laser moves: 50 Hz. */
const WB_SEND_INTERVAL_MS = 20;
/** The eraser disc radius, in normalised (sheet-height) units. */
const WB_ERASER_RADIUS = 0.01;

interface WbBoardState {
  open: boolean;
  activePage: number;
  pageCount: number;
  ownerId: bigint;
  allow: boolean;
  revision: bigint;
}

type WbHistory =
  | { kind: "commit"; obj: wbcodec.CommittedObject }
  | { kind: "erase"; obj: wbcodec.CommittedObject }
  | { kind: "clearMine"; page: number; objs: wbcodec.CommittedObject[] };

type WbDrag =
  | {
      mode: "freehand";
      seq: number;
      tool: wbcodec.FreehandTool;
      style: wbcodec.StrokeStyle;
      page: number;
      points: wbcodec.NormPoint[];
      pending: wbcodec.NormPoint[];
      isStartPending: boolean;
      lastFlush: number;
    }
  | { mode: "shape"; shape: "arrow" | "rect"; page: number; start: wbcodec.NormPoint; end: wbcodec.NormPoint };

interface WbLiveStroke {
  author: bigint;
  localSeq: number;
  tool: wbcodec.FreehandTool;
  style: wbcodec.StrokeStyle;
  page: number;
  points: wbcodec.NormPoint[];
  /** Last delta stamp: an orphan expires 5 s after it, like the Rust scene. */
  updatedAt: number;
}

interface WbLaserTrail {
  sender: bigint;
  page: number;
  points: Array<{ x: number; y: number; at: number }>;
  lastAt: number;
  /** Highest accepted sequence, for out-of-order realtime drops. */
  lastSeq: number;
}

interface WbSnapshotAssembly {
  total: number;
  parts: Map<number, Uint8Array>;
  /** Assembly start (ms) for the incomplete-snapshot expiry. */
  startedAt: number;
  /** The revision the snapshot was taken at. */
  revision: bigint;
}

let wbBoard: WbBoardState = { open: false, activePage: 0, pageCount: 1, ownerId: 0n, allow: true, revision: 0n };
let wbPanelOpen = false;
// The open/resync handshake can be clicked before the data channels finish
// opening; without a retry that first click is dropped with no trace. Bounded:
// 40 tries at 250 ms.
let wbWireRetry: number | null = null;
let wbWireAttempts = 0;
let wbObjects = new Map<string, wbcodec.CommittedObject>();
let wbLiveStrokes = new Map<string, WbLiveStroke>();
let wbLasers = new Map<string, WbLaserTrail>();
let wbSnapshots = new Map<number, WbSnapshotAssembly>();
let wbLastResyncAt = 0;
/// A rollback requested a snapshot but the send failed: retry on transport.
let wbResyncPending = false;
let wbResyncRetryTimer: number | null = null;
let wbMySeq = 0;
let wbLocalZ = 0n;
/// Next server zOrder for the board (max observed server z + 1).
let wbAckZ = 0n;
/// Local object/history mutation counter guarding rollback restoration.
let wbEpoch = 0;
let wbTool: WbToolName = "pen";
let wbColorIdx = 0;
let wbWidthBp = 130;
let wbUndoStack: WbHistory[] = [];
let wbRedoStack: WbHistory[] = [];
let wbDrag: WbDrag | null = null;
let wbErasing = false;
let wbTextAt: wbcodec.NormPoint | null = null;
let wbAnimId: number | null = null;
let wbRect: wbcodec.ContentRect = { x: 0, y: 0, w: 0, h: 0 };
let wbCssW = 0;
let wbCssH = 0;
let wbWarnedSend = false;

/* -- render caches / scheduling (Pillar 3) ---------------------------------- */
// A per-surface offscreen canvas holds the committed scene, rebuilt only when
// committed objects, geometry, surface or theme change. Live strokes/lasers
// are drawn on top each frame; pointermove only marks dirty and schedules one
// rAF, so a stroke never repaints the committed scene synchronously.
let wbDirty = false;
let wbStaticDirty = true;
let wbStatic: HTMLCanvasElement | null = null;
let wbStaticMaxZ: bigint | null = null;
let wbGeneration = 0;
let wbSorted: { gen: number; page: number; list: wbcodec.CommittedObject[] } | null = null;
let annDirty = false;
let annStaticDirty = true;
let annStatic: HTMLCanvasElement | null = null;
let annStaticMaxZ: bigint | null = null;
let annGeneration = 0;
let annSorted: { gen: number; list: wbcodec.CommittedObject[] } | null = null;
let surfaceResizeRaf: number | null = null;

/** Capped device pixel ratio: crisp on 2x displays, bounded on 4x devices. */
function canvasDpr(): number {
  return Math.min(window.devicePixelRatio || 1, 2);
}

function wbInvalidateCommitted(): void {
  wbGeneration += 1;
  wbSorted = null;
  wbStaticMaxZ = null;
  wbStaticDirty = true;
  wbDirty = true;
  scheduleOrPaint();
}

/**
 * Append one new committed object to the cached static whiteboard surface
 * instead of rebuilding the whole scene (300-stroke commit cost is O(1)).
 * Only valid when the static cache already holds the current board geometry
 * and page; anything else falls back to the full invalidation.
 */
/** Structural equality for committed canvas data (echo vs optimistic). */
function wbSameValue(a: unknown, b: unknown): boolean {
  if (a === b) return true;
  if (typeof a !== typeof b || a === null || b === null || typeof a !== "object") return false;
  if (Array.isArray(a) || Array.isArray(b)) {
    if (!Array.isArray(a) || !Array.isArray(b) || a.length !== b.length) return false;
    for (let i = 0; i < a.length; i++) {
      if (!wbSameValue(a[i], b[i])) return false;
    }
    return true;
  }
  const ao = a as Record<string, unknown>;
  const bo = b as Record<string, unknown>;
  const keys = Object.keys(ao);
  if (keys.length !== Object.keys(bo).length) return false;
  for (const key of keys) {
    if (!Object.prototype.hasOwnProperty.call(bo, key) || !wbSameValue(ao[key], bo[key])) return false;
  }
  return true;
}

function wbSameObjectData(a: wbcodec.CanvasObjectData, b: wbcodec.CanvasObjectData): boolean {
  return wbSameValue(a, b);
}

function wbAppendStaticObject(obj: wbcodec.CommittedObject): boolean {
  if (!wbStatic || wbStaticDirty || wbCssW === 0) return false;
  if (obj.page !== wbBoard.activePage) return true;
  // Drawing on top is only correct when this object is at least the highest
  // zOrder already painted on the static layer; lower z needs a full re-sort.
  if (wbStaticMaxZ !== null && obj.zOrder < wbStaticMaxZ) return false;
  const canvas = document.getElementById("wb-canvas") as HTMLCanvasElement | null;
  if (!canvas || canvas.width !== wbStatic.width || canvas.height !== wbStatic.height) return false;
  const sctx = wbStatic.getContext("2d");
  if (!sctx) return false;
  const dpr = canvasDpr();
  sctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  sctx.save();
  sctx.beginPath();
  sctx.rect(wbRect.x, wbRect.y, wbRect.w, wbRect.h);
  sctx.clip();
  drawWbObject(sctx, wbRect, obj.data);
  sctx.restore();
  sctx.setTransform(1, 0, 0, 1, 0, 0);
  wbStaticMaxZ = obj.zOrder;
  return true;
}

/** A single object was added locally or arrived new: append or full rebuild. */
function wbOnObjectAdded(obj: wbcodec.CommittedObject): void {
  wbGeneration += 1;
  wbSorted = null;
  wbDirty = true;
  if (!wbAppendStaticObject(obj)) {
    wbStaticDirty = true;
    wbStaticMaxZ = null;
  }
  scheduleOrPaint();
}

function annInvalidateObjects(): void {
  annGeneration += 1;
  annSorted = null;
  annStaticMaxZ = null;
  annStaticDirty = true;
  annDirty = true;
  scheduleOrPaint();
}

/** Append one committed annotation object to its static cache when valid. */
function annAppendStaticObject(obj: wbcodec.CommittedObject): boolean {
  if (!annState.active || !annCanvas || !annStatic || annStaticDirty || annCssW === 0) return false;
  if (annStaticMaxZ !== null && obj.zOrder < annStaticMaxZ) return false;
  if (annStatic.width !== annCanvas.width || annStatic.height !== annCanvas.height) return false;
  const sctx = annStatic.getContext("2d");
  if (!sctx) return false;
  const dpr = canvasDpr();
  sctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  // No clip: the old annotation renderer drew committed objects unclipped and
  // live strokes/lasers/tags are unclipped too.
  drawWbObject(sctx, annRect, obj.data);
  sctx.setTransform(1, 0, 0, 1, 0, 0);
  annStaticMaxZ = obj.zOrder;
  return true;
}

/** A single annotation object was added: append to static or rebuild once. */
function annOnObjectAdded(obj: wbcodec.CommittedObject): void {
  annGeneration += 1;
  annSorted = null;
  annDirty = true;
  if (!annAppendStaticObject(obj)) {
    annStaticDirty = true;
    annStaticMaxZ = null;
  }
  scheduleOrPaint();
}

/** Keep the static max-z guard in step after a pure z renumber. */
function wbRefreshStaticMaxZ(): void {
  if (wbStaticDirty || !wbStatic) return;
  let maxZ: bigint | null = null;
  for (const obj of wbObjects.values()) {
    if (obj.page !== wbBoard.activePage) continue;
    if (maxZ === null || obj.zOrder > maxZ) maxZ = obj.zOrder;
  }
  wbStaticMaxZ = maxZ;
}

function annRefreshStaticMaxZ(): void {
  if (annStaticDirty || !annStatic) return;
  let maxZ: bigint | null = null;
  for (const obj of annObjects.values()) {
    if (maxZ === null || obj.zOrder > maxZ) maxZ = obj.zOrder;
  }
  annStaticMaxZ = maxZ;
}

/**
 * Re-number all outstanding optimistic commits (in-flight pending first, then
 * queued) consecutively from the server-acknowledged next z. Mutates the
 * shared object references so undo entries and queued commits follow along,
 * preserving their relative order (static pixels stay valid).
 */
function wbRenumberOutstanding(): void {
  let z = wbAckZ;
  let changed = false;
  const seen = new Set<string>();
  for (const key of wbPending.keys()) {
    seen.add(key);
    const obj = wbObjects.get(key);
    if (!obj) continue;
    if (obj.zOrder !== z) {
      obj.zOrder = z;
      changed = true;
    }
    z += 1n;
  }
  for (const item of wbOutbound) {
    const commit = item.commit;
    if (!commit || commit.plane !== "wb" || seen.has(commit.key)) continue;
    if (wbObjects.get(commit.key) !== commit.obj) continue;
    seen.add(commit.key);
    if (commit.obj.zOrder !== z) {
      commit.obj.zOrder = z;
      changed = true;
    }
    z += 1n;
  }
  wbLocalZ = z;
  if (changed) {
    wbGeneration += 1;
    wbSorted = null;
  }
  wbRefreshStaticMaxZ();
}

function annRenumberOutstanding(): void {
  let z = annAckZ;
  let changed = false;
  const seen = new Set<string>();
  for (const key of annPending.keys()) {
    seen.add(key);
    const obj = annObjects.get(key);
    if (!obj) continue;
    if (obj.zOrder !== z) {
      obj.zOrder = z;
      changed = true;
    }
    z += 1n;
  }
  for (const item of wbOutbound) {
    const commit = item.commit;
    if (!commit || commit.plane !== "ann" || seen.has(commit.key)) continue;
    if (annObjects.get(commit.key) !== commit.obj) continue;
    seen.add(commit.key);
    if (commit.obj.zOrder !== z) {
      commit.obj.zOrder = z;
      changed = true;
    }
    z += 1n;
  }
  annLocalZ = z;
  if (changed) {
    annGeneration += 1;
    annSorted = null;
  }
  annRefreshStaticMaxZ();
}

/** Coalesce all resize observers / window resizes into one rAF pass. */
function scheduleSurfaceResize(): void {
  if (surfaceResizeRaf !== null) return;
  surfaceResizeRaf = requestAnimationFrame(() => {
    surfaceResizeRaf = null;
    sizeWbCanvas();
    sizeAnnCanvas();
    if (annBar && !annBar.hidden) applyAnnBarPos(annBar);
  });
}

function wbAuthorOf(participantId: string): bigint {
  return fnv1a64(participantId);
}

/** This seat's wire author id (the FNV-1a-64 the reactions broadcast carries). */
function wbMe(): bigint {
  return wbAuthorOf(getMe()?.participant_id ?? "");
}

function wbIsOwner(): boolean {
  return wbBoard.ownerId !== 0n && wbBoard.ownerId === wbMe();
}

/** Who may draw: exactly the SFU's predicate - anybody while the board
 * allows it, anybody on an ownerless board, else the owner. Host roles are
 * not board privileges: the media plane has no roster to check them. */
function wbCanDraw(): boolean {
  return wbBoard.allow || wbBoard.ownerId === 0n || wbIsOwner();
}

function wbWarnOnce(what: string): void {
  if (wbWarnedSend) return;
  wbWarnedSend = true;
  console.warn(`whiteboard: ${what}`);
}

type WbMediaAdapter = {
  sendCanvas?: (label: wbcodec.CanvasChannel, bytes: Uint8Array) => boolean;
  sendCanvasMessage?: (label: wbcodec.CanvasChannel, bytes: Uint8Array) => boolean;
};

/** Encode one canvas message; null (with one warn) when it cannot be encoded. */
function wbEncodeCanvas(msg: wbcodec.CanvasMsg): Uint8Array | null {
  try {
    return wbcodec.encodeCanvasMessage(msg);
  } catch (error) {
    wbWarnOnce(`not encoding ${msg.type}: ${(error as Error).message}`);
    return null;
  }
}

/** Write already-encoded bytes to the canvas data channel. False when dropped. */
function wbWriteCanvasBytes(label: wbcodec.CanvasChannel, bytes: Uint8Array): boolean {
  const adapter = media as unknown as WbMediaAdapter;
  const send = adapter.sendCanvas ?? adapter.sendCanvasMessage;
  if (!send) {
    wbWarnOnce("no canvas transport on media.ts (sendCanvas unavailable); sends dropped");
    return false;
  }
  try {
    return send(label, bytes);
  } catch {
    return false;
  }
}

/** Encode and write one canvas message on its channel. False when dropped. */
function wbSend(label: wbcodec.CanvasChannel, msg: wbcodec.CanvasMsg): boolean {
  const bytes = wbEncodeCanvas(msg);
  if (!bytes) return false;
  return wbWriteCanvasBytes(label, bytes);
}

function wbSendControl(action: wbcodec.BoardAction): boolean {
  // Board controls share the server's 20/s burst-10 reliable whiteboard
  // bucket, so they queue behind commits in the paced outbound FIFO.
  return wbQueueReliable({ type: "boardControl", action });
}

const RESYNC_RETRY_MS = 250;

function wbClearResyncRetry(): void {
  if (wbResyncRetryTimer !== null) {
    window.clearTimeout(wbResyncRetryTimer);
    wbResyncRetryTimer = null;
  }
}

function wbSchedulePendingResync(): void {
  if (!wbResyncPending || wbResyncRetryTimer !== null) return;
  wbResyncRetryTimer = window.setTimeout(() => {
    wbResyncRetryTimer = null;
    if (!wbResyncPending || !room) return;
    wbTryPendingResync();
    if (wbResyncPending) wbSchedulePendingResync();
  }, RESYNC_RETRY_MS);
}

function wbSendResync(): boolean {
  if (wbSend("or-rel", { type: "resyncRequest", domain: wbcodec.RESYNC_DOMAIN_WHITEBOARD })) {
    wbLastResyncAt = Date.now();
    wbResyncPending = false;
    wbClearResyncRetry();
    return true;
  }
  if (wbResyncPending) wbSchedulePendingResync();
  return false;
}

function wbRequestResyncNow(): void {
  wbResyncPending = true;
  wbSendResync();
}

/** Retry a failed one-shot rollback resync once the transport writes again. */
function wbTryPendingResync(): void {
  if (!wbResyncPending) return;
  wbSendResync();
}

/** Ask for a snapshot, at most once per 2 s (the SFU's own resync budget). */
function wbRequestResync(): void {
  const now = Date.now();
  if (now - wbLastResyncAt < 2000) return;
  if (!wbSendResync()) wbResyncPending = true;
  if (wbResyncPending) wbSchedulePendingResync();
}

/** Open (when closed) and resync: the late-joiner's snapshot request. */
function wbOpenWire(): void {
  const openSent = wbBoard.open || wbSendControl({ kind: "open" });
  const syncSent = wbSendResync();
  if (!syncSent) {
    wbResyncPending = true;
    wbSchedulePendingResync();
  }
  annTryPendingResync();
  if ((!openSent || !syncSent) && wbPanelOpen && wbWireAttempts < 40 && wbWireRetry === null) {
    wbWireAttempts += 1;
    wbWireRetry = window.setTimeout(() => {
      wbWireRetry = null;
      if (wbPanelOpen && !wbBoard.open) wbOpenWire();
    }, 250);
  }
}

/** Stop the open/resync retry once the server's state arrives (or changed). */
function settleWbWire(): void {
  wbWireAttempts = 0;
  if (wbWireRetry !== null) {
    window.clearTimeout(wbWireRetry);
    wbWireRetry = null;
  }
}

function initWhiteboard(): void {
  byId("b-whiteboard").addEventListener("click", () => {
    if (wbPanelOpen) closeWhiteboardPanel(true);
    else openWhiteboardPanel();
  });
  byId("wb-close").addEventListener("click", () => closeWhiteboardPanel(true));
  byId("wb-undo").addEventListener("click", () => wbUndo());
  byId("wb-redo").addEventListener("click", () => wbRedo());
  byId("wb-clear-mine").addEventListener("click", () => wbClearMine());
  byId("wb-clear-page").addEventListener("click", () => wbClearPage());
  byId("wb-export").addEventListener("click", () => void wbDownloadPng());
  byId("wb-allow").addEventListener("click", () => wbSendControl({ kind: "setAllowParticipantsDraw", allow: !wbBoard.allow }));
  byId("wb-add-page").addEventListener("click", () => wbAddPage());
  byId("wb-page-prev").addEventListener("click", () => wbSelectPage(wbBoard.activePage - 1));
  byId("wb-page-next").addEventListener("click", () => wbSelectPage(wbBoard.activePage + 1));

  // Tool / colour / width choices ride the buttons themselves.
  byId("wb-panel").addEventListener("click", (event) => {
    const el = (event.target as HTMLElement).closest<HTMLElement>("[data-wb-tool],[data-wb-color],[data-wb-width]");
    if (!el) return;
    if (el.dataset.wbTool) {
      whiteboardSetTool(el.dataset.wbTool);
    } else if (el.dataset.wbColor !== undefined) {
      const idx = Number(el.dataset.wbColor);
      if (Number.isInteger(idx) && idx >= 0 && idx < WB_COLORS.length) {
        wbColorIdx = idx;
        paintWbChrome();
      }
    } else if (el.dataset.wbWidth) {
      const width = Number(el.dataset.wbWidth);
      if (width >= wbcodec.MIN_STYLE_WIDTH_BP && width <= wbcodec.MAX_STYLE_WIDTH_BP) {
        wbWidthBp = width;
        paintWbChrome();
      }
    }
  });

  const canvas = byId<HTMLCanvasElement>("wb-canvas");
  canvas.addEventListener("pointerdown", onWbPointerDown);
  canvas.addEventListener("pointermove", onWbPointerMove);
  canvas.addEventListener("pointerup", onWbPointerUp);
  canvas.addEventListener("pointercancel", onWbPointerUp);

  const textInput = byId<HTMLInputElement>("wb-text-input");
  textInput.addEventListener("keydown", (event) => {
    event.stopPropagation();
    // Enter during IME composition confirms a candidate, not the text.
    if (event.key === "Enter" && !event.isComposing) closeWbTextEditor(true);
    else if (event.key === "Escape") {
      closeWbTextEditor(false);
    }
  });
  // Blur cancels: partial text is never committed behind the user's back.
  textInput.addEventListener("blur", () => closeWbTextEditor(false));

  document.addEventListener("keydown", (event) => {
    if (!wbPanelOpen) return;
    const target = event.target as HTMLElement | null;
    if (target instanceof HTMLInputElement || target instanceof HTMLTextAreaElement || target?.isContentEditable) return;
    if (!(event.ctrlKey || event.metaKey)) return;
    const key = event.key.toLowerCase();
    if (key === "z" && event.shiftKey) {
      event.preventDefault();
      wbRedo();
    } else if (key === "z") {
      event.preventDefault();
      wbUndo();
    } else if (key === "y") {
      event.preventDefault();
      wbRedo();
    }
  });

  if (typeof ResizeObserver !== "undefined") {
    new ResizeObserver(() => scheduleSurfaceResize()).observe(byId("wb-canvas-wrap"));
  }
  window.addEventListener("resize", () => scheduleSurfaceResize());
  paintWbChrome();
}

/** Forget the board: room entered or left, no object carries over. */
function resetWhiteboard(): void {
  wbAbortOutbound(false);
  wbBoard = { open: false, activePage: 0, pageCount: 1, ownerId: 0n, allow: true, revision: 0n };
  wbPanelOpen = false;
  wbObjects = new Map();
  wbLiveStrokes = new Map();
  wbLasers = new Map();
  wbSnapshots = new Map();
  wbMySeq = 0;
  wbLocalZ = 0n;
  wbAckZ = 0n;
  wbEpoch += 1;
  wbTool = "pen";
  wbColorIdx = 0;
  wbWidthBp = 130;
  wbUndoStack = [];
  wbRedoStack = [];
  wbDrag = null;
  wbErasing = false;
  wbTextAt = null;
  if (wbAnimId !== null) {
    cancelAnimationFrame(wbAnimId);
    wbAnimId = null;
  }
  wbInvalidateCommitted();
  // AU-P3-04: release the offscreen/board backing stores and geometry caches;
  // the next open re-sizes them through sizeWbCanvas/renderWbNow.
  if (wbStatic) {
    wbStatic.width = 0;
    wbStatic.height = 0;
  }
  wbStaticMaxZ = null;
  wbStaticDirty = true;
  wbSorted = null;
  wbCssW = 0;
  wbCssH = 0;
  wbRect = { x: 0, y: 0, w: 0, h: 0 };
  wbDirty = false;
  const wbCanvas = document.getElementById("wb-canvas") as HTMLCanvasElement | null;
  if (wbCanvas) {
    wbCanvas.width = 0;
    wbCanvas.height = 0;
  }
  const input = document.getElementById("wb-text-input") as HTMLInputElement | null;
  if (input) input.hidden = true;
  paintWbPanel();
  paintWbChrome();
}

function openWhiteboardPanel(): void {
  // One drawing surface at a time: an armed pen is put away so its dock and
  // ink layer never compete with the whiteboard toolbar.
  if (byId("b-pen").getAttribute("aria-pressed") === "true") togglePen();
  wbPanelOpen = true;
  paintWbPanel();
  wbOpenWire();
  sizeWbCanvas();
  renderWb();
}

/** Close the panel; `sendClose` also tells the room (BoardControl close). */
function closeWhiteboardPanel(sendClose: boolean): void {
  wbPanelOpen = false;
  cancelWbTextEditor();
  wbDrag = null;
  wbErasing = false;
  if (sendClose) wbSendControl({ kind: "close" });
  paintWbPanel();
  // The board owned the stage while open; the screen tile (and the
  // annotation layer over it) gets its size back now.
  syncAnnLayer();
}

function paintWbPanel(): void {
  const panel = document.getElementById("wb-panel");
  if (panel) panel.hidden = !wbPanelOpen;
  document.querySelector(".stage")?.classList.toggle("wb-open", wbPanelOpen);
  byId("b-whiteboard").setAttribute("aria-pressed", String(wbPanelOpen));
}

/** Repaint every whiteboard control that carries state (also on language change). */
function paintWbChrome(): void {
  for (const btn of document.querySelectorAll<HTMLButtonElement>("[data-wb-tool]")) {
    btn.setAttribute("aria-pressed", String(btn.dataset.wbTool === wbTool));
  }
  for (const btn of document.querySelectorAll<HTMLButtonElement>("[data-wb-color]")) {
    const idx = Number(btn.dataset.wbColor);
    btn.setAttribute("aria-pressed", String(idx === wbColorIdx));
    const key = WB_COLOR_KEYS[idx];
    if (key) {
      btn.setAttribute("aria-label", t(key));
      btn.title = t(key);
    }
  }
  for (const btn of document.querySelectorAll<HTMLButtonElement>("[data-wb-width]")) {
    btn.setAttribute("aria-pressed", String(Number(btn.dataset.wbWidth) === wbWidthBp));
  }
  setText("wb-page-label", t("wb.page", { a: wbBoard.activePage + 1, b: wbBoard.pageCount }));
  byId<HTMLButtonElement>("wb-page-prev").disabled = wbBoard.activePage <= 0;
  byId<HTMLButtonElement>("wb-page-next").disabled = wbBoard.activePage >= wbBoard.pageCount - 1;
  byId<HTMLButtonElement>("wb-add-page").disabled = wbBoard.pageCount >= wbcodec.MAX_WHITEBOARD_PAGES;
  const allow = byId<HTMLButtonElement>("wb-allow");
  allow.hidden = !(wbIsOwner() || wbBoard.ownerId === 0n);
  allow.setAttribute("aria-pressed", String(wbBoard.allow));
  byId<HTMLButtonElement>("wb-undo").disabled = wbUndoStack.length === 0;
  byId<HTMLButtonElement>("wb-redo").disabled = wbRedoStack.length === 0;
  byId<HTMLButtonElement>("wb-clear-page").disabled = !wbCanDraw();
}

/* -- inbound ------------------------------------------------------------------ */

/** One validated canvas payload off a data channel. Malformed bytes never arrive. */
function onCanvasMessage(label: string, data: ArrayBuffer | Uint8Array): void {
  if (label !== "or-rt" && label !== "or-rel") return;
  const decoded = wbcodec.decodeCanvasMessage(label, data);
  if (!decoded.ok) return;
  routeCanvasMsg(decoded.msg);
}

/**
 * Send one decoded message to the layer that owns it. The annotation layer
 * owns its two unscoped verbs and every message scoped to a share session
 * (tag 2); everything else is the whiteboard's, unchanged.
 */
function routeCanvasMsg(msg: wbcodec.CanvasMsg): void {
  switch (msg.type) {
    case "annotationControl":
    case "annotationStateBroadcast":
      applyAnnMsg(msg);
      return;
    case "boardSnapshotChunk":
      // Snapshot chunks carry no scope: the assembled stream's first frame
      // names its domain (see `applySnapshotStream`).
      applyWbSnapshotChunk(msg);
      return;
    default:
      if ("scope" in msg && msg.scope.kind === "screenAnnotation") {
        applyAnnMsg(msg);
        return;
      }
      applyWbMsg(msg);
  }
}

function applyWbMsg(msg: wbcodec.CanvasMsg): void {
  switch (msg.type) {
    case "laserBroadcast": {
      const page = wbcodec.scopePage(msg.scope);
      if (page === null) return;
      const at = performance.now();
      const key = msg.senderId.toString();
      let trail = wbLasers.get(key);
      if (!trail) {
        trail = { sender: msg.senderId, page, points: [], lastAt: at, lastSeq: (msg.seq - 1) >>> 0 };
        wbLasers.set(key, trail);
      }
      // Realtime packets may arrive out of order or duplicated: accept only
      // newer sequences in wrapping order, and refresh the TTL only then.
      const delta = (msg.seq - trail.lastSeq) >>> 0;
      if (delta === 0 || delta >= 0x80000000) return;
      trail.lastSeq = msg.seq;
      trail.page = page;
      trail.lastAt = at;
      trail.points.push({ x: msg.x, y: msg.y, at });
      if (trail.points.length > wbcodec.LASER_TRAIL_POINTS) {
        trail.points.splice(0, trail.points.length - wbcodec.LASER_TRAIL_POINTS);
      }
      ensureWbAnim();
      return;
    }
    case "strokeDeltaBroadcast": {
      const page = wbcodec.scopePage(msg.scope);
      if (page === null) return;
      const key = wbcodec.objectKey(msg.author, msg.localSeq);
      let live = wbLiveStrokes.get(key);
      if (msg.isStart || !live) {
        live = {
          author: msg.author,
          localSeq: msg.localSeq,
          tool: msg.tool,
          style: msg.style,
          page,
          points: [],
          updatedAt: performance.now(),
        };
        wbLiveStrokes.set(key, live);
      }
      // Bounded like the Rust scene: a hostile sender cannot grow one live
      // stroke without limit, and an orphan expires with its stamp.
      live.updatedAt = performance.now();
      for (const pt of msg.points) {
        if (live.points.length >= wbcodec.MAX_LIVE_STROKE_POINTS) break;
        live.points.push(pt);
      }
      ensureWbAnim();
      renderWb();
      return;
    }
    case "boardStateBroadcast": {
      settleWbWire();
      wbBoard = {
        open: msg.open,
        activePage: msg.activePage,
        pageCount: msg.pageCount,
        ownerId: msg.ownerId,
        allow: msg.allowParticipantsDraw,
        revision: msg.revision,
      };
      wbInvalidateCommitted();
      if (!msg.open) wbPanelOpen = false;
      paintWbPanel();
      paintWbChrome();
      renderWb();
      return;
    }
    case "objectCommitBroadcast": {
      const page = wbcodec.scopePage(msg.scope);
      if (page === null) return;
      const obj: wbcodec.CommittedObject = {
        author: msg.author,
        localSeq: msg.localSeq,
        zOrder: msg.zOrder,
        page,
        data: msg.data,
      };
      const key = wbcodec.objectKey(obj.author, obj.localSeq);
      const prev = wbObjects.get(key);
      const prevZ = prev?.zOrder ?? null;
      wbConfirmPending(key);
      wbObjects.set(key, obj);
      wbLiveStrokes.delete(key);
      if (msg.zOrder >= wbAckZ) wbAckZ = msg.zOrder + 1n;
      if (prev && prevZ !== null) {
        let rankBefore = 0;
        for (const [otherKey, other] of wbObjects) {
          if (otherKey !== key && other.zOrder < prevZ) rankBefore++;
        }
        wbRenumberOutstanding();
        let rankAfter = 0;
        let tie = false;
        for (const [otherKey, other] of wbObjects) {
          if (otherKey === key) continue;
          if (other.zOrder < obj.zOrder) rankAfter++;
          else if (other.zOrder === obj.zOrder) tie = true;
        }
        const dataChanged = !wbSameObjectData(prev.data, obj.data);
        const orderChanged = prevZ !== obj.zOrder && (rankBefore !== rankAfter || tie);
        if (dataChanged || orderChanged) {
          wbInvalidateCommitted();
          renderWb();
        } else {
          // Rank-preserving z renumber: update caches only, no static rebuild.
          wbGeneration += 1;
          wbSorted = null;
          wbRefreshStaticMaxZ();
          if (wbStaticDirty) {
            wbDirty = true;
            scheduleOrPaint();
          }
        }
        return;
      }
      wbRenumberOutstanding();
      wbOnObjectAdded(obj);
      renderWb();
      return;
    }
    case "objectEraseBroadcast": {
      const key = wbcodec.objectKey(msg.targetAuthor, msg.targetSeq);
      wbConfirmPending(key);
      wbObjects.delete(key);
      wbLiveStrokes.delete(key);
      wbInvalidateCommitted();
      renderWb();
      return;
    }
    case "boardClearBroadcast": {
      const page = wbcodec.scopePage(msg.scope);
      if (page === null) return;
      for (const [key, obj] of wbObjects) {
        if (obj.page !== page) continue;
        if (msg.clearMode === wbcodec.CLEAR_PAGE || obj.author === msg.actorId) wbObjects.delete(key);
      }
      wbInvalidateCommitted();
      renderWb();
      return;
    }
    case "boardSnapshotChunk": {
      applyWbSnapshotChunk(msg);
      return;
    }
    default:
      // Client-to-SFU forms (laserMove, strokeDelta, objectCommit, ...) and
      // requests are never room truth inbound: the broadcast is.
      return;
  }
}

/** How long an incomplete snapshot assembly may hold memory. */
const WB_SNAPSHOT_EXPIRY_MS = 10_000;

function applyWbSnapshotChunk(msg: Extract<wbcodec.CanvasMsg, { type: "boardSnapshotChunk" }>): void {
  const now = Date.now();
  // Expire assemblies that lost a chunk: a partial snapshot followed by
  // silence must not pin memory or leave this client divergent forever.
  // The stream's domain is unknown until it assembles, so both planes are
  // asked to resend (each request is rate-limited on its own side).
  for (const [id, assembly] of wbSnapshots) {
    if (now - assembly.startedAt > WB_SNAPSHOT_EXPIRY_MS) {
      wbSnapshots.delete(id);
      wbRequestResync();
      annRequestResync();
    }
  }
  let assembly = wbSnapshots.get(msg.snapshotId);
  if (assembly && (assembly.total !== msg.totalChunks || assembly.revision !== msg.revision)) {
    wbSnapshots.delete(msg.snapshotId);
    assembly = undefined;
  }
  if (!assembly) {
    assembly = {
      total: msg.totalChunks,
      parts: new Map(),
      startedAt: now,
      revision: msg.revision,
    };
    wbSnapshots.set(msg.snapshotId, assembly);
  }
  assembly.parts.set(msg.chunkIdx, msg.payload);
  if (assembly.parts.size < assembly.total) return;
  wbSnapshots.delete(msg.snapshotId);
  const ordered: Uint8Array[] = [];
  let totalLen = 0;
  for (let i = 0; i < assembly.total; i++) {
    const part = assembly.parts.get(i);
    if (!part) return;
    ordered.push(part);
    totalLen += part.length;
  }
  const joined = new Uint8Array(totalLen);
  let offset = 0;
  for (const part of ordered) {
    joined.set(part, offset);
    offset += part.length;
  }
  const msgs = wbcodec.parseSnapshotPayload(joined);
  // Refuse the whole stream on any malformed frame: never apply a prefix.
  if (!msgs) {
    wbRequestResync();
    annRequestResync();
    return;
  }
  applySnapshotStream(msgs);
}

/**
 * Apply one assembled snapshot stream. The first framed message names its
 * domain - a whiteboard stream opens with BoardStateBroadcast, an annotation
 * stream with AnnotationStateBroadcast - so one assembly map serves both:
 * the SFU mints snapshot ids from a single counter across the two planes.
 */
function applySnapshotStream(msgs: wbcodec.CanvasMsg[]): void {
  const state = msgs[0];
  if (state?.type === "annotationStateBroadcast") {
    // Atomic replacement, like the whiteboard branch below: the snapshot is
    // the annotation layer at its revision, so anything it does not contain
    // is gone. Strictly older is stale and refused whole.
    if (state.revision < annState.revision) return;
    annEpoch += 1;
    const queuedAnnCommits = wbQueuedCommits("ann").filter((commit) => annObjects.get(commit.key) === commit.obj);
    for (const timer of annPending.values()) window.clearTimeout(timer);
    annPending.clear();
    annAckZ = 0n;
    annLocalZ = 0n;
    annObjects.clear();
    annLive.clear();
    annUndoStack = [];
    annRedoStack = [];
    annInvalidateObjects();
    for (const inner of msgs) applyAnnMsg(inner);
    const activeSession = annState.shareSession;
    const active = annState.active;
    wbDropStaleAnnOutbound(active, activeSession);
    let restored = 0;
    for (const pendingCommit of queuedAnnCommits) {
      const { key, obj, recordUndo, session } = pendingCommit;
      if (!active || session !== activeSession) continue;
      if (annObjects.has(key)) continue;
      annObjects.set(key, obj);
      if (recordUndo) {
        annUndoStack.push({ kind: "commit", obj });
        if (annUndoStack.length > ANN_HISTORY_MAX) annUndoStack.shift();
      }
      restored += 1;
    }
    annRenumberOutstanding();
    annResyncPending = false;
    annClearResyncRetry();
    if (restored > 0) annInvalidateObjects();
    renderAnn();
    return;
  }
  // Strictly older is stale: the SFU sends the standalone state broadcast
  // (same revision) just before the chunks, so `<=` would refuse every
  // snapshot. A duplicate at the same revision re-applies idempotently.
  if (state?.type !== "boardStateBroadcast" || state.revision < wbBoard.revision) return;
  wbEpoch += 1;
  // Atomic replacement, like the Rust scene's apply_board_snapshot: the
  // snapshot is the truth at its revision, so local objects and history it
  // does not contain are gone - except commits still queued locally, which
  // have not reached the SFU yet and must survive the snapshot.
  const queuedCommits = wbQueuedCommits("wb").filter((commit) => wbObjects.get(commit.key) === commit.obj);
  for (const timer of wbPending.values()) window.clearTimeout(timer);
  wbPending.clear();
  wbAckZ = 0n;
  wbLocalZ = 0n;
  wbObjects.clear();
  wbLiveStrokes.clear();
  wbUndoStack = [];
  wbRedoStack = [];
  wbInvalidateCommitted();
  for (const inner of msgs) applyWbMsg(inner);
  for (const pendingCommit of queuedCommits) {
    const { key, obj, recordUndo } = pendingCommit;
    if (wbObjects.has(key)) continue;
    wbObjects.set(key, obj);
    if (recordUndo) {
      wbUndoStack.push({ kind: "commit", obj });
      if (wbUndoStack.length > WB_HISTORY_MAX) wbUndoStack.shift();
    }
  }
  wbRenumberOutstanding();
  wbResyncPending = false;
  wbClearResyncRetry();
  if (queuedCommits.length > 0) wbInvalidateCommitted();
  renderWb();
}

/* -- rendering ------------------------------------------------------------------ */

function wbActiveObjects(): wbcodec.CommittedObject[] {
  if (wbSorted && wbSorted.gen === wbGeneration && wbSorted.page === wbBoard.activePage) {
    return wbSorted.list;
  }
  const list = [...wbObjects.values()]
    .filter((obj) => obj.page === wbBoard.activePage)
    .sort((a, b) => (a.zOrder < b.zOrder ? -1 : a.zOrder > b.zOrder ? 1 : 0));
  wbSorted = { gen: wbGeneration, page: wbBoard.activePage, list };
  return list;
}

function wbAuthorName(author: bigint): string {
  for (const person of roster) {
    if (wbAuthorOf(person.participant_id) === author) return person.name || person.participant_id;
  }
  return `#${author.toString(16).slice(-6)}`;
}

function wbPxWidth(style: wbcodec.StrokeStyle, rect: wbcodec.ContentRect): number {
  return Math.max(1, (style.widthBp / 10000) * Math.max(rect.w, rect.h));
}

function wbScreen(rect: wbcodec.ContentRect, p: wbcodec.NormPoint): { x: number; y: number } {
  return wbcodec.normToScreen(rect, p);
}

function drawWbFreehand(
  ctx: CanvasRenderingContext2D,
  rect: wbcodec.ContentRect,
  tool: wbcodec.FreehandTool,
  style: wbcodec.StrokeStyle,
  points: readonly wbcodec.NormPoint[],
): void {
  if (points.length === 0) return;
  ctx.save();
  ctx.strokeStyle = wbcodec.rgbaCss(style.colorRgba);
  ctx.fillStyle = wbcodec.rgbaCss(style.colorRgba);
  ctx.lineWidth = wbPxWidth(style, rect);
  ctx.lineCap = "round";
  ctx.lineJoin = "round";
  if (tool === wbcodec.TOOL.highlighter) ctx.globalAlpha = 0.45;
  const first = wbScreen(rect, points[0] as wbcodec.NormPoint);
  if (points.length === 1) {
    ctx.beginPath();
    ctx.arc(first.x, first.y, Math.max(1, ctx.lineWidth / 2), 0, Math.PI * 2);
    ctx.fill();
  } else {
    ctx.beginPath();
    ctx.moveTo(first.x, first.y);
    for (let i = 1; i < points.length; i++) {
      const p = wbScreen(rect, points[i] as wbcodec.NormPoint);
      ctx.lineTo(p.x, p.y);
    }
    ctx.stroke();
  }
  ctx.restore();
}

function drawWbObject(ctx: CanvasRenderingContext2D, rect: wbcodec.ContentRect, data: wbcodec.CanvasObjectData): void {
  switch (data.kind) {
    case "freehand":
      drawWbFreehand(ctx, rect, data.tool, data.style, data.points);
      return;
    case "arrow": {
      const a = wbScreen(rect, data.start);
      const b = wbScreen(rect, data.end);
      ctx.save();
      ctx.strokeStyle = wbcodec.rgbaCss(data.style.colorRgba);
      ctx.lineWidth = wbPxWidth(data.style, rect);
      ctx.lineCap = "round";
      ctx.lineJoin = "round";
      ctx.beginPath();
      ctx.moveTo(a.x, a.y);
      ctx.lineTo(b.x, b.y);
      const angle = Math.atan2(b.y - a.y, b.x - a.x);
      const head = Math.max(12, ctx.lineWidth * 3.5);
      ctx.moveTo(b.x, b.y);
      ctx.lineTo(b.x - head * Math.cos(angle - Math.PI / 6), b.y - head * Math.sin(angle - Math.PI / 6));
      ctx.moveTo(b.x, b.y);
      ctx.lineTo(b.x - head * Math.cos(angle + Math.PI / 6), b.y - head * Math.sin(angle + Math.PI / 6));
      ctx.stroke();
      ctx.restore();
      return;
    }
    case "rect": {
      const min = wbScreen(rect, data.min);
      const max = wbScreen(rect, data.max);
      ctx.save();
      ctx.strokeStyle = wbcodec.rgbaCss(data.style.colorRgba);
      ctx.lineWidth = wbPxWidth(data.style, rect);
      ctx.strokeRect(min.x, min.y, max.x - min.x, max.y - min.y);
      ctx.restore();
      return;
    }
    case "text": {
      const at = wbScreen(rect, data.pos);
      const fontPx = Math.max(8, (data.fontSizeBp / 10000) * Math.max(rect.w, rect.h));
      ctx.save();
      ctx.fillStyle = wbcodec.rgbaCss(data.colorRgba);
      ctx.font = `${fontPx}px sans-serif`;
      ctx.textBaseline = "alphabetic";
      const lines = data.text.split("\n");
      lines.forEach((line, i) => {
        ctx.fillText(line, at.x, at.y + i * fontPx * 1.15);
      });
      ctx.restore();
      return;
    }
  }
}

/** Draw the active page into `ctx` (caller sets the transform). */
function drawWbBoard(
  ctx: CanvasRenderingContext2D,
  cssW: number,
  cssH: number,
  rect: wbcodec.ContentRect,
  opts: { live: boolean; lasers: boolean; paper?: boolean },
): void {
  // The live canvas is a transparent sheet over the CSS dot grid
  // (.wb-canvas-wrap::before): the letterbox is dimmed and the sheet rect is
  // punched back out, so the paper's dots read through it. The PNG export has
  // no CSS under it, so it asks for `paper` and gets an opaque white sheet.
  ctx.clearRect(0, 0, cssW, cssH);
  if (opts.paper) {
    ctx.fillStyle = "#ffffff";
    ctx.fillRect(0, 0, cssW, cssH);
  } else {
    ctx.fillStyle = "rgba(9, 9, 11, 0.14)";
    ctx.fillRect(0, 0, cssW, cssH);
    ctx.save();
    ctx.globalCompositeOperation = "destination-out";
    ctx.fillRect(rect.x, rect.y, rect.w, rect.h);
    ctx.restore();
  }
  ctx.save();
  ctx.beginPath();
  ctx.rect(rect.x, rect.y, rect.w, rect.h);
  ctx.clip();
  for (const obj of wbActiveObjects()) drawWbObject(ctx, rect, obj.data);
  if (opts.live) {
    // Remote in-flight strokes, each tagged with its author's name at the
    // first point so a live stroke is attributable while it is drawn.
    for (const live of wbLiveStrokes.values()) {
      if (live.page !== wbBoard.activePage || live.points.length === 0) continue;
      drawWbFreehand(ctx, rect, live.tool, live.style, live.points);
      const first = wbScreen(rect, live.points[0] as wbcodec.NormPoint);
      ctx.save();
      ctx.font = "600 12px sans-serif";
      ctx.fillStyle = "rgba(17,24,39,0.85)";
      ctx.fillText(wbAuthorName(live.author), first.x + 8, first.y - 8);
      ctx.restore();
    }
    if (wbDrag?.mode === "freehand") {
      drawWbFreehand(ctx, rect, wbDrag.tool, wbDrag.style, wbDrag.points);
    } else if (wbDrag?.mode === "shape") {
      if (wbDrag.shape === "arrow") {
        drawWbObject(ctx, rect, {
          kind: "arrow",
          style: wbCurrentStyle(),
          start: wbDrag.start,
          end: wbDrag.end,
        });
      } else {
        drawWbObject(ctx, rect, {
          kind: "rect",
          style: wbCurrentStyle(),
          min: { x: Math.min(wbDrag.start.x, wbDrag.end.x), y: Math.min(wbDrag.start.y, wbDrag.end.y) },
          max: { x: Math.max(wbDrag.start.x, wbDrag.end.x), y: Math.max(wbDrag.start.y, wbDrag.end.y) },
        });
      }
    }
  }
  if (opts.lasers) drawWbLasers(ctx, rect);
  ctx.restore();
  ctx.save();
  ctx.strokeStyle = "#d4d4d8";
  ctx.lineWidth = 1;
  ctx.strokeRect(rect.x + 0.5, rect.y + 0.5, rect.w - 1, rect.h - 1);
  ctx.restore();
}

function pruneWbLasers(now: number): void {
  for (const [key, trail] of wbLasers) {
    if (now - trail.lastAt > wbcodec.LASER_FADE_MS) wbLasers.delete(key);
  }
}

/** Drop live strokes whose author went away mid-stroke (5 s orphan TTL). */
function pruneWbLiveStrokes(now: number): void {
  for (const [key, live] of wbLiveStrokes) {
    if (now - live.updatedAt > wbcodec.LIVE_STROKE_TTL_MS) wbLiveStrokes.delete(key);
  }
}

function drawWbLasers(ctx: CanvasRenderingContext2D, rect: wbcodec.ContentRect): void {
  const now = performance.now();
  pruneWbLasers(now);
  for (const trail of wbLasers.values()) {
    if (trail.page !== wbBoard.activePage || trail.points.length === 0) continue;
    const alpha = Math.max(0, 1 - (now - trail.lastAt) / wbcodec.LASER_FADE_MS);
    if (alpha <= 0) continue;
    ctx.save();
    ctx.globalAlpha = alpha;
    ctx.strokeStyle = "#e11d48";
    ctx.fillStyle = "#e11d48";
    ctx.lineWidth = 3;
    ctx.lineCap = "round";
    ctx.lineJoin = "round";
    ctx.beginPath();
    trail.points.forEach((pt, i) => {
      const sx = rect.x + (pt.x / 65535) * rect.w;
      const sy = rect.y + (pt.y / 65535) * rect.h;
      if (i === 0) ctx.moveTo(sx, sy);
      else ctx.lineTo(sx, sy);
    });
    ctx.stroke();
    const head = trail.points[trail.points.length - 1] as { x: number; y: number };
    ctx.beginPath();
    ctx.arc(rect.x + (head.x / 65535) * rect.w, rect.y + (head.y / 65535) * rect.h, 5, 0, Math.PI * 2);
    ctx.fill();
    ctx.restore();
  }
}

function drawWbStaticBase(
  ctx: CanvasRenderingContext2D,
  cssW: number,
  cssH: number,
  rect: wbcodec.ContentRect,
): void {
  ctx.fillStyle = "rgba(9, 9, 11, 0.14)";
  ctx.fillRect(0, 0, cssW, cssH);
  ctx.save();
  ctx.globalCompositeOperation = "destination-out";
  ctx.fillRect(rect.x, rect.y, rect.w, rect.h);
  ctx.restore();
  ctx.save();
  ctx.beginPath();
  ctx.rect(rect.x, rect.y, rect.w, rect.h);
  ctx.clip();
  for (const obj of wbActiveObjects()) drawWbObject(ctx, rect, obj.data);
  ctx.restore();
}

/** Remote live strokes (with author name) and the local in-progress drag. */
function drawWbLiveLayer(ctx: CanvasRenderingContext2D, rect: wbcodec.ContentRect): void {
  for (const live of wbLiveStrokes.values()) {
    if (live.page !== wbBoard.activePage || live.points.length === 0) continue;
    drawWbFreehand(ctx, rect, live.tool, live.style, live.points);
    const first = wbScreen(rect, live.points[0] as wbcodec.NormPoint);
    ctx.save();
    ctx.font = "600 12px sans-serif";
    ctx.fillStyle = "rgba(17,24,39,0.85)";
    ctx.fillText(wbAuthorName(live.author), first.x + 8, first.y - 8);
    ctx.restore();
  }
  if (wbDrag?.mode === "freehand") {
    drawWbFreehand(ctx, rect, wbDrag.tool, wbDrag.style, wbDrag.points);
  } else if (wbDrag?.mode === "shape") {
    if (wbDrag.shape === "arrow") {
      drawWbObject(ctx, rect, {
        kind: "arrow",
        style: wbCurrentStyle(),
        start: wbDrag.start,
        end: wbDrag.end,
      });
    } else {
      drawWbObject(ctx, rect, {
        kind: "rect",
        style: wbCurrentStyle(),
        min: { x: Math.min(wbDrag.start.x, wbDrag.end.x), y: Math.min(wbDrag.start.y, wbDrag.end.y) },
        max: { x: Math.max(wbDrag.start.x, wbDrag.end.x), y: Math.max(wbDrag.start.y, wbDrag.end.y) },
      });
    }
  }
}

function sizeWbCanvas(): void {
  const wrap = document.getElementById("wb-canvas-wrap");
  const canvas = document.getElementById("wb-canvas") as HTMLCanvasElement | null;
  if (!wrap || !canvas) return;
  const cw = wrap.clientWidth;
  const ch = wrap.clientHeight;
  if (!cw || !ch) return;
  const dpr = canvasDpr();
  const pw = Math.max(1, Math.round(cw * dpr));
  const ph = Math.max(1, Math.round(ch * dpr));
  let sizeChanged = false;
  if (canvas.width !== pw) {
    canvas.width = pw;
    sizeChanged = true;
  }
  if (canvas.height !== ph) {
    canvas.height = ph;
    sizeChanged = true;
  }
  const rect = wbcodec.fitContain(cw, ch);
  const geomChanged =
    wbCssW !== cw ||
    wbCssH !== ch ||
    wbRect.x !== rect.x ||
    wbRect.y !== rect.y ||
    wbRect.w !== rect.w ||
    wbRect.h !== rect.h;
  wbCssW = cw;
  wbCssH = ch;
  wbRect = rect;
  if (sizeChanged || geomChanged) {
    wbStaticDirty = true;
    wbStaticMaxZ = null;
    wbDirty = true;
    scheduleOrPaint();
  }
}

/** Mark the whiteboard dirty; the rAF loop paints it (coalesced per frame). */
function renderWb(): void {
  wbDirty = true;
  scheduleOrPaint();
}

/** Draw the whiteboard now (pointerup / commit flush, or the rAF loop tick). */
function renderWbNow(): void {
  wbDirty = false;
  const canvas = document.getElementById("wb-canvas") as HTMLCanvasElement | null;
  if (!canvas || canvas.width === 0 || wbCssW === 0) return;
  const ctx = canvas.getContext("2d");
  if (!ctx) return;
  const dpr = canvasDpr();
  if (!wbStatic) wbStatic = document.createElement("canvas");
  if (wbStatic.width !== canvas.width || wbStatic.height !== canvas.height) {
    wbStatic.width = canvas.width;
    wbStatic.height = canvas.height;
    wbStaticDirty = true;
    wbStaticMaxZ = null;
  }
  if (wbStaticDirty) {
    const sctx = wbStatic.getContext("2d");
    if (!sctx) return;
    sctx.setTransform(1, 0, 0, 1, 0, 0);
    sctx.clearRect(0, 0, wbStatic.width, wbStatic.height);
    sctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    drawWbStaticBase(sctx, wbCssW, wbCssH, wbRect);
    sctx.setTransform(1, 0, 0, 1, 0, 0);
    const drawn = wbActiveObjects();
    wbStaticMaxZ =
      drawn.length > 0 ? (drawn[drawn.length - 1] as wbcodec.CommittedObject).zOrder : null;
    wbStaticDirty = false;
  }
  // Committed layer: blit the cached static surface 1:1 in device pixels.
  ctx.setTransform(1, 0, 0, 1, 0, 0);
  ctx.clearRect(0, 0, canvas.width, canvas.height);
  ctx.drawImage(wbStatic, 0, 0);
  // Live layer: only in-progress strokes, drag preview and fading lasers.
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.save();
  ctx.beginPath();
  ctx.rect(wbRect.x, wbRect.y, wbRect.w, wbRect.h);
  ctx.clip();
  drawWbLiveLayer(ctx, wbRect);
  drawWbLasers(ctx, wbRect);
  ctx.restore();
  ctx.save();
  ctx.strokeStyle = "#d4d4d8";
  ctx.lineWidth = 1;
  ctx.strokeRect(wbRect.x + 0.5, wbRect.y + 0.5, wbRect.w - 1, wbRect.h - 1);
  ctx.restore();
  ctx.setTransform(1, 0, 0, 1, 0, 0);
}

/** Synchronous flush for a commit (pointerup/cancel): never waits for a rAF. */
function flushWbNow(): void {
  renderWbNow();
}

function wbAnimating(now: number): boolean {
  for (const trail of wbLasers.values()) {
    if (trail.page === wbBoard.activePage && now - trail.lastAt <= wbcodec.LASER_FADE_MS) return true;
  }
  for (const live of wbLiveStrokes.values()) {
    if (live.page === wbBoard.activePage && now - live.updatedAt <= wbcodec.LIVE_STROKE_TTL_MS) {
      return true;
    }
  }
  // An in-progress drag repaints only when it is marked dirty by a pointer
  // event or commit, so it does not keep the rAF loop alive by itself.
  return false;
}

/** The annotation layer's own animation predicate (decoupled from the board). */
function annAnimating(now: number): boolean {
  for (const trail of annLasers.values()) {
    if (now - trail.lastAt <= wbcodec.LASER_FADE_MS) return true;
  }
  for (const live of annLive.values()) {
    if (now - live.updatedAt <= wbcodec.LIVE_STROKE_TTL_MS) return true;
  }
  for (const tag of annTags.values()) {
    if (tag.expiresAt > now) return true;
  }
  // A drag is dirty-driven: pointermove marks it dirty and pointerup flushes.
  return false;
}

/** Schedule one rAF tick; the tick paints only dirty/animating canvases. */
function scheduleOrPaint(): void {
  if (wbAnimId !== null) return;
  wbAnimId = requestAnimationFrame(orPaintTick);
}

function orPaintTick(): void {
  wbAnimId = null;
  const now = performance.now();
  const wbActive = wbAnimating(now);
  const annActive = annAnimating(now);
  pruneWbLasers(now);
  pruneWbLiveStrokes(now);
  pruneAnnLasers(now);
  pruneAnnLiveStrokes(now);
  pruneAnnTags(now);
  if (wbDirty || wbActive) renderWbNow();
  if (annDirty || annActive) renderAnnNow();
  const after = performance.now();
  if (wbAnimating(after) || annAnimating(after)) scheduleOrPaint();
}

/** The idle loop is off: rAF runs only while something is dirty or animating. */
function ensureWbAnim(): void {
  scheduleOrPaint();
}

/* -- local drawing -------------------------------------------------------------- */

function wbCurrentStyle(): wbcodec.StrokeStyle {
  return { colorRgba: WB_COLORS[wbColorIdx] as number, widthBp: wbWidthBp };
}

function wbCurrentFreehandStyle(tool: wbcodec.FreehandTool): wbcodec.StrokeStyle {
  const base = wbCurrentStyle();
  if (tool === wbcodec.TOOL.highlighter) {
    return { colorRgba: base.colorRgba, widthBp: Math.min(wbcodec.MAX_STYLE_WIDTH_BP, base.widthBp * 2) };
  }
  return base;
}

/** Optimistic commits awaiting their echo, with their rollback timers. */
const wbPending = new Map<string, number>();
/** How long an optimistic commit may wait for its echo before rollback. */
const WB_PENDING_TTL_MS = 2000;
/** Cap on pending commits (flat memory under any sender behaviour). */
const WB_PENDING_MAX = 64;
/** Cap on each undo/redo stack, like the Rust core's 100 per page. */
const WB_HISTORY_MAX = 100;

/* -- paced reliable whiteboard outbound (mirrors the SFU bucket) ------------ */
// The SFU allows reliable whiteboard ops (commit, erase, clear, board control)
// at 20/s with a burst of 10 (whiteboard.rs WbPeerLimiters::rel). Sending
// faster drops them silently until the 2 s echo rollback. Pace locally at
// 20/s with a smaller burst of 8 so timer jitter always stays under the SFU.
type CanvasPlane = "wb" | "ann";
interface WbQueuedCommit {
  plane: CanvasPlane;
  key: string;
  obj: wbcodec.CommittedObject;
  recordUndo: boolean;
  /** Annotation share session the commit belongs to (null for whiteboard). */
  session: number | null;
}
interface WbQueuedWrite {
  label: wbcodec.CanvasChannel;
  bytes: Uint8Array;
  type: string;
  plane: CanvasPlane | null;
  session: number | null;
  commit: WbQueuedCommit | null;
  onSent: (() => void) | null;
  onFail: (() => void) | null;
  failed: boolean;
}

const WB_OUTBOUND_RATE_PER_SEC = 20;
const WB_OUTBOUND_BURST = 8;
const WB_OUTBOUND_TOKEN_MS = 1000 / WB_OUTBOUND_RATE_PER_SEC;
const WB_OUTBOUND_MAX = 1000;
let wbOutbound: WbQueuedWrite[] = [];
let wbOutboundTokens = WB_OUTBOUND_BURST;
let wbOutboundLastRefill = 0;
let wbOutboundTimer: number | null = null;

function wbRefillOutbound(now: number): void {
  if (wbOutboundLastRefill === 0) {
    wbOutboundLastRefill = now;
    return;
  }
  const elapsed = now - wbOutboundLastRefill;
  if (elapsed <= 0) return;
  wbOutboundTokens = Math.min(
    WB_OUTBOUND_BURST,
    wbOutboundTokens + (elapsed * WB_OUTBOUND_RATE_PER_SEC) / 1000,
  );
  wbOutboundLastRefill = now;
}

function wbArmOutboundTimer(minWait = 0): void {
  if (wbOutboundTimer !== null || wbOutbound.length === 0) return;
  const need = Math.max(0, 1 - wbOutboundTokens);
  const wait = Math.max(1, minWait, Math.ceil(need * WB_OUTBOUND_TOKEN_MS));
  wbOutboundTimer = window.setTimeout(() => {
    wbOutboundTimer = null;
    wbFlushOutbound();
  }, wait);
}

/** Flush as many queued writes as the bucket allows, then arm one timer. */
function wbFlushOutbound(): void {
  if (wbOutboundTimer !== null) {
    window.clearTimeout(wbOutboundTimer);
    wbOutboundTimer = null;
  }
  if (wbOutbound.length === 0) return;
  wbRefillOutbound(performance.now());
  while (wbOutbound.length > 0 && wbOutboundTokens >= 1) {
    const item = wbOutbound[0] as WbQueuedWrite;
    const ok = wbWriteCanvasBytes(item.label, item.bytes);
    wbOutbound.shift();
    if (!ok) {
      item.failed = true;
      item.onFail?.();
      // Back off one token interval: a transport that refused once must not
      // cascade-drop the whole FIFO in a synchronous loop.
      wbArmOutboundTimer(WB_OUTBOUND_TOKEN_MS);
      return;
    }
    wbOutboundTokens -= 1;
    item.onSent?.();
    // A successful write proves the or-rel transport is usable again: retry
    // any rollback resync that failed earlier.
    wbTryPendingResync();
    annTryPendingResync();
  }
  if (wbOutbound.length > 0) wbArmOutboundTimer();
}

/** Queue one canvas reliable write on the paced FIFO. True when accepted. */
function wbQueueReliable(
  msg: wbcodec.CanvasMsg,
  opts: {
    plane?: CanvasPlane;
    session?: number | null;
    commit?: WbQueuedCommit;
    onSent?: () => void;
    onFail?: () => void;
  } = {},
): boolean {
  const bytes = wbEncodeCanvas(msg);
  if (!bytes) {
    opts.onFail?.();
    return false;
  }
  const entry: WbQueuedWrite = {
    label: "or-rel",
    bytes,
    type: msg.type,
    plane: opts.plane ?? opts.commit?.plane ?? null,
    session: opts.session ?? opts.commit?.session ?? null,
    commit: opts.commit ?? null,
    onSent: opts.onSent ?? null,
    onFail: opts.onFail ?? null,
    failed: false,
  };
  if (wbOutbound.length >= WB_OUTBOUND_MAX) {
    const dropped = wbOutbound.shift() as WbQueuedWrite;
    dropped.failed = true;
    dropped.onFail?.();
  }
  wbOutbound.push(entry);
  if (entry.commit) {
    if (entry.commit.plane === "wb") wbRenumberOutstanding();
    else annRenumberOutstanding();
  }
  wbFlushOutbound();
  return !entry.failed;
}

/** Commits for one plane still sitting in the paced FIFO (not yet sent). */
function wbQueuedCommits(plane: CanvasPlane): WbQueuedCommit[] {
  const list: WbQueuedCommit[] = [];
  for (const item of wbOutbound) {
    if (item.commit && item.commit.plane === plane) list.push(item.commit);
  }
  return list;
}

/** Drop queued annotation-scoped writes from a stopped/old share session. */
function wbDropStaleAnnOutbound(active: boolean, session: number): void {
  for (let i = wbOutbound.length - 1; i >= 0; i--) {
    const item = wbOutbound[i] as WbQueuedWrite;
    if (item.plane !== "ann") continue;
    if (!active || item.session !== session) {
      item.failed = true;
      wbOutbound.splice(i, 1);
    }
  }
  if (wbOutbound.length === 0 && wbOutboundTimer !== null) {
    window.clearTimeout(wbOutboundTimer);
    wbOutboundTimer = null;
  }
}

/**
 * Drop every queued write and pending echo timer (board reset, leave,
 * breakout transition, socket close). With `rollback`, queued and pending
 * optimistic objects are removed and the committed scene is rebuilt once.
 */
function wbAbortOutbound(rollback: boolean): void {
  wbEpoch += 1;
  annEpoch += 1;
  wbResyncPending = false;
  annResyncPending = false;
  wbClearResyncRetry();
  annClearResyncRetry();
  if (wbOutboundTimer !== null) {
    window.clearTimeout(wbOutboundTimer);
    wbOutboundTimer = null;
  }
  const queued = wbOutbound;
  wbOutbound = [];
  for (const item of queued) {
    item.failed = true;
    if (rollback && item.commit) {
      if (item.commit.plane === "wb") wbObjects.delete(item.commit.key);
      else annObjects.delete(item.commit.key);
    }
  }
  for (const [key, timer] of wbPending) {
    window.clearTimeout(timer);
    if (rollback) wbObjects.delete(key);
  }
  wbPending.clear();
  for (const [key, timer] of annPending) {
    window.clearTimeout(timer);
    if (rollback) annObjects.delete(key);
  }
  annPending.clear();
  wbAckZ = 0n;
  wbLocalZ = 0n;
  annAckZ = 0n;
  annLocalZ = 0n;
  wbOutboundTokens = WB_OUTBOUND_BURST;
  wbOutboundLastRefill = 0;
  if (rollback) {
    paintWbChrome();
    wbInvalidateCommitted();
    renderWb();
    paintAnnChrome();
    annInvalidateObjects();
    renderAnn();
  }
}

/** Watch one optimistic object: at the deadline it is removed and a resync
 * is requested, so a silently rejected commit cannot linger as a ghost. */
function wbTrackPending(key: string): void {
  if (wbPending.size >= WB_PENDING_MAX) {
    const oldest = wbPending.entries().next().value as [string, number];
    window.clearTimeout(oldest[1]);
    wbPending.delete(oldest[0]);
  }
  const timer = window.setTimeout(() => {
    if (!wbPending.has(key)) return;
    wbPending.delete(key);
    wbObjects.delete(key);
    wbRenumberOutstanding();
    wbRequestResync();
    paintWbChrome();
    wbInvalidateCommitted();
    renderWb();
  }, WB_PENDING_TTL_MS);
  wbPending.set(key, timer);
}

/** The echo arrived: stop the rollback timer. */
function wbConfirmPending(key: string): void {
  const timer = wbPending.get(key);
  if (timer === undefined) return;
  window.clearTimeout(timer);
  wbPending.delete(key);
}

/** Send one committed object and show it at once; the broadcast reconciles z.
 * The reliable write is paced on the outbound FIFO; the 2 s echo rollback
 * timer only starts when the bytes actually reach the data channel. */
function wbCommitObject(data: wbcodec.CanvasObjectData, seq: number, page: number, recordUndo: boolean): void {
  if (!wbBoard.open || !wbCanDraw()) return;
  wbEpoch += 1;
  const obj: wbcodec.CommittedObject = {
    author: wbMe(),
    localSeq: seq,
    zOrder: wbLocalZ,
    page,
    data,
  };
  wbLocalZ += 1n;
  const key = wbcodec.objectKey(obj.author, obj.localSeq);
  wbObjects.set(key, obj);
  if (recordUndo) {
    wbUndoStack.push({ kind: "commit", obj });
    if (wbUndoStack.length > WB_HISTORY_MAX) wbUndoStack.shift();
    wbRedoStack = [];
  }
  paintWbChrome();
  wbOnObjectAdded(obj);
  renderWb();
  wbQueueReliable(
    { type: "objectCommit", scope: wbcodec.pageScope(page), localSeq: seq, data },
    {
      commit: { plane: "wb", key, obj, recordUndo, session: null },
      onSent: () => wbTrackPending(key),
      onFail: () => {
        if (wbObjects.get(key) !== obj) return;
        wbObjects.delete(key);
        wbRenumberOutstanding();
        wbRequestResyncNow();
        paintWbChrome();
        wbInvalidateCommitted();
        renderWb();
      },
    },
  );
}

function wbFlushDelta(drag: Extract<WbDrag, { mode: "freehand" }>): void {
  while (drag.pending.length > 0) {
    const chunk = drag.pending.splice(0, wbcodec.MAX_DELTA_POINTS);
    wbSend("or-rt", {
      type: "strokeDelta",
      scope: wbcodec.pageScope(drag.page),
      localSeq: drag.seq,
      tool: drag.tool,
      style: drag.style,
      isStart: drag.isStartPending,
      points: chunk,
    });
    drag.isStartPending = false;
  }
  drag.lastFlush = performance.now();
}

function wbFinishFreehand(drag: Extract<WbDrag, { mode: "freehand" }>): void {
  wbFlushDelta(drag);
  const simplified = wbcodec.simplifyCommit(drag.points);
  if (simplified.length === 0) return;
  wbCommitObject(
    { kind: "freehand", tool: drag.tool, style: drag.style, points: simplified },
    drag.seq,
    drag.page,
    true,
  );
}

function wbEraseAt(p: wbcodec.NormPoint): void {
  if (!wbCanDraw()) return;
  const desc = [...wbActiveObjects()].reverse();
  const hit = wbcodec.hitTestObject(desc, p, WB_ERASER_RADIUS);
  if (!hit) return;
  const key = wbcodec.objectKey(hit.author, hit.localSeq);
  const undoEntry: WbHistory | null = hit.author === wbMe() ? { kind: "erase", obj: hit } : null;
  const redoBefore = wbRedoStack;
  let epochAtEnqueue = -1;
  const sent = wbQueueReliable(
    {
      type: "objectErase",
      scope: wbcodec.pageScope(hit.page),
      targetAuthor: hit.author,
      targetSeq: hit.localSeq,
    },
    {
      onFail: () => {
        if (epochAtEnqueue >= 0 && wbEpoch === epochAtEnqueue) {
          if (!wbObjects.has(key)) wbObjects.set(key, hit);
          wbRenumberOutstanding();
          if (undoEntry) wbRemoveUndoEntry(undoEntry);
          if (redoBefore.length > 0 && wbRedoStack.length === 0) wbRedoStack = redoBefore;
          paintWbChrome();
          wbInvalidateCommitted();
          renderWb();
        }
        wbRequestResyncNow();
      },
    },
  );
  // A local erase without a wire erase would diverge until the next snapshot.
  if (!sent) return;
  wbEpoch += 1;
  wbObjects.delete(key);
  if (undoEntry) {
    wbUndoStack.push(undoEntry);
    wbRedoStack = [];
    paintWbChrome();
  }
  wbRenumberOutstanding();
  wbInvalidateCommitted();
  epochAtEnqueue = wbEpoch;
  renderWb();
}

/** Remove one specific undo entry (rollback of a failed optimistic action). */
function wbRemoveUndoEntry(entry: WbHistory): void {
  const idx = wbUndoStack.indexOf(entry);
  if (idx >= 0) wbUndoStack.splice(idx, 1);
}

function wbPointerNorm(event: PointerEvent): wbcodec.NormPoint | null {
  const canvas = byId<HTMLCanvasElement>("wb-canvas");
  const box = canvas.getBoundingClientRect();
  return wbcodec.screenToNorm(wbRect, event.clientX - box.left, event.clientY - box.top);
}

/** Distance between two normalised points in surface CSS pixels. */
function wbCssDistance(a: wbcodec.NormPoint, b: wbcodec.NormPoint): number {
  return Math.hypot((b.x - a.x) * wbRect.w, (b.y - a.y) * wbRect.h);
}

function wbSendLaser(page: number, x: number, y: number): void {
  wbSend("or-rt", { type: "laserMove", scope: wbcodec.pageScope(page), x, y });
  const at = performance.now();
  const key = wbMe().toString();
  let trail = wbLasers.get(key);
  if (!trail) {
    trail = { sender: wbMe(), page, points: [], lastAt: at, lastSeq: 0 };
    wbLasers.set(key, trail);
  }
  trail.page = page;
  trail.lastAt = at;
  trail.points.push({ x, y, at });
  if (trail.points.length > wbcodec.LASER_TRAIL_POINTS) {
    trail.points.splice(0, trail.points.length - wbcodec.LASER_TRAIL_POINTS);
  }
  ensureWbAnim();
}

function onWbPointerDown(event: PointerEvent): void {
  try {
    byId<HTMLCanvasElement>("wb-canvas").setPointerCapture(event.pointerId);
  } catch {
    /* capture is a nicety; the drag still tracks moves over the canvas */
  }
  if (wbTool === "laser") {
    const p = wbPointerNorm(event);
    if (p) wbSendLaser(wbBoard.activePage, p.x, p.y);
    return;
  }
  if (!wbCanDraw()) {
    flashMessage(t("wb.drawDenied"), "warn");
    return;
  }
  const p = wbPointerNorm(event);
  if (!p) return;
  if (wbTool === "text") {
    openWbTextEditor(p);
    return;
  }
  if (wbTool === "eraser") {
    wbErasing = true;
    wbEraseAt(p);
    return;
  }
  if (wbTool === "pen" || wbTool === "highlighter") {
    const seq = ++wbMySeq;
    const tool: wbcodec.FreehandTool = wbTool === "pen" ? wbcodec.TOOL.pen : wbcodec.TOOL.highlighter;
    wbDrag = {
      mode: "freehand",
      seq,
      tool,
      style: wbCurrentFreehandStyle(tool),
      page: wbBoard.activePage,
      points: [p],
      pending: [p],
      isStartPending: true,
      lastFlush: 0,
    };
    wbFlushDelta(wbDrag);
    ensureWbAnim();
    renderWb();
    return;
  }
  // arrow | rect
  wbDrag = { mode: "shape", shape: wbTool, page: wbBoard.activePage, start: p, end: p };
  ensureWbAnim();
  renderWb();
}

function onWbPointerMove(event: PointerEvent): void {
  if (wbTool === "laser" && !wbDrag) {
    const p = wbPointerNorm(event);
    if (p) wbSendLaser(wbBoard.activePage, p.x, p.y);
    return;
  }
  const p = wbPointerNorm(event);
  if (!p) return;
  if (wbErasing && wbTool === "eraser") {
    wbEraseAt(p);
    return;
  }
  if (!wbDrag) return;
  if (wbDrag.mode === "freehand") {
    const last = wbDrag.points[wbDrag.points.length - 1] as wbcodec.NormPoint;
    // 2 CSS px distance decimation: never repaint per event, never drop the
    // first point, and pointerup always appends the final moved point.
    if (wbCssDistance(last, p) < 2) return;
    wbDrag.points.push(p);
    wbDrag.pending.push(p);
    if (performance.now() - wbDrag.lastFlush >= WB_SEND_INTERVAL_MS) wbFlushDelta(wbDrag);
    renderWb();
    return;
  }
  wbDrag.end = p;
  renderWb();
}

function onWbPointerUp(event?: PointerEvent): void {
  wbErasing = false;
  if (!wbDrag) return;
  const drag = wbDrag;
  wbDrag = null;
  if (drag.mode === "freehand") {
    // Commit the final moved sample synchronously even if down/move/up all
    // landed inside one frame.
    if (event) {
      const p = wbPointerNorm(event);
      if (p) {
        const last = drag.points[drag.points.length - 1] as wbcodec.NormPoint;
        if (wbCssDistance(last, p) > 0.01) {
          drag.points.push(p);
          drag.pending.push(p);
        }
      }
    }
    wbFinishFreehand(drag);
    flushWbNow();
    return;
  }
  if (drag.start.x === drag.end.x && drag.start.y === drag.end.y) {
    flushWbNow();
    return;
  }
  const style = wbCurrentStyle();
  const seq = ++wbMySeq;
  if (drag.shape === "arrow") {
    wbCommitObject({ kind: "arrow", style, start: drag.start, end: drag.end }, seq, drag.page, true);
  } else {
    wbCommitObject(
      {
        kind: "rect",
        style,
        min: { x: Math.min(drag.start.x, drag.end.x), y: Math.min(drag.start.y, drag.end.y) },
        max: { x: Math.max(drag.start.x, drag.end.x), y: Math.max(drag.start.y, drag.end.y) },
      },
      seq,
      drag.page,
      true,
    );
  }
  flushWbNow();
}

/* -- text tool ------------------------------------------------------------------- */

/** Strip anything the wire refuses (controls other than newline), then cap bytes. */
function wbSanitizeText(raw: string): string {
  let out = "";
  for (const ch of raw) {
    const cp = ch.codePointAt(0) as number;
    const control = cp < 0x20 || (cp >= 0x7f && cp <= 0x9f);
    if (!control) out += ch;
  }
  const encoder = new TextEncoder();
  let bytes = encoder.encode(out);
  while (bytes.length > wbcodec.MAX_TEXT_BYTES) {
    out = out.slice(0, -1);
    bytes = encoder.encode(out);
  }
  return out;
}

function openWbTextEditor(p: wbcodec.NormPoint): void {
  wbTextAt = p;
  const input = byId<HTMLInputElement>("wb-text-input");
  const wrap = byId("wb-canvas-wrap");
  const f = wbcodec.normFloat(p);
  const left = wbRect.x + f.x * wbRect.w;
  const top = wbRect.y + f.y * wbRect.h;
  input.style.left = `${Math.max(0, Math.min(left, Math.max(0, wrap.clientWidth - 252)))}px`;
  input.style.top = `${Math.max(0, Math.min(top, Math.max(0, wrap.clientHeight - 44)))}px`;
  input.value = "";
  input.hidden = false;
  input.focus();
}

function cancelWbTextEditor(): void {
  closeWbTextEditor(false);
}

function closeWbTextEditor(commit: boolean): void {
  const at = wbTextAt;
  if (!at) return;
  const input = byId<HTMLInputElement>("wb-text-input");
  const value = input.value;
  input.hidden = true;
  input.value = "";
  wbTextAt = null;
  if (!commit) return;
  const text = wbSanitizeText(value);
  if (text.trim().length === 0) return;
  const seq = ++wbMySeq;
  wbCommitObject(
    {
      kind: "text",
      colorRgba: WB_COLORS[wbColorIdx] as number,
      fontSizeBp: 200,
      pos: at,
      text,
    },
    seq,
    wbBoard.activePage,
    true,
  );
}

/* -- undo / redo / clear / pages --------------------------------------------------- */

/** Re-send one of my objects under a fresh sequence (the inverse of an
 * erase). Returns the object as re-inserted, so the history entry can point
 * at the new id instead of a dead one. */
function wbRecommit(obj: wbcodec.CommittedObject): wbcodec.CommittedObject {
  wbEpoch += 1;
  const fresh: wbcodec.CommittedObject = {
    ...obj,
    localSeq: ++wbMySeq,
    zOrder: wbLocalZ,
  };
  wbLocalZ += 1n;
  const key = wbcodec.objectKey(fresh.author, fresh.localSeq);
  wbObjects.set(key, fresh);
  wbOnObjectAdded(fresh);
  renderWb();
  wbQueueReliable(
    {
      type: "objectCommit",
      scope: wbcodec.pageScope(fresh.page),
      localSeq: fresh.localSeq,
      data: fresh.data,
    },
    {
      commit: { plane: "wb", key, obj: fresh, recordUndo: false, session: null },
      onSent: () => wbTrackPending(key),
      onFail: () => {
        if (wbObjects.get(key) !== fresh) return;
        wbObjects.delete(key);
        wbRenumberOutstanding();
        wbRequestResyncNow();
        paintWbChrome();
        wbInvalidateCommitted();
        renderWb();
      },
    },
  );
  return fresh;
}

/** Erase one of my objects by identity (the inverse of a commit). */
function wbEraseObject(obj: wbcodec.CommittedObject): void {
  if (!wbBoard.open || !wbCanDraw()) return;
  const key = wbcodec.objectKey(obj.author, obj.localSeq);
  let epochAtEnqueue = -1;
  const sent = wbQueueReliable(
    {
      type: "objectErase",
      scope: wbcodec.pageScope(obj.page),
      targetAuthor: obj.author,
      targetSeq: obj.localSeq,
    },
    {
      onFail: () => {
        if (epochAtEnqueue >= 0 && wbEpoch === epochAtEnqueue) {
          if (!wbObjects.has(key)) wbObjects.set(key, obj);
          wbRenumberOutstanding();
          paintWbChrome();
          wbInvalidateCommitted();
          renderWb();
        }
        wbRequestResyncNow();
      },
    },
  );
  if (!sent) return;
  wbEpoch += 1;
  wbObjects.delete(key);
  wbRenumberOutstanding();
  wbInvalidateCommitted();
  epochAtEnqueue = wbEpoch;
}

/** Whether one of my objects is still on the board. */
function wbObjectLive(obj: wbcodec.CommittedObject): boolean {
  return wbObjects.has(wbcodec.objectKey(obj.author, obj.localSeq));
}

function wbUndo(): void {
  if (!wbPanelOpen || !wbCanDraw()) return;
  wbEpoch += 1;
  while (wbUndoStack.length > 0) {
    const entry = wbUndoStack.pop() as WbHistory;
    if (entry.kind === "commit") {
      // A stale entry (erased by someone else, or cleared) is dropped
      // without reaching redo: redo would resurrect an object the board no
      // longer has.
      if (!wbObjectLive(entry.obj)) continue;
      wbEraseObject(entry.obj);
    } else if (entry.kind === "erase") {
      if (!wbObjectLive(entry.obj)) entry.obj = wbRecommit(entry.obj);
    } else {
      entry.objs = entry.objs.map((obj) => (wbObjectLive(obj) ? obj : wbRecommit(obj)));
  }
  wbRedoStack.push(entry);
    if (wbRedoStack.length > WB_HISTORY_MAX) wbRedoStack.shift();
    break;
  }
  paintWbChrome();
  renderWb();
}

function wbRedo(): void {
  if (!wbPanelOpen || !wbCanDraw()) return;
  wbEpoch += 1;
  while (wbRedoStack.length > 0) {
    const entry = wbRedoStack.pop() as WbHistory;
    if (entry.kind === "commit") {
      if (wbObjectLive(entry.obj)) continue;
      entry.obj = wbRecommit(entry.obj);
    } else if (entry.kind === "erase") {
      if (!wbObjectLive(entry.obj)) continue;
      wbEraseObject(entry.obj);
    } else {
      for (const obj of entry.objs) if (wbObjectLive(obj)) wbEraseObject(obj);
  }
  wbUndoStack.push(entry);
    if (wbUndoStack.length > WB_HISTORY_MAX) wbUndoStack.shift();
    break;
  }
  paintWbChrome();
  renderWb();
}

function wbClearMine(): void {
  if (!wbBoard.open || !wbCanDraw()) {
    flashMessage(t("wb.drawDenied"), "warn");
    return;
  }
  const page = wbBoard.activePage;
  const mine = [...wbObjects.values()].filter((obj) => obj.page === page && obj.author === wbMe());
  const undoEntry: WbHistory | null = mine.length > 0 ? { kind: "clearMine", page, objs: mine } : null;
  const redoBefore = wbRedoStack;
  let epochAtEnqueue = -1;
  if (
    !wbQueueReliable(
      { type: "boardClear", scope: wbcodec.pageScope(page), clearMode: wbcodec.CLEAR_MINE },
      {
        onFail: () => {
          if (epochAtEnqueue >= 0 && wbEpoch === epochAtEnqueue) {
            for (const obj of mine) {
              const key = wbcodec.objectKey(obj.author, obj.localSeq);
              if (!wbObjects.has(key)) wbObjects.set(key, obj);
            }
            wbRenumberOutstanding();
            if (undoEntry) wbRemoveUndoEntry(undoEntry);
            if (redoBefore.length > 0 && wbRedoStack.length === 0) wbRedoStack = redoBefore;
            paintWbChrome();
            wbInvalidateCommitted();
            renderWb();
          }
          wbRequestResyncNow();
        },
      },
    )
  ) {
    return;
  }
  wbEpoch += 1;
  for (const obj of mine) wbObjects.delete(wbcodec.objectKey(obj.author, obj.localSeq));
  if (undoEntry) {
    wbUndoStack.push(undoEntry);
    wbRedoStack = [];
  }
  wbRenumberOutstanding();
  wbInvalidateCommitted();
  epochAtEnqueue = wbEpoch;
  paintWbChrome();
  renderWb();
}

function wbClearPage(): void {
  if (!wbBoard.open || !wbCanDraw()) {
    flashMessage(t("wb.drawDenied"), "warn");
    return;
  }
  const page = wbBoard.activePage;
  const removed: wbcodec.CommittedObject[] = [];
  for (const obj of wbObjects.values()) {
    if (obj.page === page) removed.push(obj);
  }
  const redoBefore = wbRedoStack;
  let epochAtEnqueue = -1;
  if (
    !wbQueueReliable(
      { type: "boardClear", scope: wbcodec.pageScope(page), clearMode: wbcodec.CLEAR_PAGE },
      {
        onFail: () => {
          if (epochAtEnqueue >= 0 && wbEpoch === epochAtEnqueue) {
            for (const obj of removed) {
              const key = wbcodec.objectKey(obj.author, obj.localSeq);
              if (!wbObjects.has(key)) wbObjects.set(key, obj);
            }
            wbRenumberOutstanding();
            if (redoBefore.length > 0 && wbRedoStack.length === 0) wbRedoStack = redoBefore;
            paintWbChrome();
            wbInvalidateCommitted();
            renderWb();
          }
          wbRequestResyncNow();
        },
      },
    )
  ) {
    return;
  }
  wbEpoch += 1;
  for (const [key, obj] of wbObjects) {
    if (obj.page === page) wbObjects.delete(key);
  }
  // No undo entry: clearing a page removes other authors' objects, and undo
  // is per-author own-objects only - there is nothing of mine to restore
  // under their identities.
  wbRedoStack = [];
  wbRenumberOutstanding();
  wbInvalidateCommitted();
  epochAtEnqueue = wbEpoch;
  paintWbChrome();
  renderWb();
}

function wbAddPage(): void {
  if (!wbBoard.open || !wbCanDraw()) return;
  if (wbBoard.pageCount >= wbcodec.MAX_WHITEBOARD_PAGES) return;
  wbSendControl({ kind: "addPage" });
}

function wbSelectPage(page: number): void {
  if (page < 0 || page >= wbBoard.pageCount || page >= wbcodec.MAX_WHITEBOARD_PAGES) return;
  if (page === wbBoard.activePage) return;
  wbSendControl({ kind: "selectPage", page });
}

/* -- export ------------------------------------------------------------------------- */

/** Render the active page alone (no lasers, no live strokes) at 1920x1080. */
function wbExportCanvas(): HTMLCanvasElement | null {
  const off = document.createElement("canvas");
  off.width = 1920;
  off.height = 1080;
  const ctx = off.getContext("2d");
  if (!ctx) return null;
  drawWbBoard(ctx, 1920, 1080, { x: 0, y: 0, w: 1920, h: 1080 }, { live: false, lasers: false, paper: true });
  return off;
}

async function wbDownloadPng(): Promise<void> {
  const off = wbExportCanvas();
  if (!off) return;
  const blob = await new Promise<Blob | null>((resolve) => off.toBlob(resolve, "image/png"));
  if (!blob) return;
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = url;
  link.download = `whiteboard-page-${wbBoard.activePage + 1}.png`;
  link.click();
  window.setTimeout(() => URL.revokeObjectURL(url), 1000);
}

/** The export canvas as PNG bytes, base64 plus its length (the E2E proof). */
async function wbExportPngBytes(): Promise<{ length: number; base64: string }> {
  const off = wbExportCanvas();
  if (!off) return { length: 0, base64: "" };
  const blob = await new Promise<Blob | null>((resolve) => off.toBlob(resolve, "image/png"));
  if (!blob) return { length: 0, base64: "" };
  const bytes = new Uint8Array(await blob.arrayBuffer());
  let binary = "";
  const CHUNK = 0x8000;
  for (let i = 0; i < bytes.length; i += CHUNK) {
    binary += String.fromCharCode(...bytes.subarray(i, i + CHUNK));
  }
  const base64 = btoa(binary);
  return { length: base64.length, base64 };
}

/* -- hook surface (window.__or.wb, via hook.ts) -------------------------------------- */

export interface WbStateView {
  open: boolean;
  activePage: number;
  pageCount: number;
  allowDraw: boolean;
  owner: string;
}

export interface WbObjectView {
  author: string;
  localSeq: number;
  z: string;
  page: number;
  kind: string;
}

export const getWhiteboardState = (): WbStateView => ({
  open: wbBoard.open,
  activePage: wbBoard.activePage,
  pageCount: wbBoard.pageCount,
  allowDraw: wbBoard.allow,
  owner: wbBoard.ownerId.toString(),
});

/** Committed objects on the active page, in z order, with durable ids. */
export const whiteboardObjects = (): WbObjectView[] =>
  wbActiveObjects().map((obj) => ({
    author: obj.author.toString(),
    localSeq: obj.localSeq,
    z: obj.zOrder.toString(),
    page: obj.page,
    kind: obj.data.kind,
  }));

/** Lasers (trails) alive on the active page: expired trails are pruned first. */
export const whiteboardLaserCount = (): number => {
  pruneWbLasers(performance.now());
  let count = 0;
  for (const trail of wbLasers.values()) {
    if (trail.page === wbBoard.activePage) count += 1;
  }
  return count;
};

/** In-flight strokes on the active page: remote live strokes plus my drag. */
export const whiteboardLiveStrokeCount = (): number => {
  let count = wbDrag?.mode === "freehand" ? 1 : 0;
  for (const live of wbLiveStrokes.values()) {
    if (live.page === wbBoard.activePage) count += 1;
  }
  return count;
};

export const whiteboardPages = (): { activePage: number; pageCount: number; pages: number[] } => ({
  activePage: wbBoard.activePage,
  pageCount: wbBoard.pageCount,
  pages: Array.from({ length: wbBoard.pageCount }, (_, i) => i),
});

export const whiteboardOpen = (): void => openWhiteboardPanel();
export const whiteboardClose = (): void => closeWhiteboardPanel(true);

export const whiteboardSetTool = (name: string): void => {
  const tool = WB_TOOL_NAMES.find((candidate) => candidate === name);
  if (!tool) return;
  wbTool = tool;
  paintWbChrome();
};

export const whiteboardSetAllowDraw = (allow: boolean): void => {
  wbSendControl({ kind: "setAllowParticipantsDraw", allow });
};

export const whiteboardExportPng = (): Promise<{ length: number; base64: string }> => wbExportPngBytes();
export const whiteboardUndo = (): void => wbUndo();
export const whiteboardRedo = (): void => wbRedo();
export const whiteboardClearMine = (): void => wbClearMine();
export const whiteboardClearPage = (): void => wbClearPage();
export const whiteboardAddPage = (): void => wbAddPage();
export const whiteboardSelectPage = (page: number): void => wbSelectPage(page);

/** Feed normalised samples through the live filter + delta path, then commit. */
export const whiteboardDrawStroke = (points: ReadonlyArray<{ x: number; y: number }>): void => {
  if (!wbCanDraw()) return;
  const kept: wbcodec.NormPoint[] = [];
  for (const raw of points) {
    const p = wbcodec.quantizePoint(raw.x, raw.y);
    const last = kept[kept.length - 1] as wbcodec.NormPoint | undefined;
    if (last !== undefined && !wbcodec.sampleKept(last, p)) continue;
    kept.push(p);
  }
  if (kept.length === 0) return;
  const seq = ++wbMySeq;
  const page = wbBoard.activePage;
  const tool: wbcodec.FreehandTool = wbTool === "highlighter" ? wbcodec.TOOL.highlighter : wbcodec.TOOL.pen;
  const style = wbCurrentFreehandStyle(tool);
  for (let i = 0; i < kept.length; i += wbcodec.MAX_DELTA_POINTS) {
    wbSend("or-rt", {
      type: "strokeDelta",
      scope: wbcodec.pageScope(page),
      localSeq: seq,
      tool,
      style,
      isStart: i === 0,
      points: kept.slice(i, i + wbcodec.MAX_DELTA_POINTS),
    });
  }
  wbCommitObject({ kind: "freehand", tool, style, points: wbcodec.simplifyCommit(kept) }, seq, page, true);
};

export const whiteboardDrawRect = (a: { x: number; y: number }, b: { x: number; y: number }): void => {
  if (!wbCanDraw()) return;
  const pa = wbcodec.quantizePoint(a.x, a.y);
  const pb = wbcodec.quantizePoint(b.x, b.y);
  const seq = ++wbMySeq;
  wbCommitObject(
    {
      kind: "rect",
      style: wbCurrentStyle(),
      min: { x: Math.min(pa.x, pb.x), y: Math.min(pa.y, pb.y) },
      max: { x: Math.max(pa.x, pb.x), y: Math.max(pa.y, pb.y) },
    },
    seq,
    wbBoard.activePage,
    true,
  );
};

export const whiteboardDrawArrow = (a: { x: number; y: number }, b: { x: number; y: number }): void => {
  if (!wbCanDraw()) return;
  const seq = ++wbMySeq;
  wbCommitObject(
    { kind: "arrow", style: wbCurrentStyle(), start: wbcodec.quantizePoint(a.x, a.y), end: wbcodec.quantizePoint(b.x, b.y) },
    seq,
    wbBoard.activePage,
    true,
  );
};

export const whiteboardAddText = (text: string, at: { x: number; y: number }): void => {
  if (!wbCanDraw()) return;
  const clean = wbSanitizeText(text);
  if (clean.trim().length === 0) return;
  const seq = ++wbMySeq;
  wbCommitObject(
    {
      kind: "text",
      colorRgba: WB_COLORS[wbColorIdx] as number,
      fontSizeBp: 200,
      pos: wbcodec.quantizePoint(at.x, at.y),
      text: clean,
    },
    seq,
    wbBoard.activePage,
    true,
  );
};

/** Move this seat's laser to a normalised point (sends LaserMove, draws locally). */
export const whiteboardMoveLaser = (at: { x: number; y: number }): void => {
  const p = wbcodec.quantizePoint(at.x, at.y);
  wbSendLaser(wbBoard.activePage, p.x, p.y);
  renderWb();
};

/** Erase the topmost object under a normalised point (the eraser, synthetically). */
export const whiteboardEraseAt = (at: { x: number; y: number }): void => {
  wbEraseAt(wbcodec.quantizePoint(at.x, at.y));
};

/* -- screen annotation (Phase 3B) ------------------------------------------- */

/**
 * The annotation layer over a shared screen: a transparent canvas inside the
 * screen tile (the presenter's local preview or a viewer's remote screen),
 * drawing committed objects, in-flight strokes, fading lasers and author tags
 * in normalised share coordinates. Wire truth comes only from the SFU's
 * broadcasts: every scoped one names the share session, and a message from
 * another session is stale and dropped. Objects are keyed by (author,
 * localSeq) exactly as the whiteboard's are; their `page` field is unused
 * here (always 0) because the share session is the layer's only scope.
 */

interface AnnLayerState {
  active: boolean;
  shareSession: number;
  presenterId: bigint;
  allow: boolean;
  revision: bigint;
}

type AnnLiveStroke = Omit<WbLiveStroke, "page">;
type AnnLaserTrail = Omit<WbLaserTrail, "page">;

type AnnHistory =
  | { kind: "commit"; obj: wbcodec.CommittedObject }
  | { kind: "erase"; obj: wbcodec.CommittedObject }
  | { kind: "clearMine"; objs: wbcodec.CommittedObject[] };

type AnnDrag =
  | {
      mode: "freehand";
      seq: number;
      tool: wbcodec.FreehandTool;
      style: wbcodec.StrokeStyle;
      points: wbcodec.NormPoint[];
      pending: wbcodec.NormPoint[];
      isStartPending: boolean;
      lastFlush: number;
    }
  | { mode: "shape"; shape: "arrow" | "rect"; start: wbcodec.NormPoint; end: wbcodec.NormPoint };

/** Author pills live this long after their last event (ms). */
const ANN_TAG_MS = 1500;
/** Optimistic annotation commits roll back after this (the whiteboard rule). */
const ANN_PENDING_TTL_MS = 2000;
const ANN_PENDING_MAX = 64;
const ANN_HISTORY_MAX = 100;
/** Annotation eraser pointermove rate limit (well inside the 20/s bucket). */
const ANN_ERASE_POINTER_MS = 50;

let annState: AnnLayerState = {
  active: false,
  shareSession: 0,
  presenterId: 0n,
  allow: false,
  revision: 0n,
};
let annObjects = new Map<string, wbcodec.CommittedObject>();
let annLive = new Map<string, AnnLiveStroke>();
let annLasers = new Map<string, AnnLaserTrail>();
let annTags = new Map<string, { anchor: wbcodec.NormPoint; expiresAt: number }>();
/// The last annotation author, kept after their cursor tag expires so the
/// stage badge keeps naming the right person.
let annLastAuthor: bigint | null = null;
let annPending = new Map<string, number>();
let annMySeq = 0;
let annLocalZ = 0n;
/// Next server zOrder for the annotation layer (max observed server z + 1).
let annAckZ = 0n;
/// Local object/history mutation counter guarding rollback restoration.
let annEpoch = 0;
let annUndoStack: AnnHistory[] = [];
let annRedoStack: AnnHistory[] = [];
let annDrag: AnnDrag | null = null;
let annErasing = false;
let annErasePointerAt = 0;
let annTextAt: wbcodec.NormPoint | null = null;
let annCanvas: HTMLCanvasElement | null = null;
let annBar: HTMLElement | null = null;
/// The bar's dragged spot, in the screen tile's padding-box space. Kept for the
/// session: it survives tile rebuilds, language switches and new shares, and is
/// deliberately not persisted to storage.
let annBarPos: { x: number; y: number } | null = null;
let annTextInput: HTMLInputElement | null = null;
let annObserver: ResizeObserver | null = null;
let annObservedTile: HTMLElement | null = null;
let annVideoEl: HTMLVideoElement | null = null;
let annRect: wbcodec.ContentRect = { x: 0, y: 0, w: 0, h: 0 };
let annCssW = 0;
let annCssH = 0;
let annLayerVisible = true;
let annLastResyncAt = 0;
/// A rollback requested an annotation snapshot but the send failed.
let annResyncPending = false;
let annResyncRetryTimer: number | null = null;
let annResyncPresenter: string | null = null;

function annMe(): bigint {
  return wbMe();
}

/** The scope every annotation message names: the live share session. */
function annScope(): wbcodec.CanvasScope {
  return { kind: "screenAnnotation", shareSession: annState.shareSession };
}

/** Whether one scoped broadcast belongs to the share this page is painting. */
function annScopeOk(scope: wbcodec.CanvasScope): boolean {
  return scope.kind === "screenAnnotation" && annState.active && scope.shareSession === annState.shareSession;
}

function annIsPresenter(): boolean {
  return annState.active && annState.presenterId !== 0n && annState.presenterId === annMe();
}

/** Whether this page may commit annotation objects at all. The presenter
 *  draws from the desktop overlay, but the programmatic hook paths share the
 *  same predicate, so a denied send is never optimistic. */
function annCanDraw(): boolean {
  return annState.active && (annIsPresenter() || annState.allow);
}

/** Whether the pointer may draw on the canvas: viewers only, while allowed. */
function annInputEnabled(): boolean {
  return annState.active && annState.allow && !annIsPresenter();
}

function annClearResyncRetry(): void {
  if (annResyncRetryTimer !== null) {
    window.clearTimeout(annResyncRetryTimer);
    annResyncRetryTimer = null;
  }
}

function annSchedulePendingResync(): void {
  if (!annResyncPending || annResyncRetryTimer !== null) return;
  annResyncRetryTimer = window.setTimeout(() => {
    annResyncRetryTimer = null;
    if (!annResyncPending || !room) return;
    annTryPendingResync();
    if (annResyncPending) annSchedulePendingResync();
  }, RESYNC_RETRY_MS);
}

function annSendResync(): boolean {
  if (wbSend("or-rel", { type: "resyncRequest", domain: wbcodec.RESYNC_DOMAIN_SCREEN_ANNOTATION })) {
    annLastResyncAt = Date.now();
    annResyncPending = false;
    annClearResyncRetry();
    return true;
  }
  if (annResyncPending) annSchedulePendingResync();
  return false;
}

function annRequestResyncNow(): void {
  annResyncPending = true;
  annSendResync();
}

/** Retry a failed rollback annotation resync once the transport is usable. */
function annTryPendingResync(): void {
  if (!annResyncPending) return;
  annSendResync();
}

/** Ask for the annotation snapshot, at most once per 2 s (the SFU budget). */
function annRequestResync(): void {
  const now = Date.now();
  if (now - annLastResyncAt < 2000) return;
  if (!annSendResync()) annResyncPending = true;
  if (annResyncPending) annSchedulePendingResync();
}

/** One resync per presenter slot: a share that never answers is not polled. */
function maybeRequestAnnState(): void {
  if (presenterId === null) {
    annResyncPresenter = null;
    return;
  }
  if (annState.active || annResyncPresenter === presenterId) return;
  annResyncPresenter = presenterId;
  annRequestResync();
}

function initAnnotation(): void {
  document.addEventListener("fullscreenchange", () => syncAnnLayer());
  window.addEventListener("resize", () => scheduleSurfaceResize());
  // Theme switch recolours symbolic ink and is a static-cache invalidation
  // for both wire-backed layers (the pen handles its own listener).
  document.addEventListener("or:theme", () => {
    wbStaticDirty = true;
    wbStaticMaxZ = null;
    annStaticDirty = true;
    annStaticMaxZ = null;
    wbDirty = true;
    annDirty = true;
    scheduleOrPaint();
  });
}

/** Forget the layer: room entered or left, no object carries over. */
function resetAnnotation(): void {
  annState = { active: false, shareSession: 0, presenterId: 0n, allow: false, revision: 0n };
  annObjects = new Map();
  annLive = new Map();
  annLasers = new Map();
  annTags = new Map();
  annLastAuthor = null;
  for (const timer of annPending.values()) window.clearTimeout(timer);
  annPending = new Map();
  annMySeq = 0;
  annLocalZ = 0n;
  annAckZ = 0n;
  annEpoch += 1;
  annUndoStack = [];
  annRedoStack = [];
  annDrag = null;
  annErasing = false;
  annErasePointerAt = 0;
  annTextAt = null;
  if (annCanvas) {
    annCanvas.width = 0;
    annCanvas.height = 0;
    annCanvas.remove();
  }
  annCanvas = null;
  clearHudHold();
  annBar?.remove();
  annBar = null;
  annTextInput?.remove();
  annTextInput = null;
  annObserver?.disconnect();
  annObserver = null;
  annObservedTile = null;
  if (annVideoEl) {
    annVideoEl.removeEventListener("loadedmetadata", scheduleSurfaceResize);
    annVideoEl.removeEventListener("resize", scheduleSurfaceResize);
    annVideoEl = null;
  }
  annRect = { x: 0, y: 0, w: 0, h: 0 };
  annCssW = 0;
  annCssH = 0;
  annLayerVisible = true;
  annLastResyncAt = 0;
  annResyncPending = false;
  annClearResyncRetry();
  annResyncPresenter = null;
  // AU-P3-04: release the annotation offscreen canvas and its caches.
  if (annStatic) {
    annStatic.width = 0;
    annStatic.height = 0;
  }
  annStaticMaxZ = null;
  annStaticDirty = true;
  annSorted = null;
  annInvalidateObjects();
}

/* -- mount + geometry --------------------------------------------------------- */

/** The screen tile currently painted: the last one in DOM order is the top. */
function annTile(): HTMLElement | null {
  const all = byId("tiles").querySelectorAll<HTMLElement>(".tile.screen");
  return all.length > 0 ? (all[all.length - 1] as HTMLElement) : null;
}

interface AnnClampParams {
  originX: number;
  originY: number;
  tileW: number;
  tileH: number;
  viewW: number;
  viewH: number;
  barW: number;
  barH: number;
}

/** Snapshot once what the clamp needs, so a drag reads no layout per move. */
function annClampSnapshot(bar: HTMLElement): AnnClampParams {
  const tile = bar.parentElement instanceof HTMLElement ? bar.parentElement : null;
  const box = tile?.getBoundingClientRect();
  return {
    originX: (box?.left ?? 0) + (tile?.clientLeft ?? 0),
    originY: (box?.top ?? 0) + (tile?.clientTop ?? 0),
    tileW: tile?.clientWidth ?? window.innerWidth,
    tileH: tile?.clientHeight ?? window.innerHeight,
    viewW: window.innerWidth,
    viewH: window.innerHeight,
    barW: bar.offsetWidth,
    barH: bar.offsetHeight,
  };
}

/** Pure clamp against a previously snapshotted geometry. */
function annClampPoint(p: AnnClampParams, x: number, y: number): { x: number; y: number } {
  const axis = (v: number, origin: number, tileSize: number, viewSize: number, size: number): number => {
    // If the tile hangs off-screen, the window edge (not the tile edge) is the
    // floor; the ceiling is whichever of the two is nearer.
    const min = Math.max(0, -origin);
    const max = Math.max(min, Math.min(tileSize, viewSize - origin) - size);
    return Math.round(Math.max(min, Math.min(v, max)));
  };
  return {
    x: axis(x, p.originX, p.tileW, p.viewW, p.barW),
    y: axis(y, p.originY, p.tileH, p.viewH, p.barH),
  };
}

/**
 * Clamp the bar's spot so the bar stays inside the screen tile AND the window,
 * in the tile's padding-box coordinates (what `left`/`top` mean here).
 */
function annClampBar(bar: HTMLElement, x: number, y: number): { x: number; y: number } {
  return annClampPoint(annClampSnapshot(bar), x, y);
}

/**
 * Write the remembered spot onto the bar, if it has one.
 *
 * Deliberately not `annClampBar`: that clamp depends on the bar's current
 * width, so a rebuild with different labels (a language switch) moved the
 * bar by the width delta. The stored spot was already valid when it was
 * recorded; here it is only kept from leaving the window, with a minimum of
 * 24 px still visible, which does not depend on the bar's size.
 */
function applyAnnBarPos(bar: HTMLElement): void {
  if (!annBarPos) return;
  const x = Math.max(0, Math.min(annBarPos.x, window.innerWidth - 24));
  const y = Math.max(0, Math.min(annBarPos.y, window.innerHeight - 24));
  bar.style.left = `${x}px`;
  bar.style.top = `${y}px`;
}

/**
 * Attach the layer to the screen tile (creating it once) and re-derive its
 * geometry. Called whenever the Stage repaints: a subscriber rebuild can
 * replace the tile under it, and the canvas has to follow.
 */
function syncAnnLayer(): void {
  const tile = annTile();
  if (!tile) {
    // No screen on the stage: nothing to draw over. The canvas is kept
    // (detached) for the next share, and the geometry is forgotten so the
    // hook reports "no layer" honestly.
    annDrag = null;
    annErasing = false;
    closeAnnTextEditor(false);
    annRect = { x: 0, y: 0, w: 0, h: 0 };
    annCssW = 0;
    annCssH = 0;
    annResyncPresenter = null;
    paintAnnChrome();
    return;
  }
  if (!annCanvas) {
    annCanvas = document.createElement("canvas");
    annCanvas.className = "ann-canvas";
    annCanvas.setAttribute("aria-label", t("wb.tools"));
    annCanvas.addEventListener("pointerdown", onAnnPointerDown);
    annCanvas.addEventListener("pointermove", onAnnPointerMove);
    annCanvas.addEventListener("pointerup", onAnnPointerUp);
    annCanvas.addEventListener("pointercancel", onAnnPointerUp);
  }
  if (annCanvas.parentElement !== tile) tile.append(annCanvas);
  annCanvas.style.visibility = annLayerVisible ? "" : "hidden";
  if (!annBar) annBar = buildAnnBar();
  if (annBar.parentElement !== tile) {
    clearHudHold();
    tile.append(annBar);
  }
  // A rebuilt or re-parented bar starts at its last dragged spot.
  applyAnnBarPos(annBar);

  const video = tile.querySelector("video");
  if (video !== annVideoEl) {
    annVideoEl?.removeEventListener("loadedmetadata", scheduleSurfaceResize);
    annVideoEl?.removeEventListener("resize", scheduleSurfaceResize);
    annVideoEl = video;
    video?.addEventListener("loadedmetadata", scheduleSurfaceResize);
    // The intrinsic size can change after metadata (the SFU switches nothing
    // here, but a track replace can); the element's own resize says so.
    video?.addEventListener("resize", scheduleSurfaceResize);
  }
  if (typeof ResizeObserver !== "undefined" && annObservedTile !== tile) {
    annObserver?.disconnect();
    annObserver = new ResizeObserver(() => scheduleSurfaceResize());
    annObserver.observe(tile);
    annObservedTile = tile;
  }
  sizeAnnCanvas();
  paintAnnChrome();
  maybeRequestAnnState();
}

/**
 * Size the canvas to the tile's CSS box (times dpr) and derive the picture
 * rect in CSS px, relative to the canvas origin.
 *
 * Contain mode: the video element fills the tile and letterboxes its picture,
 * so the rect is `fitContain(video box, intrinsic aspect)` inside it.
 * Native (1:1) mode: the tile scrolls a static picture, and the canvas scrolls
 * with the content, so the video's content-space box (viewport box minus the
 * tile's scroll offset) IS the rect.
 */
function sizeAnnCanvas(): void {
  const canvas = annCanvas;
  const tile = canvas?.parentElement;
  if (!canvas || !(tile instanceof HTMLElement)) return;
  if (tile.clientWidth <= 0 || tile.clientHeight <= 0) return;
  const video = tile.querySelector("video");
  const dpr = canvasDpr();
  let cssW = tile.clientWidth;
  let cssH = tile.clientHeight;
  let rect: wbcodec.ContentRect;
  if (video) {
    const tileBox = tile.getBoundingClientRect();
    const videoBox = video.getBoundingClientRect();
    // The canvas is the tile's padding-box origin, translated by its scroll.
    const originX = tileBox.left + tile.clientLeft - tile.scrollLeft;
    const originY = tileBox.top + tile.clientTop - tile.scrollTop;
    const vx = videoBox.left - originX;
    const vy = videoBox.top - originY;
    const aspect =
      video.videoWidth > 0 && video.videoHeight > 0
        ? video.videoWidth / video.videoHeight
        : wbcodec.WHITEBOARD_ASPECT;
    if (tile.classList.contains("native")) {
      rect = { x: vx, y: vy, w: videoBox.width, h: videoBox.height };
      cssW = Math.max(cssW, Math.ceil(rect.x + rect.w));
      cssH = Math.max(cssH, Math.ceil(rect.y + rect.h));
    } else {
      // Contain is the only fit a share has (fullscreen included): the picture
      // is letterboxed inside the video's box, never cropped.
      const fit = wbcodec.fitContain(videoBox.width, videoBox.height, aspect);
      rect = { x: vx + fit.x, y: vy + fit.y, w: fit.w, h: fit.h };
    }
  } else {
    rect = wbcodec.fitContain(cssW, cssH);
  }
  const geomChanged =
    annCssW !== cssW ||
    annCssH !== cssH ||
    annRect.x !== rect.x ||
    annRect.y !== rect.y ||
    annRect.w !== rect.w ||
    annRect.h !== rect.h;
  annCssW = cssW;
  annCssH = cssH;
  annRect = rect;
  const pw = Math.max(1, Math.round(cssW * dpr));
  const ph = Math.max(1, Math.round(cssH * dpr));
  let sizeChanged = false;
  if (canvas.width !== pw) {
    canvas.width = pw;
    sizeChanged = true;
  }
  if (canvas.height !== ph) {
    canvas.height = ph;
    sizeChanged = true;
  }
  const cssWAttr = `${cssW}px`;
  const cssHAttr = `${cssH}px`;
  if (canvas.style.width !== cssWAttr) canvas.style.width = cssWAttr;
  if (canvas.style.height !== cssHAttr) canvas.style.height = cssHAttr;
  if (geomChanged || sizeChanged) {
    annStaticDirty = true;
    annStaticMaxZ = null;
    annDirty = true;
    scheduleOrPaint();
  }
  // The pen normalises its ink to this same rect; tell it the picture moved.
  document.dispatchEvent(new CustomEvent("or:stagerect"));
}

/**
 * The shared video's rendered content rect in Stage CSS px, or null when
 * nothing is shared.
 *
 * `annRect` is the annotation layer's picture rect, in the screen tile's
 * padding-box space (content space, scrolled, in 1:1 mode). The pen canvas is
 * the Stage's padding box, so this only shifts the origin - the video aspect,
 * the contain letterboxing and the zoom mode stay `sizeAnnCanvas`'s answer.
 */
function penContentRect(stage: HTMLElement): { x: number; y: number; w: number; h: number } | null {
  const tile = annCanvas?.parentElement;
  if (!(tile instanceof HTMLElement)) return null;
  if (!(annRect.w > 0) || !(annRect.h > 0)) return null;
  const tileBox = tile.getBoundingClientRect();
  // In fullscreen the pen canvas is mounted inside #tiles (the fullscreen
  // element), so its origin is that box, not the windowed Stage box.
  const fs = document.fullscreenElement;
  const host = fs instanceof HTMLElement && fs.id === "tiles" ? fs : stage;
  const stageBox = host.getBoundingClientRect();
  return {
    x: tileBox.left + tile.clientLeft - tile.scrollLeft - (stageBox.left + host.clientLeft) + annRect.x,
    y: tileBox.top + tile.clientTop - tile.scrollTop - (stageBox.top + host.clientTop) + annRect.y,
    w: annRect.w,
    h: annRect.h,
  };
}

/* -- rendering ---------------------------------------------------------------- */

function annActiveObjects(): wbcodec.CommittedObject[] {
  if (annSorted && annSorted.gen === annGeneration) return annSorted.list;
  const list = [...annObjects.values()].sort((a, b) =>
    a.zOrder < b.zOrder ? -1 : a.zOrder > b.zOrder ? 1 : 0,
  );
  annSorted = { gen: annGeneration, list };
  return list;
}

function pruneAnnLasers(now: number): void {
  for (const [key, trail] of annLasers) {
    if (now - trail.lastAt > wbcodec.LASER_FADE_MS) annLasers.delete(key);
  }
}

/** Drop live strokes whose author went away mid-stroke (5 s orphan TTL). */
function pruneAnnLiveStrokes(now: number): void {
  for (const [key, live] of annLive) {
    if (now - live.updatedAt > wbcodec.LIVE_STROKE_TTL_MS) annLive.delete(key);
  }
}

function pruneAnnTags(now: number): void {
  for (const [key, tag] of annTags) {
    if (tag.expiresAt <= now) annTags.delete(key);
  }
}

function drawAnnLasers(ctx: CanvasRenderingContext2D): void {
  const now = performance.now();
  pruneAnnLasers(now);
  for (const trail of annLasers.values()) {
    if (trail.points.length === 0) continue;
    const alpha = Math.max(0, 1 - (now - trail.lastAt) / wbcodec.LASER_FADE_MS);
    if (alpha <= 0) continue;
    ctx.save();
    ctx.globalAlpha = alpha;
    ctx.strokeStyle = "#e11d48";
    ctx.fillStyle = "#e11d48";
    ctx.lineWidth = 3;
    ctx.lineCap = "round";
    ctx.lineJoin = "round";
    ctx.beginPath();
    trail.points.forEach((pt, i) => {
      const sx = annRect.x + (pt.x / 65535) * annRect.w;
      const sy = annRect.y + (pt.y / 65535) * annRect.h;
      if (i === 0) ctx.moveTo(sx, sy);
      else ctx.lineTo(sx, sy);
    });
    ctx.stroke();
    const head = trail.points[trail.points.length - 1] as { x: number; y: number };
    ctx.beginPath();
    ctx.arc(annRect.x + (head.x / 65535) * annRect.w, annRect.y + (head.y / 65535) * annRect.h, 5, 0, Math.PI * 2);
    ctx.fill();
    ctx.restore();
  }
}

/** Author pills at their anchor, fading out over their last 300 ms. */
function drawAnnTags(ctx: CanvasRenderingContext2D): void {
  const now = performance.now();
  for (const [key, tag] of annTags) {
    if (tag.expiresAt <= now) continue;
    const p = wbcodec.normToScreen(annRect, tag.anchor);
    const name = wbAuthorName(BigInt(key));
    const alpha = Math.max(0, Math.min(1, (tag.expiresAt - now) / 300));
    ctx.save();
    ctx.globalAlpha = alpha;
    ctx.font = "600 12px sans-serif";
    const width = ctx.measureText(name).width + 12;
    ctx.fillStyle = "rgba(17,24,39,0.85)";
    ctx.fillRect(p.x + 8, p.y - 24, width, 18);
    ctx.fillStyle = "#ffffff";
    ctx.fillText(name, p.x + 14, p.y - 11);
    ctx.restore();
  }
}

/** Mark the annotation layer dirty; the shared rAF loop paints it. */
function renderAnn(): void {
  annDirty = true;
  scheduleOrPaint();
}

/** Draw the annotation layer now (commit flush or rAF tick). */
function renderAnnNow(): void {
  annDirty = false;
  const canvas = annCanvas;
  if (!canvas || canvas.width === 0 || annCssW === 0) return;
  const ctx = canvas.getContext("2d");
  if (!ctx) return;
  const dpr = canvasDpr();
  ctx.setTransform(1, 0, 0, 1, 0, 0);
  ctx.clearRect(0, 0, canvas.width, canvas.height);
  if (!annState.active) return;
  if (!annStatic) annStatic = document.createElement("canvas");
  if (annStatic.width !== canvas.width || annStatic.height !== canvas.height) {
    annStatic.width = canvas.width;
    annStatic.height = canvas.height;
    annStaticDirty = true;
    annStaticMaxZ = null;
  }
  if (annStaticDirty) {
    const sctx = annStatic.getContext("2d");
    if (!sctx) return;
    sctx.setTransform(1, 0, 0, 1, 0, 0);
    sctx.clearRect(0, 0, annStatic.width, annStatic.height);
    sctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    const drawn = annActiveObjects();
    for (const obj of drawn) drawWbObject(sctx, annRect, obj.data);
    sctx.setTransform(1, 0, 0, 1, 0, 0);
    annStaticMaxZ =
      drawn.length > 0 ? (drawn[drawn.length - 1] as wbcodec.CommittedObject).zOrder : null;
    annStaticDirty = false;
  }
  // Committed layer: blit cached static 1:1 in device pixels.
  ctx.drawImage(annStatic, 0, 0);
  // Live layer: in-flight strokes, the local drag, lasers and author tags.
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  for (const live of annLive.values()) drawWbFreehand(ctx, annRect, live.tool, live.style, live.points);
  if (annDrag?.mode === "freehand") {
    drawWbFreehand(ctx, annRect, annDrag.tool, annDrag.style, annDrag.points);
  } else if (annDrag?.mode === "shape") {
    if (annDrag.shape === "arrow") {
      drawWbObject(ctx, annRect, { kind: "arrow", style: wbCurrentStyle(), start: annDrag.start, end: annDrag.end });
    } else {
      drawWbObject(ctx, annRect, {
        kind: "rect",
        style: wbCurrentStyle(),
        min: { x: Math.min(annDrag.start.x, annDrag.end.x), y: Math.min(annDrag.start.y, annDrag.end.y) },
        max: { x: Math.max(annDrag.start.x, annDrag.end.x), y: Math.max(annDrag.start.y, annDrag.end.y) },
      });
    }
  }
  drawAnnLasers(ctx);
  drawAnnTags(ctx);
  ctx.setTransform(1, 0, 0, 1, 0, 0);
}

/** Synchronous flush for annotation commits (pointerup/cancel). */
function flushAnnNow(): void {
  renderAnnNow();
}

/* -- inbound ------------------------------------------------------------------ */

function applyAnnMsg(msg: wbcodec.CanvasMsg): void {
  const now = performance.now();
  switch (msg.type) {
    case "annotationStateBroadcast": {
      const sessionChanged =
        msg.shareSession !== annState.shareSession || msg.active !== annState.active;
      annState = {
        active: msg.active,
        shareSession: msg.shareSession,
        presenterId: msg.presenterId,
        allow: msg.allowViewersAnnotate,
        revision: msg.revision,
      };
      if (sessionChanged) {
        // A new share (or a stopped one) starts empty: the previous session's
        // objects and history can never name the new one.
        annEpoch += 1;
        annObjects.clear();
        annLive.clear();
        annLasers.clear();
        annTags.clear();
        for (const timer of annPending.values()) window.clearTimeout(timer);
        annPending.clear();
        annUndoStack = [];
        annRedoStack = [];
        annLocalZ = 0n;
        annAckZ = 0n;
        annDrag = null;
        annErasing = false;
        // Stale-session queued writes must not outlive their share session.
        wbDropStaleAnnOutbound(annState.active, annState.shareSession);
      }
      // An active state is the answer the one-shot resync was waiting for; an
      // inactive one must not re-arm it (there is nothing to ask for).
      if (msg.active) annResyncPresenter = null;
      annInvalidateObjects();
      paintAnnChrome();
      renderAnn();
      return;
    }
    case "annotationControl": {
      // The SFU fans the control out to the whole room when the presenter
      // flips allow (annotation.rs set_allow_viewers), and 0x2D carries the
      // rest; applying it here is what unlocks a viewer's toolbar without a
      // second state broadcast.
      annState = { ...annState, allow: msg.allowViewersAnnotate };
      paintAnnChrome();
      return;
    }
    case "laserBroadcast": {
      if (!annScopeOk(msg.scope)) return;
      const key = msg.senderId.toString();
      let trail = annLasers.get(key);
      if (!trail) {
        trail = { sender: msg.senderId, points: [], lastAt: now, lastSeq: (msg.seq - 1) >>> 0 };
        annLasers.set(key, trail);
      }
      // Realtime packets may arrive out of order or duplicated: accept only
      // newer sequences in wrapping order, and refresh the TTL only then.
      const delta = (msg.seq - trail.lastSeq) >>> 0;
      if (delta === 0 || delta >= 0x80000000) return;
      trail.lastSeq = msg.seq;
      trail.lastAt = now;
      trail.points.push({ x: msg.x, y: msg.y, at: now });
      if (trail.points.length > wbcodec.LASER_TRAIL_POINTS) {
        trail.points.splice(0, trail.points.length - wbcodec.LASER_TRAIL_POINTS);
      }
      annTags.set(key, { anchor: { x: msg.x, y: msg.y }, expiresAt: now + ANN_TAG_MS });
      // Recorded at the source, not inferred from the map's key order: Map.set
      // on an existing key does not move it, so A, B, A would still name B.
      annLastAuthor = BigInt(key);
      ensureWbAnim();
      return;
    }
    case "strokeDeltaBroadcast": {
      if (!annScopeOk(msg.scope)) return;
      const key = wbcodec.objectKey(msg.author, msg.localSeq);
      let live = annLive.get(key);
      if (msg.isStart || !live) {
        live = {
          author: msg.author,
          localSeq: msg.localSeq,
          tool: msg.tool,
          style: msg.style,
          points: [],
          updatedAt: now,
        };
        annLive.set(key, live);
      }
      live.updatedAt = now;
      for (const pt of msg.points) {
        if (live.points.length >= wbcodec.MAX_LIVE_STROKE_POINTS) break;
        live.points.push(pt);
      }
      ensureWbAnim();
      return;
    }
    case "objectCommitBroadcast": {
      if (!annScopeOk(msg.scope)) return;
      const obj: wbcodec.CommittedObject = {
        author: msg.author,
        localSeq: msg.localSeq,
        zOrder: msg.zOrder,
        page: 0,
        data: msg.data,
      };
      const key = wbcodec.objectKey(obj.author, obj.localSeq);
      const prev = annObjects.get(key);
      const prevZ = prev?.zOrder ?? null;
      annConfirmPending(key);
      annObjects.set(key, obj);
      annLive.delete(key);
      if (msg.zOrder >= annAckZ) annAckZ = msg.zOrder + 1n;
      annTags.set(obj.author.toString(), { anchor: annAnchorOf(msg.data), expiresAt: now + ANN_TAG_MS });
      annLastAuthor = obj.author;
      if (prev && prevZ !== null) {
        let rankBefore = 0;
        for (const [otherKey, other] of annObjects) {
          if (otherKey !== key && other.zOrder < prevZ) rankBefore++;
        }
        annRenumberOutstanding();
        let rankAfter = 0;
        let tie = false;
        for (const [otherKey, other] of annObjects) {
          if (otherKey === key) continue;
          if (other.zOrder < obj.zOrder) rankAfter++;
          else if (other.zOrder === obj.zOrder) tie = true;
        }
        const dataChanged = !wbSameObjectData(prev.data, obj.data);
        const orderChanged = prevZ !== obj.zOrder && (rankBefore !== rankAfter || tie);
        if (dataChanged || orderChanged) {
          annInvalidateObjects();
          renderAnn();
        } else {
          annGeneration += 1;
          annSorted = null;
          annRefreshStaticMaxZ();
          if (annStaticDirty) {
            annDirty = true;
            scheduleOrPaint();
          }
        }
        ensureWbAnim();
        return;
      }
      annRenumberOutstanding();
      annOnObjectAdded(obj);
      ensureWbAnim();
      return;
    }
    case "objectEraseBroadcast": {
      if (!annScopeOk(msg.scope)) return;
      const key = wbcodec.objectKey(msg.targetAuthor, msg.targetSeq);
      annConfirmPending(key);
      annObjects.delete(key);
      annLive.delete(key);
      annInvalidateObjects();
      renderAnn();
      return;
    }
    case "boardClearBroadcast": {
      if (!annScopeOk(msg.scope)) return;
      const keeps = (author: bigint): boolean => {
        if (msg.clearMode === wbcodec.CLEAR_PAGE) return false;
        if (msg.clearMode === wbcodec.CLEAR_VIEWERS) return author === annState.presenterId;
        return author !== msg.actorId;
      };
      for (const [key, obj] of annObjects) {
        if (!keeps(obj.author)) annObjects.delete(key);
      }
      for (const [key, live] of annLive) {
        if (!keeps(live.author)) annLive.delete(key);
      }
      annInvalidateObjects();
      renderAnn();
      return;
    }
    default:
      // Client-to-SFU forms and requests are never room truth inbound.
      return;
  }
}

/** A stable anchor for an author pill: the object's first drawn point. */
function annAnchorOf(data: wbcodec.CanvasObjectData): wbcodec.NormPoint {
  switch (data.kind) {
    case "freehand":
      return data.points[0] ?? { x: 0, y: 0 };
    case "arrow":
      return data.start;
    case "rect":
      return data.min;
    case "text":
      return data.pos;
  }
}

/* -- outbound: commits, strokes, lasers, erasing -------------------------------- */

/** Watch one optimistic object: at the deadline it is removed and a resync
 *  is requested, so a silently rejected commit cannot linger as a ghost. */
function annTrackPending(key: string): void {
  if (annPending.size >= ANN_PENDING_MAX) {
    const oldest = annPending.entries().next().value as [string, number];
    window.clearTimeout(oldest[1]);
    annPending.delete(oldest[0]);
  }
  const timer = window.setTimeout(() => {
    if (!annPending.has(key)) return;
    annPending.delete(key);
    annObjects.delete(key);
    annRenumberOutstanding();
    annRequestResync();
    paintAnnChrome();
    annInvalidateObjects();
    renderAnn();
  }, ANN_PENDING_TTL_MS);
  annPending.set(key, timer);
}

function annConfirmPending(key: string): void {
  const timer = annPending.get(key);
  if (timer === undefined) return;
  window.clearTimeout(timer);
  annPending.delete(key);
}

/** Drop commit undo entries pointing at a rolled-back optimistic object. */
function annForgetCommitUndo(obj: wbcodec.CommittedObject): void {
  for (let i = annUndoStack.length - 1; i >= 0; i--) {
    const entry = annUndoStack[i];
    if (entry && entry.kind === "commit" && entry.obj === obj) annUndoStack.splice(i, 1);
  }
}

/** Send one committed object and show it at once; the broadcast reconciles z.
 * The reliable write shares the paced or-rel FIFO with the whiteboard; the
 * pending echo timer starts only when the bytes reach the channel. */
function annCommitObject(data: wbcodec.CanvasObjectData, seq: number, recordUndo: boolean): void {
  if (!annCanDraw()) return;
  annEpoch += 1;
  const obj: wbcodec.CommittedObject = {
    author: annMe(),
    localSeq: seq,
    zOrder: annLocalZ,
    page: 0,
    data,
  };
  annLocalZ += 1n;
  const key = wbcodec.objectKey(obj.author, obj.localSeq);
  annObjects.set(key, obj);
  const undoEntry: AnnHistory | null = recordUndo ? { kind: "commit", obj } : null;
  if (undoEntry) {
    annUndoStack.push(undoEntry);
    if (annUndoStack.length > ANN_HISTORY_MAX) annUndoStack.shift();
    annRedoStack = [];
  }
  paintAnnChrome();
  annOnObjectAdded(obj);
  renderAnn();
  wbQueueReliable(
    { type: "objectCommit", scope: annScope(), localSeq: seq, data },
    {
      commit: { plane: "ann", key, obj, recordUndo, session: annState.shareSession },
      onSent: () => annTrackPending(key),
      onFail: () => {
        if (annObjects.get(key) !== obj) return;
        annObjects.delete(key);
        annRenumberOutstanding();
        annForgetCommitUndo(obj);
        annRequestResyncNow();
        paintAnnChrome();
        annInvalidateObjects();
        renderAnn();
      },
    },
  );
}

function annFlushDelta(drag: Extract<AnnDrag, { mode: "freehand" }>): void {
  while (drag.pending.length > 0) {
    const chunk = drag.pending.splice(0, wbcodec.MAX_DELTA_POINTS);
    wbSend("or-rt", {
      type: "strokeDelta",
      scope: annScope(),
      localSeq: drag.seq,
      tool: drag.tool,
      style: drag.style,
      isStart: drag.isStartPending,
      points: chunk,
    });
    drag.isStartPending = false;
  }
  drag.lastFlush = performance.now();
}

function annFinishFreehand(drag: Extract<AnnDrag, { mode: "freehand" }>): void {
  annFlushDelta(drag);
  const simplified = wbcodec.simplifyCommit(drag.points);
  if (simplified.length === 0) return;
  annCommitObject({ kind: "freehand", tool: drag.tool, style: drag.style, points: simplified }, drag.seq, true);
}

function annEraseAt(p: wbcodec.NormPoint): void {
  if (!annCanDraw()) return;
  const desc = [...annActiveObjects()].reverse();
  // Ownership: a viewer may erase only its own objects (the SFU refuses the
  // rest), the presenter anything.
  const candidates = annIsPresenter() ? desc : desc.filter((obj) => obj.author === annMe());
  const hit = wbcodec.hitTestObject(candidates, p, WB_ERASER_RADIUS);
  if (!hit) return;
  const key = wbcodec.objectKey(hit.author, hit.localSeq);
  const undoEntry: AnnHistory | null = hit.author === annMe() ? { kind: "erase", obj: hit } : null;
  const redoBefore = annRedoStack;
  let epochAtEnqueue = -1;
  const sent = wbQueueReliable(
    {
      type: "objectErase",
      scope: annScope(),
      targetAuthor: hit.author,
      targetSeq: hit.localSeq,
    },
    {
      plane: "ann",
      session: annState.shareSession,
      onFail: () => {
        if (epochAtEnqueue >= 0 && annEpoch === epochAtEnqueue) {
          if (!annObjects.has(key)) annObjects.set(key, hit);
          annRenumberOutstanding();
          if (undoEntry) {
            const idx = annUndoStack.indexOf(undoEntry);
            if (idx >= 0) annUndoStack.splice(idx, 1);
          }
          if (redoBefore.length > 0 && annRedoStack.length === 0) annRedoStack = redoBefore;
          paintAnnChrome();
          annInvalidateObjects();
          renderAnn();
        }
        annRequestResyncNow();
      },
    },
  );
  // A local erase without a wire erase would diverge until the next snapshot.
  if (!sent) return;
  annEpoch += 1;
  annObjects.delete(key);
  if (undoEntry) {
    annUndoStack.push(undoEntry);
    annRedoStack = [];
    paintAnnChrome();
  }
  annRenumberOutstanding();
  annInvalidateObjects();
  epochAtEnqueue = annEpoch;
  renderAnn();
}

function annSendLaser(x: number, y: number): void {
  if (!annState.active) return;
  wbSend("or-rt", { type: "laserMove", scope: annScope(), x, y });
  const at = performance.now();
  const key = annMe().toString();
  let trail = annLasers.get(key);
  if (!trail) {
    trail = { sender: annMe(), points: [], lastAt: at, lastSeq: 0 };
    annLasers.set(key, trail);
  }
  trail.lastAt = at;
  trail.points.push({ x, y, at });
  if (trail.points.length > wbcodec.LASER_TRAIL_POINTS) {
    trail.points.splice(0, trail.points.length - wbcodec.LASER_TRAIL_POINTS);
  }
  annTags.set(key, { anchor: { x, y }, expiresAt: at + ANN_TAG_MS });
  annLastAuthor = BigInt(key);
  ensureWbAnim();
}

/* -- undo / redo / clear mine --------------------------------------------------- */

function annRecommit(obj: wbcodec.CommittedObject): wbcodec.CommittedObject {
  annEpoch += 1;
  const fresh: wbcodec.CommittedObject = { ...obj, localSeq: ++annMySeq, zOrder: annLocalZ };
  annLocalZ += 1n;
  const key = wbcodec.objectKey(fresh.author, fresh.localSeq);
  annObjects.set(key, fresh);
  annOnObjectAdded(fresh);
  renderAnn();
  wbQueueReliable(
    { type: "objectCommit", scope: annScope(), localSeq: fresh.localSeq, data: fresh.data },
    {
      commit: { plane: "ann", key, obj: fresh, recordUndo: false, session: annState.shareSession },
      onSent: () => annTrackPending(key),
      onFail: () => {
        if (annObjects.get(key) !== fresh) return;
        annObjects.delete(key);
        annRenumberOutstanding();
        annRequestResyncNow();
        paintAnnChrome();
        annInvalidateObjects();
        renderAnn();
      },
    },
  );
  return fresh;
}

function annEraseObject(obj: wbcodec.CommittedObject): void {
  if (!annCanDraw()) return;
  const key = wbcodec.objectKey(obj.author, obj.localSeq);
  let epochAtEnqueue = -1;
  const sent = wbQueueReliable(
    {
      type: "objectErase",
      scope: annScope(),
      targetAuthor: obj.author,
      targetSeq: obj.localSeq,
    },
    {
      plane: "ann",
      session: annState.shareSession,
      onFail: () => {
        if (epochAtEnqueue >= 0 && annEpoch === epochAtEnqueue) {
          if (!annObjects.has(key)) annObjects.set(key, obj);
          annRenumberOutstanding();
          paintAnnChrome();
          annInvalidateObjects();
          renderAnn();
        }
        annRequestResyncNow();
      },
    },
  );
  if (!sent) return;
  annEpoch += 1;
  annObjects.delete(key);
  annRenumberOutstanding();
  annInvalidateObjects();
  epochAtEnqueue = annEpoch;
}

function annObjectLive(obj: wbcodec.CommittedObject): boolean {
  return annObjects.has(wbcodec.objectKey(obj.author, obj.localSeq));
}

function annUndo(): void {
  if (!annCanDraw()) return;
  annEpoch += 1;
  while (annUndoStack.length > 0) {
    const entry = annUndoStack.pop() as AnnHistory;
    if (entry.kind === "commit") {
      if (!annObjectLive(entry.obj)) continue;
      annEraseObject(entry.obj);
    } else if (entry.kind === "erase") {
      if (!annObjectLive(entry.obj)) entry.obj = annRecommit(entry.obj);
    } else {
      entry.objs = entry.objs.map((obj) => (annObjectLive(obj) ? obj : annRecommit(obj)));
    }
    annRedoStack.push(entry);
    if (annRedoStack.length > ANN_HISTORY_MAX) annRedoStack.shift();
    break;
  }
  paintAnnChrome();
  renderAnn();
}

function annRedo(): void {
  if (!annCanDraw()) return;
  annEpoch += 1;
  while (annRedoStack.length > 0) {
    const entry = annRedoStack.pop() as AnnHistory;
    if (entry.kind === "commit") {
      if (annObjectLive(entry.obj)) continue;
      entry.obj = annRecommit(entry.obj);
    } else if (entry.kind === "erase") {
      if (!annObjectLive(entry.obj)) continue;
      annEraseObject(entry.obj);
    } else {
      for (const obj of entry.objs) if (annObjectLive(obj)) annEraseObject(obj);
    }
    annUndoStack.push(entry);
    if (annUndoStack.length > ANN_HISTORY_MAX) annUndoStack.shift();
    break;
  }
  paintAnnChrome();
  renderAnn();
}

function annClearMine(): void {
  if (!annCanDraw()) {
    flashMessage(t("wb.drawDenied"), "warn");
    return;
  }
  const mine = [...annObjects.values()].filter((obj) => obj.author === annMe());
  const undoEntry: AnnHistory | null = mine.length > 0 ? { kind: "clearMine", objs: mine } : null;
  const redoBefore = annRedoStack;
  let epochAtEnqueue = -1;
  if (
    !wbQueueReliable(
      { type: "boardClear", scope: annScope(), clearMode: wbcodec.CLEAR_MINE },
      {
        plane: "ann",
        session: annState.shareSession,
        onFail: () => {
          if (epochAtEnqueue >= 0 && annEpoch === epochAtEnqueue) {
            for (const obj of mine) {
              const key = wbcodec.objectKey(obj.author, obj.localSeq);
              if (!annObjects.has(key)) annObjects.set(key, obj);
            }
            annRenumberOutstanding();
            if (undoEntry) {
              const idx = annUndoStack.indexOf(undoEntry);
              if (idx >= 0) annUndoStack.splice(idx, 1);
            }
            if (redoBefore.length > 0 && annRedoStack.length === 0) annRedoStack = redoBefore;
            paintAnnChrome();
            annInvalidateObjects();
            renderAnn();
          }
          annRequestResyncNow();
        },
      },
    )
  ) {
    return;
  }
  annEpoch += 1;
  for (const obj of mine) annObjects.delete(wbcodec.objectKey(obj.author, obj.localSeq));
  if (undoEntry) {
    annUndoStack.push(undoEntry);
    annRedoStack = [];
  }
  annRenumberOutstanding();
  annInvalidateObjects();
  epochAtEnqueue = annEpoch;
  paintAnnChrome();
  renderAnn();
}

/* -- presenter controls -------------------------------------------------------- */

function annSetAllow(next: boolean): void {
  if (!annIsPresenter() || !annState.active) return;
  const prev = annState.allow;
  if (
    !wbQueueReliable(
      { type: "annotationControl", allowViewersAnnotate: next },
      {
        plane: "ann",
        session: annState.shareSession,
        onFail: () => {
          if (annState.allow === next) annState = { ...annState, allow: prev };
          paintAnnChrome();
          annRequestResyncNow();
        },
      },
    )
  ) {
    return;
  }
  // Optimistic; the SFU's control broadcast is the truth that follows.
  annState = { ...annState, allow: next };
  paintAnnChrome();
}

function annClearViewers(): void {
  if (!annIsPresenter() || !annState.active) return;
  const removed = [...annObjects.values()].filter((obj) => obj.author !== annState.presenterId);
  let epochAtEnqueue = -1;
  if (
    !wbQueueReliable(
      { type: "boardClear", scope: annScope(), clearMode: wbcodec.CLEAR_VIEWERS },
      {
        plane: "ann",
        session: annState.shareSession,
        onFail: () => {
          if (epochAtEnqueue >= 0 && annEpoch === epochAtEnqueue) {
            for (const obj of removed) {
              const key = wbcodec.objectKey(obj.author, obj.localSeq);
              if (!annObjects.has(key)) annObjects.set(key, obj);
            }
            annRenumberOutstanding();
            paintAnnChrome();
            annInvalidateObjects();
            renderAnn();
          }
          annRequestResyncNow();
        },
      },
    )
  ) {
    return;
  }
  annEpoch += 1;
  for (const obj of removed) annObjects.delete(wbcodec.objectKey(obj.author, obj.localSeq));
  annRenumberOutstanding();
  annInvalidateObjects();
  epochAtEnqueue = annEpoch;
  paintAnnChrome();
  renderAnn();
}

/* -- toolbar ------------------------------------------------------------------- */

function wbColorCss(rgba: number): string {
  return `#${((rgba >>> 8) & 0xffffff).toString(16).padStart(6, "0")}`;
}

function onAnnBarClick(event: MouseEvent): void {
  const el = (event.target as HTMLElement).closest<HTMLElement>(
    "[data-ann-action],[data-wb-tool],[data-wb-color],[data-wb-width]",
  );
  if (!el) return;
  const action = el.dataset.annAction;
  if (action === "undo") annUndo();
  else if (action === "redo") annRedo();
  else if (action === "clearMine") annClearMine();
  else if (el.dataset.wbTool) whiteboardSetTool(el.dataset.wbTool);
  else if (el.dataset.wbColor !== undefined) {
    const idx = Number(el.dataset.wbColor);
    if (Number.isInteger(idx) && idx >= 0 && idx < WB_COLORS.length) {
      wbColorIdx = idx;
      paintWbChrome();
    }
  } else if (el.dataset.wbWidth) {
    const width = Number(el.dataset.wbWidth);
    if (width >= wbcodec.MIN_STYLE_WIDTH_BP && width <= wbcodec.MAX_STYLE_WIDTH_BP) {
      wbWidthBp = width;
      paintWbChrome();
    }
  }
}

function buildAnnBar(): HTMLElement {
  const bar = h("div", { class: "ann-bar", role: "toolbar", "aria-label": t("wb.tools") });
  // Hovering the bar holds the fullscreen HUD awake; a press on it (tool click
  // or drag grip) adds a drag hold cleared on document pointerup/cancel, so a
  // click while hovering never starts the idle countdown under the pointer.
  bar.addEventListener("pointerenter", () => {
    hudHover = true;
    holdHud();
  });
  bar.addEventListener("pointerdown", () => {
    hudDrag = true;
    holdHud();
  });
  bar.addEventListener("pointerleave", () => {
    hudHover = false;
    if (!hudDrag) endHudHold();
  });

  // The drag handle: pointer-dragged and arrow-key movable, clamped to the
  // window; the spot lives in `annBarPos` for the session (no storage).
  const grip = h("span", {
    class: "ann-drag",
    role: "group",
    tabindex: "0",
    "aria-label": t("pen.drag"),
    title: t("pen.drag"),
  });
  grip.append(icon("grip", { size: 14 }));
  let from: { px: number; py: number; x: number; y: number } | null = null;
  let dragClamp: AnnClampParams | null = null;
  let dragBase: { x: number; y: number } | null = null;
  let dragLive: { x: number; y: number } | null = null;
  const moveTo = (x: number, y: number): void => {
    annBarPos = annClampBar(bar, x, y);
    applyAnnBarPos(bar);
  };
  grip.addEventListener("pointerdown", (event) => {
    if (event.button !== 0) return;
    event.preventDefault();
    grip.setPointerCapture(event.pointerId);
    const base = annBarPos ?? { x: bar.offsetLeft, y: bar.offsetTop };
    from = {
      px: event.clientX,
      py: event.clientY,
      x: base.x,
      y: base.y,
    };
    dragBase = { x: bar.offsetLeft, y: bar.offsetTop };
    // Snapshot the clamp geometry once: pointermove is pure arithmetic plus
    // a composited transform, never a layout read.
    dragClamp = annClampSnapshot(bar);
    dragLive = null;
    bar.classList.add("dragging");
  });
  grip.addEventListener("pointermove", (event) => {
    if (!from || !dragClamp || !dragBase) return;
    const clamped = annClampPoint(dragClamp, from.x + event.clientX - from.px, from.y + event.clientY - from.py);
    dragLive = clamped;
    const dx = clamped.x - dragBase.x;
    const dy = clamped.y - dragBase.y;
    bar.style.transform = `translate3d(${dx}px, ${dy}px, 0)`;
  });
  const endDrag = (): void => {
    if (!from) return;
    from = null;
    bar.classList.remove("dragging");
    if (dragLive !== null) {
      annBarPos = dragLive;
      dragLive = null;
      bar.style.transform = "";
      applyAnnBarPos(bar);
    }
    dragClamp = null;
    dragBase = null;
  };
  grip.addEventListener("pointerup", endDrag);
  grip.addEventListener("pointercancel", endDrag);
  grip.addEventListener("keydown", (event) => {
    const step = event.shiftKey ? 24 : 8;
    const moves: Record<string, { x: number; y: number }> = {
      ArrowLeft: { x: -step, y: 0 },
      ArrowRight: { x: step, y: 0 },
      ArrowUp: { x: 0, y: -step },
      ArrowDown: { x: 0, y: step },
    };
    const move = moves[event.key];
    if (!move) return;
    event.preventDefault();
    const base = annBarPos ?? { x: bar.offsetLeft, y: bar.offsetTop };
    moveTo(base.x + move.x, base.y + move.y);
  });

  const viewer = h("div", { class: "ann-viewer" });
  const tools = h("div", { class: "ann-group ann-tools" });
  for (const [name, iconName] of [
    ["pen", "pen"],
    ["highlighter", "highlighter"],
    ["arrow", "arrowTool"],
    ["rect", "rectTool"],
    ["text", "textTool"],
    ["laser", "laser"],
    ["eraser", "eraser"],
  ] as const) {
    const label = t(`wb.${name}`);
    const btn = h("button", {
      type: "button",
      class: "btn btn-ghost ann-tool ann-icon-btn",
      dataset: { wbTool: name },
      "aria-pressed": "false",
      "aria-label": label,
      title: label,
    });
    btn.append(icon(iconName, { size: 16 }));
    tools.append(btn);
  }
  const colors = h("div", { class: "ann-group ann-swatches" });
  WB_COLORS.forEach((rgba, i) => {
    const key = WB_COLOR_KEYS[i] as string;
    const swatch = h("button", {
      type: "button",
      class: "wb-swatch ann-swatch",
      dataset: { wbColor: String(i) },
      "aria-pressed": "false",
      "aria-label": t(key),
      title: t(key),
    });
    swatch.style.setProperty("--wb-swatch", wbColorCss(rgba));
    const dot = h("span", { class: "ann-swatch-dot", "aria-hidden": "true" });
    swatch.append(dot);
    colors.append(swatch);
  });
  const widths = h("div", { class: "ann-group ann-widths" });
  for (const [width, key, px] of [
    [50, "wb.thin", 4],
    [130, "wb.medium", 7],
    [280, "wb.thick", 10],
  ] as const) {
    const label = t(key);
    const btn = h("button", {
      type: "button",
      class: "btn btn-ghost ann-width ann-icon-btn",
      dataset: { wbWidth: String(width) },
      "aria-pressed": "false",
      "aria-label": label,
      title: label,
    });
    const dot = h("span", { class: "ann-width-dot", "aria-hidden": "true" });
    dot.style.setProperty("--ann-width", `${px}px`);
    btn.append(dot);
    widths.append(btn);
  }
  const actions = h("div", { class: "ann-group ann-actions" });
  for (const [action, key, iconName] of [
    ["undo", "wb.undo", "undo"],
    ["redo", "wb.redo", "redo"],
    ["clearMine", "wb.clearMine", "trash"],
  ] as const) {
    const label = t(key);
    const btn = h("button", {
      type: "button",
      class: "btn btn-ghost ann-action ann-icon-btn",
      dataset: { annAction: action },
      "aria-label": label,
      title: label,
    });
    btn.append(icon(iconName, { size: 16 }));
    actions.append(btn);
  }
  viewer.append(tools, colors, widths, actions);

  // No draw rights: a quiet pill instead of a dead toolbar.
  const viewOnly = h("span", { class: "ann-viewonly", text: t("wb.viewOnly") });

  bar.append(grip, viewer, viewOnly);
  bar.addEventListener("click", onAnnBarClick);
  // The bar floats over the stage/canvas: its own interactions must never
  // reach the drawing surface beneath it.
  bar.addEventListener("pointerdown", (event) => event.stopPropagation());
  bar.addEventListener("click", (event) => event.stopPropagation());
  return bar;
}

/** Rebuild the dynamically constructed bar (language change, tile replaced). */
function rebuildAnnBar(): void {
  clearHudHold();
  annBar?.remove();
  annBar = null;
  syncAnnLayer();
}

/** Repaint the layer's controls from the state (also on language change). */
function paintAnnChrome(): void {
  // The author badge names whoever last touched the layer, and keeps their
  // name after the little cursor tag expires; with no annotation yet there is
  // nobody to name, so it stays hidden rather than guessing. `annLastAuthor`
  // is recorded where tags are set, so re-drawing by an earlier author wins.
  const authorBadge = byId("ann-author");
  authorBadge.hidden = !annState.active || annLastAuthor === null;
  if (!authorBadge.hidden && annLastAuthor !== null) {
    authorBadge.textContent = wbAuthorName(annLastAuthor);
  }
  const bar = annBar;
  if (!bar) return;
  const presenter = annIsPresenter();
  // The presenter draws from the desktop overlay and never gets a toolbar.
  bar.hidden = !annState.active || presenter;
  if (bar.hidden) clearHudHold();
  // The bar's size changes with what it shows: re-clamp once it is visible.
  if (!bar.hidden) applyAnnBarPos(bar);
  const viewer = bar.querySelector<HTMLElement>(".ann-viewer");
  const viewOnly = bar.querySelector<HTMLElement>(".ann-viewonly");
  if (viewer) viewer.hidden = presenter || !annState.allow;
  if (viewOnly) viewOnly.hidden = presenter || annState.allow;
  const undo = bar.querySelector<HTMLButtonElement>('[data-ann-action="undo"]');
  const redo = bar.querySelector<HTMLButtonElement>('[data-ann-action="redo"]');
  if (undo) undo.disabled = annUndoStack.length === 0;
  if (redo) redo.disabled = annRedoStack.length === 0;
  annCanvas?.classList.toggle("active-input", annInputEnabled());
  // Tool / colour / width pressed states are shared with the board toolbar.
  paintWbChrome();
}

/* -- pointer input ------------------------------------------------------------- */

function annPointerNorm(event: PointerEvent): wbcodec.NormPoint | null {
  if (!annCanvas) return null;
  // offsetX/Y are CSS px relative to the canvas, the same space `annRect`
  // lives in: the dpr backing-store scale is a draw-time transform only.
  return wbcodec.screenToNorm(annRect, event.offsetX, event.offsetY);
}

/** Distance between two annotation points in CSS pixels. */
function annCssDistance(a: wbcodec.NormPoint, b: wbcodec.NormPoint): number {
  return Math.hypot((b.x - a.x) * annRect.w, (b.y - a.y) * annRect.h);
}

function onAnnPointerDown(event: PointerEvent): void {
  if (!annInputEnabled()) return;
  try {
    annCanvas?.setPointerCapture(event.pointerId);
  } catch {
    /* capture is a nicety; the drag still tracks moves over the canvas */
  }
  const p = annPointerNorm(event);
  if (!p) return;
  if (wbTool === "laser") {
    annSendLaser(p.x, p.y);
    return;
  }
  if (wbTool === "text") {
    openAnnTextEditor(p);
    return;
  }
  if (wbTool === "eraser") {
    annErasing = true;
    annErasePointerAt = performance.now();
    annEraseAt(p);
    return;
  }
  if (wbTool === "pen" || wbTool === "highlighter") {
    const seq = ++annMySeq;
    const tool: wbcodec.FreehandTool = wbTool === "pen" ? wbcodec.TOOL.pen : wbcodec.TOOL.highlighter;
    annDrag = {
      mode: "freehand",
      seq,
      tool,
      style: wbCurrentFreehandStyle(tool),
      points: [p],
      pending: [p],
      isStartPending: true,
      lastFlush: 0,
    };
    annFlushDelta(annDrag);
    ensureWbAnim();
    renderAnn();
    return;
  }
  // arrow | rect
  annDrag = { mode: "shape", shape: wbTool, start: p, end: p };
  ensureWbAnim();
  renderAnn();
}

function onAnnPointerMove(event: PointerEvent): void {
  if (!annInputEnabled()) return;
  if (wbTool === "laser" && !annDrag) {
    const p = annPointerNorm(event);
    if (p) annSendLaser(p.x, p.y);
    return;
  }
  const p = annPointerNorm(event);
  if (!p) return;
  if (annErasing && wbTool === "eraser") {
    const now = performance.now();
    if (now - annErasePointerAt < ANN_ERASE_POINTER_MS) return;
    annErasePointerAt = now;
    annEraseAt(p);
    return;
  }
  if (!annDrag) return;
  if (annDrag.mode === "freehand") {
    const last = annDrag.points[annDrag.points.length - 1] as wbcodec.NormPoint;
    if (annCssDistance(last, p) < 2) return;
    annDrag.points.push(p);
    annDrag.pending.push(p);
    if (performance.now() - annDrag.lastFlush >= WB_SEND_INTERVAL_MS) annFlushDelta(annDrag);
    renderAnn();
    return;
  }
  annDrag.end = p;
  renderAnn();
}

function onAnnPointerUp(event?: PointerEvent): void {
  annErasing = false;
  if (!annDrag) return;
  const drag = annDrag;
  annDrag = null;
  if (drag.mode === "freehand") {
    if (event) {
      const p = annPointerNorm(event);
      if (p) {
        const last = drag.points[drag.points.length - 1] as wbcodec.NormPoint;
        if (annCssDistance(last, p) > 0.01) {
          drag.points.push(p);
          drag.pending.push(p);
        }
      }
    }
    annFinishFreehand(drag);
    flushAnnNow();
    return;
  }
  if (drag.start.x === drag.end.x && drag.start.y === drag.end.y) {
    flushAnnNow();
    return;
  }
  const style = wbCurrentStyle();
  const seq = ++annMySeq;
  if (drag.shape === "arrow") {
    annCommitObject({ kind: "arrow", style, start: drag.start, end: drag.end }, seq, true);
  } else {
    annCommitObject(
      {
        kind: "rect",
        style,
        min: { x: Math.min(drag.start.x, drag.end.x), y: Math.min(drag.start.y, drag.end.y) },
        max: { x: Math.max(drag.start.x, drag.end.x), y: Math.max(drag.start.y, drag.end.y) },
      },
      seq,
      true,
    );
  }
  flushAnnNow();
}

/* -- text tool ------------------------------------------------------------------- */

function openAnnTextEditor(p: wbcodec.NormPoint): void {
  annTextAt = p;
  const tile = annCanvas?.parentElement;
  if (!(tile instanceof HTMLElement)) return;
  if (!annTextInput) {
    annTextInput = document.createElement("input");
    annTextInput.type = "text";
    annTextInput.className = "ann-text-input";
    annTextInput.autocomplete = "off";
    annTextInput.hidden = true;
    annTextInput.addEventListener("keydown", (event) => {
      event.stopPropagation();
      // Enter during IME composition confirms a candidate, not the text.
      if (event.key === "Enter" && !event.isComposing) closeAnnTextEditor(true);
      else if (event.key === "Escape") closeAnnTextEditor(false);
    });
    // Blur cancels: partial text is never committed behind the user's back.
    annTextInput.addEventListener("blur", () => closeAnnTextEditor(false));
  }
  if (annTextInput.parentElement !== tile) tile.append(annTextInput);
  const at = wbcodec.normToScreen(annRect, p);
  annTextInput.style.left = `${Math.max(0, Math.min(at.x, Math.max(0, annCssW - 252)))}px`;
  annTextInput.style.top = `${Math.max(0, Math.min(at.y, Math.max(0, annCssH - 44)))}px`;
  annTextInput.value = "";
  annTextInput.hidden = false;
  annTextInput.focus();
}

function closeAnnTextEditor(commit: boolean): void {
  const at = annTextAt;
  if (!at) return;
  const input = annTextInput;
  const value = input?.value ?? "";
  if (input) {
    input.hidden = true;
    input.value = "";
  }
  annTextAt = null;
  if (!commit) return;
  const text = wbSanitizeText(value);
  if (text.trim().length === 0) return;
  const seq = ++annMySeq;
  annCommitObject(
    { kind: "text", colorRgba: WB_COLORS[wbColorIdx] as number, fontSizeBp: 200, pos: at, text },
    seq,
    true,
  );
}

/* -- hook surface (window.__or.ann, via hook.ts) --------------------------------- */

export interface AnnStateView {
  active: boolean;
  shareSession: number;
  presenterId: string;
  allow: boolean;
  revision: string;
  objectCount: number;
}

export interface AnnObjectView {
  author: string;
  seq: number;
  tool: string;
}

export const getAnnotationState = (): AnnStateView => ({
  active: annState.active,
  shareSession: annState.shareSession,
  presenterId: annState.presenterId.toString(),
  allow: annState.allow,
  revision: annState.revision.toString(),
  objectCount: annObjects.size,
});

export const annotationObjects = (): AnnObjectView[] =>
  annActiveObjects().map((obj) => ({ author: obj.author.toString(), seq: obj.localSeq, tool: obj.data.kind }));

export const annotationSetAllow = (allow: boolean): void => annSetAllow(allow);
export const annotationClearViewers = (): void => annClearViewers();

/** Deterministic blue rectangle: the same commit path the pointer takes. */
export const annotationDrawRectStroke = (): void => {
  if (!annCanDraw()) return;
  const seq = ++annMySeq;
  const style: wbcodec.StrokeStyle = { colorRgba: 0x2563ebff, widthBp: 130 };
  const a = wbcodec.quantizePoint(0.2, 0.2);
  const b = wbcodec.quantizePoint(0.5, 0.5);
  annCommitObject(
    {
      kind: "rect",
      style,
      min: { x: Math.min(a.x, b.x), y: Math.min(a.y, b.y) },
      max: { x: Math.max(a.x, b.x), y: Math.max(a.y, b.y) },
    },
    seq,
    true,
  );
};

export const annotationLaserSweep = (): void => {
  if (!annCanDraw()) return;
  for (const [x, y] of [
    [0.3, 0.5],
    [0.4, 0.5],
    [0.5, 0.5],
  ] as const) {
    const p = wbcodec.quantizePoint(x, y);
    annSendLaser(p.x, p.y);
  }
  renderAnn();
};

export const annotationToggleLayerVisible = (visible: boolean): void => {
  annLayerVisible = visible;
  if (annCanvas) annCanvas.style.visibility = visible ? "" : "hidden";
};

export const annotationCanvasRect = (): { x: number; y: number; w: number; h: number } | null => {
  if (!annState.active || !annCanvas || annCanvas.width === 0) return null;
  if (!(annRect.w > 0) || !(annRect.h > 0)) return null;
  return { x: annRect.x, y: annRect.y, w: annRect.w, h: annRect.h };
};

/* -- file transfer (Phase 4C) ----------------------------------------------- */

/**
 * The room's file layer: the offer catalog the SFU broadcasts, the transfers
 * this page runs (downloads it receives, uploads it serves), and the cards in
 * the chat panel.
 *
 * Wire truth comes only from broadcasts and unicasts: an offer is a
 * FileOfferBroadcast, a withdrawal a FileWithdrawBroadcast, a pull/ack/abort/
 * complete a frame the SFU stamped with the actor's id. This page's own sends
 * are never applied optimistically except where noted (withdraw), and chunk
 * serving is driven by the receiver's credit grants, exactly the window the
 * Rust `OutgoingTransfer` describes.
 */

const FILE_RESYNC_MIN_MS = 2000;

/** One offered file's local source, kept only on the page that offered it. */
interface LocalFileSource {
  name: string;
  mime: string;
  size: number;
  sha256Hex: string;
  /** In-memory bytes (hook offers); null when `file` is the source. */
  bytes: Uint8Array | null;
  /** A picked/dropped File, sliced on demand; null for hook offers. */
  file: File | null;
}

interface FileOfferView {
  fileId: bigint;
  senderId: bigint;
  name: string;
  size: bigint;
  mime: string;
  sha256Hex: string;
  dangerous: boolean;
  status: "offered" | "withdrawn" | "failed";
  withdrawReason: number | null;
  source: LocalFileSource | null;
  /** A catalog key shown under the status (e.g. the download cap notice). */
  noticeKey: string | null;
}

type FileTransferStatus = "active" | "saved" | "cancelled" | "failed" | "complete";

interface FileTransfer {
  transferId: bigint;
  role: "sender" | "receiver";
  fileId: bigint;
  /** The other end as the SFU stamped it (receiver id on the sender leg). */
  peerId: bigint;
  name: string;
  size: bigint;
  sha256Hex: string;
  status: FileTransferStatus;
  /* receiver side */
  expectedChunk: number;
  received: number;
  hasher: filecodec.Sha256 | null;
  ackCounter: number;
  parts: Uint8Array[];
  /* sender side */
  credits: number;
  nextChunk: number;
  serving: boolean;
  /** Pending backpressure retry for the unsent chunk, or null. */
  retryTimer: number | null;
  /** Retries spent since the last successful send (bounded). */
  retries: number;
  /** No-progress watchdog, re-armed on every chunk sent/accepted or ack. */
  stallTimer: number | null;
  /** Resolves the hook's download promise with the verified digest ("" on
   *  cancel/failure). */
  settle: ((digest: string) => void) | null;
}

let fileCatalog = new Map<string, FileOfferView>();
let fileTransfers = new Map<string, FileTransfer>();
/** Local sources waiting for the SFU's broadcast to bind them to a file id. */
let filePendingSources = new Map<string, LocalFileSource[]>();
/** Chunks this page accepted as a receiver (the E2E unicast proof). */
let fileObservedChunkCount = 0;
let fileLastResyncAt = 0;
let fileLocalOfferSeq = 0;
let fileTransferSeq = 0;

function fileMe(): bigint {
  return fnv1a64(getMe()?.participant_id ?? "");
}

function fileSenderName(senderId: bigint): string {
  for (const person of roster) {
    if (fnv1a64(person.participant_id) === senderId) return person.name || person.participant_id;
  }
  return `#${senderId.toString(16).slice(-6)}`;
}

/** A non-zero transfer id: the receiver's id for this transfer. Timestamp +
 *  randomness + a counter, so two receivers pulling in the same millisecond
 *  do not collide (the SFU refuses a duplicate id, and that refusal is
 *  silent). */
function mintFileTransferId(): bigint {
  fileTransferSeq += 1;
  const random = Math.floor(Math.random() * 0x100000);
  return (BigInt(Date.now()) << 20n) | BigInt((random << 3) | (fileTransferSeq & 0x7));
}

function fileQueueSource(source: LocalFileSource): void {
  const queue = filePendingSources.get(source.sha256Hex) ?? [];
  queue.push(source);
  filePendingSources.set(source.sha256Hex, queue);
}

function fileTakeSource(shaHex: string): LocalFileSource | null {
  const queue = filePendingSources.get(shaHex);
  if (!queue || queue.length === 0) return null;
  const source = queue.shift() as LocalFileSource;
  if (queue.length === 0) filePendingSources.delete(shaHex);
  return source;
}

/** The transfer that names `fileId`, preferring a running one over history. */
function fileTransferForOffer(fileId: bigint): FileTransfer | null {
  let settled: FileTransfer | null = null;
  for (const transfer of fileTransfers.values()) {
    if (transfer.fileId !== fileId) continue;
    if (transfer.status === "active") return transfer;
    settled ??= transfer;
  }
  return settled;
}

function fileTransferProgress(transfer: FileTransfer): number {
  if (transfer.role === "receiver") {
    const size = Number(transfer.size);
    return size > 0 ? Math.min(1, transfer.received / size) : 0;
  }
  const total = filecodec.chunkCount(transfer.size);
  return total > 0 ? Math.min(1, transfer.nextChunk / total) : 0;
}

/** End one transfer once: status is final, buffers are dropped, the hook's
 *  promise resolves with no digest. */
function fileSettleTransfer(transfer: FileTransfer, status: FileTransferStatus): void {
  if (transfer.status !== "active") return;
  fileClearTimers(transfer);
  transfer.status = status;
  transfer.hasher = null;
  transfer.parts = [];
  const settle = transfer.settle;
  transfer.settle = null;
  settle?.("");
}

/** Clear a transfer's retry chain and stall watchdog. */
function fileClearTimers(transfer: FileTransfer): void {
  if (transfer.retryTimer !== null) {
    window.clearTimeout(transfer.retryTimer);
    transfer.retryTimer = null;
  }
  if (transfer.stallTimer !== null) {
    window.clearTimeout(transfer.stallTimer);
    transfer.stallTimer = null;
  }
}

/**
 * Arm (or re-arm) the 15 s no-progress watchdog: a transfer that neither
 * sends/accepted a chunk nor received an ack is aborted as Timeout, its
 * partial data is dropped, the card reads failed and the hook's wait
 * resolves with "" instead of hanging forever.
 */
function fileArmStallWatchdog(transfer: FileTransfer): void {
  if (transfer.stallTimer !== null) window.clearTimeout(transfer.stallTimer);
  transfer.stallTimer = window.setTimeout(() => {
    transfer.stallTimer = null;
    if (transfer.status !== "active") return;
    media.sendControlFiles(
      filecodec.encodeFileAbort(transfer.transferId, 0n, filecodec.FILE_ABORT_REASON.timeout),
    );
    fileSettleTransfer(transfer, "failed");
    renderFileCards();
  }, filecodec.TRANSFER_STALL_TIMEOUT_MS);
}

/* -- panel UI ---------------------------------------------------------------- */

function initFiles(): void {
  const body = byId("panel-chat-body");
  const form = byId("chat-form");
  const area = h("div", { class: "files-area", id: "files-area" });
  const tools = h("div", { class: "file-tools" });
  const attach = h("button", {
    type: "button",
    class: "btn btn-secondary file-attach",
    id: "b-attach-file",
    text: t("file.attach"),
    title: t("file.attach"),
  });
  const input = h("input", { type: "file", id: "f-attach-file", multiple: true, hidden: true });
  input.addEventListener("change", () => {
    const chosen = Array.from(input.files ?? []);
    input.value = "";
    for (const file of chosen) void fileOfferBrowserFile(file);
  });
  attach.addEventListener("click", () => input.click());
  tools.append(attach, input);
  const cards = h("div", { class: "files-cards", id: "files-cards" });
  area.append(tools, cards);
  body.insertBefore(area, form);
  body.addEventListener("dragover", (event) => event.preventDefault());
  body.addEventListener("drop", (event) => {
    event.preventDefault();
    for (const file of Array.from(event.dataTransfer?.files ?? [])) void fileOfferBrowserFile(file);
  });
}

/** A small uppercase-ish label button for one card action. */
function fileActionButton(action: string, label: string, onClick: () => void): HTMLButtonElement {
  const btn = h("button", {
    type: "button",
    class: `btn btn-ghost file-action file-${action}`,
    text: label,
    title: label,
  });
  btn.addEventListener("click", onClick);
  return btn;
}

function fileCard(offer: FileOfferView): HTMLElement {
  const mine = offer.senderId === fileMe();
  const transfer = fileTransferForOffer(offer.fileId);
  const card = h("div", { class: "file-card", dataset: { fileId: offer.fileId.toString() } });
  const head = h("div", { class: "file-card-head" });
  head.append(h("span", { class: "file-name", text: offer.name, title: offer.name }));
  if (offer.dangerous) {
    head.append(h("span", { class: "badge danger file-danger", text: t("file.dangerous") }));
  }
  card.append(head);
  card.append(
    h("div", {
      class: "file-meta",
      text: `${fileSenderName(offer.senderId)} · ${filecodec.humanSize(offer.size)}`,
    }),
  );
  const status = h("div", { class: "file-status" });
  const actions = h("div", { class: "file-actions" });

  const progress = transfer ? Math.floor(fileTransferProgress(transfer) * 100) : 0;
  if (offer.status === "withdrawn") {
    status.textContent =
      offer.withdrawReason === filecodec.WITHDRAW_REASON.senderLeft ? t("file.senderLeft") : t("file.withdrawn");
    status.classList.add("muted");
  } else if (offer.status === "failed") {
    status.textContent = t("file.failed");
    status.classList.add("failed");
  } else if (transfer && transfer.role === "receiver") {
    if (transfer.status === "active") {
      status.textContent = t("file.progress", { pct: progress });
      status.classList.add("active");
      actions.append(fileActionButton("cancel", t("file.cancel"), () => cancelFileTransfer(transfer.transferId)));
    } else if (transfer.status === "saved") {
      status.textContent = t("file.saved");
      status.classList.add("saved");
    } else if (transfer.status === "cancelled") {
      status.textContent = t("file.cancelled");
      status.classList.add("muted");
    } else {
      status.textContent = t("file.failed");
      status.classList.add("failed");
    }
  } else if (transfer && transfer.role === "sender") {
    if (transfer.status === "active") {
      status.textContent = t("file.sending", { pct: progress });
      status.classList.add("active");
      actions.append(fileActionButton("cancel", t("file.cancel"), () => cancelFileTransfer(transfer.transferId)));
    } else if (transfer.status === "complete") {
      status.textContent = t("file.sent");
      status.classList.add("saved");
    } else if (transfer.status === "cancelled") {
      status.textContent = t("file.cancelled");
      status.classList.add("muted");
    } else {
      status.textContent = t("file.failed");
      status.classList.add("failed");
    }
  } else if (mine) {
    status.textContent = t("file.offered");
    status.classList.add("muted");
    actions.append(fileActionButton("withdraw", t("file.withdraw"), () => withdrawFile(offer.fileId)));
  } else {
    status.textContent = t("file.offered");
    status.classList.add("muted");
    actions.append(fileActionButton("download", t("file.download"), () => void downloadFile(offer.fileId)));
  }

  card.append(status, actions);
  if (offer.noticeKey !== null) {
    card.append(h("div", { class: "file-meta file-notice", text: t(offer.noticeKey) }));
  }
  return card;
}

function renderFileCards(): void {
  const box = document.getElementById("files-cards");
  if (!box) return;
  const offers = [...fileCatalog.values()].sort((a, b) =>
    a.fileId < b.fileId ? -1 : a.fileId > b.fileId ? 1 : 0,
  );
  box.replaceChildren(...offers.map(fileCard));
  box.hidden = offers.length === 0;
  const attach = document.getElementById("b-attach-file");
  if (attach) {
    attach.textContent = t("file.attach");
    attach.title = t("file.attach");
  }
}

/** Forget the room's file state: entering or leaving a meeting. */
function resetFiles(): void {
  for (const transfer of fileTransfers.values()) {
    // Stop any serve loop still holding a reference: a settled status is
    // checked after every await.
    fileClearTimers(transfer);
    transfer.status = "cancelled";
    transfer.hasher = null;
    transfer.parts = [];
    const settle = transfer.settle;
    transfer.settle = null;
    settle?.("");
  }
  fileCatalog = new Map();
  fileTransfers = new Map();
  filePendingSources = new Map();
  fileObservedChunkCount = 0;
  fileLastResyncAt = 0;
  fileLocalOfferSeq = 0;
  fileTransferSeq = 0;
  renderFileCards();
}

/* -- outbound ----------------------------------------------------------------- */

/** One resync request when the offer catalog is empty, at most once per 2 s
 *  (the SFU's own per-domain budget). The stamp only moves on a write that
 *  reached the reliable channel, so an early call on a still-opening channel
 *  does not spend the budget. */
function fileMaybeResync(): void {
  if (fileCatalog.size > 0) return;
  const now = Date.now();
  if (now - fileLastResyncAt < FILE_RESYNC_MIN_MS) return;
  if (media.sendControlFiles(filecodec.encodeResyncRequestFiles())) fileLastResyncAt = now;
}

/** A data channel opened (or reopened after a publisher rebuild): a late
 *  joiner's empty catalog asks for the room's offers here. The request rides
 *  `or-rel`, so only that channel's open edge is the trigger. */
function onFilesChannelOpen(label: string): void {
  if (label !== "or-rel") return;
  wbTryPendingResync();
  annTryPendingResync();
  fileMaybeResync();
}

/** Offer one picked/dropped file: hash it, remember its source, send 0x40. */
async function fileOfferBrowserFile(file: File): Promise<void> {
  if (file.size < 1 || BigInt(file.size) > filecodec.MAX_FILE_SIZE_BYTES) {
    flashMessage(t("file.tooLarge"), "warn");
    return;
  }
  let bytes: Uint8Array;
  try {
    bytes = new Uint8Array(await file.arrayBuffer());
  } catch {
    flashMessage(t("file.failed"), "danger");
    return;
  }
  // The wire caps a name at 120 bytes and refuses a NUL: send the same safe
  // basename the receiver will save under.
  const safeName = filecodec.sanitizeFilename(file.name);
  const shaHex = filecodec.sha256Hex(bytes);
  const source: LocalFileSource = {
    name: safeName,
    mime: file.type || "",
    size: file.size,
    sha256Hex: shaHex,
    // The File stays the source (sliced on demand); the hash pass is not kept.
    bytes: null,
    file,
  };
  fileQueueSource(source);
  media.sendControlFiles(
    filecodec.encodeFileOfferSend(
      ++fileLocalOfferSeq,
      BigInt(file.size),
      filecodec.FILE_CHUNK_SIZE,
      filecodec.hexToBytes(shaHex),
      safeName,
      file.type || "",
    ),
  );
}

/** Withdraw one of this page's offers (0x42). The broadcast is the truth that
 *  follows; the optimistic mark only keeps the card from lagging a click. */
function withdrawFile(fileId: bigint): void {
  const offer = fileCatalog.get(fileId.toString());
  if (!offer || offer.senderId !== fileMe() || offer.status !== "offered") return;
  if (!media.sendControlFiles(filecodec.encodeFileWithdraw(fileId))) return;
  offer.status = "withdrawn";
  offer.withdrawReason = filecodec.WITHDRAW_REASON.withdrawnBySender;
  renderFileCards();
}

/** The receiver's pull (0x44). Resolves with the verified digest on success,
 *  "" on cancel/failure/refusal (the hook's deterministic wait). */
function downloadFile(fileId: bigint): Promise<string> {
  const offer = fileCatalog.get(fileId.toString());
  if (!offer || offer.status !== "offered" || offer.senderId === fileMe()) return Promise.resolve("");
  if ([...fileTransfers.values()].some((tr) => tr.fileId === fileId && tr.role === "receiver" && tr.status === "active")) {
    return Promise.resolve("");
  }
  // The receiver's concurrency cap is enforced locally too: the SFU refuses
  // the fourth pull silently, which would only surface as a 15 s watchdog
  // timeout and a dead-looking card.
  const activeDownloads = [...fileTransfers.values()].filter(
    (tr) => tr.role === "receiver" && tr.status === "active",
  ).length;
  if (activeDownloads >= filecodec.MAX_CONCURRENT_DOWNLOADS_PER_RECEIVER) {
    offer.noticeKey = "file.busy";
    renderFileCards();
    return Promise.resolve("");
  }
  offer.noticeKey = null;
  for (const [key, transfer] of fileTransfers) {
    if (transfer.fileId === fileId && transfer.status !== "active") fileTransfers.delete(key);
  }
  const transferId = mintFileTransferId();
  return new Promise<string>((resolve) => {
    const transfer: FileTransfer = {
      transferId,
      role: "receiver",
      fileId,
      peerId: offer.senderId,
      name: offer.name,
      size: offer.size,
      sha256Hex: offer.sha256Hex,
      status: "active",
      expectedChunk: 0,
      received: 0,
      hasher: new filecodec.Sha256(),
      ackCounter: 0,
      parts: [],
      credits: 0,
      nextChunk: 0,
      serving: false,
      retryTimer: null,
      retries: 0,
      stallTimer: null,
      settle: resolve,
    };
    fileTransfers.set(transferId.toString(), transfer);
    // The pull may be refused (busy, unknown offer) or the sender may die:
    // without progress for 15 s the watchdog aborts and resolves this wait.
    fileArmStallWatchdog(transfer);
    const sent = media.sendControlFiles(
      filecodec.encodeFilePullStart(fileId, transferId, 0n, filecodec.MAX_CREDITS_PER_TRANSFER),
    );
    if (!sent) {
      fileSettleTransfer(transfer, "failed");
    }
    renderFileCards();
  });
}

/** Cancel a running transfer from either end (0x46). */
function cancelFileTransfer(transferId: bigint): void {
  const transfer = fileTransfers.get(transferId.toString());
  if (!transfer || transfer.status !== "active") return;
  media.sendControlFiles(
    filecodec.encodeFileAbort(transferId, 0n, filecodec.FILE_ABORT_REASON.cancelled),
  );
  fileSettleTransfer(transfer, "cancelled");
  renderFileCards();
}

/** One chunk of a source, sliced on demand so a large picked file is never
 *  held whole in memory. */
async function readFileSourceChunk(source: LocalFileSource, index: number): Promise<Uint8Array | null> {
  const start = index * filecodec.FILE_CHUNK_SIZE;
  const end = Math.min(start + filecodec.FILE_CHUNK_SIZE, source.size);
  if (start >= end) return null;
  if (source.bytes) return source.bytes.subarray(start, end);
  if (source.file) {
    try {
      return new Uint8Array(await source.file.slice(start, end).arrayBuffer());
    } catch {
      return null;
    }
  }
  return null;
}

/** How long the backpressure retry chain waits between attempts. */
const FILE_SEND_RETRY_MS = 150;
/** Most retries before the transfer is abandoned (about 12 s, under the 15 s
 *  stall watchdog). */
const FILE_SEND_RETRY_MAX = 80;

/**
 * A chunk send was refused (channel not open, or past its backpressure
 * ceiling). Nothing was written, so the chunk index is unchanged: the retry
 * chain re-reads and re-sends exactly that chunk, keeping one in-flight
 * chunk and wire order. Bounded, and cleared by any successful send or by
 * the transfer settling; when the budget runs out the transfer is aborted
 * as Backpressure so the peer's wait ends too.
 */
function fileScheduleSendRetry(transfer: FileTransfer, source: LocalFileSource): void {
  if (transfer.status !== "active" || transfer.retryTimer !== null) return;
  // No credit: the next ack (or the peer) is the only thing that can move it.
  if (transfer.credits <= 0) {
    transfer.retries = 0;
    return;
  }
  if (transfer.retries >= FILE_SEND_RETRY_MAX) {
    media.sendControlFiles(
      filecodec.encodeFileAbort(transfer.transferId, transfer.peerId, filecodec.FILE_ABORT_REASON.backpressure),
    );
    fileSettleTransfer(transfer, "failed");
    renderFileCards();
    return;
  }
  transfer.retries += 1;
  transfer.retryTimer = window.setTimeout(() => {
    transfer.retryTimer = null;
    if (transfer.status !== "active" || transfer.credits <= 0) return;
    void serveFileChunks(transfer, source);
  }, FILE_SEND_RETRY_MS);
}

/** Serve chunks while credits allow: each chunk spends one, an ack grants
 *  more, and a send refused by backpressure is retried by a bounded timer
 *  chain instead of waiting for an ack that may never come. */
async function serveFileChunks(transfer: FileTransfer, source: LocalFileSource | null): Promise<void> {
  if (transfer.serving || transfer.role !== "sender" || transfer.status !== "active" || !source) return;
  transfer.serving = true;
  try {
    const totalChunks = filecodec.chunkCount(transfer.size);
    while (transfer.credits > 0 && transfer.nextChunk < totalChunks && transfer.status === "active") {
      const index = transfer.nextChunk;
      const data = await readFileSourceChunk(source, index);
      if (!data) {
        media.sendControlFiles(
          filecodec.encodeFileAbort(transfer.transferId, transfer.peerId, filecodec.FILE_ABORT_REASON.ioError),
        );
        fileSettleTransfer(transfer, "failed");
        return;
      }
      // An ack or abort may have landed while the slice was read.
      if (transfer.credits <= 0 || transfer.status !== "active") return;
      const isFinal = index + 1 >= totalChunks;
      const frame = filecodec.encodeFileChunk(transfer.transferId, transfer.peerId, index, isFinal, data);
      if (!media.sendFiles(frame)) {
        fileScheduleSendRetry(transfer, source);
        return;
      }
      transfer.credits -= 1;
      transfer.nextChunk += 1;
      transfer.retries = 0;
      if (transfer.retryTimer !== null) {
        window.clearTimeout(transfer.retryTimer);
        transfer.retryTimer = null;
      }
      fileArmStallWatchdog(transfer);
    }
  } finally {
    transfer.serving = false;
    renderFileCards();
  }
}

function fileSourceFor(transfer: FileTransfer): LocalFileSource | null {
  return fileCatalog.get(transfer.fileId.toString())?.source ?? null;
}

function saveFileBlob(blob: Blob, name: string): void {
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = url;
  link.download = name;
  link.rel = "noopener";
  document.body.append(link);
  link.click();
  link.remove();
  window.setTimeout(() => URL.revokeObjectURL(url), 1000);
}

/** The last chunk landed: verify the digest, save the Blob, tell the sender. */
function fileFinalizeIncoming(transfer: FileTransfer): void {
  if (transfer.received !== Number(transfer.size)) {
    media.sendControlFiles(
      filecodec.encodeFileAbort(transfer.transferId, 0n, filecodec.FILE_ABORT_REASON.protocolError),
    );
    fileSettleTransfer(transfer, "failed");
    return;
  }
  const digest = transfer.hasher?.digestHex() ?? "";
  if (digest.length !== 64) {
    media.sendControlFiles(
      filecodec.encodeFileAbort(transfer.transferId, 0n, filecodec.FILE_ABORT_REASON.protocolError),
    );
    fileSettleTransfer(transfer, "failed");
    return;
  }
  const unknown = /^0{64}$/.test(transfer.sha256Hex);
  if (!unknown && digest !== transfer.sha256Hex) {
    media.sendControlFiles(
      filecodec.encodeFileAbort(transfer.transferId, 0n, filecodec.FILE_ABORT_REASON.hashMismatch),
    );
    fileSettleTransfer(transfer, "failed");
    return;
  }
  const offer = fileCatalog.get(transfer.fileId.toString());
  const blob = new Blob(transfer.parts as BlobPart[], { type: offer?.mime || "application/octet-stream" });
  const safeName = filecodec.sanitizeFilename(offer?.name ?? transfer.name);
  saveFileBlob(blob, safeName);
  media.sendControlFiles(
    filecodec.encodeFileComplete(transfer.transferId, 0n, filecodec.hexToBytes(digest)),
  );
  fileClearTimers(transfer);
  transfer.status = "saved";
  transfer.hasher = null;
  transfer.parts = [];
  const settle = transfer.settle;
  transfer.settle = null;
  settle?.(digest);
}

/* -- inbound ------------------------------------------------------------------ */

/** One file payload off a data channel; the codec already validated it. */
function onFilesMessage(label: string, data: ArrayBuffer): void {
  if (label !== "or-rel" && label !== "or-files") return;
  const decoded = filecodec.decodeFileMessage(label, data);
  if (!decoded.ok) return;
  applyFileMsg(decoded.msg);
}

function applyFileMsg(msg: filecodec.FileMsg): void {
  switch (msg.type) {
    case "fileOfferBroadcast": {
      const key = msg.fileId.toString();
      const shaHex = filecodec.bytesToHex(msg.sha256);
      const existing = fileCatalog.get(key);
      if (existing) {
        // A resync replay refreshes the metadata but never rewinds the
        // local status (a withdrawn offer cannot reappear).
        existing.name = msg.name;
        existing.size = msg.sizeBytes;
        existing.mime = msg.mime;
        existing.sha256Hex = shaHex;
        existing.dangerous = filecodec.isDangerousExtension(msg.name);
        existing.source ??= msg.senderId === fileMe() ? fileTakeSource(shaHex) : null;
      } else {
        fileCatalog.set(key, {
          fileId: msg.fileId,
          senderId: msg.senderId,
          name: msg.name,
          size: msg.sizeBytes,
          mime: msg.mime,
          sha256Hex: shaHex,
          dangerous: filecodec.isDangerousExtension(msg.name),
          status: "offered",
          withdrawReason: null,
          source: msg.senderId === fileMe() ? fileTakeSource(shaHex) : null,
          noticeKey: null,
        });
      }
      renderFileCards();
      return;
    }
    case "fileWithdrawBroadcast": {
      const offer = fileCatalog.get(msg.fileId.toString());
      if (offer) {
        offer.status = "withdrawn";
        offer.withdrawReason = msg.reason;
      }
      for (const transfer of [...fileTransfers.values()]) {
        if (transfer.fileId !== msg.fileId) continue;
        fileSettleTransfer(
          transfer,
          msg.reason === filecodec.WITHDRAW_REASON.senderLeft ? "failed" : "cancelled",
        );
      }
      renderFileCards();
      return;
    }
    case "filePullStart": {
      // The sender leg: the SFU forwarded a receiver's pull here.
      const offer = fileCatalog.get(msg.fileId.toString());
      if (!offer || offer.status !== "offered" || offer.senderId !== fileMe() || !offer.source) {
        media.sendControlFiles(
          filecodec.encodeFileAbort(
            msg.transferId,
            msg.peerId,
            offer ? filecodec.FILE_ABORT_REASON.ioError : filecodec.FILE_ABORT_REASON.offerNotFound,
          ),
        );
        return;
      }
      if (fileTransfers.has(msg.transferId.toString())) return;
      const transfer: FileTransfer = {
        transferId: msg.transferId,
        role: "sender",
        fileId: msg.fileId,
        peerId: msg.peerId,
        name: offer.name,
        size: offer.size,
        sha256Hex: offer.sha256Hex,
        status: "active",
        expectedChunk: 0,
        received: 0,
        hasher: null,
        ackCounter: 0,
        parts: [],
        credits: Math.min(msg.initialCredits, filecodec.MAX_CREDITS_PER_TRANSFER),
        nextChunk: 0,
        serving: false,
        retryTimer: null,
        retries: 0,
        stallTimer: null,
        settle: null,
      };
      fileTransfers.set(msg.transferId.toString(), transfer);
      fileArmStallWatchdog(transfer);
      void serveFileChunks(transfer, offer.source);
      renderFileCards();
      return;
    }
    case "fileAck": {
      const transfer = fileTransfers.get(msg.transferId.toString());
      if (!transfer || transfer.role !== "sender" || transfer.status !== "active") return;
      transfer.credits = Math.min(
        filecodec.MAX_CREDITS_PER_TRANSFER,
        transfer.credits + msg.grantCredits,
      );
      // The ack is progress: the peer is alive and the window moved.
      fileArmStallWatchdog(transfer);
      void serveFileChunks(transfer, fileSourceFor(transfer));
      return;
    }
    case "fileAbort": {
      const transfer = fileTransfers.get(msg.transferId.toString());
      if (!transfer) return;
      fileSettleTransfer(
        transfer,
        msg.reason === filecodec.FILE_ABORT_REASON.cancelled ? "cancelled" : "failed",
      );
      renderFileCards();
      return;
    }
    case "fileComplete": {
      // The sender leg's end: the receiver verified the digest.
      const transfer = fileTransfers.get(msg.transferId.toString());
      if (!transfer || transfer.role !== "sender" || transfer.status !== "active") return;
      fileClearTimers(transfer);
      transfer.status = "complete";
      transfer.settle?.("");
      transfer.settle = null;
      renderFileCards();
      return;
    }
    case "fileChunk": {
      // Every chunk frame this page received, accepted or not: the E2E
      // unicast proof is that a non-receiver observes none at all.
      fileObservedChunkCount += 1;
      const transfer = fileTransfers.get(msg.transferId.toString());
      if (!transfer || transfer.role !== "receiver" || transfer.status !== "active") return;
      // Only this receiver's own chunks: the SFU relays to the registered
      // destination, and a mismatched id is a stale frame.
      if (msg.destPeerId !== fileMe()) return;
      if (msg.chunkIdx !== transfer.expectedChunk) return;
      if (transfer.received + msg.data.length > Number(transfer.size)) return;
      transfer.parts.push(msg.data);
      transfer.hasher?.update(msg.data);
      transfer.received += msg.data.length;
      transfer.expectedChunk += 1;
      transfer.ackCounter += 1;
      // An accepted chunk is progress: push the stall deadline out.
      fileArmStallWatchdog(transfer);
      if (transfer.ackCounter >= filecodec.ACK_EVERY_CHUNKS) {
        transfer.ackCounter = 0;
        media.sendControlFiles(
          filecodec.encodeFileAck(
            transfer.transferId,
            0n,
            transfer.expectedChunk,
            filecodec.ACK_GRANT,
          ),
        );
      }
      if (msg.isFinal) fileFinalizeIncoming(transfer);
      renderFileCards();
      return;
    }
    default:
      // Client-to-SFU forms (offer send, withdraw, ...) are never room truth
      // inbound; the SFU's broadcasts and unicasts are.
      return;
  }
}

/* -- hook surface (window.__or.files, via hook.ts) --------------------------- */

export interface FileOfferHookView {
  fileId: string;
  name: string;
  size: number;
  senderId: string;
  status: string;
  transferId: string | null;
  progress: number;
}

/** Coerce the hook's byte input: numbers are bytes; strings are hex pairs
 *  (`"0a"`) or single characters (their low byte). Null on anything else. */
function fileHookBytes(input: ArrayLike<number> | Array<string>): Uint8Array | null {
  const out: number[] = [];
  const mixed = input as ArrayLike<number | string>;
  for (let i = 0; i < mixed.length; i++) {
    const value = mixed[i];
    if (typeof value === "string") {
      if (/^[0-9a-fA-F]{2}$/.test(value)) out.push(parseInt(value, 16));
      else if (value.length === 1) out.push(value.charCodeAt(0) & 0xff);
      else return null;
    } else if (typeof value === "number" && Number.isInteger(value) && value >= 0 && value <= 255) {
      out.push(value);
    } else {
      return null;
    }
  }
  return Uint8Array.from(out);
}

/** Offer in-memory bytes (the E2E driver's sender). Returns the SHA-256 hex,
 *  or "" when the input is invalid or no channel is open. */
export function fileOfferFromHook(name: string, bytes: ArrayLike<number> | Array<string>): string {
  const data = fileHookBytes(bytes);
  if (!data || data.length < 1 || BigInt(data.length) > filecodec.MAX_FILE_SIZE_BYTES) return "";
  // Same rule as the picker path: the wire caps a name at 120 bytes and
  // refuses a NUL, so offer the sanitised basename the receiver will save.
  const safeName = filecodec.sanitizeFilename(name);
  const shaHex = filecodec.sha256Hex(data);
  fileQueueSource({
    name: safeName,
    mime: "",
    size: data.length,
    sha256Hex: shaHex,
    bytes: data,
    file: null,
  });
  const sent = media.sendControlFiles(
    filecodec.encodeFileOfferSend(
      ++fileLocalOfferSeq,
      BigInt(data.length),
      filecodec.FILE_CHUNK_SIZE,
      filecodec.hexToBytes(shaHex),
      safeName,
      "",
    ),
  );
  return sent ? shaHex : "";
}

export const fileListOffers = (): FileOfferHookView[] =>
  [...fileCatalog.values()]
    .sort((a, b) => (a.fileId < b.fileId ? -1 : a.fileId > b.fileId ? 1 : 0))
    .map((offer) => {
      const transfer = fileTransferForOffer(offer.fileId);
      let status: string = offer.status;
      if (offer.status === "offered" && transfer) {
        if (transfer.status === "active") {
          status = transfer.role === "receiver" ? "downloading" : "sending";
        } else {
          status = transfer.status;
        }
      }
      return {
        fileId: offer.fileId.toString(),
        name: offer.name,
        size: Number(offer.size),
        senderId: offer.senderId.toString(),
        status,
        transferId: transfer ? transfer.transferId.toString() : null,
        progress: transfer ? fileTransferProgress(transfer) : 0,
      };
    });

/** Start a download; the promise resolves with the verified digest, or ""
 *  when the transfer is cancelled or fails. */
export const fileDownload = (fileId: string): Promise<string> => {
  try {
    return downloadFile(BigInt(fileId));
  } catch {
    return Promise.resolve("");
  }
};

export const fileCancel = (transferId: string): void => {
  try {
    cancelFileTransfer(BigInt(transferId));
  } catch {
    /* malformed id: nothing to cancel */
  }
};

export const fileChunkCount = (fileId: string): number => {
  const offer = fileCatalog.get(fileId);
  return offer ? filecodec.chunkCount(offer.size) : 0;
};

export const fileObservedChunks = (): number => fileObservedChunkCount;

export const fileSha256Hex = (bytes: ArrayLike<number>): string => filecodec.sha256Hex(bytes);