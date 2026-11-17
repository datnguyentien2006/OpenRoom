use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Query, State};
use axum::http::{header, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use s1_sfu::sfu::{Sfu, Stats};
use str0m::change::SdpOffer;
use tokio::sync::{mpsc, oneshot};

type Shared = Arc<Mutex<Stats>>;

struct Job {
    offer: SdpOffer,
    label: String,
    reply: oneshot::Sender<Result<(u64, str0m::change::SdpAnswer), String>>,
}

#[derive(Clone)]
struct AppState {
    jobs: mpsc::Sender<Job>,
    stats: Shared,
    reports: Arc<Mutex<HashMap<String, serde_json::Value>>>,
}

#[derive(Deserialize)]
struct OfferQuery {
    label: Option<String>,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "s1_sfu=info,s1_sfu::sfu=info".into()),
        )
        .init();

    str0m::crypto::from_feature_flags().install_process_default();

    let mut advertise: Option<IpAddr> = None;
    let mut udp_port: u16 = 9000;
    let mut http_port: u16 = 8080;
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--advertise" => {
                i += 1;
                advertise = Some(args.get(i).ok_or("--advertise needs an IP")?.parse()?);
            }
            "--udp-port" => {
                i += 1;
                udp_port = args.get(i).ok_or("--udp-port needs a port")?.parse()?;
            }
            "--http-port" => {
                i += 1;
                http_port = args.get(i).ok_or("--http-port needs a port")?.parse()?;
            }
            other => return Err(format!("unknown argument: {other}").into()),
        }
        i += 1;
    }

    let advertise_ip = advertise.unwrap_or_else(detect_ipv4);
    let advertise_addr = SocketAddr::new(advertise_ip, udp_port);

    let sock = Arc::new({
        // A UDP server that fan-outs 150 Mbps needs a real send buffer; the
        // 200 KB default would make the measurement about the kernel default
        // rather than about the SFU.
        use socket2::{Domain, Protocol as SockProtocol, Socket, Type};
        let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(SockProtocol::UDP))?;
        s.set_send_buffer_size(4 * 1024 * 1024)?;
        s.set_recv_buffer_size(1024 * 1024)?;
        s.bind(&SocketAddr::from(([0, 0, 0, 0], udp_port)).into())?;
        s.set_nonblocking(true)?;
        let (snd, rcv) = (s.send_buffer_size()?, s.recv_buffer_size()?);
        let std_sock: std::net::UdpSocket = s.into();
        let tok = tokio::net::UdpSocket::from_std(std_sock)?;
        tracing::info!(send_buf = snd, recv_buf = rcv, "socket buffers (kernel may clamp)");
        tok
    });
    let local = sock.local_addr()?;
    tracing::info!(%local, %advertise_addr, "udp bound");

    let stats: Shared = Arc::new(Mutex::new(Stats::default()));
    let (job_tx, job_rx) = mpsc::channel::<Job>(1024);

    let state = AppState {
        jobs: job_tx,
        stats: stats.clone(),
        reports: Arc::new(Mutex::new(HashMap::new())),
    };

    let app = Router::new()
        .route("/", get(root))
        .route("/offer", post(offer))
        .route("/stats", get(stats_handler))
        .route("/report", post(report))
        .route("/reports", get(reports_handler))
        .with_state(state);

    let media = tokio::spawn(media_loop(Sfu::new(sock.clone(), advertise_addr), job_rx, sock, stats));

    let listener = tokio::net::TcpListener::bind(("0.0.0.0", http_port)).await?;
    tracing::info!(addr = %listener.local_addr()?, "http listening");
    println!(
        "S1 SFU ready\n  page : http://{advertise_ip}:{http_port}/\n  media: {advertise_addr}\n  stats: http://{advertise_ip}:{http_port}/stats"
    );

    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;

    media.abort();
    Ok(())
}

async fn media_loop(
    mut sfu: Sfu,
    mut rx: mpsc::Receiver<Job>,
    sock: Arc<tokio::net::UdpSocket>,
    shared: Shared,
) {
    let mut buf = vec![0u8; 2048];
    let mut next_snapshot = Instant::now();

    loop {
        let now = Instant::now();
        sfu.drive_time(now);
        let deadline = sfu.poll_all();

        tokio::select! {
            biased;
            r = sock.recv_from(&mut buf) => {
                match r {
                    Ok((n, src)) => sfu.handle_datagram(&buf[..n], src),
                    Err(e) => tracing::warn!("udp recv error: {e}"),
                }
            }
            job = rx.recv() => {
                match job {
                    Some(job) => {
                        let res = sfu.accept_offer(job.offer, job.label);
                        let _ = job.reply.send(res);
                    }
                    None => return,
                }
            }
            _ = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)) => {}
        }

        if now >= next_snapshot {
            *shared.lock().unwrap() = sfu.snapshot();
            next_snapshot = now + Duration::from_millis(250);
        }
    }
}

async fn root() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        include_str!("../../web/index.html"),
    )
}

async fn offer(
    State(st): State<AppState>,
    Query(q): Query<OfferQuery>,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    let offer: SdpOffer = match serde_json::from_slice(&body) {
        Ok(o) => o,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                [("x-error", "bad-offer")],
                format!("{{\"error\":\"invalid offer json: {e}\"}}"),
            )
                .into_response();
        }
    };

    let label = q.label.unwrap_or_else(|| "browser".to_string());
    let (tx, rx) = oneshot::channel();
    if st.jobs.send(Job { offer, label, reply: tx }).await.is_err() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            [("x-error", "media-loop-down")],
            "{}".to_string(),
        )
            .into_response();
    }

    match rx.await {
        Ok(Ok((id, answer))) => {
            let json = serde_json::to_string(&answer).unwrap_or_else(|_| "{}".into());
            (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, "application/json".to_string()),
                    (
                        header::HeaderName::from_static("x-client-id"),
                        id.to_string(),
                    ),
                ],
                json,
            )
                .into_response()
        }
        Ok(Err(e)) => (
            StatusCode::BAD_REQUEST,
            [("x-error", "rejected")],
            format!("{{\"error\":{e:?}}}"),
        )
            .into_response(),
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            [("x-error", "media-loop-down")],
            "{}".to_string(),
        )
            .into_response(),
    }
}

async fn stats_handler(State(st): State<AppState>) -> impl IntoResponse {
    let s = st.stats.lock().unwrap().clone();
    Json(s)
}

/// A browser posts its own `getStats()` view here. This is how the automated
/// gate reads what the *receiving browser* actually decoded, without a driver.
async fn report(
    State(st): State<AppState>,
    Query(q): Query<OfferQuery>,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    let label = q.label.unwrap_or_else(|| "unknown".to_string());
    match serde_json::from_slice::<serde_json::Value>(&body) {
        Ok(mut v) => {
            if let Some(obj) = v.as_object_mut() {
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                obj.insert("received_at_ms".into(), serde_json::json!(now_ms));
            }
            st.reports.lock().unwrap().insert(label, v);
            StatusCode::NO_CONTENT
        }
        Err(_) => StatusCode::BAD_REQUEST,
    }
}

async fn reports_handler(State(st): State<AppState>) -> impl IntoResponse {
    Json(serde_json::Value::Object(
        st.reports
            .lock()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    ))
}

fn detect_ipv4() -> IpAddr {
    // A UDP socket connect() does not send anything; it just selects a route,
    // which tells us the address other hosts would see us on.
    std::net::UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| {
            s.connect("203.0.113.1:9")?;
            s.local_addr()
        })
        .map(|a| a.ip())
        .unwrap_or(IpAddr::from([127, 0, 0, 1]))
}