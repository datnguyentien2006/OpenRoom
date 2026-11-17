//! Synthetic load generator: one publisher + N receivers, all real WebRTC peers.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use s1_sfu::peer::{h264_frame, http_get_json, opus_frame, peer_shape, Peer};
use s1_sfu::sfu::{rss_kb, Slot};
use serde_json::{json, Value};
use str0m::media::MediaKind;

#[derive(Clone, Copy)]
struct Cfg {
    receivers: usize,
    seconds: u64,
    bitrate: u64,
    fps: u64,
    audio_bytes: usize,
}

struct PeerOut {
    label: String,
    connected: bool,
    frames: u64,
    bytes: u64,
    gaps: u64,
    first_frame_ms: Option<f64>,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "warn".into()),
        )
        .init();

    str0m::crypto::from_feature_flags().install_process_default();

    let mut server = "127.0.0.1:8080".to_string();
    let mut cfg = Cfg {
        receivers: 10,
        seconds: 20,
        bitrate: 1_500_000,
        fps: 30,
        audio_bytes: 80,
    };
    let mut out_file: Option<String> = None;

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        let key = args[i].clone();
        let val = args.get(i + 1).cloned().unwrap_or_default();
        match key.as_str() {
            "--server" => server = val,
            "--receivers" => cfg.receivers = val.parse()?,
            "--seconds" => cfg.seconds = val.parse()?,
            "--bitrate" => cfg.bitrate = val.parse()?,
            "--fps" => cfg.fps = val.parse()?,
            "--audio-bytes" => cfg.audio_bytes = val.parse()?,
            "--out" => out_file = Some(val),
            other => return Err(format!("unknown argument: {other}").into()),
        }
        i += 2;
    }

    let shape = peer_shape();
    let t0 = Instant::now();
    println!("signalling {} receivers against {server}", cfg.receivers);

    let mut peers: Vec<Peer> = Vec::with_capacity(cfg.receivers + 1);
    peers.push(Peer::connect(&server, "pub-0", &shape).map_err(|e| format!("publisher: {e}"))?);
    for n in 0..cfg.receivers {
        let label = format!("rcv-{n}");
        let p = Peer::connect(&server, &label, &shape)
            .map_err(|e| format!("{label}: {e}"))?;
        peers.push(p);
        if (n + 1) % 25 == 0 {
            println!("  {}/{} signalling done", n + 1, cfg.receivers);
        }
    }
    let signalling_s = t0.elapsed().as_secs_f64();

    // Interleave connection progress so all peers handshake concurrently.
    let connect_deadline = Instant::now() + Duration::from_secs(20);
    let mut buf = vec![0u8; 2048];
    loop {
        let mut pending = 0;
        for p in peers.iter_mut() {
            if !p.connected {
                pending += 1;
                p.pump(&mut buf, Duration::from_micros(200));
            }
        }
        if pending == 0 {
            break;
        }
        if Instant::now() > connect_deadline {
            println!("  {pending} peers still not connected at deadline");
            break;
        }
    }
    let connect_s = t0.elapsed().as_secs_f64() - signalling_s;
    let connected = peers.iter().filter(|p| p.connected).count();
    println!("connected {connected}/{} in {:.2}s total", peers.len(), t0.elapsed().as_secs_f64());

    let stop = Arc::new(AtomicBool::new(false));
    let start = Instant::now();

    // One thread per peer: each has its own UDP socket, like a real endpoint.
    let mut handles = Vec::new();
    for (idx, peer) in peers.into_iter().enumerate() {
        let stop = stop.clone();
        handles.push(std::thread::spawn(move || {
            run_peer(peer, idx == 0, cfg, start, stop)
        }));
    }

    // Report progress while the run is in flight.
    let reporter = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_secs(2));
                if !stop.load(Ordering::Relaxed) {
                    eprintln!("  ...{:.0}s", start.elapsed().as_secs_f64());
                }
            }
        })
    };

    std::thread::sleep(Duration::from_secs(cfg.seconds));
    stop.store(true, Ordering::Relaxed);

    let mut outs = Vec::new();
    for h in handles {
        outs.push(h.join().expect("peer thread panicked"));
    }
    let _ = reporter.join();
    let elapsed = start.elapsed().as_secs_f64();

    let receivers: Vec<&PeerOut> = outs.iter().filter(|o| o.label != "pub-0").collect();
    let frames: Vec<u64> = receivers.iter().map(|o| o.frames).collect();
    let firsts: Vec<f64> = receivers.iter().filter_map(|o| o.first_frame_ms).collect();
    let bytes_total: u64 = receivers.iter().map(|o| o.bytes).sum();
    let gaps_total: u64 = receivers.iter().map(|o| o.gaps).sum();

    let sfu_stats: Value = http_get_json(&server, "/stats")
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null);

    let mut sorted = frames.clone();
    sorted.sort_unstable();

    let summary = json!({
        "config": {
            "server": server,
            "receivers": cfg.receivers,
            "seconds": cfg.seconds,
            "bitrate_bps": cfg.bitrate,
            "fps": cfg.fps,
        },
        "timing": {
            "signalling_s": signalling_s,
            "connect_s": connect_s,
            "run_s": elapsed,
        },
        "peers": {
            "total": outs.len(),
            "connected": connected,
            "receivers_reporting": receivers.len(),
        },
        "receiver_frames": {
            "min": sorted.first().copied().unwrap_or(0),
            "median": sorted.get(sorted.len() / 2).copied().unwrap_or(0),
            "max": sorted.last().copied().unwrap_or(0),
            "sum": frames.iter().sum::<u64>(),
        },
        "first_frame_ms": {
            "n": firsts.len(),
            "avg": avg(&firsts),
            "max": firsts.iter().cloned().fold(0.0, f64::max),
        },
        "gaps_total": gaps_total,
        "bytes_delivered_total": bytes_total,
        "delivered_mbps": bytes_total as f64 * 8.0 / elapsed / 1e6,
        "loadgen": { "rss_kb": rss_kb(), "cpu_s": self_cpu_s() },
        "sfu": sfu_stats,
        "per_receiver": outs.iter().map(|o| json!({
            "label": o.label,
            "connected": o.connected,
            "frames": o.frames,
            "bytes": o.bytes,
            "gaps": o.gaps,
            "first_frame_ms": o.first_frame_ms,
        })).collect::<Vec<_>>(),
    });

    let text = serde_json::to_string_pretty(&summary)?;
    println!("{text}");
    if let Some(path) = out_file {
        std::fs::write(path, &text)?;
    }
    Ok(())
}

fn avg(v: &[f64]) -> f64 {
    if v.is_empty() {
        0.0
    } else {
        v.iter().sum::<f64>() / v.len() as f64
    }
}

fn run_peer(
    mut p: Peer,
    publish: bool,
    cfg: Cfg,
    start: Instant,
    stop: Arc<AtomicBool>,
) -> PeerOut {
    let mut buf = vec![0u8; 2048];
    let period = Duration::from_secs_f64(1.0 / cfg.fps as f64);
    let video_bytes = (cfg.bitrate as f64 / 8.0 / cfg.fps as f64) as usize;
    let mut next_tick = Instant::now();
    let mut last_idr = start - Duration::from_secs(10);
    let mut seq = 0u64;

    while !stop.load(Ordering::Relaxed) {
        let now = Instant::now();
        let mut wait = Duration::from_millis(20);

        if publish {
            if now >= next_tick {
                let elapsed = start.elapsed();
                let kf = p.keyframe_requested
                    || now.duration_since(last_idr) >= Duration::from_secs(2);
                if kf {
                    last_idr = now;
                }
                p.keyframe_requested = false;
                p.write_frame(
                    Slot { kind: MediaKind::Video, ord: 0 },
                    elapsed,
                    h264_frame(seq, video_bytes, kf),
                );
                p.write_frame(
                    Slot { kind: MediaKind::Audio, ord: 0 },
                    elapsed,
                    opus_frame(seq, cfg.audio_bytes),
                );
                seq += 1;
                next_tick += period;
                if next_tick < now {
                    next_tick = now + period;
                }
            }
            wait = next_tick.saturating_duration_since(Instant::now());
            // Never sleep longer than the next frame is due.
            wait = wait.min(period);
        }

        p.pump(&mut buf, wait);
    }

    PeerOut {
        label: p.label.clone(),
        connected: p.connected,
        frames: p.frames,
        bytes: p.bytes,
        gaps: p.gaps,
        first_frame_ms: p
            .first_frame_at
            .map(|t| (t.duration_since(start).as_secs_f64() * 1000.0 * 1000.0).round() / 1000.0),
    }
}

fn self_cpu_s() -> f64 {
    let Ok(stat) = std::fs::read_to_string("/proc/self/stat") else {
        return 0.0;
    };
    let Some(rest) = stat.rsplit_once(") ") else {
        return 0.0;
    };
    let fields: Vec<&str> = rest.1.split_whitespace().collect();
    // utime and stime are fields 14 and 15 of /proc/pid/stat, i.e. index 11 and
    // 12 after the comm field has been stripped.
    let utime: u64 = fields.get(11).and_then(|v| v.parse().ok()).unwrap_or(0);
    let stime: u64 = fields.get(12).and_then(|v| v.parse().ok()).unwrap_or(0);
    let ticks = 100.0; // USER_HZ is 100 on Linux/x86_64
    (utime + stime) as f64 / ticks
}

#[allow(dead_code)]
fn _unused(_: BTreeMap<String, Value>) {}