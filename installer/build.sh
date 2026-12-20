#!/bin/sh
# Builds dist/aleyo-setup.exe on Linux. Needs mingw-w64 and nsis.
set -e
cd "$(dirname "$0")/.."
target=x86_64-pc-windows-gnu
# Where installed copies look for a newer version.
export ALEYO_REPO="${ALEYO_REPO:-sharathcm17/aleyo-Windows}"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
cargo build --release --target "$target"
bin="$PWD/target/$target/release"
loader=$(ls "$bin"/build/webview2-com-sys-*/out/x64/WebView2Loader.dll | head -1)
mkdir -p dist
makensis -V2 -DVERSION="$version" -DBIN="$bin" -DLOADER="$loader" -DOUT="$PWD/dist/aleyo-setup.exe" installer/aleyo.nsi
cp "$bin/aleyo.exe" "$loader" assets/ghostery.zip dist/
