// Bootstrap. Every policy decision — who may join, what a subscriber receives,
// which layer is sent — lives server-side; this bundle only wires the screens
// to the HTTP and WebSocket surface and renders what the server tells it.
//
// The order here matters twice: chrome (theme, language, icons) before any
// screen paints, and the E2E hook last, because its presence is the tests'
// proof that every listener below is attached.

import { byId } from "./dom";
import { applyI18n, getLang, setLang, type Lang } from "./i18n";
import { hydrateIcons } from "./icons";
import { initTheme, refreshThemeAffordance } from "./theme";
import { toolbarKeys } from "./a11y";
import { fetchMe, fetchMode, type Me } from "./api";
import { setPendingJoin, takePendingJoin } from "./session";
import { showView } from "./nav";
import { installHook } from "./hook";
import { initAuth } from "./screens/auth";
import { applyRoomIdRules, initWelcome, prefillJoin, renderWelcome } from "./screens/welcome";
import { currentShare, initShare, openShare } from "./screens/share";
import { getPrejoinSession, initPrejoin, openPrejoin } from "./screens/prejoin";
import { enterRoom, initRoom } from "./screens/room";
import { initSettings, openSettings } from "./screens/settings";

function boot(): void {
  hydrateIcons();
  applyI18n(document);
  document.documentElement.lang = getLang();
  initTheme();
  wireLanguage();

  initAuth({ onAuthenticated: enterWelcome });
  initWelcome({
    onCreated: (issued, passcode) => {
      openShare(issued.room_id, passcode);
      showView("view-share");
    },
    onJoin: (room, passcode) => void openPrejoin(room, passcode),
  });
  initShare({
    onEnter: () => {
      const share = currentShare();
      if (share) void openPrejoin(share.room, share.passcode);
    },
    onDone: () => showView("view-welcome"),
  });
  initPrejoin({
    onJoined: () => {
      const session = getPrejoinSession();
      if (session) void enterRoom(session.room);
    },
  });
  initRoom();
  initSettings();

  byId("b-settings").addEventListener("click", () => openSettings());
  const controlbar = document.querySelector<HTMLElement>(".controlbar");
  if (controlbar) toolbarKeys(controlbar);

  readLink();
  // Nothing below this line may attach a listener this page needs: the driver
  // waits for `__zr`, and that wait is what makes a click race-free.
  installHook();
  void start();
}

/** The top-bar language select and the settings one are the same setting. */
function wireLanguage(): void {
  const select = byId<HTMLSelectElement>("sel-lang");
  select.value = getLang();
  select.addEventListener("change", () => {
    setLang(select.value as Lang);
    refreshThemeAffordance();
  });
  // Settings repaints nothing itself: keep the top-bar select in step.
  document.addEventListener("zr:lang", () => {
    select.value = getLang();
  });
}

/** A `#join=...` link asks to join a specific meeting. */
function readLink(): void {
  if (!location.hash) return;
  const params = new URLSearchParams(location.hash.slice(1));
  const room = params.get("join")?.trim();
  if (!room) return;
  setPendingJoin({ room, passcode: params.get("passcode") ?? "" });
  // Consumed and removed: the passcode must not stay in the address bar, and a
  // later reload must not silently re-join the meeting.
  history.replaceState(null, "", location.pathname + location.search);
}

/**
 * Choose the first screen from what the deployment says it is.
 *
 * Anonymous is the product: no account surface exists, so a `/api/me` probe
 * would 404 and any code that read that as "signed out" would strand the page
 * on a sign-in form that cannot work. Accounts mode keeps its sign-in screen,
 * because there the account really is how a room gets created.
 */
async function start(): Promise<void> {
  let anonymous = true;
  try {
    const mode = await fetchMode();
    anonymous = mode.auth_mode !== "accounts";
    document.body.dataset["authMode"] = mode.auth_mode;
    applyRoomIdRules(mode.room_id);
  } catch {
    // The server is unreachable or older than this shell. Anonymous is the
    // only flow that can work without a mode answer; a submit reports the
    // real failure.
  }

  const pending = takePendingJoin();
  if (!anonymous) {
    const me = await fetchMe();
    if (me) enterWelcome(me);
    else showView("view-auth");
  } else {
    enterWelcome(null);
  }
  if (pending) {
    // A link fills the form instead of skipping it: the person still has to
    // say who they are, and a mistyped link gets a chance to be corrected.
    prefillJoin(pending.room, pending.passcode);
  }
}

function enterWelcome(me: Me | null): void {
  renderWelcome(me?.display_name);
  showView("view-welcome", { focus: false });
}

boot();