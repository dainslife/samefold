#!/bin/bash
# macOS용 universal Samefold.app을 만든다. 인증서로 서명하지 않는다.
# 사용법: scripts/bundle_macos.sh   (결과: dist/Samefold.app, dist/Samefold-macos-universal.zip)
set -euo pipefail
cd "$(dirname "$0")/.."

FCLONES_VERSION=0.35.0
TARGETS=(aarch64-apple-darwin x86_64-apple-darwin)
export MACOSX_DEPLOYMENT_TARGET=11.0

VERSION=$(cargo metadata --no-deps --format-version=1 |
  python3 -c 'import json, sys; print(json.load(sys.stdin)["packages"][0]["version"])')
rustup target add "${TARGETS[@]}"

APP=dist/Samefold.app
WORK=target/bundle
rm -rf "$APP" "$WORK/icon.iconset"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources" "$WORK/icon.iconset"

samefold=()
fclones=()
for target in "${TARGETS[@]}"; do
  cargo build --locked --profile dist --bin samefold --target "$target"
  samefold+=("target/$target/dist/samefold")
  # 이미 만든 것이 있으면(CI 캐시) 다시 만들지 않는다.
  root="$WORK/fclones-$FCLONES_VERSION-$target"
  [ -x "$root/bin/fclones" ] ||
    cargo install fclones --version "$FCLONES_VERSION" --locked --target "$target" --root "$root"
  fclones+=("$root/bin/fclones")
done
lipo -create "${samefold[@]}" -output "$APP/Contents/MacOS/samefold"
lipo -create "${fclones[@]}" -output "$APP/Contents/MacOS/fclones"

for size in 16 32 128 256 512; do
  sips -z $size $size assets/icon.png --out "$WORK/icon.iconset/icon_${size}x${size}.png" >/dev/null
  double=$((size * 2))
  sips -z $double $double assets/icon.png --out "$WORK/icon.iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$WORK/icon.iconset" -o "$APP/Contents/Resources/Samefold.icns"
sed "s/@VERSION@/$VERSION/g" assets/Info.plist > "$APP/Contents/Info.plist"
plutil -lint "$APP/Contents/Info.plist"

# 앱에 들어가는 코드의 라이선스 문구 (fclones의 소스에서도 모은다)
mkdir -p "$WORK/fclones-src"
curl -fsSL "https://static.crates.io/crates/fclones/fclones-$FCLONES_VERSION.crate" |
  tar xz -C "$WORK/fclones-src"
cp LICENSE "$APP/Contents/Resources/LICENSE.txt"
cp LICENSE-fclones "$APP/Contents/Resources/LICENSE-fclones.txt"
python3 scripts/third_party.py "$APP/Contents/Resources/THIRD_PARTY_LICENSES.txt" \
  "${TARGETS[0]}" Cargo.toml "$WORK/fclones-src/fclones-$FCLONES_VERSION/Cargo.toml"

rm -f dist/Samefold-macos-universal.zip
ditto -c -k --keepParent "$APP" dist/Samefold-macos-universal.zip
lipo -info "$APP/Contents/MacOS/samefold" "$APP/Contents/MacOS/fclones"
"$APP/Contents/MacOS/samefold" --version
"$APP/Contents/MacOS/fclones" --version
