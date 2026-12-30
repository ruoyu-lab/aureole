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
# 按传输体积优化宿主。逐像素的栅格化与合成保留速度优化。
CARGO_PROFILE_RELEASE_OPT_LEVEL=s cargo build --locked \
    --config profile.release.package.aureole-cpu.opt-level=3 \
    --config profile.release.package.aureole-raster.opt-level=3 \
    -p aureole-web --example browser --release --target wasm32-unknown-unknown
mkdir -p "$out"
"$bindgen" --target web --no-typescript --remove-name-section --remove-producers-section --out-dir "$out" "$target/wasm32-unknown-unknown/release/examples/browser.wasm"
cp crates/web/static/* "$out/"
python3 crates/web/standalone.py "$out"
printf "%s\n" "$out/index.html" "$target/Aureole-Web.html" "$target/Aureole-Benchmark.html" "$target/Aureole-Profiler.html"
