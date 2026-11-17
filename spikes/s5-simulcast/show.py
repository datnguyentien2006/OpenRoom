#!/usr/bin/env python3
"""Compact view of an S5 report. Deltas are computed against sfu_before, so the
CPU and byte figures describe the measured window only."""
import json
import sys


def num(d, k, default=0):
    v = d.get(k, default) if isinstance(d, dict) else default
    return v if v is not None else default


def main(path):
    with open(path) as f:
        r = json.load(f)
    t = r["topology"]
    w = r["timing"]["window_s"]
    before, after = r.get("sfu_before") or {}, r.get("sfu_after") or {}
    cpu_ticks = num(after, "cpu_ticks") - num(before, "cpu_ticks")
    cores = cpu_ticks / 100.0 / w if w else 0
    d_bytes_out = num(after, "bytes_out") - num(before, "bytes_out")
    d_dg_out = num(after, "datagrams_out") - num(before, "datagrams_out")
    d_dg_in = num(after, "datagrams_in") - num(before, "datagrams_in")
    d_frames = num(after, "writes_forwarded") - num(before, "writes_forwarded")

    print(f"topology      {t['publishers']} pubs x {t['subscribers']} subs x "
          f"{t['streams_per_subscriber']} streams = {t['receiver_streams']} receiver-streams")
    print(f"window        {w:.1f}s   setup {r['timing']['setup_s']:.1f}s")
    print(f"connected     {r['peers']['publishers_connected']}/{t['publishers']} pubs, "
          f"{r['peers']['subscribers_connected']}/{t['subscribers']} subs")
    print()
    print(f"SFU egress    {d_bytes_out * 8 / w / 1e6:.1f} Mbps   "
          f"{d_dg_out / w / 1e3:.1f} kpps out, {d_dg_in / w / 1e3:.1f} kpps in")
    print(f"SFU CPU       {cores:.2f} cores")
    print(f"SFU RSS       {num(after, 'rss_kb') / 1024:.0f} MB now, "
          f"{num(after, 'rss_hwm_kb') / 1024:.0f} MB peak")
    print(f"forwarded     {d_frames / w:.0f} writes/s, "
          f"{num(after, 'frames_in') - num(before, 'frames_in'):.0f} publisher frames in")
    print(f"drops         cap {num(after, 'cap_drops') - num(before, 'cap_drops')}, "
          f"udp send {num(after, 'send_drops') - num(before, 'send_drops')}, "
          f"write err {num(after, 'write_errors') - num(before, 'write_errors')}")
    print(f"policy        ticks {num(after, 'policy_ticks') - num(before, 'policy_ticks')}, "
          f"switches {num(after, 'switches_total') - num(before, 'switches_total')}, "
          f"degrade {num(after, 'degrade_transitions') - num(before, 'degrade_transitions')}, "
          f"PLI {num(after, 'keyframe_requests') - num(before, 'keyframe_requests')}, "
          f"bwe events {num(after, 'bwe_events_total') - num(before, 'bwe_events_total')}")
    print(f"layer now     {num(after, 'high_streams')} high / {num(after, 'receiver_streams')} total, "
          f"{num(after, 'degraded_now')} subscribers degraded")
    rec = r["receivers"]
    print()
    print(f"received      frames per sub: min {rec['frames_min']}, median {rec['frames_median']}, "
          f"max {rec['frames_max']}")
    print(f"              worst stream covers {rec['worst_stream_frame_ratio'] * 100:.1f}% of "
          f"{rec['expected_frames_per_stream']:.0f} expected frames")
    print(f"loss          {rec['gaps_total']} sequence gaps, {rec['dead_streams']} dead streams")
    print(f"first frame   avg {rec['first_frame_ms_avg']:.0f} ms, max {rec['first_frame_ms_max']:.0f} ms")
    lay = r["layers"]
    print(f"layers seen   {lay['high_streams']} high / {lay['low_streams']} low "
          f"(expected {lay['expected_high']} / {lay['expected_low']})")
    print(f"stream rate   min {lay['stream_mbps_min']:.2f}, median {lay['stream_mbps_median']:.2f}, "
          f"max {lay['stream_mbps_max']:.2f} Mbps")
    print(f"delivered     {r['delivered_mbps_at_receivers']:.1f} Mbps at receivers")
    lg = r["loadgen"]
    print(f"loadgen       {lg['threads']} threads, {lg['cpu_ticks'] / 100:.0f} CPU-s, "
          f"{lg['rss_kb'] / 1024:.0f} MB RSS ({lg['rss_hwm_kb'] / 1024:.0f} MB peak)")
    print()


if __name__ == "__main__":
    main(sys.argv[1])