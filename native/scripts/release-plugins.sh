#!/bin/bash
# 构建并签名插件，产物放到 dist/plugins：plugin-<id>-<版本>-<平台>，外加清单 plugins.json
set -e
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
OUT="$PWD/dist/plugins"
rm -rf "$OUT" && mkdir -p "$OUT"
for dir in ../plugins/*/; do
  id=$(basename "$dir")
  ver=$(awk -F'"' '/^version/ {print $2; exit}' "$dir/Cargo.toml")
  name=$(awk -F'"' '/^name/ {print $2; exit}' "$dir/Cargo.toml")
  (cd "$dir" && cargo build --release && cargo build --release --target x86_64-pc-windows-gnu)
  cp "$dir/target/release/$name" "$OUT/plugin-$id-$ver-mac-arm64"
  cp "$dir/target/x86_64-pc-windows-gnu/release/$name.exe" "$OUT/plugin-$id-$ver-win-x64.exe"
done
node scripts/sign-plugins.mjs "$OUT"
ls -la "$OUT"
