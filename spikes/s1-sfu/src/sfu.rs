use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;
use str0m::change::{SdpAnswer, SdpOffer};
use str0m::media::{KeyframeRequestKind, MediaData, MediaKind, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};

/// One media slot: a kind plus its ordinal within that kind on the client's offer.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Slot {
    pub kind: MediaKind,
    pub ord: u32,
}

impl Slot {
    pub fn name(&self) -> String {
        let k = if self.kind.is_video() { "video" } else { "audio" };
        format!("{k}{}", self.ord)
    }
}

pub struct Client {
    pub id: u64,
    pub label: String,
    pub rtc: Rtc,
    /// Media this client has, in the order `MediaAdded` fired, with the slot it owns.
    pub media: Vec<(Mid, Slot)>,
    pub connected: bool,
    pub frames_in: u64,
    pub bytes_in: u64,
    pub gaps_in: u64,
    pub frames_out: u64,
    pub bytes_out: u64,
    pub first_media_at: Option<Instant>,
    /// When ICE last reported Disconnected. Transient with ICE-lite (the pair is
    /// pruned until the peer's first binding request arrives), so it only
    /// becomes fatal after a grace period.
    disconnected_at: Option<Instant>,
    initial_keyframe_requested: bool,
}

impl Client {
    fn mid_for(&self, slot: Slot) -> Option<Mid> {
        self.media
            .iter()
            .find(|(_, s)| *s == slot)
            .map(|(mid, _)| *mid)
    }
}

#[derive(Serialize, Clone, Default)]
pub struct ClientStats {
    pub id: u64,
    pub label: String,
    pub connected: bool,
    pub slots: Vec<String>,
    pub frames_in: u64,
    pub bytes_in: u64,
    pub gaps_in: u64,
    pub frames_out: u64,
    pub bytes_out: u64,
}

#[derive(Serialize, Clone, Default)]
pub struct Stats {
    pub uptime_s: f64,
    pub clients: usize,
    pub datagrams_in: u64,
    pub datagrams_out: u64,
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub send_drops: u64,
    pub unaccepted_datagrams: u64,
    pub frames_forwarded: u64,
    pub fanout_writes: u64,
    pub rss_kb: u64,
    pub per_client: Vec<ClientStats>,
}

pub struct Sfu {
    socket: Arc<tokio::net::UdpSocket>,
    advertise: SocketAddr,
    clients: Vec<Client>,
    /// Which client currently publishes each slot (first sender wins in this spike).
    owners: HashMap<Slot, u64>,
    next_id: u64,
    started: Instant,
    datagrams_in: u64,
    datagrams_out: u64,
    bytes_in: u64,
    bytes_out: u64,
    send_drops: u64,
    unaccepted: u64,
    frames_forwarded: u64,
    fanout_writes: u64,
}

impl Sfu {
    pub fn new(socket: Arc<tokio::net::UdpSocket>, advertise: SocketAddr) -> Self {
        Self {
            socket,
            advertise,
            clients: Vec::new(),
            owners: HashMap::new(),
            next_id: 0,
            started: Instant::now(),
            datagrams_in: 0,
            datagrams_out: 0,
            bytes_in: 0,
            bytes_out: 0,
            send_drops: 0,
            unaccepted: 0,
            frames_forwarded: 0,
            fanout_writes: 0,
        }
    }

    fn new_rtc() -> Rtc {
        let ice_lite = std::env::var("SFU_ICE_LITE").map(|v| v != "0").unwrap_or(true);
        let prefer = std::env::var("SFU_PREFER").unwrap_or_else(|_| "h264".into());

        let mut cfg = Rtc::builder().set_ice_lite(ice_lite);
        if prefer == "h264" {
            // Payload-type order in the answer is what the browser uses to pick
            // its encoder, so ordering the config is how H.264 wins.
            cfg = cfg.clear_codecs();
            cfg = cfg.enable_h264(true);
            cfg = cfg.enable_opus(true);
            // Kept as a fallback for endpoints without an H.264 encoder.
            cfg = cfg.enable_vp8(true);
        }
        cfg.build()
    }

    pub fn accept_offer(
        &mut self,
        offer: SdpOffer,
        label: String,
    ) -> Result<(u64, SdpAnswer), String> {
        let mut rtc = Self::new_rtc();
        let cand = Candidate::host(self.advertise, "udp")
            .map_err(|e| format!("bad advertise addr {:?}: {e}", self.advertise))?;
        rtc.add_local_candidate(cand);
        let answer = rtc
            .sdp_api()
            .accept_offer(offer)
            .map_err(|e| format!("accept_offer: {e:?}"))?;
        Ok((self.add_client(rtc, label), answer))
    }

    fn add_client(&mut self, rtc: Rtc, label: String) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        self.clients.push(Client {
            id,
            label,
            rtc,
            media: Vec::new(),
            connected: false,
            frames_in: 0,
            bytes_in: 0,
            gaps_in: 0,
            frames_out: 0,
            bytes_out: 0,
            first_media_at: None,
            disconnected_at: None,
            initial_keyframe_requested: false,
        });
        id
    }

    pub fn client_count(&self) -> usize {
        self.clients.len()
    }

    /// Demultiplex one incoming UDP datagram to the Rtc that accepts it.
    pub fn handle_datagram(&mut self, data: &[u8], source: SocketAddr) {
        self.datagrams_in += 1;
        self.bytes_in += data.len() as u64;

        let Ok(contents) = data.try_into() else {
            return;
        };
        let input = Input::Receive(
            Instant::now(),
            Receive {
                proto: Protocol::Udp,
                source,
                destination: self.advertise,
                contents,
            },
        );

        let idx = self.clients.iter().position(|c| c.rtc.accepts(&input));
        match idx {
            Some(i) => {
                if let Err(e) = self.clients[i].rtc.handle_input(input) {
                    tracing::warn!(client = self.clients[i].id, "input error: {e:?}");
                    self.clients[i].rtc.disconnect();
                }
            }
            None => {
                // Normal during startup: the first STUN check can arrive before
                // the Rtc instance is registered. ICE retransmits and recovers.
                self.unaccepted += 1;
            }
        }
    }

    /// Advance every session's internal clock. str0m is driven entirely by input.
    pub fn drive_time(&mut self, now: Instant) {
        for c in self.clients.iter_mut() {
            if c.rtc.is_alive() {
                if let Err(e) = c.rtc.handle_input(Input::Timeout(now)) {
                    tracing::warn!(client = c.id, "timeout input error: {e:?}");
                    c.rtc.disconnect();
                }
            }
        }
    }

    /// Drive every client forward, then fan out any media that arrived.
    pub fn poll_all(&mut self) -> Instant {
        let mut deadline = Instant::now() + Duration::from_secs(1);
        let mut inbox: Vec<(u64, MediaData)> = Vec::new();
        let sock = self.socket.clone();
        let (mut dg_out, mut b_out, mut drops) = (0u64, 0u64, 0u64);

        for c in self.clients.iter_mut() {
            if !c.rtc.is_alive() {
                continue;
            }
            loop {
                match c.rtc.poll_output() {
                    Ok(Output::Timeout(t)) => {
                        if t < deadline {
                            deadline = t;
                        }
                        break;
                    }
                    Ok(Output::Transmit(t)) => match sock.try_send_to(&t.contents, t.destination) {
                        Ok(n) => {
                            dg_out += 1;
                            b_out += n as u64;
                        }
                        Err(_) => drops += 1,
                    },
                    Ok(Output::Event(e)) => match e {
                        Event::MediaAdded(m) => {
                            let ord = c.media.iter().filter(|(_, s)| s.kind == m.kind).count() as u32;
                            c.media.push((m.mid, Slot { kind: m.kind, ord }));
                            tracing::info!(
                                client = c.id,
                                label = %c.label,
                                slot = %Slot { kind: m.kind, ord }.name(),
                                "media added"
                            );
                        }
                        Event::MediaData(d) => {
                            if c.first_media_at.is_none() {
                                c.first_media_at = Some(Instant::now());
                            }
                            if !d.contiguous {
                                c.gaps_in += 1;
                            }
                            c.frames_in += 1;
                            c.bytes_in += d.data.len() as u64;
                            inbox.push((c.id, d));
                        }
                        Event::Connected => {
                            c.connected = true;
                            c.disconnected_at = None;
                            tracing::info!(client = c.id, label = %c.label, "connected");
                        }
                        Event::IceConnectionStateChange(s) => match s {
                            IceConnectionState::Connected => {
                                c.disconnected_at = None;
                            }
                            IceConnectionState::Disconnected => {
                                if c.disconnected_at.is_none() {
                                    c.disconnected_at = Some(Instant::now());
                                }
                            }
                            _ => {}
                        },
                        _ => {}
                    },
                    Err(e) => {
                        tracing::warn!(client = c.id, "poll_output error: {e:?}");
                        c.rtc.disconnect();
                        break;
                    }
                }
            }
        }

        self.datagrams_out += dg_out;
        self.bytes_out += b_out;
        self.send_drops += drops;

        for (from, data) in inbox {
            self.forward(from, &data);
        }

        // A Disconnected state is normal before the first peer binding request
        // (ICE-lite prunes the pair), and after a real drop. Only the latter
        // should cost the session, and only after a grace period.
        let now = Instant::now();
        for c in self.clients.iter_mut() {
            let Some(since) = c.disconnected_at else { continue };
            let grace = if c.connected { 30 } else { 15 };
            if now.duration_since(since) > Duration::from_secs(grace) {
                tracing::info!(client = c.id, label = %c.label, "disconnected past grace, dropping");
                c.rtc.disconnect();
            }
        }

        self.request_initial_keyframes();
        self.reap();

        deadline
    }

    /// Copy one received frame to every other client that owns the same slot.
    fn forward(&mut self, from: u64, data: &MediaData) {
        let Some(slot) = self
            .clients
            .iter()
            .find(|c| c.id == from)
            .and_then(|c| c.media.iter().find(|(m, _)| *m == data.mid))
            .map(|(_, s)| *s)
        else {
            return;
        };

        self.owners.entry(slot).or_insert(from);
        self.frames_forwarded += 1;

        for c in self.clients.iter_mut() {
            if c.id == from {
                continue;
            }
            let Some(mid) = c.mid_for(slot) else { continue };
            let Some(writer) = c.rtc.writer(mid) else {
                continue;
            };
            // Map the publisher's payload type onto this subscriber's
            // negotiated codec. No transcoding happens here.
            let Some(pt) = writer.match_params(data.params.clone()) else {
                continue;
            };
            match writer.write(pt, data.network_time, data.time, data.data.clone()) {
                Ok(()) => {
                    c.frames_out += 1;
                    c.bytes_out += data.data.len() as u64;
                    self.fanout_writes += 1;
                }
                Err(e) => {
                    tracing::warn!(client = c.id, "write failed: {e:?}");
                }
            }
        }
    }

    /// A subscriber that joins after the publisher started needs a keyframe.
    fn request_initial_keyframes(&mut self) {
        let owners = self.owners.clone();
        let mut jobs: Vec<(usize, Mid)> = Vec::new();
        let mut satisfied: Vec<usize> = Vec::new();

        for (i, c) in self.clients.iter().enumerate() {
            if c.initial_keyframe_requested || !c.connected || c.media.is_empty() {
                continue;
            }
            let wanted: Vec<Slot> = c
                .media
                .iter()
                .map(|(_, s)| *s)
                .filter(|s| s.kind.is_video())
                .collect();
            if wanted.is_empty() {
                satisfied.push(i);
                continue;
            }
            let mut all_found = true;
            for slot in wanted {
                let pub_idx = owners
                    .get(&slot)
                    .and_then(|id| self.clients.iter().position(|x| x.id == *id));
                match pub_idx.and_then(|pi| self.clients[pi].mid_for(slot).map(|m| (pi, m))) {
                    Some((pi, mid)) => jobs.push((pi, mid)),
                    None => all_found = false,
                }
            }
            if all_found {
                satisfied.push(i);
            }
        }

        for (i, mid) in jobs {
            if let Some(mut w) = self.clients[i].rtc.writer(mid) {
                let _ = w.request_keyframe(None, KeyframeRequestKind::Fir);
            }
        }
        for i in satisfied {
            self.clients[i].initial_keyframe_requested = true;
        }
    }

    fn reap(&mut self) {
        if self.clients.iter().all(|c| c.rtc.is_alive()) {
            return;
        }
        let dead: Vec<u64> = self
            .clients
            .iter()
            .filter(|c| !c.rtc.is_alive())
            .map(|c| c.id)
            .collect();
        for id in &dead {
            let label = self
                .clients
                .iter()
                .find(|c| c.id == *id)
                .map(|c| c.label.clone())
                .unwrap_or_default();
            tracing::info!(client = id, label = %label, "client removed");
        }
        self.clients.retain(|c| c.rtc.is_alive());
        self.owners.retain(|_, id| !dead.contains(id));
    }

    pub fn snapshot(&self) -> Stats {
        Stats {
            uptime_s: self.started.elapsed().as_secs_f64(),
            clients: self.clients.len(),
            datagrams_in: self.datagrams_in,
            datagrams_out: self.datagrams_out,
            bytes_in: self.bytes_in,
            bytes_out: self.bytes_out,
            send_drops: self.send_drops,
            unaccepted_datagrams: self.unaccepted,
            frames_forwarded: self.frames_forwarded,
            fanout_writes: self.fanout_writes,
            rss_kb: rss_kb(),
            per_client: self
                .clients
                .iter()
                .map(|c| ClientStats {
                    id: c.id,
                    label: c.label.clone(),
                    connected: c.connected,
                    slots: c.media.iter().map(|(_, s)| s.name()).collect(),
                    frames_in: c.frames_in,
                    bytes_in: c.bytes_in,
                    gaps_in: c.gaps_in,
                    frames_out: c.frames_out,
                    bytes_out: c.bytes_out,
                })
                .collect(),
        }
    }
}

pub fn rss_kb() -> u64 {
    // Linux only; the spike runs in WSL2. Honest zero elsewhere rather than a guess.
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("VmRSS:"))
                .and_then(|l| l.split_whitespace().nth(1).map(|v| v.to_string()))
        })
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}