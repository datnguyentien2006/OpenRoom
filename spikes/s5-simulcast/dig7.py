"""Publisher-side vs SFU-side accounting: did the harness actually feed the SFU?

`publishers` is the load generator's own view (frames handed to str0m and
datagrams the socket accepted); `per_pub` is the SFU's view of what arrived. The
difference is the ingress loss, which decides whether a delivery shortfall is the
SFU's forwarding rate or the harness's send path.
"""
import json
import sys

r = json.load(open(sys.argv[1]))
if len(sys.argv) > 2:
    r = json.loads(open(r[sys.argv[2]]).read())
w = r['timing']['window_s']
pub = r['publishers']
sfu = r['sfu_after']
per_pub = sfu['per_pub']


def s(rows, key):
    return sum(x.get(key, 0) or 0 for x in rows)


print(f"window {w:.1f}s   {r['topology']['publishers']} pubs x {r['topology']['subscribers']} subs"
      f" x {r['topology']['streams_per_subscriber']} streams")
print("publisher side (loadgen)")
print(f"  q sent {s(pub, 'q')}  h sent {s(pub, 'h')}  audio sent {s(pub, 'audio')}")
print(f"  packets_out {s(pub, 'packets_out')}  send_errors {s(pub, 'send_errors')}  timeouts {s(pub, 'timeouts')}")
print(f"  keyframe requests received {s(pub, 'keyframe_requests')}")
print("sfu ingress (per publisher)")
print(f"  frames_in {s(per_pub, 'frames_in')}  video {s(per_pub, 'video_frames')}"
      f"  audio {s(per_pub, 'audio_frames')}  unmatched {s(per_pub, 'unmatched_frames')}")
print(f"  sequence gaps {s(per_pub, 'gaps_in')}")
sent_v = s(pub, 'q') + s(pub, 'h')
if sent_v:
    print(f"  video frames sent vs received: {sent_v} -> {s(per_pub, 'video_frames')}"
          f"  ({100.0 * s(per_pub, 'video_frames') / sent_v:.1f}%)")
sent_a = s(pub, 'audio')
if sent_a:
    print(f"  audio frames sent vs received: {sent_a} -> {s(per_pub, 'audio_frames')}"
          f"  ({100.0 * s(per_pub, 'audio_frames') / sent_a:.1f}%)")
print("sfu egress")
print(f"  datagrams {s([sfu], 'datagrams_out')}  egress_mbps {s([sfu], 'bytes_out') * 8 / w / 1e6:.1f}")
print(f"  writes_forwarded {s([sfu], 'writes_forwarded')}  write_errors {s([sfu], 'write_errors')}"
      f"  skips {sfu.get('skips')}")
print(f"  cap_drops {s([sfu], 'cap_drops')}  send_drops {s([sfu], 'send_drops')}")
print(f"  loop iters {sfu.get('loop_iters')}  poll avg us {sfu.get('poll_avg_us', 0):.0f}"
      f"  send share {sfu.get('send_share', 0) * 100:.0f}%  us/pkt {sfu.get('send_us_per_pkt', 0):.2f}")
print(f"  full batches {sfu.get('full_batches')}  max batch {sfu.get('max_batch')}"
      f"  rounds/client {sfu.get('rounds_per_client', 0):.2f}")