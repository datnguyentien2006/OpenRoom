import json
import sys

r = json.load(open(sys.argv[1]))
a = r['sfu_after']
print('skips', a.get('skips'))
print('write_errors', a.get('write_errors'))
print('writes_forwarded', a.get('writes_forwarded'))
print('audio writes', sum(s.get('sent_audio', 0) for s in a.get('per_sub') or []))
print('pub audio in', sum(p['audio_frames'] for p in a.get('per_pub') or []))
print('sub audio sent', sum(s['sent_audio'] for s in a.get('per_sub') or []))
print('frames_in', a.get('frames_in'))
b = r['sfu_before'] or {}
w = r['timing']['window_s']
print('video writes', sum(s['sent_frames'] for s in a.get('per_sub') or []) - sum(s['sent_frames'] for s in b.get('per_sub') or []))
print('subs', len(a.get('per_sub') or []))