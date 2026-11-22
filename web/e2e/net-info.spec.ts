// The pure rule behind the share screen's "other devices cannot open this link"
// warning: which origins a device on the LAN can never reach.
//
// No browser needed — the predicate is deliberately DOM-free so each rule is
// checked directly, not inferred from a rendered warning.

import { test, expect } from "@playwright/test";
import { isLocalOnlyHost } from "../src/net-info";

test("loopback and link-local hosts are local-only", () => {
  const localOnly = [
    "localhost",
    "app.localhost",
    "127.0.0.1",
    "127.9.9.9",
    "::1",
    "[::1]",
    "0.0.0.0",
    "169.254.10.4",
    "fe80::1",
    "fe80::a00:27ff:fe00:1",
    "",
  ];
  for (const host of localOnly) {
    expect(isLocalOnlyHost(host), `${host || "<empty>"} must be local-only`).toBe(true);
  }
});

test("LAN and public hosts are reachable", () => {
  const reachable = [
    "172.20.10.3",
    "192.168.1.20",
    "10.0.0.5",
    "example.com",
    "8.8.8.8",
    "2001:db8::1",
    "host.local",
  ];
  for (const host of reachable) {
    expect(isLocalOnlyHost(host), `${host} must be reachable`).toBe(false);
  }
});
