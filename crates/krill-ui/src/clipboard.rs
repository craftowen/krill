//! Shared clipboard image sniffing, safe temp-file staging, and pasteboard classification.

use std::borrow::Cow;
use std::io;
use std::path::{Path, PathBuf};

/// Maximum accepted clipboard image payload size (64 MiB) to bound memory and UI stall risk.
pub const MAX_CLIPBOARD_IMAGE_BYTES: usize = 64 * 1024 * 1024;

/// Inspects clipboard image magic bytes before falling back to the declared format extension
/// (`#27345`, `#26739`). Prevents tools like `CleanShot` X (which publish JPEG bytes under
/// `public.png`) from being saved with a mismatched `.png` extension.
#[must_use]
pub fn sniff_clipboard_image_extension(bytes: &[u8], declared: gpui::ImageFormat) -> &'static str {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "png"
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        "jpg"
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        "gif"
    } else if bytes.get(..4) == Some(b"RIFF".as_slice())
        && bytes.get(8..12) == Some(b"WEBP".as_slice())
    {
        "webp"
    } else if bytes.starts_with(b"BM") {
        "bmp"
    } else if bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*") {
        "tiff"
    } else {
        declared.extension()
    }
}

/// Saves a clipboard [`gpui::Image`] under `$TMPDIR/krill-paste/clipboard-<hash>.<ext>` with
/// owner-only permissions (`0700` directory, `0600` file on Unix), sniffing actual magic bytes
/// and converting macOS TIFF screenshots to PNG when supported.
pub fn save_clipboard_image(img: &gpui::Image) -> io::Result<PathBuf> {
    if img.bytes.is_empty() || img.bytes.len() > MAX_CLIPBOARD_IMAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "clipboard image size out of bounds",
        ));
    }
    let dir = std::env::temp_dir().join("krill-paste");
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).ok();
    }
    let sniffed_ext = sniff_clipboard_image_extension(&img.bytes, img.format);
    let (ext, payload): (&str, Cow<'_, [u8]>) =
        if sniffed_ext == "tiff" || img.format == gpui::ImageFormat::Tiff {
            if let Some(png) = crate::platform::tiff_to_png(&img.bytes) {
                ("png", Cow::Owned(png))
            } else {
                (sniffed_ext, Cow::Borrowed(img.bytes.as_slice()))
            }
        } else {
            (sniffed_ext, Cow::Borrowed(img.bytes.as_slice()))
        };
    let filename = format!("clipboard-{:016x}.{ext}", img.id);
    let path = dir.join(filename);
    krill_proto::os::write_atomic_0600(&path, &payload)?;
    Ok(path)
}

/// Augments a GPUI clipboard item from the macOS `NSPasteboard` when GPUI skipped image entries
/// alongside dead screenshot paths, blank text, or lower-priority text representations.
///
/// Callers should gate this behind `#[cfg(not(test))]` so unit tests never read the host OS
/// pasteboard.
#[must_use]
pub fn augment_clipboard_item_from_pasteboard(
    item: Option<gpui::ClipboardItem>,
) -> Option<gpui::ClipboardItem> {
    if let Some(ref existing) = item {
        let has_image = existing
            .entries()
            .iter()
            .any(|e| matches!(e, gpui::ClipboardEntry::Image(img) if !img.bytes.is_empty()));
        if has_image {
            return item;
        }
        let has_dead_paths = existing.entries().iter().any(|e| {
            matches!(
                e,
                gpui::ClipboardEntry::ExternalPaths(p)
                    if !p.paths().is_empty() && p.paths().iter().all(|path| !path.exists())
            )
        });
        let has_only_blank_text = existing.text().is_some_and(|t| t.trim().is_empty());
        let prefer_over_text = has_dead_paths || has_only_blank_text;
        if let Some((fmt, bytes)) = crate::platform::read_pasteboard_image(prefer_over_text) {
            let img = gpui::Image::from_bytes(fmt, bytes);
            if has_dead_paths {
                let mut entries = existing.entries().to_vec();
                entries.push(gpui::ClipboardEntry::Image(img));
                return Some(gpui::ClipboardItem { entries });
            }
            return Some(gpui::ClipboardItem::new_image(&img));
        }
        return item;
    }
    let (fmt, bytes) = crate::platform::read_pasteboard_image(true)?;
    let img = gpui::Image::from_bytes(fmt, bytes);
    Some(gpui::ClipboardItem::new_image(&img))
}

/// Returns `true` when `path` carries a recognized image filename extension.
#[must_use]
pub fn is_image_path(path: &Path) -> bool {
    use krill_proto::os::ffi::OsStrExt as _;
    krill_term::paste::is_image_path(path.as_os_str().as_bytes())
}

/// Returns `true` when `path` is safe to attach (no control bytes, non-empty filename, not a dir).
#[must_use]
pub fn is_valid_attachment_path(path: &Path) -> bool {
    use krill_proto::os::ffi::OsStrExt as _;
    let raw_bytes = path.as_os_str().as_bytes();
    if raw_bytes.is_empty() || raw_bytes.iter().any(|&b| b < 0x20 || b == 0x7f) {
        return false;
    }
    if std::fs::metadata(path).is_ok_and(|meta| meta.is_dir()) {
        return false;
    }
    let display_name: String = path
        .file_name()
        .map_or_else(
            || path.to_string_lossy().into_owned(),
            |name| name.to_string_lossy().into_owned(),
        )
        .chars()
        .filter(|ch| !ch.is_control())
        .collect();
    !display_name.is_empty()
}

/// Result of inspecting a clipboard item for attachment paste handling in text composers.
#[derive(Debug)]
pub enum ClipboardAttachment {
    /// Copied local file path(s) from Finder/Explorer (`ClipboardEntry::ExternalPaths`).
    Paths(Vec<PathBuf>),
    /// Clipboard image payload (`ClipboardEntry::Image`) ready to save to `$TMPDIR/krill-paste`.
    Image(gpui::Image),
    /// Existing non-attachable external path (e.g. a copied folder with Finder icon TIFF):
    /// swallow paste without falling through to the icon TIFF.
    Ignored,
    /// Normal text or empty clipboard: let the text input perform its default paste.
    NotAttachment,
}

/// Classifies whether `item` should be intercepted as file/image attachment(s) or left to the
/// text input for ordinary text paste. Matches `classify_chat_clipboard_item` precedence:
/// 1. Valid `ExternalPaths` (preferring existing regular files over Finder's icon TIFF, while
///    skipping dead screenshot temp paths so real `Image` bytes still attach — `#28245`).
/// 2. Usable plain text (ignoring blank strings when an image is also present).
/// 3. Valid `ClipboardEntry::Image` within [`MAX_CLIPBOARD_IMAGE_BYTES`].
#[must_use]
pub fn classify_clipboard_attachment(item: &gpui::ClipboardItem) -> ClipboardAttachment {
    let has_valid_image = item.entries().iter().any(|entry| {
        matches!(
            entry,
            gpui::ClipboardEntry::Image(img)
                if !img.bytes.is_empty() && img.bytes.len() <= MAX_CLIPBOARD_IMAGE_BYTES
        )
    });
    let mut skipped_dead_external_paths = false;
    for entry in item.entries() {
        if let gpui::ClipboardEntry::ExternalPaths(paths) = entry
            && !paths.paths().is_empty()
        {
            if has_valid_image {
                let existing: Vec<&PathBuf> = paths.paths().iter().filter(|p| p.exists()).collect();
                if !existing.is_empty() {
                    let staged: Vec<PathBuf> = existing
                        .into_iter()
                        .filter(|p| is_valid_attachment_path(p))
                        .cloned()
                        .collect();
                    if !staged.is_empty() {
                        return ClipboardAttachment::Paths(staged);
                    }
                    // Existing folder or macOS document package — never fall through to Finder's
                    // icon TIFF.
                    return ClipboardAttachment::Ignored;
                }
                skipped_dead_external_paths = true;
            } else {
                let has_existing = paths.paths().iter().any(|p| p.exists());
                let staged: Vec<PathBuf> = paths
                    .paths()
                    .iter()
                    .filter(|p| is_valid_attachment_path(p))
                    .cloned()
                    .collect();
                if !staged.is_empty() {
                    return ClipboardAttachment::Paths(staged);
                }
                if has_existing {
                    return ClipboardAttachment::Ignored;
                }
            }
        }
    }
    if !skipped_dead_external_paths {
        let has_usable_string = item.entries().iter().any(|entry| match entry {
            gpui::ClipboardEntry::String(s) => {
                if has_valid_image {
                    !s.text().trim().is_empty()
                } else {
                    !s.text().is_empty()
                }
            }
            _ => false,
        });
        if has_usable_string && item.text().is_some_and(|text| !text.is_empty()) {
            return ClipboardAttachment::NotAttachment;
        }
    }
    for entry in item.entries() {
        if let gpui::ClipboardEntry::Image(img) = entry
            && !img.bytes.is_empty()
            && img.bytes.len() <= MAX_CLIPBOARD_IMAGE_BYTES
        {
            return ClipboardAttachment::Image(img.clone());
        }
    }
    ClipboardAttachment::NotAttachment
}

#[cfg(test)]
mod tests {
    use gpui::{ClipboardEntry, ClipboardItem, ClipboardString, ExternalPaths, Image, ImageFormat};

    use super::*;

    #[test]
    fn sniff_clipboard_image_extension_detects_magic_bytes() {
        assert_eq!(
            sniff_clipboard_image_extension(b"\x89PNG\r\n\x1a\nrest", ImageFormat::Jpeg),
            "png"
        );
        assert_eq!(
            sniff_clipboard_image_extension(
                &[0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10],
                ImageFormat::Png
            ),
            "jpg"
        );
        assert_eq!(
            sniff_clipboard_image_extension(b"GIF89a...", ImageFormat::Png),
            "gif"
        );
        assert_eq!(
            sniff_clipboard_image_extension(b"RIFF\x00\x00\x00\x00WEBPdata", ImageFormat::Png),
            "webp"
        );
        assert_eq!(
            sniff_clipboard_image_extension(b"BM\x00\x00", ImageFormat::Png),
            "bmp"
        );
        assert_eq!(
            sniff_clipboard_image_extension(b"II*\0data", ImageFormat::Png),
            "tiff"
        );
        assert_eq!(
            sniff_clipboard_image_extension(b"MM\0*data", ImageFormat::Png),
            "tiff"
        );
        assert_eq!(
            sniff_clipboard_image_extension(b"unknown", ImageFormat::Webp),
            "webp"
        );
    }

    #[test]
    fn save_clipboard_image_writes_0600_and_rejects_empty() {
        let empty = Image::from_bytes(ImageFormat::Png, Vec::new());
        assert!(save_clipboard_image(&empty).is_err());

        let jpg_as_png = Image::from_bytes(
            ImageFormat::Png,
            vec![0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, b'J', b'F', b'I', b'F'],
        );
        let path = save_clipboard_image(&jpg_as_png).unwrap();
        assert_eq!(path.extension().and_then(|e| e.to_str()), Some("jpg"));
        assert_eq!(std::fs::read(&path).unwrap(), jpg_as_png.bytes);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn classify_clipboard_attachment_handles_text_images_and_external_paths() {
        let png = Image::from_bytes(
            ImageFormat::Png,
            vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x01],
        );
        let text_only = ClipboardItem::new_string("plain text".into());
        assert!(matches!(
            classify_clipboard_attachment(&text_only),
            ClipboardAttachment::NotAttachment
        ));

        let image_only = ClipboardItem::new_image(&png);
        assert!(matches!(
            classify_clipboard_attachment(&image_only),
            ClipboardAttachment::Image(ref img) if img.id == png.id
        ));

        let image_with_blank_text = ClipboardItem {
            entries: vec![
                ClipboardEntry::String(ClipboardString::new("   \n".into())),
                ClipboardEntry::Image(png.clone()),
            ],
        };
        assert!(matches!(
            classify_clipboard_attachment(&image_with_blank_text),
            ClipboardAttachment::Image(ref img) if img.id == png.id
        ));

        let rich_text_with_tiff = ClipboardItem {
            entries: vec![
                ClipboardEntry::String(ClipboardString::new("copied paragraph".into())),
                ClipboardEntry::Image(png.clone()),
            ],
        };
        assert!(matches!(
            classify_clipboard_attachment(&rich_text_with_tiff),
            ClipboardAttachment::NotAttachment
        ));

        let base =
            std::env::temp_dir().join(format!("krill-clipboard-classify-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let file_path = base.join("shot.png");
        std::fs::write(&file_path, b"img").unwrap();
        let folder_path = base.join("subdir");
        std::fs::create_dir_all(&folder_path).unwrap();

        let copied_file = ClipboardItem {
            entries: vec![
                ClipboardEntry::ExternalPaths(ExternalPaths(vec![file_path.clone()].into())),
                ClipboardEntry::String(ClipboardString::new("shot.png".into())),
                ClipboardEntry::Image(png.clone()),
            ],
        };
        assert!(matches!(
            classify_clipboard_attachment(&copied_file),
            ClipboardAttachment::Paths(ref paths) if paths == std::slice::from_ref(&file_path)
        ));

        let copied_folder = ClipboardItem {
            entries: vec![
                ClipboardEntry::ExternalPaths(ExternalPaths(vec![folder_path].into())),
                ClipboardEntry::String(ClipboardString::new("subdir".into())),
                ClipboardEntry::Image(png.clone()),
            ],
        };
        assert!(matches!(
            classify_clipboard_attachment(&copied_folder),
            ClipboardAttachment::Ignored
        ));

        let dead_screenshot = ClipboardItem {
            entries: vec![
                ClipboardEntry::ExternalPaths(ExternalPaths(
                    vec![base.join("deleted-shot.png")].into(),
                )),
                ClipboardEntry::String(ClipboardString::new("deleted-shot.png".into())),
                ClipboardEntry::Image(png.clone()),
            ],
        };
        assert!(matches!(
            classify_clipboard_attachment(&dead_screenshot),
            ClipboardAttachment::Image(ref img) if img.id == png.id
        ));

        std::fs::remove_dir_all(base).ok();
    }
}
