import json
import sys

path = sys.argv[1] if len(sys.argv) > 1 else '/home/usertiendat/s5-runs/inst2.json'
r = json.load(open(path))
pp = r['sfu_after']['per_pub']
print(sorted(pp[0].keys()))
for k in ('err_q', 'err_h', 'err_audio', 'gaps_in', 'frames_in', 'video_frames',
          'audio_frames', 'sent_q', 'sent_h', 'sent_audio', 'kf_q', 'kf_h'):
    print(k, sum(p.get(k, 0) for p in pp))
print('pubs', len(pp))