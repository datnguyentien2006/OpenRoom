#!/usr/bin/env bash
# Tool availability report for the gate checklist.
export PATH="$HOME/.cargo/bin:$PATH"
echo "cargo: $(cargo --version 2>/dev/null || echo MISSING)"
echo "rustfmt: $(cargo fmt --version 2>/dev/null || echo MISSING)"
echo "clippy: $(cargo clippy --version 2>/dev/null || echo MISSING)"
echo "cargo-deny: $(cargo deny --version 2>/dev/null || echo MISSING)"
echo "cargo-audit: $(cargo audit --version 2>/dev/null || echo MISSING)"
echo "mkcert(linux): $(which mkcert 2>/dev/null || echo MISSING)"
echo "mkcert CA: $(ls ~/.local/share/mkcert 2>/dev/null || echo none)"
