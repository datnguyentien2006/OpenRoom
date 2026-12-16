// Welcome: the first screen of an anonymous deployment.
//
// Two symmetrical cards, one job each: start a meeting, or join one. There is
// no account to create, no password to remember, and no server round trip
// until a form is submitted. The host types the meeting ID — the server stores
// exactly that, never a generated substitute — and the hint under the field is
// built from the deployment's own room-ID policy, so the two cannot drift.

import { byId, setError } from "../dom";
import { cleanDisplayName, createRoom, type Issued, type RoomIdRules } from "../api";
import { t } from "../i18n";
import { getDisplayName, saveCredential, setDisplayName, setPendingJoin } from "../session";

export type WelcomeDeps = {
  /** A room was created and this tab now holds the host's credential. */
  onCreated: (issued: Issued, passcode: string) => void;
  /** A person asked to join a room; the credential is minted at pre-join. */
  onJoin: (room: string, passcode: string) => void;
};

let rules: RoomIdRules = { min_len: 4, max_len: 64, require_all_classes: false };

export function initWelcome(deps: WelcomeDeps): void {
  byId("create-form").addEventListener("submit", (event) => {
    event.preventDefault();
    void create(deps);
  });
  byId("join-form").addEventListener("submit", (event) => {
    event.preventDefault();
    join(deps);
  });
  byId("b-random").addEventListener("click", () => {
    byId<HTMLInputElement>("f-new-room").value = randomRoomId();
    setError("welcome-error", null);
  });
  byId("b-pass-gen").addEventListener("click", () => {
    byId<HTMLInputElement>("f-passcode").value = randomPasscode();
    setError("welcome-error", null);
  });
  byId("b-pass-reveal").addEventListener("click", () => {
    const input = byId<HTMLInputElement>("f-passcode");
    input.type = input.type === "password" ? "text" : "password";
    paintPassReveal();
  });
  paintPassReveal();
  document.addEventListener("or:lang", () => {
    paintHint();
    paintPassReveal();
  });
}

/** Keep the passcode reveal control's label and pressed state in step. */
function paintPassReveal(): void {
  const hidden = byId<HTMLInputElement>("f-passcode").type === "password";
  const button = byId("b-pass-reveal");
  button.textContent = t(hidden ? "welcome.showPass" : "welcome.hidePass");
  button.setAttribute("aria-pressed", hidden ? "false" : "true");
}

function paintHint(): void {
  byId("room-hint").textContent = t("welcome.roomIdHint", {
    min: String(rules.min_len),
    max: String(rules.max_len),
  });
}

/** Mirror the deployment's room-ID rules in the form and its hint. */
export function applyRoomIdRules(next: RoomIdRules): void {
  rules = next;
  const field = byId<HTMLInputElement>("f-new-room");
  field.minLength = rules.min_len;
  field.maxLength = rules.max_len;
  byId("room-hint").textContent = t("welcome.roomIdHint", {
    min: String(rules.min_len),
    max: String(rules.max_len),
  });
}

/** Paint the name the tab already knows (an account's, or the last typed one). */
export function renderWelcome(name?: string): void {
  const field = byId<HTMLInputElement>("f-name");
  if (!field.value) field.value = name ?? getDisplayName();
}

/** Fill the join form from a `#join=...` link and put the cursor there. */
export function prefillJoin(room: string, passcode: string): void {
  byId<HTMLInputElement>("f-room").value = room;
  byId<HTMLInputElement>("f-join-passcode").value = passcode;
  const name = byId<HTMLInputElement>("f-name");
  (name.value ? byId("join-form").querySelector("button") : name)?.focus();
  setError("welcome-error", null);
}

function typedName(): string {
  return byId<HTMLInputElement>("f-name").value.trim();
}

function requireName(): string | null {
  const typed = typedName();
  if (!typed) {
    setError("welcome-error", t("err.nameRequired"));
    byId("f-name").focus();
    return null;
  }
  // The stored name is the cleaned one, so the local label, the credential and
  // the server's roster agree on the composed form.
  let name: string;
  try {
    name = cleanDisplayName(typed);
  } catch (error) {
    setError("welcome-error", (error as Error).message);
    byId("f-name").focus();
    return null;
  }
  setError("welcome-error", null);
  setDisplayName(name);
  return name;
}

async function create(deps: WelcomeDeps): Promise<void> {
  const name = requireName();
  if (!name) return;
  const room = byId<HTMLInputElement>("f-new-room").value.trim();
  if (!room) {
    setError("welcome-error", t("err.roomRequired"));
    return;
  }
  const passcode = byId<HTMLInputElement>("f-passcode").value;
  const submit = byId("create-form").querySelector("button");
  if (submit) submit.disabled = true;
  try {
    const issued = await createRoom({ room_id: room, display_name: name, passcode });
    saveCredential({
      room_id: issued.room_id,
      participant_id: issued.participant_id,
      token: issued.token,
      display_name: name,
      passcode,
    });
    deps.onCreated(issued, passcode);
  } catch (error) {
    setError("welcome-error", (error as Error).message);
  } finally {
    if (submit) submit.disabled = false;
  }
}

function join(deps: WelcomeDeps): void {
  const name = requireName();
  if (!name) return;
  const room = byId<HTMLInputElement>("f-room").value.trim();
  if (!room) {
    setError("welcome-error", t("err.roomRequired"));
    return;
  }
  const passcode = byId<HTMLInputElement>("f-join-passcode").value;
  setPendingJoin({ room, passcode });
  deps.onJoin(room, passcode);
}

/**
 * A readable ID with a special character in it, so the generator demonstrates
 * the policy rather than hiding it. Randomness from the platform CSPRNG; the
 * alphabet drops characters that read as each other (0/o, 1/l/i).
 */
function randomRoomId(): string {
  const words = ["Rust", "Sync", "Node", "Huddle", "Meet", "Relay"];
  const symbols = ["#", "!", "@", "%", "^", "&"];
  return `${pick(words)}-${block(4)}${pick(symbols)}${block(3)}`;
}

/** A passcode the host can read aloud: three groups, all from the CSPRNG. */
function randomPasscode(): string {
  return [block(4), block(4), block(4)].join("-");
}

function block(length: number): string {
  const alphabet = "abcdefghjkmnpqrstuvwxyz23456789";
  const out: string[] = [];
  const buffer = new Uint32Array(length);
  crypto.getRandomValues(buffer);
  for (let i = 0; i < length; i++) out.push(alphabet[buffer[i]! % alphabet.length]!);
  return out.join("");
}

function pick<T>(list: readonly T[]): T {
  const buffer = new Uint32Array(1);
  crypto.getRandomValues(buffer);
  return list[buffer[0]! % list.length]!;
}