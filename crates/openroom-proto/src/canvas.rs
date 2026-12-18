//! Canvas: the binary wire format for the whiteboard and screen annotation.
//!
//! This module owns the canvas opcode range `0x20..=0x2E` on the labelled
//! data channels defined in [`crate::datachannel`]. Payloads reuse that
//! module's envelope exactly: `[version, opcode, body]`, all multi-byte
//! integers little-endian, version byte [`PROTOCOL_VERSION`] (= 1).
//!
//! Dispatch: [`crate::datachannel::decode`] knows only `0x01` (the two-byte
//! resync request), `0x10` and `0x11`, and returns
//! [`crate::datachannel::DecodeError::UnknownOpcode`] for every canvas
//! opcode `0x20..=0x2E`. Callers therefore dispatch on the opcode byte
//! (or try `datachannel::decode` and fall through on `UnknownOpcode`):
//! opcodes in the canvas range are handed to [`decode`] here, everything
//! else to `datachannel::decode`. Every opcode in `0x20..=0x2E` is
//! assigned: `0x2C` is annotation control and `0x2D` the annotation
//! state broadcast of the screen-annotation layer.
//!
//! The one shared opcode is `0x01`. The datachannel module owns its
//! two-byte form `[version, 0x01]` and accepts it on every channel. The
//! canvas form is three bytes, `[version, 0x01, domain]` with
//! `domain = 1` naming the whiteboard, `domain = 2` the screen
//! annotation layer and `domain = 3` the file-transfer channel
//! ([`RESYNC_DOMAIN_FILES`], owned by [`crate::files`]), and it rides the
//! reliable channel.
//! `datachannel::decode` rejects the three-byte canvas form as
//! `BadLength { expected: 2 }`, and [`decode`] here rejects the two-byte
//! form, so a caller must try opcode `0x01` in this module as well as in
//! `datachannel` — the length tells the two forms apart.
//!
//! Channel pairing is exact and checked before any body byte is trusted:
//!
//! | opcode(s) | message(s) | channel |
//! |---|---|---|
//! | `0x20`-`0x23` | laser move/broadcast, stroke delta/broadcast | `or-rt` ([`DataChannelKind::Realtime`]) |
//! | `0x01` (canvas form), `0x24`-`0x2D`, `0x2E` | resync, board control/state, object commit/erase, board clear, annotation control/state, snapshot chunk | `or-rel` ([`DataChannelKind::Reliable`]) |
//!
//! Decoding is validate-then-decode with exact lengths and no trailing
//! garbage: a truncated body is [`CanvasDecodeError::BadLength`], extra
//! bytes after a complete body are [`CanvasDecodeError::TrailingBytes`],
//! and no input — however short or hostile — can make [`decode`] panic.
//!
//! Encoders are infallible (like the datachannel encoders) and never
//! panic: they encode counts and lengths as `u16`, truncating a value
//! above `u16::MAX`. Callers are expected to pass in-range values; a
//! value outside the documented ranges (page, point count, style width,
//! text length) encodes as-is and [`decode`] will refuse it on the far
//! end, which is the strict place to refuse it.

use crate::datachannel::{DataChannelKind, PROTOCOL_VERSION};
use crate::files::RESYNC_DOMAIN_FILES;

/// Most whiteboard pages a board may hold. Whiteboard pages are numbered
/// `0..MAX_WHITEBOARD_PAGES`; page 10 is never valid.
pub const MAX_WHITEBOARD_PAGES: u8 = 10;
/// Most objects on one whiteboard page. Enforced by the SFU/room state,
/// which counts objects; no single wire message carries a page-wide
/// object count for the decoder to check it against.
pub const MAX_OBJECTS_PER_PAGE: usize = 2_000;
/// Most points in one committed freehand object.
pub const MAX_STROKE_POINTS: usize = 512;
/// Most points in one in-flight stroke delta.
pub const MAX_DELTA_POINTS: usize = 64;
/// Most bytes in one committed text object (UTF-8 bytes, not chars).
pub const MAX_TEXT_BYTES: usize = 500;
/// Most payload bytes in one board snapshot chunk.
pub const MAX_SNAPSHOT_CHUNK_BYTES: usize = 32_768;
/// Most chunks in one board snapshot (`total_chunks` is `1..=64`).
pub const MAX_SNAPSHOT_CHUNKS: u16 = 64;

/// Laser pointer position, client to SFU, on `or-rt`.
pub const OP_LASER_MOVE: u8 = 0x20;
/// Laser pointer position as relayed by the SFU, on `or-rt`.
pub const OP_LASER_BROADCAST: u8 = 0x21;
/// One in-flight stroke delta, client to SFU, on `or-rt`.
pub const OP_STROKE_DELTA: u8 = 0x22;
/// A stroke delta as relayed by the SFU, on `or-rt`.
pub const OP_STROKE_DELTA_BROADCAST: u8 = 0x23;
/// Board open/close/page/permission control, room-level, on `or-rel`.
pub const OP_BOARD_CONTROL: u8 = 0x24;
/// The SFU's board state snapshot, on `or-rel`.
pub const OP_BOARD_STATE_BROADCAST: u8 = 0x25;
/// One committed canvas object, client to SFU/sticky state, on `or-rel`.
pub const OP_OBJECT_COMMIT: u8 = 0x26;
/// A committed object as relayed by the SFU, on `or-rel`.
pub const OP_OBJECT_COMMIT_BROADCAST: u8 = 0x27;
/// Erase one committed object, client to SFU, on `or-rel`.
pub const OP_OBJECT_ERASE: u8 = 0x28;
/// An erasure as relayed by the SFU, on `or-rel`.
pub const OP_OBJECT_ERASE_BROADCAST: u8 = 0x29;
/// Clear objects (mine, or the whole page), client to SFU, on `or-rel`.
pub const OP_BOARD_CLEAR: u8 = 0x2A;
/// A board clear as relayed by the SFU, on `or-rel`.
pub const OP_BOARD_CLEAR_BROADCAST: u8 = 0x2B;
/// Annotation permission control for a screen share, on `or-rel`.
pub const OP_ANNOTATION_CONTROL: u8 = 0x2C;
/// The presenter's annotation state for a screen share, on `or-rel`.
pub const OP_ANNOTATION_STATE_BROADCAST: u8 = 0x2D;
/// One chunk of a board snapshot for late joiners, on `or-rel`.
pub const OP_BOARD_SNAPSHOT_CHUNK: u8 = 0x2E;

/// The canvas resync opcode, shared with `datachannel::OP_RESYNC_REQUEST`.
/// The two modules differ in body: two bytes there, three (with domain)
/// here.
pub const OP_RESYNC_REQUEST: u8 = 0x01;

/// Domain byte naming the whiteboard in a canvas resync request.
pub const RESYNC_DOMAIN_WHITEBOARD: u8 = 1;
/// Domain byte naming the screen-annotation layer in a canvas resync
/// request. The file-transfer domain ([`RESYNC_DOMAIN_FILES`]) is owned by
/// [`crate::files`]; every other domain is refused.
pub const RESYNC_DOMAIN_SCREEN_ANNOTATION: u8 = 2;

const MIN_STYLE_WIDTH_BP: u16 = 15;
const MAX_STYLE_WIDTH_BP: u16 = 400;
const MIN_TEXT_FONT_SIZE_BP: u16 = 8;
const MAX_TEXT_FONT_SIZE_BP: u16 = 400;

/// What a canvas message is scoped to: a whiteboard page, or one screen
/// share's annotation layer. Wire tag `1` carries a page `u8`, tag `2`
/// carries a share-session `u32` little-endian.
///
/// The generic scope decoder does not range-check the page; each
/// whiteboard-scoped message validates `page < MAX_WHITEBOARD_PAGES`
/// itself and refuses with [`CanvasDecodeError::BadPage`]. A
/// [`CanvasScope::ScreenAnnotation`] scope has no page to check.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CanvasScope {
    /// Whiteboard page `page` (`0..MAX_WHITEBOARD_PAGES` on the wire).
    Whiteboard { page: u8 },
    /// Annotations over the screen share identified by `share_session`.
    ScreenAnnotation { share_session: u32 },
}

/// A point in canvas-normalised coordinates, each axis quantised to
/// `u16`: `0` is the left/top edge, `65535` the right/bottom edge.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct NormPoint {
    pub x: u16,
    pub y: u16,
}

fn quantize_coordinate(value: f32) -> u16 {
    // NaN deliberately maps to 0: a NaN from a dead input device must not
    // become a wildcard coordinate, and must never panic. Infinities fall
    // into the clamps on either side.
    if value.is_nan() || value <= 0.0 {
        0
    } else if value >= 1.0 {
        u16::MAX
    } else {
        (value * 65535.0).round() as u16
    }
}

impl NormPoint {
    /// Build a point from normalised floats, clamping each axis to
    /// `[0.0, 1.0]` and mapping NaN to `0`.
    pub fn from_f32(x: f32, y: f32) -> Self {
        Self {
            x: quantize_coordinate(x),
            y: quantize_coordinate(y),
        }
    }

    /// The normalised floats this point stands for: `axis / 65535.0`.
    pub fn to_f32(self) -> (f32, f32) {
        (f32::from(self.x) / 65535.0, f32::from(self.y) / 65535.0)
    }
}

/// The durable identity of one committed object: who drew it and that
/// author's per-author sequence for it. On the wire it travels as two
/// fields (`author u64`, then `local_seq u32`); this struct is the
/// in-memory pairing of the two.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ObjectId {
    pub author: u64,
    pub local_seq: u32,
}

/// The drawing tool an object or delta was made with. The wire values
/// start at 1 so 0 is never a valid tool byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ToolKind {
    Pen = 1,
    Highlighter = 2,
    Arrow = 3,
    Rect = 4,
    Text = 5,
}

impl ToolKind {
    /// The kind a wire byte names, strict: anything outside `1..=5` is
    /// `None`, never a clamp to the nearest tool.
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(ToolKind::Pen),
            2 => Some(ToolKind::Highlighter),
            3 => Some(ToolKind::Arrow),
            4 => Some(ToolKind::Rect),
            5 => Some(ToolKind::Text),
            _ => None,
        }
    }

    /// The wire byte naming this kind.
    pub fn to_u8(self) -> u8 {
        self as u8
    }
}

/// Stroke colour and width. `color_rgba` is packed `0xRRGGBBAA`;
/// `width_bp` is the width in basis points of the normalised canvas
/// (1/100 of a percent of the longer side). Decoding accepts only
/// `15..=400`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct StrokeStyle {
    pub color_rgba: u32,
    pub width_bp: u16,
}

/// The drawable payload of one committed object. The wire discriminator
/// is the [`ToolKind`] value: 1/2 freehand (pen/highlighter), 3 arrow,
/// 4 rect, 5 text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CanvasObjectData {
    /// A freehand stroke. `tool` is only [`ToolKind::Pen`] or
    /// [`ToolKind::Highlighter`]; anything else decodes to a different
    /// variant or is refused. `1..=MAX_STROKE_POINTS` points.
    Freehand {
        tool: ToolKind,
        style: StrokeStyle,
        points: Vec<NormPoint>,
    },
    /// A straight arrow from `start` to `end`.
    Arrow {
        style: StrokeStyle,
        start: NormPoint,
        end: NormPoint,
    },
    /// An axis-aligned rectangle between corners `min` and `max`.
    Rect {
        style: StrokeStyle,
        min: NormPoint,
        max: NormPoint,
    },
    /// A text label at `pos`. `font_size_bp` is `8..=400`; `text` is
    /// `1..=MAX_TEXT_BYTES` bytes of valid UTF-8 with no control
    /// characters except `'\n'`.
    Text {
        color_rgba: u32,
        font_size_bp: u16,
        pos: NormPoint,
        text: String,
    },
}

/// What [`CanvasMsg::BoardClear`] and its broadcast clear. Wire values:
/// 1 = mine, 2 = the whole page, 3 = every object not authored by the
/// presenter (screen annotation).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ClearMode {
    ClearMine = 1,
    ClearPage = 2,
    ClearViewers = 3,
}

impl ClearMode {
    /// The mode a wire byte names, strict: only `1..=3` are valid.
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(ClearMode::ClearMine),
            2 => Some(ClearMode::ClearPage),
            3 => Some(ClearMode::ClearViewers),
            _ => None,
        }
    }

    /// The wire byte naming this mode.
    pub fn to_u8(self) -> u8 {
        self as u8
    }
}

/// A room-level board control action, carried by
/// [`CanvasMsg::BoardControl`]. Wire actions 1-3 carry no argument,
/// 4 carries a page byte, 5 a `0|1` allow byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BoardAction {
    Open,
    Close,
    AddPage,
    /// Make `page` (already `< MAX_WHITEBOARD_PAGES`) the active page.
    SelectPage {
        page: u8,
    },
    /// Whether ordinary participants may draw.
    SetAllowParticipantsDraw {
        allow: bool,
    },
}

/// A decoded canvas payload. Layouts are documented per variant with
/// their opcode and channel; all integers are little-endian.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CanvasMsg {
    /// `0x20`, `or-rt`: laser pointer position, client to SFU.
    LaserMove { scope: CanvasScope, x: u16, y: u16 },
    /// `0x21`, `or-rt`: laser pointer as relayed by the SFU. `seq` is the
    /// SFU's per-sender laser sequence.
    LaserBroadcast {
        scope: CanvasScope,
        sender_id: u64,
        seq: u32,
        x: u16,
        y: u16,
    },
    /// `0x22`, `or-rt`: one in-flight stroke delta. `tool` is only
    /// pen/highlighter, `points` is `1..=MAX_DELTA_POINTS`, and
    /// `is_start` marks the first delta of a stroke.
    StrokeDelta {
        scope: CanvasScope,
        local_seq: u32,
        tool: ToolKind,
        style: StrokeStyle,
        is_start: bool,
        points: Vec<NormPoint>,
    },
    /// `0x23`, `or-rt`: a stroke delta as relayed by the SFU, with the
    /// author stamped after the scope.
    StrokeDeltaBroadcast {
        scope: CanvasScope,
        author: u64,
        local_seq: u32,
        tool: ToolKind,
        style: StrokeStyle,
        is_start: bool,
        points: Vec<NormPoint>,
    },
    /// `0x01`, `or-rel`: canvas-form resync request (`[ver, 0x01,
    /// domain]`), `domain` 1 = whiteboard, 2 = screen annotation, 3 = files
    /// ([`RESYNC_DOMAIN_FILES`]). See the module docs for how this coexists
    /// with the datachannel two-byte form.
    ResyncRequest { domain: u8 },
    /// `0x24`, `or-rel`: room-level board control (no scope).
    BoardControl { action: BoardAction },
    /// `0x25`, `or-rel`: the SFU's board state. `page_count` is
    /// `1..=MAX_WHITEBOARD_PAGES` and `active_page < page_count` on the
    /// wire.
    BoardStateBroadcast {
        open: bool,
        active_page: u8,
        page_count: u8,
        owner_id: u64,
        allow_participants_draw: bool,
        revision: u64,
    },
    /// `0x26`, `or-rel`: commit one object to sticky board state.
    ObjectCommit {
        scope: CanvasScope,
        local_seq: u32,
        data: CanvasObjectData,
    },
    /// `0x27`, `or-rel`: a committed object as relayed by the SFU, with
    /// its z-order and the board revision it landed at.
    ObjectCommitBroadcast {
        scope: CanvasScope,
        author: u64,
        local_seq: u32,
        z_order: u64,
        revision: u64,
        data: CanvasObjectData,
    },
    /// `0x28`, `or-rel`: erase the object `target_author`/`target_seq`.
    ObjectErase {
        scope: CanvasScope,
        target_author: u64,
        target_seq: u32,
    },
    /// `0x29`, `or-rel`: an erasure as relayed by the SFU, at `revision`.
    ObjectEraseBroadcast {
        scope: CanvasScope,
        target_author: u64,
        target_seq: u32,
        revision: u64,
    },
    /// `0x2A`, `or-rel`: clear objects per `clear_mode` in `scope`.
    BoardClear {
        scope: CanvasScope,
        clear_mode: ClearMode,
    },
    /// `0x2B`, `or-rel`: a board clear as relayed by the SFU, naming the
    /// actor and the resulting `revision`.
    BoardClearBroadcast {
        scope: CanvasScope,
        clear_mode: ClearMode,
        actor_id: u64,
        revision: u64,
    },
    /// `0x2C`, `or-rel`: whether viewers of a screen share may annotate.
    AnnotationControl { allow_viewers_annotate: bool },
    /// `0x2D`, `or-rel`: the presenter's annotation state for the share
    /// `share_session`. When `active`, `share_session` is non-zero on the
    /// wire.
    AnnotationStateBroadcast {
        active: bool,
        share_session: u32,
        presenter_id: u64,
        allow_viewers_annotate: bool,
        revision: u64,
    },
    /// `0x2E`, `or-rel`: one chunk of a board snapshot. `total_chunks`
    /// is `1..=MAX_SNAPSHOT_CHUNKS`, `chunk_idx < total_chunks`, and
    /// `payload` is at most `MAX_SNAPSHOT_CHUNK_BYTES`.
    BoardSnapshotChunk {
        snapshot_id: u32,
        revision: u64,
        chunk_idx: u16,
        total_chunks: u16,
        payload: Vec<u8>,
    },
}

/// Why a canvas payload was refused. Variants are ordered roughly as
/// [`decode`] checks them, mirroring `datachannel::DecodeError` first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CanvasDecodeError {
    /// Fewer than the two header bytes (version, opcode).
    TooShort,
    /// Byte 0 is not [`PROTOCOL_VERSION`].
    BadVersion,
    /// Byte 1 names no canvas opcode.
    UnknownOpcode(u8),
    /// The opcode is a canvas opcode but arrived on the wrong channel.
    WrongChannel,
    /// The body is shorter than its layout (or a length prefix) requires.
    BadLength,
    /// Extra bytes follow a complete body.
    TrailingBytes,
    /// The scope tag names no [`CanvasScope`].
    BadScope,
    /// A whiteboard page is `>= MAX_WHITEBOARD_PAGES`, or board-state
    /// page fields are inconsistent (`page_count` outside
    /// `1..=MAX_WHITEBOARD_PAGES`, or `active_page >= page_count`).
    BadPage,
    /// A point count is `0` or above its message's maximum.
    BadPointCount,
    /// Text is empty, over `MAX_TEXT_BYTES`, not valid UTF-8, or carries
    /// a control character other than `'\n'`.
    BadText,
    /// A style width is outside `15..=400`, or a text font size outside
    /// `8..=400`.
    BadStyle,
    /// A tool byte names no legal tool for its position (unknown tool,
    /// a non-freehand tool in a freehand slot, or a bad object
    /// discriminator).
    BadTool,
    /// A flag byte is not `0|1` (`is_start`, open, allow), a small enum
    /// byte (board action, clear mode, resync domain) names nothing, or an
    /// annotation state is active without a share session.
    BadFlag,
    /// Snapshot chunk fields are inconsistent: `total_chunks` outside
    /// `1..=MAX_SNAPSHOT_CHUNKS`, `chunk_idx >= total_chunks`, or a
    /// payload over `MAX_SNAPSHOT_CHUNK_BYTES`.
    BadChunks,
}

/// A bounds-checked cursor over one message body. Every read goes
/// through [`Reader::take`], which returns `BadLength` instead of
/// indexing past the end, so no truncation can panic.
struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], CanvasDecodeError> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or(CanvasDecodeError::BadLength)?;
        let slice = self
            .bytes
            .get(self.pos..end)
            .ok_or(CanvasDecodeError::BadLength)?;
        self.pos = end;
        Ok(slice)
    }

    fn byte(&mut self) -> Result<u8, CanvasDecodeError> {
        Ok(self.take(1)?[0])
    }

    fn u16_le(&mut self) -> Result<u16, CanvasDecodeError> {
        let s = self.take(2)?;
        Ok(u16::from_le_bytes([s[0], s[1]]))
    }

    fn u32_le(&mut self) -> Result<u32, CanvasDecodeError> {
        let s = self.take(4)?;
        Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }

    fn u64_le(&mut self) -> Result<u64, CanvasDecodeError> {
        let s = self.take(8)?;
        Ok(u64::from_le_bytes([
            s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
        ]))
    }

    fn remaining(&self) -> usize {
        // `take` only ever advances `pos` to a `get`-checked end, so
        // `pos <= bytes.len()` is an invariant, not an assumption.
        self.bytes.len() - self.pos
    }

    fn finish(&self) -> Result<(), CanvasDecodeError> {
        if self.remaining() == 0 {
            Ok(())
        } else {
            Err(CanvasDecodeError::TrailingBytes)
        }
    }
}

/// Read a scope. Deliberately does not range-check the page: that is the
/// whiteboard-scoped messages' job (see [`check_whiteboard_page`]).
fn read_scope(reader: &mut Reader) -> Result<CanvasScope, CanvasDecodeError> {
    match reader.byte()? {
        1 => Ok(CanvasScope::Whiteboard {
            page: reader.byte()?,
        }),
        2 => Ok(CanvasScope::ScreenAnnotation {
            share_session: reader.u32_le()?,
        }),
        _ => Err(CanvasDecodeError::BadScope),
    }
}

/// The whiteboard-page check every scope-bearing message applies after
/// reading its scope. Screen-annotation scopes carry no page to check.
fn check_whiteboard_page(scope: CanvasScope) -> Result<(), CanvasDecodeError> {
    if let CanvasScope::Whiteboard { page } = scope
        && page >= MAX_WHITEBOARD_PAGES
    {
        return Err(CanvasDecodeError::BadPage);
    }
    Ok(())
}

fn read_style(reader: &mut Reader) -> Result<StrokeStyle, CanvasDecodeError> {
    let color_rgba = reader.u32_le()?;
    let width_bp = reader.u16_le()?;
    if !(MIN_STYLE_WIDTH_BP..=MAX_STYLE_WIDTH_BP).contains(&width_bp) {
        return Err(CanvasDecodeError::BadStyle);
    }
    Ok(StrokeStyle {
        color_rgba,
        width_bp,
    })
}

fn read_point(reader: &mut Reader) -> Result<NormPoint, CanvasDecodeError> {
    Ok(NormPoint {
        x: reader.u16_le()?,
        y: reader.u16_le()?,
    })
}

fn read_points(reader: &mut Reader, max: usize) -> Result<Vec<NormPoint>, CanvasDecodeError> {
    let count = reader.u16_le()?;
    // Range-check before allocating or consuming: `count` is untrusted
    // and the largest legal value is 512 either way.
    if count == 0 || usize::from(count) > max {
        return Err(CanvasDecodeError::BadPointCount);
    }
    let mut points = Vec::with_capacity(usize::from(count));
    for _ in 0..count {
        points.push(read_point(reader)?);
    }
    Ok(points)
}

fn read_flag(reader: &mut Reader) -> Result<bool, CanvasDecodeError> {
    match reader.byte()? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(CanvasDecodeError::BadFlag),
    }
}

fn read_freehand_tool(reader: &mut Reader) -> Result<ToolKind, CanvasDecodeError> {
    match reader.byte()? {
        1 => Ok(ToolKind::Pen),
        2 => Ok(ToolKind::Highlighter),
        _ => Err(CanvasDecodeError::BadTool),
    }
}

fn read_object_data(reader: &mut Reader) -> Result<CanvasObjectData, CanvasDecodeError> {
    let disc = reader.byte()?;
    match disc {
        1 | 2 => {
            // The discriminator already proved pen|highlighter.
            let tool = ToolKind::from_u8(disc).ok_or(CanvasDecodeError::BadTool)?;
            let style = read_style(reader)?;
            let points = read_points(reader, MAX_STROKE_POINTS)?;
            Ok(CanvasObjectData::Freehand {
                tool,
                style,
                points,
            })
        }
        3 => {
            let style = read_style(reader)?;
            let start = read_point(reader)?;
            let end = read_point(reader)?;
            Ok(CanvasObjectData::Arrow { style, start, end })
        }
        4 => {
            let style = read_style(reader)?;
            let min = read_point(reader)?;
            let max = read_point(reader)?;
            Ok(CanvasObjectData::Rect { style, min, max })
        }
        5 => {
            let color_rgba = reader.u32_le()?;
            let font_size_bp = reader.u16_le()?;
            if !(MIN_TEXT_FONT_SIZE_BP..=MAX_TEXT_FONT_SIZE_BP).contains(&font_size_bp) {
                return Err(CanvasDecodeError::BadStyle);
            }
            let pos = read_point(reader)?;
            let text_len = reader.u16_le()?;
            if text_len == 0 || usize::from(text_len) > MAX_TEXT_BYTES {
                return Err(CanvasDecodeError::BadText);
            }
            let bytes = reader.take(usize::from(text_len))?;
            let text = std::str::from_utf8(bytes).map_err(|_| CanvasDecodeError::BadText)?;
            if text.chars().any(|c| c.is_control() && c != '\n') {
                return Err(CanvasDecodeError::BadText);
            }
            Ok(CanvasObjectData::Text {
                color_rgba,
                font_size_bp,
                pos,
                text: text.to_owned(),
            })
        }
        _ => Err(CanvasDecodeError::BadTool),
    }
}

fn read_clear_mode(reader: &mut Reader) -> Result<ClearMode, CanvasDecodeError> {
    ClearMode::from_u8(reader.byte()?).ok_or(CanvasDecodeError::BadFlag)
}

/// Validate, then decode, one canvas payload that arrived on `channel`.
///
/// The checks, in order: at least the two header bytes
/// ([`CanvasDecodeError::TooShort`]); version byte
/// ([`CanvasDecodeError::BadVersion`]); a known canvas opcode
/// ([`CanvasDecodeError::UnknownOpcode`]); the channel the opcode
/// belongs to ([`CanvasDecodeError::WrongChannel`]); then the body,
/// field by field, with exact-length and trailing-byte refusals
/// ([`CanvasDecodeError::BadLength`]/[`CanvasDecodeError::TrailingBytes`])
/// and the per-field range checks documented on the error variants.
/// No input panics: every body read is bounds-checked.
pub fn decode(channel: DataChannelKind, payload: &[u8]) -> Result<CanvasMsg, CanvasDecodeError> {
    if payload.len() < 2 {
        return Err(CanvasDecodeError::TooShort);
    }
    if payload[0] != PROTOCOL_VERSION {
        return Err(CanvasDecodeError::BadVersion);
    }
    let opcode = payload[1];
    let expected_channel = match opcode {
        OP_LASER_MOVE | OP_LASER_BROADCAST | OP_STROKE_DELTA | OP_STROKE_DELTA_BROADCAST => {
            DataChannelKind::Realtime
        }
        OP_RESYNC_REQUEST
        | OP_BOARD_CONTROL
        | OP_BOARD_STATE_BROADCAST
        | OP_OBJECT_COMMIT
        | OP_OBJECT_COMMIT_BROADCAST
        | OP_OBJECT_ERASE
        | OP_OBJECT_ERASE_BROADCAST
        | OP_BOARD_CLEAR
        | OP_BOARD_CLEAR_BROADCAST
        | OP_ANNOTATION_CONTROL
        | OP_ANNOTATION_STATE_BROADCAST
        | OP_BOARD_SNAPSHOT_CHUNK => DataChannelKind::Reliable,
        other => return Err(CanvasDecodeError::UnknownOpcode(other)),
    };
    if channel != expected_channel {
        return Err(CanvasDecodeError::WrongChannel);
    }
    // Length is at least the two header bytes, so this slice is in bounds.
    let mut reader = Reader::new(&payload[2..]);
    match opcode {
        OP_LASER_MOVE => {
            let scope = read_scope(&mut reader)?;
            check_whiteboard_page(scope)?;
            let x = reader.u16_le()?;
            let y = reader.u16_le()?;
            reader.finish()?;
            Ok(CanvasMsg::LaserMove { scope, x, y })
        }
        OP_LASER_BROADCAST => {
            let scope = read_scope(&mut reader)?;
            check_whiteboard_page(scope)?;
            let sender_id = reader.u64_le()?;
            let seq = reader.u32_le()?;
            let x = reader.u16_le()?;
            let y = reader.u16_le()?;
            reader.finish()?;
            Ok(CanvasMsg::LaserBroadcast {
                scope,
                sender_id,
                seq,
                x,
                y,
            })
        }
        OP_STROKE_DELTA => {
            let scope = read_scope(&mut reader)?;
            check_whiteboard_page(scope)?;
            let local_seq = reader.u32_le()?;
            let tool = read_freehand_tool(&mut reader)?;
            let style = read_style(&mut reader)?;
            let is_start = read_flag(&mut reader)?;
            let points = read_points(&mut reader, MAX_DELTA_POINTS)?;
            reader.finish()?;
            Ok(CanvasMsg::StrokeDelta {
                scope,
                local_seq,
                tool,
                style,
                is_start,
                points,
            })
        }
        OP_STROKE_DELTA_BROADCAST => {
            let scope = read_scope(&mut reader)?;
            check_whiteboard_page(scope)?;
            let author = reader.u64_le()?;
            let local_seq = reader.u32_le()?;
            let tool = read_freehand_tool(&mut reader)?;
            let style = read_style(&mut reader)?;
            let is_start = read_flag(&mut reader)?;
            let points = read_points(&mut reader, MAX_DELTA_POINTS)?;
            reader.finish()?;
            Ok(CanvasMsg::StrokeDeltaBroadcast {
                scope,
                author,
                local_seq,
                tool,
                style,
                is_start,
                points,
            })
        }
        OP_RESYNC_REQUEST => {
            let domain = reader.byte()?;
            // Three domains are legal: whiteboard (1) and screen annotation
            // (2) here, plus the file-transfer domain (3) owned by
            // `crate::files`.
            if domain != RESYNC_DOMAIN_WHITEBOARD
                && domain != RESYNC_DOMAIN_SCREEN_ANNOTATION
                && domain != RESYNC_DOMAIN_FILES
            {
                return Err(CanvasDecodeError::BadFlag);
            }
            reader.finish()?;
            Ok(CanvasMsg::ResyncRequest { domain })
        }
        OP_BOARD_CONTROL => {
            let action = match reader.byte()? {
                1 => BoardAction::Open,
                2 => BoardAction::Close,
                3 => BoardAction::AddPage,
                4 => {
                    let page = reader.byte()?;
                    if page >= MAX_WHITEBOARD_PAGES {
                        return Err(CanvasDecodeError::BadPage);
                    }
                    BoardAction::SelectPage { page }
                }
                5 => BoardAction::SetAllowParticipantsDraw {
                    allow: read_flag(&mut reader)?,
                },
                _ => return Err(CanvasDecodeError::BadFlag),
            };
            reader.finish()?;
            Ok(CanvasMsg::BoardControl { action })
        }
        OP_BOARD_STATE_BROADCAST => {
            let open = read_flag(&mut reader)?;
            let active_page = reader.byte()?;
            let page_count = reader.byte()?;
            let owner_id = reader.u64_le()?;
            let allow_participants_draw = read_flag(&mut reader)?;
            let revision = reader.u64_le()?;
            if page_count == 0 || page_count > MAX_WHITEBOARD_PAGES {
                return Err(CanvasDecodeError::BadPage);
            }
            if active_page >= page_count {
                return Err(CanvasDecodeError::BadPage);
            }
            reader.finish()?;
            Ok(CanvasMsg::BoardStateBroadcast {
                open,
                active_page,
                page_count,
                owner_id,
                allow_participants_draw,
                revision,
            })
        }
        OP_OBJECT_COMMIT => {
            let scope = read_scope(&mut reader)?;
            check_whiteboard_page(scope)?;
            let local_seq = reader.u32_le()?;
            let data = read_object_data(&mut reader)?;
            reader.finish()?;
            Ok(CanvasMsg::ObjectCommit {
                scope,
                local_seq,
                data,
            })
        }
        OP_OBJECT_COMMIT_BROADCAST => {
            let scope = read_scope(&mut reader)?;
            check_whiteboard_page(scope)?;
            let author = reader.u64_le()?;
            let local_seq = reader.u32_le()?;
            let z_order = reader.u64_le()?;
            let revision = reader.u64_le()?;
            let data = read_object_data(&mut reader)?;
            reader.finish()?;
            Ok(CanvasMsg::ObjectCommitBroadcast {
                scope,
                author,
                local_seq,
                z_order,
                revision,
                data,
            })
        }
        OP_OBJECT_ERASE => {
            let scope = read_scope(&mut reader)?;
            check_whiteboard_page(scope)?;
            let target_author = reader.u64_le()?;
            let target_seq = reader.u32_le()?;
            reader.finish()?;
            Ok(CanvasMsg::ObjectErase {
                scope,
                target_author,
                target_seq,
            })
        }
        OP_OBJECT_ERASE_BROADCAST => {
            let scope = read_scope(&mut reader)?;
            check_whiteboard_page(scope)?;
            let target_author = reader.u64_le()?;
            let target_seq = reader.u32_le()?;
            let revision = reader.u64_le()?;
            reader.finish()?;
            Ok(CanvasMsg::ObjectEraseBroadcast {
                scope,
                target_author,
                target_seq,
                revision,
            })
        }
        OP_BOARD_CLEAR => {
            let scope = read_scope(&mut reader)?;
            check_whiteboard_page(scope)?;
            let clear_mode = read_clear_mode(&mut reader)?;
            reader.finish()?;
            Ok(CanvasMsg::BoardClear { scope, clear_mode })
        }
        OP_BOARD_CLEAR_BROADCAST => {
            let scope = read_scope(&mut reader)?;
            check_whiteboard_page(scope)?;
            let clear_mode = read_clear_mode(&mut reader)?;
            let actor_id = reader.u64_le()?;
            let revision = reader.u64_le()?;
            reader.finish()?;
            Ok(CanvasMsg::BoardClearBroadcast {
                scope,
                clear_mode,
                actor_id,
                revision,
            })
        }
        OP_ANNOTATION_CONTROL => {
            let allow_viewers_annotate = read_flag(&mut reader)?;
            reader.finish()?;
            Ok(CanvasMsg::AnnotationControl {
                allow_viewers_annotate,
            })
        }
        OP_ANNOTATION_STATE_BROADCAST => {
            let active = read_flag(&mut reader)?;
            let share_session = reader.u32_le()?;
            let presenter_id = reader.u64_le()?;
            let allow_viewers_annotate = read_flag(&mut reader)?;
            let revision = reader.u64_le()?;
            // An active annotation layer must name the share it belongs to.
            if active && share_session == 0 {
                return Err(CanvasDecodeError::BadFlag);
            }
            reader.finish()?;
            Ok(CanvasMsg::AnnotationStateBroadcast {
                active,
                share_session,
                presenter_id,
                allow_viewers_annotate,
                revision,
            })
        }
        OP_BOARD_SNAPSHOT_CHUNK => {
            let snapshot_id = reader.u32_le()?;
            let revision = reader.u64_le()?;
            let chunk_idx = reader.u16_le()?;
            let total_chunks = reader.u16_le()?;
            let payload_len = reader.u16_le()?;
            // Header range-checks before the payload is touched: a header
            // claiming 32769 bytes is refused as BadChunks even when the
            // payload bytes are also missing.
            if total_chunks == 0 || total_chunks > MAX_SNAPSHOT_CHUNKS {
                return Err(CanvasDecodeError::BadChunks);
            }
            if chunk_idx >= total_chunks {
                return Err(CanvasDecodeError::BadChunks);
            }
            if usize::from(payload_len) > MAX_SNAPSHOT_CHUNK_BYTES {
                return Err(CanvasDecodeError::BadChunks);
            }
            let payload = reader.take(usize::from(payload_len))?.to_vec();
            reader.finish()?;
            Ok(CanvasMsg::BoardSnapshotChunk {
                snapshot_id,
                revision,
                chunk_idx,
                total_chunks,
                payload,
            })
        }
        // Every known opcode has an arm above; this is defensive, never a panic.
        other => Err(CanvasDecodeError::UnknownOpcode(other)),
    }
}

fn begin(out: &mut Vec<u8>, opcode: u8) {
    out.push(PROTOCOL_VERSION);
    out.push(opcode);
}

fn push_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_scope(out: &mut Vec<u8>, scope: CanvasScope) {
    match scope {
        CanvasScope::Whiteboard { page } => {
            out.push(1);
            out.push(page);
        }
        CanvasScope::ScreenAnnotation { share_session } => {
            out.push(2);
            push_u32(out, share_session);
        }
    }
}

fn push_style(out: &mut Vec<u8>, style: StrokeStyle) {
    push_u32(out, style.color_rgba);
    push_u16(out, style.width_bp);
}

fn push_point(out: &mut Vec<u8>, point: NormPoint) {
    push_u16(out, point.x);
    push_u16(out, point.y);
}

fn push_points(out: &mut Vec<u8>, points: &[NormPoint]) {
    push_u16(out, points.len() as u16);
    for point in points {
        push_point(out, *point);
    }
}

fn push_object_data(out: &mut Vec<u8>, data: &CanvasObjectData) {
    match data {
        CanvasObjectData::Freehand {
            tool,
            style,
            points,
        } => {
            out.push(tool.to_u8());
            push_style(out, *style);
            push_points(out, points);
        }
        CanvasObjectData::Arrow { style, start, end } => {
            out.push(ToolKind::Arrow.to_u8());
            push_style(out, *style);
            push_point(out, *start);
            push_point(out, *end);
        }
        CanvasObjectData::Rect { style, min, max } => {
            out.push(ToolKind::Rect.to_u8());
            push_style(out, *style);
            push_point(out, *min);
            push_point(out, *max);
        }
        CanvasObjectData::Text {
            color_rgba,
            font_size_bp,
            pos,
            text,
        } => {
            out.push(ToolKind::Text.to_u8());
            push_u32(out, *color_rgba);
            push_u16(out, *font_size_bp);
            push_point(out, *pos);
            push_u16(out, text.len() as u16);
            out.extend_from_slice(text.as_bytes());
        }
    }
}

/// `0x20`: `[ver, opcode, scope, x u16, y u16]` on `or-rt`.
pub fn encode_laser_move(scope: CanvasScope, x: u16, y: u16) -> Vec<u8> {
    let mut out = Vec::new();
    begin(&mut out, OP_LASER_MOVE);
    push_scope(&mut out, scope);
    push_u16(&mut out, x);
    push_u16(&mut out, y);
    out
}

/// `0x21`: `[ver, opcode, scope, sender_id u64, seq u32, x u16, y u16]`
/// on `or-rt`.
pub fn encode_laser_broadcast(
    scope: CanvasScope,
    sender_id: u64,
    seq: u32,
    x: u16,
    y: u16,
) -> Vec<u8> {
    let mut out = Vec::new();
    begin(&mut out, OP_LASER_BROADCAST);
    push_scope(&mut out, scope);
    push_u64(&mut out, sender_id);
    push_u32(&mut out, seq);
    push_u16(&mut out, x);
    push_u16(&mut out, y);
    out
}

/// `0x22`: `[ver, opcode, scope, local_seq u32, tool u8, style,
/// is_start u8, point_count u16, points]` on `or-rt`. `tool` must be
/// pen or highlighter and `points` must hold `1..=MAX_DELTA_POINTS`.
pub fn encode_stroke_delta(
    scope: CanvasScope,
    local_seq: u32,
    tool: ToolKind,
    style: StrokeStyle,
    is_start: bool,
    points: &[NormPoint],
) -> Vec<u8> {
    let mut out = Vec::new();
    begin(&mut out, OP_STROKE_DELTA);
    push_scope(&mut out, scope);
    push_u32(&mut out, local_seq);
    out.push(tool.to_u8());
    push_style(&mut out, style);
    out.push(u8::from(is_start));
    push_points(&mut out, points);
    out
}

/// `0x23`: like [`encode_stroke_delta`] with the SFU-stamped `author u64`
/// inserted right after the scope, on `or-rt`.
pub fn encode_stroke_delta_broadcast(
    scope: CanvasScope,
    author: u64,
    local_seq: u32,
    tool: ToolKind,
    style: StrokeStyle,
    is_start: bool,
    points: &[NormPoint],
) -> Vec<u8> {
    let mut out = Vec::new();
    begin(&mut out, OP_STROKE_DELTA_BROADCAST);
    push_scope(&mut out, scope);
    push_u64(&mut out, author);
    push_u32(&mut out, local_seq);
    out.push(tool.to_u8());
    push_style(&mut out, style);
    out.push(u8::from(is_start));
    push_points(&mut out, points);
    out
}

/// `0x01` canvas form: `[ver, 0x01, domain]` on `or-rel`, domain 1 =
/// whiteboard. Distinct from the datachannel two-byte resync form.
pub fn encode_resync_request(domain: u8) -> Vec<u8> {
    let mut out = Vec::new();
    begin(&mut out, OP_RESYNC_REQUEST);
    out.push(domain);
    out
}

/// `0x24`: `[ver, opcode, action u8, arg?]` on `or-rel`. Only
/// [`BoardAction::SelectPage`] and
/// [`BoardAction::SetAllowParticipantsDraw`] carry the arg byte.
pub fn encode_board_control(action: BoardAction) -> Vec<u8> {
    let mut out = Vec::new();
    begin(&mut out, OP_BOARD_CONTROL);
    match action {
        BoardAction::Open => out.push(1),
        BoardAction::Close => out.push(2),
        BoardAction::AddPage => out.push(3),
        BoardAction::SelectPage { page } => {
            out.push(4);
            out.push(page);
        }
        BoardAction::SetAllowParticipantsDraw { allow } => {
            out.push(5);
            out.push(u8::from(allow));
        }
    }
    out
}

/// `0x25`: `[ver, opcode, open u8, active_page u8, page_count u8,
/// owner_id u64, allow_participants_draw u8, revision u64]` on `or-rel`.
pub fn encode_board_state_broadcast(
    open: bool,
    active_page: u8,
    page_count: u8,
    owner_id: u64,
    allow_participants_draw: bool,
    revision: u64,
) -> Vec<u8> {
    let mut out = Vec::new();
    begin(&mut out, OP_BOARD_STATE_BROADCAST);
    out.push(u8::from(open));
    out.push(active_page);
    out.push(page_count);
    push_u64(&mut out, owner_id);
    out.push(u8::from(allow_participants_draw));
    push_u64(&mut out, revision);
    out
}

/// `0x26`: `[ver, opcode, scope, local_seq u32, data]` on `or-rel`.
pub fn encode_object_commit(
    scope: CanvasScope,
    local_seq: u32,
    data: &CanvasObjectData,
) -> Vec<u8> {
    let mut out = Vec::new();
    begin(&mut out, OP_OBJECT_COMMIT);
    push_scope(&mut out, scope);
    push_u32(&mut out, local_seq);
    push_object_data(&mut out, data);
    out
}

/// `0x27`: `[ver, opcode, scope, author u64, local_seq u32, z_order u64,
/// revision u64, data]` on `or-rel`.
pub fn encode_object_commit_broadcast(
    scope: CanvasScope,
    author: u64,
    local_seq: u32,
    z_order: u64,
    revision: u64,
    data: &CanvasObjectData,
) -> Vec<u8> {
    let mut out = Vec::new();
    begin(&mut out, OP_OBJECT_COMMIT_BROADCAST);
    push_scope(&mut out, scope);
    push_u64(&mut out, author);
    push_u32(&mut out, local_seq);
    push_u64(&mut out, z_order);
    push_u64(&mut out, revision);
    push_object_data(&mut out, data);
    out
}

/// `0x28`: `[ver, opcode, scope, target_author u64, target_seq u32]` on
/// `or-rel`.
pub fn encode_object_erase(scope: CanvasScope, target_author: u64, target_seq: u32) -> Vec<u8> {
    let mut out = Vec::new();
    begin(&mut out, OP_OBJECT_ERASE);
    push_scope(&mut out, scope);
    push_u64(&mut out, target_author);
    push_u32(&mut out, target_seq);
    out
}

/// `0x29`: `[ver, opcode, scope, target_author u64, target_seq u32,
/// revision u64]` on `or-rel`.
pub fn encode_object_erase_broadcast(
    scope: CanvasScope,
    target_author: u64,
    target_seq: u32,
    revision: u64,
) -> Vec<u8> {
    let mut out = Vec::new();
    begin(&mut out, OP_OBJECT_ERASE_BROADCAST);
    push_scope(&mut out, scope);
    push_u64(&mut out, target_author);
    push_u32(&mut out, target_seq);
    push_u64(&mut out, revision);
    out
}

/// `0x2A`: `[ver, opcode, scope, clear_mode u8]` on `or-rel`.
pub fn encode_board_clear(scope: CanvasScope, clear_mode: ClearMode) -> Vec<u8> {
    let mut out = Vec::new();
    begin(&mut out, OP_BOARD_CLEAR);
    push_scope(&mut out, scope);
    out.push(clear_mode.to_u8());
    out
}

/// `0x2B`: `[ver, opcode, scope, clear_mode u8, actor_id u64, revision
/// u64]` on `or-rel`.
pub fn encode_board_clear_broadcast(
    scope: CanvasScope,
    clear_mode: ClearMode,
    actor_id: u64,
    revision: u64,
) -> Vec<u8> {
    let mut out = Vec::new();
    begin(&mut out, OP_BOARD_CLEAR_BROADCAST);
    push_scope(&mut out, scope);
    out.push(clear_mode.to_u8());
    push_u64(&mut out, actor_id);
    push_u64(&mut out, revision);
    out
}

/// `0x2C`: `[ver, opcode, allow_viewers_annotate u8]` on `or-rel`.
pub fn encode_annotation_control(allow_viewers_annotate: bool) -> Vec<u8> {
    let mut out = Vec::new();
    begin(&mut out, OP_ANNOTATION_CONTROL);
    out.push(u8::from(allow_viewers_annotate));
    out
}

/// `0x2D`: `[ver, opcode, active u8, share_session u32, presenter_id u64,
/// allow_viewers_annotate u8, revision u64]` on `or-rel`.
pub fn encode_annotation_state_broadcast(
    active: bool,
    share_session: u32,
    presenter_id: u64,
    allow_viewers_annotate: bool,
    revision: u64,
) -> Vec<u8> {
    let mut out = Vec::new();
    begin(&mut out, OP_ANNOTATION_STATE_BROADCAST);
    out.push(u8::from(active));
    push_u32(&mut out, share_session);
    push_u64(&mut out, presenter_id);
    out.push(u8::from(allow_viewers_annotate));
    push_u64(&mut out, revision);
    out
}

/// `0x2E`: `[ver, opcode, snapshot_id u32, revision u64, chunk_idx u16,
/// total_chunks u16, payload_len u16, payload]` on `or-rel`.
pub fn encode_snapshot_chunk(
    snapshot_id: u32,
    revision: u64,
    chunk_idx: u16,
    total_chunks: u16,
    payload: &[u8],
) -> Vec<u8> {
    let mut out = Vec::new();
    begin(&mut out, OP_BOARD_SNAPSHOT_CHUNK);
    push_u32(&mut out, snapshot_id);
    push_u64(&mut out, revision);
    push_u16(&mut out, chunk_idx);
    push_u16(&mut out, total_chunks);
    push_u16(&mut out, payload.len() as u16);
    out.extend_from_slice(payload);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wb(page: u8) -> CanvasScope {
        CanvasScope::Whiteboard { page }
    }

    fn sa(share_session: u32) -> CanvasScope {
        CanvasScope::ScreenAnnotation { share_session }
    }

    fn pt(x: u16, y: u16) -> NormPoint {
        NormPoint { x, y }
    }

    fn style(width_bp: u16) -> StrokeStyle {
        StrokeStyle {
            color_rgba: 0x1122_3344,
            width_bp,
        }
    }

    fn points(n: u16) -> Vec<NormPoint> {
        (0..n).map(|i| pt(i, 65535 - i)).collect()
    }

    fn all_object_variants() -> Vec<CanvasObjectData> {
        vec![
            CanvasObjectData::Freehand {
                tool: ToolKind::Pen,
                style: style(100),
                points: vec![pt(0, 0), pt(1000, 2000), pt(65535, 65535)],
            },
            CanvasObjectData::Freehand {
                tool: ToolKind::Highlighter,
                style: style(400),
                points: vec![pt(5, 6)],
            },
            CanvasObjectData::Arrow {
                style: style(15),
                start: pt(10, 20),
                end: pt(300, 400),
            },
            CanvasObjectData::Rect {
                style: style(250),
                min: pt(1, 2),
                max: pt(3, 4),
            },
            CanvasObjectData::Text {
                color_rgba: 0xaabb_ccdd,
                font_size_bp: 8,
                pos: pt(42, 43),
                // A newline is the one control character text may carry.
                text: String::from("line one\nline two"),
            },
        ]
    }

    fn assert_all_prefixes_err(channel: DataChannelKind, payload: &[u8]) {
        for len in 0..payload.len() {
            assert!(
                decode(channel, &payload[..len]).is_err(),
                "prefix of {len} bytes decoded without error"
            );
        }
    }

    #[test]
    fn limits_are_pinned_to_the_spec() {
        assert_eq!(MAX_WHITEBOARD_PAGES, 10u8);
        assert_eq!(MAX_OBJECTS_PER_PAGE, 2_000usize);
        assert_eq!(MAX_STROKE_POINTS, 512usize);
        assert_eq!(MAX_DELTA_POINTS, 64usize);
        assert_eq!(MAX_TEXT_BYTES, 500usize);
        assert_eq!(MAX_SNAPSHOT_CHUNK_BYTES, 32_768usize);
        assert_eq!(MAX_SNAPSHOT_CHUNKS, 64u16);
    }

    #[test]
    fn norm_point_from_f32_clamps_and_maps_nan_to_zero() {
        assert_eq!(NormPoint::from_f32(0.0, 1.0), pt(0, 65535));
        assert_eq!(NormPoint::from_f32(-1.0, -0.5), pt(0, 0));
        assert_eq!(NormPoint::from_f32(2.0, 1_000.0), pt(65535, 65535));
        assert_eq!(NormPoint::from_f32(f32::NAN, f32::NAN), pt(0, 0));
        assert_eq!(
            NormPoint::from_f32(f32::NAN, 0.5),
            pt(0, 32768),
            "NaN maps to 0 while a real axis still quantises"
        );
        assert_eq!(
            NormPoint::from_f32(f32::NEG_INFINITY, f32::INFINITY),
            pt(0, 65535)
        );
        assert_eq!(NormPoint::from_f32(0.25, 0.5), pt(16384, 32768));
    }

    #[test]
    fn norm_point_to_f32_covers_the_unit_range() {
        assert_eq!(pt(0, 0).to_f32(), (0.0, 0.0));
        assert_eq!(pt(65535, 65535).to_f32(), (1.0, 1.0));
        let (x, y) = pt(32768, 16384).to_f32();
        assert!((x - 0.5).abs() < 0.001, "x was {x}");
        assert!((y - 0.25).abs() < 0.001, "y was {y}");
        // from_f32(to_f32(p)) is the identity on quantised points.
        for p in [pt(0, 65535), pt(12345, 54321), pt(65535, 0)] {
            let (x, y) = p.to_f32();
            assert_eq!(NormPoint::from_f32(x, y), p);
        }
    }

    #[test]
    fn tool_kinds_are_strict_and_numbered_from_one() {
        assert_eq!(ToolKind::Pen.to_u8(), 1);
        assert_eq!(ToolKind::Highlighter.to_u8(), 2);
        assert_eq!(ToolKind::Arrow.to_u8(), 3);
        assert_eq!(ToolKind::Rect.to_u8(), 4);
        assert_eq!(ToolKind::Text.to_u8(), 5);
        for kind in [
            ToolKind::Pen,
            ToolKind::Highlighter,
            ToolKind::Arrow,
            ToolKind::Rect,
            ToolKind::Text,
        ] {
            assert_eq!(ToolKind::from_u8(kind.to_u8()), Some(kind));
        }
        assert_eq!(ToolKind::from_u8(0), None);
        assert_eq!(ToolKind::from_u8(6), None);
        assert_eq!(ToolKind::from_u8(255), None);
    }

    #[test]
    fn scope_tags_carry_page_or_share_session() {
        let whiteboard = encode_laser_move(wb(9), 1, 2);
        assert_eq!(&whiteboard[2..4], &[1u8, 9u8][..]);
        assert_eq!(
            decode(DataChannelKind::Realtime, &whiteboard),
            Ok(CanvasMsg::LaserMove {
                scope: wb(9),
                x: 1,
                y: 2
            })
        );
        let share = encode_laser_move(sa(0xdead_beef), 3, 4);
        assert_eq!(share[2], 2);
        assert_eq!(&share[3..7], &0xdead_beefu32.to_le_bytes()[..]);
        assert_eq!(
            decode(DataChannelKind::Realtime, &share),
            Ok(CanvasMsg::LaserMove {
                scope: sa(0xdead_beef),
                x: 3,
                y: 4
            })
        );
    }

    #[test]
    fn laser_and_stroke_messages_round_trip_on_realtime() {
        let move_payload = encode_laser_move(wb(0), 111, 222);
        assert_eq!(
            decode(DataChannelKind::Realtime, &move_payload),
            Ok(CanvasMsg::LaserMove {
                scope: wb(0),
                x: 111,
                y: 222
            })
        );
        let broadcast = encode_laser_broadcast(sa(7), 42, 9, 65535, 0);
        assert_eq!(
            decode(DataChannelKind::Realtime, &broadcast),
            Ok(CanvasMsg::LaserBroadcast {
                scope: sa(7),
                sender_id: 42,
                seq: 9,
                x: 65535,
                y: 0
            })
        );

        let delta_points = vec![pt(10, 10), pt(20, 20)];
        let delta = encode_stroke_delta(wb(1), 5, ToolKind::Pen, style(100), true, &delta_points);
        assert_eq!(
            decode(DataChannelKind::Realtime, &delta),
            Ok(CanvasMsg::StrokeDelta {
                scope: wb(1),
                local_seq: 5,
                tool: ToolKind::Pen,
                style: style(100),
                is_start: true,
                points: delta_points.clone()
            })
        );
        let delta_broadcast = encode_stroke_delta_broadcast(
            wb(1),
            77,
            5,
            ToolKind::Highlighter,
            style(300),
            false,
            &delta_points,
        );
        assert_eq!(
            decode(DataChannelKind::Realtime, &delta_broadcast),
            Ok(CanvasMsg::StrokeDeltaBroadcast {
                scope: wb(1),
                author: 77,
                local_seq: 5,
                tool: ToolKind::Highlighter,
                style: style(300),
                is_start: false,
                points: delta_points
            })
        );
    }

    #[test]
    fn resync_canvas_form_is_distinct_from_the_datachannel_two_byte_form() {
        let payload = encode_resync_request(1);
        assert_eq!(payload, vec![PROTOCOL_VERSION, OP_RESYNC_REQUEST, 1]);
        assert_eq!(
            decode(DataChannelKind::Reliable, &payload),
            Ok(CanvasMsg::ResyncRequest { domain: 1 })
        );
        // The datachannel decoder refuses the three-byte canvas form...
        assert_eq!(
            crate::datachannel::decode(DataChannelKind::Reliable, &payload),
            Err(crate::datachannel::DecodeError::BadLength { expected: 2 })
        );
        // ...and this decoder refuses the datachannel two-byte form, so a
        // caller trying opcode 0x01 in both modules gets exactly one hit.
        assert_eq!(
            decode(
                DataChannelKind::Reliable,
                &[PROTOCOL_VERSION, OP_RESYNC_REQUEST]
            ),
            Err(CanvasDecodeError::BadLength)
        );
        assert_eq!(
            crate::datachannel::decode(
                DataChannelKind::Reliable,
                &[PROTOCOL_VERSION, OP_RESYNC_REQUEST]
            ),
            Ok(crate::datachannel::DataChannelMsg::ResyncRequest)
        );
    }

    #[test]
    fn board_control_round_trips_every_action() {
        for action in [
            BoardAction::Open,
            BoardAction::Close,
            BoardAction::AddPage,
            BoardAction::SelectPage { page: 9 },
            BoardAction::SelectPage { page: 0 },
            BoardAction::SetAllowParticipantsDraw { allow: true },
            BoardAction::SetAllowParticipantsDraw { allow: false },
        ] {
            let payload = encode_board_control(action);
            assert_eq!(
                decode(DataChannelKind::Reliable, &payload),
                Ok(CanvasMsg::BoardControl { action })
            );
        }
        // Argument-less actions are exactly three bytes; arg actions four.
        assert_eq!(encode_board_control(BoardAction::Open).len(), 3);
        assert_eq!(
            encode_board_control(BoardAction::SelectPage { page: 0 }).len(),
            4
        );
    }

    #[test]
    fn board_state_broadcast_round_trips() {
        let payload = encode_board_state_broadcast(true, 2, 5, 99, false, 1234);
        assert_eq!(
            decode(DataChannelKind::Reliable, &payload),
            Ok(CanvasMsg::BoardStateBroadcast {
                open: true,
                active_page: 2,
                page_count: 5,
                owner_id: 99,
                allow_participants_draw: false,
                revision: 1234
            })
        );
    }

    #[test]
    fn object_commit_and_broadcast_round_trip_every_object_variant() {
        for data in all_object_variants() {
            let commit = encode_object_commit(wb(3), 7, &data);
            assert_eq!(
                decode(DataChannelKind::Reliable, &commit),
                Ok(CanvasMsg::ObjectCommit {
                    scope: wb(3),
                    local_seq: 7,
                    data: data.clone()
                })
            );
            let broadcast = encode_object_commit_broadcast(sa(11), 42, 7, 100, 101, &data);
            assert_eq!(
                decode(DataChannelKind::Reliable, &broadcast),
                Ok(CanvasMsg::ObjectCommitBroadcast {
                    scope: sa(11),
                    author: 42,
                    local_seq: 7,
                    z_order: 100,
                    revision: 101,
                    data
                })
            );
        }
    }

    #[test]
    fn object_erase_and_board_clear_round_trip() {
        let erase = encode_object_erase(wb(0), 55, 66);
        assert_eq!(
            decode(DataChannelKind::Reliable, &erase),
            Ok(CanvasMsg::ObjectErase {
                scope: wb(0),
                target_author: 55,
                target_seq: 66
            })
        );
        let erase_broadcast = encode_object_erase_broadcast(wb(0), 55, 66, 77);
        assert_eq!(
            decode(DataChannelKind::Reliable, &erase_broadcast),
            Ok(CanvasMsg::ObjectEraseBroadcast {
                scope: wb(0),
                target_author: 55,
                target_seq: 66,
                revision: 77
            })
        );
        for mode in [ClearMode::ClearMine, ClearMode::ClearPage] {
            let clear = encode_board_clear(wb(2), mode);
            assert_eq!(
                decode(DataChannelKind::Reliable, &clear),
                Ok(CanvasMsg::BoardClear {
                    scope: wb(2),
                    clear_mode: mode
                })
            );
            let clear_broadcast = encode_board_clear_broadcast(wb(2), mode, 88, 89);
            assert_eq!(
                decode(DataChannelKind::Reliable, &clear_broadcast),
                Ok(CanvasMsg::BoardClearBroadcast {
                    scope: wb(2),
                    clear_mode: mode,
                    actor_id: 88,
                    revision: 89
                })
            );
        }
    }

    #[test]
    fn snapshot_chunk_round_trips() {
        let payload = encode_snapshot_chunk(9, 10, 1, 3, &[1, 2, 3, 4, 5]);
        assert_eq!(
            decode(DataChannelKind::Reliable, &payload),
            Ok(CanvasMsg::BoardSnapshotChunk {
                snapshot_id: 9,
                revision: 10,
                chunk_idx: 1,
                total_chunks: 3,
                payload: vec![1, 2, 3, 4, 5]
            })
        );
        // An empty final chunk is legal: payload_len 0 is within bounds.
        let empty = encode_snapshot_chunk(9, 10, 2, 3, &[]);
        assert!(decode(DataChannelKind::Reliable, &empty).is_ok());
    }

    #[test]
    fn annotation_control_and_state_round_trip() {
        for allow in [false, true] {
            let payload = encode_annotation_control(allow);
            assert_eq!(payload.len(), 3, "fixed one-byte body");
            assert_eq!(
                decode(DataChannelKind::Reliable, &payload),
                Ok(CanvasMsg::AnnotationControl {
                    allow_viewers_annotate: allow
                })
            );
        }
        // Active names a session; inactive may name session 0.
        for (active, session) in [(true, 7u32), (false, 0)] {
            let payload = encode_annotation_state_broadcast(active, session, 99, true, 1234);
            assert_eq!(payload.len(), 24, "fixed 22-byte body");
            assert_eq!(
                decode(DataChannelKind::Reliable, &payload),
                Ok(CanvasMsg::AnnotationStateBroadcast {
                    active,
                    share_session: session,
                    presenter_id: 99,
                    allow_viewers_annotate: true,
                    revision: 1234
                })
            );
        }
    }

    #[test]
    fn resync_accepts_whiteboard_annotation_and_files_domains() {
        for domain in [
            RESYNC_DOMAIN_WHITEBOARD,
            RESYNC_DOMAIN_SCREEN_ANNOTATION,
            RESYNC_DOMAIN_FILES,
        ] {
            assert_eq!(
                decode(DataChannelKind::Reliable, &encode_resync_request(domain)),
                Ok(CanvasMsg::ResyncRequest { domain })
            );
        }
        // The accepted set is exactly 1, 2, 3: nothing else.
        for domain in [0u8, 4, 255] {
            assert_eq!(
                decode(DataChannelKind::Reliable, &encode_resync_request(domain)),
                Err(CanvasDecodeError::BadFlag),
                "domain {domain} was accepted"
            );
        }
    }

    #[test]
    fn clear_modes_round_trip_and_from_u8_is_strict() {
        for mode in [
            ClearMode::ClearMine,
            ClearMode::ClearPage,
            ClearMode::ClearViewers,
        ] {
            assert_eq!(ClearMode::from_u8(mode.to_u8()), Some(mode));
            let clear = encode_board_clear(wb(0), mode);
            assert_eq!(
                decode(DataChannelKind::Reliable, &clear),
                Ok(CanvasMsg::BoardClear {
                    scope: wb(0),
                    clear_mode: mode
                })
            );
            let broadcast = encode_board_clear_broadcast(sa(2), mode, 5, 6);
            assert_eq!(
                decode(DataChannelKind::Reliable, &broadcast),
                Ok(CanvasMsg::BoardClearBroadcast {
                    scope: sa(2),
                    clear_mode: mode,
                    actor_id: 5,
                    revision: 6
                })
            );
        }
        assert_eq!(ClearMode::from_u8(0), None);
        assert_eq!(ClearMode::from_u8(4), None);
        assert_eq!(ClearMode::from_u8(255), None);
    }

    #[test]
    fn screen_annotation_scoped_commit_and_laser_share_the_session() {
        let scope = sa(0x0102_0304);
        let laser = encode_laser_move(scope, 10, 20);
        assert_eq!(
            decode(DataChannelKind::Realtime, &laser),
            Ok(CanvasMsg::LaserMove {
                scope,
                x: 10,
                y: 20
            })
        );
        let data = all_object_variants()[4].clone();
        let commit = encode_object_commit(scope, 3, &data);
        assert_eq!(
            decode(DataChannelKind::Reliable, &commit),
            Ok(CanvasMsg::ObjectCommit {
                scope,
                local_seq: 3,
                data: data.clone()
            })
        );
        // Text at the byte cap is legal under the session scope...
        let at_cap = CanvasObjectData::Text {
            color_rgba: 1,
            font_size_bp: 100,
            pos: pt(0, 0),
            text: "a".repeat(MAX_TEXT_BYTES),
        };
        assert!(
            decode(
                DataChannelKind::Reliable,
                &encode_object_commit(scope, 4, &at_cap)
            )
            .is_ok()
        );
        // ...and one byte over is refused.
        let over = CanvasObjectData::Text {
            color_rgba: 1,
            font_size_bp: 100,
            pos: pt(0, 0),
            text: "a".repeat(MAX_TEXT_BYTES + 1),
        };
        assert_eq!(
            decode(
                DataChannelKind::Reliable,
                &encode_object_commit(scope, 5, &over)
            ),
            Err(CanvasDecodeError::BadText)
        );
    }

    #[test]
    fn decode_refuses_bad_annotation_payloads() {
        // Active with no share session.
        assert_eq!(
            decode(
                DataChannelKind::Reliable,
                &encode_annotation_state_broadcast(true, 0, 1, true, 1)
            ),
            Err(CanvasDecodeError::BadFlag)
        );
        // Flag bytes are 0|1 only: control allow, state active, state allow.
        let mut bad = encode_annotation_control(true);
        bad[2] = 2;
        assert_eq!(
            decode(DataChannelKind::Reliable, &bad),
            Err(CanvasDecodeError::BadFlag)
        );
        let mut bad = encode_annotation_state_broadcast(true, 1, 1, true, 1);
        bad[2] = 2;
        assert_eq!(
            decode(DataChannelKind::Reliable, &bad),
            Err(CanvasDecodeError::BadFlag)
        );
        let mut bad = encode_annotation_state_broadcast(true, 1, 1, true, 1);
        bad[15] = 255;
        assert_eq!(
            decode(DataChannelKind::Reliable, &bad),
            Err(CanvasDecodeError::BadFlag)
        );
        // Truncated bodies never panic.
        for payload in [
            encode_annotation_control(true),
            encode_annotation_state_broadcast(true, 1, 1, true, 1),
        ] {
            assert_all_prefixes_err(DataChannelKind::Reliable, &payload);
        }
        // Trailing bytes are refused.
        for payload in [
            encode_annotation_control(false),
            encode_annotation_state_broadcast(false, 0, 0, false, 0),
        ] {
            let mut trailed = payload;
            trailed.push(0);
            assert_eq!(
                decode(DataChannelKind::Reliable, &trailed),
                Err(CanvasDecodeError::TrailingBytes)
            );
        }
    }

    #[test]
    fn maximal_valid_values_round_trip() {
        // Style width boundaries, on an arrow.
        for width in [15u16, 400u16] {
            let data = CanvasObjectData::Arrow {
                style: style(width),
                start: pt(0, 0),
                end: pt(1, 1),
            };
            let payload = encode_object_commit(wb(0), 1, &data);
            assert!(decode(DataChannelKind::Reliable, &payload).is_ok());
        }
        // 512-point freehand, 64-point delta, 500-byte text, 32768-byte
        // snapshot chunk, and a full 10-page board state.
        let freehand = CanvasObjectData::Freehand {
            tool: ToolKind::Pen,
            style: style(100),
            points: points(512),
        };
        let payload = encode_object_commit(wb(9), 1, &freehand);
        assert_eq!(
            decode(DataChannelKind::Reliable, &payload),
            Ok(CanvasMsg::ObjectCommit {
                scope: wb(9),
                local_seq: 1,
                data: freehand
            })
        );
        let delta = encode_stroke_delta(wb(0), 1, ToolKind::Pen, style(100), false, &points(64));
        assert!(decode(DataChannelKind::Realtime, &delta).is_ok());
        let text = CanvasObjectData::Text {
            color_rgba: 1,
            font_size_bp: 400,
            pos: pt(0, 0),
            text: "a".repeat(MAX_TEXT_BYTES),
        };
        let payload = encode_object_commit(wb(0), 1, &text);
        assert!(decode(DataChannelKind::Reliable, &payload).is_ok());
        let chunk = encode_snapshot_chunk(
            1,
            2,
            MAX_SNAPSHOT_CHUNKS - 1,
            MAX_SNAPSHOT_CHUNKS,
            &vec![0xabu8; MAX_SNAPSHOT_CHUNK_BYTES],
        );
        assert!(decode(DataChannelKind::Reliable, &chunk).is_ok());
        let state = encode_board_state_broadcast(true, 9, MAX_WHITEBOARD_PAGES, 1, true, 1);
        assert!(decode(DataChannelKind::Reliable, &state).is_ok());
    }

    #[test]
    fn decode_refuses_every_truncated_prefix_without_panicking() {
        let text_data = CanvasObjectData::Text {
            color_rgba: 1,
            font_size_bp: 100,
            pos: pt(1, 1),
            text: String::from("hello\nworld"),
        };
        let samples: Vec<(DataChannelKind, Vec<u8>)> = vec![
            (DataChannelKind::Realtime, encode_laser_move(wb(0), 1, 2)),
            (
                DataChannelKind::Realtime,
                encode_laser_broadcast(wb(0), 1, 2, 3, 4),
            ),
            (
                DataChannelKind::Realtime,
                encode_stroke_delta(wb(0), 1, ToolKind::Pen, style(100), true, &points(3)),
            ),
            (
                DataChannelKind::Realtime,
                encode_stroke_delta_broadcast(
                    sa(1),
                    1,
                    1,
                    ToolKind::Pen,
                    style(100),
                    true,
                    &points(3),
                ),
            ),
            (DataChannelKind::Reliable, encode_resync_request(1)),
            (
                DataChannelKind::Reliable,
                encode_board_control(BoardAction::SelectPage { page: 1 }),
            ),
            (
                DataChannelKind::Reliable,
                encode_board_state_broadcast(true, 0, 1, 1, true, 1),
            ),
            (
                DataChannelKind::Reliable,
                encode_object_commit(wb(0), 1, &text_data),
            ),
            (
                DataChannelKind::Reliable,
                encode_object_commit(wb(0), 1, &all_object_variants()[0]),
            ),
            (
                DataChannelKind::Reliable,
                encode_object_commit_broadcast(wb(0), 1, 1, 1, 1, &text_data),
            ),
            (
                DataChannelKind::Reliable,
                encode_object_erase_broadcast(wb(0), 1, 1, 1),
            ),
            (
                DataChannelKind::Reliable,
                encode_board_clear_broadcast(wb(0), ClearMode::ClearPage, 1, 1),
            ),
            (DataChannelKind::Reliable, encode_annotation_control(true)),
            (
                DataChannelKind::Reliable,
                encode_annotation_state_broadcast(true, 1, 1, true, 1),
            ),
            (
                DataChannelKind::Reliable,
                encode_snapshot_chunk(1, 1, 0, 2, &[9, 9, 9, 9]),
            ),
        ];
        for (channel, payload) in &samples {
            assert_all_prefixes_err(*channel, payload);
        }
    }

    #[test]
    fn decode_refuses_wrong_version_and_unknown_opcodes() {
        let mut bad_version = encode_laser_move(wb(0), 1, 2);
        bad_version[0] = 2;
        assert_eq!(
            decode(DataChannelKind::Realtime, &bad_version),
            Err(CanvasDecodeError::BadVersion)
        );
        assert_eq!(
            decode(DataChannelKind::Realtime, &[]),
            Err(CanvasDecodeError::TooShort)
        );
        assert_eq!(
            decode(DataChannelKind::Realtime, &[PROTOCOL_VERSION]),
            Err(CanvasDecodeError::TooShort)
        );
        for opcode in [0x00u8, 0x02, 0x10, 0x1f, 0x2f, 0xff] {
            assert_eq!(
                decode(DataChannelKind::Reliable, &[PROTOCOL_VERSION, opcode]),
                Err(CanvasDecodeError::UnknownOpcode(opcode)),
                "opcode {opcode:#04x} was not refused as unknown"
            );
        }
    }

    #[test]
    fn decode_refuses_each_family_on_the_wrong_channel() {
        let realtime_payloads: Vec<Vec<u8>> = vec![
            encode_laser_move(wb(0), 1, 2),
            encode_laser_broadcast(wb(0), 1, 2, 3, 4),
            encode_stroke_delta(wb(0), 1, ToolKind::Pen, style(100), true, &points(1)),
            encode_stroke_delta_broadcast(wb(0), 1, 1, ToolKind::Pen, style(100), true, &points(1)),
        ];
        for payload in &realtime_payloads {
            for channel in [DataChannelKind::Reliable, DataChannelKind::Files] {
                assert_eq!(
                    decode(channel, payload),
                    Err(CanvasDecodeError::WrongChannel)
                );
            }
        }
        let data = all_object_variants()[2].clone();
        let reliable_payloads: Vec<Vec<u8>> = vec![
            encode_resync_request(1),
            encode_board_control(BoardAction::Open),
            encode_board_state_broadcast(true, 0, 1, 1, true, 1),
            encode_object_commit(wb(0), 1, &data),
            encode_object_commit_broadcast(wb(0), 1, 1, 1, 1, &data),
            encode_object_erase(wb(0), 1, 1),
            encode_object_erase_broadcast(wb(0), 1, 1, 1),
            encode_board_clear(wb(0), ClearMode::ClearMine),
            encode_board_clear_broadcast(wb(0), ClearMode::ClearMine, 1, 1),
            encode_annotation_control(true),
            encode_annotation_state_broadcast(true, 1, 1, true, 1),
            encode_snapshot_chunk(1, 1, 0, 1, &[1]),
        ];
        for payload in &reliable_payloads {
            for channel in [DataChannelKind::Realtime, DataChannelKind::Files] {
                assert_eq!(
                    decode(channel, payload),
                    Err(CanvasDecodeError::WrongChannel)
                );
            }
        }
    }

    #[test]
    fn decode_refuses_bad_scope_tags_and_pages() {
        let mut bad_tag = encode_laser_move(wb(0), 1, 2);
        bad_tag[2] = 3;
        assert_eq!(
            decode(DataChannelKind::Realtime, &bad_tag),
            Err(CanvasDecodeError::BadScope)
        );
        bad_tag[2] = 0;
        assert_eq!(
            decode(DataChannelKind::Realtime, &bad_tag),
            Err(CanvasDecodeError::BadScope)
        );
        // Page 10 is the first invalid page; 255 must not wrap into validity.
        for page in [10u8, 255] {
            let payload = encode_laser_move(wb(page), 1, 2);
            assert_eq!(
                decode(DataChannelKind::Realtime, &payload),
                Err(CanvasDecodeError::BadPage),
                "page {page} was accepted"
            );
            let data = all_object_variants()[2].clone();
            let commit = encode_object_commit(wb(page), 1, &data);
            assert_eq!(
                decode(DataChannelKind::Reliable, &commit),
                Err(CanvasDecodeError::BadPage)
            );
        }
        let select = encode_board_control(BoardAction::SelectPage { page: 10 });
        assert_eq!(
            decode(DataChannelKind::Reliable, &select),
            Err(CanvasDecodeError::BadPage)
        );
    }

    #[test]
    fn decode_refuses_bad_point_counts() {
        let delta_zero = encode_stroke_delta(wb(0), 1, ToolKind::Pen, style(100), true, &[]);
        assert_eq!(
            decode(DataChannelKind::Realtime, &delta_zero),
            Err(CanvasDecodeError::BadPointCount)
        );
        let delta_65 = encode_stroke_delta(wb(0), 1, ToolKind::Pen, style(100), true, &points(65));
        assert_eq!(
            decode(DataChannelKind::Realtime, &delta_65),
            Err(CanvasDecodeError::BadPointCount)
        );
        for n in [0u16, 513] {
            let data = CanvasObjectData::Freehand {
                tool: ToolKind::Pen,
                style: style(100),
                points: points(n),
            };
            let payload = encode_object_commit(wb(0), 1, &data);
            assert_eq!(
                decode(DataChannelKind::Reliable, &payload),
                Err(CanvasDecodeError::BadPointCount),
                "{n} freehand points accepted"
            );
        }
    }

    #[test]
    fn decode_refuses_bad_text() {
        let bad_texts = [
            String::new(),
            "a".repeat(MAX_TEXT_BYTES + 1),
            String::from("tab\there"),
            String::from("carriage\rreturn"),
            String::from("nul\0byte"),
            String::from("bell\u{7}rings"),
        ];
        for text in bad_texts {
            let data = CanvasObjectData::Text {
                color_rgba: 1,
                font_size_bp: 100,
                pos: pt(0, 0),
                text,
            };
            let payload = encode_object_commit(wb(0), 1, &data);
            assert_eq!(
                decode(DataChannelKind::Reliable, &payload),
                Err(CanvasDecodeError::BadText)
            );
        }
        // Invalid UTF-8 cannot come through a String encoder: mutate the
        // two text bytes of an otherwise valid message.
        let mut payload = encode_object_commit(
            wb(0),
            1,
            &CanvasObjectData::Text {
                color_rgba: 1,
                font_size_bp: 100,
                pos: pt(0, 0),
                text: String::from("ab"),
            },
        );
        let n = payload.len();
        payload[n - 2] = 0xff;
        payload[n - 1] = 0xfe;
        assert_eq!(
            decode(DataChannelKind::Reliable, &payload),
            Err(CanvasDecodeError::BadText)
        );
    }

    #[test]
    fn decode_refuses_bad_style_widths_and_font_sizes() {
        for width in [0u16, 14, 401, 65535] {
            let data = CanvasObjectData::Arrow {
                style: style(width),
                start: pt(0, 0),
                end: pt(1, 1),
            };
            let payload = encode_object_commit(wb(0), 1, &data);
            assert_eq!(
                decode(DataChannelKind::Reliable, &payload),
                Err(CanvasDecodeError::BadStyle),
                "width {width} accepted"
            );
            let delta =
                encode_stroke_delta(wb(0), 1, ToolKind::Pen, style(width), true, &points(1));
            assert_eq!(
                decode(DataChannelKind::Realtime, &delta),
                Err(CanvasDecodeError::BadStyle)
            );
        }
        for font_size_bp in [0u16, 7, 401] {
            let data = CanvasObjectData::Text {
                color_rgba: 1,
                font_size_bp,
                pos: pt(0, 0),
                text: String::from("hi"),
            };
            let payload = encode_object_commit(wb(0), 1, &data);
            assert_eq!(
                decode(DataChannelKind::Reliable, &payload),
                Err(CanvasDecodeError::BadStyle),
                "font size {font_size_bp} accepted"
            );
        }
    }

    #[test]
    fn decode_refuses_bad_tools_flags_actions_and_domains() {
        // Deltas are pen/highlighter only.
        for tool in [ToolKind::Arrow, ToolKind::Rect, ToolKind::Text] {
            let payload = encode_stroke_delta(wb(0), 1, tool, style(100), true, &points(1));
            assert_eq!(
                decode(DataChannelKind::Realtime, &payload),
                Err(CanvasDecodeError::BadTool)
            );
        }
        // is_start at byte 15 for a whiteboard-scoped delta (see layout):
        // ver, op, tag, page, seq(4), tool, colour(4), width(2), is_start.
        let mut bad_start =
            encode_stroke_delta(wb(0), 1, ToolKind::Pen, style(100), true, &points(1));
        bad_start[15] = 2;
        assert_eq!(
            decode(DataChannelKind::Realtime, &bad_start),
            Err(CanvasDecodeError::BadFlag)
        );
        // Board-state open (byte 2) and allow (byte 13) flags.
        let mut bad_open = encode_board_state_broadcast(true, 0, 1, 1, true, 1);
        bad_open[2] = 2;
        assert_eq!(
            decode(DataChannelKind::Reliable, &bad_open),
            Err(CanvasDecodeError::BadFlag)
        );
        let mut bad_allow = encode_board_state_broadcast(true, 0, 1, 1, true, 1);
        bad_allow[13] = 255;
        assert_eq!(
            decode(DataChannelKind::Reliable, &bad_allow),
            Err(CanvasDecodeError::BadFlag)
        );
        // Board-control action and allow arg.
        let mut bad_action = encode_board_control(BoardAction::Open);
        bad_action[2] = 9;
        assert_eq!(
            decode(DataChannelKind::Reliable, &bad_action),
            Err(CanvasDecodeError::BadFlag)
        );
        let mut bad_arg =
            encode_board_control(BoardAction::SetAllowParticipantsDraw { allow: true });
        bad_arg[3] = 2;
        assert_eq!(
            decode(DataChannelKind::Reliable, &bad_arg),
            Err(CanvasDecodeError::BadFlag)
        );
        // Clear mode byte sits after the two scope bytes at offset 4.
        let mut bad_clear = encode_board_clear(wb(0), ClearMode::ClearMine);
        bad_clear[4] = 4;
        assert_eq!(
            decode(DataChannelKind::Reliable, &bad_clear),
            Err(CanvasDecodeError::BadFlag)
        );
        // Resync domains other than whiteboard (1), screen annotation (2)
        // and files (3).
        for domain in [0u8, 4, 255] {
            assert_eq!(
                decode(DataChannelKind::Reliable, &encode_resync_request(domain)),
                Err(CanvasDecodeError::BadFlag)
            );
        }
        // Object discriminator at offset 8 of a whiteboard commit.
        let data = CanvasObjectData::Arrow {
            style: style(100),
            start: pt(0, 0),
            end: pt(1, 1),
        };
        for disc in [0u8, 6, 255] {
            let mut payload = encode_object_commit(wb(0), 1, &data);
            payload[8] = disc;
            assert_eq!(
                decode(DataChannelKind::Reliable, &payload),
                Err(CanvasDecodeError::BadTool),
                "discriminator {disc} accepted"
            );
        }
    }

    #[test]
    fn decode_refuses_inconsistent_board_state_pages() {
        for (active_page, page_count) in [(0u8, 0u8), (0, 11), (2, 2), (5, 2)] {
            let payload = encode_board_state_broadcast(true, active_page, page_count, 1, true, 1);
            assert_eq!(
                decode(DataChannelKind::Reliable, &payload),
                Err(CanvasDecodeError::BadPage),
                "active {active_page} of {page_count} accepted"
            );
        }
    }

    #[test]
    fn decode_refuses_bad_snapshot_chunk_headers() {
        let cases: Vec<Vec<u8>> = vec![
            encode_snapshot_chunk(1, 1, 0, 0, &[1]),
            encode_snapshot_chunk(1, 1, 0, 65, &[1]),
            encode_snapshot_chunk(1, 1, 2, 2, &[1]),
            encode_snapshot_chunk(1, 1, 9, 2, &[1]),
            encode_snapshot_chunk(1, 1, 0, 1, &vec![0u8; MAX_SNAPSHOT_CHUNK_BYTES + 1]),
        ];
        for payload in &cases {
            assert_eq!(
                decode(DataChannelKind::Reliable, payload),
                Err(CanvasDecodeError::BadChunks)
            );
        }
    }

    #[test]
    fn decode_refuses_trailing_garbage() {
        let data = all_object_variants()[4].clone();
        let samples: Vec<(DataChannelKind, Vec<u8>)> = vec![
            (DataChannelKind::Realtime, encode_laser_move(wb(0), 1, 2)),
            (
                DataChannelKind::Realtime,
                encode_stroke_delta(wb(0), 1, ToolKind::Pen, style(100), true, &points(1)),
            ),
            (DataChannelKind::Reliable, encode_resync_request(1)),
            (
                DataChannelKind::Reliable,
                encode_board_control(BoardAction::Open),
            ),
            (
                DataChannelKind::Reliable,
                encode_board_state_broadcast(true, 0, 1, 1, true, 1),
            ),
            (
                DataChannelKind::Reliable,
                encode_object_commit(wb(0), 1, &data),
            ),
            (DataChannelKind::Reliable, encode_annotation_control(false)),
            (
                DataChannelKind::Reliable,
                encode_annotation_state_broadcast(true, 1, 1, false, 1),
            ),
            (
                DataChannelKind::Reliable,
                encode_snapshot_chunk(1, 1, 0, 1, &[1, 2]),
            ),
        ];
        for (channel, payload) in &samples {
            let mut trailed = payload.clone();
            trailed.push(0);
            assert_eq!(
                decode(*channel, &trailed),
                Err(CanvasDecodeError::TrailingBytes)
            );
        }
    }
}
