//! openroom-http: the signalling adapter — HTTP + WebSocket, and the UI host.
//!
//! Layer position: an adapter under `app` (ADR-0011). Endpoints here are thin:
//! authenticate the caller, authorise the action, then delegate to openroom-app.
//! Every server-side permission check lives in openroom-app or openroom-domain; this
//! crate never decides policy itself.
//!
//! Two deployment-wide choices are made here because they are about the
//! *surface* rather than about a room: whether accounts exist at all
//! ([`AuthMode`], ADR-0019), and what a valid room ID looks like
//! ([`RoomIdPolicy`], also ADR-0019). Both come from the configuration file.

pub mod api;
pub mod breakout;
pub mod clock;
pub mod ratelimit;
pub mod staticfiles;
pub mod ws;

use std::path::PathBuf;
use std::sync::Arc;

use openroom_app::auth::AuthService;
use openroom_app::entitle::EntitlementService;
use openroom_app::hub::Hub;
use openroom_app::rooms::RoomService;
use openroom_domain::room::RoomIdPolicy;
use openroom_media::MediaHandle;

/// Whether the deployment has accounts at all.
///
/// * [`AuthMode::Anonymous`] (the default): a person types a room ID, a room
///   password and a display name; the server mints a participant token. No
///   sign-up, no log-in, nothing to remember.
/// * [`AuthMode::Accounts`]: the pre-anonymous shape, kept compiled and
///   tested so accounts can come back after the project is public without
///   rebuilding them from a diff. The account gates *creating* a room and
///   carries its plan; participants in the room are still anonymous.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum AuthMode {
    #[default]
    Anonymous,
    Accounts,
}

impl AuthMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Anonymous => "anonymous",
            Self::Accounts => "accounts",
        }
    }

    /// Parse the configured value. Unknown values are a configuration error:
    /// a deployment that asks for "account" (typo) must not silently run
    /// without accounts.
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "anonymous" => Ok(Self::Anonymous),
            "accounts" => Ok(Self::Accounts),
            other => Err(format!(
                "unknown auth_mode {other:?} (anonymous | accounts)"
            )),
        }
    }
}

/// Everything the handlers need, built once by openroomd (or a test).
pub struct App {
    pub auth: Arc<AuthService>,
    pub entitle: Arc<EntitlementService>,
    pub rooms: Arc<RoomService>,
    pub hub: Hub,
    /// Serialises a stage transition with its fan-out. Handlers that may move
    /// the screen-share Stage hold this across the room-service mutation and
    /// the `PresenterChanged` broadcast: the mutation and the fan-out take
    /// different locks, so without one gate two transitions could each mutate
    /// and then broadcast in the opposite order, delivering an older frame
    /// second and leaving every client's Stage out of step with the server.
    pub stage_order: std::sync::Mutex<()>,
    pub media: MediaHandle,
    pub web_dir: PathBuf,
    /// The media host candidates `http.advertise` lists, most-preferred first.
    /// Reported by `GET /api/mode` for diagnostics; the client does not need it
    /// to connect.
    pub media_advertise: Vec<String>,
    /// The public page URL the invitation link is built on, when the deployment
    /// sets `http.public_base_url`. `None` = build the link from the browser's
    /// own address bar.
    pub public_base_url: Option<String>,
    /// Whether the account endpoints and account-gated room creation exist.
    pub auth_mode: AuthMode,
    /// What a host may type as a room ID.
    pub room_id_policy: RoomIdPolicy,
    /// Per-address limits on the two endpoints that mint state.
    pub rate: ratelimit::RateLimiter,
    /// The clock [`Self::rate`] reads. A deployment uses
    /// [`clock::Clock::system`]; the smoke tests pin it, because the limiter's
    /// window is a fixed wall-clock minute and a test that must observe "the
    /// second attempt in this minute" would otherwise race the boundary.
    pub rate_clock: clock::Clock,
}

pub type AppShared = Arc<App>;

/// The session cookie's name (defined once; handlers and tests share it).
pub const COOKIE_NAME: &str = "or_session";
