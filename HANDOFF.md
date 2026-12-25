# HANDOFF

2026-12-25 기준. MVP 1~7단계 구현이 끝났다.

## 구조

- `scan.rs` fclones 실행·진행·취소 → `report.rs` JSON 스트리밍 → `db.rs` SQLite(`.samefold`)
- `rules.rs` 자동 고르기, `safety.rs` 보호와 직전 확인, `cleanup.rs` 계획·실행·되돌리기, `trash.rs` 휴지통, `history.rs` 기록
- `ui/` 화면. 부품은 `Action`을 돌려주고 `ui/mod.rs`의 `App`이 처리한다. 오래 걸리는 일은 `jobs.rs`.
- `tests/ui.rs`는 창 없이 앱을 조작한다. 글꼴에 없는 글자를 쓰면 실패한다.

## 아직 사람이 확인하지 않은 것

- 실제 Mac에서의 사용감: 폴더 선택 창, 끌어다 놓기, Finder에서 연 앱의 권한 창
- 전체 디스크 접근 권한이 없을 때 되돌리기(`~/.Trash` 접근)가 되는지
- macOS에서의 성능 측정

## 다음에 할 만한 것

- fclones `--cache`로 다시 스캔 빠르게 하기(메모리와 디스크를 더 쓴다)
- 오래된 `scans/*.samefold` 정리 화면
- 영어 화면
