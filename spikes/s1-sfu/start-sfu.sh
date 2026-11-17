#!/usr/bin/env bash
# Start the SFU in the background, detached so it survives the calling shell.
set -u
export PATH="$HOME/.cargo/bin:$PATH"
D="$HOME/s1-runs"; mkdir -p "$D"
T="$HOME/s1-target/release"
pkill -f "$T/sfu" 2>/dev/null; sleep 0.2
ADVERTISE=${1:-$(ip -4 -o addr show eth0 | awk '{print $4}' | cut -d/ -f1)}
RUST_LOG=${RUST_LOG:-info} setsid nohup "$T/sfu" --advertise "$ADVERTISE" --udp-port 9000 --http-port 8080 \
  >"$D/sfu-live.log" 2>&1 < /dev/null &
sleep 1
echo "sfu pid: $(pgrep -f "$T/sfu" | tr '\n' ' ')"
echo "advertise: $ADVERTISE"
curl -s "http://127.0.0.1:8080/stats" | head -c 200; echo