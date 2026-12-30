#!/bin/sh
# 交互组件站，可把生成的整个目录放在任意静态站点的子目录下。
set -eu
cd "$(dirname "$0")/../.."
target="${CARGO_TARGET_DIR:-target}"
out="$target/aureole-playground"
bindgen="$target/wasm-tools/bin/wasm-bindgen"
if [ ! -x "$bindgen" ]; then bindgen=wasm-bindgen; fi
export RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }-C target-feature=+simd128"
cargo build --locked -p aureole-web --example browser --features playground --release --target wasm32-unknown-unknown
mkdir -p "$out"
"$bindgen" --target web --no-typescript --remove-name-section --remove-producers-section --out-dir "$out" "$target/wasm32-unknown-unknown/release/examples/browser.wasm"
for script in assets band-worker bands dom frames gpu host scenes spawn worker; do
    cp "crates/web/static/$script.js" "$out/"
done
cp crates/web/static/FiraSans-* crates/web/playground/* "$out/"
python3 crates/web/standalone.py "$out" --playground
printf '%s\n' "$out/index.html" "$target/Aureole-Playground.html"
