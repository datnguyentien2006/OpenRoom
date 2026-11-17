// Home: start a meeting, join one, and the (shell-only) list of your meetings.

import { $, setError, setText } from "../dom";
import { createRoom, type Me } from "../api";
import { t } from "../i18n";

export type HomeDeps = { openPrejoin: (room: string, passcode: string) => void };

export function initHome(deps: HomeDeps): void {
  $("create-form").addEventListener("submit", (event) => {
    event.preventDefault();
    void create(deps);
  });
  $("join-form").addEventListener("submit", (event) => {
    event.preventDefault();
    join(deps);
  });
}

export function renderHome(me: Me): void {
  setText("who", me.display_name || me.user_id);
}

async function create(deps: HomeDeps): Promise<void> {
  setError("lobby-error", null);
  const passcode = $<HTMLInputElement>("f-passcode").value;
  try {
    const room = await createRoom(passcode);
    deps.openPrejoin(room, passcode);
  } catch (error) {
    setError("lobby-error", (error as Error).message);
  }
}

function join(deps: HomeDeps): void {
  setError("lobby-error", null);
  const room = $<HTMLInputElement>("f-room").value.trim();
  const passcode = $<HTMLInputElement>("f-join-passcode").value;
  if (!room) {
    setError("lobby-error", t("err.required"));
    return;
  }
  deps.openPrejoin(room, passcode);
}
