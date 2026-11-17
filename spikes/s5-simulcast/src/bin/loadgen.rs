//! S5 load generator: N publishers x M subscribers x K subscriptions.
//!
//! Every peer is a real WebRTC endpoint (own UDP socket, own DTLS/SRTP session,
//! own thread) talking to the SFU in another process. The report is built from
//! what the receivers actually got, per stream, so layer assignment can be
//! checked from the outside instead of trusted from the SFU's own counters.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use s5_simulcast::endpoint::{http_get, LayerCfg, Peer, Publisher, Subscriber};
use serde_json::{json, Value};
use str0m::media::Mid;

#[derive(Clone, Copy)]
struct Cfg {
    pubs: usize,
    subs: usize,
    streams: usize,
    seconds: u64,
    fps: u32,
    audio_pps: u32,
    q_kbps: u64,
    h_kbps: u64,
    audio_kbps: u64,
    kf_every: u64,
}

#[derive(Default)]
struct Counter {
    mid_to_k: HashMap<Mid, usize>,
    streams: Vec<StreamStat>,
}

#[derive(Default, Clone)]
struct StreamStat {
    frames: u64,
    bytes: u64,
    gaps: u64,
    first_at: Option<Instant>,
}

impl Counter {
    fn on(&mut self, mid: Mid, bytes: usize, contiguous: bool) {
        if let Some(&k) = self.mid_to_k.get(&mid) {
            let s = &mut self.streams[k];
            if s.first_at.is_none() {
                s.first_at = Some(Instant::now());
            }
            if !contiguous {
                s.gaps += 1;
            }
            s.frames += 1;
            s.bytes += bytes as u64;
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()),
        )
        .init();
    str0m::crypto::from_feature_flags().install_process_default();

    let mut server = "127.0.0.1:8080".to_string();
    let mut cfg = Cfg {
        pubs: 100,
        subs: 100,
        streams: 25,
        seconds: 60,
        fps: 30,
        audio_pps: 50,
        q_kbps: 250,
        h_kbps: 700,
        audio_kbps: 32,
        kf_every: 60,
    };
    let mut out_file: Option<String> = None;

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i + 1 < args.len() {
        let key = args[i].as_str();
        let val = args[i + 1].clone();
        match key {
            "--server" => server = val,
            "--pubs" => cfg.pubs = val.parse()?,
            "--subs" => cfg.subs = val.parse()?,
            "--streams" => cfg.streams = val.parse()?,
            "--seconds" => cfg.seconds = val.parse()?,
            "--fps" => cfg.fps = val.parse()?,
            "--audio-pps" => cfg.audio_pps = val.parse()?,
            "--q-kbps" => cfg.q_kbps = val.parse()?,
            "--h-kbps" => cfg.h_kbps = val.parse()?,
            "--audio-kbps" => cfg.audio_kbps = val.parse()?,
            "--kf-every" => cfg.kf_every = val.parse()?,
            "--out" => out_file = Some(val),
            other => return Err(format!("unknown argument: {other}").into()),
        }
        i += 2;
    }

    let q_bytes = (cfg.q_kbps as f64 * 1000.0 / 8.0 / cfg.fps as f64) as usize;
    let h_bytes = (cfg.h_kbps as f64 * 1000.0 / 8.0 / cfg.fps as f64) as usize;
    let audio_bytes = (cfg.audio_kbps as f64 * 1000.0 / 8.0 / cfg.audio_pps as f64) as usize;
    println!(
        "topology: {} pubs x {} subs x {} streams | q={}B h={}B audio={}B @ {}fps",
        cfg.pubs, cfg.subs, cfg.streams, q_bytes, h_bytes, audio_bytes, cfg.fps
    );

    let t_setup = Instant::now();
    let mut buf = vec![0u8; 2048];

    // --- publishers -------------------------------------------------------
    let mut pubs: Vec<Publisher> = Vec::with_capacity(cfg.pubs);
    for n in 0..cfg.pubs {
        let label = format!("pub-{n:03}");
        pubs.push(Publisher::connect(&server, &label).map_err(|e| format!("{label}: {e}"))?);
        if (n + 1) % 25 == 0 {
            println!("  {}/{} publishers signalled", n + 1, cfg.pubs);
        }
    }
    wait_connected(
        pubs.iter_mut().map(|p| &mut p.peer).collect(),
        &mut buf,
        Duration::from_secs(30),
        "publishers",
    );

    // --- subscribers ------------------------------------------------------
    let mut subs: Vec<(Subscriber, Counter)> = Vec::with_capacity(cfg.subs);
    for n in 0..cfg.subs {
        let label = format!("sub-{n:03}");
        let wanted: Vec<String> = (0..cfg.streams.min(cfg.pubs))
            .map(|k| format!("pub-{:03}", (n + k) % cfg.pubs))
            .collect();
        let s = Subscriber::connect(&server, &label, &wanted, true)
            .map_err(|e| format!("{label}: {e}"))?;
        let mut counter = Counter::default();
        counter.mid_to_k = s.mid_to_k.clone();
        counter.streams = vec![StreamStat::default(); s.mid_to_k.len()];
        subs.push((s, counter));
        if (n + 1) % 25 == 0 {
            println!("  {}/{} subscribers signalled", n + 1, cfg.subs);
        }
    }
    wait_connected(
        subs.iter_mut().map(|(s, _)| &mut s.peer).collect(),
        &mut buf,
        Duration::from_secs(60),
        "subscribers",
    );
    let setup_s = t_setup.elapsed().as_secs_f64();

    let connected_pubs = pubs.iter().filter(|p| p.peer.connected).count();
    let connected_subs = subs.iter().filter(|(s, _)| s.peer.connected).count();
    println!(
        "connected: {connected_pubs}/{} publishers, {connected_subs}/{} subscribers in {setup_s:.1}s",
        cfg.pubs, cfg.subs
    );

    let sfu_before: Value = http_get(&server, "/stats")
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null);

    // --- run --------------------------------------------------------------
    let t0 = Instant::now();
    for p in pubs.iter_mut() {
        p.start = t0;
    }
    let layer = LayerCfg {
        fps: cfg.fps,
        audio_pps: cfg.audio_pps,
        q_bytes,
        h_bytes,
        audio_bytes,
        kf_every: cfg.kf_every,
    };

    let stop = Arc::new(AtomicBool::new(false));

    let mut pub_handles = Vec::with_capacity(pubs.len());
    for p in pubs {
        let stop = stop.clone();
        pub_handles.push(std::thread::spawn(move || run_publisher(p, layer, stop)));
    }
    let mut sub_handles = Vec::with_capacity(subs.len());
    for (s, c) in subs {
        let stop = stop.clone();
        sub_handles.push(std::thread::spawn(move || run_subscriber(s, c, stop)));
    }
    println!(
        "  {} peer threads running",
        pub_handles.len() + sub_handles.len()
    );

    std::thread::sleep(Duration::from_secs(cfg.seconds));
    stop.store(true, Ordering::Relaxed);

    let pub_out: Vec<Publisher> = pub_handles
        .into_iter()
        .map(|h| h.join().expect("publisher thread panicked"))
        .collect();
    let sub_out: Vec<(Subscriber, Counter)> = sub_handles
        .into_iter()
        .map(|h| h.join().expect("subscriber thread panicked"))
        .collect();
    let window_s = t0.elapsed().as_secs_f64();

    let sfu_after: Value = http_get(&server, "/stats")
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null);

    // --- analysis ---------------------------------------------------------
    let mut per_sub = Vec::new();
    let mut all_frames = Vec::new();
    let mut gaps_total = 0u64;
    let mut first_ms = Vec::new();
    let mut high_streams_total = 0usize;
    let mut low_streams_total = 0usize;
    let mut dead_streams = 0usize;
    let mut stream_mbps: Vec<f64> = Vec::new();
    let mut worst_ratio = 1.0f64;
    let expected = window_s * cfg.fps as f64;
    let mut delivered_bytes = 0u64;

    for (s, c) in &sub_out {
        let frames: u64 = c.streams.iter().map(|x| x.frames).sum();
        let bytes: u64 = c.streams.iter().map(|x| x.bytes).sum();
        let gaps: u64 = c.streams.iter().map(|x| x.gaps).sum();
        delivered_bytes += bytes;
        let mut hi = 0usize;
        let mut lo = 0usize;
        let mut dead = 0usize;
        let mut worst = f64::MAX;
        for st in &c.streams {
            if st.frames == 0 {
                dead += 1;
                continue;
            }
            let mbps = st.bytes as f64 * 8.0 / window_s.max(1e-3) / 1e6;
            stream_mbps.push(mbps);
            // The policy targets ~0.25 vs ~0.70 Mbps; split at the midpoint.
            if mbps > 0.45 {
                hi += 1;
            } else {
                lo += 1;
            }
            worst = worst.min(st.frames as f64 / expected.max(1.0));
        }
        if dead > 0 {
            dead_streams += dead;
        }
        high_streams_total += hi;
        low_streams_total += lo;
        gaps_total += gaps;
        all_frames.push(frames);
        if worst != f64::MAX {
            worst_ratio = worst_ratio.min(worst);
        }
        if let Some(f) = c.streams.iter().filter_map(|x| x.first_at).min() {
            first_ms.push(f.duration_since(t0).as_secs_f64() * 1000.0);
        }
        per_sub.push(json!({
            "label": s.peer.label,
            "connected": s.peer.connected,
            "streams": c.streams.len(),
            "high": hi,
            "low": lo,
            "dead": dead,
            "frames": frames,
            "gaps": gaps,
            "mbps": bytes as f64 * 8.0 / window_s.max(1e-3) / 1e6,
        }));
    }

    let mut sorted = all_frames.clone();
    sorted.sort_unstable();
    stream_mbps.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

    let report = json!({
        "topology": {
            "publishers": cfg.pubs,
            "subscribers": cfg.subs,
            "streams_per_subscriber": cfg.streams,
            "receiver_streams": cfg.subs * cfg.streams,
            "fps": cfg.fps,
            "audio_pps": cfg.audio_pps,
            "q_kbps": cfg.q_kbps,
            "h_kbps": cfg.h_kbps,
            "audio_kbps": cfg.audio_kbps,
            "seconds_requested": cfg.seconds,
        },
        "timing": { "setup_s": setup_s, "window_s": window_s },
        "peers": {
            "publishers_connected": connected_pubs,
            "subscribers_connected": connected_subs,
        },
        "receivers": {
            "frames_min": sorted.first().copied().unwrap_or(0),
            "frames_median": sorted.get(sorted.len() / 2).copied().unwrap_or(0),
            "frames_max": sorted.last().copied().unwrap_or(0),
            "expected_frames_per_stream": expected,
            "worst_stream_frame_ratio": worst_ratio,
            "gaps_total": gaps_total,
            "dead_streams": dead_streams,
            "first_frame_ms_avg": avg(&first_ms),
            "first_frame_ms_max": first_ms.iter().cloned().fold(0.0, f64::max),
        },
        "layers": {
            "high_streams": high_streams_total,
            "low_streams": low_streams_total,
            // Taken from the SFU's own view at the end of the window, so the
            // receiver-side classification is checked against something real
            // rather than against a hard-coded assumption.
            "expected_high": sfu_after.get("high_streams").and_then(|v| v.as_u64()).unwrap_or(0),
            "expected_low": sfu_after.get("receiver_streams").and_then(|v| v.as_u64()).unwrap_or(0)
                - sfu_after.get("high_streams").and_then(|v| v.as_u64()).unwrap_or(0),
            "stream_mbps_min": stream_mbps.first().copied().unwrap_or(0.0),
            "stream_mbps_median": stream_mbps.get(stream_mbps.len() / 2).copied().unwrap_or(0.0),
            "stream_mbps_max": stream_mbps.last().copied().unwrap_or(0.0),
        },
        "delivered_mbps_at_receivers": delivered_bytes as f64 * 8.0 / window_s.max(1e-3) / 1e6,
        "publishers": pub_out.iter().map(|p| json!({
            "label": p.peer.label,
            "connected": p.peer.connected,
            "q": p.sent_q,
            "h": p.sent_h,
            "audio": p.sent_audio,
            "kf_q": p.kf_q_sent,
            "kf_h": p.kf_h_sent,
            "keyframe_requests": p.peer.keyframe_requests,
            "packets_out": p.peer.packets_out,
            "timeouts": p.peer.timeouts,
            "send_errors": p.peer.send_errors,
            "err_q": p.err_q,
            "err_h": p.err_h,
            "err_audio": p.err_audio,
            "err_last": p.err_last,
        })).collect::<Vec<_>>(),
        "loadgen": {
            "threads": cfg.pubs + cfg.subs,
            "rss_kb": s5_simulcast::sfu::proc_kb("VmRSS:"),
            "rss_hwm_kb": s5_simulcast::sfu::proc_kb("VmHWM:"),
            "cpu_ticks": s5_simulcast::sfu::cpu_ticks(),
        },
        "sfu_before": sfu_before,
        "sfu_after": sfu_after,
        "per_subscriber": per_sub,
    });

    let text = serde_json::to_string_pretty(&report)?;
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

fn wait_connected(mut peers: Vec<&mut Peer>, buf: &mut [u8], timeout: Duration, what: &str) {
    let end = Instant::now() + timeout;
    loop {
        let mut pending = 0;
        for p in peers.iter_mut() {
            if !p.connected {
                pending += 1;
                p.pump(buf, Duration::from_micros(200));
            }
        }
        if pending == 0 {
            return;
        }
        if Instant::now() > end {
            println!("  {pending} {what} not connected at deadline");
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn run_publisher(mut p: Publisher, layer: LayerCfg, stop: Arc<AtomicBool>) -> Publisher {
    let mut buf = vec![0u8; 2048];
    let period = Duration::from_secs_f64(1.0 / layer.fps as f64);
    let mut next_tick = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        p.tick(Instant::now(), &layer);
        next_tick += period;
        let wait = next_tick.saturating_duration_since(Instant::now());
        p.peer.pump(&mut buf, wait.min(period));
        if Instant::now() > next_tick + period {
            next_tick = Instant::now();
        }
    }
    p
}

fn run_subscriber(mut s: Subscriber, mut c: Counter, stop: Arc<AtomicBool>) -> (Subscriber, Counter) {
    let mut buf = vec![0u8; 2048];
    while !stop.load(Ordering::Relaxed) {
        // Keep the socket polled tightly enough that TWCC feedback is timely
        // (the SFU's estimator depends on it) so the scheduler has work.
        s.peer
            .pump_obs(&mut buf, Duration::from_millis(3), |mid, bytes, contiguous| {
                c.on(mid, bytes, contiguous)
            });
    }
    (s, c)
}

