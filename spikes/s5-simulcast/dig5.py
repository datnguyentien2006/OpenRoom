import json
import sys

r = json.load(open(sys.argv[1]))
a = r['sfu_after']
b = r['sfu_before'] or {}
w = r['timing']['window_s']
di = (a.get('datagrams_in', 0) or 0) - (b.get('datagrams_in', 0) or 0)
do = (a.get('datagrams_out', 0) or 0) - (b.get('datagrams_out', 0) or 0)
iters = a.get('loop_iters', 0)
print(f'window {w:.1f}s  in {di/w:.0f} pps  out {do/w:.0f} pps')
print(f'iterations {iters} = {iters/w:.0f}/s   datagrams/iter {di/max(iters,1):.1f}')
print(f'poll avg {a.get("poll_avg_us", 0):.0f} us -> {a.get("poll_avg_us", 0) * iters / 1e6:.1f} s of {w:.0f} s')
print(f'send share {a.get("send_share", 0)*100:.0f}%  us/pkt {a.get("send_us_per_pkt", 0):.2f}  rounds/client {a.get("rounds_per_client", 0):.2f}')
print(f'full batches {a.get("full_batches", 0)}  max batch {a.get("max_batch", 0)}')
print(f'cpu {(a.get("cpu_ticks",0) - b.get("cpu_ticks",0)) / 100:.2f} core-s = '
      f'{(a.get("cpu_ticks",0) - b.get("cpu_ticks",0)) / 100 / w:.2f} cores')
print(f'rss {a.get("rss_kb",0)/1024:.0f} MB')
rec = r['receivers']
print(f'frames/sub {rec["frames_median"]} of {rec["expected_frames_per_stream"]*25:.0f} expected')
pp = a.get('per_pub') or []
print(f'pub video in {sum(p["video_frames"] for p in pp)} audio in {sum(p["audio_frames"] for p in pp)}')
subs = a.get('per_sub') or []
print(f'sub video writes {sum(s["sent_frames"] for s in subs) - sum(s["sent_frames"] for s in (b.get('per_sub') or []))}')
print(f'sub audio writes {sum(s["sent_audio"] for s in subs) - sum(s["sent_audio"] for s in (b.get('per_sub') or []))}')
print(f'write_errors {a.get("write_errors",0)}  skips {a.get("skips")}')