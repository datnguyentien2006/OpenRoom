//! S5 SFU server: HTTP signalling, one media thread, `/stats` for the harness.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use s5_simulcast::sfu::{Config, Role, Sfu, Stats};
use str0m::change::SdpOffer;
use tokio::sync::{mpsc, oneshot};

type Shared = Arc<Mutex<Stats>>;

struct Job {
    offer: SdpOffer,
    role: Role,
    label: String,
    subs: Vec<String>,
    reply: oneshot::Sender<Result<(u64, str0m::change::SdpAnswer), String>>,
}

/// A forced layer change for one subscriber, from `/switch`.
struct Switch {
    sub: String,
    layer: String,
    reply: oneshot::Sender<Result<usize, String>>,
}

#[derive(Clone)]
struct AppState {
    jobs: mpsc::UnboundedSender<Job>,
    switches: mpsc::UnboundedSender<Switch>,
    stats: Shared,
    reports: Arc<Mutex<HashMap<String, serde_json::Value>>>,
}

#[derive(Deserialize)]
struct OfferQuery {
    role: Option<String>,
    label: Option<String>,
    subs: Option<String>,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()),
        )
        .init();

    str0m::crypto::from_feature_flags().install_process_default();

    let mut http = "127.0.0.1:8080".to_string();
    let mut port: u16 = 9000;
    let mut advertise: Option<IpAddr> = None;
    let mut cfg = Config::default();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i + 1 < args.len() {
        let key = args[i].as_str();
        let val = args[i + 1].clone();
        match key {
            "--http" => http = val,
            "--port" => port = val.parse()?,
            "--advertise" => advertise = Some(val.parse()?),
            "--top-h" => cfg.top_h = val.parse()?,
            "--rank-period" => cfg.rank_period = Duration::from_secs_f64(val.parse()?),
            "--cap-kbps" => cfg.cap_bps = val.parse::<u64>()? * 1000,
            "--budget-kbps" => cfg.budget_bps = val.parse::<u64>()? * 1000,
            "--recover-hold-ms" => cfg.recover_hold = Duration::from_millis(val.parse()?),
            "--demote-hold-ms" => cfg.demote_hold = Duration::from_millis(val.parse()?),
            "--demote-ratio" => cfg.demote_ratio = val.parse()?,
            "--pushing-ratio" => cfg.pushing_ratio = val.parse()?,
            "--low-kbps" => cfg.low_bps = val.parse::<u64>()? * 1000,
            "--high-kbps" => cfg.high_bps = val.parse::<u64>()? * 1000,
            "--audio-kbps" => cfg.audio_bps = val.parse::<u64>()? * 1000,
            "--send-buffer-video" => cfg.send_buffer_video = val.parse()?,
            "--send-buffer-audio" => cfg.send_buffer_audio = val.parse()?,
            other => return Err(format!("unknown argument: {other}").into()),
        }
        i += 2;
    }

    let advertise = SocketAddr::new(
        advertise.unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        port,
    );

    // Large socket buffers: without them the measurement is about the kernel's
    // 200 KB default, not about the SFU.
    let (sock, rcvbuf, sndbuf) = {
        let s = socket2::Socket::new(
            socket2::Domain::IPV4,
            socket2::Type::DGRAM,
            Some(socket2::Protocol::UDP),
        )?;
        s.set_reuse_address(true)?;
        s.set_recv_buffer_size(8 * 1024 * 1024)?;
        s.set_send_buffer_size(8 * 1024 * 1024)?;
        s.bind(&SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port).into())?;
        let rcv = s.recv_buffer_size()?;
        let snd = s.send_buffer_size()?;
        (Arc::new(std::net::UdpSocket::from(s)), rcv, snd)
    };
    tracing::info!(rcvbuf, sndbuf, "media socket bound");

    let sfu = Sfu::new(sock.clone(), advertise, cfg.clone());
    let stats: Shared = Arc::new(Mutex::new(Stats::default()));
    let (job_tx, job_rx) = mpsc::unbounded_channel::<Job>();
    let (switch_tx, switch_rx) = mpsc::unbounded_channel::<Switch>();

    // Media runs on its own OS thread: the hot path is blocking recv + no async
    // overhead, and it keeps the measurement honest.
    let media_stats = stats.clone();
    std::thread::Builder::new()
        .name("media".into())
        .spawn(move || media_loop(sock, sfu, job_rx, switch_rx, media_stats))?;

    let state = AppState {
        jobs: job_tx,
        switches: switch_tx,
        stats,
        reports: Arc::new(Mutex::new(HashMap::new())),
    };
    let app = Router::new()
        .route("/", get(root))
        .route("/offer", post(offer))
        .route("/stats", get(get_stats))
        .route("/report", post(report))
        .route("/reports", get(reports_handler))
        .route("/switch", post(switch_layer))
        .route("/healthz", get(|| async { "ok" }))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(&http).await?;
    tracing::info!("http listening on {http}, media on {advertise}");
    println!("sfu ready: http={http} media={advertise}");
    axum::serve(listener, app).await?;
    Ok(())
}

fn media_loop(
    sock: Arc<std::net::UdpSocket>,
    mut sfu: Sfu,
    mut rx: mpsc::UnboundedReceiver<Job>,
    mut switches: mpsc::UnboundedReceiver<Switch>,
    stats: Shared,
) {
    let mut buf = vec![0u8; 2048];
    let mut next_wake = Instant::now();
    let mut last_stats = Instant::now();
    let mut last_log = Instant::now();

    // Must be set before the first recv: without a timeout the very first
    // iteration blocks forever, and the first thing that would have woken it is
    // the answer to a signalling job it has not picked up yet.
    let _ = sock.set_read_timeout(Some(Duration::from_millis(2)));

    loop {
        while let Ok(job) = rx.try_recv() {
            let res = sfu.accept_offer(job.offer, job.role, job.label, job.subs);
            if let Err(e) = &res {
                tracing::warn!("accept_offer failed: {e}");
            }
            let _ = job.reply.send(res);
        }

        while let Ok(sw) = switches.try_recv() {
            let res = match s5_simulcast::sfu::Layer::of_rid(sw.layer.as_str().into()) {
                Some(layer) => sfu.force_layer(&sw.sub, layer),
                None => Err(format!("unknown layer name {:?}", sw.layer)),
            };
            if let Err(e) = &res {
                tracing::warn!("switch failed: {e}");
            }
            let _ = sw.reply.send(res);
        }

        let now = Instant::now();
        let mut got = 0usize;
        // Bounded batch: a flood must not starve timers or the HTTP queue.
        while got < 512 {
            match sock.recv_from(&mut buf) {
                Ok((n, src)) => {
                    sfu.handle_datagram(&buf[..n], src);
                    got += 1;
                }
                Err(_) => break,
            }
        }

        if got > 0 || now >= next_wake {
            let t = Instant::now();
            next_wake = sfu.poll_all();
            sfu.note_loop(t.elapsed().as_nanos() as u64, got);
        }

        if last_stats.elapsed() >= Duration::from_millis(500) {
            *stats.lock().unwrap() = sfu.snapshot();
            last_stats = Instant::now();
        }

        if last_log.elapsed() >= Duration::from_secs(10) {
            let s = sfu.snapshot();
            tracing::info!(
                clients = s.clients,
                streams = s.receiver_streams,
                mbps = (s.mbps_out * 10.0).round() / 10.0,
                pps_out = s.pps_out as u64,
                rss_mb = s.rss_kb / 1024,
                cap_drops = s.cap_drops,
                "10s"
            );
            last_log = Instant::now();
        }

        let wait = next_wake
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(2));
        let _ = sock.set_read_timeout(Some(wait.max(Duration::from_micros(100))));
    }
}

async fn offer(
    State(state): State<AppState>,
    Query(q): Query<OfferQuery>,
    Json(offer): Json<SdpOffer>,
) -> impl IntoResponse {
    let role = match q.role.as_deref() {
        Some("pub") => Role::Pub,
        Some("sub") => Role::Sub,
        other => {
            return (
                StatusCode::BAD_REQUEST,
                format!("role must be pub or sub, got {other:?}"),
            )
                .into_response();
        }
    };
    let label = q.label.unwrap_or_default();
    if label.is_empty() {
        return (StatusCode::BAD_REQUEST, "label required".to_string()).into_response();
    }
    let subs = q
        .subs
        .map(|s| {
            s.split(',')
                .filter(|x| !x.is_empty())
                .map(|x| x.to_string())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if role == Role::Sub && subs.is_empty() {
        return (StatusCode::BAD_REQUEST, "subs required".to_string()).into_response();
    }

    let (tx, rx) = oneshot::channel();
    let job = Job {
        offer,
        role,
        label,
        subs,
        reply: tx,
    };
    if state.jobs.send(job).is_err() {
        return (StatusCode::SERVICE_UNAVAILABLE, "media loop gone".to_string()).into_response();
    }
    match rx.await {
        Ok(Ok((_id, answer))) => Json(answer).into_response(),
        Ok(Err(e)) => (StatusCode::BAD_REQUEST, e).into_response(),
        Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, "no reply".to_string()).into_response(),
    }
}

async fn get_stats(State(state): State<AppState>) -> impl IntoResponse {
    let s = state.stats.lock().unwrap().clone();
    Json(s).into_response()
}

async fn root() -> impl IntoResponse {
    (
        [(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")],
        include_str!("../../web/index.html"),
    )
}

async fn report(
    State(state): State<AppState>,
    Query(q): Query<ReportQuery>,
    Json(v): Json<serde_json::Value>,
) -> impl IntoResponse {
    state
        .reports
        .lock()
        .unwrap()
        .insert(q.label, v);
    StatusCode::OK
}

async fn reports_handler(State(state): State<AppState>) -> impl IntoResponse {
    let r = state.reports.lock().unwrap().clone();
    Json(r).into_response()
}

#[derive(Deserialize)]
struct ReportQuery {
    label: String,
}

#[derive(Deserialize)]
struct SwitchQuery {
    sub: String,
    /// Target layer: `q` (low) or `h` (high).
    to: String,
}

async fn switch_layer(
    State(state): State<AppState>,
    Query(q): Query<SwitchQuery>,
) -> impl IntoResponse {
    if q.to != "q" && q.to != "h" {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": format!("to must be q or h, got {:?}", q.to) })),
        )
            .into_response();
    }
    let (tx, rx) = oneshot::channel();
    let sw = Switch {
        sub: q.sub,
        layer: q.to.clone(),
        reply: tx,
    };
    if state.switches.send(sw).is_err() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({ "error": "media loop gone" })),
        )
            .into_response();
    }
    match rx.await {
        Ok(Ok(changed)) => Json(serde_json::json!({ "changed": changed, "layer": q.to })).into_response(),
        Ok(Err(e)) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": "no reply" })),
        )
            .into_response(),
    }
}

