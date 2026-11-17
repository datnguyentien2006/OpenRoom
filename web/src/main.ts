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
import { fetchMe, type Me } from "./api";
import { setMe, setPendingRoom, takePendingRoom } from "./session";
import { showView } from "./nav";
import { installHook } from "./hook";
import { initAuth } from "./screens/auth";
import { initHome, renderHome } from "./screens/home";
import { getPrejoinSession, initPrejoin, openPrejoin } from "./screens/prejoin";
import { enterRoom, initRoom } from "./screens/room";
import { initSettings, openSettings } from "./screens/settings";

function boot(): void {
  hydrateIcons();
  applyI18n(document);
  document.documentElement.lang = getLang();
  initTheme();
  wireLanguage();

  initAuth({ onAuthenticated: enterLobby });
  initHome({ openPrejoin: (room, passcode) => void openPrejoin(room, passcode) });
  initPrejoin({ onJoin: () => void joinFromPrejoin() });
  initRoom();
  initSettings();

  byId("b-settings").addEventListener("click", () => openSettings());
  const controlbar = document.querySelector<HTMLElement>(".controlbar");
  if (controlbar) toolbarKeys(controlbar);

  readLink();
  // Nothing below this line may attach a listener this page needs: the driver
  // waits for `__zr`, and that wait is what makes a click race-free.
  installHook();
  void restoreSession();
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

/** A `?room=` link asks to join a specific meeting; it survives sign-in. */
function readLink(): void {
  const params = new URLSearchParams(location.search);
  const room = params.get("room")?.trim();
  if (!room) return;
  setPendingRoom({ room, passcode: params.get("passcode") ?? "" });
  // Consumed: leaving the meeting must not re-join it on the next load.
  history.replaceState(null, "", location.pathname);
}

async function restoreSession(): Promise<void> {
  const me = await fetchMe();
  if (me) enterLobby(me);
  else showView("view-auth");
}

function enterLobby(me: Me): void {
  setMe(me);
  renderHome(me);
  showView("view-lobby");
  const pending = takePendingRoom();
  if (pending) void openPrejoin(pending.room, pending.passcode);
}

async function joinFromPrejoin(): Promise<void> {
  const session = getPrejoinSession();
  if (!session) return;
  await enterRoom(session.room, session.passcode);
}

boot();