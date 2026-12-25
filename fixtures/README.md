# fixtures

fclones 0.35.0을 실제로 실행해 얻은 출력입니다(2026-12-25, Linux x86_64). 작업 폴더 경로만 `/data`로 바꿨습니다.

| 파일 | 명령 |
|---|---|
| `fclones-0.35.0.json` | `fclones --progress=true group --hidden -A -f json -o demo.json -- demo` |
| `fclones-0.35.0.progress.txt` | 위 명령의 stderr(터미널이 아닌 파일로 받음) |
| `fclones-0.35.0.empty.json` | 중복이 없을 때의 보고서 |
| `fclones-0.35.0.missing-path.txt` | 없는 폴더를 넘겼을 때의 stderr(종료 코드 1, 보고서 없음) |

`clip.mp4`는 ffmpeg로 만든 시험 영상입니다(640×360 H.264, 검은 화면 1초 뒤 빨간 화면 2초).

`fclones-0.35.0.json`에는 일부러 까다로운 이름을 넣었습니다: 줄바꿈, 역슬래시, 따옴표, 이모지, NFD로 풀린 한글, UTF-8이 아닌 바이트.
