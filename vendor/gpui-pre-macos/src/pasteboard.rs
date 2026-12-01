// Krill 변경(OWE-927, Apache-2.0 §4(b)): macOS 스크린샷·CleanShot X 등이 NSFilenamesPboardType/String과
// 이미지(PNG/TIFF)를 동시에 올릴 때 앞선 항목이 죽은 임시 경로이거나 공백 문자열이어도 이미지로 폴백할 수 있도록
// Pasteboard::read에서 이미지 엔트리를 함께 수집한다.
// Krill modification (Apache-2.0 §4(b)): fall back to modern `public.file-url`
// (`NSPasteboardTypeFileURL`) items when legacy `NSFilenamesPboardType` yields no paths.
use core::slice;
use std::ffi::{CStr, c_void};
use std::path::PathBuf;

use cocoa::{
    appkit::{
        NSFilenamesPboardType, NSPasteboard, NSPasteboardTypePNG, NSPasteboardTypeString,
        NSPasteboardTypeTIFF,
    },
    base::{id, nil},
    foundation::{NSArray, NSData, NSFastEnumeration, NSString},
};
use objc::{
    class, msg_send,
    rc::StrongPtr,
    runtime::{BOOL, NO, Object},
    sel, sel_impl,
};
use smallvec::SmallVec;
use strum::IntoEnumIterator as _;

use crate::ns_string;
use gpui::{
    ClipboardEntry, ClipboardItem, ClipboardString, ExternalPaths, Image, ImageFormat, hash,
};

pub struct Pasteboard {
    inner: StrongPtr,
    text_hash_type: StrongPtr,
    metadata_type: StrongPtr,
}

impl Pasteboard {
    pub fn general() -> Self {
        unsafe { Self::new(NSPasteboard::generalPasteboard(nil)) }
    }

    pub fn find() -> Self {
        unsafe { Self::new(NSPasteboard::pasteboardWithName(nil, NSPasteboardNameFind)) }
    }

    #[cfg(test)]
    pub fn unique() -> Self {
        unsafe { Self::new(NSPasteboard::pasteboardWithUniqueName(nil)) }
    }

    unsafe fn new(inner: id) -> Self {
        // These constructors return autoreleased objects, but a Pasteboard can
        // outlive the autorelease pool in which it was created.
        Self {
            inner: unsafe { StrongPtr::retain(inner) },
            text_hash_type: unsafe { StrongPtr::retain(ns_string("zed-text-hash")) },
            metadata_type: unsafe { StrongPtr::retain(ns_string("zed-metadata")) },
        }
    }

    pub fn read(&self) -> Option<ClipboardItem> {
        // SAFETY: `*self.inner` is a retained non-nil `NSPasteboard`.
        unsafe {
            let mut entries = Vec::new();

            // Check for file paths first (NSFilenamesPboardType, then public.file-url fallback).
            let paths = read_external_paths_from_pasteboard(*self.inner);
            if !paths.is_empty() {
                entries.push(ClipboardEntry::ExternalPaths(ExternalPaths(paths)));
            }

            // Include the string representation if present.
            if let Some(string_entry) = self.read_string_from_pasteboard() {
                entries.push(string_entry);
            }

            // Also include the first supported image representation if present.
            for format in ImageFormat::iter() {
                if let Some(image_entry) = self.read_image_entry(format) {
                    entries.push(image_entry);
                    break;
                }
            }

            if !entries.is_empty() {
                return Some(ClipboardItem { entries });
            }
        }

        None
    }

    fn read_image_entry(&self, format: ImageFormat) -> Option<ClipboardEntry> {
        let ut_type: UTType = format.into();

        unsafe {
            let types: id = self.inner.types();
            if msg_send![types, containsObject: ut_type.inner()] {
                self.data_for_type(ut_type.inner_mut()).map(|bytes| {
                    let bytes = bytes.to_vec();
                    let id = hash(&bytes);
                    ClipboardEntry::Image(Image { format, bytes, id })
                })
            } else {
                None
            }
        }
    }

    unsafe fn read_string_from_pasteboard(&self) -> Option<ClipboardEntry> {
        unsafe {
            let pasteboard_types: id = self.inner.types();
            let string_type: id = ns_string("public.utf8-plain-text");

            if !msg_send![pasteboard_types, containsObject: string_type] {
                return None;
            }

            let text_bytes = self.data_for_type(string_type)?;

            let text = String::from_utf8_lossy(&text_bytes).to_string();
            let metadata = self
                .data_for_type(*self.text_hash_type)
                .and_then(|hash_bytes| {
                    let hash_bytes = hash_bytes.as_slice().try_into().ok()?;
                    let hash = u64::from_be_bytes(hash_bytes);
                    let metadata = self.data_for_type(*self.metadata_type)?;

                    if hash == ClipboardString::text_hash(&text) {
                        String::from_utf8(metadata).ok()
                    } else {
                        None
                    }
                });

            Some(ClipboardEntry::String(ClipboardString { text, metadata }))
        }
    }

    unsafe fn data_for_type(&self, kind: id) -> Option<Vec<u8>> {
        unsafe {
            let data = self.inner.dataForType(kind);
            if data == nil {
                None
            } else if data.bytes().is_null() {
                Some(Vec::new())
            } else {
                Some(
                    slice::from_raw_parts(data.bytes() as *mut u8, data.length() as usize).to_vec(),
                )
            }
        }
    }

    pub fn write(&self, item: ClipboardItem) {
        unsafe {
            match item.entries.as_slice() {
                [] => {
                    // Writing an empty list of entries just clears the clipboard.
                    self.inner.clearContents();
                }
                [ClipboardEntry::String(string)] => {
                    self.write_plaintext(string);
                }
                [ClipboardEntry::Image(image)] => {
                    self.write_image(image);
                }
                [ClipboardEntry::ExternalPaths(_)] => {}
                _ => {
                    // Agus NB: We're currently only writing string entries to the clipboard when we have more than one.
                    //
                    // This was the existing behavior before I refactored the outer clipboard code:
                    // https://github.com/zed-industries/zed/blob/65f7412a0265552b06ce122655369d6cc7381dd6/crates/gpui/src/platform/mac/platform.rs#L1060-L1110
                    //
                    // Note how `any_images` is always `false`. We should fix that, but that's orthogonal to the refactor.

                    let mut combined = ClipboardString {
                        text: String::new(),
                        metadata: None,
                    };

                    for entry in item.entries {
                        match entry {
                            ClipboardEntry::String(text) => {
                                combined.text.push_str(&text.text());
                                if combined.metadata.is_none() {
                                    combined.metadata = text.metadata;
                                }
                            }
                            _ => {}
                        }
                    }

                    self.write_plaintext(&combined);
                }
            }
        }
    }

    fn write_plaintext(&self, string: &ClipboardString) {
        unsafe {
            self.inner.clearContents();

            let text_bytes = NSData::dataWithBytes_length_(
                nil,
                string.text.as_ptr() as *const c_void,
                string.text.len() as u64,
            );
            self.inner
                .setData_forType(text_bytes, NSPasteboardTypeString);

            if let Some(metadata) = string.metadata.as_ref() {
                let hash_bytes = ClipboardString::text_hash(&string.text).to_be_bytes();
                let hash_bytes = NSData::dataWithBytes_length_(
                    nil,
                    hash_bytes.as_ptr() as *const c_void,
                    hash_bytes.len() as u64,
                );
                self.inner.setData_forType(hash_bytes, *self.text_hash_type);

                let metadata_bytes = NSData::dataWithBytes_length_(
                    nil,
                    metadata.as_ptr() as *const c_void,
                    metadata.len() as u64,
                );
                self.inner
                    .setData_forType(metadata_bytes, *self.metadata_type);
            }
        }
    }

    unsafe fn write_image(&self, image: &Image) {
        unsafe {
            self.inner.clearContents();

            let bytes = NSData::dataWithBytes_length_(
                nil,
                image.bytes.as_ptr() as *const c_void,
                image.bytes.len() as u64,
            );

            self.inner
                .setData_forType(bytes, Into::<UTType>::into(image.format).inner_mut());
        }
    }
}

#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {
    /// [Apple's documentation](https://developer.apple.com/documentation/appkit/nspasteboardnamefind?language=objc)
    pub static NSPasteboardNameFind: id;
}

/// Reads local filesystem paths from an `NSPasteboard`, checking legacy `NSFilenamesPboardType`
/// when directly declared and falling back to modern `public.file-url` (`NSPasteboardTypeFileURL`)
/// items (including `file:///.file/id=...` file-reference URLs) without relying on AppKit's lossy
/// `public.file-url` -> `NSFilenamesPboardType` bridge.
///
/// # Safety
/// `pasteboard` must be `nil` or a valid Objective-C `NSPasteboard *`.
pub(crate) unsafe fn read_external_paths_from_pasteboard(pasteboard: id) -> SmallVec<[PathBuf; 2]> {
    let mut paths = SmallVec::new();
    if pasteboard == nil {
        return paths;
    }

    // SAFETY: `ns_string` creates a valid autoreleased `NSString *`.
    let file_url_type = unsafe { ns_string("public.file-url") };
    // SAFETY: `pasteboard` is a valid `NSPasteboard *`; `pasteboardItems` returns a nullable `NSArray *`.
    let items: id = unsafe { msg_send![pasteboard, pasteboardItems] };

    // Detect whether the pasteboard writer explicitly populated `NSFilenamesPboardType` or only
    // modern `public.file-url`. When only `public.file-url` was written, calling
    // `propertyListForType:NSFilenamesPboardType` triggers AppKit's legacy bridge, which strips
    // non-file URL schemes (turning `https://host/foo.pdf` into `/foo.pdf`) and forces NFD.
    let mut has_direct_filenames = false;
    let mut has_direct_file_url = false;
    let items_count = if items != nil {
        // SAFETY: `items` is a non-nil `NSArray *` returned by `-[NSPasteboard pasteboardItems]`.
        unsafe { NSArray::count(items) }
    } else {
        0
    };
    if items_count > 0 {
        // SAFETY: `items` is a non-nil `NSArray *` of `NSPasteboardItem *`.
        let item_iter = unsafe { items.iter() };
        for item in item_iter {
            if item == nil {
                continue;
            }
            // SAFETY: `item` is a non-nil `NSPasteboardItem *`; `types` returns nullable `NSArray *`.
            let item_types: id = unsafe { msg_send![item, types] };
            if item_types == nil {
                continue;
            }
            // SAFETY: `item_types` is a non-nil `NSArray *` of `NSString *` and `NSFilenamesPboardType` is a valid AppKit `NSString *`.
            let has_fn: BOOL =
                unsafe { msg_send![item_types, containsObject: NSFilenamesPboardType] };
            // SAFETY: `item_types` is a non-nil `NSArray *` of `NSString *` and `file_url_type` is a valid `NSString *`.
            let has_url: BOOL = unsafe { msg_send![item_types, containsObject: file_url_type] };
            if has_fn != NO {
                has_direct_filenames = true;
            }
            if has_url != NO {
                has_direct_file_url = true;
            }
        }
    }

    if has_direct_file_url && !has_direct_filenames {
        // SAFETY: `items` is a valid `NSArray *` of `NSPasteboardItem *` and `file_url_type` is valid.
        unsafe { collect_file_url_items(items, file_url_type, &mut paths) };
        return paths;
    }

    // SAFETY: Caller guarantees `pasteboard` is a valid `NSPasteboard *`.
    let filenames = unsafe { NSPasteboard::propertyListForType(pasteboard, NSFilenamesPboardType) };
    if filenames != nil {
        // SAFETY: `filenames` is a non-nil Objective-C object returned by `propertyListForType:`.
        let is_array: BOOL = unsafe { msg_send![filenames, isKindOfClass: class!(NSArray)] };
        let filenames_count = if is_array != NO {
            // SAFETY: `filenames` is verified to be an `NSArray *`.
            unsafe { NSArray::count(filenames) }
        } else {
            0
        };
        if filenames_count > 0 {
            // SAFETY: `filenames` is a non-nil `NSArray *` with `count > 0`.
            let file_iter = unsafe { filenames.iter() };
            for file in file_iter {
                if file == nil {
                    continue;
                }
                // SAFETY: `file` is a non-nil element of `filenames`; check `NSString` before calling `UTF8String`.
                let is_str: BOOL = unsafe { msg_send![file, isKindOfClass: class!(NSString)] };
                if is_str == NO {
                    continue;
                }
                // SAFETY: `file` is verified to be an `NSString`.
                let utf8 = unsafe { NSString::UTF8String(file) };
                if !utf8.is_null() {
                    // SAFETY: `utf8` is a non-null NUL-terminated C string from `NSString::UTF8String`.
                    let path = unsafe { CStr::from_ptr(utf8) }
                        .to_string_lossy()
                        .into_owned();
                    if !path.is_empty() {
                        paths.push(PathBuf::from(path));
                    }
                }
            }
            if !paths.is_empty() {
                return paths;
            }
        }
    }

    // Fallback: modern macOS apps (Preview, Mail, Safari, Hancom Office, etc.) populate
    // `public.file-url` (`NSPasteboardTypeFileURL`) without legacy `NSFilenamesPboardType`.
    if items_count > 0 {
        // SAFETY: `items` is a non-nil `NSArray *` of `NSPasteboardItem *`.
        unsafe { collect_file_url_items(items, file_url_type, &mut paths) };
    }

    if paths.is_empty() {
        // Fallback for pasteboards populated via `setString:forType:` without `pasteboardItems`.
        // SAFETY: `pasteboard` is a valid `NSPasteboard *`; `stringForType:` returns nullable `NSString *`.
        let url_str: id = unsafe { msg_send![pasteboard, stringForType: file_url_type] };
        // SAFETY: `url_str` is `nil` or a valid `NSString *`.
        if let Some(path) = unsafe { file_url_nsstring_to_path(url_str) } {
            paths.push(path);
        }
    }

    paths
}

/// Collects local filesystem paths from `public.file-url` entries on `NSPasteboardItem`s.
///
/// # Safety
/// `items` must be a valid non-nil `NSArray *` of `NSPasteboardItem *`, and `file_url_type` must
/// be a valid `NSString *`.
unsafe fn collect_file_url_items(
    items: id,
    file_url_type: id,
    paths: &mut SmallVec<[PathBuf; 2]>,
) {
    // SAFETY: Caller guarantees `items` is a valid non-nil `NSArray *` of `NSPasteboardItem *`.
    let item_iter = unsafe { items.iter() };
    for item in item_iter {
        if item == nil {
            continue;
        }
        // SAFETY: `item` is a non-nil `NSPasteboardItem *`; `stringForType:` returns nullable `NSString *`.
        let url_str: id = unsafe { msg_send![item, stringForType: file_url_type] };
        // SAFETY: `url_str` is `nil` or a valid `NSString *`.
        if let Some(path) = unsafe { file_url_nsstring_to_path(url_str) } {
            paths.push(path);
        }
    }
}

/// Converts a `file://` `NSString *` (including macOS `file:///.file/id=...` file-reference URLs)
/// into a local `PathBuf`, returning `None` on `nil`, non-file URLs, or unresolvable references.
///
/// # Safety
/// `url_str` must be `nil` or a valid Objective-C `NSString *`.
unsafe fn file_url_nsstring_to_path(url_str: id) -> Option<PathBuf> {
    if url_str == nil {
        return None;
    }
    // SAFETY: `NSURL` is a standard Foundation class and `url_str` is a valid `NSString *`.
    let url: id = unsafe { msg_send![class!(NSURL), URLWithString: url_str] };
    if url == nil {
        return None;
    }
    // SAFETY: `url` is a non-nil `NSURL *`.
    let is_file_url: BOOL = unsafe { msg_send![url, isFileURL] };
    if is_file_url == NO {
        return None;
    }
    // SAFETY: `url` is a non-nil file `NSURL *`. Resolve macOS file-reference URLs via `filePathURL`.
    let is_file_ref: BOOL = unsafe { msg_send![url, isFileReferenceURL] };
    let resolved: id = if is_file_ref != NO {
        // SAFETY: `url` is a valid file-reference `NSURL *`; `filePathURL` returns nullable `NSURL *`.
        unsafe { msg_send![url, filePathURL] }
    } else {
        url
    };
    if resolved == nil {
        return None;
    }
    // SAFETY: `resolved` is a non-nil `NSURL *`; `path` returns a nullable `NSString *`.
    let ns_path: id = unsafe { msg_send![resolved, path] };
    if ns_path == nil {
        return None;
    }
    // SAFETY: `ns_path` is a non-nil `NSString *`.
    let utf8 = unsafe { NSString::UTF8String(ns_path) };
    if utf8.is_null() {
        return None;
    }
    // SAFETY: `utf8` is a non-null NUL-terminated C string from `NSString::UTF8String`.
    let path = unsafe { CStr::from_ptr(utf8) }
        .to_string_lossy()
        .into_owned();
    (!path.is_empty()).then(|| PathBuf::from(path))
}

impl From<ImageFormat> for UTType {
    fn from(value: ImageFormat) -> Self {
        match value {
            ImageFormat::Png => Self::png(),
            ImageFormat::Jpeg => Self::jpeg(),
            ImageFormat::Tiff => Self::tiff(),
            ImageFormat::Webp => Self::webp(),
            ImageFormat::Gif => Self::gif(),
            ImageFormat::Bmp => Self::bmp(),
            ImageFormat::Svg => Self::svg(),
            ImageFormat::Ico => Self::ico(),
            ImageFormat::Pnm => Self::pnm(),
        }
    }
}

// See https://developer.apple.com/documentation/uniformtypeidentifiers/uttype-swift.struct/
pub struct UTType(id);

impl UTType {
    pub fn png() -> Self {
        // https://developer.apple.com/documentation/uniformtypeidentifiers/uttype-swift.struct/png
        Self(unsafe { NSPasteboardTypePNG }) // This is a rare case where there's a built-in NSPasteboardType
    }

    pub fn jpeg() -> Self {
        // https://developer.apple.com/documentation/uniformtypeidentifiers/uttype-swift.struct/jpeg
        Self(unsafe { ns_string("public.jpeg") })
    }

    pub fn gif() -> Self {
        // https://developer.apple.com/documentation/uniformtypeidentifiers/uttype-swift.struct/gif
        Self(unsafe { ns_string("com.compuserve.gif") })
    }

    pub fn webp() -> Self {
        // https://developer.apple.com/documentation/uniformtypeidentifiers/uttype-swift.struct/webp
        Self(unsafe { ns_string("org.webmproject.webp") })
    }

    pub fn bmp() -> Self {
        // https://developer.apple.com/documentation/uniformtypeidentifiers/uttype-swift.struct/bmp
        Self(unsafe { ns_string("com.microsoft.bmp") })
    }

    pub fn svg() -> Self {
        // https://developer.apple.com/documentation/uniformtypeidentifiers/uttype-swift.struct/svg
        Self(unsafe { ns_string("public.svg-image") })
    }

    pub fn ico() -> Self {
        // https://developer.apple.com/documentation/uniformtypeidentifiers/uttype-swift.struct/ico
        Self(unsafe { ns_string("com.microsoft.ico") })
    }

    pub fn tiff() -> Self {
        // https://developer.apple.com/documentation/uniformtypeidentifiers/uttype-swift.struct/tiff
        Self(unsafe { NSPasteboardTypeTIFF }) // This is a rare case where there's a built-in NSPasteboardType
    }

    pub fn pnm() -> Self {
        //https://en.wikipedia.org/w/index.php?title=Netpbm&oldid=1336679433 under Uniform Type Identifier
        Self(unsafe { ns_string("public.pbm") })
    }

    fn inner(&self) -> *const Object {
        self.0
    }

    pub fn inner_mut(&self) -> *mut Object {
        self.0 as *mut _
    }
}

#[cfg(test)]
mod tests {
    use cocoa::{
        appkit::{NSFilenamesPboardType, NSPasteboard, NSPasteboardTypeString},
        base::{id, nil},
        foundation::{NSArray, NSData},
    };
    use std::ffi::c_void;

    use gpui::{ClipboardEntry, ClipboardItem, ClipboardString, ImageFormat};
    use objc::rc::autoreleasepool;

    use super::*;

    unsafe fn simulate_external_file_copy(pasteboard: &Pasteboard, paths: &[&str]) {
        unsafe {
            let ns_paths: Vec<id> = paths.iter().map(|p| ns_string(p)).collect();
            let ns_array = NSArray::arrayWithObjects(nil, &ns_paths);

            let mut types = vec![NSFilenamesPboardType];
            types.push(NSPasteboardTypeString);

            let types_array = NSArray::arrayWithObjects(nil, &types);
            pasteboard.inner.declareTypes_owner(types_array, nil);

            pasteboard
                .inner
                .setPropertyList_forType(ns_array, NSFilenamesPboardType);

            let joined = paths.join("\n");
            let bytes = NSData::dataWithBytes_length_(
                nil,
                joined.as_ptr() as *const c_void,
                joined.len() as u64,
            );
            pasteboard
                .inner
                .setData_forType(bytes, NSPasteboardTypeString);
        }
    }

    #[test]
    fn test_string() {
        let pasteboard = Pasteboard::unique();
        assert_eq!(pasteboard.read(), None);

        let item = ClipboardItem::new_string("1".to_string());
        pasteboard.write(item.clone());
        assert_eq!(pasteboard.read(), Some(item));

        let item = ClipboardItem {
            entries: vec![ClipboardEntry::String(
                ClipboardString::new("2".to_string()).with_json_metadata(vec![3, 4]),
            )],
        };
        pasteboard.write(item.clone());
        assert_eq!(pasteboard.read(), Some(item));

        let text_from_other_app = "text from other app";
        unsafe {
            let bytes = NSData::dataWithBytes_length_(
                nil,
                text_from_other_app.as_ptr() as *const c_void,
                text_from_other_app.len() as u64,
            );
            pasteboard
                .inner
                .setData_forType(bytes, NSPasteboardTypeString);
        }
        assert_eq!(
            pasteboard.read(),
            Some(ClipboardItem::new_string(text_from_other_app.to_string()))
        );
    }

    #[test]
    fn test_custom_types_survive_creation_autorelease_pool() {
        let pasteboard = autoreleasepool(|| unsafe { Pasteboard::new(nil) });

        unsafe {
            let text_hash_type = CStr::from_ptr(NSString::UTF8String(*pasteboard.text_hash_type));
            let metadata_type = CStr::from_ptr(NSString::UTF8String(*pasteboard.metadata_type));
            assert_eq!(text_hash_type.to_bytes(), b"zed-text-hash");
            assert_eq!(metadata_type.to_bytes(), b"zed-metadata");
        }
    }

    #[test]
    fn test_read_external_path() {
        let pasteboard = Pasteboard::unique();

        unsafe {
            simulate_external_file_copy(&pasteboard, &["/test.txt"]);
        }

        let item = pasteboard.read().expect("should read clipboard item");

        // Test both ExternalPaths and String entries exist
        assert_eq!(item.entries.len(), 2);

        // Test first entry is ExternalPaths
        match &item.entries[0] {
            ClipboardEntry::ExternalPaths(ep) => {
                assert_eq!(ep.paths(), &[PathBuf::from("/test.txt")]);
            }
            other => panic!("expected ExternalPaths, got {:?}", other),
        }

        // Test second entry is String
        match &item.entries[1] {
            ClipboardEntry::String(s) => {
                assert_eq!(s.text(), "/test.txt");
            }
            other => panic!("expected String, got {:?}", other),
        }
    }

    #[test]
    fn test_read_external_paths_with_spaces() {
        let pasteboard = Pasteboard::unique();
        let paths = ["/some file with spaces.txt"];

        unsafe {
            simulate_external_file_copy(&pasteboard, &paths);
        }

        let item = pasteboard.read().expect("should read clipboard item");

        match &item.entries[0] {
            ClipboardEntry::ExternalPaths(ep) => {
                assert_eq!(ep.paths(), &[PathBuf::from("/some file with spaces.txt")]);
            }
            other => panic!("expected ExternalPaths, got {:?}", other),
        }
    }

    #[test]
    fn test_read_multiple_external_paths() {
        let pasteboard = Pasteboard::unique();
        let paths = ["/file.txt", "/image.png"];

        unsafe {
            simulate_external_file_copy(&pasteboard, &paths);
        }

        let item = pasteboard.read().expect("should read clipboard item");
        assert_eq!(item.entries.len(), 2);

        // Test both ExternalPaths and String entries exist
        match &item.entries[0] {
            ClipboardEntry::ExternalPaths(ep) => {
                assert_eq!(
                    ep.paths(),
                    &[PathBuf::from("/file.txt"), PathBuf::from("/image.png"),]
                );
            }
            other => panic!("expected ExternalPaths, got {:?}", other),
        }

        match &item.entries[1] {
            ClipboardEntry::String(s) => {
                assert_eq!(s.text(), "/file.txt\n/image.png");
                assert_eq!(s.metadata, None);
            }
            other => panic!("expected String, got {:?}", other),
        }
    }

    #[test]
    fn test_read_image() {
        let pasteboard = Pasteboard::unique();

        // Smallest valid PNG: 1x1 transparent pixel
        let png_bytes: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x62, 0x00, 0x00, 0x00, 0x02, 0x00, 0x01, 0xE5, 0x27, 0xDE, 0xFC, 0x00, 0x00,
            0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];

        unsafe {
            let ns_png_type = NSPasteboardTypePNG;
            let types_array = NSArray::arrayWithObjects(nil, &[ns_png_type]);
            pasteboard.inner.declareTypes_owner(types_array, nil);

            let data = NSData::dataWithBytes_length_(
                nil,
                png_bytes.as_ptr() as *const c_void,
                png_bytes.len() as u64,
            );
            pasteboard.inner.setData_forType(data, ns_png_type);
        }

        let item = pasteboard.read().expect("should read PNG image");

        // Test Image entry exists
        assert_eq!(item.entries.len(), 1);
        match &item.entries[0] {
            ClipboardEntry::Image(img) => {
                assert_eq!(img.format, ImageFormat::Png);
                assert_eq!(img.bytes, png_bytes);
            }
            other => panic!("expected Image, got {:?}", other),
        }
    }

    #[test]
    fn test_read_public_file_url_fallback_korean_pdf_and_hwp() {
        let pasteboard = Pasteboard::unique();
        let png_bytes: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x62, 0x00, 0x00, 0x00, 0x02, 0x00, 0x01, 0xE5, 0x27, 0xDE, 0xFC, 0x00, 0x00,
            0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];

        unsafe {
            pasteboard.inner.clearContents();
            let file_url_type = ns_string("public.file-url");

            // Create two NSPasteboardItem instances carrying ONLY `public.file-url` (no legacy
            // `NSFilenamesPboardType`), plus UTF-8 text and PNG on the first item to confirm
            // entry ordering stays `[ExternalPaths, String, Image]`.
            // UTF-8 percent-encoded `/tmp/보고서.pdf` and `/tmp/한글 문서.hwp`.
            let pdf_url_str = ns_string("file:///tmp/%EB%B3%B4%EA%B3%A0%EC%84%9C.pdf");
            let hwp_url_str =
                ns_string("file:///tmp/%ED%95%9C%EA%B8%80%20%EB%AC%B8%EC%84%9C.hwp");

            let item1: id = msg_send![class!(NSPasteboardItem), new];
            let _: BOOL = msg_send![item1, setString: pdf_url_str forType: file_url_type];
            let _: BOOL =
                msg_send![item1, setString: ns_string("보고서.pdf") forType: NSPasteboardTypeString];
            let png_data = NSData::dataWithBytes_length_(
                nil,
                png_bytes.as_ptr() as *const c_void,
                png_bytes.len() as u64,
            );
            let _: BOOL = msg_send![item1, setData: png_data forType: NSPasteboardTypePNG];

            let item2: id = msg_send![class!(NSPasteboardItem), new];
            let _: BOOL = msg_send![item2, setString: hwp_url_str forType: file_url_type];

            let items = NSArray::arrayWithObjects(nil, &[item1, item2]);
            let _: BOOL = msg_send![*pasteboard.inner, writeObjects: items];
            let _: () = msg_send![item1, release];
            let _: () = msg_send![item2, release];
        }

        let item = pasteboard
            .read()
            .expect("should read public.file-url clipboard item");
        assert_eq!(item.entries.len(), 3, "entries={:?}", item.entries);
        match &item.entries[0] {
            ClipboardEntry::ExternalPaths(ep) => {
                assert_eq!(
                    ep.paths(),
                    &[
                        PathBuf::from("/tmp/보고서.pdf"),
                        PathBuf::from("/tmp/한글 문서.hwp"),
                    ]
                );
            }
            other => panic!("expected ExternalPaths first, got {:?}", other),
        }
        match &item.entries[1] {
            ClipboardEntry::String(s) => assert_eq!(s.text(), "보고서.pdf"),
            other => panic!("expected String second, got {:?}", other),
        }
        match &item.entries[2] {
            ClipboardEntry::Image(img) => assert_eq!(img.format, ImageFormat::Png),
            other => panic!("expected Image third, got {:?}", other),
        }
    }

    #[test]
    fn test_read_public_file_url_resolves_file_reference_url_and_ignores_http() {
        let temp_path = std::env::temp_dir().join(format!(
            "krill-file-ref-{}-{}.hwpx",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::write(&temp_path, b"HWPX").unwrap();
        let canonical = std::fs::canonicalize(&temp_path).unwrap();

        let pasteboard = Pasteboard::unique();
        unsafe {
            pasteboard.inner.clearContents();
            let file_url_type = ns_string("public.file-url");
            let file_url: id = msg_send![
                class!(NSURL),
                fileURLWithPath: ns_string(&temp_path.to_string_lossy())
            ];
            let file_ref: id = msg_send![file_url, fileReferenceURL];
            assert_ne!(file_ref, nil, "existing file must produce a fileReferenceURL");
            let file_ref_str: id = msg_send![file_ref, absoluteString];

            let item_ref: id = msg_send![class!(NSPasteboardItem), new];
            let _: BOOL = msg_send![item_ref, setString: file_ref_str forType: file_url_type];

            let item_http: id = msg_send![class!(NSPasteboardItem), new];
            let _: BOOL = msg_send![
                item_http,
                setString: ns_string("https://example.com/report.pdf")
                forType: file_url_type
            ];

            let items = NSArray::arrayWithObjects(nil, &[item_ref, item_http]);
            let _: BOOL = msg_send![*pasteboard.inner, writeObjects: items];
            let _: () = msg_send![item_ref, release];
            let _: () = msg_send![item_http, release];
        }

        let paths = unsafe { read_external_paths_from_pasteboard(*pasteboard.inner) };
        let resolved = paths
            .first()
            .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.clone()));
        let _ = std::fs::remove_file(&temp_path);

        assert_eq!(paths.len(), 1, "expected only resolved file path: {paths:?}");
        assert_eq!(resolved.as_ref(), Some(&canonical));
    }
}
