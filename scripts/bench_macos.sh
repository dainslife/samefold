#!/bin/bash
# macOS 성능 측정. 임시 폴더에 가짜 데이터를 만들어 쓰고 지운다.
set -euo pipefail
cd "$(dirname "$0")/.."

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
cargo build --locked --release --examples
bin=target/release/examples
echo "== 기기"
sysctl -n machdep.cpu.brand_string hw.ncpu hw.memsize
sw_vers -productVersion

echo "== 미리보기 (형식마다 한 번에 하나씩)"
mkdir "$WORK/p"
cp fixtures/clip.mp4 "$WORK/p/영상.mp4"
sips -s format heic assets/icon.png --out "$WORK/p/그림.heic" >/dev/null
sips -s format pdf assets/icon.png --out "$WORK/p/문서.pdf" >/dev/null
for name in 모름.bin 확장자없음 깨진.jpg 깨진.heic 깨진.mov 깨진.mkv 깨진.pdf 깨진.zip; do
  head -c 100 /dev/zero > "$WORK/p/$name"
done
$bin/bench_previews "$WORK/p"/*

echo "== 묶음 10만 개"
$bin/fake_report "$WORK/fake" 100000
/usr/bin/time -l $bin/bench_import "$WORK/fake/report.json" 2>&1 | grep -v " 0  "
/usr/bin/time -l $bin/bench_ui "$WORK/fake/report.json" 2>&1 | grep -v " 0  "
