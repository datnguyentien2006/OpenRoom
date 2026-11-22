// Building the invitation link, as a pure function so the gate can test its
// rules without a browser.
//
// The passcode travels in the URL *fragment* (`#join=...&passcode=...`).
// Browsers never send a fragment to a server, so the passcode stays out of
// request logs, proxy history and the `Referer`. `base` is the page URL the
// link must open: the deployment's `public_base_url` when it sets one (a LAN
// address a phone can reach), otherwise the caller's own origin.

export function buildInviteLink(room: string, passcode: string, base: string): string {
  const params = new URLSearchParams({ join: room });
  if (passcode) params.set("passcode", passcode);
  // A base that already carries a fragment (or a stale one) keeps only its
  // page part: the invitation fragment is the only fragment a link may have.
  const head = base.trim().replace(/#.*$/, "");
  return `${head}#${params.toString()}`;
}