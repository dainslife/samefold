# Falclone — a GUI for fclones

중복 파일을 나란히 비교하고, 남길 파일을 고른 뒤, 나머지를 **휴지통으로만** 보내는 앱입니다.
검색은 [fclones](https://github.com/pkolaczk/fclones) 0.35.0이 합니다. 주 대상은 macOS이고 Linux에서도 동작합니다.

fclones 제작자가 만든 공식 GUI [fclones-gui](https://github.com/pkolaczk/fclones-gui)는 따로 있습니다. Falclone은 그와 관계없는 비공식 프로젝트입니다.

*Falclone is an unofficial GUI for fclones: compare duplicates side by side, choose what to keep, and move the rest to the Trash. The interface is in Korean.*

![비교 화면](docs/screenshot.png)

## 할 수 있는 것

- 폴더 여러 개를 한 번에 스캔(최소 크기, 숨김 파일 옵션, 단계별 진행, 취소)
- 낭비 용량이 큰 묶음부터 보기, 종류·폴더·이름으로 거르기
- 크기·압축·형식만 다른 비슷한 이미지 찾기. 나은 쪽을 추천하지만 고르는 것은 언제나 직접
- 그림과 글자 미리보기. macOS에서는 HEIC, RAW, PDF도
- 동영상의 한 장면 미리보기. macOS 기능을 쓰고, macOS가 못 읽는 형식과 Linux에서는 [ffmpeg](https://ffmpeg.org)가 설치되어 있으면 씁니다(앱에는 들어 있지 않음)
- 우선 폴더와 수정일로 남길 파일 자동 고르기
- 보내기 전 미리 보기, 기록, 되돌리기
- 결과를 저장하고 이어서 작업하기, fclones가 만든 JSON 보고서 열기
- 묶음 10만 개를 2초 안에 열기 ([측정값](docs/performance.md))

## 안전

- 영구 삭제 기능이 없습니다. 휴지통이 없는 디스크에서는 보내기가 실패하고 파일은 그대로 남습니다.
- 남길 파일을 고른 묶음만 처리하고, 보내기 직전에 남길 파일이 그대로 있는지 확인합니다.
- 스캔 뒤에 크기나 수정일이 달라진 파일은 건너뜁니다.
- 다른 곳에서 만든 보고서는 보내기 직전에 남길 파일과 내용까지 비교합니다.
- 옮긴 뒤 남길 파일이 사라졌으면(같은 폴더가 두 번 연결된 경우) 바로 되돌리고 멈춥니다.
- 시스템 폴더, 홈의 `Library`(iCloud Drive와 `CloudStorage` 포함), 앱·사진 보관함·`.git` 안쪽, 직접 지정한 폴더는 보내지 않습니다.
- 되돌릴 때 원래 자리에 있는 파일을 덮어쓰지 않습니다.

## 설치 (macOS 11 이상)

아직 릴리스가 없습니다. [Actions](https://github.com/dainslife/samefold/actions)의 최근 실행에서
`Falclone-macos-universal`을 내려받아 압축을 풀고 `Falclone.app`을 응용 프로그램 폴더로 옮기세요. fclones는 앱에 들어 있습니다.

서명하지 않은 앱이라 처음에는 macOS가 막습니다. 직접 받은 파일이 맞다면 터미널에서 격리 표시를 지우고 여세요.

```sh
xattr -dr com.apple.quarantine /Applications/Falclone.app
```

읽지 못한 항목이 있거나 되돌리기가 권한 때문에 실패하면
시스템 설정 > 개인정보 보호 및 보안 > **전체 디스크 접근 권한**에서 Falclone을 켜세요.

## 키보드

| 키 | 동작 |
|---|---|
| ↑ ↓ 또는 K J | 이전·다음 묶음 |
| ← → | 파일 이동 |
| 스페이스 | 이 파일 남기기 켜고 끄기 |
| 1–9 | 번호로 남기기 켜고 끄기 |
| 엔터 | 고른 것이 없으면 이 파일을 남기고, 다음 묶음으로 (비슷한 이미지에서는 넘어가기만) |
| X | 이 묶음의 선택 지우기 |
| ⌘F / ⌘O / ⌘S | 찾기 / 열기 / 다른 이름으로 저장 |
| ⌘⌫ | 휴지통으로 보내기 전 미리 보기 |

## 알아 둘 점

- 네트워크 드라이브나 클라우드에만 있는 파일은 비교하면서 내려받을 수 있습니다.
- APFS 복제본은 디스크에서 이미 공간을 함께 쓰므로, 실제로 늘어나는 여유 공간이 표시보다 작을 수 있습니다.
- 용량은 휴지통을 비워야 돌아옵니다. 휴지통을 비우면 되돌릴 수 없습니다.

## 직접 만들기

Rust 1.95 이상이 필요합니다.

```sh
cargo install fclones --version 0.35.0 --locked
cargo run --release
cargo test                 # fclones가 없으면 스캔 테스트 하나는 건너뜁니다
scripts/bundle_macos.sh    # macOS에서 dist/Falclone.app 만들기
```

개발 규칙은 [AGENTS.md](AGENTS.md), 설계 결정은 [docs/decisions.md](docs/decisions.md), 다음 계획은 [docs/roadmap.md](docs/roadmap.md)에 있습니다.

## 라이선스

MIT ([LICENSE](LICENSE)). 함께 배포하는 fclones도 MIT입니다([LICENSE-fclones](LICENSE-fclones), © 2020 Piotr Kołaczkowski).
앱에 들어간 다른 라이브러리의 문구는 `Falclone.app/Contents/Resources/THIRD_PARTY_LICENSES.txt`에 있습니다.
