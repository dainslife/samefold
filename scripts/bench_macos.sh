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
echo "== qlmanage가 실패할 때"
for name in 영상.mp4 깨진.mov; do
  qlmanage -t -s 512 -o "$WORK" "$WORK/p/$name" >"$WORK/out" 2>"$WORK/err" & ql=$!
  for i in 1 2 3 4 5 6; do sleep 1; kill -0 $ql 2>/dev/null || { echo "$name: ${i}초 안에 끝남"; break; }; done
  kill -9 $ql 2>/dev/null || true
  echo "$name stdout:"; cat "$WORK/out"; echo "$name stderr:"; cat "$WORK/err"
done
echo "== 비슷한 이미지"
mkdir "$WORK/s"
for size in 1024 900 512; do
  sips -Z $size assets/icon.png --out "$WORK/s/$size.png" >/dev/null
  sips -s format heic -Z $size assets/icon.png --out "$WORK/s/$size.heic" >/dev/null
  sips -s format jpeg -Z $size assets/icon.png --out "$WORK/s/$size.jpg" >/dev/null
done
sleep 3
$bin/bench_similar "$WORK/s"

echo "== 묶음 10만 개"
$bin/fake_report "$WORK/fake" 100000
/usr/bin/time -l $bin/bench_import "$WORK/fake/report.json" 2>&1 | grep -v " 0  "
/usr/bin/time -l $bin/bench_ui "$WORK/fake/report.json" 2>&1 | grep -v " 0  "
