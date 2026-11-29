#!/bin/sh
# Builds Movie Sniper:
#   1. the Rust core to WebAssembly (core/pkg)
#   2. the static web app into docs/ (served by GitHub Pages)
#   3. the self-contained launcher binary (target/release/movie-sniper)
set -e
cd "$(dirname "$0")"
# Prefer the rustup toolchain (it carries the wasm32-unknown-unknown target).
if command -v rustup >/dev/null; then PATH="$(dirname "$(rustup which rustc)"):$PATH"; export PATH; fi
rustup target add wasm32-unknown-unknown >/dev/null 2>&1 || true
command -v wasm-pack >/dev/null || { echo "wasm-pack is required to build (cargo install wasm-pack)"; exit 1; }
wasm-pack build core --target web --release --out-dir pkg --no-typescript --no-pack
mkdir -p docs/pkg
cp -f web/index.html web/style.css web/app.js web/worker.js web/policy.js web/overlay.js web/icon.svg docs/
cp -f core/pkg/msnip_core.js core/pkg/msnip_core_bg.wasm docs/pkg/
touch docs/.nojekyll
python3 tools/bundle_single.py   # docs/movie-sniper.html: single-file offline copy
cargo build --release -p movie-sniper
ls -la docs docs/pkg target/release/movie-sniper
