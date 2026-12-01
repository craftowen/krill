use std::fs;
use std::sync::atomic::{AtomicU32, Ordering};

use super::*;

pub(super) struct TempDir(pub(super) PathBuf);

impl TempDir {
    pub(super) fn new(tag: &str) -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "mk-path-link-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();
        fs::write(dir.join("한글.txt"), "x").unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

/// 한 행. 2칸 글자(한글·전각)는 WIDE + SPACER 두 칸이다.
pub(super) fn row(text: &str) -> Vec<Cell> {
    let mut out = Vec::new();
    for ch in text.chars() {
        let wide = is_cjk_or_hangul(ch) || is_fullwidth_punct(ch);
        out.push(Cell {
            ch,
            flags: if wide { Flags::WIDE } else { Flags::default() },
            ..Cell::default()
        });
        if wide {
            out.push(Cell {
                flags: Flags::SPACER,
                ..Cell::default()
            });
        }
    }
    out
}

fn at(text: &str, column: u16, cwd: &Path) -> Option<PathLink> {
    Cache::default().link_at_with_home(&row(text), column, Some(cwd), Some(cwd))
}

#[test]
fn parses_compiler_grep_and_git_formats() {
    let dir = TempDir::new("formats");
    let file = dir.0.join("src/main.rs");
    // rustc: "  --> src/main.rs:12:5"
    let l = at("  --> src/main.rs:12:5", 8, &dir.0).unwrap();
    assert_eq!(
        l,
        PathLink {
            column: 6,
            cols: 16,
            path: file.clone(),
            line: Some(12),
            col: Some(5),
        }
    );
    // grep -n: "src/main.rs:3:fn main" — 링크는 `:3`까지, 뒤 내용 위는 링크가 아니다.
    let l = at("src/main.rs:3:fn main", 0, &dir.0).unwrap();
    assert_eq!((l.cols, l.line, l.col), (13, Some(3), None));
    assert_eq!(at("src/main.rs:3:fn main", 15, &dir.0), None);
    // git diff: "+++ b/src/main.rs"
    let l = at("+++ b/src/main.rs", 6, &dir.0).unwrap();
    assert_eq!((l.column, l.cols, &l.path), (4, 13, &file));
    // 따옴표·괄호·문장 끝 점은 경로에 넣지 않는다.
    let l = at("error in 'src/main.rs'.", 12, &dir.0).unwrap();
    assert_eq!((l.column, l.cols), (10, 11));
    let l = at("see src/main.rs.", 5, &dir.0).unwrap();
    assert_eq!((l.column, l.cols, l.line), (4, 11, None));
    // 전각 괄호·한글 조사가 바로 이어져도 파일 경로만 정확히 잡는다(#30093).
    let l = at("（src/main.rs:12）", 4, &dir.0).unwrap();
    assert_eq!(
        (l.column, l.cols, &l.path, l.line),
        (2, 14, &file, Some(12))
    );
    let l = at("src/main.rs에서 오류", 2, &dir.0).unwrap();
    assert_eq!((l.column, l.cols, &l.path, l.line), (0, 11, &file, None));
    assert_eq!(at("src/main.rs에서 오류", 12, &dir.0), None);
}

#[test]
fn resolves_relative_to_cwd_absolute_and_home() {
    let dir = TempDir::new("resolve");
    let file = dir.0.join("src/main.rs");
    let abs = format!("{}:7", file.display());
    let l = at(&abs, 1, Path::new("/nonexistent")).unwrap();
    assert_eq!((l.path, l.line), (file.clone(), Some(7)));
    // 상대 경로는 cwd 기준: 다른 cwd에서는 같은 글자가 링크가 아니다.
    assert_eq!(at("src/main.rs", 0, &dir.0).unwrap().path, file);
    assert_eq!(
        at("./src/main.rs", 0, &dir.0).unwrap().path,
        dir.0.join("./src/main.rs")
    );
    assert_eq!(at("src/main.rs", 0, Path::new("/")), None);
    // `~/`는 홈 기준(테스트는 홈을 임시 폴더로 준다).
    assert_eq!(
        at("~/src/main.rs", 3, &dir.0).unwrap().path,
        dir.0.join("src/main.rs")
    );
    // 없는 cwd(아직 모름)면 상대 경로는 링크가 아니다.
    let mut cache = Cache::default();
    assert_eq!(
        cache.link_at_with_home(&row("src/main.rs"), 0, None, None),
        None
    );
}

#[test]
fn ignores_missing_files_directories_and_urls() {
    let dir = TempDir::new("ignore");
    assert_eq!(at("src/nope.rs:1:1", 2, &dir.0), None);
    assert_eq!(at("src", 1, &dir.0), None, "폴더는 파일 링크가 아니다");
    assert_eq!(at("https://example.com/src/main.rs", 10, &dir.0), None);
    assert_eq!(at("file:///etc/hosts", 10, &dir.0), None);
    assert_eq!(
        at("a  src/main.rs", 1, &dir.0),
        None,
        "공백 위는 링크가 아니다"
    );
    assert_eq!(at("src/main.rs", 40, &dir.0), None, "행 밖");
    // 양방향 제어 문자는 경로를 끊는다(위장 방지).
    assert_eq!(at("src/ma\u{202e}in.rs", 1, &dir.0), None);
}

#[test]
fn wide_characters_map_to_cells() {
    let dir = TempDir::new("wide");
    // "보기 한글.txt": '보'(0-1) '기'(2-3) ' '(4) '한'(5-6) '글'(7-8) ".txt"(9-12)
    let text = "보기 한글.txt";
    for column in [5, 6, 8, 12] {
        let l = at(text, column, &dir.0).unwrap();
        assert_eq!((l.column, l.cols), (5, 8), "칸 {column}");
    }
    assert_eq!(at(text, 4, &dir.0), None);
}

#[test]
fn cache_skips_disk_for_same_candidate() {
    let dir = TempDir::new("cache");
    let mut cache = Cache::default();
    let r = row("src/main.rs:1");
    assert!(cache.link_at_with_home(&r, 0, Some(&dir.0), None).is_some());
    // 같은 글자열이면 디스크를 다시 보지 않는다(지운 뒤에도 같은 결과 = 캐시를 탔다).
    fs::remove_file(dir.0.join("src/main.rs")).unwrap();
    assert!(cache.link_at_with_home(&r, 3, Some(&dir.0), None).is_some());
    // 다른 cwd면 다시 본다.
    assert!(
        cache
            .link_at_with_home(&r, 3, Some(Path::new("/")), None)
            .is_none()
    );
    assert!(cache.link_at_with_home(&r, 3, Some(&dir.0), None).is_none());
}

#[test]
fn spaces_and_korean_image_names_keep_the_whole_path() {
    let dir = TempDir::new("spaced-images");
    let name = "KakaoTalk_Photo_2026-10-22 보정 완료.jpeg";
    let file = dir.0.join(name);
    fs::write(&file, "image").unwrap();
    // 파일 이름 일부도 실재할 때 긴 파일 이름 전체를 우선한다.
    fs::write(dir.0.join("완료.jpeg"), "other image").unwrap();
    for text in [
        format!("저장: {name}"),
        format!("저장: [{name}]"),
        format!("저장: `{name}`"),
        format!("저장: \"{name}\""),
        format!("결과: {}", file.display()),
        format!("결과: ~/{name}"),
    ] {
        let cells = row(&text);
        let start = u16::try_from(row(text.split_once(": ").unwrap().0).len() + 2).unwrap();
        let column = u16::try_from(cells.len() - 4).unwrap();
        let link = Cache::default()
            .link_at_with_home(&cells, column, Some(&dir.0), Some(&dir.0))
            .unwrap();
        assert_eq!(link.path, file, "{text}");
        assert!(link.column >= start);
        assert_eq!(link.line, None);
        let inside_space = link.column + 29;
        assert_eq!(
            at(&text, inside_space, &dir.0).unwrap().path,
            file,
            "공백도 경로에 포함: {text}"
        );
        assert_eq!(
            at(&text, 1, &dir.0),
            None,
            "주변 설명은 링크가 아니다: {text}"
        );
    }
}

#[test]
fn quoted_paths_allow_parentheses_and_location_after_spaces() {
    let dir = TempDir::new("quoted");
    let file = dir.0.join("사진 (최종).jpeg");
    fs::write(&file, "image").unwrap();
    for text in [
        "'사진 (최종).jpeg'",
        "`사진 (최종).jpeg`",
        "\"사진 (최종).jpeg\"",
    ] {
        assert_eq!(at(text, 3, &dir.0).unwrap().path, file, "{text}");
    }
    let file = dir.0.join("src/my file.rs");
    fs::write(&file, "code").unwrap();
    let link = at("src/my file.rs:12:3", 10, &dir.0).unwrap();
    assert_eq!(
        (link.path, link.line, link.col, link.cols),
        (file, Some(12), Some(3), 19)
    );
}

#[test]
fn each_location_on_the_same_line_opens_its_own_file() {
    let dir = TempDir::new("two-paths");
    let file = dir.0.join("src/other.rs");
    fs::write(&file, "code").unwrap();
    let text = "src/main.rs:1 src/other.rs:2";
    let mut cache = Cache::default();
    let cells = row(text);
    assert_eq!(
        cache.link_at(&cells, 2, Some(&dir.0)).unwrap().path,
        dir.0.join("src/main.rs")
    );
    let link = cache.link_at(&cells, 20, Some(&dir.0)).unwrap();
    assert_eq!((link.path, link.line), (file, Some(2)));
}

proptest::proptest! {
    #[test]
    fn arbitrary_rows_have_bounded_candidates_and_valid_hit_ranges(
        text in proptest::collection::vec(proptest::char::any(), 0..256),
        column in proptest::prelude::any::<u16>(),
    ) {
        let cells = row(&text.into_iter().collect::<String>());
        let candidates = candidates_at(&cells, column);
        proptest::prop_assert!(candidates.len() <= 64);
        if let Some(link) = Cache::default().link_at_with_home(&cells, column, None, None) {
            proptest::prop_assert!(link.cols > 0);
            proptest::prop_assert!((link.column..link.column.saturating_add(link.cols)).contains(&column));
            proptest::prop_assert!(!link.path.to_string_lossy().chars().any(|c| c.is_control() || is_bidi_control(c)));
        }
    }
}

#[test]
fn url_at_parses_plaintext_http_https_and_trims_punctuation() {
    let r = row("visit (https://example.com:8080/a/b?x=1&y=2#frag).");
    assert_eq!(url_at(&r, 6), None, "여는 괄호 위는 링크가 아니다");
    let expected = UrlLink {
        column: 7,
        cols: 41,
        uri: "https://example.com:8080/a/b?x=1&y=2#frag".into(),
    };
    assert_eq!(url_at(&r, 7), Some(expected.clone()));
    assert_eq!(url_at(&r, 25), Some(expected.clone()));
    assert_eq!(url_at(&r, 47), Some(expected));
    assert_eq!(url_at(&r, 48), None, "닫는 괄호·마침표 위는 링크가 아니다");

    // 짝이 맞는 괄호(위키백과 등)는 유지하고 바깥 닫는 괄호만 잘라낸다.
    let wiki = row("(https://en.wikipedia.org/wiki/Rust_(programming_language))");
    assert_eq!(
        url_at(&wiki, 10),
        Some(UrlLink {
            column: 1,
            cols: 57,
            uri: "https://en.wikipedia.org/wiki/Rust_(programming_language)".into(),
        })
    );

    // http:// 및 한글 2칸 경로/주변 문자.
    let kr = row("링크: http://localhost:3000/문서!");
    assert_eq!(
        url_at(&kr, 10),
        Some(UrlLink {
            column: 6,
            cols: 26,
            uri: "http://localhost:3000/문서".into(),
        })
    );

    // CJK·한글 조사 및 전각 괄호에서 URL을 끊는다(#30213, #30037).
    let local_kr = row("서버 http://localhost:3000에서 열림");
    assert_eq!(
        url_at(&local_kr, 8),
        Some(UrlLink {
            column: 5,
            cols: 21,
            uri: "http://localhost:3000".into(),
        })
    );
    assert_eq!(url_at(&local_kr, 26), None);
    let path_kr = row("PR https://github.com/org/repo/pull/42를 확인");
    assert_eq!(
        url_at(&path_kr, 5),
        Some(UrlLink {
            column: 3,
            cols: 35,
            uri: "https://github.com/org/repo/pull/42".into(),
        })
    );
    let fw = row("（https://example.com/docs）");
    assert_eq!(
        url_at(&fw, 4),
        Some(UrlLink {
            column: 2,
            cols: 24,
            uri: "https://example.com/docs".into(),
        })
    );

    // 안전하지 않은 스킴·중간 접두사·양방향 제어 문자 위장은 거부한다.
    assert_eq!(url_at(&row("javascript:alert(1)"), 2), None);
    assert_eq!(url_at(&row("file:///etc/hosts"), 2), None);
    assert_eq!(url_at(&row("foohttps://example.com"), 10), None);
    assert_eq!(url_at(&row("https://..."), 8), None);
    assert_eq!(
        url_at(&row("https://example.com/\u{202e}gpj.exe"), 10),
        None
    );
}

#[test]
fn url_at_strips_trailing_delimiters_before_particles_and_suffixes() {
    let cases = [
        (
            "새로고침(http://127.0.0.1:8787)하면",
            12,
            9,
            21,
            "http://127.0.0.1:8787",
        ),
        (
            "새로고침(http://127.0.0.1:8787/)하면",
            12,
            9,
            22,
            "http://127.0.0.1:8787/",
        ),
        (
            "참고(https://example.com/문서)하면",
            10,
            5,
            24,
            "https://example.com/문서",
        ),
        (
            "[https://example.com/문서]에서",
            5,
            1,
            24,
            "https://example.com/문서",
        ),
        (
            "(http://127.0.0.1:8787)foo",
            5,
            1,
            21,
            "http://127.0.0.1:8787",
        ),
        (
            "(https://example.com/a/b)foo",
            5,
            1,
            23,
            "https://example.com/a/b",
        ),
        (
            "http://127.0.0.1:8787(로컬)",
            5,
            0,
            21,
            "http://127.0.0.1:8787",
        ),
        (
            "http://127.0.0.1:8787/dashboard(차트)",
            5,
            0,
            31,
            "http://127.0.0.1:8787/dashboard",
        ),
        (
            "http://127.0.0.1:8787,http://127.0.0.1:8788",
            5,
            0,
            21,
            "http://127.0.0.1:8787",
        ),
        (
            "http://127.0.0.1:8787,http://127.0.0.1:8788",
            25,
            22,
            21,
            "http://127.0.0.1:8788",
        ),
        (
            "(https://en.wikipedia.org/wiki/Rust_(programming_language))하면",
            10,
            1,
            57,
            "https://en.wikipedia.org/wiki/Rust_(programming_language)",
        ),
        ("[http://[::1]:8787]하면", 5, 1, 17, "http://[::1]:8787"),
    ];
    for (text, hit_col, expected_col, expected_cols, expected_uri) in cases {
        let r = row(text);
        let link = url_at(&r, hit_col).unwrap_or_else(|| panic!("missing link for {text}"));
        assert_eq!(
            link,
            UrlLink {
                column: expected_col,
                cols: expected_cols,
                uri: expected_uri.into(),
            },
            "{text}"
        );
        let tail_col = expected_col + expected_cols;
        assert_eq!(url_at(&r, tail_col), None, "tail should not match: {text}");
    }
}

#[test]
fn url_at_and_sanitize_support_cursor_and_vscode_remote_links() {
    let cursor_uri = "cursor://vscode-remote/ssh-remote+prod-box/home/dev/krill";
    let cursor_row = row(&format!("open ({cursor_uri})에서"));
    assert_eq!(
        url_at(&cursor_row, 10),
        Some(UrlLink {
            column: 6,
            cols: u16::try_from(cursor_uri.len()).unwrap(),
            uri: cursor_uri.into(),
        })
    );
    assert_eq!(
        sanitize_external_url(&format!("{cursor_uri})에서")),
        Some(cursor_uri.into())
    );

    let vscode_uri = "vscode://vscode-remote/wsl+Ubuntu/workspace/src/main.rs:14:2";
    let vscode_row = row(&format!("see {vscode_uri}."));
    assert_eq!(
        url_at(&vscode_row, 12),
        Some(UrlLink {
            column: 4,
            cols: u16::try_from(vscode_uri.len()).unwrap(),
            uri: vscode_uri.into(),
        })
    );
    assert_eq!(sanitize_external_url(vscode_uri), Some(vscode_uri.into()));

    // Invalid/spoofed cursor & vscode URLs are rejected.
    assert_eq!(url_at(&row("cursor://"), 2), None);
    assert_eq!(url_at(&row("vscode://..."), 4), None);
    assert_eq!(url_at(&row("foocursor://vscode-remote/a"), 10), None);
    assert_eq!(
        url_at(&row("cursor://vscode-remote/\u{202e}evil"), 10),
        None
    );
    assert_eq!(sanitize_external_url("cursor://"), None);
    assert_eq!(sanitize_external_url("vscode://..."), None);
    assert_eq!(
        sanitize_external_url("vscode://vscode-remote/\u{202e}evil"),
        None
    );
}

#[test]
fn input_policy_native_home_lookup_uses_userprofile_on_windows() {
    const CHILD: &str = "KRILL_TEST_NATIVE_LINK_HOME";
    if let Some(home) = std::env::var_os(CHILD) {
        let home = PathBuf::from(home);
        let cells = row("~/src/main.rs");
        assert_eq!(
            Cache::default().link_at(&cells, 2, None).unwrap().path,
            home.join("src/main.rs")
        );
        assert_eq!(
            Cache::default()
                .bounded(&cells, 2, None, 32, &mut 256, None)
                .unwrap()
                .path,
            home.join("src/main.rs")
        );
        return;
    }
    let home = TempDir::new("native-home");
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child.args(["--exact", "terminal::path_link::tests::input_policy_native_home_lookup_uses_userprofile_on_windows", "--nocapture"]).env(CHILD, &home.0);
    if cfg!(windows) {
        child.env_remove("HOME").env("USERPROFILE", &home.0);
    } else {
        child.env("HOME", &home.0).env_remove("USERPROFILE");
    }
    let output = child.output().unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn resolve_markdown_link_handles_file_urls_korean_spaces_anchors_and_security() {
    let dir = TempDir::new("md-link-resolve");
    let gallery = dir
        .0
        .join("Application Support")
        .join("outputs")
        .join("yunjadong-profile-gallery.html");
    let png = dir
        .0
        .join("Application Support")
        .join("outputs")
        .join("01c-balanced-lowkey-depth.png");
    let korean_md = dir.0.join("한글 폴더").join("노트 파일.md");
    let rust_src = dir.0.join("src").join("view.rs");
    let shell_script = dir.0.join("run.sh");
    let mac_command = dir.0.join("evil.command");
    for f in [
        &gallery,
        &png,
        &korean_md,
        &rust_src,
        &shell_script,
        &mac_command,
    ] {
        fs::create_dir_all(f.parent().unwrap()).unwrap();
        fs::write(f, b"ok").unwrap();
    }
    let to_file_url = |p: &Path| {
        gpui::http_client::Url::from_file_path(p)
            .expect("temp path converts to file:// URL")
            .to_string()
    };

    // 1. Percent-encoded file:// URL with `%20` spaces (.html & .png -> system open, safe)
    let gallery_url = to_file_url(&gallery);
    assert_eq!(
        resolve_markdown_link(&gallery_url, None),
        Some(MarkdownLinkTarget::LocalPath {
            path: gallery.clone(),
            line: None,
            column: None,
            dangerous_executable: false,
            text_script: false,
        })
    );
    assert!(prefers_system_open(&gallery));
    assert!(prefers_system_open(&png));
    assert!(prefers_system_open(&dir.0));
    assert!(!prefers_system_open(&korean_md));
    assert!(!prefers_system_open(&rust_src));

    // 2. HTML anchor `#01c` is stripped without being misparsed as a line number
    assert_eq!(
        resolve_markdown_link(&format!("{gallery_url}#01c"), None),
        Some(MarkdownLinkTarget::LocalPath {
            path: gallery.clone(),
            line: None,
            column: None,
            dangerous_executable: false,
            text_script: false,
        })
    );

    // 3. Unencoded spaces inside file:// URL also resolve cleanly
    let raw_space_url = to_file_url(&png).replace("%20", " ");
    assert_eq!(
        resolve_markdown_link(&raw_space_url, None),
        Some(MarkdownLinkTarget::LocalPath {
            path: png.clone(),
            line: None,
            column: None,
            dangerous_executable: false,
            text_script: false,
        })
    );

    // 4. Percent-encoded Korean UTF-8 + `file://localhost/...`
    let encoded_korean = to_file_url(&korean_md).replacen("file:///", "file://localhost/", 1);
    assert_eq!(
        resolve_markdown_link(&encoded_korean, None),
        Some(MarkdownLinkTarget::LocalPath {
            path: korean_md.clone(),
            line: None,
            column: None,
            dangerous_executable: false,
            text_script: false,
        })
    );

    // 5. `#L10-L20` and `#L12C4-L20C8` source line fragments
    let rust_url = format!("{}#L10-L20", to_file_url(&rust_src));
    assert_eq!(
        resolve_markdown_link(&rust_url, None),
        Some(MarkdownLinkTarget::LocalPath {
            path: rust_src.clone(),
            line: Some(10),
            column: None,
            dangerous_executable: false,
            text_script: false,
        })
    );
    let rust_col_url = format!("{}#L12C4-L20C8", to_file_url(&rust_src));
    assert_eq!(
        resolve_markdown_link(&rust_col_url, None),
        Some(MarkdownLinkTarget::LocalPath {
            path: rust_src.clone(),
            line: Some(12),
            column: Some(4),
            dangerous_executable: false,
            text_script: false,
        })
    );

    // 6. Relative path against base_dir and missing relative path rejection
    assert_eq!(
        resolve_markdown_link("src/view.rs#L5", Some(&dir.0)),
        Some(MarkdownLinkTarget::LocalPath {
            path: rust_src.clone(),
            line: Some(5),
            column: None,
            dangerous_executable: false,
            text_script: false,
        })
    );
    assert_eq!(
        resolve_markdown_link("does/not/exist.md", Some(&dir.0)),
        None
    );

    // 7. Executable / script classification
    assert_eq!(
        resolve_markdown_link(&to_file_url(&shell_script), None),
        Some(MarkdownLinkTarget::LocalPath {
            path: shell_script,
            line: None,
            column: None,
            dangerous_executable: true,
            text_script: true,
        })
    );
    assert_eq!(
        resolve_markdown_link(&to_file_url(&mac_command), None),
        Some(MarkdownLinkTarget::LocalPath {
            path: mac_command,
            line: None,
            column: None,
            dangerous_executable: true,
            text_script: false,
        })
    );

    // 8. External URLs still work (http, https, mailto, Korean paths)
    assert_eq!(
        resolve_markdown_link("https://example.com/문서/한글", None),
        Some(MarkdownLinkTarget::ExternalUrl(
            "https://example.com/%EB%AC%B8%EC%84%9C/%ED%95%9C%EA%B8%80".into()
        ))
    );
    assert_eq!(
        resolve_markdown_link("mailto:owen@example.com", None),
        Some(MarkdownLinkTarget::ExternalUrl(
            "mailto:owen@example.com".into()
        ))
    );

    // 9. Security rejections: remote file:// host, NUL, bidi override, javascript:, data:
    assert_eq!(
        resolve_markdown_link("file://evil.example/etc/passwd", None),
        None
    );
    assert_eq!(resolve_markdown_link("file:///tmp/%00evil.txt", None), None);
    assert_eq!(
        resolve_markdown_link("file:///tmp/%E2%80%AEevil.txt", None),
        None
    );
    assert_eq!(resolve_markdown_link("javascript:alert(1)", None), None);
    assert_eq!(
        resolve_markdown_link("data:text/html,<h1>x</h1>", None),
        None
    );
}

#[test]
fn sanitize_external_url_percent_encodes_non_ascii_mailto_and_ide_uris() {
    // Non-special schemes (mailto/vscode/cursor) are NOT percent-encoded by WHATWG url::Url.
    // NSURL requires pure ASCII RFC 3986 percent-encoding, and mixing non-ASCII UTF-8 bytes
    // with NSURL-unsafe ASCII chars like `{` must not produce Latin-1 mojibake.
    let mailto_ko = sanitize_external_url("mailto:user@example.com?subject=한글").unwrap();
    assert!(mailto_ko.is_ascii(), "must be pure ASCII: {mailto_ko}");
    assert_eq!(
        mailto_ko,
        "mailto:user@example.com?subject=%ED%95%9C%EA%B8%80"
    );

    let mailto_mixed = sanitize_external_url("mailto:user@example.com?subject=한글{1}").unwrap();
    assert!(
        mailto_mixed.is_ascii(),
        "must be pure ASCII without mojibake: {mailto_mixed}"
    );
    assert_eq!(
        mailto_mixed,
        "mailto:user@example.com?subject=%ED%95%9C%EA%B8%80%7B1%7D"
    );

    let vscode_ko = sanitize_external_url("vscode://file/Users/owen/문서/{a}.rs").unwrap();
    assert!(vscode_ko.is_ascii(), "must be pure ASCII: {vscode_ko}");
    assert_eq!(
        vscode_ko,
        "vscode://file/Users/owen/%EB%AC%B8%EC%84%9C/%7Ba%7D.rs"
    );
}

#[test]
fn remote_probe_cache_isolates_entries_by_host_id() {
    let mut cache = Cache::default();
    let cwd = Path::new("/workspace");
    let query = PathBuf::from("src/main.rs");
    cache.remote_probes.insert(
        (
            krill_hosts::HostId::Remote("host-a".into()),
            Some(cwd.to_path_buf()),
            "src/main.rs".to_owned(),
        ),
        Some(PathBuf::from("/workspace/src/main.rs")),
    );

    let target_a = krill_hosts::HostTarget::remote("host-a", PathBuf::from("/nonexistent/a.sock"));
    let target_b = krill_hosts::HostTarget::remote("host-b", PathBuf::from("/nonexistent/b.sock"));

    let resolved_a = cache.probe_remote(&target_a, Some(cwd), std::slice::from_ref(&query));
    assert_eq!(
        resolved_a.get("src/main.rs"),
        Some(&PathBuf::from("/workspace/src/main.rs"))
    );

    // Different remote host with the same cwd and path must not inherit host-a's cached hit.
    let resolved_b = cache.probe_remote(&target_b, Some(cwd), std::slice::from_ref(&query));
    assert!(
        resolved_b.is_empty(),
        "host-b must not reuse host-a probe cache: {resolved_b:?}"
    );
}

#[test]
fn bounded_candidates_preserves_punctuation_trimmed_path_under_tight_cap() {
    let cells = row("alpha beta gamma src/main.rs.");
    // Pointer on `src/main.rs.` with tight cap = 2 must still retain the trimmed `src/main.rs` candidate.
    let cands = bounded_candidates(&cells, 20, 2, None);
    assert_eq!(cands.len(), 2);
    assert!(
        cands
            .iter()
            .any(|c| c.chars.iter().collect::<String>() == "src/main.rs"),
        "expected punctuation-trimmed candidate in {cands:?}"
    );
}
