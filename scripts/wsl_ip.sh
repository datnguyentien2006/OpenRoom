#!/usr/bin/env bash
# E2E support: print the WSL eth0 address (the one Chrome on Windows must
# reach for ICE).
ip -4 addr show eth0 | grep -oP '(?<=inet )[\d.]+' | head -1
