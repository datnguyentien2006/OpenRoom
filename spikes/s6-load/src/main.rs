//! Single-thread SFU load test: N synthetic participants, each publishing one
//! video and one audio track and subscribing to every other participant.
//!
//! Runs in one process with the media plane, so the SFU thread's CPU is read
//! from `/proc/self/task/<tid>/stat` by name (`media`) and everything else in
//! the process is the load generator. That is the separation the report needs:
//! "SFU CPU" is the forwarding thread, not the machines that feed it.
//!
//! What it does not do: simulcast. A publisher here sends one layer, so every
//! subscriber receives the full frame - the worst case, with the layer policy
//! unable to abate anything. Layer selection and the egress budget are covered
//! by the product's drill gate and by S5; this harness answers "how many
//! participants can one forwarding thread carry".

mod leg;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use leg::{Leg, h264_frame, opus_frame};
use serde_json::{Value, json};
use str0m::media::MediaKind;
use openroom_media::sfu::{Config, MediaHandle, Role, spawn};

#[derive(Clone)]
struct Cfg {
    peers: usize,
    seconds: u64,
    fps: u64,
    low_bps: u64,
    high_bps: u64,
    audio_bytes: usize,
    port: u16,
    /// Pin the SFU's media thread to this logical CPU. None = the scheduler
    /// decides (the S6 run before this option existed).
    sfu_cpu: Option<usize>,
    /// Pin the generator (main thread and every peer thread) to this CPU set,
    /// e.g. "1-15". The two sets must be disjoint.
    gen_cpus: Option<String>,
    /// How often the soak sampler writes a row. 10 s for a minute-long run,
    /// 60 s for the four-hour one.
    sample_secs: u64,
    /// Append every sampler row here as it is taken, so a four-hour soak
    /// survives an interrupted process with its series intact.
    soak_jsonl: Option<String>,
    /// Rooms to distribute the peers over. Labels are `r{room}p{n}` and a
    /// subscriber wants only the peers of its own room; all rooms share one
    /// `Sfu`, which is the product's shape (rooms are an app concept, the
    /// media plane is label-based).
    rooms: usize,
    /// Churn: every N seconds one seat leaves and rejoins under a new label
    /// while its room's other seats renegotiate their subscriber leg, and
    /// every third tick a seat reconnects only its publisher transport.
    /// 0 = steady state.
    churn_secs: u64,
    /// Publish into a running product instead of an in-process SFU:
    /// `--api-base http://host:port --room-id <id>`. The harness joins each
    /// publisher over `POST /api/rooms/{id}/join`, so the SFU sees real
    /// participants and a browser in the same room subscribes to them.
    api_base: Option<String>,
    room_id: Option<String>,
    /// Real encoded media to replay instead of synthetic payloads. The
    /// synthetic frames stress the SFU's forwarding path, but no browser can
    /// decode one, so a browser-side measurement needs the real thing:
    /// `--video-q`, `--video-h` and `--audio` take a clip index JSON written by
    /// `web/e2e/fixtures/make-video.mjs`.
    video_q: Option<Arc<Clip>>,
    video_h: Option<Arc<Clip>>,
    audio_clip: Option<Arc<Clip>>,
}

/// One encoded stream, cut into access units (video) or packets (audio) by the
/// fixture generator's index. The index exists so this side never parses NALs.
#[derive(Clone)]
struct Clip {
    frames: Vec<Encoded>,
    fps: u64,
}

#[derive(Clone)]
struct Encoded {
    bytes: Vec<u8>,
    key: bool,
}

impl Clip {
    fn load(index_path: &str) -> Result<Clip, Box<dyn std::error::Error>> {
        let raw = std::fs::read_to_string(index_path)?;
        let idx: Value = serde_json::from_str(&raw)?;
        let name = idx["stream"]
            .as_str()
            .ok_or("clip index has no \"stream\"")?;
        let dir = std::path::Path::new(index_path)
            .parent()
            .unwrap_or(std::path::Path::new("."));
        let stream = std::fs::read(dir.join(name))?;
        let frames = idx["frames"]
            .as_array()
            .ok_or("clip index has no \"frames\"")?;
        let mut out = Vec::with_capacity(frames.len());
        for f in frames {
            let off = f["offset"].as_u64().ok_or("frame has no offset")? as usize;
            let size = f["size"].as_u64().ok_or("frame has no size")? as usize;
            let bytes = stream
                .get(off..off + size)
                .ok_or("frame lies outside the stream")?
                .to_vec();
            out.push(Encoded {
                bytes,
                key: f["key"].as_bool().unwrap_or(false),
            });
        }
        if out.is_empty() {
            return Err(format!("{index_path}: no frames").into());
        }
        Ok(Clip {
            frames: out,
            fps: idx["fps"].as_u64().unwrap_or(0),
        })
    }

    /// The next key access unit at or after `from`, wrapping — how a PLI is
    /// answered without an encoder: skip ahead to where the clip restarts.
    fn next_key(&self, from: usize) -> usize {
        let n = self.frames.len();
        (0..n)
            .map(|i| (from + i) % n)
            .find(|i| self.frames[*i].key)
            .unwrap_or(0)
    }
}

struct Peer {
    label: String,
    pub_leg: Leg,
    sub_leg: Leg,
}

/// What the churn controller asks one seat to do. Every variant carries the
/// room's current roster, because a renegotiated subscriber leg has to name
/// the labels it wants at offer time.
enum Cmd {
    /// The seat left and rejoined: new label, both legs, new room roster.
    Relabel {
        new_label: String,
        roster: Vec<String>,
    },
    /// Somebody else joined: replace the subscriber leg only.
    Resub { roster: Vec<String> },
    /// Publisher transport reconnect: replace the publisher leg only.
    Repub { roster: Vec<String> },
}

struct PeerOut {
    label: String,
    churns: u64,
    reconnects: u64,
    connected: bool,
    frames: u64,
    video_frames: u64,
    audio_frames: u64,
    datagrams: u64,
    bytes: u64,
    gaps: u64,
    video_writes_ok: u64,
    video_writes_fail: u64,
    first_frame_ms: Option<f64>,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // `--version`/`-V` is the one argument that is not a run: `scripts/soak.ps1`
    // asks the binary which commit it was built from (`OPENROOM_GIT_SHA`, stamped by
    // build.rs) and compares it against HEAD, so a stale binary on disk cannot
    // be measured as if it were current. Answered first, because the argument
    // loop below reads key/value pairs and would ignore a bare flag.
    let args: Vec<String> = std::env::args().skip(1).collect();
    if matches!(args.first().map(String::as_str), Some("--version" | "-V")) {
        println!(
            "s6-load {} (git {})",
            env!("CARGO_PKG_VERSION"),
            env!("OPENROOM_GIT_SHA")
        );
        return Ok(());
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()),
        )
        .init();
    str0m::crypto::from_feature_flags().install_process_default();

    let mut cfg = Cfg {
        peers: 20,
        seconds: 30,
        fps: 30,
        // The product's nominal layer rates (openroom_media::sfu::Config defaults):
        // `q` is what a thumbnail costs, `h` what a promoted tile costs.
        low_bps: 250_000,
        high_bps: 700_000,
        audio_bytes: 80,
        port: 7700,
        sfu_cpu: None,
        gen_cpus: None,
        sample_secs: 10,
        soak_jsonl: None,
        rooms: 1,
        churn_secs: 0,
        api_base: None,
        room_id: None,
        video_q: None,
        video_h: None,
        audio_clip: None,
    };
    let mut out_file: Option<String> = None;
    let mut i = 0;
    while i + 1 < args.len() {
        let key = args[i].clone();
        let val = args[i + 1].clone();
        match key.as_str() {
            "--peers" => cfg.peers = val.parse()?,
            "--seconds" => cfg.seconds = val.parse()?,
            "--fps" => cfg.fps = val.parse()?,
            "--low-bps" => cfg.low_bps = val.parse()?,
            "--high-bps" => cfg.high_bps = val.parse()?,
            "--audio-bytes" => cfg.audio_bytes = val.parse()?,
            "--port" => cfg.port = val.parse()?,
            "--sfu-cpu" => cfg.sfu_cpu = Some(val.parse()?),
            "--gen-cpus" => cfg.gen_cpus = Some(val),
            "--sample-secs" => cfg.sample_secs = val.parse()?,
            "--soak-jsonl" => cfg.soak_jsonl = Some(val),
            "--rooms" => cfg.rooms = val.parse()?,
            "--churn-secs" => cfg.churn_secs = val.parse()?,
            "--api-base" => cfg.api_base = Some(val),
            "--room-id" => cfg.room_id = Some(val),
            "--video-q" => cfg.video_q = Some(Arc::new(Clip::load(&val)?)),
            "--video-h" => cfg.video_h = Some(Arc::new(Clip::load(&val)?)),
            "--audio" => cfg.audio_clip = Some(Arc::new(Clip::load(&val)?)),
            "--out" => out_file = Some(val),
            other => return Err(format!("unknown argument: {other}").into()),
        }
        i += 2;
    }
    if cfg.video_q.is_some() != cfg.video_h.is_some() {
        return Err("--video-q and --video-h go together: a simulcast offer has both layers".into());
    }

    // The two masks must be disjoint, or "separated" is a word, not a
    // measurement. Checked before either is installed.
    let gen_cpus = match &cfg.gen_cpus {
        Some(spec) => Some(parse_cpus(spec)?),
        None => None,
    };
    if let (Some(sfu_cpu), Some(cpus)) = (cfg.sfu_cpu, &gen_cpus)
        && cpus.contains(&sfu_cpu)
    {
        return Err(format!(
            "--sfu-cpu {sfu_cpu} is inside --gen-cpus {:?}",
            cfg.gen_cpus
        )
        .into());
    }
    // Install the generator mask first: every thread spawned afterwards
    // inherits it, including the SFU's media thread, which is moved off it
    // explicitly below.
    if let Some(cpus) = &gen_cpus {
        pin_current(cpus)?;
    }

    // Publish into a running product: the whole in-process path below is
    // bypassed, because the SFU we would measure is the product's, not ours.
    if cfg.api_base.is_some() {
        return run_api_publishers(&cfg);
    }

    let advertise: std::net::SocketAddr = format!("127.0.0.1:{}", cfg.port).parse()?;
    let sfu = std::sync::Arc::new(spawn(advertise, cfg.port, Config::default())?);
    if let Some(cpu) = cfg.sfu_cpu {
        pin_media_thread(cpu)?;
    }
    let rt = tokio::runtime::Builder::new_current_thread().build()?;

    let rooms = cfg.rooms.max(1);
    let per_room = cfg.peers;
    if per_room < 2 {
        return Err("a load test needs at least two participants per room".into());
    }
    let labels: Vec<String> = (0..rooms)
        .flat_map(|r| (0..per_room).map(move |n| format!("r{r}p{n:03}")))
        .collect();
    let t0 = Instant::now();

    // Every publisher first: a subscriber's routes are built from the
    // publishers' labels, and the SFU resolves them when the sub offer lands.
    let mut pubs: Vec<Leg> = Vec::with_capacity(labels.len());
    for label in &labels {
        let (mut pub_leg, offer, pending) = Leg::publisher()?;
        let answer = rt
            .block_on(sfu.accept(offer, Role::Pub, label.clone(), vec![]))
            .map_err(|e| format!("pub offer {label}: {e}"))?;
        pub_leg.accept(pending, answer)?;
        pubs.push(pub_leg);
    }
    let signalling_s = t0.elapsed().as_secs_f64();

    // Then one subscriber per peer, wanting every other participant of its
    // own room in order. Across rooms the streams are unrelated, so a
    // subscriber that pulled all 39 would measure a topology nobody uses.
    let room_slice = |idx: usize| -> Vec<String> {
        let r = idx / per_room;
        labels[r * per_room..(r + 1) * per_room].to_vec()
    };
    let mut peers: Vec<Peer> = Vec::with_capacity(labels.len());
    for (idx, label) in labels.iter().enumerate() {
        let wanted: Vec<String> = room_slice(idx).into_iter().filter(|l| l != label).collect();
        let (mut sub_leg, offer, pending) = Leg::subscriber(wanted.len())?;
        let answer = rt
            .block_on(sfu.accept(offer, Role::Sub, label.clone(), wanted))
            .map_err(|e| format!("sub offer {label}: {e}"))?;
        sub_leg.accept(pending, answer)?;
        peers.push(Peer {
            label: label.clone(),
            pub_leg: pubs.remove(0),
            sub_leg,
        });
        let _ = idx;
    }

    // Interleave connection progress so all peers handshake concurrently.
    let connect_deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let mut pending = 0;
        for p in peers.iter_mut() {
            for leg in [&mut p.pub_leg, &mut p.sub_leg] {
                if !leg.connected {
                    pending += 1;
                    leg.pump(&mut [0u8; 2048], Duration::from_micros(200));
                }
            }
        }
        if pending == 0 || Instant::now() > connect_deadline {
            break;
        }
    }
    let connected_pub = peers.iter().filter(|p| p.pub_leg.connected).count();
    let connected_sub = peers.iter().filter(|p| p.sub_leg.connected).count();
    let connect_s = t0.elapsed().as_secs_f64() - signalling_s;

    let media0 = thread_cpu_ticks("media").unwrap_or(0.0);
    let cpu0 = process_cpu_s();
    let fds0 = count_dir("/proc/self/fd");
    let threads0 = count_dir("/proc/self/task");

    let stop = Arc::new(AtomicBool::new(false));
    let start = Instant::now();
    let mut handles = Vec::new();
    // One command channel per seat, so the churn controller can ask a single
    // participant to leave, rejoin, or reconnect only its publisher without
    // touching the others.
    let mut txs: Vec<std::sync::mpsc::Sender<Cmd>> = Vec::with_capacity(peers.len());
    let mut rxs: Vec<std::sync::mpsc::Receiver<Cmd>> = Vec::with_capacity(peers.len());
    for _ in 0..peers.len() {
        let (tx, rx) = std::sync::mpsc::channel::<Cmd>();
        txs.push(tx);
        rxs.push(rx);
    }
    let churn_on = cfg.churn_secs > 0;
    for (peer, rx) in peers.into_iter().zip(rxs.into_iter()) {
        let stop = stop.clone();
        let cfg = cfg.clone();
        let handle = sfu.clone();
        let rx = if churn_on { Some(rx) } else { None };
        handles.push(std::thread::spawn(move || {
            run_peer(peer, cfg, start, stop, (*handle).clone(), rx)
        }));
    }

    // The churn controller owns the roster: it is the only thing that changes
    // labels, so every seat's view of the room comes from here.
    if churn_on {
        let stop = stop.clone();
        let mut rosters: Vec<Vec<String>> = (0..rooms)
            .map(|r| labels[r * per_room..(r + 1) * per_room].to_vec())
            .collect();
        let txs = txs.clone();
        let churn_secs = cfg.churn_secs;
        std::thread::spawn(move || {
            let mut tick: u64 = 0;
            loop {
                std::thread::sleep(Duration::from_secs(churn_secs));
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                tick += 1;
                let r = (tick as usize - 1) % rooms;
                let base = r * per_room;
                if tick % 3 == 0 {
                    // Publisher transport reconnect: same seat, same label,
                    // new socket. The subscriber leg and its routes stay up.
                    let seat = base + (tick as usize / 3) % per_room;
                    let _ = txs[seat].send(Cmd::Repub {
                        roster: rosters[r].clone(),
                    });
                } else {
                    let seat_in_room = (tick as usize) % per_room;
                    let seat = base + seat_in_room;
                    let old = rosters[r][seat_in_room].clone();
                    let new_label = format!("r{r}p{seat_in_room:03}c{tick}");
                    rosters[r][seat_in_room] = new_label.clone();
                    let roster = rosters[r].clone();
                    let _ = txs[seat].send(Cmd::Relabel {
                        new_label,
                        roster: roster.clone(),
                    });
                    // Every other seat in the room has to renegotiate its
                    // subscriber leg to see the newcomer: `wanted` is fixed at
                    // offer time, so a join is a room-wide renegotiation. The
                    // old label is dropped here so the roster the others are
                    // given never names a seat that no longer exists.
                    let _ = old;
                    for (i, tx) in txs.iter().enumerate().skip(base).take(per_room) {
                        if i != seat {
                            let _ = tx.send(Cmd::Resub {
                                roster: roster.clone(),
                            });
                        }
                    }
                }
            }
        });
    }

    // Soak sampling: one row every 10 s, so a leak or a drift shows as a trend
    // rather than as a single end-of-run number. The SFU's own counters are in
    // the row too, because a soak that only watches RSS cannot tell a stable
    // run from a run whose media stopped at minute two.
    let sampler = {
        let stop = stop.clone();
        let sfu = sfu.clone();
        let soak_jsonl = cfg.soak_jsonl.clone();
        std::thread::spawn(move || {
            let mut rows: Vec<Value> = Vec::new();
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_secs(cfg.sample_secs));
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let s = sfu.stats();
                let row = json!({
                    "t_s": row_time(),
                    "rss_kb": rss_kb(),
                    "cpu_s": process_cpu_s(),
                    "media_cpu_s": thread_cpu_sum(),
                    "sfu_datagrams_out": s.datagrams_out,
                    "sfu_frames_in": s.frames_in,
                    "sfu_bytes_out": s.bytes_out,
                    "sfu_loop_iters": s.loop_iters,
                    "sfu_clients": s.clients,
                    "sfu_sessions_created": s.sessions_created,
                    "sfu_sessions_closed": s.sessions_closed,
                    "sfu_stale_routes": s.stale_routes,
                });
                // The running series hits disk as it is taken, so a four-hour
                // soak is not held hostage to the process reaching the end.
                if let Some(path) = &soak_jsonl
                    && let Ok(mut f) = std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(path)
                    && let Ok(line) = serde_json::to_string(&row)
                {
                    use std::io::Write;
                    let _ = writeln!(f, "{line}");
                }
                rows.push(row);
            }
            rows
        })
    };

    std::thread::sleep(Duration::from_secs(cfg.seconds));
    stop.store(true, Ordering::Relaxed);

    let mut outs = Vec::new();
    for h in handles {
        outs.push(h.join().expect("peer thread panicked"));
    }
    let soak = sampler.join().unwrap_or_default();
    let elapsed = start.elapsed().as_secs_f64();

    // Teardown probe. Every seat is dropped through the media thread rather
    // than left to an ICE timeout, then the reap pass gets a moment: whatever
    // is still there afterwards is a session or a route that outlived its
    // participant, which is the leak a churn test is looking for.
    let fds_stop = count_dir("/proc/self/fd");
    let live = sfu.stats();
    for l in live
        .per_pub
        .iter()
        .map(|p| p.label.clone())
        .chain(live.per_sub.iter().map(|s| s.label.clone()))
    {
        sfu.drop_label(&l);
    }
    std::thread::sleep(Duration::from_millis(1_500));
    let after = sfu.stats();
    let fds1 = count_dir("/proc/self/fd");
    let threads1 = count_dir("/proc/self/task");

    let cpu_run_s = process_cpu_s() - cpu0;
    let media_run_s = thread_cpu_ticks("media").unwrap_or(0.0) - media0;
    // The run's own counters, taken before the teardown probe: `after` has an
    // empty roster and a longer uptime, so quoting it for delivery or per-peer
    // numbers would understate both.
    let stats = live;
    let teardown = json!({
        "clients_after": after.clients,
        "publishers_after": after.publishers,
        "subscribers_after": after.subscribers,
        "stale_routes_after": after.stale_routes,
        "sessions_created": after.sessions_created,
        "sessions_closed": after.sessions_closed,
        "clean": after.clients == 0 && after.stale_routes == 0
            && after.sessions_created == after.sessions_closed,
        "fds_start": fds0,
        "fds_at_stop": fds_stop,
        "fds_end": fds1,
        "threads_start": threads0,
        "threads_end": threads1,
    });

    let frames: Vec<u64> = outs.iter().map(|o| o.frames).collect();
    let firsts: Vec<f64> = outs.iter().filter_map(|o| o.first_frame_ms).collect();
    let bytes_total: u64 = outs.iter().map(|o| o.bytes).sum();
    let gaps_total: u64 = outs.iter().map(|o| o.gaps).sum();
    let rx_video: u64 = outs.iter().map(|o| o.video_frames).sum();
    let rx_audio: u64 = outs.iter().map(|o| o.audio_frames).sum();
    let rx_datagrams: u64 = outs.iter().map(|o| o.datagrams).sum();
    let mut sorted = frames.clone();
    sorted.sort_unstable();
    let stats_json = serde_json::to_value(&stats)?;

    // Double entry: what the SFU says it wrote to subscribers, against what the
    // subscribers' own sockets read. A mismatch is a transport or accounting
    // bug, not a policy result, so both sides are reported rather than one.
    let sfu_video: u64 = stats_json["per_sub"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v["sent_frames"].as_u64()).sum())
        .unwrap_or(0);
    let sfu_audio: u64 = stats_json["per_sub"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v["sent_audio"].as_u64()).sum())
        .unwrap_or(0);
    let sfu_datagrams: u64 = stats_json["datagrams_out"].as_u64().unwrap_or(0);
    let expected_video =
        (per_room * per_room.saturating_sub(1)) as u64 * rooms as u64 * cfg.fps * cfg.seconds;

    // Second denominator: what the generator actually wrote, not what 30 fps
    // over the wall-clock window says it should have written. Each iteration
    // writes both rids, so `writes_ok / 2` is access units per publisher.
    // The gap between the two is generator pacing, and the gap between
    // `expected_from_writes` and `sfu_video` is frames the SFU chose not to
    // forward (the layer-switch keyframe gate).
    let writes_ok: u64 = outs.iter().map(|o| o.video_writes_ok).sum();
    let written_frames = writes_ok / 2;
    let expected_from_writes = written_frames * per_room.saturating_sub(1) as u64;
    let lost_to_switching = expected_from_writes.saturating_sub(sfu_video);
    let switches = stats_json["switches_total"].as_u64().unwrap_or(0);
    let switch_gap_ms = if switches > 0 {
        lost_to_switching as f64 / switches as f64 / cfg.fps as f64 * 1000.0
    } else {
        0.0
    };

    let summary = json!({
        "config": {
            "peers": cfg.peers,
            "peers_per_room": per_room,
            "rooms": rooms,
            "total_peers": labels.len(),
            "seconds": cfg.seconds,
            "fps": cfg.fps,
            "low_bps": cfg.low_bps,
            "high_bps": cfg.high_bps,
            "audio_bytes": cfg.audio_bytes,
            "publishers": cfg.peers,
            "receiver_streams_expected": cfg.peers * cfg.peers.saturating_sub(1),
            "simulcast": "q,h",
        },
        "timing": { "signalling_s": signalling_s, "connect_s": connect_s, "run_s": elapsed },
        "pinning": {
            "sfu_cpu": cfg.sfu_cpu,
            "gen_cpus": cfg.gen_cpus,
            "disjoint": cfg.sfu_cpu.is_some() && gen_cpus.is_some(),
        },
        "peers": {
            "total": outs.len(),
            "pub_connected": connected_pub,
            "sub_connected": connected_sub,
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
        "delivered_mbps": bytes_total as f64 * 8.0 / elapsed.max(0.001) / 1e6,
        "delivery": {
            "receiver_frames_video": rx_video,
            "receiver_frames_audio": rx_audio,
            "receiver_datagrams": rx_datagrams,
            "sfu_sent_frames_video": sfu_video,
            "sfu_sent_audio": sfu_audio,
            "sfu_datagrams_out": sfu_datagrams,
            "video_delivered_frac": if sfu_video > 0 { rx_video as f64 / sfu_video as f64 } else { 0.0 },
            "video_forwarded_frac_of_nominal": if expected_video > 0 { sfu_video as f64 / expected_video as f64 } else { 0.0 },
            "video_forwarded_frac_of_written": if expected_from_writes > 0 { sfu_video as f64 / expected_from_writes as f64 } else { 0.0 },
            // Total access units every publisher wrote, summed (not per publisher):
            // the denominator, before the per-route fan-out.
            "publisher_video_frames_written_total": written_frames,
            "video_frames_lost_to_switching": lost_to_switching,
            "switch_gap_ms_avg": switch_gap_ms,
            "datagram_delivered_frac": if sfu_datagrams > 0 { rx_datagrams as f64 / sfu_datagrams as f64 } else { 0.0 },
            "publisher_video_writes_ok": outs.iter().map(|o| o.video_writes_ok).sum::<u64>(),
            "publisher_video_writes_fail": outs.iter().map(|o| o.video_writes_fail).sum::<u64>(),
        },
        "cpu": {
            "process_s": cpu_run_s,
            "media_thread_s": media_run_s,
            // Everything that is not the SFU thread: the peer generator
            // threads, the sampler and the main thread. With disjoint pinning
            // this is the generator's own CPU, not contention with the SFU.
            "generator_s": (cpu_run_s - media_run_s).max(0.0),
            "process_cores": cpu_run_s / elapsed.max(0.001),
            "media_thread_cores": media_run_s / elapsed.max(0.001),
            "generator_cores": (cpu_run_s - media_run_s).max(0.0) / elapsed.max(0.001),
            "media_thread_share": if cpu_run_s > 0.0 { media_run_s / cpu_run_s } else { 0.0 },
        },
        "memory": { "rss_kb": rss_kb(), "soak": soak },
        "teardown": teardown,
        "churn": {
            "enabled": churn_on,
            "interval_s": cfg.churn_secs,
            "relabels": outs.iter().map(|o| o.churns).sum::<u64>(),
            "publisher_reconnects": outs.iter().map(|o| o.reconnects).sum::<u64>(),
        },
        "sfu": stats,
        "per_peer": outs.iter().map(|o| json!({
            "label": o.label,
            "connected": o.connected,
            "frames": o.frames,
            "video_frames": o.video_frames,
            "audio_frames": o.audio_frames,
            "datagrams": o.datagrams,
            "bytes": o.bytes,
            "gaps": o.gaps,
            "video_writes_fail": o.video_writes_fail,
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

fn count_dir(path: &str) -> usize {
    std::fs::read_dir(path).map(|d| d.count()).unwrap_or(0)
}

/// One JSON request. The harness is a local instrument: plain HTTP to the
/// product on the same machine or across the WSL boundary, bearer token in,
/// JSON out.
fn http_json(
    url: &str,
    method: &str,
    token: Option<&str>,
    body: Option<&serde_json::Value>,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let mut req = if method == "POST" {
        ureq::post(url)
    } else {
        ureq::get(url)
    };
    if let Some(t) = token {
        req = req.set("Authorization", &format!("Bearer {t}"));
    }
    let resp = match body {
        Some(b) => req.send_json(b.clone()),
        None => req.call(),
    };
    match resp {
        Ok(r) => Ok(r.into_json::<serde_json::Value>()?),
        Err(ureq::Error::Status(code, r)) => {
            let text = r.into_string().unwrap_or_default();
            Err(format!("HTTP {code} from {url}: {text}").into())
        }
        Err(e) => Err(format!("{url}: {e}").into()),
    }
}

/// Open the room socket, which is what seats a joined credential.
///
/// `POST /join` mints a ticket; the participant exists only after the socket
/// upgrade redeems it (`attach`). An offer from a credential with no seat is
/// refused with "not a member of this room", so every publisher here holds a
/// socket for the whole run — the socket is its membership, not just a
/// presence signal. Nothing on the socket is needed for publishing; the SDP
/// answer carries the SFU's candidates, so the reader only drains frames to
/// keep the connection healthy.
fn seat(
    base: &str,
    room: &str,
    token: &str,
    stop: Arc<AtomicBool>,
) -> Result<std::thread::JoinHandle<()>, Box<dyn std::error::Error>> {
    let ws_base = if let Some(rest) = base.strip_prefix("http://") {
        format!("ws://{rest}")
    } else if let Some(rest) = base.strip_prefix("https://") {
        format!("wss://{rest}")
    } else {
        format!("ws://{base}")
    };
    let url = format!("{ws_base}/api/rooms/{room}/ws");
    let mut req = tungstenite::client::IntoClientRequest::into_client_request(url.as_str())?;
    req.headers_mut().insert(
        "Sec-WebSocket-Protocol",
        tungstenite::http::HeaderValue::from_str(&format!("or.v1, or.auth.{token}"))?,
    );
    let (mut socket, _) = tungstenite::connect(req)?;
    if let tungstenite::stream::MaybeTlsStream::Plain(tcp) = socket.get_ref() {
        tcp.set_read_timeout(Some(Duration::from_millis(250)))?;
    }
    Ok(std::thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            match socket.read() {
                Ok(_) => {
                    // `read` queues a pong for a ping; `flush` sends it.
                    let _ = socket.flush();
                }
                Err(tungstenite::Error::Io(e))
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(_) => break,
            }
        }
    }))
}

/// Publish into a running product, one joined participant per publisher.
///
/// This is the mode a browser measurement needs: the SFU must see real
/// members of the room, because the server derives a subscriber's `wanted`
/// list from the roster, and a browser can only subscribe to labels the roster
/// names. Nothing here subscribes or decodes.
fn run_api_publishers(cfg: &Cfg) -> Result<(), Box<dyn std::error::Error>> {
    let base = cfg
        .api_base
        .as_deref()
        .ok_or("--api-base is required")?
        .trim_end_matches('/')
        .to_string();
    let room = cfg
        .room_id
        .as_deref()
        .ok_or("--room-id is required with --api-base")?;
    let n = cfg.peers;
    for clip in [cfg.video_q.as_ref(), cfg.video_h.as_ref()]
        .into_iter()
        .flatten()
    {
        if clip.fps != 0 && clip.fps != cfg.fps {
            return Err(format!("clip is {} fps, --fps is {}", clip.fps, cfg.fps).into());
        }
    }
    let stop = Arc::new(AtomicBool::new(false));
    let start = Instant::now();
    let mut handles = Vec::with_capacity(n);
    let mut labels = Vec::with_capacity(n);
    for i in 0..n {
        let name = format!("synth-{i:02}");
        let joined = http_json(
            &format!("{base}/api/rooms/{room}/join"),
            "POST",
            None,
            Some(&json!({ "display_name": name, "passcode": "" })),
        )?;
        let token = joined["token"]
            .as_str()
            .ok_or("join returned no token")?
            .to_string();
        let label = joined["participant_id"]
            .as_str()
            .ok_or("join returned no participant_id")?
            .to_string();
        // The ticket becomes a seat here, and stays one for the whole run.
        seat(&base, room, &token, stop.clone())?;
        let (mut leg, offer, pending) = Leg::publisher()?;
        let body = json!({ "kind": "pub", "sdp": serde_json::to_value(&offer)? });
        let answer = http_json(
            &format!("{base}/api/rooms/{room}/offer"),
            "POST",
            Some(&token),
            Some(&body),
        )?;
        let answer: str0m::change::SdpAnswer = serde_json::from_value(answer)?;
        leg.accept(pending, answer)?;
        labels.push(label.clone());
        let stop = stop.clone();
        let cfg = cfg.clone();
        handles.push(std::thread::spawn(move || {
            run_publisher(leg, cfg, start, stop, label)
        }));
    }
    // Let ICE settle before the clock starts, so the browser is not asked to
    // measure a first minute of handshakes.
    std::thread::sleep(Duration::from_secs(2));
    eprintln!(
        "{n} publishers joined room {room}; running {} s",
        cfg.seconds
    );
    std::thread::sleep(Duration::from_secs(cfg.seconds));
    stop.store(true, Ordering::Relaxed);
    let mut writes_ok = 0u64;
    let mut writes_fail = 0u64;
    let mut connected = 0usize;
    for h in handles {
        let (ok, fail, up) = h.join().expect("publisher thread panicked");
        writes_ok += ok;
        writes_fail += fail;
        connected += up as usize;
    }
    std::thread::sleep(Duration::from_millis(500));
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "mode": "api-publishers",
            "api_base": base,
            "room": room,
            "publishers": n,
            "labels": labels,
            "connected": connected,
            "run_s": start.elapsed().as_secs_f64(),
            "video_writes_ok": writes_ok,
            "video_writes_fail": writes_fail,
            "rss_kb": rss_kb(),
            "cpu_s": process_cpu_s(),
        }))?
    );
    Ok(())
}

/// One publisher against an external SFU: same frame pattern as the in-process
/// peers, no subscriber leg.
fn run_publisher(
    mut leg: Leg,
    cfg: Cfg,
    start: Instant,
    stop: Arc<AtomicBool>,
    label: String,
) -> (u64, u64, bool) {
    let mut buf = vec![0u8; 2048];
    let period = Duration::from_secs_f64(1.0 / cfg.fps as f64);
    let audio_period = Duration::from_millis(20);
    let q = str0m::media::Rid::from("q");
    let h = str0m::media::Rid::from("h");
    let q_bytes = (cfg.low_bps as f64 / 8.0 / cfg.fps as f64) as usize;
    let h_bytes = (cfg.high_bps as f64 / 8.0 / cfg.fps as f64) as usize;
    let salt = label.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ b as u64).wrapping_mul(0x100_0000_01b3)
    });
    let clips = match (&cfg.video_q, &cfg.video_h) {
        (Some(q), Some(h)) => Some((q.clone(), h.clone())),
        (None, None) => None,
        _ => return (0, 0, false),
    };
    let mut next_video = Instant::now();
    let mut next_audio = Instant::now();
    let mut last_idr = start - Duration::from_secs(10);
    let mut vseq = 0u64;
    let mut vi = 0usize;
    let mut aseq = 0u64;
    let mut ok = 0u64;
    let mut fail = 0u64;
    while !stop.load(Ordering::Relaxed) {
        let now = Instant::now();
        if now >= next_video {
            let elapsed = start.elapsed();
            match &clips {
                Some((cq, ch)) => {
                    // A PLI cannot be honoured by a replay, so it is answered
                    // with the next access unit that happens to be a key frame
                    // — the same promise a real encoder makes, later.
                    if leg.keyframe_requested {
                        vi = cq.next_key(vi);
                        leg.keyframe_requested = false;
                    }
                    let frames = [
                        (&cq.frames[vi % cq.frames.len()], Some(q)),
                        (&ch.frames[vi % ch.frames.len()], Some(h)),
                    ];
                    for (frame, rid) in frames {
                        if leg.write_frame(MediaKind::Video, elapsed, frame.bytes.clone(), rid) {
                            ok += 1;
                        } else {
                            fail += 1;
                        }
                    }
                    vi += 1;
                }
                None => {
                    let kf = leg.keyframe_requested
                        || now.duration_since(last_idr) >= Duration::from_secs(2);
                    if kf {
                        last_idr = now;
                    }
                    leg.keyframe_requested = false;
                    for (bytes, rid) in [(q_bytes, Some(q)), (h_bytes, Some(h))] {
                        if leg.write_frame(
                            MediaKind::Video,
                            elapsed,
                            h264_frame(vseq, bytes, kf, salt),
                            rid,
                        ) {
                            ok += 1;
                        } else {
                            fail += 1;
                        }
                    }
                }
            }
            vseq += 1;
            next_video += period;
            if next_video < now {
                next_video = now + period;
            }
        }
        if now >= next_audio {
            let payload = match &cfg.audio_clip {
                Some(c) => c.frames[aseq as usize % c.frames.len()].bytes.clone(),
                None => opus_frame(aseq, cfg.audio_bytes, salt),
            };
            leg.write_frame(MediaKind::Audio, start.elapsed(), payload, None);
            aseq += 1;
            next_audio += audio_period;
            if next_audio < now {
                next_audio = now + audio_period;
            }
        }
        leg.pump(&mut buf, Duration::from_millis(1));
    }
    (ok, fail, leg.connected)
}

fn row_time() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn run_peer(
    mut p: Peer,
    cfg: Cfg,
    start: Instant,
    stop: Arc<AtomicBool>,
    handle: MediaHandle,
    rx: Option<std::sync::mpsc::Receiver<Cmd>>,
) -> PeerOut {
    let mut buf = vec![0u8; 2048];
    let period = Duration::from_secs_f64(1.0 / cfg.fps as f64);
    // Opus frames are 20 ms, so audio runs at 50 pps independently of video.
    let audio_period = Duration::from_millis(20);
    let q_bytes = (cfg.low_bps as f64 / 8.0 / cfg.fps as f64) as usize;
    let h_bytes = (cfg.high_bps as f64 / 8.0 / cfg.fps as f64) as usize;
    let q = str0m::media::Rid::from("q");
    let h = str0m::media::Rid::from("h");
    let mut next_video = Instant::now();
    let mut next_audio = Instant::now();
    let mut last_idr = start - Duration::from_secs(10);
    let mut vseq = 0u64;
    let mut aseq = 0u64;
    let mut writes_ok = 0u64;
    let mut writes_fail = 0u64;
    // Per-publisher payload salt: identical bytes across publishers would make
    // one bad frame fail everywhere at the same instant, which reads as a
    // synchronised product failure when it is really one shared test vector.
    let salt = p.label.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ b as u64).wrapping_mul(0x100_0000_01b3)
    });
    let mut label = p.label.clone();
    let mut churns = 0u64;
    let mut reconnects = 0u64;
    // Only churn seats pay for a runtime; the steady path never builds one.
    let mut thread_rt: Option<tokio::runtime::Runtime> = None;

    while !stop.load(Ordering::Relaxed) {
        if let Some(rx) = &rx {
            while let Ok(cmd) = rx.try_recv() {
                let rt = thread_rt.get_or_insert_with(|| {
                    tokio::runtime::Builder::new_current_thread()
                        .build()
                        .expect("churn thread runtime")
                });
                match renegotiate(&handle, rt, &mut p, cmd, &mut label) {
                    Ok(Touch::Both) => churns += 1,
                    Ok(Touch::Pub) => reconnects += 1,
                    Ok(Touch::Sub) => {}
                    Err(e) => eprintln!("{label}: renegotiation failed: {e}"),
                }
            }
        }
        let now = Instant::now();
        if now >= next_video {
            let elapsed = start.elapsed();
            let kf = p.pub_leg.keyframe_requested
                || now.duration_since(last_idr) >= Duration::from_secs(2);
            if kf {
                last_idr = now;
            }
            p.pub_leg.keyframe_requested = false;
            for (bytes, rid) in [(q_bytes, Some(q)), (h_bytes, Some(h))] {
                if p.pub_leg.write_frame(
                    MediaKind::Video,
                    elapsed,
                    h264_frame(vseq, bytes, kf, salt),
                    rid,
                ) {
                    writes_ok += 1;
                } else {
                    writes_fail += 1;
                }
            }
            vseq += 1;
            next_video += period;
            if next_video < now {
                next_video = now + period;
            }
        }
        if now >= next_audio {
            p.pub_leg.write_frame(
                MediaKind::Audio,
                start.elapsed(),
                opus_frame(aseq, cfg.audio_bytes, salt),
                None,
            );
            aseq += 1;
            next_audio += audio_period;
            if next_audio < now {
                next_audio = now + audio_period;
            }
        }
        // Never sleep longer than the next frame is due.
        let wait = next_video
            .min(next_audio)
            .saturating_duration_since(Instant::now())
            .min(period);
        p.pub_leg.pump(&mut buf, wait / 2);
        p.sub_leg.pump(&mut buf, wait / 2);
    }

    PeerOut {
        label,
        churns,
        reconnects,
        connected: p.sub_leg.connected,
        frames: p.sub_leg.frames,
        video_frames: p.sub_leg.video_frames,
        audio_frames: p.sub_leg.audio_frames,
        datagrams: p.sub_leg.datagrams,
        bytes: p.sub_leg.bytes,
        gaps: p.sub_leg.gaps,
        video_writes_ok: writes_ok,
        video_writes_fail: writes_fail,
        first_frame_ms: p
            .sub_leg
            .first_frame_at
            .map(|t| (t.duration_since(start).as_secs_f64() * 1000.0 * 1000.0).round() / 1000.0),
    }
}

/// Which legs a renegotiation replaced.
enum Touch {
    Both,
    Pub,
    Sub,
}

/// Re-negotiate one seat while the rest of the room keeps running. The new
/// session is offered first and swapped in only if the SFU accepts it, so a
/// refused renegotiation costs one lost stream, not the seat.
fn renegotiate(
    handle: &MediaHandle,
    rt: &tokio::runtime::Runtime,
    p: &mut Peer,
    cmd: Cmd,
    label: &mut String,
) -> Result<Touch, String> {
    let (new_label, roster, touch) = match cmd {
        Cmd::Relabel { new_label, roster } => (new_label, roster, Touch::Both),
        Cmd::Resub { roster } => (label.clone(), roster, Touch::Sub),
        Cmd::Repub { roster } => (label.clone(), roster, Touch::Pub),
    };
    let wanted: Vec<String> = roster
        .iter()
        .filter(|l| **l != new_label)
        .cloned()
        .collect();
    let same_label_pub = matches!(touch, Touch::Both | Touch::Pub) && new_label == *label;
    // A publisher reconnect keeps its label, and the SFU resolves routes by
    // label, so the old session must be gone before the new one lands.
    if same_label_pub {
        p.pub_leg.rtc.disconnect();
    }
    let mut new_pub = None;
    if matches!(touch, Touch::Both | Touch::Pub) {
        let (mut leg, offer, pending) = Leg::publisher()?;
        let answer = rt.block_on(handle.accept(offer, Role::Pub, new_label.clone(), vec![]))?;
        leg.accept(pending, answer)?;
        new_pub = Some(leg);
    }
    let mut new_sub = None;
    if matches!(touch, Touch::Both | Touch::Sub) {
        let (mut leg, offer, pending) = Leg::subscriber(wanted.len())?;
        let answer = rt.block_on(handle.accept(offer, Role::Sub, new_label.clone(), wanted))?;
        leg.accept(pending, answer)?;
        new_sub = Some(leg);
    }
    if let Some(pub_leg) = new_pub {
        if !same_label_pub {
            p.pub_leg.rtc.disconnect();
        }
        p.pub_leg = pub_leg;
    }
    if let Some(sub_leg) = new_sub {
        p.sub_leg.rtc.disconnect();
        p.sub_leg = sub_leg;
    }
    *label = new_label;
    Ok(touch)
}

/// "0", "1-15", "0,2,4-7" -> the CPU list. Sorted and deduplicated so the
/// disjointness check is exact.
fn parse_cpus(spec: &str) -> Result<Vec<usize>, Box<dyn std::error::Error>> {
    let mut out = Vec::new();
    for part in spec.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        match part.split_once('-') {
            Some((lo, hi)) => {
                let lo: usize = lo.trim().parse()?;
                let hi: usize = hi.trim().parse()?;
                if lo > hi {
                    return Err(format!("bad CPU range {part:?}").into());
                }
                out.extend(lo..=hi);
            }
            None => out.push(part.parse()?),
        }
    }
    out.sort_unstable();
    out.dedup();
    if out.is_empty() {
        return Err("empty CPU set".into());
    }
    Ok(out)
}

#[cfg(target_os = "linux")]
fn set_affinity(who: libc::pid_t, cpus: &[usize]) -> std::io::Result<()> {
    if cpus.iter().any(|c| *c >= libc::CPU_SETSIZE as usize) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("CPU index outside 0..{}", libc::CPU_SETSIZE),
        ));
    }
    // SAFETY: cpu_set_t is a plain bitmask; CPU_ZERO/CPU_SET stay inside
    // its own storage and the size passed matches the type.
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_ZERO(&mut set);
        for c in cpus {
            libc::CPU_SET(*c, &mut set);
        }
        if libc::sched_setaffinity(who, std::mem::size_of::<libc::cpu_set_t>(), &set) != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn set_affinity(_who: i32, _cpus: &[usize]) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "CPU pinning is Linux-only",
    ))
}

/// Pin the calling thread. Called before any peer thread exists, so the
/// whole generator inherits the mask.
fn pin_current(cpus: &[usize]) -> std::io::Result<()> {
    set_affinity(0, cpus)
}

/// Pin the SFU's media thread by TID. The name is set by `openroom_media` when
/// it spawns the thread; poll briefly in case we beat it to `comm`.
fn pin_media_thread(cpu: usize) -> std::io::Result<()> {
    for _ in 0..200 {
        if let Some(tid) = find_tid("media") {
            return set_affinity(tid, &[cpu]);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "the media thread did not appear; pinning failed",
    ))
}

fn find_tid(name: &str) -> Option<i32> {
    for entry in std::fs::read_dir("/proc/self/task").ok()?.flatten() {
        let Ok(tid) = entry.file_name().to_string_lossy().parse::<i32>() else {
            continue;
        };
        let Ok(comm) = std::fs::read_to_string(entry.path().join("comm")) else {
            continue;
        };
        if comm.trim() == name {
            return Some(tid);
        }
    }
    None
}

fn rss_kb() -> u64 {
    let Ok(status) = std::fs::read_to_string("/proc/self/status") else {
        return 0;
    };
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            return rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
        }
    }
    0
}

/// utime+stime of this process, in seconds.
fn process_cpu_s() -> f64 {
    let Ok(stat) = std::fs::read_to_string("/proc/self/stat") else {
        return 0.0;
    };
    let Some((_, rest)) = stat.rsplit_once(") ") else {
        return 0.0;
    };
    let fields: Vec<&str> = rest.split_whitespace().collect();
    let utime: u64 = fields.get(11).and_then(|v| v.parse().ok()).unwrap_or(0);
    let stime: u64 = fields.get(12).and_then(|v| v.parse().ok()).unwrap_or(0);
    (utime + stime) as f64 / 100.0 // USER_HZ on Linux/x86_64
}

/// utime+stime of the thread whose `comm` is `name`, in seconds.
fn thread_cpu_ticks(name: &str) -> Option<f64> {
    let dir = std::fs::read_dir("/proc/self/task").ok()?;
    for entry in dir.flatten() {
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let Some((head, rest)) = stat.rsplit_once(") ") else {
            continue;
        };
        // head is "pid (comm"
        let comm = head.split_once('(').map(|(_, c)| c).unwrap_or("");
        if comm != name {
            continue;
        }
        let fields: Vec<&str> = rest.split_whitespace().collect();
        let utime: u64 = fields.get(11).and_then(|v| v.parse().ok()).unwrap_or(0);
        let stime: u64 = fields.get(12).and_then(|v| v.parse().ok()).unwrap_or(0);
        return Some((utime + stime) as f64 / 100.0);
    }
    None
}

fn thread_cpu_sum() -> f64 {
    thread_cpu_ticks("media").unwrap_or(0.0)
}
