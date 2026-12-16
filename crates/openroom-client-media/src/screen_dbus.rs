//! A D-Bus client for the session bus: hand-rolled, and only as much as the XDG
//! desktop portal's `org.freedesktop.portal.ScreenCast` interface needs.
//!
//! Wayland has no "open this display" call an unprivileged app may make. The
//! desktop hands a screen out through the portal, and the portal's transport is
//! the user's session bus. This module is that transport: the wire codec, SASL
//! `EXTERNAL` authentication, `Hello`, `AddMatch`, a blocking method call that
//! matches its reply by serial, and `recvmsg`/`SCM_RIGHTS` so the PipeWire
//! descriptor the portal returns arrives as a descriptor. What to *ask* the
//! portal (which sources, which cursor mode, how to turn that descriptor into
//! frames) belongs to the adapter above this file and is not here.
//!
//! # Why hand-rolled, and not a crate
//!
//! `zbus`, `dbus` and `ashpd` are all absent from `Cargo.lock`, and they are not
//! going to be added. This tree deliberately removed the `zbus`/`zvariant`
//! family once already (`docs/desktop-rust-inventory.md`, "One iced feature
//! deliberately not enabled"): four crates with "unmaintained, no safe upgrade"
//! advisories, compiled into every Linux build. `ashpd` sits on top of that
//! family, and `dbus`/`libdbus-sys` needs `libdbus-1-dev` present at compile
//! time - and this workspace has no sudo (`docs/system-changes.md`), the same
//! constraint that pushed `camera_pipewire.rs` to `dlopen` and `camera_v4l.rs`
//! to a hand-written UAPI binding. What is left is the socket, `libc` and std,
//! and that is what this file uses: it adds **no crate**, so `cargo deny` and
//! `cargo audit` are unchanged.
//!
//! # What the codec covers
//!
//! Every type this interface touches: `y b n q i u x t d s o g h v`, arrays of
//! any of them, dict entries (`a{sv}` is the portal's whole options vocabulary)
//! and structs (`a(ua{sv})` is `Start`'s reply). Alignment follows the wire
//! specification: 2 bytes for `n`/`q`, 4 for `b i u s o a h`, 8 for `x t d`,
//! every struct and every dict entry; strings, object paths and signatures are a
//! `U32` length, the bytes, then one NUL. Bodies are marshaled as though they
//! began at an 8-aligned offset, which is where `decode_message` puts them, so
//! one byte vector means the same offsets in both directions.
//!
//! # What it does not cover
//!
//! - **Outgoing descriptors.** `ScreenCast` only returns one
//!   (`OpenPipeWireRemote`), and it arrives through `SCM_RIGHTS` on the read
//!   side. `build_method_call` refuses a body carrying a `UnixFd` rather than
//!   send an index no `UNIX_FDS` header describes.
//! - **Big-endian buses.** The first byte is validated as `'l'`; anything else is
//!   refused by name.
//! - **`DBUS_COOKIE_SHA1`.** A bus that refuses `EXTERNAL` is reported, not
//!   negotiated with: the cookie needs a keyring secret this client has no reason
//!   to read.
//! - **An empty container inside a variant.** The wire needs the element type and
//!   an empty value cannot state one (`Value::signature` returns a deliberately
//!   incomplete `"a"`/`"a{}"`), so such a variant is refused with that reason.
//!
//! `lib.rs` gates the module on `target_os = "linux"`, `target_arch = "x86_64"`
//! and `feature = "screen-portal"`, so it assumes Linux throughout and carries
//! no `cfg` of its own.
//!
//! **UNVERIFIED.** This venue has no portal service and no session bus, so no
//! line below has ever run against a real bus. The codec is verified by the
//! round-trip tests at the bottom of this file; the socket, SASL and fd paths are
//! compile-checked only. The live check is a manual step
//! (`docs/desktop-manual-checklist.md`).

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::mem::size_of;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

/// The type `h` travels as: an index into the message's descriptor array, which
/// is why a raw C `int` is the honest Rust type for it.
pub type RawFd = std::os::fd::RawFd;

// -- wire constants (D-Bus specification, "Message Format") -------------------

const ENDIAN_LITTLE: u8 = b'l';
const PROTOCOL_VERSION: u8 = 1;

const TYPE_METHOD_CALL: u8 = 1;
const TYPE_METHOD_RETURN: u8 = 2;
const TYPE_ERROR: u8 = 3;
const TYPE_SIGNAL: u8 = 4;

const FIELD_PATH: u8 = 1;
const FIELD_INTERFACE: u8 = 2;
const FIELD_MEMBER: u8 = 3;
const FIELD_ERROR_NAME: u8 = 4;
const FIELD_REPLY_SERIAL: u8 = 5;
const FIELD_DESTINATION: u8 = 6;
const FIELD_SENDER: u8 = 7;
const FIELD_SIGNATURE: u8 = 8;
const FIELD_UNIX_FDS: u8 = 9;

/// The fixed part of a header: endianness, type, flags, version, body length,
/// serial, and the length of the header-fields array.
const HEADER_LEN: usize = 16;

/// D-Bus allows 32 levels of nesting; refusing deeper signatures is cheaper than
/// recursing into a stack overflow on a hostile one.
const MAX_SIGNATURE_DEPTH: usize = 32;

/// The specification's ceiling for one message; a header claiming more is a
/// corrupt frame, not a large one.
const MAX_MESSAGE_LEN: usize = 128 * 1024 * 1024;

/// Bytes buffered while waiting for the rest of a message. The portal's replies
/// are kilobytes; anything past this without a complete frame is garbage.
const MAX_INBOUND: usize = 8 * 1024 * 1024;

/// Descriptors one `recvmsg` control buffer holds. The portal sends one.
const MAX_FDS: usize = 64;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// A portal request answers with a handle immediately; the user's dialog answer
/// arrives later as a signal. So a call that takes longer than this is a hung bus.
const CALL_TIMEOUT: Duration = Duration::from_secs(25);

/// `next_message` is called with the caller's own patience, but a duration this
/// long would overflow `Instant + Duration`, so it is clamped.
const MAX_WAIT: Duration = Duration::from_secs(3600);

/// The bus driver, for `Hello`, `AddMatch` and `RemoveMatch`.
const DBUS_SERVICE: &str = "org.freedesktop.DBus";

/// The one signal the ScreenCast flow waits for. A `ScreenCast` method answers
/// with a request handle, and the request object (not the `ScreenCast`
/// interface) is what eventually sends `Response`, so the rule names
/// `org.freedesktop.portal.Request`. `connect_session` subscribes to it; `call`
/// matches replies by serial either way, so a missing rule would cost traffic,
/// not correctness.
const PORTAL_RESPONSE_MATCH: &str =
    "type='signal',interface='org.freedesktop.portal.Request',member='Response'";

// -- values -------------------------------------------------------------------

/// One D-Bus value. The variant list is deliberately flat: every wire type that
/// is not a container gets a variant of its own, so a malformed reply becomes a
/// `Value` a caller can refuse rather than a panic here.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Byte(u8),
    Bool(bool),
    U16(u16),
    I16(i16),
    U32(u32),
    I32(i32),
    U64(u64),
    I64(i64),
    F64(f64),
    String(String),
    ObjectPath(String),
    Signature(String),
    UnixFd(RawFd),
    Variant(Box<Value>),
    Array(Vec<Value>),
    Dict(Vec<(Value, Value)>),
    Struct(Vec<Value>),
}

impl Value {
    /// The type string this value would be marshaled as.
    ///
    /// An empty container cannot state its element type, so it returns the
    /// container prefix alone (`"a"`, `"a{}"`) - incomplete on purpose, because
    /// claiming `"as"` for an empty array would be a guess. Marshaling takes the
    /// signature from the caller instead, so nothing downstream has to guess.
    pub fn signature(&self) -> String {
        match self {
            Self::Byte(_) => "y".to_string(),
            Self::Bool(_) => "b".to_string(),
            Self::I16(_) => "n".to_string(),
            Self::U16(_) => "q".to_string(),
            Self::U32(_) => "u".to_string(),
            Self::I32(_) => "i".to_string(),
            Self::I64(_) => "x".to_string(),
            Self::U64(_) => "t".to_string(),
            Self::F64(_) => "d".to_string(),
            Self::String(_) => "s".to_string(),
            Self::ObjectPath(_) => "o".to_string(),
            Self::Signature(_) => "g".to_string(),
            Self::UnixFd(_) => "h".to_string(),
            Self::Variant(_) => "v".to_string(),
            Self::Array(items) => match items.first() {
                Some(first) => format!("a{}", first.signature()),
                None => "a".to_string(),
            },
            Self::Dict(entries) => match entries.first() {
                Some((key, value)) => format!("a{{{}{}}}", key.signature(), value.signature()),
                None => "a{}".to_string(),
            },
            Self::Struct(fields) => {
                let mut signature = String::from("(");
                for field in fields {
                    signature.push_str(&field.signature());
                }
                signature.push(')');
                signature
            }
        }
    }
}

/// The byte length of one complete type at the front of `signature`.
fn type_len_at(signature: &[u8], depth: usize) -> Result<usize, String> {
    if depth > MAX_SIGNATURE_DEPTH {
        return Err(format!(
            "a signature nests deeper than the {MAX_SIGNATURE_DEPTH} levels D-Bus allows"
        ));
    }
    let first = match signature.first() {
        Some(first) => *first,
        None => return Err("a signature ended where a complete type was expected".to_string()),
    };
    match first {
        b'a' => Ok(1 + type_len_at(&signature[1..], depth + 1)?),
        b'(' | b'{' => {
            let close = if first == b'(' { b')' } else { b'}' };
            let mut level = 0usize;
            for (index, byte) in signature.iter().enumerate() {
                match *byte {
                    b'(' | b'{' => level += 1,
                    b')' | b'}' => {
                        level -= 1;
                        if level == 0 {
                            if *byte != close {
                                return Err(format!(
                                    "a signature opens {} and closes {}",
                                    first as char, *byte as char
                                ));
                            }
                            return Ok(index + 1);
                        }
                    }
                    _ => {}
                }
            }
            Err(format!(
                "a signature opens {} and never closes it",
                first as char
            ))
        }
        code if is_basic_code(code) => Ok(1),
        other => Err(format!("{:?} is not a D-Bus type code", other as char)),
    }
}

fn type_len(signature: &[u8]) -> Result<usize, String> {
    type_len_at(signature, 0)
}

fn is_basic_code(code: u8) -> bool {
    matches!(
        code,
        b'y' | b'b'
            | b'n'
            | b'q'
            | b'i'
            | b'u'
            | b'x'
            | b't'
            | b'd'
            | b's'
            | b'o'
            | b'g'
            | b'h'
            | b'v'
    )
}

/// Where a value of this type begins: 8 for structs and dict entries, 4 for an
/// array (its length is a `U32`), otherwise the scalar's own alignment.
fn align_of_type(ty: &str) -> Result<usize, String> {
    match ty.as_bytes().first().copied() {
        Some(b'(') | Some(b'{') => Ok(8),
        Some(b'a') => Ok(4),
        Some(code) => align_of_code(code),
        None => Err("an empty signature names no type".to_string()),
    }
}

fn align_of_code(code: u8) -> Result<usize, String> {
    match code {
        b'y' | b'g' | b'v' => Ok(1),
        b'n' | b'q' => Ok(2),
        b'b' | b'i' | b'u' | b's' | b'o' | b'h' => Ok(4),
        b'x' | b't' | b'd' => Ok(8),
        other => Err(format!("{:?} is not a D-Bus type code", other as char)),
    }
}

fn mismatch(ty: &str, value: &Value) -> String {
    format!(
        "a {ty} value was given {value:?} (whose signature is {:?})",
        value.signature()
    )
}

// -- writing ------------------------------------------------------------------

struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    fn new() -> Self {
        Self { buf: Vec::new() }
    }

    fn pad(&mut self, align: usize) {
        debug_assert!(align.is_power_of_two(), "alignment is a power of two");
        while !self.buf.len().is_multiple_of(align) {
            self.buf.push(0);
        }
    }

    fn put_u8(&mut self, value: u8) {
        self.buf.push(value);
    }

    fn put_u16(&mut self, value: u16) {
        self.buf.extend_from_slice(&value.to_le_bytes());
    }

    fn put_u32(&mut self, value: u32) {
        self.buf.extend_from_slice(&value.to_le_bytes());
    }

    fn put_u64(&mut self, value: u64) {
        self.buf.extend_from_slice(&value.to_le_bytes());
    }

    fn put_bytes(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    fn put_string(&mut self, text: &str) -> Result<(), String> {
        if text.contains('\0') {
            return Err("a D-Bus string cannot contain a NUL byte".to_string());
        }
        let len = u32::try_from(text.len())
            .map_err(|_| "a string longer than 4 GiB is not a D-Bus string".to_string())?;
        self.put_u32(len);
        self.put_bytes(text.as_bytes());
        self.put_u8(0);
        Ok(())
    }
}

/// Marshal one value at the current position, padding to its alignment first.
///
/// `fds` collects the descriptors of any `UnixFd` value in the order they appear;
/// each is written as its own index, which is what the wire carries. The marshaled
/// body therefore starts at an 8-aligned offset and every inner offset matches the
/// position the value will have in a message.
fn write_value(
    writer: &mut Writer,
    ty: &str,
    value: &Value,
    fds: &mut Vec<RawFd>,
) -> Result<(), String> {
    let align = align_of_type(ty)?;
    writer.pad(align);
    match ty.as_bytes().first().copied() {
        Some(b'y') => match value {
            Value::Byte(byte) => {
                writer.put_u8(*byte);
                Ok(())
            }
            other => Err(mismatch(ty, other)),
        },
        Some(b'b') => match value {
            Value::Bool(flag) => {
                writer.put_u32(u32::from(*flag));
                Ok(())
            }
            other => Err(mismatch(ty, other)),
        },
        Some(b'n') => match value {
            Value::I16(number) => {
                writer.put_u16(*number as u16);
                Ok(())
            }
            other => Err(mismatch(ty, other)),
        },
        Some(b'q') => match value {
            Value::U16(number) => {
                writer.put_u16(*number);
                Ok(())
            }
            other => Err(mismatch(ty, other)),
        },
        Some(b'i') => match value {
            Value::I32(number) => {
                writer.put_u32(*number as u32);
                Ok(())
            }
            other => Err(mismatch(ty, other)),
        },
        Some(b'u') => match value {
            Value::U32(number) => {
                writer.put_u32(*number);
                Ok(())
            }
            other => Err(mismatch(ty, other)),
        },
        Some(b'x') => match value {
            Value::I64(number) => {
                writer.put_u64(*number as u64);
                Ok(())
            }
            other => Err(mismatch(ty, other)),
        },
        Some(b't') => match value {
            Value::U64(number) => {
                writer.put_u64(*number);
                Ok(())
            }
            other => Err(mismatch(ty, other)),
        },
        Some(b'd') => match value {
            Value::F64(number) => {
                writer.put_u64(number.to_bits());
                Ok(())
            }
            other => Err(mismatch(ty, other)),
        },
        Some(b's') => match value {
            Value::String(text) => writer.put_string(text),
            other => Err(mismatch(ty, other)),
        },
        Some(b'o') => match value {
            Value::ObjectPath(path) => writer.put_string(path),
            other => Err(mismatch(ty, other)),
        },
        Some(b'g') => match value {
            Value::Signature(signature) => {
                if signature.len() > u8::MAX as usize {
                    return Err(
                        "a signature longer than 255 bytes is not a D-Bus signature".to_string()
                    );
                }
                writer.put_u8(signature.len() as u8);
                writer.put_bytes(signature.as_bytes());
                writer.put_u8(0);
                Ok(())
            }
            other => Err(mismatch(ty, other)),
        },
        Some(b'h') => match value {
            Value::UnixFd(fd) => {
                let index = u32::try_from(fds.len())
                    .map_err(|_| "more than 4 GiB of descriptors in one message".to_string())?;
                fds.push(*fd);
                writer.put_u32(index);
                Ok(())
            }
            other => Err(mismatch(ty, other)),
        },
        Some(b'v') => match value {
            Value::Variant(inner) => {
                let inner_ty = inner.signature();
                match type_len(inner_ty.as_bytes()) {
                    Ok(len) if len == inner_ty.len() => {}
                    _ => {
                        return Err(format!(
                            "a variant cannot carry an empty container: {inner_ty:?} states no \
                             element type"
                        ));
                    }
                }
                if inner_ty.len() > u8::MAX as usize {
                    return Err(
                        "a signature longer than 255 bytes is not a D-Bus signature".to_string()
                    );
                }
                writer.put_u8(inner_ty.len() as u8);
                writer.put_bytes(inner_ty.as_bytes());
                writer.put_u8(0);
                write_value(writer, &inner_ty, inner, fds)
            }
            other => Err(mismatch(ty, other)),
        },
        Some(b'a') => {
            if ty.as_bytes().get(1) == Some(&b'{') {
                write_dict(writer, ty, value, fds)
            } else {
                write_array(writer, ty, value, fds)
            }
        }
        Some(b'(') => write_struct(writer, ty, value, fds),
        _ => Err(format!("{ty:?} is not a type this writer knows")),
    }
}

fn write_array(
    writer: &mut Writer,
    ty: &str,
    value: &Value,
    fds: &mut Vec<RawFd>,
) -> Result<(), String> {
    let element = &ty[1..];
    if element.is_empty() {
        return Err(format!("{ty:?} names no element type"));
    }
    let element_align = align_of_type(element)?;
    let items = match value {
        Value::Array(items) => items,
        other => return Err(mismatch(ty, other)),
    };
    let len_at = writer.buf.len();
    writer.put_u32(0); // length, patched once the elements are written
    writer.pad(element_align);
    let data = writer.buf.len();
    for item in items {
        write_value(writer, element, item, fds)?;
    }
    let len = u32::try_from(writer.buf.len() - data)
        .map_err(|_| "an array longer than 4 GiB is not a D-Bus array".to_string())?;
    writer.buf[len_at..len_at + 4].copy_from_slice(&len.to_le_bytes());
    Ok(())
}

fn write_dict(
    writer: &mut Writer,
    ty: &str,
    value: &Value,
    fds: &mut Vec<RawFd>,
) -> Result<(), String> {
    if !ty.ends_with('}') || ty.len() < 4 {
        return Err(format!("{ty:?} is not a complete dict-entry array"));
    }
    let inner = &ty[2..ty.len() - 1];
    let key_len = type_len(inner.as_bytes())?;
    let key_ty = &inner[..key_len];
    let value_ty = &inner[key_len..];
    if value_ty.is_empty() || type_len(value_ty.as_bytes())? != value_ty.len() {
        return Err(format!(
            "{ty:?} does not name exactly one key and one value type"
        ));
    }
    let entries = match value {
        Value::Dict(entries) => entries,
        other => return Err(mismatch(ty, other)),
    };
    let len_at = writer.buf.len();
    writer.put_u32(0);
    writer.pad(8); // a dict entry begins 8-aligned
    let data = writer.buf.len();
    for (key, entry) in entries {
        writer.pad(8);
        write_value(writer, key_ty, key, fds)?;
        write_value(writer, value_ty, entry, fds)?;
    }
    let len = u32::try_from(writer.buf.len() - data)
        .map_err(|_| "a dictionary longer than 4 GiB is not a D-Bus array".to_string())?;
    writer.buf[len_at..len_at + 4].copy_from_slice(&len.to_le_bytes());
    Ok(())
}

fn write_struct(
    writer: &mut Writer,
    ty: &str,
    value: &Value,
    fds: &mut Vec<RawFd>,
) -> Result<(), String> {
    if !ty.ends_with(')') {
        return Err(format!("{ty:?} is not a complete struct"));
    }
    let inner = &ty[1..ty.len() - 1];
    if inner.is_empty() {
        return Err("D-Bus has no value for a struct with no fields".to_string());
    }
    let fields = match value {
        Value::Struct(fields) => fields,
        other => return Err(mismatch(ty, other)),
    };
    let mut rest = inner;
    let mut index = 0usize;
    while !rest.is_empty() {
        let len = type_len(rest.as_bytes())?;
        let (field_ty, tail) = rest.split_at(len);
        let field = fields
            .get(index)
            .ok_or_else(|| format!("{ty:?} has more fields than the {} given", fields.len()))?;
        write_value(writer, field_ty, field, fds)?;
        rest = tail;
        index += 1;
    }
    if index != fields.len() {
        return Err(format!(
            "{ty:?} takes {index} field(s) and {} were given",
            fields.len()
        ));
    }
    Ok(())
}

fn marshal_into(signature: &str, body: &[Value], fds: &mut Vec<RawFd>) -> Result<Vec<u8>, String> {
    let mut writer = Writer::new();
    let mut rest = signature;
    let mut index = 0usize;
    while !rest.is_empty() {
        let len = type_len(rest.as_bytes())?;
        let (ty, tail) = rest.split_at(len);
        let value = body.get(index).ok_or_else(|| {
            format!(
                "signature {signature:?} takes more than the {} value(s) given",
                body.len()
            )
        })?;
        write_value(&mut writer, ty, value, fds)?;
        rest = tail;
        index += 1;
    }
    if index != body.len() {
        return Err(format!(
            "{signature:?} takes {index} value(s) and {} were given",
            body.len()
        ));
    }
    Ok(writer.buf)
}

/// Marshal a body, in the offsets it will have in a message: the first value
/// begins at an 8-aligned position.
///
/// A `UnixFd` is written as its index in this body's descriptor list (0, 1, ...),
/// because that is what the wire carries; `Message::fds` is where descriptors
/// actually arrive. `build_method_call` refuses such a body: it cannot return the
/// descriptors it would have to attach.
pub fn marshal_body(signature: &str, body: &[Value]) -> Result<Vec<u8>, String> {
    let mut fds = Vec::new();
    marshal_into(signature, body, &mut fds)
}

// -- reading ------------------------------------------------------------------

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn pad(&mut self, align: usize) -> Result<(), String> {
        if align <= 1 {
            return Ok(());
        }
        let rem = self.pos % align;
        if rem == 0 {
            return Ok(());
        }
        self.take(align - rem).map(|_| ())
    }

    fn take(&mut self, count: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(count)
            .ok_or_else(|| format!("a {count}-byte read overflows the position"))?;
        if end > self.buf.len() {
            return Err(format!(
                "a {count}-byte read needs {} more byte(s) than this buffer holds",
                end - self.buf.len()
            ));
        }
        let buf: &'a [u8] = self.buf;
        let bytes = &buf[self.pos..end];
        self.pos = end;
        Ok(bytes)
    }

    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, String> {
        let bytes = self.take(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn u32(&mut self) -> Result<u32, String> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn u64(&mut self) -> Result<u64, String> {
        let bytes = self.take(8)?;
        Ok(u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    fn string(&mut self) -> Result<String, String> {
        let len = self.u32()? as usize;
        let bytes = self.take(len)?;
        if self.u8()? != 0 {
            return Err("a string was not NUL-terminated".to_string());
        }
        let text =
            std::str::from_utf8(bytes).map_err(|e| format!("a string is not valid UTF-8: {e}"))?;
        if text.contains('\0') {
            return Err("a string contains an interior NUL".to_string());
        }
        Ok(text.to_string())
    }

    fn signature(&mut self) -> Result<String, String> {
        let len = self.u8()? as usize;
        let bytes = self.take(len)?;
        if self.u8()? != 0 {
            return Err("a signature was not NUL-terminated".to_string());
        }
        let text = std::str::from_utf8(bytes)
            .map_err(|e| format!("a signature is not valid UTF-8: {e}"))?;
        Ok(text.to_string())
    }
}

/// Read one value at the current position, padding to its alignment first.
///
/// Every length the wire states is checked against the bytes actually present
/// before it is used, so a truncated or hostile body is an `Err`, not an
/// out-of-bounds read or a multi-gigabyte allocation.
fn read_value(reader: &mut Reader<'_>, ty: &str, depth: usize) -> Result<Value, String> {
    if depth > MAX_SIGNATURE_DEPTH {
        return Err(format!(
            "a value nests deeper than the {MAX_SIGNATURE_DEPTH} levels D-Bus allows"
        ));
    }
    let align = align_of_type(ty)?;
    reader.pad(align)?;
    match ty.as_bytes().first().copied() {
        Some(b'y') => Ok(Value::Byte(reader.u8()?)),
        Some(b'b') => match reader.u32()? {
            0 => Ok(Value::Bool(false)),
            1 => Ok(Value::Bool(true)),
            other => Err(format!("a bool read as {other}, which is neither 0 nor 1")),
        },
        Some(b'n') => Ok(Value::I16(reader.u16()? as i16)),
        Some(b'q') => Ok(Value::U16(reader.u16()?)),
        Some(b'i') => Ok(Value::I32(reader.u32()? as i32)),
        Some(b'u') => Ok(Value::U32(reader.u32()?)),
        Some(b'x') => Ok(Value::I64(reader.u64()? as i64)),
        Some(b't') => Ok(Value::U64(reader.u64()?)),
        Some(b'd') => Ok(Value::F64(f64::from_bits(reader.u64()?))),
        Some(b's') => Ok(Value::String(reader.string()?)),
        Some(b'o') => Ok(Value::ObjectPath(reader.string()?)),
        Some(b'g') => Ok(Value::Signature(reader.signature()?)),
        Some(b'h') => Ok(Value::UnixFd(reader.u32()? as RawFd)),
        Some(b'v') => {
            let inner_ty = reader.signature()?;
            let declared = type_len(inner_ty.as_bytes()).map_err(|e| {
                format!("a variant states {inner_ty:?}, which is not a complete type: {e}")
            })?;
            if declared != inner_ty.len() {
                return Err(format!(
                    "a variant states {inner_ty:?}, which is more than one complete type"
                ));
            }
            let inner = read_value(reader, &inner_ty, depth + 1)?;
            Ok(Value::Variant(Box::new(inner)))
        }
        Some(b'a') => read_array(reader, ty, depth),
        Some(b'(') => read_struct(reader, ty, depth),
        _ => Err(format!("{ty:?} is not a type this reader knows")),
    }
}

fn read_array(reader: &mut Reader<'_>, ty: &str, depth: usize) -> Result<Value, String> {
    let element = &ty[1..];
    if element.is_empty() {
        return Err(format!("{ty:?} names no element type"));
    }
    let element_align = align_of_type(element)?;
    let len = reader.u32()? as usize;
    reader.pad(element_align)?;
    let end = reader
        .pos
        .checked_add(len)
        .ok_or_else(|| format!("an array claiming {len} bytes overflows the position"))?;
    if end > reader.buf.len() {
        return Err(format!(
            "an array claims {len} byte(s) and only {} remain",
            reader.buf.len() - reader.pos
        ));
    }
    if let Some(b'{') = ty.as_bytes().get(1).copied() {
        if !ty.ends_with('}') || ty.len() < 4 {
            return Err(format!("{ty:?} is not a complete dict-entry array"));
        }
        let inner = &ty[2..ty.len() - 1];
        let key_len = type_len(inner.as_bytes())?;
        let key_ty = &inner[..key_len];
        let value_ty = &inner[key_len..];
        if value_ty.is_empty() || type_len(value_ty.as_bytes())? != value_ty.len() {
            return Err(format!(
                "{ty:?} does not name exactly one key and one value type"
            ));
        }
        let mut entries = Vec::new();
        while reader.pos < end {
            let before = reader.pos;
            reader.pad(8)?;
            let key = read_value(reader, key_ty, depth + 1)?;
            let value = read_value(reader, value_ty, depth + 1)?;
            if reader.pos == before {
                return Err("a dict entry read no bytes".to_string());
            }
            entries.push((key, value));
        }
        if reader.pos != end {
            return Err(format!(
                "a dict-entry array ended {} byte(s) past its length",
                reader.pos - end
            ));
        }
        Ok(Value::Dict(entries))
    } else {
        let mut items = Vec::new();
        while reader.pos < end {
            let before = reader.pos;
            let item = read_value(reader, element, depth + 1)?;
            if reader.pos == before {
                return Err("an array element read no bytes".to_string());
            }
            items.push(item);
        }
        if reader.pos != end {
            return Err(format!(
                "an array ended {} byte(s) past its length",
                reader.pos - end
            ));
        }
        Ok(Value::Array(items))
    }
}

fn read_struct(reader: &mut Reader<'_>, ty: &str, depth: usize) -> Result<Value, String> {
    if !ty.ends_with(')') {
        return Err(format!("{ty:?} is not a complete struct"));
    }
    let inner = &ty[1..ty.len() - 1];
    if inner.is_empty() {
        return Err("D-Bus has no value for a struct with no fields".to_string());
    }
    let mut fields = Vec::new();
    let mut rest = inner;
    while !rest.is_empty() {
        let len = type_len(rest.as_bytes())?;
        let (field_ty, tail) = rest.split_at(len);
        fields.push(read_value(reader, field_ty, depth + 1)?);
        rest = tail;
    }
    Ok(Value::Struct(fields))
}

/// Read a body from the bytes at the offsets they have in a message.
///
/// A `UnixFd` reads back as the index the wire carried, not as a descriptor:
/// descriptors arrive out of band, on `Message::fds`.
pub fn unmarshal_body(signature: &str, bytes: &[u8]) -> Result<Vec<Value>, String> {
    let mut reader = Reader::new(bytes);
    let mut body = Vec::new();
    let mut rest = signature;
    while !rest.is_empty() {
        let len = type_len(rest.as_bytes())?;
        let (ty, tail) = rest.split_at(len);
        body.push(read_value(&mut reader, ty, 0)?);
        rest = tail;
    }
    if reader.pos != bytes.len() {
        return Err(format!(
            "{} byte(s) follow the last value of {signature:?}",
            bytes.len() - reader.pos
        ));
    }
    Ok(body)
}

// -- names --------------------------------------------------------------------

fn is_object_path(path: &str) -> bool {
    if path == "/" {
        return true;
    }
    if !path.starts_with('/') {
        return false;
    }
    path[1..].split('/').all(|part| {
        !part.is_empty()
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    })
}

fn is_dotted_name(name: &str, allow_unique: bool) -> bool {
    let (body, unique) = match name.strip_prefix(':') {
        Some(rest) => (rest, true),
        None => (name, false),
    };
    if unique && !allow_unique {
        return false;
    }
    if body.is_empty() {
        return false;
    }
    body.split('.').all(|part| {
        let mut bytes = part.bytes();
        match bytes.next() {
            Some(first)
                if first.is_ascii_alphabetic()
                    || first == b'_'
                    || (unique && first.is_ascii_digit()) => {}
            _ => return false,
        }
        bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || (unique && byte == b'-'))
    })
}

fn is_interface_name(name: &str) -> bool {
    is_dotted_name(name, false)
}

fn is_member_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    match bytes.next() {
        Some(first) if first.is_ascii_alphabetic() || first == b'_' => {}
        _ => return false,
    }
    bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

// -- a method call ------------------------------------------------------------

fn write_header_field(
    writer: &mut Writer,
    code: u8,
    signature: &str,
    value: &Value,
) -> Result<(), String> {
    writer.pad(8);
    writer.put_u8(code);
    writer.put_u8(
        u8::try_from(signature.len())
            .map_err(|_| "a header field signature longer than 255 bytes".to_string())?,
    );
    writer.put_bytes(signature.as_bytes());
    writer.put_u8(0);
    let mut no_fds = Vec::new();
    write_value(writer, signature, value, &mut no_fds)
}

/// One `METHOD_CALL` message, in full: the fixed header, the header fields the
/// caller's names need, and the marshaled body.
///
/// Field order follows the field codes (path, interface, member, destination,
/// signature). `DESTINATION` is omitted when `destination` is empty, and
/// `SIGNATURE` when the body is empty, because the specification defines the
/// field's absence as "no body" rather than "empty body".
pub fn build_method_call(
    serial: u32,
    destination: &str,
    path: &str,
    interface: &str,
    member: &str,
    signature: &str,
    body: &[Value],
) -> Result<Vec<u8>, String> {
    if !is_object_path(path) {
        return Err(format!("{path:?} is not a D-Bus object path"));
    }
    if !is_interface_name(interface) {
        return Err(format!("{interface:?} is not a D-Bus interface name"));
    }
    if !is_member_name(member) {
        return Err(format!("{member:?} is not a D-Bus member name"));
    }
    if !destination.is_empty() && !is_dotted_name(destination, true) {
        return Err(format!("{destination:?} is not a D-Bus bus name"));
    }

    let mut fds = Vec::new();
    let body_bytes = marshal_into(signature, body, &mut fds)?;
    if !fds.is_empty() {
        return Err(
            "a method call cannot carry descriptors here: the header would have to declare them \
             and this builder returns only bytes"
                .to_string(),
        );
    }

    let mut fields = Writer::new();
    write_header_field(
        &mut fields,
        FIELD_PATH,
        "o",
        &Value::ObjectPath(path.to_string()),
    )?;
    write_header_field(
        &mut fields,
        FIELD_INTERFACE,
        "s",
        &Value::String(interface.to_string()),
    )?;
    write_header_field(
        &mut fields,
        FIELD_MEMBER,
        "s",
        &Value::String(member.to_string()),
    )?;
    if !destination.is_empty() {
        write_header_field(
            &mut fields,
            FIELD_DESTINATION,
            "s",
            &Value::String(destination.to_string()),
        )?;
    }
    if !signature.is_empty() {
        write_header_field(
            &mut fields,
            FIELD_SIGNATURE,
            "g",
            &Value::Signature(signature.to_string()),
        )?;
    }

    let mut message = Writer::new();
    message.put_u8(ENDIAN_LITTLE);
    message.put_u8(TYPE_METHOD_CALL);
    message.put_u8(0); // no flags: this client never asks for a no-reply call
    message.put_u8(PROTOCOL_VERSION);
    message.put_u32(
        u32::try_from(body_bytes.len())
            .map_err(|_| "a body longer than 4 GiB is not a D-Bus message".to_string())?,
    );
    message.put_u32(serial);
    message.put_u32(
        u32::try_from(fields.buf.len())
            .map_err(|_| "header fields longer than 4 GiB".to_string())?,
    );
    message.pad(8);
    if message.buf.len() != HEADER_LEN {
        return Err(format!(
            "the fixed header came to {} bytes instead of {HEADER_LEN}",
            message.buf.len()
        ));
    }
    message.put_bytes(&fields.buf);
    message.pad(8);
    message.put_bytes(&body_bytes);
    Ok(message.buf)
}

// -- reading a message --------------------------------------------------------

fn align_up(value: usize, align: usize) -> Option<usize> {
    let rem = value % align;
    if rem == 0 {
        Some(value)
    } else {
        value.checked_add(align - rem)
    }
}

fn le_u32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

/// Decode one complete message from the front of `buf`.
///
/// `fds` is the descriptors that arrived with these bytes; the message's
/// `UNIX_FDS` header field says how many of them belong to it, and they are taken
/// from the front of the queue in arrival order. `None` means the caller has no
/// descriptor channel at all (the public `decode_message`), in which case the
/// count is ignored and `Message::fds` stays empty. `fd_agreed` only softens the
/// error raised when fewer descriptors arrived than were declared.
fn decode_frame(
    buf: &[u8],
    fds: Option<&mut VecDeque<RawFd>>,
    fd_agreed: Option<bool>,
) -> Result<Option<(Message, usize)>, String> {
    if buf.len() < HEADER_LEN {
        return Ok(None);
    }
    if buf[0] != ENDIAN_LITTLE {
        return Err(format!(
            "the message starts with {:?}; this client only reads the little-endian ('l') wire \
             format",
            buf[0] as char
        ));
    }
    let msg_type = buf[1];
    let version = buf[3];
    match msg_type {
        TYPE_METHOD_CALL | TYPE_METHOD_RETURN | TYPE_ERROR | TYPE_SIGNAL => {}
        other => {
            return Err(format!(
                "message type {other} is not one of the four D-Bus types"
            ));
        }
    }
    if version != PROTOCOL_VERSION {
        return Err(format!(
            "D-Bus protocol version {version} is not {PROTOCOL_VERSION}"
        ));
    }
    let body_len = le_u32(buf, 4) as usize;
    let serial = le_u32(buf, 8);
    let fields_len = le_u32(buf, 12) as usize;
    if body_len > MAX_MESSAGE_LEN || fields_len > MAX_MESSAGE_LEN {
        return Err(format!(
            "a message claims a {fields_len}-byte header and a {body_len}-byte body, past the \
             {MAX_MESSAGE_LEN}-byte limit"
        ));
    }
    let body_start = align_up(HEADER_LEN + fields_len, 8)
        .ok_or_else(|| "a message's body offset overflows a usize".to_string())?;
    let total = body_start
        .checked_add(body_len)
        .ok_or_else(|| "a message's total length overflows a usize".to_string())?;
    if buf.len() < total {
        return Ok(None);
    }

    let mut reader = Reader::new(&buf[HEADER_LEN..HEADER_LEN + fields_len]);
    let mut path = String::new();
    let mut interface = String::new();
    let mut member = String::new();
    let mut destination = String::new();
    let mut sender = String::new();
    let mut signature = String::new();
    let mut reply_serial = 0u32;
    let mut unix_fds = 0u32;
    while reader.pos < reader.buf.len() {
        reader.pad(8)?;
        let code = reader.u8()?;
        let field = read_value(&mut reader, "v", 0)?;
        let Value::Variant(inner) = field else {
            return Err(format!("header field {code} is not a variant"));
        };
        match (code, *inner) {
            (FIELD_PATH, Value::ObjectPath(value)) => path = value,
            (FIELD_INTERFACE, Value::String(value)) => interface = value,
            (FIELD_MEMBER, Value::String(value)) => member = value,
            // An error's name lives in its own header field, but this struct has
            // one slot for "the name this message carries": a call's INTERFACE and
            // an error's ERROR_NAME. An error therefore arrives with its name in
            // `interface`.
            (FIELD_ERROR_NAME, Value::String(value)) => interface = value,
            (FIELD_REPLY_SERIAL, Value::U32(value)) => reply_serial = value,
            (FIELD_DESTINATION, Value::String(value)) => destination = value,
            (FIELD_SENDER, Value::String(value)) => sender = value,
            (FIELD_SIGNATURE, Value::Signature(value)) => signature = value,
            (FIELD_UNIX_FDS, Value::U32(value)) => unix_fds = value,
            (
                FIELD_PATH | FIELD_INTERFACE | FIELD_MEMBER | FIELD_ERROR_NAME | FIELD_REPLY_SERIAL
                | FIELD_DESTINATION | FIELD_SENDER | FIELD_SIGNATURE | FIELD_UNIX_FDS,
                other,
            ) => {
                return Err(format!(
                    "header field {code} carries {other:?}, which is not the type that field is \
                     defined as"
                ));
            }
            // An unknown header field code, ignored as the specification requires.
            _ => {}
        }
    }

    let body_bytes = &buf[body_start..total];
    if signature.is_empty() && !body_bytes.is_empty() {
        return Err(format!(
            "a type-{msg_type} message carries {} body byte(s) and no SIGNATURE field",
            body_bytes.len()
        ));
    }
    let body = unmarshal_body(&signature, body_bytes)?;

    let mut message_fds = Vec::new();
    if let Some(queue) = fds {
        let declared = unix_fds as usize;
        if queue.len() < declared {
            let note = match fd_agreed {
                Some(false) => {
                    "; the bus refused NEGOTIATE_UNIX_FD on this connection, so no descriptor \
                     could arrive"
                }
                _ => "",
            };
            return Err(format!(
                "a message declares {declared} descriptor(s) and only {} arrived with its \
                 bytes{note}",
                queue.len()
            ));
        }
        for _ in 0..declared {
            if let Some(fd) = queue.pop_front() {
                message_fds.push(fd);
            }
        }
    }

    Ok(Some((
        Message {
            msg_type,
            serial,
            reply_serial,
            sender,
            destination,
            path,
            interface,
            member,
            signature,
            body,
            fds: message_fds,
        },
        total,
    )))
}

/// One D-Bus message.
///
/// For a `TYPE_ERROR` (3) message, `interface` holds the header's `ERROR_NAME`:
/// the struct has a single slot for the name a message carries, and a call's
/// `INTERFACE` and an error's `ERROR_NAME` are the two names that occupy it.
#[derive(Debug, Clone)]
pub struct Message {
    pub msg_type: u8,
    pub serial: u32,
    pub reply_serial: u32,
    pub sender: String,
    pub destination: String,
    pub path: String,
    pub interface: String,
    pub member: String,
    pub signature: String,
    pub body: Vec<Value>,
    pub fds: Vec<RawFd>,
}

/// Decode one complete message from the front of `buf`, with the number of bytes
/// it occupied.
///
/// `Ok(None)` means the buffer holds only part of a message: a caller feeding a
/// socket loops until it returns `Ok(Some(..))`. Malformed bytes are an `Err`.
/// Descriptors cannot travel in a byte slice, so `Message::fds` is empty here;
/// `Connection` attaches them.
pub fn decode_message(buf: &[u8]) -> Result<Option<(Message, usize)>, String> {
    decode_frame(buf, None, None)
}

// -- the session bus address --------------------------------------------------

enum Transport {
    /// `unix:path=/run/user/1000/bus`
    Path(String),
    /// `unix:abstract=/tmp/dbus-XXXXXX` (a name with no filesystem path)
    Abstract(Vec<u8>),
}

/// Decode the `%XX` escapes a bus address may carry in a value.
fn percent_decode(value: &str) -> Result<String, String> {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let escape = bytes
                .get(index + 1..index + 3)
                .ok_or_else(|| format!("{value:?} ends in a broken %-escape"))?;
            let digits = std::str::from_utf8(escape)
                .map_err(|_| format!("{value:?} has a non-ASCII %-escape"))?;
            let byte = u8::from_str_radix(digits, 16)
                .map_err(|_| format!("{value:?} has a %-escape that is not hex"))?;
            out.push(byte);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).map_err(|_| format!("{value:?} does not decode to UTF-8"))
}

/// The first `unix:` transport in a `DBUS_SESSION_BUS_ADDRESS` value.
///
/// The value is `;`-separated fallbacks, each `transport:key=value,key=value`.
/// Only `path=` and `abstract=` identify a socket this client can open; a
/// non-`unix` transport is skipped rather than guessed at.
fn parse_bus_address(address: &str) -> Result<Transport, String> {
    for entry in address.split(';') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let (transport, params) = match entry.split_once(':') {
            Some(pair) => pair,
            None => continue,
        };
        if transport != "unix" {
            continue;
        }
        let mut path = None;
        let mut abstract_name = None;
        for pair in params.split(',') {
            let (key, value) = match pair.split_once('=') {
                Some(pair) => pair,
                None => continue,
            };
            match key {
                "path" => path = Some(percent_decode(value)?),
                "abstract" => abstract_name = Some(percent_decode(value)?),
                _ => {}
            }
        }
        if let Some(path) = path.filter(|path| !path.is_empty()) {
            return Ok(Transport::Path(path));
        }
        if let Some(name) = abstract_name.filter(|name| !name.is_empty()) {
            return Ok(Transport::Abstract(name.into_bytes()));
        }
    }
    Err(format!(
        "{address:?} names no unix transport with a path or an abstract name"
    ))
}

fn connect_abstract(name: &[u8]) -> Result<UnixStream, String> {
    use std::os::linux::net::SocketAddrExt;
    let address = std::os::unix::net::SocketAddr::from_abstract_name(name)
        .map_err(|e| format!("this host cannot address unix:abstract= sockets: {e}"))?;
    UnixStream::connect_addr(&address).map_err(|e| {
        format!(
            "cannot connect to the abstract session bus socket {:?}: {e}",
            String::from_utf8_lossy(name)
        )
    })
}

// -- the connection -----------------------------------------------------------

/// The hex of the decimal uid, which is the EXTERNAL mechanism's initial
/// response: uid 1000 is the ASCII digits `"1000"`, hex-encoded as `31303030`.
fn sasl_uid_hex(uid: u32) -> String {
    let mut out = String::new();
    for byte in uid.to_string().bytes() {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// A blocking connection to the user's session bus.
///
/// One `Connection` is one socket and one serial counter. `call` takes
/// `&mut self` because a reply and the signals that overtake it are two ends of
/// one ordered stream, and the queue between them is per connection.
pub struct Connection {
    stream: UnixStream,
    /// Bytes received but not yet a complete message.
    inbound: Vec<u8>,
    /// Descriptors received and not yet attached to a message.
    received_fds: VecDeque<RawFd>,
    /// Messages that arrived while a reply was awaited, in arrival order.
    pending: VecDeque<Message>,
    serial: u32,
    unique_name: String,
    unix_fd_passing: bool,
    closed: bool,
}

impl Connection {
    /// Connect to `DBUS_SESSION_BUS_ADDRESS`, authenticate, say `Hello`, and
    /// subscribe to the portal's `Response` signal.
    pub fn connect_session() -> Result<Connection, String> {
        let address = std::env::var("DBUS_SESSION_BUS_ADDRESS").map_err(|_| {
            "DBUS_SESSION_BUS_ADDRESS is not set, so there is no session bus to ask for a screen \
             share"
                .to_string()
        })?;
        let transport = parse_bus_address(&address)?;
        let stream = match &transport {
            Transport::Path(path) => UnixStream::connect(path)
                .map_err(|e| format!("cannot open the session bus socket {path}: {e}"))?,
            Transport::Abstract(name) => connect_abstract(name)?,
        };
        stream
            .set_read_timeout(Some(HANDSHAKE_TIMEOUT))
            .map_err(|e| format!("cannot bound a read on the session bus socket: {e}"))?;
        stream
            .set_write_timeout(Some(HANDSHAKE_TIMEOUT))
            .map_err(|e| format!("cannot bound a write on the session bus socket: {e}"))?;

        let mut connection = Connection {
            stream,
            inbound: Vec::new(),
            received_fds: VecDeque::new(),
            pending: VecDeque::new(),
            serial: 0,
            unique_name: String::new(),
            unix_fd_passing: false,
            closed: false,
        };
        connection.authenticate()?;
        let hello = connection.call(
            DBUS_SERVICE,
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "Hello",
            "",
            &[],
        )?;
        if hello.msg_type != TYPE_METHOD_RETURN {
            return Err(format!(
                "the session bus answered Hello with type {} ({})",
                hello.msg_type, hello.interface
            ));
        }
        match hello.body.first() {
            Some(Value::String(name)) => connection.unique_name = name.clone(),
            _ => return Err("the session bus's Hello reply carried no unique name".to_string()),
        }
        connection.add_match(PORTAL_RESPONSE_MATCH)?;
        Ok(connection)
    }

    /// The unique name the bus gave this connection (`:1.42`), as `Hello` reported.
    pub fn unique_name(&self) -> String {
        self.unique_name.clone()
    }

    /// A blocking method call, addressed to `destination`.
    ///
    /// Every method call this module can make needs the destination in its header
    /// (the portal is `"org.freedesktop.portal.Desktop"`, the bus driver
    /// `"org.freedesktop.DBus"`); an empty `destination` omits the field, which
    /// leaves the message for the bus daemon's own default routing.
    ///
    /// The call is matched by serial: a `METHOD_RETURN` or `ERROR` whose
    /// `reply_serial` is this call's serial is returned as it arrived (an error is
    /// `Ok` with `msg_type == 3` and the error name in `interface`). Every other
    /// inbound message - the portal's `Response` signal for an earlier request,
    /// most importantly - is queued and returned by a later `next_message`, so
    /// waiting for a reply never drops a signal.
    pub fn call(
        &mut self,
        destination: &str,
        path: &str,
        interface: &str,
        member: &str,
        signature: &str,
        body: &[Value],
    ) -> Result<Message, String> {
        let serial = self.take_serial();
        let bytes = build_method_call(
            serial,
            destination,
            path,
            interface,
            member,
            signature,
            body,
        )?;
        self.write_raw(&bytes)?;
        let deadline = Instant::now() + CALL_TIMEOUT;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(format!(
                    "{interface}.{member} got no reply within {} ms",
                    CALL_TIMEOUT.as_millis()
                ));
            }
            match self.receive(remaining)? {
                Some(message)
                    if message.reply_serial == serial
                        && matches!(message.msg_type, TYPE_METHOD_RETURN | TYPE_ERROR) =>
                {
                    return Ok(message);
                }
                Some(message) => self.pending.push_back(message),
                None => continue,
            }
        }
    }

    /// Ask the bus daemon to route matching signals to this connection.
    ///
    /// Idempotent enough to call for each rule; a duplicate rule is harmless.
    /// An `ERROR` reply is returned as an `Err`, with the error's name.
    pub fn add_match(&mut self, rule: &str) -> Result<(), String> {
        self.match_rule("AddMatch", rule)
    }

    /// Remove a previously added match rule.
    pub fn remove_match(&mut self, rule: &str) -> Result<(), String> {
        self.match_rule("RemoveMatch", rule)
    }

    fn match_rule(&mut self, member: &str, rule: &str) -> Result<(), String> {
        let reply = self.call(
            DBUS_SERVICE,
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            member,
            "s",
            &[Value::String(rule.to_string())],
        )?;
        if reply.msg_type != TYPE_METHOD_RETURN {
            return Err(format!(
                "the session bus refused {member} {rule:?}: {} (type {})",
                reply.interface, reply.msg_type
            ));
        }
        Ok(())
    }

    /// The next inbound message within `timeout`: what a previous `call` set aside
    /// first, then the socket. `Ok(None)` means nothing arrived in time.
    ///
    /// `timeout` is clamped to an hour, which keeps `Instant + Duration` from
    /// overflowing and keeps a wedged bus from blocking a caller forever.
    pub fn next_message(&mut self, timeout: Duration) -> Result<Option<Message>, String> {
        if let Some(message) = self.pending.pop_front() {
            return Ok(Some(message));
        }
        self.receive(timeout.min(MAX_WAIT))
    }

    /// Shut the socket down and release every descriptor this connection still
    /// owns. Idempotent, and called by `Drop`.
    pub fn close(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
        for fd in self.received_fds.drain(..) {
            // SAFETY: each descriptor was written by the kernel into this
            // connection's control buffer and has not been handed out or closed.
            unsafe { libc::close(fd) };
        }
        for message in self.pending.drain(..) {
            for fd in message.fds {
                // SAFETY: as above - received here, never delivered to a caller.
                unsafe { libc::close(fd) };
            }
        }
        self.inbound.clear();
    }

    fn take_serial(&mut self) -> u32 {
        self.serial = self.serial.wrapping_add(1);
        if self.serial == 0 {
            self.serial = 1;
        }
        self.serial
    }

    fn write_raw(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.stream
            .write_all(bytes)
            .map_err(|e| format!("cannot write to the session bus: {e}"))
    }

    /// One SASL line, byte at a time so nothing after `BEGIN` is consumed: past
    /// that point the stream is binary messages, not text.
    fn read_line(&mut self) -> Result<String, String> {
        let mut line = Vec::new();
        loop {
            let mut byte = [0u8; 1];
            match self.stream.read(&mut byte) {
                Ok(0) => {
                    return Err(
                        "the session bus closed the connection during authentication".to_string(),
                    );
                }
                Ok(_) => {
                    if byte[0] == b'\n' {
                        break;
                    }
                    line.push(byte[0]);
                    if line.len() > 4096 {
                        return Err(
                            "the session bus sent an over-long authentication line".to_string()
                        );
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(format!("cannot read from the session bus: {error}")),
            }
        }
        while line.last() == Some(&b'\r') {
            line.pop();
        }
        String::from_utf8(line)
            .map_err(|_| "the session bus sent a non-UTF-8 authentication line".to_string())
    }

    /// `NUL`, `AUTH EXTERNAL <hex uid>`, `NEGOTIATE_UNIX_FD`, `BEGIN`.
    ///
    /// The uid is the real one (`getuid`), and the bus checks it against the
    /// socket's peer credentials, so no secret is sent. A bus that refuses the
    /// descriptor negotiation is not fatal: every call in the ScreenCast flow
    /// except the one that returns PipeWire's descriptor still works, and that
    /// one's failure names the negotiated state.
    fn authenticate(&mut self) -> Result<(), String> {
        self.write_raw(&[0u8])?;
        // SAFETY: getuid takes no arguments, cannot fail, and only reads the
        // calling process's real uid.
        let uid = sasl_uid_hex(unsafe { libc::getuid() });
        self.write_raw(format!("AUTH EXTERNAL {uid}\r\n").as_bytes())?;
        let line = self.read_line()?;
        if !line.starts_with("OK ") {
            return Err(format!(
                "the session bus refused EXTERNAL authentication: {line:?} (this client does not \
                 implement DBUS_COOKIE_SHA1)"
            ));
        }
        self.write_raw(b"NEGOTIATE_UNIX_FD\r\n")?;
        let line = self.read_line()?;
        self.unix_fd_passing = if line.starts_with("AGREE_UNIX_FD") {
            true
        } else if line.starts_with("ERROR") {
            false
        } else {
            return Err(format!("unexpected reply to NEGOTIATE_UNIX_FD: {line:?}"));
        };
        self.write_raw(b"BEGIN\r\n")?;
        Ok(())
    }

    /// Decode the next complete message from the buffer, reading more bytes from
    /// the socket only when the buffer holds no complete message.
    fn receive(&mut self, timeout: Duration) -> Result<Option<Message>, String> {
        if self.closed {
            return Err("the session bus connection is closed".to_string());
        }
        let deadline = Instant::now() + timeout;
        loop {
            let frame = decode_frame(
                &self.inbound,
                Some(&mut self.received_fds),
                Some(self.unix_fd_passing),
            )?;
            if let Some((message, used)) = frame {
                let remaining = self.inbound.len() - used;
                self.inbound.copy_within(used.., 0);
                self.inbound.truncate(remaining);
                return Ok(Some(message));
            }
            if self.inbound.len() > MAX_INBOUND {
                return Err(format!(
                    "{} byte(s) received with no complete message in them",
                    self.inbound.len()
                ));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if !self.read_some(left)? {
                return Ok(None);
            }
        }
    }

    /// One `recvmsg` into the inbound buffer, with its descriptors.
    ///
    /// `Ok(false)` is a timeout: `SO_RCVTIMEO` turns the blocking read into a
    /// bounded one, which is why no read here can wait forever. `Ok(true)` means
    /// bytes arrived.
    fn read_some(&mut self, timeout: Duration) -> Result<bool, String> {
        if timeout.is_zero() {
            return Ok(false);
        }
        // A sub-microsecond duration would land as a zero timeval, which is how
        // the kernel spells "wait forever": floor it, so no read here is unbounded.
        let wait = timeout.max(Duration::from_micros(1));
        self.stream
            .set_read_timeout(Some(wait))
            .map_err(|e| format!("cannot bound a read on the session bus socket: {e}"))?;

        let mut buf = [0u8; 4096];
        let mut iov = libc::iovec {
            iov_base: buf.as_mut_ptr().cast(),
            iov_len: buf.len(),
        };
        // SAFETY: CMSG_SPACE only computes a size from its argument; it is unsafe
        // solely because the C macro it replaces is.
        let control_bytes =
            unsafe { libc::CMSG_SPACE((MAX_FDS * size_of::<libc::c_int>()) as libc::c_uint) }
                as usize;
        // Eight-byte words, so the kernel's cmsghdr writes land on an alignment a
        // cmsghdr accepts.
        let mut control = vec![0u64; control_bytes.div_ceil(size_of::<u64>())];
        // SAFETY: msghdr is a plain C struct; all-zero is its valid empty state and
        // every field is set below before it is used.
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = control_bytes as _;

        let fd = self.stream.as_raw_fd();
        let mut attempts = 0u32;
        let read = loop {
            // SAFETY: msg points at the two buffers above, both alive across the
            // call; fd is the socket this connection owns and stays open while
            // Connection lives; MSG_CMSG_CLOEXEC only asks the kernel to set
            // O_CLOEXEC on the descriptors it writes into control.
            let read = unsafe { libc::recvmsg(fd, &mut msg, libc::MSG_CMSG_CLOEXEC) };
            if read >= 0 {
                break read;
            }
            let error = std::io::Error::last_os_error();
            match error.kind() {
                std::io::ErrorKind::Interrupted if attempts < 8 => attempts += 1,
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => return Ok(false),
                _ => return Err(format!("cannot read from the session bus: {error}")),
            }
        };
        if read == 0 {
            return Err("the session bus closed the connection".to_string());
        }
        let read = read as usize;

        let used = msg.msg_controllen as usize;
        let mut offset = 0usize;
        while offset + size_of::<libc::cmsghdr>() <= used {
            // SAFETY: offset is inside the control buffer, which is eight-byte
            // aligned, and every cmsghdr the kernel writes starts on such a
            // boundary; the loop bound keeps the read inside the buffer.
            let header = unsafe {
                &*control
                    .as_ptr()
                    .cast::<u8>()
                    .add(offset)
                    .cast::<libc::cmsghdr>()
            };
            let len = header.cmsg_len;
            if len < size_of::<libc::cmsghdr>() || offset + len > used {
                break;
            }
            if header.cmsg_level == libc::SOL_SOCKET && header.cmsg_type == libc::SCM_RIGHTS {
                let payload = len - size_of::<libc::cmsghdr>();
                for index in 0..payload / size_of::<libc::c_int>() {
                    let mut received: libc::c_int = -1;
                    // SAFETY: the kernel wrote payload bytes after the header, and
                    // index stays inside them; both pointers are valid for an int
                    // and the two buffers cannot overlap.
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            control.as_ptr().cast::<u8>().add(
                                offset
                                    + size_of::<libc::cmsghdr>()
                                    + index * size_of::<libc::c_int>(),
                            ),
                            (&mut received as *mut libc::c_int).cast::<u8>(),
                            size_of::<libc::c_int>(),
                        );
                    }
                    if received >= 0 {
                        self.received_fds.push_back(received);
                    }
                }
            }
            offset += (len + 7) & !7;
        }
        if msg.msg_flags & libc::MSG_CTRUNC != 0 {
            return Err(format!(
                "the session bus attached more than {MAX_FDS} descriptor(s) to one message; the \
                 control buffer was truncated"
            ));
        }
        self.inbound.extend_from_slice(&buf[..read]);
        Ok(true)
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.close();
    }
}

// -- tests --------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn dict(entries: Vec<(&str, Value)>) -> Value {
        Value::Dict(
            entries
                .into_iter()
                .map(|(key, value)| {
                    (
                        Value::String(key.to_string()),
                        Value::Variant(Box::new(value)),
                    )
                })
                .collect(),
        )
    }

    fn round_trip(signature: &str, body: Vec<Value>) {
        let bytes = marshal_body(signature, &body).expect("marshal");
        let back = unmarshal_body(signature, &bytes).expect("unmarshal");
        assert_eq!(body, back, "round trip through {signature:?}");
    }

    #[test]
    fn a_uint_is_four_bytes() {
        let bytes = marshal_body("u", &[Value::U32(1)]).expect("marshal");
        assert_eq!(bytes, vec![1, 0, 0, 0]);
    }

    #[test]
    fn a_string_is_a_length_its_bytes_and_a_nul() {
        let bytes = marshal_body("s", &[Value::String("hi".to_string())]).expect("marshal");
        assert_eq!(bytes.len(), 4 + 2 + 1);
        assert_eq!(bytes, vec![2, 0, 0, 0, b'h', b'i', 0]);
    }

    /// The four 16/64-bit codes are the specification's, not a self-consistent
    /// swap: `n` is INT16, `q` is UINT16, `x` is INT64 and `t` is UINT64. A
    /// round-trip test alone cannot catch a swap - both ends agree with each
    /// other - so the codes are asserted on their own and against the bytes a
    /// conformant peer would send.
    #[test]
    fn the_scalar_type_codes_are_the_specifications() {
        assert_eq!(Value::I16(-2).signature(), "n");
        assert_eq!(Value::U16(3).signature(), "q");
        assert_eq!(Value::I64(i64::MIN).signature(), "x");
        assert_eq!(Value::U64(u64::MAX).signature(), "t");
        assert_eq!(
            unmarshal_body("n", &[0xfe, 0xff]).expect("a signed 16-bit -2"),
            vec![Value::I16(-2)]
        );
        assert_eq!(
            marshal_body("q", &[Value::U16(u16::MAX)]).expect("an unsigned 16-bit"),
            vec![0xff, 0xff]
        );
        assert_eq!(
            unmarshal_body("t", &[0xff; 8]).expect("an unsigned 64-bit above 2^63"),
            vec![Value::U64(u64::MAX)]
        );
        assert_eq!(
            marshal_body("x", &[Value::I64(-1)]).expect("a signed 64-bit"),
            vec![0xff; 8]
        );
    }

    #[test]
    fn scalars_and_object_paths_round_trip() {
        round_trip(
            "so",
            vec![
                Value::String("a string".to_string()),
                Value::ObjectPath("/org/freedesktop/portal/desktop".to_string()),
            ],
        );
        round_trip("u", vec![Value::U32(u32::MAX)]);
        round_trip("bb", vec![Value::Bool(true), Value::Bool(false)]);
        round_trip(
            "(ii)",
            vec![Value::Struct(vec![Value::I32(-7), Value::I32(i32::MAX)])],
        );
        round_trip(
            "ynqxthd",
            vec![
                Value::Byte(255),
                Value::I16(-2),
                Value::U16(3),
                Value::I64(i64::MIN),
                Value::U64(u64::MAX),
                Value::UnixFd(0),
                Value::F64(-0.5),
            ],
        );
        round_trip("g", vec![Value::Signature("a{sv}".to_string())]);
    }

    #[test]
    fn an_options_dictionary_round_trips() {
        round_trip(
            "a{sv}",
            vec![dict(vec![
                ("handle_token", Value::String("openroom_rust_1".to_string())),
                ("cursor_mode", Value::U32(3)),
                ("multiple", Value::Bool(true)),
            ])],
        );
    }

    /// The exact bytes a libdbus client produces for one `{"a": <string "b">}`
    /// entry: a four-byte length, four padding bytes to the dict entry's
    /// alignment, the key, then a variant whose contained string is padded to four.
    #[test]
    fn an_options_dictionary_lays_out_at_the_documented_offsets() {
        let bytes = marshal_body(
            "a{sv}",
            &[dict(vec![("a", Value::String("b".to_string()))])],
        )
        .expect("marshal");
        let expected = vec![
            18, 0, 0, 0, // the entries' byte length (26 - 8)
            0, 0, 0, 0, // padding to the dict entry's 8-byte alignment
            1, 0, 0, 0, b'a', 0, // the key: length, "a", NUL
            1, b's', 0, // the variant: its one-byte signature, NUL
            0, 0, 0, // padding to the contained string's 4-byte alignment
            1, 0, 0, 0, b'b', 0, // the contained string
        ];
        assert_eq!(bytes, expected);
    }

    #[test]
    fn a_sources_array_of_structs_round_trips() {
        round_trip(
            "a(ua{sv})",
            vec![Value::Array(vec![Value::Struct(vec![
                Value::U32(7),
                dict(vec![(
                    "size",
                    Value::Struct(vec![Value::U32(1920), Value::U32(1080)]),
                )]),
            ])])],
        );
    }

    #[test]
    fn a_nested_variant_round_trips() {
        round_trip(
            "v",
            vec![Value::Variant(Box::new(Value::Variant(Box::new(
                Value::U32(5),
            ))))],
        );
    }

    #[test]
    fn an_empty_array_is_its_length_and_nothing_else() {
        let bytes = marshal_body("ao", &[Value::Array(Vec::new())]).expect("marshal");
        assert_eq!(bytes, vec![0, 0, 0, 0]);
        assert_eq!(
            unmarshal_body("ao", &bytes).expect("unmarshal"),
            vec![Value::Array(Vec::new())]
        );
    }

    #[test]
    fn a_value_states_its_own_signature() {
        assert_eq!(Value::Variant(Box::new(Value::U32(1))).signature(), "v");
        assert_eq!(
            Value::Array(vec![Value::String("x".to_string())]).signature(),
            "as"
        );
        assert_eq!(
            Value::Dict(vec![(Value::String("k".to_string()), Value::U32(1))]).signature(),
            "a{su}"
        );
        assert_eq!(
            Value::Struct(vec![Value::U32(1), Value::Bool(true)]).signature(),
            "(ub)"
        );
        assert_eq!(Value::UnixFd(3).signature(), "h");
    }

    #[test]
    fn a_method_call_survives_its_own_header() {
        let body = dict(vec![
            ("handle_token", Value::String("openroom_rust_1".to_string())),
            (
                "session_handle_token",
                Value::String("openroom_rust_s1".to_string()),
            ),
        ]);
        let bytes = build_method_call(
            7,
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.ScreenCast",
            "CreateSession",
            "a{sv}",
            std::slice::from_ref(&body),
        )
        .expect("build");
        let (message, used) = decode_message(&bytes)
            .expect("decode")
            .expect("a complete message");
        assert_eq!(used, bytes.len());
        assert_eq!(message.msg_type, TYPE_METHOD_CALL);
        assert_eq!(message.serial, 7);
        assert_eq!(message.reply_serial, 0);
        assert_eq!(message.destination, "org.freedesktop.portal.Desktop");
        assert_eq!(message.path, "/org/freedesktop/portal/desktop");
        assert_eq!(message.interface, "org.freedesktop.portal.ScreenCast");
        assert_eq!(message.member, "CreateSession");
        assert_eq!(message.signature, "a{sv}");
        assert_eq!(message.body, vec![body]);
        assert!(message.fds.is_empty());
    }

    #[test]
    fn an_empty_destination_leaves_the_header_field_out() {
        let bytes = build_method_call(
            1,
            "",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.ScreenCast",
            "AvailableCursorModes",
            "",
            &[],
        )
        .expect("build");
        let (message, _) = decode_message(&bytes)
            .expect("decode")
            .expect("a complete message");
        assert_eq!(message.destination, "");
        assert_eq!(message.signature, "");
        assert!(message.body.is_empty());
    }

    #[test]
    fn a_prefix_of_a_message_is_not_yet_a_message() {
        let bytes = build_method_call(
            3,
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.ScreenCast",
            "Start",
            "s",
            &[Value::String(String::new())],
        )
        .expect("build");
        for len in 0..bytes.len() {
            let frame = decode_message(&bytes[..len]).expect("a prefix is not an error");
            assert!(frame.is_none(), "a prefix of {len} byte(s) decoded");
        }
        assert!(decode_message(&bytes).expect("decode").is_some());
    }

    #[test]
    fn a_big_endian_message_is_refused_by_name() {
        let mut bytes = build_method_call(
            1,
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.ScreenCast",
            "Start",
            "",
            &[],
        )
        .expect("build");
        bytes[0] = b'B';
        let error = decode_message(&bytes).expect_err("big-endian is not read");
        assert!(error.contains("little-endian"), "{error}");
    }

    #[test]
    fn a_truncated_or_trailing_body_is_an_error() {
        assert!(unmarshal_body("u", &[1, 2]).is_err());
        assert!(unmarshal_body("s", &[1, 0, 0, 0, b'a']).is_err());
        assert!(unmarshal_body("a{sv}", &[]).is_err());
        assert!(unmarshal_body("u", &[1, 0, 0, 0, 0]).is_err());
        assert!(unmarshal_body("(", &[]).is_err());
        assert!(unmarshal_body("a", &[0, 0, 0, 0]).is_err());
    }

    #[test]
    fn a_malformed_message_header_is_an_error() {
        let bytes = build_method_call(
            1,
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.ScreenCast",
            "Start",
            "",
            &[],
        )
        .expect("build");
        let mut wrong_version = bytes.clone();
        wrong_version[3] = 2;
        assert!(decode_message(&wrong_version).is_err());

        let mut wrong_type = bytes.clone();
        wrong_type[1] = 9;
        assert!(decode_message(&wrong_type).is_err());

        let mut lying_length = bytes;
        lying_length[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode_message(&lying_length).is_err());
    }

    #[test]
    fn the_external_mechanism_sends_hex_of_the_decimal_uid() {
        assert_eq!(sasl_uid_hex(0), "30");
        assert_eq!(sasl_uid_hex(1000), "31303030");
        assert_eq!(sasl_uid_hex(65535), "3635353335");
    }

    #[test]
    fn a_session_address_yields_its_first_unix_transport() {
        assert!(matches!(
            parse_bus_address("unix:path=/run/user/1000/bus"),
            Ok(Transport::Path(path)) if path == "/run/user/1000/bus"
        ));
        assert!(matches!(
            parse_bus_address("unix:path=/run/user/0/bus,guid=abcdef"),
            Ok(Transport::Path(path)) if path == "/run/user/0/bus"
        ));
        assert!(matches!(
            parse_bus_address("unix:abstract=/tmp/dbus-XyZ,guid=1"),
            Ok(Transport::Abstract(name)) if name.as_slice() == b"/tmp/dbus-XyZ".as_slice()
        ));
        assert!(matches!(
            parse_bus_address("tcp:host=localhost,port=1234;unix:path=/run/user/1000/bus"),
            Ok(Transport::Path(path)) if path == "/run/user/1000/bus"
        ));
        assert!(matches!(
            parse_bus_address("unix:path=%2Frun%2Fuser%2F1000%2Fbus"),
            Ok(Transport::Path(path)) if path == "/run/user/1000/bus"
        ));
        assert!(parse_bus_address("tcp:host=localhost,port=1234").is_err());
        assert!(parse_bus_address("").is_err());
        assert!(parse_bus_address("unix:path=%zz").is_err());
    }

    #[test]
    fn the_name_checks_refuse_what_the_bus_would_refuse() {
        assert!(is_object_path("/"));
        assert!(is_object_path("/org/freedesktop/portal/desktop"));
        assert!(!is_object_path(""));
        assert!(!is_object_path("org/freedesktop"));
        assert!(!is_object_path("/org//desktop"));
        assert!(!is_object_path("/org/freedesktop/"));
        assert!(is_interface_name("org.freedesktop.portal.ScreenCast"));
        assert!(!is_interface_name(":1.42"));
        assert!(!is_interface_name("org..freedesktop"));
        assert!(is_member_name("OpenPipeWireRemote"));
        assert!(!is_member_name("1nvalid"));
        assert!(!is_member_name(""));
        assert!(is_dotted_name(":1.42", true));
        assert!(!is_dotted_name(":1.42", false));
    }
}
