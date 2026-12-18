//! The canvas engine: whiteboard pages and (from Turn 3) screen-share
//! annotation, as pure deterministic state machines with no clock, no
//! transport, and no UI toolkit. The caller owns sockets and clocks and
//! feeds this module decoded [`openroom_proto::canvas`] messages; it owns
//! everything about what those messages *mean* for the board: stroke
//! simplification, pointer mapping, hit testing, per-scope scene state
//! with per-author undo, snapshot reassembly, and PNG export.
//!
//! Pieces:
//!
//! - [`simplify`] — live sample filtering and commit-time
//!   Ramer-Douglas-Peucker;
//! - [`content`] — screen-pixel <-> normalised-coordinate mapping for the
//!   16:9 whiteboard sheet (and, by parameter, any shared screen);
//! - [`hit_test`] — eraser hit tests in aspect-corrected space;
//! - [`scene`] — [`scene::CanvasScene`]: pages, commits/erases/clears,
//!   per-page undo/redo, live strokes, lasers;
//! - [`snapshot`] — chunk reassembly for late joiners;
//! - [`export`] — software rasteriser + PNG.
//!
//! Whiteboard pages are 0-based (`0..MAX_WHITEBOARD_PAGES`), exactly as
//! the wire carries them; see [`scene`] for the broadcast mapping.

pub mod content;
pub mod export;
pub mod hit_test;
pub mod scene;
pub mod simplify;
pub mod snapshot;

pub use content::{ContentRect, MonitorRect, fit_contain};
pub use export::{
    EXPORT_HEIGHT, EXPORT_WIDTH, encode_png, render_page, render_page_png, write_page_png_atomic,
    write_png_atomic,
};
pub use hit_test::hit;
pub use scene::{
    AUTHOR_TAG_TTL_MS, AuthorTagState, BoardState, CanvasObject, CanvasScene, LASER_TTL_MS,
    LIVE_STROKE_TTL_MS, LaserTrail, LiveStroke, ObjectEraseRequest, OverlayProjection, Page,
};
pub use simplify::{StrokeFilter, rdp, simplify_commit};
pub use snapshot::{SnapshotAssembler, SnapshotError};
