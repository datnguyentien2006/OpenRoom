// Origin facts the share screen needs, as pure functions so the gate can test
// each rule without a browser.
//
// A device on the LAN can only open an invitation link whose host it can route
// to. Loopback (`localhost`, `127.0.0.0/8`, `::1`) and link-local addresses
// never qualify: they name the machine the browser runs on, so a link built on
// them opens here and nowhere else. That is the common dev case — the page is
// served through WSL's localhost forwarding — and it is exactly the case the
// share screen has to warn about.

/** True when `host` (a URL `hostname`, port already stripped) is not reachable
 *  from another device. Bracketed IPv6 literals are accepted. */
export function isLocalOnlyHost(host: string): boolean {
  const h = stripBrackets(host.trim()).toLowerCase();
  if (!h) return true;
  if (h === "localhost" || h.endsWith(".localhost")) return true;
  if (h === "::1" || h === "::" || h === "0.0.0.0") return true;
  if (/^\d{1,3}(\.\d{1,3}){3}$/.test(h)) {
    const [a, b] = h.split(".").map(Number) as [number, number, number, number];
    if (a === 127) return true; // IPv4 loopback
    if (a === 169 && b === 254) return true; // APIPA link-local
    return false;
  }
  if (h.startsWith("fe80:") || h.startsWith("fe80::")) return true; // IPv6 link-local
  return false;
}

function stripBrackets(host: string): string {
  return host.startsWith("[") && host.endsWith("]") ? host.slice(1, -1) : host;
}
