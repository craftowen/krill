//! Verified local image reader for Krill Mobile PWA (`media.image_read`).
//! Streams bounded chunks below `MAX_PLAINTEXT` with magic-byte verification and secret-path blocking.
use super::invalid;
use krill_proto::drop::CHUNK_BYTES;
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _, Seek as _, SeekFrom};
use std::path::{Component, Path, PathBuf};

pub(super) const MAX_IMAGE_READ_BYTES: u64 = 20 * 1024 * 1024;
const MAX_PATH_BYTES: usize = 4096;
const HEADER_PROBE_BYTES: usize = 4096;

/// Parse a raw path or `file://` URI into a local path without NUL/control characters.
/// Returns `(parsed_path, was_file_uri)`.
pub(super) fn parse_image_path(raw: &str) -> io::Result<(PathBuf, bool)> {
    if raw.is_empty() || raw.trim().is_empty() || raw.len() > MAX_PATH_BYTES {
        return Err(invalid());
    }
    if raw.chars().any(char::is_control) {
        return Err(invalid());
    }
    let has_file_scheme = raw
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file://"));
    if has_file_scheme {
        let rest = raw.get(7..).ok_or_else(invalid)?;
        let after_host = if rest
            .get(..10)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("localhost/"))
        {
            rest.get(9..).ok_or_else(invalid)?
        } else if rest.starts_with('/') {
            rest
        } else {
            return Err(invalid());
        };
        let without_frag = after_host
            .split_once('#')
            .map_or(after_host, |(head, _)| head);
        let decoded = percent_decode_strict(without_frag)?;
        if decoded.is_empty() || decoded.chars().any(char::is_control) {
            return Err(invalid());
        }
        let cleaned = strip_windows_uri_slash(&decoded);
        return Ok((PathBuf::from(cleaned), true));
    }
    let trimmed = raw.trim();
    if trimmed.contains('%') && Path::new(trimmed).exists() {
        return Ok((PathBuf::from(trimmed), false));
    }
    if trimmed.contains('%')
        && let Ok(decoded) = percent_decode_strict(trimmed)
    {
        if decoded.is_empty() || decoded.chars().any(char::is_control) {
            return Err(invalid());
        }
        if !Path::new(trimmed).exists() && Path::new(&decoded).exists() {
            return Ok((PathBuf::from(decoded), false));
        }
    }
    Ok((PathBuf::from(trimmed), false))
}

fn strip_windows_uri_slash(path: &str) -> &str {
    if cfg!(windows) {
        let bytes = path.as_bytes();
        if let [b'/', drive, b':', ..] = bytes
            && drive.is_ascii_alphabetic()
            && let Some(stripped) = path.get(1..)
        {
            return stripped;
        }
    }
    path
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode_strict(input: &str) -> io::Result<String> {
    let mut iter = input.bytes();
    let mut out = Vec::with_capacity(input.len());
    while let Some(byte) = iter.next() {
        if byte == b'%' {
            let hi = hex_val(iter.next().ok_or_else(invalid)?).ok_or_else(invalid)?;
            let lo = hex_val(iter.next().ok_or_else(invalid)?).ok_or_else(invalid)?;
            out.push((hi << 4) | lo);
        } else {
            out.push(byte);
        }
    }
    String::from_utf8(out).map_err(|_| invalid())
}

pub(super) fn is_relative_input(raw: &str) -> bool {
    parse_image_path(raw).is_ok_and(|(path, _)| !path.is_absolute())
}

fn is_sensitive_path(path: &Path) -> bool {
    let mut prev_config = false;
    for comp in path.components() {
        let Component::Normal(name) = comp else {
            prev_config = false;
            continue;
        };
        let lower = name.to_string_lossy().to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            ".ssh" | ".gnupg" | ".aws" | "keychains" | "secrets.enc" | "secrets.key"
        ) {
            return true;
        }
        if prev_config && lower == "gh" {
            return true;
        }
        prev_config = lower == ".config";
    }
    false
}

fn open_regular_read(path: &Path) -> io::Result<File> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Path is not a regular file",
        ));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt as _;
        options
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?
    };
    #[cfg(windows)]
    let file = crate::os::open_no_follow(&mut options, path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Path is not a regular file",
        ));
    }
    Ok(file)
}

fn detect_image_mime(header: &[u8], path: &Path) -> Option<&'static str> {
    if header.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        return Some("image/png");
    }
    if header.starts_with(&[0xff, 0xd8, 0xff]) {
        return Some("image/jpeg");
    }
    if header.starts_with(b"GIF87a") || header.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if header.starts_with(b"RIFF") && header.get(8..12) == Some(b"WEBP") {
        return Some("image/webp");
    }
    if header.len() >= 26
        && header.starts_with(b"BM")
        && let Some(dib_slice) = header.get(14..18)
        && let Ok(dib_bytes) = <[u8; 4]>::try_from(dib_slice)
    {
        let dib = u32::from_le_bytes(dib_bytes);
        if matches!(dib, 12 | 40 | 52 | 56 | 64 | 108 | 124) {
            return Some("image/bmp");
        }
    }
    if let Some([0x00, 0x00, 0x01, 0x00, c0, c1, ..]) = header.get(..6)
        && u16::from_le_bytes([*c0, *c1]) > 0
    {
        return Some("image/x-icon");
    }
    if let Some(mime) = detect_ftyp_image_mime(header) {
        return Some(mime);
    }
    let is_svg_ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("svg"));
    if is_svg_ext && is_svg_header(header) {
        return Some("image/svg+xml");
    }
    None
}

fn detect_ftyp_image_mime(header: &[u8]) -> Option<&'static str> {
    let size_bytes = <[u8; 4]>::try_from(header.get(..4)?).ok()?;
    if header.get(4..8) != Some(b"ftyp") {
        return None;
    }
    let major = header.get(8..12)?;
    let box_size = usize::try_from(u32::from_be_bytes(size_bytes)).ok()?;
    let limit = header.len().min(if box_size == 0 {
        header.len()
    } else {
        box_size.max(12)
    });
    let mut brands: Vec<&[u8]> = vec![major];
    let mut pos = 16;
    while let Some(brand) = header.get(pos..pos + 4) {
        if pos + 4 > limit {
            break;
        }
        brands.push(brand);
        pos += 4;
    }
    if brands.iter().any(|b| matches!(*b, b"avif" | b"avis")) {
        return Some("image/avif");
    }
    if brands
        .iter()
        .any(|b| matches!(*b, b"heic" | b"heix" | b"hevc" | b"hevx"))
    {
        return Some("image/heic");
    }
    if brands
        .iter()
        .any(|b| matches!(*b, b"mif1" | b"msf1" | b"heif"))
    {
        return Some("image/heif");
    }
    None
}

fn is_svg_header(header: &[u8]) -> bool {
    let trimmed = header.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(header);
    let Ok(text) = std::str::from_utf8(trimmed) else {
        return false;
    };
    let start = text.trim_start();
    let lower = start.to_ascii_lowercase();
    if let Some(after) = lower.strip_prefix("<svg") {
        return after.is_empty()
            || after.starts_with(|c: char| c.is_ascii_whitespace() || matches!(c, '>' | '/'));
    }
    if let Some(after) = lower.strip_prefix("<?xml") {
        return after.starts_with(|c: char| c.is_ascii_whitespace() || c == '?')
            && lower.contains("<svg");
    }
    false
}

fn resolve_candidate(
    parsed: &Path,
    cwd: Option<&Path>,
    git_root_fn: impl FnOnce(&Path) -> Option<PathBuf>,
) -> io::Result<PathBuf> {
    if parsed.is_absolute() {
        return Ok(parsed.to_path_buf());
    }
    let Some(base) = cwd else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Relative image path requires an active session",
        ));
    };
    let from_cwd = base.join(parsed);
    if from_cwd.exists() {
        return Ok(from_cwd);
    }
    if let Some(root) = git_root_fn(base) {
        let from_root = root.join(parsed);
        if from_root.exists() {
            return Ok(from_root);
        }
    }
    Ok(from_cwd)
}

pub(super) fn image_read(
    raw_path: &str,
    cwd: Option<&Path>,
    offset: u64,
    git_root_fn: impl FnOnce(&Path) -> Option<PathBuf>,
) -> io::Result<Value> {
    let (parsed, _was_uri) = parse_image_path(raw_path)?;
    if is_sensitive_path(&parsed) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Access to this path is not allowed",
        ));
    }
    let candidate = resolve_candidate(&parsed, cwd, git_root_fn)?;
    if is_sensitive_path(&candidate) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Access to this path is not allowed",
        ));
    }
    let canonical = krill_proto::os::canonicalize(&candidate)?;
    if is_sensitive_path(&canonical) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Access to this path is not allowed",
        ));
    }
    let mut file = open_regular_read(&canonical)?;
    let size = file.metadata()?.len();
    if size == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "File is not a supported image",
        ));
    }
    if size > MAX_IMAGE_READ_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Image is larger than 20 MiB",
        ));
    }
    if offset > size {
        return Err(invalid());
    }
    let mut header = Vec::with_capacity(
        HEADER_PROBE_BYTES.min(usize::try_from(size).unwrap_or(HEADER_PROBE_BYTES)),
    );
    file.by_ref()
        .take(HEADER_PROBE_BYTES as u64)
        .read_to_end(&mut header)?;
    let mime = detect_image_mime(&header, &canonical).ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "File is not a supported image")
    })?;
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::new();
    file.take(CHUNK_BYTES as u64).read_to_end(&mut bytes)?;
    let end = offset.saturating_add(bytes.len() as u64);
    let eof = bytes.len() < CHUNK_BYTES || end >= size;
    let name = canonical
        .file_name()
        .map_or_else(|| "image".to_owned(), |n| n.to_string_lossy().into_owned());
    Ok(json!({
        "mime": mime,
        "name": name,
        "size": size,
        "offset": offset,
        "data": super::super::ws::base64(&bytes, false),
        "eof": eof,
    }))
}

#[cfg(test)]
mod tests {
    use super::super::Backend;
    use super::*;
    use krill_proto::ipc::{self, ServerHello};
    use std::sync::Weak;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "krill-media-test-{label}-{}-{}",
                std::process::id(),
                krill_proto::drop::new_id().unwrap()
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).ok();
        }
    }

    fn tiny_png() -> Vec<u8> {
        vec![
            0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, b'I', b'H',
            b'D', b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00,
            0x00, 0x90, 0x77, 0x53, 0xde,
        ]
    }

    #[test]
    fn detects_all_supported_magic_bytes_and_rejects_spoofed_files() {
        let dir = TempDir::new("magic");
        let png = tiny_png();
        let jpeg = [0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, b'J', b'F', b'I', b'F'];
        let gif = b"GIF89a\x01\x00\x01\x00\x00\x00\x00;";
        let webp = b"RIFF\x10\x00\x00\x00WEBPVP8 ";
        let mut bmp = vec![0u8; 26];
        bmp[..2].copy_from_slice(b"BM");
        bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        let ico = [0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 16, 16];
        let mut avif = vec![0u8; 24];
        avif[..4].copy_from_slice(&24u32.to_be_bytes());
        avif[4..8].copy_from_slice(b"ftyp");
        avif[8..12].copy_from_slice(b"avif");
        avif[16..20].copy_from_slice(b"mif1");
        let mut heic = vec![0u8; 20];
        heic[..4].copy_from_slice(&20u32.to_be_bytes());
        heic[4..8].copy_from_slice(b"ftyp");
        heic[8..12].copy_from_slice(b"heic");
        let mut heif = vec![0u8; 20];
        heif[..4].copy_from_slice(&20u32.to_be_bytes());
        heif[4..8].copy_from_slice(b"ftyp");
        heif[8..12].copy_from_slice(b"mif1");
        let svg_raw = b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>";
        let svg_xml = b"<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<svg></svg>";

        let cases: Vec<(&str, &[u8], &str)> = vec![
            ("a.png", &png, "image/png"),
            ("a.jpg", &jpeg, "image/jpeg"),
            ("a.gif", gif, "image/gif"),
            ("a.webp", webp, "image/webp"),
            ("a.bmp", &bmp, "image/bmp"),
            ("a.ico", &ico, "image/x-icon"),
            ("a.avif", &avif, "image/avif"),
            ("a.heic", &heic, "image/heic"),
            ("a.heif", &heif, "image/heif"),
            ("a.svg", svg_raw, "image/svg+xml"),
            ("b.svg", svg_xml, "image/svg+xml"),
        ];
        for (name, bytes, expected_mime) in cases {
            let file = dir.0.join(name);
            fs::write(&file, bytes).unwrap();
            let res = image_read(file.to_str().unwrap(), None, 0, |_| None).unwrap();
            assert_eq!(res["mime"], expected_mime, "file={name}");
            assert_eq!(res["name"], name);
            assert_eq!(res["size"], bytes.len() as u64);
            assert_eq!(res["offset"], 0);
            assert_eq!(res["eof"], true);
            let decoded = super::super::decode_base64(res["data"].as_str().unwrap()).unwrap();
            assert_eq!(decoded, bytes, "file={name}");
        }

        // SVG magic in a non-.svg file must be rejected.
        let spoof_svg = dir.0.join("fake.txt");
        fs::write(&spoof_svg, svg_raw).unwrap();
        assert!(image_read(spoof_svg.to_str().unwrap(), None, 0, |_| None).is_err());

        // Plain text disguised as .png must be rejected.
        let spoof_png = dir.0.join("fake.png");
        fs::write(&spoof_png, b"not a png at all").unwrap();
        assert!(image_read(spoof_png.to_str().unwrap(), None, 0, |_| None).is_err());

        // Arbitrary XML with .svg extension (no <svg) must be rejected.
        let spoof_xml = dir.0.join("fake.svg");
        fs::write(&spoof_xml, b"<?xml version=\"1.0\"?><html></html>").unwrap();
        assert!(image_read(spoof_xml.to_str().unwrap(), None, 0, |_| None).is_err());

        // Plain text starting with "BM" must be rejected.
        let spoof_bmp = dir.0.join("fake.bmp");
        fs::write(
            &spoof_bmp,
            b"BMP text file not an actual bitmap image at all",
        )
        .unwrap();
        assert!(image_read(spoof_bmp.to_str().unwrap(), None, 0, |_| None).is_err());

        // Empty file rejected.
        let empty = dir.0.join("empty.png");
        fs::write(&empty, b"").unwrap();
        assert!(image_read(empty.to_str().unwrap(), None, 0, |_| None).is_err());
    }

    #[test]
    fn streams_multi_chunk_images_over_384_kib() {
        let dir = TempDir::new("chunks");
        let file = dir.0.join("big.png");
        let mut payload = tiny_png();
        payload.resize(CHUNK_BYTES + 12345, 0x42);
        fs::write(&file, &payload).unwrap();

        let mut received = Vec::new();
        let mut offset = 0u64;
        let mut chunks = 0usize;
        loop {
            let res = image_read(file.to_str().unwrap(), None, offset, |_| None).unwrap();
            assert_eq!(res["mime"], "image/png");
            assert_eq!(res["size"], payload.len() as u64);
            assert_eq!(res["offset"], offset);
            let bytes = super::super::decode_base64(res["data"].as_str().unwrap()).unwrap();
            assert!(!bytes.is_empty());
            received.extend_from_slice(&bytes);
            offset += bytes.len() as u64;
            chunks += 1;
            if res["eof"] == true {
                break;
            }
        }
        assert_eq!(chunks, 2);
        assert_eq!(received, payload);

        // Offset past EOF is rejected.
        assert!(
            image_read(
                file.to_str().unwrap(),
                None,
                payload.len() as u64 + 1,
                |_| None
            )
            .is_err()
        );
    }

    #[test]
    fn strips_file_uri_percent_decodes_and_rejects_control_chars() {
        let dir = TempDir::new("uri");
        let spaced = dir.0.join("my photo 한글.png");
        let png = tiny_png();
        fs::write(&spaced, &png).unwrap();

        let raw_path = spaced.to_str().unwrap().replace('\\', "/");
        let uri_path = if raw_path.starts_with('/') {
            raw_path
        } else {
            format!("/{raw_path}")
        };
        let encoded = uri_path
            .replace(' ', "%20")
            .replace("한글", "%ED%95%9C%EA%B8%80");
        let uri1 = format!("file://{encoded}#L1");
        let uri2 = format!("file://localhost{encoded}");
        for uri in [uri1, uri2] {
            let res = image_read(&uri, None, 0, |_| None).unwrap();
            assert_eq!(res["mime"], "image/png");
            assert_eq!(res["name"], "my photo 한글.png");
        }

        // Control chars, NUL (raw and percent-encoded), invalid percent, and remote file:// host rejected.
        for bad in [
            "file:///tmp/bad%00.png",
            "file:///tmp/bad%0a.png",
            "/tmp/bad\0.png",
            "/tmp/bad\n.png",
            "file:///tmp/bad%zz.png",
            "file://evil-host/tmp/a.png",
        ] {
            assert!(image_read(bad, None, 0, |_| None).is_err(), "bad={bad:?}");
        }
    }

    #[test]
    fn resolves_relative_paths_against_cwd_and_git_root() {
        let dir = TempDir::new("rel");
        let repo = dir.0.join("repo");
        let sub = repo.join("sub");
        fs::create_dir_all(sub.join("img")).unwrap();
        fs::create_dir_all(repo.join("docs")).unwrap();
        let cwd_img = sub.join("img/local.png");
        let root_img = repo.join("docs/root.png");
        fs::write(&cwd_img, tiny_png()).unwrap();
        fs::write(&root_img, tiny_png()).unwrap();

        // Direct relative to cwd
        let r1 = image_read("img/local.png", Some(&sub), 0, |_| Some(repo.clone())).unwrap();
        assert_eq!(r1["name"], "local.png");

        // Fallback to git root
        let r2 = image_read("docs/root.png", Some(&sub), 0, |_| Some(repo.clone())).unwrap();
        assert_eq!(r2["name"], "root.png");

        // Relative path without session cwd is rejected
        assert!(image_read("img/local.png", None, 0, |_| None).is_err());
    }

    #[test]
    fn rejects_sensitive_paths_directories_and_oversized_images() {
        let dir = TempDir::new("sec");
        for rel in [
            ".ssh/shot.png",
            ".gnupg/key.png",
            ".aws/cred.png",
            ".config/gh/hosts.png",
            "Library/Keychains/db.png",
            "secrets.enc",
            "secrets.key",
        ] {
            let p = dir.0.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, tiny_png()).unwrap();
            let err = image_read(p.to_str().unwrap(), None, 0, |_| None).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "rel={rel}");
        }

        // Symlink pointing into .ssh must also be rejected.
        #[cfg(unix)]
        {
            let link = dir.0.join("innocent.png");
            std::os::unix::fs::symlink(dir.0.join(".ssh/shot.png"), &link).unwrap();
            let err = image_read(link.to_str().unwrap(), None, 0, |_| None).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        }

        // Directory and character device rejected.
        let subdir = dir.0.join("folder.png");
        fs::create_dir_all(&subdir).unwrap();
        assert!(image_read(subdir.to_str().unwrap(), None, 0, |_| None).is_err());
        #[cfg(unix)]
        assert!(image_read("/dev/null", None, 0, |_| None).is_err());

        // >20 MiB rejected (sparse file avoids writing 20 MiB of zeros).
        let huge = dir.0.join("huge.png");
        let f = File::create(&huge).unwrap();
        f.set_len(MAX_IMAGE_READ_BYTES + 1).unwrap();
        drop(f);
        let err = image_read(huge.to_str().unwrap(), None, 0, |_| None).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains("20 MiB"));

        // Backend RPC wiring (capability + action deserialization + unknown field rejection).
        let backend = Backend::new(
            Weak::new(),
            Some(&dir.0),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "test".into(),
                instance_id: 1,
            },
        );
        let ok_img = dir.0.join("rpc.png");
        fs::write(&ok_img, tiny_png()).unwrap();
        let reply: Value = serde_json::from_str(
            &backend.request(&json!({"action":"media.image_read","path":ok_img}).to_string()),
        )
        .unwrap();
        assert_eq!(reply["ok"], true);
        assert_eq!(reply["data"]["mime"], "image/png");

        let unknown_field: Value = serde_json::from_str(
            &backend
                .request(&json!({"action":"media.image_read","path":ok_img,"extra":1}).to_string()),
        )
        .unwrap();
        assert_eq!(unknown_field["ok"], false);
    }
}
