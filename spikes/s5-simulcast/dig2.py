import json
import sys

r = json.load(open(sys.argv[1]))
a = r['sfu_after']
pp = a.get('per_pub') or []
print('per_pub count', len(pp))
for k in ['frames_in', 'video_frames', 'audio_frames', 'unmatched_frames', 'bytes_in', 'gaps_in']:
    v = [x[k] for x in pp]
    print(f'{k:18s} min {min(v)} max {max(v)} sum {sum(v)}')
print()
print('global frames_in', a['frames_in'], 'writes', a['writes_forwarded'])
print('window', r['timing']['window_s'])
print('pub q+h per pub', (r['publishers'][0]['q'] + r['publishers'][0]['h']))
rec = r['receivers']
print('recv', {k: rec[k] for k in sorted(rec)})