//! Codex TUI(0.172~)는 대화 속 로컬 파일 링크 `[라벨](경로)`의 라벨만 밑줄로 그리고, 마우스 보고를 켠 채
//! 클릭을 직접 받아 자체 사이드바 뷰어로 연다(PDF는 원본 바이트가 글자로 보인다). 화면에는 경로가 없으므로
//! 밑줄 라벨을 세션 대화 기록의 마크다운 링크와 맞춰 실제 경로를 찾고, 찾으면 Krill 뷰어로 연다.
//! 판정하는 동안 클릭을 보류했다가 못 찾으면 Codex에 그대로 넘긴다. 보류·전달 방식은 Orca
//! `terminal-link-pty-mouse-suppression.ts`(MIT)를 참고했다. 코드 차용 없음.

use std::path::PathBuf;
use std::time::Duration;

use gpui::{Context, Modifiers, MouseDownEvent, Pixels, Point};
use krill_app_core::keys;
use krill_app_core::terminal::cell_at;
use krill_app_core::terminal::path_link::{self, MarkdownLinkTarget, PathLink};
use krill_proto::screen::{Cell, Flags};

use super::{PaneId, Shell, terminal_menu};

/// 대화 기록을 못 읽어도 클릭이 이보다 오래 묶이지 않는다.
const GIVE_UP_AFTER_RELEASE: Duration = Duration::from_millis(600);

pub(super) struct PendingClick {
    pane: PaneId,
    host: krill_app_core::hosts::HostId,
    session: Option<krill_proto::SessionId>,
    generation: u64,
    position: Point<Pixels>,
    modifiers: Modifiers,
    released: Option<(Point<Pixels>, Modifiers)>,
}

enum Target {
    File(PathLink),
    Folder(PathBuf),
}

impl Shell {
    /// 마우스 보고를 켠 칸의 밑줄 글자 위 맨 클릭이면 보류하고 대화 기록에서 대상을 찾기 시작한다. 보류했으면 `true`.
    /// 셸에서 직접 띄운 Codex는 칸의 에이전트 종류를 모를 수 있어 종류로 거르지 않는다.
    pub(super) fn defer_agent_link_click(
        &mut self,
        pane: PaneId,
        e: &MouseDownEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        if e.click_count != 1 || e.modifiers.modified() || self.files.agent_click.is_some() {
            return false;
        }
        let Some(l) = self.live.get(&pane).filter(|l| l.pane.modes().mouse()) else {
            return false;
        };
        let screen = l.pane.shown();
        let Some(label) = cell_at(&l.painted, &screen, e.position).and_then(|(column, line)| {
            underlined_label(screen.rows.get(usize::from(line))?, column)
        }) else {
            return false;
        };
        let Some(key) = self.chat_key(pane) else {
            return false;
        };
        let Some(call) = self.workflow_call_for_key(&key) else {
            return false;
        };
        let host = self.layout.host(pane).clone();
        let remote = host.is_remote();
        let cwd = self.pane_cwd(pane, cx);
        self.files.agent_click_generation = self.files.agent_click_generation.wrapping_add(1);
        let generation = self.files.agent_click_generation;
        self.files.agent_click = Some(PendingClick {
            pane,
            host,
            session: self.layout.session(pane),
            generation,
            position: e.position,
            modifiers: e.modifiers,
            released: None,
        });
        let session = key.1;
        cx.spawn(async move |this, cx| {
            let target = cx
                .background_executor()
                .spawn(async move {
                    let snapshot = super::chat::fetch_chat_tail(&call, session)?;
                    let dest = link_destination(
                        snapshot.items.iter().rev().map(|item| item.text.as_str()),
                        &label,
                    )?;
                    resolve(&dest, cwd.as_deref(), remote)
                })
                .await;
            this.update(cx, |this, cx| {
                this.finish_agent_click(generation, target, cx);
            })
            .ok();
        })
        .detach();
        true
    }

    /// 보류 중인 클릭의 놓기. 이 칸의 보류를 처리했으면 `true`(프로그램에 보내지 않는다).
    pub(super) fn release_agent_link_click(
        &mut self,
        pane: PaneId,
        position: Point<Pixels>,
        modifiers: Modifiers,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(pending) = self
            .files
            .agent_click
            .as_mut()
            .filter(|p| p.pane == pane && p.released.is_none())
        else {
            return false;
        };
        pending.released = Some((position, modifiers));
        let generation = pending.generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(GIVE_UP_AFTER_RELEASE).await;
            this.update(cx, |this, cx| this.finish_agent_click(generation, None, cx))
                .ok();
        })
        .detach();
        true
    }

    /// 보류 중에는 끌기·이동을 프로그램에 보내지 않는다.
    pub(super) fn agent_link_click_pending(&self, pane: PaneId) -> bool {
        self.files
            .agent_click
            .as_ref()
            .is_some_and(|p| p.pane == pane)
    }

    fn finish_agent_click(
        &mut self,
        generation: u64,
        target: Option<Target>,
        cx: &mut Context<Self>,
    ) {
        if self
            .files
            .agent_click
            .as_ref()
            .is_none_or(|p| p.generation != generation)
        {
            return;
        }
        let Some(pending) = self.files.agent_click.take() else {
            return;
        };
        if !self.layout.pane_exists(pending.pane)
            || self.layout.host(pending.pane) != &pending.host
            || self.layout.session(pending.pane) != pending.session
        {
            return;
        }
        match target {
            Some(Target::File(link)) => {
                self.activate_terminal_file_on(
                    pending.pane,
                    link,
                    terminal_menu::FileAction::Open,
                    cx,
                );
            }
            Some(Target::Folder(path)) => {
                if !pending.host.is_remote() && self.layout.focused() == Some(pending.pane) {
                    krill_app_core::file_format::reveal_local_path(&path, cx);
                }
            }
            None => {
                self.mouse_input(
                    pending.pane,
                    keys::tui::Mouse::Press(0),
                    pending.position,
                    pending.modifiers,
                    cx,
                );
                if let Some((position, modifiers)) = pending.released {
                    self.mouse_input(
                        pending.pane,
                        keys::tui::Mouse::Release(0),
                        position,
                        modifiers,
                        cx,
                    );
                }
            }
        }
    }
}

fn resolve(dest: &str, cwd: Option<&std::path::Path>, remote: bool) -> Option<Target> {
    let target = if remote {
        path_link::resolve_markdown_link_remote(dest, cwd)
    } else {
        path_link::resolve_markdown_link(dest, cwd)
    }?;
    let MarkdownLinkTarget::LocalPath {
        path, line, column, ..
    } = target
    else {
        return None;
    };
    // ponytail: 원격은 디스크 확인 없이 파일로 연다. 원격 폴더 링크가 문제 되면 remote_fs::stat으로 가른다.
    if !remote && path.is_dir() {
        return Some(Target::Folder(path));
    }
    (remote || path.is_file()).then_some(Target::File(PathLink {
        column: 0,
        cols: 0,
        path,
        line,
        col: column,
    }))
}

/// `column` 칸을 덮는 밑줄 글자 묶음. 2칸 글자의 둘째 칸은 건너뛴다.
// ponytail: 한 행만 본다. 줄바꿈된 라벨은 조각으로 부분 일치를 찾는다(`link_destination`).
fn underlined_label(row: &[Cell], column: u16) -> Option<String> {
    let underlined = |c: &Cell| c.flags.contains(Flags::UNDERLINE);
    let at = usize::from(column);
    if !row.get(at).is_some_and(underlined) {
        return None;
    }
    let start = row
        .get(..at)?
        .iter()
        .rposition(|c| !underlined(c))
        .map_or(0, |i| i + 1);
    let end = row
        .get(at..)?
        .iter()
        .position(|c| !underlined(c))
        .map_or(row.len(), |i| at + i);
    let mut label = String::new();
    for cell in row.get(start..end)? {
        if cell.flags.contains(Flags::SPACER) {
            continue;
        }
        label.push(cell.ch);
        label.extend(&cell.zerowidth);
    }
    let label = normalize(&label);
    (!label.is_empty()).then_some(label)
}

fn normalize(label: &str) -> String {
    label
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace('`', "")
}

/// 최근 글부터 `[label](dest)`를 찾아 `dest`를 돌려준다. 완전 일치가 없으면 라벨 조각을 포함하는 마지막 링크.
fn link_destination<'a>(texts: impl Iterator<Item = &'a str>, label: &str) -> Option<String> {
    let mut partial = None;
    for text in texts {
        for (link_label, dest) in markdown_links(text).into_iter().rev() {
            let link_label = normalize(&link_label);
            if link_label == label {
                return Some(dest);
            }
            if partial.is_none() && label.chars().count() >= 3 && link_label.contains(label) {
                partial = Some(dest);
            }
        }
    }
    partial
}

/// 글 속 인라인 마크다운 링크 `[label](dest)`. `<dest>` 꺾쇠와 `"title"`은 벗긴다. 이미지 `![..]`도 포함한다.
pub(super) fn markdown_links(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(mid) = rest.find("](") {
        let (head, tail) = rest.split_at(mid);
        let tail = tail.get(2..).unwrap_or("");
        let label = head.rfind('[').and_then(|open| head.get(open + 1..));
        let mut depth = 0usize;
        let close = tail.char_indices().find_map(|(i, c)| match c {
            '(' => {
                depth += 1;
                None
            }
            ')' if depth == 0 => Some(i),
            ')' => {
                depth -= 1;
                None
            }
            '\n' => Some(usize::MAX),
            _ => None,
        });
        let Some(close) = close.filter(|&i| i != usize::MAX) else {
            rest = tail;
            continue;
        };
        let raw = tail.get(..close).unwrap_or("").trim();
        rest = tail.get(close + 1..).unwrap_or("");
        let Some(label) = label.filter(|l| !l.contains(']') && !l.contains('\n')) else {
            continue;
        };
        let dest = match raw.strip_prefix('<').and_then(|r| r.split_once('>')) {
            Some((inner, _)) => inner,
            None => match raw.split_once(" \"") {
                Some((before, title)) if title.ends_with('"') => before,
                _ => raw,
            },
        }
        .trim();
        if !dest.is_empty() {
            out.push((label.to_owned(), dest.to_owned()));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(text: &str, underlined: std::ops::Range<usize>) -> Vec<Cell> {
        text.chars()
            .enumerate()
            .map(|(i, ch)| Cell {
                ch,
                flags: if underlined.contains(&i) {
                    Flags::UNDERLINE
                } else {
                    Flags::default()
                },
                ..Cell::default()
            })
            .collect()
    }

    #[test]
    fn underlined_label_takes_the_run_under_the_click() {
        let r = row("• see a.pdf now", 6..11);
        assert_eq!(underlined_label(&r, 8).as_deref(), Some("a.pdf"));
        assert_eq!(underlined_label(&r, 2), None);
        let r = row("현장 사진 67장", 0..9);
        assert_eq!(underlined_label(&r, 3).as_deref(), Some("현장 사진 67장"));
    }

    #[test]
    fn markdown_links_parse_paths_titles_and_angle_brackets() {
        let text = "열기: [a.pdf](/tmp/a.pdf), [`app.py`](/abs/app.py:12 \"title\") \
                    and [b](<./my file.md>) [f(x)](/tmp/f(x).rs) [bad](no close";
        assert_eq!(
            markdown_links(text),
            vec![
                ("a.pdf".to_owned(), "/tmp/a.pdf".to_owned()),
                ("`app.py`".to_owned(), "/abs/app.py:12".to_owned()),
                ("b".to_owned(), "./my file.md".to_owned()),
                ("f(x)".to_owned(), "/tmp/f(x).rs".to_owned()),
            ]
        );
    }

    #[test]
    fn link_destination_prefers_latest_exact_then_partial() {
        let texts = [
            "new: [a.pdf](/new/a.pdf)",
            "old: [a.pdf](/old/a.pdf) [현장 사진 67장](/p/photos)",
        ];
        assert_eq!(
            link_destination(texts.iter().copied(), "a.pdf").as_deref(),
            Some("/new/a.pdf")
        );
        assert_eq!(
            link_destination(texts.iter().copied(), "app.py"),
            None,
            "다른 라벨은 고르지 않는다"
        );
        assert_eq!(
            link_destination(texts.iter().copied(), "사진 67").as_deref(),
            Some("/p/photos"),
            "줄바꿈으로 잘린 라벨 조각"
        );
        assert_eq!(
            link_destination(["[`app.py`](/abs/app.py:3)"].into_iter(), "app.py").as_deref(),
            Some("/abs/app.py:3")
        );
    }

    #[test]
    fn pdf_and_media_open_in_default_app_but_binaries_do_not() {
        use super::super::terminal_menu::opens_in_default_app;
        use std::path::Path;
        assert!(opens_in_default_app(Path::new("/tmp/보고서.PDF")));
        assert!(opens_in_default_app(Path::new("/tmp/clip.mp4")));
        assert!(!opens_in_default_app(Path::new("/tmp/main.rs")));
        assert!(!opens_in_default_app(Path::new("/tmp/photo.png")));
        assert!(!opens_in_default_app(Path::new("/tmp/tool.jar")));
    }

    #[test]
    fn resolve_splits_line_and_requires_existing_local_file() {
        let dir = std::env::temp_dir().join(format!("krill-agent-link-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.pdf");
        std::fs::write(&file, b"%PDF-1.4\n").unwrap();
        match resolve(&format!("{}:7", file.display()), None, false) {
            Some(Target::File(link)) => {
                assert_eq!(link.path, file);
                assert_eq!(link.line, Some(7));
            }
            _ => panic!("file target expected"),
        }
        assert!(matches!(
            resolve("a.pdf", Some(&dir), false),
            Some(Target::File(_))
        ));
        assert!(matches!(
            resolve(dir.to_str().unwrap(), None, false),
            Some(Target::Folder(_))
        ));
        assert!(resolve("/definitely/missing.pdf", None, false).is_none());
        assert!(resolve("https://example.com/a.pdf", None, false).is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// TERM-UI-7: async `finish_agent_click` must target the clicked remote pane's host even
    /// after focus moved to a local pane, and abort cleanly if the pane was rebound or closed.
    #[cfg(unix)]
    #[gpui::test]
    fn finish_agent_click_scopes_to_clicked_pane_host_and_validates_session(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::shell::tests::{open, state_path};
        use krill_app_core::hosts::HostId;
        use krill_proto::SessionId;

        let (view, cx) = open(cx, state_path("term-ui-7-agent-link"));
        let remote = HostId::Remote("studio".into());
        let remote_file = PathBuf::from("/remote/repo/src/lib.rs");

        view.update(cx, |s, cx| {
            let local_pane = s.layout.focused().unwrap();
            s.layout.split(super::super::Axis::Horizontal);
            let remote_pane = s.layout.focused().unwrap();
            s.layout.set_host(remote_pane, remote.clone());
            s.layout.set_session(remote_pane, SessionId(701));
            // Focus moves back to local_pane while async lookup was in flight on remote_pane.
            s.layout.focus(local_pane);
            assert_eq!(s.layout.focused(), Some(local_pane));

            // 1. Stale session: pane rebound to a different session -> abort without opening.
            s.files.agent_click = Some(PendingClick {
                pane: remote_pane,
                host: remote.clone(),
                session: Some(SessionId(700)),
                generation: 1,
                position: gpui::point(gpui::px(0.0), gpui::px(0.0)),
                modifiers: Modifiers::default(),
                released: None,
            });
            s.finish_agent_click(
                1,
                Some(Target::File(PathLink {
                    column: 0,
                    cols: 0,
                    path: remote_file.clone(),
                    line: Some(12),
                    col: None,
                })),
                cx,
            );
            assert!(
                s.layout.files().next().is_none(),
                "mismatched session must abort without opening any file pane"
            );

            // 2. Remote Folder target: must never call local reveal_path or open a file pane.
            s.files.agent_click = Some(PendingClick {
                pane: remote_pane,
                host: remote.clone(),
                session: Some(SessionId(701)),
                generation: 2,
                position: gpui::point(gpui::px(0.0), gpui::px(0.0)),
                modifiers: Modifiers::default(),
                released: None,
            });
            s.finish_agent_click(2, Some(Target::Folder(PathBuf::from("/remote/dir"))), cx);
            assert!(s.layout.files().next().is_none());

            // 3. Valid remote File target while local pane is focused -> opens on remote host,
            //    NOT on the focused local pane's host!
            s.files.agent_click = Some(PendingClick {
                pane: remote_pane,
                host: remote.clone(),
                session: Some(SessionId(701)),
                generation: 3,
                position: gpui::point(gpui::px(0.0), gpui::px(0.0)),
                modifiers: Modifiers::default(),
                released: None,
            });
            s.finish_agent_click(
                3,
                Some(Target::File(PathLink {
                    column: 0,
                    cols: 0,
                    path: remote_file.clone(),
                    line: Some(42),
                    col: None,
                })),
                cx,
            );
            let opened: Vec<_> = s.layout.files().collect();
            assert_eq!(opened.len(), 1);
            assert_eq!(
                s.layout.host(opened[0].0),
                &remote,
                "async remote file link must open on the clicked remote host, not focused local host"
            );
            assert_eq!(opened[0].1, remote_file.as_path());
        });
    }
}
