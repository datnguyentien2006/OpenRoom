import json, sys

for path in sys.argv[1:]:
    d = json.load(open(path))
    cfg = d["config"]
    sfu = d.get("sfu") or {}
    rf = d["receiver_frames"]
    ff = d["first_frame_ms"]
    rx = [r for r in d["per_receiver"] if r["label"] != "pub-0"]
    gaps = sum(r["gaps"] for r in rx)
    print(f"== {path}")
    print(f"   receivers={cfg['receivers']} secs={cfg['seconds']} bitrate={cfg['bitrate_bps']} "
          f"fps={cfg['fps']}")
    print(f"   delivered={d['delivered_mbps']:.1f} Mbps  bytes={d['bytes_delivered_total']}")
    print(f"   frames min/median/max = {rf['min']}/{rf['median']}/{rf['max']}  gaps={gaps}")
    print(f"   first frame ms avg={ff['avg']:.1f} max={ff['max']:.1f}")
    print(f"   connected={d['peers']['connected']}/{d['peers']['total']} "
          f"signalling={d['timing']['signalling_s']:.2f}s connect={d['timing']['connect_s']:.2f}s")
    print(f"   sfu: out={sfu.get('bytes_out',0)} datagrams_out={sfu.get('datagrams_out',0)} "
          f"send_drops={sfu.get('send_drops')} unaccepted={sfu.get('unaccepted_datagrams')} "
          f"rss={sfu.get('rss_kb')}KB")
    print(f"   loadgen: cpu={d['loadgen']['cpu_s']}s rss={d['loadgen']['rss_kb']}KB")