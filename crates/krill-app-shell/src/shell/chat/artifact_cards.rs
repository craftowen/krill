//! What a bot hands over in its chat, apart from its words: a file, a pull request or a published
//! artifact as its own card (`docs/guide.md`, "MD · 2.0 KB"), opened with one press.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{AnyElement, Context, SharedString, div};
use gpui_component::Sizable as _;
use gpui_kit_assets::IconName;
use krill_app_core::i18n::catalog::{bot_home as home_text, chat_work as work};
use krill_app_core::terminal::path_link::{MarkdownLinkTarget, resolve_markdown_link};
use krill_app_core::ui;
use krill_proto::bots::BotItemLink;

use super::ChatKey;
use super::feed_marks::{self, Artifact};
use super::work_run::{ItemNote, NoteAction};
use crate::shell::{PaneId, Shell};

/// How long a file's size stays current before a card that is drawn reads it again.
const FILE_REFRESH: Duration = Duration::from_secs(30);

/// Sizes kept at once.
const MAX_FILES: usize = 256;

/// What a card knows about its file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileState {
    /// Not read yet, or not readable from here.
    Unknown,
    Size(u64),
    Missing,
}

/// The files shown as cards, by the folder their links start from and what the links say.
#[derive(Debug, Default)]
pub(crate) struct ArtifactFiles(HashMap<(Option<PathBuf>, String), (Instant, FileState)>);

fn read_file_state(target: &str, base: Option<&Path>) -> FileState {
    let path = match resolve_markdown_link(target, base) {
        Some(MarkdownLinkTarget::LocalPath { path, .. }) => path,
        Some(MarkdownLinkTarget::ExternalUrl(_)) => return FileState::Unknown,
        // A link within the folder leads nowhere unless its file is there.
        None => return FileState::Missing,
    };
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => FileState::Size(meta.len()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => FileState::Missing,
        _ => FileState::Unknown,
    }
}

/// How a card names what it opens.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct CardText {
    pub title: String,
    pub kind: String,
}

/// A card's title and what kind of thing it is. A label that only repeats the address gives way
/// to the file's or the pull request's own name.
pub(super) fn card_text(artifact: &Artifact) -> CardText {
    let target = feed_marks::target_of(&artifact.link);
    let label = artifact
        .label
        .trim_matches(|c: char| c.is_whitespace() || "`*_~\"'".contains(c));
    let named = !label.is_empty() && !label.contains("://") && label != target;
    let address = target
        .split_once("://")
        .map_or(target, |(_, rest)| rest)
        .trim_end_matches('/');
    let site = address.split('/').next().unwrap_or(address);
    let (own, kind) = match &artifact.link {
        BotItemLink::Pr(_) => match feed_marks::pull_request(target) {
            Some((repo, number)) => {
                let own = home_text::PR_NUMBER.format(&[("n", number)]);
                let kind = if named {
                    format!("{own} · {repo}")
                } else {
                    repo.to_owned()
                };
                (own, kind)
            }
            None => (address.to_owned(), site.to_owned()),
        },
        BotItemLink::File(_) => {
            // Without the `#L10` a link into a file may end with.
            let path = target.split('#').next().unwrap_or(target);
            let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
            let kind = Path::new(name)
                .extension()
                .and_then(|ext| ext.to_str())
                .map_or_else(
                    || work::ARTIFACT_FILE.get().to_owned(),
                    str::to_ascii_uppercase,
                );
            (decoded(name), kind)
        }
        BotItemLink::Url(_) if feed_marks::is_shared_artifact(target) => (
            work::ARTIFACT_SHARED.get().to_owned(),
            if named {
                format!("{} · {site}", work::ARTIFACT_SHARED.get())
            } else {
                site.to_owned()
            },
        ),
        BotItemLink::Url(_) | BotItemLink::Dispatch(_) => (
            address.to_owned(),
            format!("{} · {site}", work::ARTIFACT_LINK.get()),
        ),
    };
    // A path as the label says less than the file's name with its size.
    let named = named && !(matches!(artifact.link, BotItemLink::File(_)) && label.contains('/'));
    CardText {
        title: if named { label.to_owned() } else { own },
        kind,
    }
}

/// `%20` and the like in a linked file's name.
fn decoded(name: &str) -> String {
    let mut bytes = Vec::with_capacity(name.len());
    let mut rest = name.as_bytes();
    while let Some((&byte, after)) = rest.split_first() {
        let escaped = (byte == b'%')
            .then(|| after.get(..2))
            .flatten()
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        bytes.push(escaped.unwrap_or(byte));
        rest = if escaped.is_some() {
            after.get(2..).unwrap_or_default()
        } else {
            after
        };
    }
    String::from_utf8(bytes).unwrap_or_else(|_| name.to_owned())
}

fn card_icon(link: &BotItemLink) -> IconName {
    match link {
        BotItemLink::Pr(_) => IconName::GitPullRequest,
        BotItemLink::File(path) => {
            let ext = Path::new(path.trim())
                .extension()
                .and_then(|ext| ext.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            match ext.as_str() {
                "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" => IconName::Image,
                "zip" | "tar" | "gz" | "tgz" | "7z" | "dmg" | "pkg" => IconName::Package,
                _ => IconName::FileText,
            }
        }
        BotItemLink::Url(url) if feed_marks::is_shared_artifact(url) => IconName::Share2,
        BotItemLink::Url(_) | BotItemLink::Dispatch(_) => IconName::Globe,
    }
}

impl Shell {
    /// The folder a bot's relative links start from.
    fn artifact_base(&self, pane: PaneId, key: &ChatKey, cx: &gpui::App) -> Option<PathBuf> {
        self.pane_cwd(pane, cx).or_else(|| {
            self.chat_bot(key)
                .and_then(|bot| Self::bot_folder_on(&key.0, bot))
        })
    }

    /// What is known about a linked file, reading it in the background when that is old. The last
    /// answer stands meanwhile, so a card never flickers.
    fn artifact_file(
        &mut self,
        base: Option<&PathBuf>,
        target: &str,
        cx: &mut Context<Self>,
    ) -> FileState {
        let files = &mut self.chat.artifact_files.0;
        let slot = (base.cloned(), target.to_owned());
        let known = files.get(&slot).copied();
        if let Some((at, state)) = known
            && at.elapsed() < FILE_REFRESH
        {
            return state;
        }
        let state = known.map_or(FileState::Unknown, |(_, state)| state);
        if files.len() >= MAX_FILES {
            files.clear();
        }
        files.insert(slot.clone(), (Instant::now(), state));
        cx.spawn(async move |this, cx| {
            let read = slot.clone();
            let next = cx
                .background_executor()
                .spawn(async move { read_file_state(&read.1, read.0.as_deref()) })
                .await;
            this.update(cx, |this, cx| {
                this.chat
                    .artifact_files
                    .0
                    .insert(slot, (Instant::now(), next));
                if next != state {
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        state
    }

    /// The cards of everything one reply hands over, below its own card.
    #[inline(never)]
    pub(super) fn render_reply_artifacts(
        &mut self,
        pane: PaneId,
        key: &ChatKey,
        abs_idx: usize,
        artifacts: &[Artifact],
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if artifacts.is_empty() {
            return None;
        }
        let mut cards = div()
            .debug_selector(|| "chat-artifacts".into())
            .w_full()
            .min_w_0()
            .mt_2()
            .grid()
            .grid_cols(if self.pane_is_compact(pane) { 1 } else { 2 })
            .gap_2();
        for (ix, artifact) in artifacts.iter().enumerate() {
            let scope = format!("{abs_idx}-{ix}");
            cards = cards.child(self.render_artifact_card(pane, key, &scope, artifact, None, cx));
        }
        Some(cards.into_any_element())
    }

    /// Something attached to an item, as a card that also names the item. `None` for what has no
    /// page of its own to open: a worker is on its item's page.
    #[inline(never)]
    pub(super) fn render_linked_card(
        &mut self,
        pane: PaneId,
        row_ix: usize,
        note: &ItemNote,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let NoteAction::Linked(link) = &note.action else {
            return None;
        };
        if matches!(link, BotItemLink::Dispatch(_)) {
            return None;
        }
        let key = self.chat_key(pane)?;
        let scope = format!("note-{row_ix}");
        let tag = note.number.zip(note.item_uid.clone()).map(|(number, uid)| {
            Self::item_tag(pane, &scope, number, &note.title, uid, cx).into_any_element()
        });
        let artifact = Artifact {
            link: link.clone(),
            label: String::new(),
        };
        Some(self.render_artifact_card(pane, &key, &scope, &artifact, tag, cx))
    }

    fn render_artifact_card(
        &mut self,
        pane: PaneId,
        key: &ChatKey,
        scope: &str,
        artifact: &Artifact,
        tag: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let target = feed_marks::target_of(&artifact.link).to_owned();
        let base = self.artifact_base(pane, key, cx);
        // A file on another computer opens through its host; its size is not asked for.
        let file = if matches!(artifact.link, BotItemLink::File(_)) && key.0.is_local() {
            self.artifact_file(base.as_ref(), &target, cx)
        } else {
            FileState::Unknown
        };
        let CardText { title, kind } = card_text(artifact);
        let subtitle = match file {
            FileState::Unknown => kind,
            FileState::Size(bytes) => {
                let size = krill_app_core::artifacts::format_byte_size(Some(bytes));
                format!("{kind} · {size}")
            }
            FileState::Missing => format!("{kind} · {}", work::ARTIFACT_MISSING.get()),
        };
        let missing = file == FileState::Missing;
        let p = ui::palette(cx);
        let host = key.0.clone();
        let id = SharedString::from(format!("chat-artifact-{}-{scope}", pane.get()));
        let tip_id = id.clone();
        let tip = SharedString::from(target.clone());
        let hover = p.accent;
        // The card is a box around two buttons: what it opens and, on an attachment, its item. It
        // must not clip: a clipped grid cell has no height in a list.
        div()
            .debug_selector(|| "chat-artifact-card".into())
            .w_full()
            .min_w_0()
            .rounded(ui::RADIUS_LG)
            .border_1()
            .border_color(p.chat_composer_border())
            .bg(p.chat_composer_surface())
            .flex()
            .items_center()
            .child(
                div()
                    .id(id)
                    .debug_selector(|| "chat-artifact-open".into())
                    .role(gpui::Role::Button)
                    .aria_label(work::ARTIFACT_OPEN.format(&[("name", &title)]))
                    .flex_1()
                    .min_w_0()
                    .p_2()
                    .border_1()
                    .border_color(ui::transparent())
                    .rounded(ui::RADIUS_LG)
                    .flex()
                    .items_center()
                    .gap_2p5()
                    .child(
                        div()
                            .flex_none()
                            .size_8()
                            .rounded(ui::RADIUS_MD)
                            .bg(p.muted)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                gpui_component::Icon::new(card_icon(&artifact.link))
                                    .with_size(ui::ICON_LG)
                                    .text_color(p.muted_foreground),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .debug_selector(|| "chat-artifact-title".into())
                                    .w_full()
                                    .truncate()
                                    .text_size(ui::TEXT_MD)
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(if missing {
                                        p.muted_foreground
                                    } else {
                                        p.foreground
                                    })
                                    .child(title),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .truncate()
                                    .text_size(ui::TEXT_XS)
                                    .text_color(p.muted_foreground)
                                    .child(subtitle),
                            ),
                    )
                    .tooltip(move |window, cx| {
                        ui::tooltip_view(tip_id.clone(), tip.clone(), window, cx)
                    })
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .when(!missing, |d| {
                        d.tab_index(0)
                            .cursor_pointer()
                            .hover(move |d| d.bg(hover))
                            .focus_visible(|d| d.border_color(p.ring))
                            .on_click(cx.listener(move |this, event, _, cx| {
                                this.open_chat_markdown_link(
                                    Some(pane),
                                    host.clone(),
                                    base.as_deref(),
                                    &target,
                                    event,
                                    cx,
                                );
                            }))
                    }),
            )
            .children(tag.map(|tag| div().flex_none().pr_2().child(tag)))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(link: BotItemLink, label: &str) -> (String, String) {
        let CardText { title, kind } = card_text(&Artifact {
            link,
            label: label.to_owned(),
        });
        (title, kind)
    }

    #[test]
    fn a_card_names_what_it_opens_and_says_what_kind_it_is() {
        let text = |a: &str, b: &str| (a.to_owned(), b.to_owned());
        let file = |target: &str| BotItemLink::File(target.to_owned());
        assert_eq!(
            card(file("docs/toss%20guide.md"), "`docs/toss guide.md`"),
            text("toss guide.md", "MD")
        );
        assert_eq!(
            card(file("/tmp/report.PDF#L3"), "**Weekly report**"),
            text("Weekly report", "PDF")
        );
        assert_eq!(card(file("/tmp/100%.txt"), ""), text("100%.txt", "TXT"));

        let pr = || BotItemLink::Pr("https://github.com/acme/shop/pull/485/files".to_owned());
        assert_eq!(card(pr(), ""), text("PR #485", "acme/shop"));
        assert_eq!(
            card(pr(), "Fix the checkout"),
            text("Fix the checkout", "PR #485 · acme/shop")
        );

        let shared = || BotItemLink::Url("https://share.krill.page/a/k3".to_owned());
        assert_eq!(
            card(shared(), "Launch plan"),
            text(
                "Launch plan",
                &format!("{} · share.krill.page", work::ARTIFACT_SHARED.get())
            )
        );
        assert_eq!(
            card(shared(), "https://share.krill.page/a/k3"),
            text(work::ARTIFACT_SHARED.get(), "share.krill.page")
        );
        assert_eq!(
            card(BotItemLink::Url("https://example.com/a/".to_owned()), ""),
            text(
                "example.com/a",
                &format!("{} · example.com", work::ARTIFACT_LINK.get())
            )
        );
    }

    #[test]
    fn a_file_is_measured_and_a_missing_one_is_known() {
        let dir = std::env::temp_dir().join(format!("krill-artifact-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("guide.md"), vec![b'x'; 2_048]).unwrap();
        assert_eq!(
            read_file_state("guide.md", Some(&dir)),
            FileState::Size(2_048)
        );
        let gone = dir.join("gone.md");
        for target in ["gone.md", gone.to_str().unwrap()] {
            assert_eq!(read_file_state(target, Some(&dir)), FileState::Missing);
        }
        assert_eq!(read_file_state("guide.md", None), FileState::Missing);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
