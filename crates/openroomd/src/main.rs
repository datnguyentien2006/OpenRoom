//! openroomd — the product binary: one process hosting HTTP/WS + the media
//! thread, wired from a TOML configuration file.
//!
//! Phase 1 shape (ADR-0010/0011): shards = 1, so one media thread inside the
//! same process as the axum server. Everything config-shaped — listen
//! address, session policy, entitlement plans, media policy — comes from the
//! file named on the command line (default `openroomd.toml`). No limit value in
//! this binary: a missing config entry is a startup error, not a default.
//!
//! `--version`/`-V` is the one argument that is not a config path: it reports
//! the commit the binary was built from (`OPENROOM_GIT_SHA`, stamped by build.rs) and
//! exits before any file is read, so it works with no config present.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use openroom_app::auth::{AuthConfig, AuthService, JsonAccountStore, MemoryAccountStore};
use openroom_app::entitle::EntitlementService;
use openroom_app::hub::{Hub, ServerMsg};
use openroom_app::rooms::{JsonRoomStore, MemoryRoomStore, RoomEvent, RoomService};
use openroom_domain::entitle::{Entitlements, Limits, Plan, PlanId};
use openroom_http::App;
use serde::Deserialize;

fn main() {
    let args: Vec<String> = std::env::args().collect();

    // The binary says which commit it is, and says it before anything is read
    // from disk: `openroomd --version` must answer even where there is no config.
    if matches!(args.get(1).map(String::as_str), Some("--version" | "-V")) {
        println!(
            "openroomd {} (git {})",
            env!("CARGO_PKG_VERSION"),
            env!("OPENROOM_GIT_SHA")
        );
        std::process::exit(0);
    }

    let cfg_path = args.get(1).map(String::as_str).unwrap_or("openroomd.toml");

    tracing_subscriber::fmt()
        .with_target(false)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let raw = match std::fs::read_to_string(cfg_path) {
        Ok(raw) => raw,
        Err(e) => {
            eprintln!("openroomd: cannot read {cfg_path}: {e}");
            std::process::exit(2);
        }
    };
    let cfg: FileConfig = match toml::from_str(&raw) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("openroomd: {cfg_path} is not valid configuration: {e}");
            std::process::exit(2);
        }
    };

    let runtime = match tokio::runtime::Runtime::new() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("openroomd: cannot start tokio: {e}");
            std::process::exit(2);
        }
    };
    if let Err(e) = runtime.block_on(serve(cfg)) {
        eprintln!("openroomd: {e}");
        std::process::exit(1);
    }
}

// -- config file shapes -------------------------------------------------------

#[derive(Deserialize)]
struct FileConfig {
    http: HttpCfg,
    auth: AuthCfg,
    entitlements: EntitlementsCfg,
    media: MediaCfg,
    meetings: MeetingsCfg,
    /// Where account records live. Absent or "memory" = in-memory (restarts
    /// forget accounts); a path = the JSON file store.
    #[serde(default)]
    accounts: String,
    /// TLS termination. Absent = plain HTTP (loopback dev only: the session
    /// cookie is `Secure`, so a browser refuses to store it over plain HTTP on
    /// a non-loopback origin). ADR-0012.
    #[serde(default)]
    tls: Option<TlsCfg>,
}

/// The server-side meeting clock, the identity policy, and where room state
/// lives.
#[derive(Deserialize)]
struct MeetingsCfg {
    /// How often deadlines are checked. The ticker is the only place a meeting
    /// ends without a request; keep it short enough that the deadline feels
    /// exact and long enough not to wake the process for nothing.
    tick_period_secs: u64,
    /// Warn the room once when this much time is left.
    expiry_warning_secs: u64,
    /// Where room state lives. Absent or "memory" = in-process (a restart
    /// forgets and therefore cannot enforce a deadline it no longer knows);
    /// a path = the JSON store, restored at start.
    #[serde(default)]
    rooms: String,
    /// Seconds added to the wall clock everywhere the server reads it. A
    /// test instrument (docs/adr/0016's restart proof uses it to jump past a
    /// configured deadline without waiting); production leaves it unset.
    #[serde(default)]
    clock_offset_secs: i64,
    /// "anonymous" (default) | "accounts". Anonymous is the product: a person
    /// types a room ID, a room password and a name. Accounts is kept compiled
    /// and tested so it can return after the project is public (ADR-0019).
    #[serde(default)]
    auth_mode: String,
    /// What a host may type as a room ID. Absent = the documented defaults.
    #[serde(default)]
    room_id: RoomIdCfg,
    /// Active rooms this process will hold. Absent = 1000. A process-wide
    /// defence, not a plan rule (plans cap a person, this caps the box).
    #[serde(default)]
    max_active_rooms: Option<u32>,
    /// How long a room with nobody in it keeps its ID; 0 = forever (only
    /// ending or the deadline releases it). Absent = 3600.
    #[serde(default)]
    idle_timeout_secs: Option<u64>,
    /// Refused joins allowed per room per client address, per minute. Only a
    /// join that was refused spends this budget (ADR-0020). Absent = 30.
    #[serde(default)]
    failed_joins_per_room_per_minute: Option<u32>,
    /// All join attempts per client address, any room, per minute — refused or
    /// not. Sized for a whole meeting arriving from one NAT address. Absent =
    /// 600.
    #[serde(default)]
    join_attempts_per_address_per_minute: Option<u32>,
    /// Per-address room creations per minute. 0 = unlimited. Absent = 10.
    #[serde(default)]
    room_creations_per_minute: Option<u32>,
}

/// The room-ID policy (ADR-0019). Everything here is a product decision about
/// what an ID may be, so it is configuration rather than code.
#[derive(Deserialize, Default)]
struct RoomIdCfg {
    /// Characters (after NFC normalisation), not bytes.
    #[serde(default)]
    min_len: Option<usize>,
    #[serde(default)]
    max_len: Option<usize>,
    /// Require at least one letter, one digit and one special character.
    #[serde(default)]
    require_all_classes: Option<bool>,
}

impl RoomIdCfg {
    fn policy(&self) -> Result<openroom_domain::room::RoomIdPolicy, String> {
        let mut p = openroom_domain::room::RoomIdPolicy::default();
        if let Some(v) = self.min_len {
            p.min_len = v;
        }
        if let Some(v) = self.max_len {
            p.max_len = v;
        }
        if let Some(v) = self.require_all_classes {
            p.require_all_classes = v;
        }
        if p.min_len == 0 {
            return Err("minimum length must be at least 1".to_string());
        }
        if p.max_len < p.min_len {
            return Err(format!(
                "maximum length {} is below the minimum {}",
                p.max_len, p.min_len
            ));
        }
        Ok(p)
    }
}

#[derive(Deserialize)]
struct TlsCfg {
    /// PEM certificate chain, leaf first.
    cert: String,
    /// PEM private key (PKCS#8, SEC1 or PKCS#1).
    key: String,
}

#[derive(Deserialize)]
struct HttpCfg {
    listen: String,
    /// Directory the built TS shell is served from.
    web_dir: String,
    /// The address(es) handed to browsers in SDP answers. One string, or a list
    /// to advertise several host candidates (the LAN IP for a phone plus
    /// `127.0.0.1` for a same-machine browser). Dev: the WSL eth0 address;
    /// prod: the public address (ADR-0011).
    #[serde(deserialize_with = "one_or_many_addr")]
    advertise: Vec<String>,
    /// The public page URL the invitation link (and its QR) is built on. Absent
    /// = the browser builds the link from its own address bar, which is wrong
    /// when the page is opened on `localhost` but the link must open on the LAN.
    #[serde(default)]
    public_base_url: Option<String>,
}

#[derive(Deserialize)]
struct AuthCfg {
    session_ttl_secs: u64,
    password_min_len: usize,
    password_max_len: usize,
    user_id_min_len: usize,
    user_id_max_len: usize,
}

#[derive(Deserialize)]
struct EntitlementsCfg {
    default_plan: String,
    plans: Vec<PlanCfg>,
    /// user id → plan id. Every entry is validated at startup.
    #[serde(default)]
    grants: std::collections::HashMap<String, String>,
}

#[derive(Deserialize)]
struct PlanCfg {
    id: String,
    max_room_participants: u32,
    max_live_rooms_per_user: u32,
    /// Seconds; 0 = no server-enforced cap.
    max_meeting_duration_secs: u64,
}

#[derive(Deserialize)]
struct MediaCfg {
    port: u16,
    // Policy overrides on top of the documented defaults (openroom-media::Config).
    // Absent keys keep the default; nothing here is a product limit.
    #[serde(default)]
    cap_bps: Option<u64>,
    #[serde(default)]
    budget_bps: Option<u64>,
    #[serde(default)]
    rank_period_ms: Option<u64>,
    /// Malformed access units a session may send per minute before the media
    /// plane disconnects it. 0 disables the budget.
    #[serde(default)]
    parse_errors_per_minute: Option<u32>,
}

async fn serve(cfg: FileConfig) -> Result<(), String> {
    // The test-instrument clock offset, first: a config that carries one has
    // to be refused before this process binds a socket or starts a thread.
    // Nonzero is refused unless OPENROOMD_TEST_CLOCK=1 is set (ADR-0016 explains
    // why the instrument exists; clock::install_offset explains the gate), and
    // an accepted offset announces itself in the log.
    openroom_http::clock::install_offset(
        cfg.meetings.clock_offset_secs,
        openroom_http::clock::test_clock_allowed(),
    )
    .map_err(|e| format!("meetings.clock_offset_secs: {e}"))?;

    let listen: SocketAddr = cfg
        .http
        .listen
        .parse()
        .map_err(|e| format!("http.listen: {e}"))?;
    let advertise: Vec<SocketAddr> = cfg
        .http
        .advertise
        .iter()
        .map(|a| a.parse().map_err(|e| format!("http.advertise {a:?}: {e}")))
        .collect::<Result<Vec<_>, _>>()?;
    if advertise.is_empty() {
        return Err("http.advertise must name at least one address".to_string());
    }
    let web_dir = std::path::PathBuf::from(&cfg.http.web_dir);
    if !web_dir.is_dir() {
        return Err(format!(
            "http.web_dir {:?} does not exist (build the TS shell first)",
            web_dir
        ));
    }
    // Absolute, symlink-resolved: the static handler guards traversal by
    // prefix-checking canonicalised request paths against this, and a
    // canonicalised path never sits under a relative one.
    let web_dir = web_dir
        .canonicalize()
        .map_err(|e| format!("http.web_dir: {e}"))?;

    // Entitlements: constructed, therefore validated — an unknown default or
    // grant fails the start.
    let plans: Vec<Plan> = cfg
        .entitlements
        .plans
        .iter()
        .map(|p| Plan {
            id: PlanId::new(p.id.clone()),
            limits: Limits {
                max_room_participants: p.max_room_participants,
                max_live_rooms_per_user: p.max_live_rooms_per_user,
                max_meeting_duration: match p.max_meeting_duration_secs {
                    0 => None,
                    s => Some(Duration::from_secs(s)),
                },
            },
        })
        .collect();
    let table = Entitlements::new(plans, PlanId::new(cfg.entitlements.default_plan.clone()))
        .map_err(|e| format!("entitlements: {e}"))?;
    let entitle = EntitlementService::new(table, cfg.entitlements.grants.clone())
        .map_err(|e| format!("entitlements: {e}"))?;

    // Accounts: file store when configured, memory otherwise (a dev choice,
    // spelled out in the config, not a silent default).
    let auth = match cfg.accounts.as_str() {
        "" | "memory" => AuthService::new(MemoryAccountStore::new(), auth_config(&cfg.auth)),
        path => {
            let store = JsonAccountStore::load(std::path::Path::new(path))
                .map_err(|e| format!("accounts {path:?}: {e}"))?;
            AuthService::new(store, auth_config(&cfg.auth))
        }
    };

    // Media thread (ADR-0010: Phase 1 = one shard).
    let mut media_cfg = openroom_media::Config::default();
    if let Some(v) = cfg.media.cap_bps {
        media_cfg.cap_bps = v;
    }
    if let Some(v) = cfg.media.budget_bps {
        media_cfg.budget_bps = v;
    }
    if let Some(ms) = cfg.media.rank_period_ms {
        media_cfg.rank_period = Duration::from_millis(ms);
    }
    if let Some(v) = cfg.media.parse_errors_per_minute {
        media_cfg.parse_error_limit = v;
    }
    let media = openroom_media::spawn_multi(advertise, cfg.media.port, media_cfg)
        .map_err(|e| format!("media bind :{}: {e}", cfg.media.port))?;

    // Room state: the store decides whether a restart resumes the same
    // meetings (and therefore the same deadlines) or forgets them.
    let service_limits = openroom_app::rooms::ServiceLimits {
        max_active_rooms: cfg.meetings.max_active_rooms.unwrap_or(1000),
        idle_timeout: Duration::from_secs(cfg.meetings.idle_timeout_secs.unwrap_or(3600)),
    };
    let rooms = match cfg.meetings.rooms.as_str() {
        "" | "memory" => RoomService::with_limits(
            std::sync::Arc::new(MemoryRoomStore::default()),
            service_limits,
        )
        .map_err(|e| format!("meetings.max_active_rooms: {e}"))?,
        path => RoomService::with_limits(
            std::sync::Arc::new(JsonRoomStore::new(path)),
            service_limits,
        )
        .map_err(|e| format!("rooms {path:?}: {e}"))?,
    };
    let rate =
        openroom_http::ratelimit::RateLimiter::new(openroom_http::ratelimit::RateLimitConfig {
            failed_joins_per_room_per_minute: cfg
                .meetings
                .failed_joins_per_room_per_minute
                .unwrap_or(30),
            join_attempts_per_address_per_minute: cfg
                .meetings
                .join_attempts_per_address_per_minute
                .unwrap_or(600),
            create_per_minute: cfg.meetings.room_creations_per_minute.unwrap_or(10),
        });

    let app = Arc::new(App {
        auth: Arc::new(auth),
        entitle: Arc::new(entitle),
        rooms: Arc::new(rooms),
        hub: Hub::new(),
        stage_order: std::sync::Mutex::new(()),
        media,
        web_dir,
        media_advertise: cfg.http.advertise.clone(),
        public_base_url: cfg.http.public_base_url.clone(),
        auth_mode: openroom_http::AuthMode::parse(&cfg.meetings.auth_mode)
            .map_err(|e| format!("meetings.auth_mode: {e}"))?,
        room_id_policy: cfg
            .meetings
            .room_id
            .policy()
            .map_err(|e| format!("meetings.room_id: {e}"))?,
        rate,
        rate_clock: openroom_http::clock::Clock::system(),
    });

    // Say which surface this process has, once: an operator who restarts a
    // deployment and sees "anonymous" where they expected accounts should not
    // have to infer it from a 404.
    tracing::info!(auth_mode = app.auth_mode.as_str(), "identity policy");

    // The test-instrument clock offset was installed (or refused) at the top
    // of this function, before anything could read the time.

    spawn_meeting_clock(&app, &cfg.meetings);
    spawn_breakout_clock(&app);

    tracing::info!(%listen, "openroomd up (http + ws + media)");
    let router = openroom_http::api::router(app);

    // Bind before serving, and log the address this process actually owns. A
    // configured port of 0 means "the OS picks", and whoever needs to reach the
    // server then needs the real number rather than the config's — the same
    // reason a container prints its port.
    let socket = std::net::TcpListener::bind(listen).map_err(|e| format!("bind {listen}: {e}"))?;
    socket
        .set_nonblocking(true)
        .map_err(|e| format!("bind {listen}: {e}"))?;
    let bound = socket
        .local_addr()
        .map_err(|e| format!("bind {listen}: {e}"))?;
    tracing::info!(%bound, "openroomd listening");

    // Plain HTTP is a loopback-only dev mode: the session cookie is Secure, so
    // browsers drop it on any non-loopback http:// origin. Say so once, loudly,
    // instead of debugging "login does nothing".
    if cfg.tls.is_none() && !bound.ip().is_loopback() {
        tracing::warn!(
            %bound,
            "no [tls] section: the Secure session cookie will NOT be stored by browsers \
             on a non-loopback origin — logins will appear to succeed and then fail"
        );
    }

    match cfg.tls {
        Some(tls) => {
            // Fail at start, not on the first handshake: a missing or
            // mismatched pair must never look like a working server.
            let config = axum_server::tls_rustls::RustlsConfig::from_pem_file(&tls.cert, &tls.key)
                .await
                .map_err(|e| format!("tls.cert {:?} / tls.key {:?}: {e}", tls.cert, tls.key))?;
            tracing::info!(cert = %tls.cert, "TLS on: https + wss");
            axum_server::from_tcp_rustls(socket, config)
                .map_err(|e| format!("bind {listen}: {e}"))?
                .serve(router.into_make_service_with_connect_info::<std::net::SocketAddr>())
                .await
                .map_err(|e| format!("server: {e}"))?;
        }
        None => {
            let listener = tokio::net::TcpListener::from_std(socket)
                .map_err(|e| format!("bind {listen}: {e}"))?;
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await
            .map_err(|e| format!("server: {e}"))?;
        }
    }
    Ok(())
}

/// Accept `advertise = "host:port"` (one address) or
/// `advertise = ["host:port", ...]` (several host candidates), so the shipped
/// example keeps its single address while a LAN deployment can list the LAN IP
/// and `127.0.0.1` together.
fn one_or_many_addr<'de, D>(de: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        One(String),
        Many(Vec<String>),
    }
    Ok(match OneOrMany::deserialize(de)? {
        OneOrMany::One(one) => vec![one],
        OneOrMany::Many(many) => many,
    })
}

fn auth_config(c: &AuthCfg) -> AuthConfig {
    AuthConfig {
        session_ttl: Duration::from_secs(c.session_ttl_secs),
        password_min_len: c.password_min_len,
        password_max_len: c.password_max_len,
        user_id_min_len: c.user_id_min_len,
        user_id_max_len: c.user_id_max_len,
    }
}

/// The server-side meeting clock.
///
/// Deadlines are enforced by the service, not by a request arriving: a meeting
/// that nobody touches must still end. The task is the only caller of
/// [`openroom_app::rooms::RoomService::tick`], and it fans the resulting events out
/// to the room's sockets — an expiry warning once, then the end.
fn spawn_meeting_clock(app: &Arc<App>, cfg: &MeetingsCfg) {
    let period = Duration::from_secs(cfg.tick_period_secs.max(1));
    let warning = Duration::from_secs(cfg.expiry_warning_secs);
    let app = Arc::clone(app);
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(period);
        // A missed tick (process pause, debugger) must not become a burst of
        // catch-up ticks: the deadline is absolute, so delaying is correct.
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            for event in app.rooms.tick(openroom_http::clock::now(), warning) {
                match event {
                    RoomEvent::Ended { room_id, reason } => {
                        tracing::info!(%room_id, ?reason, "meeting ended by the server clock");
                        app.hub.broadcast_all(&room_id, ServerMsg::RoomEnded);
                    }
                    RoomEvent::ExpiryWarning {
                        room_id,
                        seconds_left,
                    } => {
                        app.hub.broadcast_all(
                            &room_id,
                            ServerMsg::ExpiryWarning {
                                minutes_left: seconds_left.div_ceil(60),
                            },
                        );
                    }
                    _ => {}
                }
            }
        }
    });
}

/// The server-side breakout clock: one-second granularity so open -> closing
/// and closing -> hard-closed transitions happen on schedule even when the
/// host has disconnected or no request arrives. Child-room reap runs here too.
fn spawn_breakout_clock(app: &Arc<App>) {
    let app = Arc::clone(app);
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(1));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            let effects = app.rooms.tick_breakouts(openroom_http::clock::now());
            if effects.tree.is_some()
                || !effects.moves.is_empty()
                || !effects.ended_rooms.is_empty()
                || !effects.binary.is_empty()
            {
                openroom_http::breakout::fanout_effects(&app, effects);
            }
        }
    });
}

#[cfg(test)]
mod config_tests {
    use super::*;

    #[test]
    fn the_shipped_example_is_a_valid_configuration() {
        // The example is a deployment document, not documentation prose: if it
        // stops parsing, a new operator's first copy fails at startup.
        let raw = include_str!("../../../openroomd.toml.example");
        let cfg: FileConfig = toml::from_str(raw).expect("openroomd.toml.example must parse");
        assert_eq!(cfg.meetings.auth_mode, "anonymous");
        assert_eq!(cfg.http.advertise, vec!["127.0.0.1:7000"]);
        assert_eq!(cfg.http.public_base_url, None);
        assert_eq!(cfg.meetings.max_active_rooms, Some(1000));
        assert_eq!(cfg.meetings.idle_timeout_secs, Some(3600));
        assert_eq!(cfg.meetings.failed_joins_per_room_per_minute, Some(30));
        assert_eq!(cfg.meetings.join_attempts_per_address_per_minute, Some(600));
        assert_eq!(cfg.meetings.room_creations_per_minute, Some(10));

        // The shipped session TTL is 30 hours, so an accounts session never
        // expires before the longest (free-plan) meeting cap below; the
        // session cookie's Max-Age follows this TTL.
        assert_eq!(cfg.auth.session_ttl_secs, 108_000);

        // The shipped plans: the anonymous default is 50 seats with a
        // 30-hour cap, and the large-meeting add-on is 100 seats with the
        // same 30-hour cap. The numbers are the example's, not the code's.
        assert_eq!(cfg.entitlements.default_plan, "free");
        let plan = |id: &str| {
            cfg.entitlements
                .plans
                .iter()
                .find(|p| p.id == id)
                .unwrap_or_else(|| panic!("plan {id} must be configured"))
        };
        assert_eq!(plan("free").max_room_participants, 50);
        assert_eq!(plan("free").max_meeting_duration_secs, 108_000);
        assert_eq!(plan("large-meeting-100").max_room_participants, 100);
        assert_eq!(plan("large-meeting-100").max_meeting_duration_secs, 108_000);
    }

    #[test]
    fn advertise_accepts_one_address_or_a_list() {
        // The shipped example writes a single string; a LAN deployment lists the
        // LAN IP and 127.0.0.1. Both parse into the same Vec.
        let one: HttpCfg = toml::from_str(
            "listen = \"0.0.0.0:8080\"\nweb_dir = \"web/dist\"\nadvertise = \"127.0.0.1:7000\"",
        )
        .unwrap();
        assert_eq!(one.advertise, vec!["127.0.0.1:7000"]);
        assert_eq!(one.public_base_url, None);

        let many: HttpCfg = toml::from_str(
            "listen = \"0.0.0.0:8443\"\nweb_dir = \"web/dist\"\n\
             advertise = [\"192.168.1.20:7000\", \"127.0.0.1:7000\"]\n\
             public_base_url = \"https://192.168.1.20:8443/\"",
        )
        .unwrap();
        assert_eq!(many.advertise, vec!["192.168.1.20:7000", "127.0.0.1:7000"]);
        assert_eq!(
            many.public_base_url.as_deref(),
            Some("https://192.168.1.20:8443/")
        );
    }

    #[test]
    fn a_meetings_section_from_before_these_keys_still_starts() {
        // Every field added for ADR-0019/0020 is optional: a deployment file
        // written before them must load and mean the documented default.
        let cfg: MeetingsCfg =
            toml::from_str("tick_period_secs = 30\nexpiry_warning_secs = 600").unwrap();
        assert_eq!(cfg.auth_mode, "");
        assert_eq!(cfg.max_active_rooms, None);
        assert_eq!(cfg.idle_timeout_secs, None);
        assert_eq!(cfg.failed_joins_per_room_per_minute, None);
        assert_eq!(cfg.join_attempts_per_address_per_minute, None);
        assert_eq!(cfg.room_creations_per_minute, None);
        assert_eq!(
            cfg.room_id.policy().unwrap(),
            openroom_domain::room::RoomIdPolicy::default()
        );
    }
}
