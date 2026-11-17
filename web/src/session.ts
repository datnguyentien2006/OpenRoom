// Session state shared between screens: who is signed in, and a meeting id
// carried in from a `?room=` link before sign-in completes.

import type { Me } from "./api";

export type PendingRoom = { room: string; passcode: string };

let me: Me | null = null;
let pending: PendingRoom | null = null;

export const getMe = (): Me | null => me;
export const setMe = (next: Me | null): void => {
  me = next;
};

export const setPendingRoom = (next: PendingRoom | null): void => {
  pending = next;
};

export function takePendingRoom(): PendingRoom | null {
  const next = pending;
  pending = null;
  return next;
}
