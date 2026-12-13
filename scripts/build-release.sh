#!/usr/bin/env bash
set -euo pipefail
cargo run -p xtask -- iso --release
sha256sum dist/legacyos-x86_64.iso > dist/legacyos-x86_64.iso.sha256
echo "[OK] Optimized release ISO + SHA256 generated in dist/"
