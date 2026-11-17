#!/usr/bin/env bash
# Build the TS UI shell. Run via wsl; sources nvm so node/npm resolve.
export NVM_DIR="$HOME/.nvm"
[ -s "$NVM_DIR/nvm.sh" ] && . "$NVM_DIR/nvm.sh"
cd /mnt/c/Zoom-Rust/web
[ -d node_modules ] || npm install --no-fund --no-audit
npm run typecheck || exit 1
npm run build || exit 1
# dist is exactly what zoomd serves: bundle + shell + styles.
mkdir -p dist
cp index.html main.css dist/
ls -la dist
