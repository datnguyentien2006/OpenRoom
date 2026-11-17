import json
import sys

r = json.load(open(sys.argv[1]))
p = r['publishers']
print('publishers', len(p))
for k in ['q', 'h', 'audio', 'err_q', 'err_h', 'err_audio', 'timeouts',
          'send_errors', 'keyframe_requests', 'packets_out']:
    v = [x[k] for x in p]
    print(f'{k:18s} min {min(v)} max {max(v)} mean {sum(v)/len(v):.1f}')
print('timing', r['timing'])
a = r['sfu_after']
for k in ['datagrams_out', 'bytes_out', 'frames_in', 'writes_forwarded', 'send_drops',
          'cap_drops', 'write_errors', 'video_no_rid', 'bwe_events_total',
          'keyframe_requests', 'policy_ticks', 'switches_total', 'receiver_streams',
          'high_streams', 'degraded_now', 'budget_kbps', 'subs_over_budget', 'skips']:
    print(f'{k:18s}', a.get(k))
s = a['per_sub']
for k in ['egress_bps', 'budget_bps', 'bwe_bps', 'degrated' if False else 'degraded', 'switches']:
    v = [x[k] for x in s]
    print(f'sub {k:14s} min {min(v)} max {max(v)} mean {sum(v)/len(v):.1f}' if v and isinstance(v[0], (int, float)) else f'sub {k} {v[:3]}')
print('pub frames in', a['frames_in'], 'writes', a['writes_forwarded'])