//! egui 기본 글꼴에는 한글이 없으므로 시스템 글꼴을 뒤에 붙인다.
//! 파일을 메모리에 복사하지 않고 매핑해서 쓴다.

use std::fs::File;
use std::sync::Arc;

use eframe::egui::{Context, FontData, FontDefinitions, FontFamily};

/// (경로, 글꼴 모음에서의 번호). 있는 것을 모두 차례대로 대체 글꼴로 쓴다.
#[cfg(target_os = "macos")]
const CANDIDATES: &[(&str, u32)] = &[
    ("/System/Library/Fonts/AppleSDGothicNeo.ttc", 0),
    ("/System/Library/Fonts/Hiragino Sans GB.ttc", 0),
    ("/System/Library/Fonts/Supplemental/Arial Unicode.ttf", 0),
];
#[cfg(not(target_os = "macos"))]
const CANDIDATES: &[(&str, u32)] = &[
    ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", 1),
    ("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc", 1),
    (
        "/usr/share/fonts/google-noto-sans-cjk-fonts/NotoSansCJK-Regular.ttc",
        1,
    ),
    ("/usr/share/fonts/truetype/nanum/NanumGothic.ttf", 0),
];

pub fn definitions() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    for (path, index) in CANDIDATES {
        let Ok(file) = File::open(path) else { continue };
        // SAFETY: 시스템 글꼴 파일은 실행 중에 바뀌지 않는다고 본다.
        let Ok(map) = (unsafe { memmap2::Mmap::map(&file) }) else {
            continue;
        };
        let data = FontData::from_blob(Arc::new(map), *index);
        fonts.font_data.insert((*path).to_owned(), Arc::new(data));
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            fonts
                .families
                .entry(family)
                .or_default()
                .push((*path).to_owned());
        }
    }
    fonts
}

pub fn install(ctx: &Context) {
    ctx.set_fonts(definitions());
}
