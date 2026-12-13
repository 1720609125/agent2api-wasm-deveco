#!/usr/bin/env bash
# 打包成本地可安装的 zip：<id>-<version>-wasm32-unknown-unknown.zip
set -euo pipefail
cd "$(dirname "$0")/.."

cargo build --release --target wasm32-unknown-unknown
cp target/wasm32-unknown-unknown/release/agent2api_wasm_deveco.wasm deveco.wasm

VERSION=$(python3 -c "import json;print(json.load(open('pack.json'))['version'])")
NAME="agent2api-wasm-deveco-${VERSION}-wasm32-unknown-unknown"
mkdir -p dist
rm -rf "dist/pkg" && mkdir -p "dist/pkg"
cp pack.json wasm.json deveco.wasm "dist/pkg/"
cp -r assets "dist/pkg/assets"
(cd dist/pkg && zip -qr "../${NAME}.zip" .)
(cd dist && sha256sum "${NAME}.zip" > "${NAME}.zip.sha256")
echo "dist/${NAME}.zip"
