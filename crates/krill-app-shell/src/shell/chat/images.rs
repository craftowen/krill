// Image tiles and viewer adapted from Orca NativeChatImageAttachmentPreview.tsx,
// NativeChatImageAttachments.tsx and PanZoomImageDialog.tsx (MIT).
// Copyright (c) 2026 Lovecast Inc.
//! Chat images: thumbnails in the composer and in sent messages, and the full-size viewer.
//!
//! Pictures are decoded on the background executor into small BGRA frames so a row of 5K
//! screenshots costs kilobytes, not a full decode each. The viewer decodes one picture at a
//! time, capped at [`VIEWER_MAX_SIDE`], and hands its texture back when it closes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement as _, KeyDownEvent, MouseButton,
    ObjectFit, ParentElement as _, Pixels, RenderImage, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _, Window, div, img, px,
};
use gpui_component::IconName;
use gpui_component::Sizable as _;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{Disableable as _, Icon};
use krill_app_core::i18n::catalog::chat as ctext;
use krill_app_core::ui;
use krill_proto::agent_history::{ChatItem, ChatItemKind};

use super::Shell;

/// Composer thumbnail side (Orca `size-14`).
pub(super) const COMPOSER_TILE: Pixels = px(56.);
/// Sent-message thumbnail side (Orca `NativeChatImageTile` `size-20`).
pub(super) const MESSAGE_TILE: Pixels = px(80.);
/// Thumbnails are decoded at twice the largest tile for Retina screens.
const THUMB_SIDE: u32 = 160;
/// The viewer never holds more than this many pixels on a side.
const VIEWER_MAX_SIDE: u32 = 2560;
const MAX_IMAGE_BYTES: u64 = 64 * 1024 * 1024;
/// ponytail: the cache is cleared whole past this; an LRU if long chats re-decode visibly.
const MAX_CACHED_THUMBS: usize = 256;
const MAX_LOCAL_THUMB_RETRIES: u8 = 3;
const LOCAL_THUMB_RETRY_BACKOFF: Duration = Duration::from_secs(2);
const MAX_REMOTE_IMAGE_RETRIES: u8 = 5;

#[derive(Clone, Copy, Debug)]
enum RemoteFetchState {
    Loading,
    Failed {
        at: Instant,
        attempts: u8,
        permanent: bool,
    },
}

fn remote_fetch_backoff(attempts: u8) -> Duration {
    let shift = u32::from(attempts.saturating_sub(1).min(4));
    Duration::from_secs(2u64.saturating_mul(1u64 << shift).min(30))
}

fn is_permanent_remote_image_error(err: &std::io::Error) -> bool {
    if matches!(
        err.kind(),
        std::io::ErrorKind::NotFound
            | std::io::ErrorKind::InvalidInput
            | std::io::ErrorKind::PermissionDenied
            | std::io::ErrorKind::StorageFull
    ) {
        return true;
    }
    let lower = err.to_string().to_ascii_lowercase();
    lower.contains("not a regular file")
        || lower.contains("no such file")
        || lower.contains("too large")
        || lower.contains("size limit")
}

#[cfg(test)]
pub(super) type RemoteImageFetcher = Arc<
    dyn Fn(
            &krill_app_core::hosts::HostTarget,
            &krill_app_core::hosts::HostId,
            &Path,
        ) -> std::io::Result<PathBuf>
        + Send
        + Sync,
>;

#[derive(Clone)]
pub(super) enum Loaded {
    Loading,
    Ready(Arc<RenderImage>),
    Failed,
}

pub(super) struct ImageViewer {
    pub paths: Vec<PathBuf>,
    pub numbers: Vec<usize>,
    pub index: usize,
    pub image: Loaded,
    focus: Option<gpui::FocusHandle>,
    /// Scale over the fitted picture (Orca `usePanZoomViewport`); 1 is fitted.
    pub zoom: f32,
    pub pan: gpui::Point<Pixels>,
    /// Where the last drag move was, while the picture is being dragged.
    drag: Option<gpui::Point<Pixels>>,
    copied_at: Option<std::time::Instant>,
}

/// Orca `IMAGE_VIEWER_ZOOM_STEP`.
const ZOOM_STEP: f32 = 1.25;
const MIN_ZOOM: f32 = 0.25;
const MAX_ZOOM: f32 = 8.;

impl ImageViewer {
    fn fitted(&self) -> bool {
        (self.zoom - 1.).abs() < f32::EPSILON && self.pan == gpui::Point::default()
    }

    fn zoom_by(&mut self, factor: f32) {
        self.zoom = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        if (self.zoom - 1.).abs() < 0.01 {
            self.zoom = 1.;
        }
    }

    fn fit(&mut self) {
        self.zoom = 1.;
        self.pan = gpui::Point::default();
    }
}

/// PNG bytes of the picture at `path` for the clipboard (Orca `copyImageAsPng`).
fn png_bytes(path: &Path) -> Option<Vec<u8>> {
    if std::fs::metadata(path).ok()?.len() > MAX_IMAGE_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some(bytes);
    }
    let picture = image::load_from_memory(&bytes).ok()?;
    let mut out = std::io::Cursor::new(Vec::new());
    picture.write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some(out.into_inner())
}

#[derive(Default)]
pub(crate) struct ChatImages {
    thumbs: HashMap<PathBuf, Loaded>,
    thumb_failed: HashMap<PathBuf, (Instant, u8)>,
    remote_previews: HashMap<PathBuf, PathBuf>,
    remote_fetches: HashMap<(krill_app_core::hosts::HostId, PathBuf), RemoteFetchState>,
    pub(super) viewer: Option<ImageViewer>,
    #[cfg(test)]
    pub(super) remote_fetcher: Option<RemoteImageFetcher>,
}

impl ChatImages {
    pub(super) fn register_remote_preview(&mut self, remote: PathBuf, local: PathBuf) {
        if self.remote_previews.len() >= MAX_CACHED_THUMBS
            && !self.remote_previews.contains_key(&remote)
        {
            self.remote_previews.clear();
        }
        self.remote_previews.insert(remote, local);
    }

    /// Clears transient remote image download failures for `host` (e.g. after reconnect or
    /// `poll_failed` recovery) so previously failing `#1` chips automatically retry.
    pub(super) fn clear_transient_remote_failures(&mut self, host: &krill_app_core::hosts::HostId) {
        self.remote_fetches.retain(|(h, _), state| {
            if h != host {
                return true;
            }
            !matches!(
                state,
                RemoteFetchState::Failed {
                    permanent: false,
                    ..
                }
            )
        });
    }

    pub(super) fn resolve_remote_preview(&self, remote: &Path) -> Option<&Path> {
        if let Some(local) = self.remote_previews.get(remote) {
            return Some(local.as_path());
        }
        let raw = remote.to_str()?;
        let alt = if let Some(rest) = raw.strip_prefix("/private/") {
            format!("/{rest}")
        } else if raw.starts_with("/tmp/") || raw.starts_with("/var/") {
            format!("/private{raw}")
        } else {
            return None;
        };
        self.remote_previews
            .get(Path::new(&alt))
            .map(PathBuf::as_path)
    }
}

#[cfg(all(test, unix))]
impl ChatImages {
    pub(super) fn thumbs_for_test(&self, path: &Path) -> Option<&Loaded> {
        self.thumbs.get(path)
    }
}

/// One previewable image discovered across messages in a chat view (Orca #47457).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ChatLightboxImage {
    pub abs_idx: usize,
    pub slot_idx: usize,
    pub path: PathBuf,
    pub number: usize,
}

/// Pure bounded index step for lightbox navigation (returns `None` at bounds).
pub(super) fn step_image_index(current: usize, count: usize, by: isize) -> Option<usize> {
    if count <= 1 {
        return None;
    }
    current.checked_add_signed(by).filter(|&to| to < count)
}

fn extract_markdown_image_target(raw_inner: &str) -> &str {
    let trimmed = raw_inner.trim();
    if let Some(after_lt) = trimmed.strip_prefix('<')
        && let Some((inside, _)) = after_lt.split_once('>')
    {
        return inside.trim();
    }
    // Strip optional trailing Markdown image title (`"title"` or `'title'`) while preserving
    // unencoded spaces inside local/file:// paths.
    for quote in ['"', '\''] {
        if let Some((before_close, after_close)) = trimmed.rsplit_once(quote)
            && !before_close.is_empty()
            && after_close.trim().is_empty()
            && let Some((before_open, _)) = before_close.rsplit_once(quote)
            && !before_open.is_empty()
            && before_open
                .chars()
                .next_back()
                .is_some_and(char::is_whitespace)
        {
            return before_open.trim();
        }
    }
    trimmed.trim_matches(|c| matches!(c, '<' | '>' | '"' | '\''))
}

/// Extracts local previewable Markdown image paths (`![alt](path)`), excluding remote URLs and
/// GitHub user-attachment links (Orca #47457).
pub(super) fn markdown_local_image_paths(text: &str) -> Vec<PathBuf> {
    use krill_app_core::terminal::path_link::{
        MarkdownLinkTarget, decode_file_url, resolve_markdown_link,
    };
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(bang) = rest.find("![") {
        let after_bang = rest.get(bang + 2..).unwrap_or("");
        let Some(close_bracket) = after_bang.find("](") else {
            rest = after_bang;
            continue;
        };
        let after_paren = after_bang.get(close_bracket + 2..).unwrap_or("");
        let Some(close_paren) = after_paren.find(')') else {
            break;
        };
        let target = extract_markdown_image_target(after_paren.get(..close_paren).unwrap_or(""));
        let lower = target.to_ascii_lowercase();
        let is_remote_url = lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("data:")
            || lower.contains("github.com/user-attachments/");
        if !target.is_empty() && !is_remote_url {
            let resolved_path = if lower.starts_with("file://") {
                decode_file_url(target, false).map(|(p, _, _)| p)
            } else {
                match resolve_markdown_link(target, None) {
                    Some(MarkdownLinkTarget::LocalPath { path, .. }) => Some(path),
                    _ => Some(PathBuf::from(target)),
                }
            };
            if let Some(path) = resolved_path
                && path.is_absolute()
                && !path
                    .as_os_str()
                    .to_string_lossy()
                    .chars()
                    .any(char::is_control)
            {
                out.push(path);
            }
        }
        rest = after_paren.get(close_paren + 1..).unwrap_or("");
    }
    out
}

/// Collects all previewable images currently present across messages in a chat log in order.
pub(super) fn collect_chat_lightbox_images(
    base_index: usize,
    items: &[Arc<ChatItem>],
    is_remote: bool,
    mut resolve_remote: impl FnMut(&Path) -> Option<PathBuf>,
) -> Vec<ChatLightboxImage> {
    let mut gallery = Vec::new();
    for (rel_idx, item) in items.iter().enumerate() {
        let abs_idx = base_index.saturating_add(rel_idx);
        match item.kind {
            ChatItemKind::User => {
                let raw_paths = item_image_paths(item);
                let nums = image_numbers(&item.text, raw_paths.len());
                for (slot_idx, raw_path) in raw_paths.into_iter().enumerate() {
                    let resolved = if is_remote {
                        resolve_remote(&raw_path)
                    } else {
                        Some(raw_path)
                    };
                    if let Some(path) = resolved {
                        let number = nums.get(slot_idx).copied().unwrap_or(slot_idx + 1);
                        gallery.push(ChatLightboxImage {
                            abs_idx,
                            slot_idx,
                            path,
                            number,
                        });
                    }
                }
            }
            ChatItemKind::Assistant if !is_remote => {
                for (slot_idx, path) in markdown_local_image_paths(&item.text)
                    .into_iter()
                    .enumerate()
                {
                    gallery.push(ChatLightboxImage {
                        abs_idx,
                        slot_idx,
                        path,
                        number: 0,
                    });
                }
            }
            _ => {}
        }
    }
    gallery
}

/// Image paths krilld attached to a user prompt (one per line of `file_path`), then the ones still
/// inside its text ([`lift_attached_images`]).
pub(super) fn item_image_paths(item: &ChatItem) -> Vec<PathBuf> {
    if item.kind != ChatItemKind::User {
        return Vec::new();
    }
    let mut paths: Vec<PathBuf> = item
        .file_path
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(PathBuf::from)
        .collect();
    let text = super::work_run::unwrap_claude_pasted_content(&item.text);
    if let Some((lifted, _)) = lift_attached_images(&text) {
        for path in lifted {
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
    }
    paths
}

/// Whether `path` is a picture Krill saved from the clipboard (`save_clipboard_image`), so it can
/// only be an attachment and never something the user wrote about.
fn is_pasted_image(path: &str) -> bool {
    let mut parts = path.rsplit(['/', '\\']);
    parts
        .next()
        .is_some_and(|name| name.starts_with("clipboard-"))
        && parts.next() == Some("krill-paste")
}

/// Takes the attachments out of a prompt's words: krilld lifts only the paths ahead of a prompt
/// into `file_path`, so a path behind a reply quote, or a picture pasted mid-sentence, stays in
/// the text and would read as a temp path under its own thumbnail. `None` when there is none.
pub(super) fn lift_attached_images(text: &str) -> Option<(Vec<PathBuf>, String)> {
    let words = super::selection_quote::typed_words(text);
    let quote = text.get(..text.len().saturating_sub(words.len()))?;
    let (mut paths, rest) = super::extract_leading_local_image_paths(words);
    let mut ranges = Vec::new();
    if rest.contains("krill-paste") {
        let mut at = 0;
        while let Some(tail) = rest.get(at..).filter(|tail| !tail.is_empty()) {
            let start = at + (tail.len() - tail.trim_start().len());
            let token = rest.get(start..).unwrap_or_default();
            at = match super::parse_leading_path_token(token) {
                Some((path, after)) if is_pasted_image(&path) => {
                    paths.push(PathBuf::from(path));
                    let end = rest.len() - after.len();
                    ranges.push(start..end);
                    end
                }
                _ => start + token.find(char::is_whitespace).unwrap_or(token.len()),
            };
        }
    }
    if paths.is_empty() {
        return None;
    }
    let words = super::strip_ranges_cleanly(&rest, &ranges);
    Some((paths, format!("{quote}{words}")))
}

/// The numbers the agent gave a prompt's images (`[Image #3]`), so a tile's badge matches the
/// prompt text. Without a marker for every image they count from 1, as a draft does.
pub(super) fn image_numbers(text: &str, count: usize) -> Vec<usize> {
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("[Image #") {
        let after = rest.get(at + "[Image #".len()..).unwrap_or("");
        let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
        if after
            .get(digits.len()..)
            .is_some_and(|tail| tail.starts_with(']'))
            && let Ok(n) = digits.parse::<usize>()
            && !found.contains(&n)
        {
            found.push(n);
        }
        rest = after;
    }
    if found.len() == count {
        found
    } else {
        (1..=count).collect()
    }
}

fn decode(path: &Path, max_side: u32, square: bool) -> Option<RenderImage> {
    use image::ImageDecoder as _;
    let file = std::fs::File::open(path).ok()?;
    if file.metadata().ok()?.len() > MAX_IMAGE_BYTES {
        return None;
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(32_768);
    limits.max_image_height = Some(32_768);
    limits.max_alloc = Some(512 * 1024 * 1024);
    let mut reader = image::ImageReader::new(std::io::BufReader::new(file))
        .with_guessed_format()
        .ok()?;
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut picture = image::DynamicImage::from_decoder(decoder).ok()?;
    picture.apply_orientation(orientation);
    let filter = image::imageops::FilterType::Triangle;
    let picture = if square {
        // Orca draws thumbnails `object-cover`: fill the square, crop the overflow.
        picture.resize_to_fill(max_side, max_side, filter)
    } else if picture.width() > max_side || picture.height() > max_side {
        picture.resize(max_side, max_side, filter)
    } else {
        picture
    };
    let mut rgba = picture.to_rgba8();
    // gpui keeps frames in BGRA.
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Some(RenderImage::new(vec![image::Frame::new(rgba)]))
}

/// One square image tile: the picture filling the box, an image icon while it loads, and an
/// optional `#n` badge in the bottom-left corner (Orca `ImageNumberBadge`).
pub(super) fn image_tile(
    id: SharedString,
    loaded: &Loaded,
    side: Pixels,
    number: Option<usize>,
    p: &ui::Palette,
) -> gpui::Stateful<gpui::Div> {
    let inner = div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .overflow_hidden()
        .rounded(ui::RADIUS_MD)
        .border_1()
        .border_color(p.border)
        .bg(p.background)
        .hover(|s| s.border_color(p.ring))
        .child(match loaded {
            // `overflow_hidden` clips to the box, not to its rounded corners.
            Loaded::Ready(image) => img(image.clone())
                .size_full()
                .rounded(ui::RADIUS_MD - px(1.))
                .object_fit(ObjectFit::Cover)
                .into_any_element(),
            Loaded::Loading | Loaded::Failed => Icon::default()
                .data(ui::icons::IMAGE_SVG)
                .size(px(ui::ICON_MD))
                .text_color(p.muted_foreground)
                .into_any_element(),
        });
    div()
        .id(id)
        .relative()
        .flex_none()
        .size(side)
        .cursor_pointer()
        .child(inner)
        .when_some(number, |d, n| {
            d.child(
                div()
                    .absolute()
                    .bottom(px(2.))
                    .left(px(2.))
                    .rounded_full()
                    .bg(p.background.opacity(0.85))
                    .px_1()
                    .text_size(ui::TEXT_2XS)
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(p.foreground)
                    .child(format!("#{n}")),
            )
        })
}

impl Shell {
    /// The thumbnail for `path`, starting its decode the first time it is asked for.
    /// Transient decode failures (e.g. a file still being written) retry with a short backoff.
    pub(super) fn chat_thumbnail(&mut self, path: &Path, cx: &mut Context<Self>) -> Loaded {
        if let Some(loaded) = self.chat.images.thumbs.get(path) {
            let can_retry = matches!(loaded, Loaded::Failed)
                && self
                    .chat
                    .images
                    .thumb_failed
                    .get(path)
                    .is_some_and(|(at, attempts)| {
                        *attempts < MAX_LOCAL_THUMB_RETRIES
                            && at.elapsed() >= LOCAL_THUMB_RETRY_BACKOFF
                    });
            if !can_retry {
                return loaded.clone();
            }
        }
        if self.chat.images.thumbs.len() >= MAX_CACHED_THUMBS {
            for (_, loaded) in self.chat.images.thumbs.drain() {
                if let Loaded::Ready(image) = loaded {
                    cx.drop_image(image, None);
                }
            }
            self.chat.images.thumb_failed.clear();
        }
        self.chat
            .images
            .thumbs
            .insert(path.to_path_buf(), Loaded::Loading);
        let owned = path.to_path_buf();
        cx.spawn(async move |this, cx| {
            let read = owned.clone();
            let decoded = cx
                .background_executor()
                .spawn(async move { decode(&read, THUMB_SIDE, true) })
                .await;
            this.update(cx, |this, cx| {
                let loaded = if let Some(image) = decoded {
                    this.chat.images.thumb_failed.remove(&owned);
                    Loaded::Ready(Arc::new(image))
                } else {
                    let attempts = this
                        .chat
                        .images
                        .thumb_failed
                        .get(&owned)
                        .map_or(0, |(_, n)| *n)
                        .saturating_add(1);
                    this.chat
                        .images
                        .thumb_failed
                        .insert(owned.clone(), (Instant::now(), attempts));
                    Loaded::Failed
                };
                if let Some(Loaded::Ready(old)) = this.chat.images.thumbs.insert(owned, loaded) {
                    cx.drop_image(old, None);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        Loaded::Loading
    }

    /// Resolves a remote chat image path to a locally cached preview, fetching it lazily via
    /// `RemoteFs` if it was not uploaded during this app session (e.g. after restart or attached
    /// from another device/local host). Transient network failures retry with bounded backoff.
    pub(super) fn resolve_or_fetch_remote_chat_image(
        &mut self,
        host: &krill_app_core::hosts::HostId,
        remote_path: &Path,
        cx: &mut Context<Self>,
    ) -> Option<PathBuf> {
        if let Some(local) = self.chat.images.resolve_remote_preview(remote_path) {
            return Some(local.to_path_buf());
        }
        let fetch_key = (host.clone(), remote_path.to_path_buf());
        let prev_attempts = match self.chat.images.remote_fetches.get(&fetch_key).copied() {
            Some(
                RemoteFetchState::Loading
                | RemoteFetchState::Failed {
                    permanent: true, ..
                },
            ) => return None,
            Some(RemoteFetchState::Failed {
                at,
                attempts,
                permanent: false,
            }) => {
                if attempts >= MAX_REMOTE_IMAGE_RETRIES
                    || at.elapsed() < remote_fetch_backoff(attempts)
                {
                    return None;
                }
                attempts
            }
            None => 0,
        };
        let Some(target) = self.target_for_host(host) else {
            let attempts = prev_attempts.saturating_add(1);
            self.chat.images.remote_fetches.insert(
                fetch_key,
                RemoteFetchState::Failed {
                    at: Instant::now(),
                    attempts,
                    permanent: false,
                },
            );
            return None;
        };
        if self.chat.images.remote_fetches.len() >= MAX_CACHED_THUMBS
            && !self.chat.images.remote_fetches.contains_key(&fetch_key)
        {
            self.chat
                .images
                .remote_fetches
                .retain(|_, s| matches!(s, RemoteFetchState::Loading));
        }
        self.chat
            .images
            .remote_fetches
            .insert(fetch_key.clone(), RemoteFetchState::Loading);
        let host_owned = host.clone();
        let path_owned = remote_path.to_path_buf();
        #[cfg(test)]
        let custom_fetcher = self.chat.images.remote_fetcher.clone();
        cx.spawn(async move |this, cx| {
            let host_for_io = host_owned.clone();
            let path_for_io = path_owned.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    #[cfg(test)]
                    if let Some(fetcher) = custom_fetcher {
                        return fetcher(&target, &host_for_io, &path_for_io);
                    }
                    krill_app_core::remote_fs::stage_to_local_cache(
                        &target,
                        &host_for_io,
                        &path_for_io,
                        MAX_IMAGE_BYTES,
                    )
                    .map(|(local, _)| local)
                })
                .await;
            let retry_after = this
                .update(cx, |this, cx| match result {
                    Ok(local) => {
                        this.chat.images.remote_fetches.remove(&fetch_key);
                        this.chat
                            .images
                            .register_remote_preview(path_owned.clone(), local.clone());
                        if matches!(this.chat.images.thumbs.get(&local), Some(Loaded::Failed)) {
                            this.chat.images.thumbs.remove(&local);
                        }
                        this.chat.images.thumb_failed.remove(&local);
                        cx.notify();
                        None
                    }
                    Err(err) => {
                        let permanent = is_permanent_remote_image_error(&err);
                        let attempts = prev_attempts.saturating_add(1);
                        let file_name = path_owned
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        tracing::warn!(
                            host = %host_owned,
                            file = %file_name,
                            kind = ?err.kind(),
                            attempts,
                            permanent,
                            "remote chat image preview fetch failed"
                        );
                        this.chat.images.remote_fetches.insert(
                            fetch_key,
                            RemoteFetchState::Failed {
                                at: Instant::now(),
                                attempts,
                                permanent,
                            },
                        );
                        cx.notify();
                        (!permanent && attempts < MAX_REMOTE_IMAGE_RETRIES)
                            .then(|| remote_fetch_backoff(attempts))
                    }
                })
                .ok()
                .flatten();
            if let Some(delay) = retry_after {
                cx.background_executor().timer(delay).await;
                this.update(cx, |_, cx| cx.notify()).ok();
            }
        })
        .detach();
        None
    }

    /// A row of message image tiles that open the viewer (Orca `NativeChatImageAttachments`:
    /// `mb-2 flex flex-wrap gap-1.5`, 80 px tiles). Each slot holds a locally readable path or
    /// `None` for an unknown remote image, which stays an icon and does not open.
    ///
    /// When `gallery` is supplied (`#47457`), ←/→ in the lightbox step across all images in the
    /// chat transcript, starting at the clicked tile's position in that gallery.
    pub(super) fn chat_message_images(
        &mut self,
        id_prefix: &str,
        paths: &[Option<PathBuf>],
        numbers: &[usize],
        gallery: Option<&(Vec<PathBuf>, Vec<usize>)>,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        self.chat_message_images_inner(id_prefix, None, paths, numbers, gallery, cx)
    }

    /// Same as [`Self::chat_message_images`], tied to a rendered message `(key, abs_idx)` so
    /// opening the lightbox positions accurately by `(abs_idx, slot_idx)` even if duplicate image
    /// paths appear across messages (Orca #47457).
    pub(super) fn chat_message_images_for_item(
        &mut self,
        id_prefix: &str,
        gallery_source: Option<(&super::ChatKey, usize)>,
        paths: &[Option<PathBuf>],
        numbers: &[usize],
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        self.chat_message_images_inner(id_prefix, gallery_source, paths, numbers, None, cx)
    }

    fn chat_message_images_inner(
        &mut self,
        id_prefix: &str,
        gallery_source: Option<(&super::ChatKey, usize)>,
        paths: &[Option<PathBuf>],
        numbers: &[usize],
        gallery: Option<&(Vec<PathBuf>, Vec<usize>)>,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        if paths.is_empty() {
            return None;
        }
        let p = ui::palette(cx);
        let mut viewer_paths = Vec::new();
        let mut viewer_numbers = Vec::new();
        let mut viewer_indices = Vec::with_capacity(paths.len());
        for (index, path) in paths.iter().enumerate() {
            if let Some(path) = path {
                viewer_indices.push(Some(viewer_paths.len()));
                viewer_paths.push(path.clone());
                if let Some(number) = numbers.get(index).copied() {
                    viewer_numbers.push(number);
                }
            } else {
                viewer_indices.push(None);
            }
        }
        let gallery_origin = gallery_source.map(|(k, abs_idx)| (k.clone(), abs_idx));
        let mut row = div().flex().flex_wrap().gap_1p5();
        for (index, path) in paths.iter().enumerate() {
            let loaded = match path {
                Some(path) => self.chat_thumbnail(path, cx),
                None => Loaded::Failed,
            };
            let number = numbers.get(index).copied();
            let label = number.map_or_else(
                || ctext::IMAGE_VIEW.get().to_owned(),
                |n| ctext::IMAGE_NUMBER.format(&[("number", &n.to_string())]),
            );
            let (open_paths, open_numbers, open_index) =
                match (path, viewer_indices.get(index).copied().flatten()) {
                    (Some(clicked_path), Some(local_idx)) => {
                        if let Some((all_paths, all_numbers)) = gallery
                            && all_paths.len() > viewer_paths.len()
                            && let Some(global_idx) =
                                all_paths.iter().position(|p| p == clicked_path)
                        {
                            (all_paths.clone(), all_numbers.clone(), Some(global_idx))
                        } else {
                            (
                                viewer_paths.clone(),
                                viewer_numbers.clone(),
                                Some(local_idx),
                            )
                        }
                    }
                    _ => (viewer_paths.clone(), viewer_numbers.clone(), None),
                };
            let origin = gallery_origin.clone();
            let tile = image_tile(
                SharedString::from(format!("{id_prefix}-image-{index}")),
                &loaded,
                MESSAGE_TILE,
                number,
                p,
            )
            .debug_selector(move || format!("chat-message-image-{index}"))
            .tooltip(move |window, cx| {
                gpui_component::tooltip::Tooltip::new(label.clone()).build(window, cx)
            })
            .when_some(open_index, |tile, viewer_idx| {
                tile.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some((chat_key, abs_idx)) = origin.as_ref() {
                            this.open_chat_message_image_viewer(
                                chat_key,
                                *abs_idx,
                                index,
                                open_paths.clone(),
                                open_numbers.clone(),
                                viewer_idx,
                                window,
                                cx,
                            );
                        } else {
                            this.open_chat_image_viewer(
                                open_paths.clone(),
                                open_numbers.clone(),
                                viewer_idx,
                                window,
                                cx,
                            );
                        }
                    }))
            });
            row = row.child(tile);
        }
        Some(row)
    }

    /// Captures all previewable images currently rendered across messages in `key` and opens
    /// the lightbox positioned at `(abs_idx, slot_idx)` (Orca #47457).
    #[expect(
        clippy::too_many_arguments,
        reason = "needs chat key, clicked slot coordinates, fallback single-message list, and GPUI handles"
    )]
    pub(super) fn open_chat_message_image_viewer(
        &mut self,
        key: &super::ChatKey,
        abs_idx: usize,
        slot_idx: usize,
        fallback_paths: Vec<PathBuf>,
        fallback_numbers: Vec<usize>,
        fallback_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_remote = key.0.is_remote();
        let gallery = self.chat.logs.get(key).map(|log| {
            collect_chat_lightbox_images(log.base_index, &log.items, is_remote, |remote| {
                self.chat
                    .images
                    .resolve_remote_preview(remote)
                    .map(Path::to_path_buf)
            })
        });
        if let Some(gallery) = gallery
            && let Some(pos) = gallery
                .iter()
                .position(|entry| entry.abs_idx == abs_idx && entry.slot_idx == slot_idx)
        {
            let mut paths: Vec<PathBuf> = gallery.iter().map(|e| e.path.clone()).collect();
            let mut numbers: Vec<usize> = gallery.iter().map(|e| e.number).collect();
            if let Some(pending) = self.chat.pending_prompts.get(key) {
                for entry in pending {
                    let mut n = 0usize;
                    for att in &entry.attachments {
                        if att.is_image {
                            n += 1;
                            paths.push(att.preview_path().to_path_buf());
                            numbers.push(n);
                        }
                    }
                }
            }
            self.open_chat_image_viewer(paths, numbers, pos, window, cx);
            return;
        }
        self.open_chat_image_viewer(fallback_paths, fallback_numbers, fallback_index, window, cx);
    }

    pub(super) fn open_chat_image_viewer(
        &mut self,
        paths: Vec<PathBuf>,
        numbers: Vec<usize>,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if index >= paths.len() {
            return;
        }
        self.close_chat_image_viewer(window, cx);
        self.chat.images.viewer = Some(ImageViewer {
            paths,
            numbers,
            index,
            image: Loaded::Loading,
            focus: None,
            zoom: 1.,
            pan: gpui::Point::default(),
            drag: None,
            copied_at: None,
        });
        self.load_chat_viewer_image(cx);
        cx.notify();
    }

    fn load_chat_viewer_image(&mut self, cx: &mut Context<Self>) {
        let Some(viewer) = self.chat.images.viewer.as_mut() else {
            return;
        };
        let Some(path) = viewer.paths.get(viewer.index).cloned() else {
            return;
        };
        let index = viewer.index;
        viewer.image = Loaded::Loading;
        cx.spawn(async move |this, cx| {
            let read = path.clone();
            let decoded = cx
                .background_executor()
                .spawn(async move { decode(&read, VIEWER_MAX_SIDE, false) })
                .await;
            this.update(cx, |this, cx| {
                // Only the picture still on show; a stepped-past or closed one is dropped.
                if let Some(viewer) = this.chat.images.viewer.as_mut()
                    && viewer.index == index
                    && viewer.paths.get(index) == Some(&path)
                    && matches!(viewer.image, Loaded::Loading)
                {
                    viewer.image =
                        decoded.map_or(Loaded::Failed, |image| Loaded::Ready(Arc::new(image)));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Previous (`-1`) or next (`1`) image in the viewer's captured gallery.
    pub(super) fn step_chat_image_viewer(
        &mut self,
        by: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(viewer) = self.chat.images.viewer.as_mut() else {
            return;
        };
        let Some(to) = step_image_index(viewer.index, viewer.paths.len(), by) else {
            return;
        };
        if let Loaded::Ready(image) = std::mem::replace(&mut viewer.image, Loaded::Loading) {
            cx.drop_image(image, Some(window));
        }
        viewer.index = to;
        viewer.copied_at = None;
        viewer.fit();
        self.load_chat_viewer_image(cx);
        cx.notify();
    }

    /// Orca's Copy as PNG: the picture on show, as PNG, on the clipboard.
    fn copy_chat_image_png(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self
            .chat
            .images
            .viewer
            .as_ref()
            .and_then(|v| v.paths.get(v.index).cloned())
        else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let bytes = cx
                .background_executor()
                .spawn(async move { png_bytes(&path) })
                .await;
            let stamped = this
                .update(cx, |this, cx| {
                    let bytes = bytes?;
                    cx.write_to_clipboard(gpui::ClipboardItem::new_image(
                        &gpui::Image::from_bytes(gpui::ImageFormat::Png, bytes),
                    ));
                    let stamped = std::time::Instant::now();
                    if let Some(viewer) = this.chat.images.viewer.as_mut() {
                        viewer.copied_at = Some(stamped);
                    }
                    cx.notify();
                    Some(stamped)
                })
                .ok()
                .flatten();
            if let Some(stamped) = stamped {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(1500))
                    .await;
                this.update(cx, |this, cx| {
                    if let Some(viewer) = this.chat.images.viewer.as_mut()
                        && viewer.copied_at == Some(stamped)
                    {
                        viewer.copied_at = None;
                        cx.notify();
                    }
                })
                .ok();
            }
        })
        .detach();
    }

    pub(in crate::shell) fn has_chat_image_viewer(&self) -> bool {
        self.chat.images.viewer.is_some()
    }

    pub(in crate::shell) fn close_chat_image_viewer(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(viewer) = self.chat.images.viewer.take() else {
            return;
        };
        if let Loaded::Ready(image) = viewer.image {
            cx.drop_image(image, Some(window));
        }
        // Restore keyboard focus to the active chat composer or shell after lightbox closes (CHAT-36).
        let restored = self
            .layout
            .focused()
            .filter(|&pane| self.is_pane_chat_view(pane, cx))
            .and_then(|pane| self.chat_key(pane))
            .and_then(|key| self.chat.inputs.get(&key).map(|(input, _)| input.clone()));
        if let Some(input) = restored {
            input.update(cx, |state, cx| state.focus(window, cx));
        } else {
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    /// The full-size viewer over the window (Orca `PanZoomImageDialog`): the picture fitted with
    /// 96 px clear of the edges, its name top-left, previous / next and close top-right.
    /// Esc or a click outside the picture closes it; ← → step through the message's images.
    pub(crate) fn render_chat_image_viewer(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let viewer = self.chat.images.viewer.as_mut()?;
        let focus = viewer
            .focus
            .get_or_insert_with(|| cx.focus_handle())
            .clone();
        if !focus.contains_focused(window, cx) {
            window.focus(&focus, cx);
        }
        let p = ui::palette(cx);
        let count = viewer.paths.len();
        let index = viewer.index;
        let file_name = viewer
            .paths
            .get(index)
            .and_then(|path| path.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty());
        let title = viewer
            .numbers
            .get(index)
            .copied()
            .filter(|&n| n > 0)
            .map_or_else(
                || file_name.clone().unwrap_or_default(),
                |n| ctext::IMAGE_NUMBER.format(&[("number", &n.to_string())]),
            );
        let failed_label = file_name.as_deref().map_or_else(
            || ctext::IMAGE_PREVIEW_UNAVAILABLE.get().to_owned(),
            |name| ctext::IMAGE_LOAD_FAILED_NAMED.format(&[("name", name)]),
        );
        let viewport = window.viewport_size();
        // The picture fits 96px clear of the edges; zoomed, it is sized and placed by hand.
        let area = gpui::size(
            (viewport.width - px(192.)).max(px(1.)),
            (viewport.height - px(192.)).max(px(1.)),
        );
        let fitted = viewer.fitted();
        let (zoom, pan) = (viewer.zoom, viewer.pan);
        let grab = |el: gpui::Img| {
            el.debug_selector(|| "chat-image-viewer-picture".into())
                .id("chat-image-viewer-picture")
                .cursor_grab()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, e: &gpui::MouseDownEvent, _, cx| {
                        if let Some(viewer) = this.chat.images.viewer.as_mut() {
                            viewer.drag = Some(e.position);
                        }
                        cx.stop_propagation();
                    }),
                )
        };
        let picture = match &viewer.image {
            Loaded::Ready(image) if fitted => grab(img(image.clone()))
                .size_full()
                .object_fit(ObjectFit::ScaleDown)
                .into_any_element(),
            Loaded::Ready(image) => {
                let size = image.size(0);
                // Decoded sides are capped at `VIEWER_MAX_SIDE`, so they fit in f32 exactly.
                let side = |v: i32| f32::from(u16::try_from(v.max(1)).unwrap_or(u16::MAX));
                let (w, h) = (side(size.width.0), side(size.height.0));
                let fit = (f32::from(area.width) / w)
                    .min(f32::from(area.height) / h)
                    .min(1.);
                let (dw, dh) = (w * fit * zoom, h * fit * zoom);
                grab(img(image.clone()))
                    .absolute()
                    .left(px((f32::from(area.width) - dw) / 2.) + pan.x)
                    .top(px((f32::from(area.height) - dh) / 2.) + pan.y)
                    .w(px(dw))
                    .h(px(dh))
                    .into_any_element()
            }
            Loaded::Loading => div()
                .id("chat-image-viewer-loading")
                .debug_selector(|| "chat-image-viewer-status-card".into())
                .bg(p.popover)
                .border_1()
                .border_color(p.border)
                .rounded(ui::RADIUS_MD)
                .px_3()
                .py_2()
                .shadow_lg()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    Icon::default()
                        .data(ui::icons::IMAGE_SVG)
                        .size(px(ui::ICON_LG))
                        .text_color(p.popover_foreground),
                )
                .into_any_element(),
            Loaded::Failed => div()
                .id("chat-image-viewer-failed")
                .debug_selector(|| "chat-image-viewer-status-card".into())
                .bg(p.popover)
                .border_1()
                .border_color(p.border)
                .rounded(ui::RADIUS_MD)
                .px_3()
                .py_2()
                .shadow_lg()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .flex()
                .items_center()
                .gap_2()
                .text_size(ui::TEXT_SM)
                .text_color(p.popover_foreground)
                .child(
                    Icon::default()
                        .data(ui::icons::IMAGE_SVG)
                        .size(px(ui::ICON_MD))
                        .text_color(p.muted_foreground),
                )
                .child(failed_label)
                .into_any_element(),
        };
        let tool = |id: &'static str, icon: IconName, label: &'static str| {
            Button::new(id)
                .debug_selector(move || id.into())
                .ghost()
                .small()
                .icon(icon)
                .tooltip(label)
                .accessibility_label(label)
        };
        let stepping = count > 1;
        let ready = matches!(viewer.image, Loaded::Ready(_));
        let copied = viewer
            .copied_at
            .is_some_and(|at| at.elapsed() < std::time::Duration::from_millis(1500));
        let toolbar = div()
            .absolute()
            .top(px(48.))
            .left(ui::SPACE_3)
            .right(ui::SPACE_3)
            .flex()
            .items_start()
            .gap_3()
            .child(
                div()
                    .id("chat-image-viewer-title")
                    .debug_selector(|| "chat-image-viewer-title".into())
                    .min_w_0()
                    .truncate()
                    .rounded(ui::RADIUS_MD)
                    .border_1()
                    .border_color(p.border)
                    .bg(p.background)
                    .px_2()
                    .py_1()
                    .text_size(ui::TEXT_SM)
                    .text_color(p.foreground)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(title.clone()),
            )
            .child(
                div()
                    .id("chat-image-viewer-tools")
                    .ml_auto()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_0p5()
                    .rounded(ui::RADIUS_MD)
                    .border_1()
                    .border_color(p.border)
                    .bg(p.background)
                    .p_0p5()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .when(stepping, |d| {
                        d.child(
                            tool(
                                "chat-image-viewer-previous",
                                IconName::ChevronLeft,
                                ctext::IMAGE_PREVIOUS.get(),
                            )
                            .disabled(index == 0)
                            .on_click(cx.listener(
                                |this, _, window, cx| this.step_chat_image_viewer(-1, window, cx),
                            )),
                        )
                        .child(
                            div()
                                .id("chat-image-viewer-counter")
                                .debug_selector(|| "chat-image-viewer-counter".into())
                                .flex_none()
                                .px_1()
                                .font_family(ui::FONT_MONO)
                                .text_size(ui::TEXT_XS)
                                .text_color(p.muted_foreground)
                                .child(format!("{} / {}", index + 1, count)),
                        )
                        .child(
                            tool(
                                "chat-image-viewer-next",
                                IconName::ChevronRight,
                                ctext::IMAGE_NEXT.get(),
                            )
                            .disabled(index + 1 >= count)
                            .on_click(cx.listener(
                                |this, _, window, cx| this.step_chat_image_viewer(1, window, cx),
                            )),
                        )
                        .child(div().mx_0p5().h_4().w(px(1.)).bg(p.border))
                    })
                    .child(
                        tool(
                            "chat-image-viewer-zoom-out",
                            IconName::Minus,
                            ctext::IMAGE_ZOOM_OUT.get(),
                        )
                        .icon(gpui_kit_assets::IconName::ZoomOut)
                        .disabled(!ready || zoom <= MIN_ZOOM)
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(viewer) = this.chat.images.viewer.as_mut() {
                                viewer.zoom_by(1. / ZOOM_STEP);
                            }
                            cx.notify();
                        })),
                    )
                    .child(
                        tool(
                            "chat-image-viewer-zoom-in",
                            IconName::Plus,
                            ctext::IMAGE_ZOOM_IN.get(),
                        )
                        .icon(gpui_kit_assets::IconName::ZoomIn)
                        .disabled(!ready || zoom >= MAX_ZOOM)
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(viewer) = this.chat.images.viewer.as_mut() {
                                viewer.zoom_by(ZOOM_STEP);
                            }
                            cx.notify();
                        })),
                    )
                    .child(
                        tool(
                            "chat-image-viewer-fit",
                            IconName::Maximize,
                            ctext::IMAGE_FIT.get(),
                        )
                        .disabled(!ready || fitted)
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(viewer) = this.chat.images.viewer.as_mut() {
                                viewer.fit();
                            }
                            cx.notify();
                        })),
                    )
                    .child(
                        tool(
                            "chat-image-viewer-copy",
                            if copied {
                                IconName::Check
                            } else {
                                IconName::Copy
                            },
                            if copied {
                                ctext::IMAGE_COPIED_PNG.get()
                            } else {
                                ctext::IMAGE_COPY_PNG.get()
                            },
                        )
                        .disabled(!ready)
                        .on_click(cx.listener(|this, _, _, cx| this.copy_chat_image_png(cx))),
                    )
                    .child(
                        tool(
                            "chat-image-viewer-close",
                            IconName::Close,
                            ctext::IMAGE_CLOSE.get(),
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.close_chat_image_viewer(window, cx);
                        })),
                    ),
            );
        let surface = div()
            .id("chat-image-viewer")
            .debug_selector(|| "chat-image-viewer".into())
            .role(gpui::Role::Dialog)
            .aria_label(title)
            .relative()
            .size_full()
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                let m = e.keystroke.modifiers;
                if m.alt || m.platform || m.control {
                    return;
                }
                match e.keystroke.key.as_str() {
                    "escape" => this.close_chat_image_viewer(window, cx),
                    "left" => this.step_chat_image_viewer(-1, window, cx),
                    "right" => this.step_chat_image_viewer(1, window, cx),
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.close_chat_image_viewer(window, cx)),
            )
            .on_mouse_move(cx.listener(|this, e: &gpui::MouseMoveEvent, _, cx| {
                let Some(viewer) = this.chat.images.viewer.as_mut() else {
                    return;
                };
                if let Some(last) = viewer.drag {
                    if e.pressed_button != Some(MouseButton::Left) {
                        viewer.drag = None;
                        return;
                    }
                    viewer.pan += e.position - last;
                    viewer.drag = Some(e.position);
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    if let Some(viewer) = this.chat.images.viewer.as_mut() {
                        viewer.drag = None;
                    }
                }),
            )
            // Orca: a pinch (ctrl + wheel) zooms; scrolling pans a zoomed picture.
            .on_scroll_wheel(cx.listener(|this, e: &gpui::ScrollWheelEvent, window, cx| {
                let Some(viewer) = this.chat.images.viewer.as_mut() else {
                    return;
                };
                let delta = e.delta.pixel_delta(window.line_height());
                if e.modifiers.control {
                    viewer.zoom_by((-f32::from(delta.y) / 150.).exp2());
                } else if !viewer.fitted() {
                    viewer.pan += delta;
                } else {
                    return;
                }
                cx.notify();
            }))
            .child(
                div()
                    .absolute()
                    .top(px(96.))
                    .bottom(px(96.))
                    .left(px(96.))
                    .right(px(96.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(picture),
            )
            .child(toolbar);
        Some(
            ui::modal_backdrop(viewport, ui::modal_focus_scope(surface, &focus)).into_any_element(),
        )
    }
}
