//! zoom-http: the signalling adapter — HTTP + WebSocket, and the UI host.
//!
//! Layer position: an adapter under `app` (ADR-0011). Endpoints here are thin:
//! authenticate the session, authorise the action, then delegate to zoom-app.
//! Every server-side permission check lives in zoom-app or zoom-domain; this
//! crate never decides policy itself.

pub mod api;
pub mod clock;
pub mod staticfiles;
pub mod ws;

use std::path::PathBuf;
use std::sync::Arc;

use zoom_app::auth::AuthService;
use zoom_app::entitle::EntitlementService;
use zoom_app::hub::Hub;
use zoom_app::rooms::RoomService;
use zoom_media::MediaHandle;

/// Everything the handlers need, built once by zoomd (or a test).
pub struct App {
    pub auth: Arc<AuthService>,
    pub entitle: Arc<EntitlementService>,
    pub rooms: Arc<RoomService>,
    pub hub: Hub,
    pub media: MediaHandle,
    pub web_dir: PathBuf,
}

pub type AppShared = Arc<App>;

/// The session cookie's name (defined once; handlers and tests share it).
pub const COOKIE_NAME: &str = "zr_session";
