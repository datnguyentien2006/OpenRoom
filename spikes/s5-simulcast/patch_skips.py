"""One-off patcher: add skip-reason counters to the S5 SFU. Idempotent-ish."""
p = '/mnt/c/Zoom-Rust/spikes/s5-simulcast/src/sfu.rs'
s = open(p, encoding='utf-8').read()


def sub(old, new):
    global s
    assert old in s, f"not found: {old[:60]!r}"
    s = s.replace(old, new, 1)


sub("""    pub keyframe_requests: u64,
    pub policy_ticks: u64,""",
    """    pub keyframe_requests: u64,
    pub skips: Skip,
    pub video_no_rid: u64,
    pub policy_ticks: u64,""")

sub("""    keyframe_requests: u64,
    policy_ticks: u64,""",
    """    keyframe_requests: u64,
    skips: Skip,
    video_no_rid: u64,
    policy_ticks: u64,""")

sub("""            keyframe_requests: 0,
            policy_ticks: 0,""",
    """            keyframe_requests: 0,
            skips: Skip::default(),
            video_no_rid: 0,
            policy_ticks: 0,""")

sub("""        let rid = data.rid;
        let keyframe = is_video && is_keyframe(data);""",
    """        let rid = data.rid;
        if is_video && rid.is_none() {
            self.video_no_rid += 1;
        }
        let keyframe = is_video && is_keyframe(data);""")

sub("""                let mid = if is_video {
                    // Layer selection is downstream: the receiver gets one
                    // stream per subscription, with no RID of its own.
                    if rid.map(Layer::of_rid) != Some(Some(r.layer)) {
                        continue;
                    }""",
    """                let mid = if is_video {
                    // Layer selection is downstream: the receiver gets one
                    // stream per subscription, with no RID of its own.
                    match rid.and_then(Layer::of_rid) {
                        None => {
                            self.skips.no_rid += 1;
                            continue;
                        }
                        Some(l) if l != r.layer => {
                            self.skips.other_layer += 1;
                            continue;
                        }
                        Some(_) => {}
                    }""")

sub("""                    if r.waiting_kf {
                        if !keyframe {
                            r.stalls += 1;
                            continue;
                        }
                        r.waiting_kf = false;
                    }""",
    """                    if r.waiting_kf {
                        if !keyframe {
                            r.stalls += 1;
                            self.skips.stalled += 1;
                            continue;
                        }
                        r.waiting_kf = false;
                    }""")

sub("""                    match r.audio_mid {
                        Some(m) => m,
                        None => continue,
                    }""",
    """                    match r.audio_mid {
                        Some(m) => m,
                        None => {
                            self.skips.audio_no_mid += 1;
                            continue;
                        }
                    }""")

sub("""                let Some(w) = c.rtc.writer(mid) else {
                    continue;
                };
                let Some(pt) = w.match_params(data.params.clone()) else {
                    continue;
                };""",
    """                let Some(w) = c.rtc.writer(mid) else {
                    self.skips.no_writer += 1;
                    continue;
                };
                let Some(pt) = w.match_params(data.params.clone()) else {
                    self.skips.no_pt += 1;
                    continue;
                };""")

sub("""            keyframe_requests: self.keyframe_requests,
            policy_ticks: self.policy_ticks,""",
    """            keyframe_requests: self.keyframe_requests,
            skips: self.skips.clone(),
            video_no_rid: self.video_no_rid,
            policy_ticks: self.policy_ticks,""")

open(p, 'w', encoding='utf-8').write(s)
print("patched ok")