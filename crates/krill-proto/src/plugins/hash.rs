//! Deterministic SHA-256 content tree hashing for Krill plugins (`krill-plugin-tree-v1`).
//!
//! Enforces strict safety caps (entry count, total bytes, path depth, no symlinks,
//! no case-fold collisions, no Windows reserved names) and detects concurrent file
//! mutations during hashing.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};

use ring::digest::{Context, SHA256};

use super::manifest::validate_relative_path;

/// Domain prefix hashed before sorted file records.
const TREE_HASH_PREFIX: &[u8] = b"krill-plugin-tree-v1\0";
/// Maximum files inside one plugin tree.
pub const MAX_TREE_ENTRIES: usize = 2_000;
/// Maximum total bytes across all files in one plugin tree (50 MiB).
pub const MAX_TREE_BYTES: u64 = 50 * 1024 * 1024;

/// Summary returned by [`compute_plugin_tree_hash`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginTreeDigest {
    /// 64-char lowercase hex SHA-256 of the entire sorted tree.
    pub content_hash: String,
    /// Per-file SHA-256 digests keyed by normalized POSIX relative path.
    pub file_hashes: BTreeMap<String, String>,
    /// Total file count included in the hash.
    pub file_count: usize,
    /// Total bytes hashed.
    pub total_bytes: u64,
}

/// Computes the deterministic SHA-256 hash of a plugin directory.
///
/// When `is_dev_folder` is `true`, `.git`, `.krill`, and `node_modules` directories
/// are skipped at any depth. For installed immutable trees, only a root `.git` entry
/// is skipped. Symlinks and special files are always rejected.
pub fn compute_plugin_tree_hash(root: &Path, is_dev_folder: bool) -> io::Result<PluginTreeDigest> {
    let root_meta = fs::symlink_metadata(root)?;
    if !root_meta.is_dir() || root_meta.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "plugin root must be a real directory",
        ));
    }

    let mut files: Vec<(String, PathBuf, u64)> = Vec::new();
    let mut lower_seen: BTreeSet<String> = BTreeSet::new();
    let mut total_bytes: u64 = 0;

    collect_entries(
        root,
        "",
        0,
        is_dev_folder,
        &mut files,
        &mut lower_seen,
        &mut total_bytes,
    )?;

    files.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));

    let mut tree_ctx = Context::new(&SHA256);
    tree_ctx.update(TREE_HASH_PREFIX);
    let mut file_hashes = BTreeMap::new();
    let mut buf = vec![0u8; 64 * 1024];

    for (rel, abs, expected_len) in &files {
        let rel_bytes = rel.as_bytes();
        let rel_len = u64::try_from(rel_bytes.len()).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, "relative path length overflow")
        })?;
        tree_ctx.update(&rel_len.to_be_bytes());
        tree_ctx.update(rel_bytes);
        tree_ctx.update(&expected_len.to_be_bytes());

        let mut file = File::open(abs)?;
        let mut file_ctx = Context::new(&SHA256);
        let mut read_total: u64 = 0;
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            let chunk = buf.get(..n).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "short read buffer slice")
            })?;
            tree_ctx.update(chunk);
            file_ctx.update(chunk);
            let n_u64 = u64::try_from(n)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "read length overflow"))?;
            read_total = read_total.checked_add(n_u64).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "file byte count overflow")
            })?;
        }
        if read_total != *expected_len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("plugin file '{rel}' changed while hashing"),
            ));
        }
        let f_digest = hex_lower(file_ctx.finish().as_ref());
        file_hashes.insert(rel.clone(), f_digest);
    }

    Ok(PluginTreeDigest {
        content_hash: hex_lower(tree_ctx.finish().as_ref()),
        file_hashes,
        file_count: files.len(),
        total_bytes,
    })
}

/// Validates and reads a single contained file within `root` up to `max_bytes`,
/// refusing symlinks and path escapes outside the canonicalized `root`.
pub fn read_contained_file(root: &Path, rel: &str, max_bytes: usize) -> io::Result<Vec<u8>> {
    validate_relative_path("path", rel)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.to_string()))?;
    let canon_root = fs::canonicalize(root)?;
    let mut cur = root.to_path_buf();
    for seg in rel.split('/') {
        cur.push(seg);
        let meta = fs::symlink_metadata(&cur)?;
        if meta.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "symlinks are forbidden inside plugins",
            ));
        }
    }
    let canon_file = fs::canonicalize(&cur)?;
    if !canon_file.starts_with(&canon_root) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "path escapes plugin root",
        ));
    }
    let meta = fs::metadata(&canon_file)?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "target is not a regular file",
        ));
    }
    let max_u64 = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    if meta.len() > max_u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("file '{rel}' exceeds {max_bytes} byte limit"),
        ));
    }
    let mut out = Vec::new();
    let file = File::open(&canon_file)?;
    file.take(max_u64.saturating_add(1)).read_to_end(&mut out)?;
    if out.len() > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("file '{rel}' exceeded {max_bytes} bytes while reading"),
        ));
    }
    Ok(out)
}

fn collect_entries(
    dir: &Path,
    prefix: &str,
    depth: usize,
    is_dev_folder: bool,
    files: &mut Vec<(String, PathBuf, u64)>,
    lower_seen: &mut BTreeSet<String>,
    total_bytes: &mut u64,
) -> io::Result<()> {
    if depth > 64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "plugin directory nesting exceeds 64 levels",
        ));
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "non-UTF-8 file name inside plugin",
            ));
        };
        if should_skip_entry(name, depth, is_dev_folder) {
            continue;
        }
        let rel = if prefix.is_empty() {
            name.to_owned()
        } else {
            format!("{prefix}/{name}")
        };
        validate_relative_path("entry", &rel)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
        let lower = rel.to_ascii_lowercase();
        if !lower_seen.insert(lower) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("case-insensitive path collision on '{rel}'"),
            ));
        }

        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        let ft = meta.file_type();
        if ft.is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("symlink forbidden in plugin: '{rel}'"),
            ));
        }
        if ft.is_dir() {
            let next_depth = depth.saturating_add(1);
            collect_entries(
                &path,
                &rel,
                next_depth,
                is_dev_folder,
                files,
                lower_seen,
                total_bytes,
            )?;
        } else if ft.is_file() {
            if files.len() >= MAX_TREE_ENTRIES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("plugin exceeds {MAX_TREE_ENTRIES} file limit"),
                ));
            }
            let next_total = total_bytes.checked_add(meta.len()).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "plugin size overflow")
            })?;
            if next_total > MAX_TREE_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("plugin exceeds {MAX_TREE_BYTES} byte limit"),
                ));
            }
            *total_bytes = next_total;
            files.push((rel, path, meta.len()));
        } else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("special file forbidden in plugin: '{rel}'"),
            ));
        }
    }
    Ok(())
}

fn should_skip_entry(name: &str, depth: usize, is_dev_folder: bool) -> bool {
    if name == ".git" && (depth == 0 || is_dev_folder) {
        return true;
    }
    if is_dev_folder && matches!(name, ".krill" | "node_modules" | ".DS_Store") {
        return true;
    }
    false
}

/// Encodes raw bytes into lowercase hex.
#[must_use]
pub fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len().saturating_mul(2));
    for &b in bytes {
        let hi = usize::from(b >> 4);
        let lo = usize::from(b & 0x0f);
        if let (Some(&c1), Some(&c2)) = (HEX.get(hi), HEX.get(lo)) {
            out.push(char::from(c1));
            out.push(char::from(c2));
        }
    }
    out
}

/// Returns `true` when `s` is a valid 64-char lowercase hex SHA-256 string.
#[must_use]
pub fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_hash_is_deterministic_and_detects_edits() {
        let dir = std::env::temp_dir().join(format!("krill-plugin-hash-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(dir.join("themes")).unwrap();
        fs::write(dir.join("krill-plugin.json"), b"{\"a\":1}").unwrap();
        fs::write(dir.join("themes/dark.json"), b"{\"b\":2}").unwrap();

        let d1 = compute_plugin_tree_hash(&dir, false).unwrap();
        let d2 = compute_plugin_tree_hash(&dir, false).unwrap();
        assert_eq!(d1.content_hash, d2.content_hash);
        assert!(is_valid_sha256_hex(&d1.content_hash));
        assert_eq!(d1.file_count, 2);

        fs::write(dir.join("themes/dark.json"), b"{\"b\":3}").unwrap();
        let d3 = compute_plugin_tree_hash(&dir, false).unwrap();
        assert_ne!(d1.content_hash, d3.content_hash);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn read_contained_file_blocks_escape() {
        let dir = std::env::temp_dir().join(format!("krill-plugin-read-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("ok.txt"), b"hello").unwrap();
        assert_eq!(read_contained_file(&dir, "ok.txt", 64).unwrap(), b"hello");
        assert!(read_contained_file(&dir, "../escape.txt", 64).is_err());
        fs::remove_dir_all(&dir).ok();
    }
}
