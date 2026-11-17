import json
import sys

r = json.load(open(sys.argv[1]))
a = r['sfu_after']
b = r['sfu_before'] or {}
w = r['timing']['window_s']
for k in ['datagrams_in', 'datagrams_out', 'bytes_in', 'bytes_out', 'pps_in', 'pps_out',
          'unaccepted_datagrams', 'sender_drops', 'send_drops', 'cap_drops', 'write_errors',
          'frames_in', 'writes_forwarded', 'bwe_events_total']:
    bv = b.get(k, 0) or 0
    av = a.get(k, 0) or 0
    print(f'{k:22s} {bv:>14} -> {av:>14}  d/ds={((av-bv)/w if isinstance(av,(int,float)) else 0):.1f}')
print('full after:', {k: a.get(k) for k in a if not isinstance(a[k], (list, dict))})