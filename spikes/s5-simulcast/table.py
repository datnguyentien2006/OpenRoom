"""One-line-per-run table, so report numbers come from the JSON and not from memory."""
import json
import sys


def row(path):
    r = json.load(open(path))
    t, w = r['topology'], r['timing']['window_s']
    a, b = r['sfu_after'], (r['sfu_before'] or {})

    def d(k):
        return (a.get(k, 0) or 0) - (b.get(k, 0) or 0)

    rec = r['receivers']
    lay = r['layers']
    pub = r['publishers']
    per_pub = a.get('per_pub') or []
    sent_v = sum(p.get('q', 0) + p.get('h', 0) for p in pub)
    got_v = sum(p.get('video_frames', 0) for p in per_pub)
    per_sub = (d('bytes_out') * 8 / w / 1e6) / max(t['subscribers'], 1)
    print(f"{path.split('/')[-1]:20s} {t['publishers']:3d}x{t['subscribers']:3d}x{t['streams_per_subscriber']:2d}"
          f" {w:5.1f}s  egress {d('bytes_out') * 8 / w / 1e6:6.1f} Mbps ({per_sub:4.2f}/sub)"
          f"  {d('datagrams_out') / w / 1e3:5.1f}/{d('datagrams_in') / w / 1e3:5.1f} kpps"
          f"  {d('cpu_ticks') / 100 / w:4.2f} cores  {(a.get('rss_hwm_kb', 0) or 0) / 1024:4.0f} MB")
    print(f"{'':20s} layer {a.get('high_streams', 0):4d}/{a.get('receiver_streams', 0):4d} high"
          f"  switches {d('switches_total'):5d}  PLI {d('keyframe_requests'):4d}"
          f"  degrade {d('degrade_transitions'):3d}  cap {d('cap_drops'):7d}"
          f"  stalled {a.get('skips', {}).get('stalled', 0):6d}")
    exp_sub = rec['expected_frames_per_stream'] * max(t['streams_per_subscriber'], 1)
    print(f"{'':20s} frames/sub median {rec['frames_median']:6d} of {exp_sub:6.0f}"
          f" ({100 * rec['frames_median'] / max(exp_sub, 1):5.1f}%)"
          f"  gaps {rec['gaps_total']:5d}  delivered {r['delivered_mbps_at_receivers']:6.1f} Mbps"
          f"  ingress video {100 * got_v / max(sent_v, 1):5.1f}%")
    print(f"{'':20s} poll {a.get('poll_avg_us', 0):6.0f} us  iters {a.get('loop_iters', 0):5d}"
          f"  full batches {a.get('full_batches', 0):4d}  us/pkt {a.get('send_us_per_pkt', 0):4.2f}"
          f"  send share {100 * a.get('send_share', 0):3.0f}%"
          f"  layers seen {lay['high_streams']}/{lay['low_streams']} (expect"
          f" {lay['expected_high']}/{lay['expected_low']})")


for p in sys.argv[1:]:
    row(p)