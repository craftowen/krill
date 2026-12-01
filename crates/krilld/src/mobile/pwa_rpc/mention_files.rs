//! Bounded filename discovery rooted at the selected session's cwd. No file bodies are read.
use super::{Value, bounded_command, invalid, json, mobile_git_command};
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Component, Path};
use std::time::{Duration, Instant};

const MAX_ITEMS: usize = 80;
const MAX_VISITS: usize = 4096;
const MAX_PATH: usize = 512;

/// Zero-dependency Unicode Standard §3.12 Hangul NFD→NFC syllable composition.
///
/// Folds decomposed Hangul Jamo (`L + V [+ T]` and `LV + T`, as stored by macOS NFD paths)
/// into NFC precomposed syllables (`U+AC00..=U+D7A3`) while leaving all other scalars intact.
pub(crate) fn compose_hangul_nfc(text: &str) -> String {
    const S_BASE: u32 = 0xAC00;
    const L_BASE: u32 = 0x1100;
    const L_COUNT: u32 = 19;
    const V_BASE: u32 = 0x1161;
    const V_COUNT: u32 = 21;
    const T_BASE: u32 = 0x11A7;
    const T_COUNT: u32 = 28;
    const N_COUNT: u32 = V_COUNT * T_COUNT;
    const S_COUNT: u32 = L_COUNT * N_COUNT;

    if text.is_ascii() || !text.chars().any(|c| ('\u{1100}'..='\u{11FF}').contains(&c)) {
        return text.to_owned();
    }

    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        let code = u32::from(ch);
        if (L_BASE..L_BASE + L_COUNT).contains(&code)
            && let Some(&next) = chars.peek()
            && (V_BASE..V_BASE + V_COUNT).contains(&u32::from(next))
        {
            chars.next();
            let l_index = code - L_BASE;
            let v_index = u32::from(next) - V_BASE;
            let mut t_index = 0;
            if let Some(&trail) = chars.peek() {
                let trail_code = u32::from(trail);
                if (T_BASE + 1..T_BASE + T_COUNT).contains(&trail_code) {
                    chars.next();
                    t_index = trail_code - T_BASE;
                }
            }
            let syllable = S_BASE + (l_index * V_COUNT + v_index) * T_COUNT + t_index;
            if let Some(composed) = char::from_u32(syllable) {
                out.push(composed);
                continue;
            }
        }
        if (S_BASE..S_BASE + S_COUNT).contains(&code)
            && (code - S_BASE).is_multiple_of(T_COUNT)
            && let Some(&trail) = chars.peek()
        {
            let trail_code = u32::from(trail);
            if (T_BASE + 1..T_BASE + T_COUNT).contains(&trail_code) {
                chars.next();
                if let Some(composed) = char::from_u32(code + (trail_code - T_BASE)) {
                    out.push(composed);
                    continue;
                }
            }
        }
        out.push(ch);
    }
    out
}

fn safe_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    !name.starts_with('.')
        && !name.chars().any(char::is_control)
        && !matches!(
            lower.as_str(),
            "target"
                | "build"
                | "dist"
                | "node_modules"
                | "vendor"
                | "coverage"
                | "secrets"
                | "credentials"
                | "id_rsa"
                | "id_ed25519"
        )
        && !lower.starts_with("credentials.")
        && !lower.starts_with("secrets.")
        && !Path::new(name).extension().is_some_and(|ext| {
            ["pem", "key", "p12", "pfx"]
                .iter()
                .any(|blocked| ext.eq_ignore_ascii_case(blocked))
        })
        && lower != "auth.json"
        && lower != "accounts.toml"
}

fn relative_file(root: &Path, path: &Path) -> Option<String> {
    let text = path.to_str()?;
    if text.len() > MAX_PATH
        || text.contains(':')
        || (cfg!(unix) && text.contains('\\'))
        || path.as_os_str().is_empty()
    {
        return None;
    }
    let mut candidate = root.to_owned();
    for component in path.components() {
        let Component::Normal(name) = component else {
            return None;
        };
        if !safe_name(name.to_str()?) {
            return None;
        }
        candidate.push(name);
        // Reject every symlink, including intermediate directories, before returning a relative name.
        if fs::symlink_metadata(&candidate)
            .ok()?
            .file_type()
            .is_symlink()
        {
            return None;
        }
    }
    let metadata = fs::symlink_metadata(&candidate).ok()?;
    if !metadata.is_file() || !candidate.canonicalize().ok()?.starts_with(root) {
        return None;
    }
    Some(text.replace(std::path::MAIN_SEPARATOR, "/"))
}

pub(super) fn load(cwd: &Path, query: &str) -> io::Result<Value> {
    if query.len() > 256
        || query.chars().any(char::is_control)
        || query.contains(['\\', ':'])
        || Path::new(query).is_absolute()
        || Path::new(query)
            .components()
            .any(|p| !matches!(p, Component::Normal(_)))
    {
        return Err(invalid());
    }
    let root = cwd.canonicalize()?;
    let query = compose_hangul_nfc(query).to_lowercase();
    let mut scan = Scan {
        root: &root,
        query: &query,
        paths: BTreeSet::new(),
        remaining: MAX_VISITS,
        truncated: false,
        deadline: Instant::now() + Duration::from_millis(150),
    };
    // Git handles nested ignore rules; `ls-files` paths are relative to the invocation cwd.
    let git = bounded_command(
        mobile_git_command(&root).args([
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
            "--",
            ".",
        ]),
        Duration::from_secs(2),
        1024 * 1024,
    );
    scan.deadline = Instant::now() + Duration::from_millis(150);
    if let Ok(bytes) = git {
        for raw in bytes.split(|b| *b == 0).filter(|p| !p.is_empty()) {
            if scan.paths.len() >= MAX_ITEMS || Instant::now() >= scan.deadline {
                scan.truncated = true;
                break;
            }
            let Ok(path) = std::str::from_utf8(raw) else {
                continue;
            };
            if !scan.matches_query(path) {
                continue;
            }
            if !scan.visit() {
                break;
            }
            scan.add_matched(Path::new(path));
        }
    } else if root.ancestors().any(|p| p.join(".git").exists()) {
        // A failed/oversized Git listing must not bypass its ignore rules via the fallback walk.
        scan.truncated = true;
    } else {
        scan.walk(Path::new(""), 0);
    }
    Ok(
        json!({"items":scan.paths.into_iter().map(|path| json!({"path":path})).collect::<Vec<_>>(),"truncated":scan.truncated}),
    )
}

struct Scan<'a> {
    root: &'a Path,
    query: &'a str,
    paths: BTreeSet<String>,
    remaining: usize,
    truncated: bool,
    deadline: Instant,
}

impl Scan<'_> {
    fn visit(&mut self) -> bool {
        if self.remaining == 0 || self.paths.len() >= MAX_ITEMS || Instant::now() >= self.deadline {
            self.truncated = true;
            return false;
        }
        self.remaining -= 1;
        true
    }

    fn matches_query(&self, path: &str) -> bool {
        self.query.is_empty()
            || compose_hangul_nfc(&path.replace(std::path::MAIN_SEPARATOR, "/"))
                .to_lowercase()
                .contains(self.query)
    }

    fn add_matched(&mut self, path: &Path) {
        if let Some(path) = relative_file(self.root, path) {
            self.paths.insert(path);
        }
    }

    fn add(&mut self, path: &Path) {
        if path.to_str().is_some_and(|p| self.matches_query(p)) {
            self.add_matched(path);
        }
    }

    fn walk(&mut self, relative: &Path, depth: usize) {
        let Ok(entries) = fs::read_dir(self.root.join(relative)) else {
            return;
        };
        let mut children = Vec::new();
        for entry in entries {
            if !self.visit() {
                return;
            }
            if let Ok(entry) = entry {
                children.push(entry);
            }
        }
        children.sort_by_key(std::fs::DirEntry::file_name);
        for child in children {
            if self.paths.len() >= MAX_ITEMS || Instant::now() >= self.deadline {
                self.truncated = true;
                return;
            }
            if !child.file_name().to_str().is_some_and(safe_name) {
                continue;
            }
            let Ok(kind) = child.file_type() else {
                continue;
            };
            let path = relative.join(child.file_name());
            if kind.is_dir() {
                if depth < 12 {
                    self.walk(&path, depth + 1);
                } else {
                    self.truncated = true;
                }
            } else if kind.is_file() {
                self.add(&path);
            }
        }
    }
}

#[cfg(test)]
mod tests;
