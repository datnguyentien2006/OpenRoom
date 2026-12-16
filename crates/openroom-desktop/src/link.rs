//! The invitation link: room ID and passcode in the URL fragment.
//!
//! The format is the web client's, byte for byte (`web/src/screens/share.ts`):
//! `${base}/#join=<room>&passcode=<pass>`, encoded the way `URLSearchParams`
//! encodes — that is the point, because the same string is what the QR shows
//! and what a receiving browser parses. A desktop-only format would produce
//! links the web client could not read.
//!
//! Why the fragment and not the query: a fragment is never sent to a server, so
//! the passcode stays out of request logs, proxy history and `Referer`. The
//! client is the only thing that reads it, and it reads it locally.

/// Percent-encode one value the way `URLSearchParams` does: the
/// `application/x-www-form-urlencoded` set, where a space is `+` and `*`, `-`,
/// `.`, `_` and alphanumerics are the only characters left bare.
pub fn encode_param(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                out.push(byte as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// The inverse of [`encode_param`]. Returns `None` when a `%` escape is
/// truncated or the decoded bytes are not UTF-8 — a malformed link is rejected,
/// not silently half-read.
pub fn decode_param(value: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(value.len());
    let mut chars = value.bytes().peekable();
    while let Some(byte) = chars.next() {
        match byte {
            b'+' => bytes.push(b' '),
            b'%' => {
                let hi = chars.next()?;
                let lo = chars.next()?;
                let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
                bytes.push(hex(hi)? << 4 | hex(lo)?);
            }
            other => bytes.push(other),
        }
    }
    String::from_utf8(bytes).ok()
}

/// The invitation link for a room. `base` is the deployment
/// (`http://host:port`, optional path prefix); the passcode is omitted when it
/// is empty, exactly as the web client does.
pub fn invitation(base: &str, room: &str, passcode: &str) -> String {
    let mut fragment = format!("join={}", encode_param(room));
    if !passcode.is_empty() {
        fragment.push_str("&passcode=");
        fragment.push_str(&encode_param(passcode));
    }
    format!("{}/#{}", base.trim_end_matches('/'), fragment)
}

/// Read a fragment (`join=...&passcode=...`, with or without the leading `#`)
/// back into the fields the welcome form prefills. `None` when there is no
/// `join` key: a link that names no room is not a link this client can use.
pub fn parse_fragment(fragment: &str) -> Option<(String, String)> {
    let body = fragment.strip_prefix('#').unwrap_or(fragment);
    let mut room = None;
    let mut passcode = String::new();
    for pair in body.split('&') {
        let (key, value) = match pair.split_once('=') {
            Some((key, value)) => (key, value),
            None => (pair, ""),
        };
        match key {
            "join" => room = decode_param(value),
            "passcode" => passcode = decode_param(value).unwrap_or_default(),
            _ => {}
        }
    }
    room.map(|room| (room, passcode))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_link_is_the_web_clients_shape() {
        assert_eq!(
            invitation("http://localhost:8080", "hop-1", ""),
            "http://localhost:8080/#join=hop-1"
        );
        assert_eq!(
            invitation("http://localhost:8080", "hop-1", "s3cret"),
            "http://localhost:8080/#join=hop-1&passcode=s3cret"
        );
    }

    #[test]
    fn a_trailing_slash_on_the_base_does_not_double() {
        assert_eq!(
            invitation("http://host:8080/", "r", ""),
            "http://host:8080/#join=r"
        );
        // A deployment mounted under a prefix keeps it.
        assert_eq!(
            invitation("http://host:8080/zr", "r", ""),
            "http://host:8080/zr/#join=r"
        );
    }

    #[test]
    fn ids_with_specials_survive_the_round_trip() {
        // The ID is allowed to contain `#`, `?`, `/`, `&` and a space; the
        // fragment must not confuse any of them for structure.
        for room in ["Rust-Sync#2026", "a b", "a&b=c", "đội-1", "x/y?z"] {
            let link = invitation("http://host", room, "p#w=x");
            let fragment = link.split_once('#').unwrap().1;
            let (got_room, got_pass) = parse_fragment(fragment).unwrap();
            assert_eq!(got_room, room, "room through {link}");
            assert_eq!(got_pass, "p#w=x", "passcode through {link}");
        }
    }

    #[test]
    fn a_fragment_without_a_join_key_is_not_a_link() {
        assert_eq!(parse_fragment("#passcode=x"), None);
        assert_eq!(parse_fragment(""), None);
    }

    #[test]
    fn encoding_matches_urlsearchparams_on_the_characters_that_differ() {
        // `*` stays bare, `~` is escaped, space is `+`: the three places a
        // hand-rolled encoder usually drifts from URLSearchParams.
        assert_eq!(encode_param("a*b~c d"), "a*b%7Ec+d");
        assert_eq!(decode_param("a*b%7Ec+d").unwrap(), "a*b~c d");
    }

    #[test]
    fn a_truncated_escape_is_refused() {
        assert_eq!(decode_param("ab%4"), None);
        assert_eq!(decode_param("ab%zz"), None);
    }
}
