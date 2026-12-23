#!/bin/sh
# 只打开临时生成的测试项目，扩展宿主和用户资料完全独立。
set -eu
cd "$(dirname "$0")/../../.."
export PATH="$PWD/target/debug:$PATH"
tmp="$(mktemp -d)"
trap 'python3 -c "import shutil,sys;shutil.rmtree(sys.argv[1])" "$tmp"' EXIT
export AUREOLE_TEST_REPORT="$tmp/observed.jsonl"
cargo build --locked -p aureole-lsp -p aureole-cli
cargo-aureole new "$tmp/demo" --framework crates/aureole
"${AUREOLE_EDITOR:-code}" --new-window --wait --disable-extensions --disable-workspace-trust --skip-welcome --skip-release-notes \
    --user-data-dir "$tmp/profile" --extensions-dir "$tmp/extensions" \
    --extensionDevelopmentPath="$PWD/editors/vscode" --extensionTestsPath="$PWD/editors/vscode/test/host.js" "$tmp/demo"
grep -F '"passed":true' "$AUREOLE_TEST_REPORT"
