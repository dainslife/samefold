# HANDOFF

2026-12-25 기준. MVP 1~7단계 구현이 끝났다. 앱 이름은 Falclone이고 저장소 이름만 `samefold`다.

## 구조

- `scan.rs` fclones 실행·진행·취소 → `report.rs` JSON 스트리밍 → `db.rs` SQLite(`.falclone`)
- `rules.rs` 자동 고르기, `safety.rs` 보호와 직전 확인, `cleanup.rs` 계획·실행·되돌리기, `trash.rs` 휴지통, `history.rs` 기록
- `ui/` 화면. 부품은 `Action`을 돌려주고 `ui/mod.rs`의 `App`이 처리한다. 오래 걸리는 일은 `jobs.rs`.
- `previews.rs` 미리보기: image 크레이트 → 글자 → macOS 기능 → 동영상이면 ffmpeg(설치되어 있을 때만)
- `tests/ui.rs`는 창 없이 앱을 조작한다. 글꼴에 없는 글자를 쓰면 실패한다.

## CI가 macOS에서 확인한 것 (ae6c533)

- 테스트 전체, 진짜 휴지통으로 보내고 되돌리기, HEIC와 영상 미리보기
- universal `Falclone.app` 빌드, 앱을 열어 보고서 가져오기(화면은 `macos-screenshot` 아티팩트)
- 미리보기 단위 테스트가 약 10초 걸렸다. 외부 프로그램의 10초 제한에 걸리는 파일이 있는 것으로 보인다(원인 미확인).

## 아직 사람이 확인하지 않은 것

- `macos-screenshot`의 화면과 한글 글꼴(작업 환경에서 내려받을 수 없었다)
- 실제 Mac에서의 사용감: 폴더 선택 창, 끌어다 놓기, Finder에서 연 앱의 권한 창
- 전체 디스크 접근 권한이 없을 때 되돌리기(`~/.Trash` 접근)가 되는지
- macOS에서의 성능 측정

## 다음에 할 만한 것

- **8단계: 비슷한 이미지** — 계획만 있다. [docs/roadmap.md](docs/roadmap.md)
- fclones `--cache`로 다시 스캔 빠르게 하기(메모리와 디스크를 더 쓴다)
- 오래된 `scans/*.falclone` 정리 화면
- 영어 화면
