#!/bin/sh
# 构建目录只含浏览器所需的文件，可直接放到静态服务器。
set -eu
cd "$(dirname "$0")/../.."
target="${CARGO_TARGET_DIR:-target}"
out="$target/aureole-web"
bindgen="$target/wasm-tools/bin/wasm-bindgen"
if [ ! -x "$bindgen" ]; then bindgen=wasm-bindgen; fi
# 老浏览器可用 AUREOLE_WASM_SIMD=0 构建不要求 SIMD128 的版本。
if [ "${AUREOLE_WASM_SIMD:-1}" = 1 ]; then
    export RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }-C target-feature=+simd128"
fi
cargo build -p aureole-web --example browser --release --target wasm32-unknown-unknown
mkdir -p "$out"
"$bindgen" --target web --no-typescript --out-dir "$out" "$target/wasm32-unknown-unknown/release/examples/browser.wasm"
cp crates/web/static/* "$out/"
python3 crates/web/standalone.py "$out"
printf "%s\n" "$out/index.html" "$target/Aureole-Web.html" "$target/Aureole-Benchmark.html" "$target/Aureole-Profiler.html"
