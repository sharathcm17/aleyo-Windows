#!/bin/sh
# Makes dist/Aleyo.app and dist/Aleyo-mac.dmg on a Mac, for Apple chips and Intel.
set -eu
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
for target in aarch64-apple-darwin x86_64-apple-darwin; do
  cargo build --release --locked --target "$target"
done
app=dist/Aleyo.app
rm -rf "$app" dist/Aleyo-mac.dmg
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
lipo -create -output "$app/Contents/MacOS/aleyo" \
  target/aarch64-apple-darwin/release/aleyo target/x86_64-apple-darwin/release/aleyo
sed "s/VERSION/$version/g" macos/Info.plist > "$app/Contents/Info.plist"
cp macos/aleyo.icns "$app/Contents/Resources/aleyo.icns"
# Not signed with an Apple developer ID: macOS asks once before the first start.
codesign --force --deep --sign - "$app"
mkdir -p dist/dmg && rm -rf dist/dmg/* && cp -R "$app" dist/dmg/ && ln -s /Applications dist/dmg/Applications
hdiutil create -volname Aleyo -srcfolder dist/dmg -ov -format UDZO dist/Aleyo-mac.dmg
rm -rf dist/dmg
