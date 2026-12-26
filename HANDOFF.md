# HANDOFF

2026-12-25 기준. MVP 1~7단계와 8단계(비슷한 이미지)를 구현했다. 앱 이름은 Falclone이고 저장소 이름만 `samefold`다.

## 구조

- 같은 파일: `scan.rs` fclones 실행·진행·취소 → `report.rs` JSON 스트리밍 → `db.rs` SQLite(`.falclone`)
- 비슷한 이미지: `similar.rs` 폴더 훑기 → 지문(`similar.sqlite`에 저장) → 묶기 → 같은 `db.rs`(`Kind::Similar`). `photo.rs` 해상도·EXIF·추천
- `rules.rs` 자동 고르기(같은 파일만), `safety.rs` 보호와 직전 확인, `cleanup.rs` 계획·실행·되돌리기, `trash.rs` 휴지통, `history.rs` 기록
- `ui/` 화면. 부품은 `Action`을 돌려주고 `ui/mod.rs`의 `App`이 처리한다. 오래 걸리는 일은 `jobs.rs`.
- `previews.rs` 미리보기: image 크레이트 → 글자 → macOS 기능(`format::mac_tool`이 정한 형식만) → 동영상이면 ffmpeg(설치되어 있을 때만)
- `tests/ui.rs`는 창 없이 앱을 조작한다. 글꼴에 없는 글자를 쓰면 실패한다.
- `tests/cleanup.rs`의 `code_that_can_destroy_files_is_only_where_we_know_it`은 파일을 지우거나 덮어쓰는 코드가 늘면 실패한다.

## 코드 리뷰 (2026-12-25 ~ 26)

기능 하나가 끝날 때마다 새 컨텍스트에서 리뷰한다(AGENTS.md). 브랜치 전체를 리뷰하고 고치기를 되풀이해 60건 남짓을 고쳤다. 큰 것:

- Linux에서 다른 디스크의 파일을 복사한 뒤 원본을 지울 수 있던 문제 → 휴지통 직접 구현, 이름 바꾸기만
- 느린 프레임에 키가 몰리면 보지 못한 묶음에서 파일을 고르던 문제
- 디스크가 빠졌을 때 옮긴 파일을 "보내지 못함"으로 적거나, 남은 파일을 "없음"으로 적던 문제
- UI 테스트가 실제 휴지통을 쓸 수 있던 문제 → `App::new`에 휴지통을 꼭 넘겨야 한다

macOS에서는 휴지통 목록을 찾아볼 수 없다(`Trash::can_locate`). 옮긴 직후 앱이 꺼진 파일은 Finder에서 되돌려야 한다.

## 사용자가 정할 것

- 완전히 같은 파일에서 엔터가 "이 파일을 남기고 다음"인 것이 편한지, 비슷한 이미지처럼 넘어가기만 하는 쪽이 나은지
- 비손실 형식을 해상도보다 앞세우는 추천 순서. 작은 PNG가 큰 JPEG를 이긴다(지금은 화면에 알리기만 한다)
- `main` 병합, 첫 릴리스, 서명과 공증(Apple 개발자 계정이 필요함)

## Mac에서 직접 봐야 하는 것

- `macos-screenshot` 아티팩트의 화면과 한글 글꼴(작업 환경에서 내려받을 수 없었다)
- 폴더 선택 창, 끌어다 놓기, Finder에서 연 앱의 권한 창
- 전체 디스크 접근 권한이 없을 때 되돌리기(`~/.Trash` 접근)가 되는지
- 실제 사진으로 비슷한 이미지의 오탐과 누락: 연속 촬영, 화면 갈무리, 문서 스캔, 카메라 RAW
- 네트워크 드라이브: 휴지통이 없을 때 실패하고 파일이 남는지

## 다음에 할 만한 것

- 9단계 비슷한 영상과 회전한 사진: [docs/roadmap.md](docs/roadmap.md)
- fclones `--cache`로 다시 스캔 빠르게 하기(메모리와 디스크를 더 쓴다)
- 오래된 `scans/*.falclone`과 `similar.sqlite`의 없어진 파일 정리
- 영어 화면
