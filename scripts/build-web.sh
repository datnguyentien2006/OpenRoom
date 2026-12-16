#!/usr/bin/env bash
# Build the TS UI shell. Run via wsl; sources nvm so node/npm resolve.
export NVM_DIR="$HOME/.nvm"
[ -s "$NVM_DIR/nvm.sh" ] && . "$NVM_DIR/nvm.sh"
cd "$(cd "$(dirname "$0")/.." && pwd)"/web
[ -d node_modules ] || npm install --no-fund --no-audit
# typecheck depends on build: the bundle imports the identity module, which the
# build generates from IDENTITY.toml.
npm run typecheck || exit 1
npm run build || exit 1
npm run size || exit 1