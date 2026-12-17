//! 선택한 CLI의 설치된 스킬·사용자 명령 메타데이터만 읽는다. 본문 실행·임의 경로 요청은 없다.
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

const MAX_ENTRIES: usize = 512;
const MAX_VISITS: usize = 4096;
const CATALOG_CACHE_TTL: Duration = Duration::from_secs(30);
const CATALOG_CACHE_CAP: usize = 32;

type CatalogKey = (PathBuf, PathBuf, String, Option<PathBuf>);
type CatalogCache = Mutex<HashMap<CatalogKey, CachedCatalog>>;

#[derive(Clone)]
struct CachedCatalog {
    at: Instant,
    watched: Vec<(PathBuf, Option<SystemTime>)>,
    value: serde_json::Value,
}

fn catalog_cache() -> &'static CatalogCache {
    static CACHE: OnceLock<CatalogCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn dir_mtime(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).ok().and_then(|m| m.modified().ok())
}

#[derive(Debug, Serialize)]
pub(super) struct Item {
    name: String,
    text: String,
    description: String,
    kind: &'static str,
    scope: &'static str,
}

struct Scan {
    items: BTreeMap<String, Item>,
    visited: HashSet<PathBuf>,
    watched: Vec<(PathBuf, Option<SystemTime>)>,
    remaining: usize,
    truncated: bool,
    frontmatter_names: bool,
}

fn insert_builtins(scan: &mut Scan, provider: &str) {
    let mut commands: Vec<(&'static str, &'static str)> = vec![
        ("clear", "Clear the conversation and start fresh"),
        ("compact", "Compact conversation context"),
        ("model", "Choose the model for this chat session"),
    ];
    match provider {
        "codex" => {
            commands.extend([
                (
                    "init",
                    "Create an AGENTS.md file with instructions for Codex",
                ),
                ("status", "Show current session configuration"),
                ("permissions", "Choose what Codex is allowed to do"),
                ("review", "Review changes and find issues"),
                ("diff", "Show git diff for the current workspace"),
            ]);
        }
        "agy" => {
            commands.extend([
                ("review", "Review changes and find issues"),
                ("plan", "Plan step-by-step before execution"),
                ("boost", "Deep multi-perspective verification"),
                ("goal", "Run an autonomous goal-driven loop"),
            ]);
        }
        "opencode" => {
            commands.extend([
                ("review", "Review changes and find issues"),
                ("init", "Create an AGENTS.md file"),
                ("undo", "Undo the last change"),
                ("redo", "Redo the last undone change"),
                ("share", "Share the current session"),
            ]);
        }
        "pi" | "omp" => {
            commands.extend([
                ("thinking", "Switch thinking level"),
                ("new", "Start a new conversation"),
                ("tree", "Navigate session branch tree"),
                ("fork", "Fork a new session from here"),
                ("session", "Show session info and usage"),
                ("settings", "Open settings"),
                ("reload", "Reload extensions, skills, and prompts"),
            ]);
        }
        "cursor" => {
            commands.push(("review", "Review changes and find issues"));
        }
        _ => {
            commands.extend([
                ("review", "Review changes and find issues"),
                ("init", "Create a CLAUDE.md file with instructions"),
                ("cost", "Show session token usage and cost"),
                ("doctor", "Check CLI environment diagnostics"),
            ]);
        }
    }
    for (name, description) in commands {
        let text = format!("/{name}");
        scan.items.insert(
            text.clone(),
            Item {
                name: name.into(),
                text,
                description: description.into(),
                kind: "Command",
                scope: "Built-in",
            },
        );
    }
}

/// 앞쪽(프로젝트)의 같은 호출명이 전역 항목보다 우선한다.
pub(super) fn load(
    home: &Path,
    cwd: &Path,
    agent: &str,
    config: Option<&Path>,
) -> serde_json::Value {
    let Some(provider) = krill_proto::agent::infer_provider(agent) else {
        return serde_json::json!({"agent":agent,"items":[],"supported":false,"truncated":false});
    };
    let cache_key = (
        home.to_path_buf(),
        cwd.to_path_buf(),
        provider.to_owned(),
        config.map(Path::to_path_buf),
    );
    {
        let guard = crate::session::lock(catalog_cache());
        if let Some(entry) = guard.get(&cache_key)
            && entry.at.elapsed() < CATALOG_CACHE_TTL
            && entry.watched.iter().all(|(p, m)| dir_mtime(p) == *m)
        {
            return entry.value.clone();
        }
    }
    let (directory, skill_prefix) = match provider {
        "claude" => (".claude", "/"),
        "codex" => (".codex", "$"),
        "agy" => (".agent", "/"),
        "cursor" => (".cursor", "/"),
        "opencode" => (".opencode", "/"),
        "pi" | "omp" => (".pi", "/skill:"),
        _ => {
            return serde_json::json!({"agent":agent,"items":[],"supported":false,"truncated":false});
        }
    };
    let shared_skills = matches!(provider, "codex" | "agy" | "opencode" | "pi" | "omp");
    let mut scan = Scan {
        items: BTreeMap::new(),
        visited: HashSet::new(),
        watched: Vec::new(),
        remaining: MAX_VISITS,
        truncated: false,
        frontmatter_names: provider != "claude",
    };
    insert_builtins(&mut scan, provider);
    // CLI가 부모 프로젝트의 지시도 읽으므로 가까운 작업 폴더부터 위로 찾는다.
    for parent in cwd.ancestors().take(32) {
        if parent == home {
            break;
        }
        scan.root(
            &parent.join(directory).join("skills"),
            true,
            skill_prefix,
            "Project",
        );
        if shared_skills {
            scan.root(
                &parent.join(".agents/skills"),
                true,
                skill_prefix,
                "Project",
            );
        }
        scan.root(
            &parent.join(directory).join("commands"),
            false,
            "/",
            "Project",
        );
        if provider == "opencode" {
            scan.root(&parent.join(".opencode/command"), false, "/", "Project");
        }
        if matches!(provider, "pi" | "omp") {
            scan.root(&parent.join(".pi/prompts"), false, "/", "Project");
        }
        if provider == "agy" {
            scan.root(&parent.join(".agent/workflows"), false, "/", "Project");
            scan.root(&parent.join(".agents/workflows"), false, "/", "Project");
            scan.root(
                &parent.join(".gemini/skills"),
                true,
                skill_prefix,
                "Project",
            );
            scan.root(
                &parent.join(".gemini/antigravity-cli/skills"),
                true,
                skill_prefix,
                "Project",
            );
        }
        if parent.join(".git").exists() {
            break;
        }
    }
    let global = config.map_or_else(|| home.join(directory), Path::to_path_buf);
    scan.root(&global.join("skills"), true, skill_prefix, "Global");
    if shared_skills {
        scan.root(&home.join(".agents/skills"), true, skill_prefix, "Global");
    }
    if provider == "codex" {
        scan.root(&global.join("prompts"), false, "/prompts:", "Global");
    } else {
        scan.root(&global.join("commands"), false, "/", "Global");
    }
    if matches!(provider, "pi" | "omp") {
        scan.root(&global.join("agent/skills"), true, skill_prefix, "Global");
        scan.root(&global.join("agent/prompts"), false, "/", "Global");
        scan.root(&global.join("prompts"), false, "/", "Global");
    }
    if provider == "opencode" {
        let global = config.map_or_else(|| home.join(".config/opencode"), Path::to_path_buf);
        scan.root(&global.join("skills"), true, skill_prefix, "Global");
        scan.root(&global.join("commands"), false, "/", "Global");
        scan.root(&global.join("command"), false, "/", "Global");
    }
    if provider == "agy" {
        if let Some(config) = config {
            for rel in [
                ".gemini/antigravity-cli/skills",
                ".gemini/antigravity-cli/builtin/skills",
                ".gemini/config/skills",
                ".gemini/antigravity/skills",
                ".gemini/skills",
            ] {
                scan.root(&config.join(rel), true, skill_prefix, "Global");
            }
        }
        for rel in [
            ".gemini/antigravity-cli/skills",
            ".gemini/antigravity-cli/builtin/skills",
            ".gemini/config/skills",
            ".gemini/antigravity/skills",
            ".gemini/skills",
            ".agents/skills",
        ] {
            scan.root(&home.join(rel), true, skill_prefix, "Global");
        }
        scan.root(
            &home.join(".gemini/antigravity/global_workflows"),
            false,
            "/",
            "Global",
        );
    }
    let value = serde_json::json!({"agent":provider,"items":scan.items.into_values().collect::<Vec<_>>(),"supported":true,"truncated":scan.truncated});
    let mut guard = crate::session::lock(catalog_cache());
    if guard.len() >= CATALOG_CACHE_CAP {
        guard.retain(|_, v| v.at.elapsed() < CATALOG_CACHE_TTL);
        if guard.len() >= CATALOG_CACHE_CAP
            && let Some(oldest) = guard
                .iter()
                .min_by_key(|(_, v)| v.at)
                .map(|(k, _)| k.clone())
        {
            guard.remove(&oldest);
        }
    }
    guard.insert(
        cache_key,
        CachedCatalog {
            at: Instant::now(),
            watched: scan.watched,
            value: value.clone(),
        },
    );
    value
}

impl Scan {
    fn root(&mut self, root: &Path, skills: bool, prefix: &str, scope: &'static str) {
        self.watched.push((root.to_path_buf(), dir_mtime(root)));
        self.walk(root, root, skills, prefix, scope, 0);
    }

    fn walk(
        &mut self,
        root: &Path,
        path: &Path,
        skills: bool,
        prefix: &str,
        scope: &'static str,
        depth: usize,
    ) {
        if self.remaining == 0 || self.items.len() >= MAX_ENTRIES {
            self.truncated = true;
            return;
        }
        self.remaining -= 1;
        let Ok(canonical) = fs::canonicalize(path) else {
            return;
        };
        if !self.visited.insert(canonical) {
            return;
        }
        if skills && path.join("SKILL.md").is_file() {
            self.add(
                &path.join("SKILL.md"),
                path.file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or_default(),
                prefix,
                "Skill",
                scope,
            );
            return;
        }
        if !skills && path.extension().is_some_and(|ext| ext == "md") {
            let name = path.strip_prefix(root).ok().map(|p| {
                p.with_extension("")
                    .iter()
                    .map(|s| s.to_string_lossy())
                    .collect::<Vec<_>>()
                    .join(":")
            });
            if let Some(name) = name {
                self.add(path, &name, prefix, "Command", scope);
            }
            return;
        }
        let Ok(entries) = fs::read_dir(path) else {
            return;
        };
        let mut paths: Vec<_> = entries
            .take(self.remaining.saturating_add(1))
            .filter_map(Result::ok)
            .map(|e| e.path())
            .collect();
        paths.sort();
        if depth >= 4 {
            self.truncated |= !paths.is_empty();
            return;
        }
        for child in paths {
            let Some(name) = child.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if matches!(name, ".git" | "node_modules")
                || (name.starts_with('.') && name != ".system")
            {
                continue;
            }
            self.walk(root, &child, skills, prefix, scope, depth + 1);
        }
    }

    fn add(
        &mut self,
        path: &Path,
        fallback: &str,
        prefix: &str,
        kind: &'static str,
        scope: &'static str,
    ) {
        let Ok(metadata) = fs::metadata(path) else {
            return;
        };
        if !metadata.is_file() || metadata.len() > 1024 * 1024 {
            return;
        }
        let Ok(file) = fs::File::open(path) else {
            return;
        };
        let mut bytes = Vec::new();
        if file.take(8192).read_to_end(&mut bytes).is_err() {
            return;
        }
        let content = String::from_utf8_lossy(&bytes);
        // agy hides `disable-slash-command: true` skills (swarm worker internals) from `/`.
        if kind == "Skill"
            && (field(&content, "user-invocable").is_some_and(|v| v.eq_ignore_ascii_case("false"))
                || field(&content, "disable-slash-command")
                    .is_some_and(|v| v.eq_ignore_ascii_case("true")))
        {
            return;
        }
        let frontmatter_name = if kind == "Skill" && self.frontmatter_names {
            field(&content, "name")
        } else {
            None
        };
        if frontmatter_name
            .as_deref()
            .is_some_and(|n| n.chars().any(char::is_control))
        {
            return;
        }
        let name = frontmatter_name
            .filter(|n| is_valid_slug(n))
            .unwrap_or_else(|| fallback.to_owned());
        if !is_valid_slug(&name) {
            return;
        }
        let text = format!("{prefix}{name}");
        let description = field(&content, "description")
            .unwrap_or_default()
            .chars()
            .take(320)
            .collect();
        self.items.entry(text.clone()).or_insert(Item {
            name,
            text,
            description,
            kind,
            scope,
        });
    }
}

fn field(content: &str, key: &str) -> Option<String> {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let mut lines = content.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    let mut lines = lines.take_while(|line| line.trim() != "---").peekable();
    while let Some(line) = lines.next() {
        if line.starts_with(char::is_whitespace) {
            continue;
        }
        let Some((name, raw)) = line.split_once(':') else {
            continue;
        };
        if name.trim() != key {
            continue;
        }
        let raw = raw.trim();
        if matches!(raw, ">" | "|" | ">-" | "|-") {
            let mut value = String::new();
            while lines
                .peek()
                .is_some_and(|line| line.starts_with(char::is_whitespace))
            {
                if let Some(line) = lines.next() {
                    value.push_str(line.trim());
                    value.push(' ');
                }
            }
            return Some(value.trim().to_owned());
        }
        return Some(raw.trim_matches(['\'', '"']).to_owned());
    }
    None
}

fn is_valid_slug(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || "-_.:".contains(c))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod sync_364_tests {
    use super::*;

    #[test]
    fn claude_uses_folder_slugs_and_agents_skills_while_non_slug_frontmatter_falls_back_and_trash_is_skipped()
     {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "krill-mobile-catalog-364-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        fs::remove_dir_all(&root).ok();
        let home = root.join("home");
        let repo = root.join("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();

        let write_skill = |rel: &str, body: &str| {
            let p = root.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, body).unwrap();
        };

        // Folder name vs frontmatter `name` + human-readable non-slug frontmatter `name` fallback.
        write_skill(
            "repo/.claude/skills/claude-folder-skill/SKILL.md",
            "---\nname: renamed-for-agy\ndescription: Claude skill\n---",
        );
        write_skill(
            "repo/.agents/skills/shared-agent-skill/SKILL.md",
            "---\nname: renamed-for-agy\ndescription: Shared skill\n---",
        );
        write_skill(
            "home/.agents/skills/gws-calendar/SKILL.md",
            "---\nname: Google Calendar\ndescription: Calendar helper\n---",
        );
        write_skill(
            "home/.claude/skills/gws-calendar/SKILL.md",
            "---\nname: Google Calendar\ndescription: Calendar helper\n---",
        );
        // `.trash` and other dot-directories excluded, while `.system` remains included.
        write_skill(
            "home/.codex/skills/.trash/deleted-skill/SKILL.md",
            "---\nname: deleted-skill\ndescription: Should be skipped\n---",
        );
        write_skill(
            "home/.codex/skills/.system/openai-docs/SKILL.md",
            "---\nname: openai-docs\ndescription: System skill\n---",
        );

        // Claude uses folder names (`claude-folder-skill`, `gws-calendar`) under `.claude/skills` and does not read `.agents/skills`.
        let claude = load(&home, &repo, "claude", None);
        let claude_items = claude["items"].as_array().unwrap();
        assert!(
            claude_items
                .iter()
                .any(|i| i["text"] == "/claude-folder-skill"),
            "claude must discover .claude/skills by folder slug: {claude_items:?}"
        );
        assert!(
            !claude_items
                .iter()
                .any(|i| i["text"] == "/shared-agent-skill"),
            "claude must not include .agents/skills: {claude_items:?}"
        );
        assert!(
            !claude_items.iter().any(|i| i["text"] == "/renamed-for-agy"),
            "claude must ignore frontmatter name override"
        );
        assert!(
            claude_items.iter().any(|i| i["text"] == "/gws-calendar"),
            "claude must discover home/.claude/skills/gws-calendar: {claude_items:?}"
        );

        // Agy prefers frontmatter `name` (`renamed-for-agy`) and falls back to folder slug (`gws-calendar`)
        // when frontmatter `name` contains spaces (`Google Calendar`).
        let agy = load(&home, &repo, "agy", None);
        let agy_items = agy["items"].as_array().unwrap();
        assert!(
            agy_items.iter().any(|i| i["text"] == "/renamed-for-agy"),
            "agy must use valid frontmatter name: {agy_items:?}"
        );
        assert!(
            agy_items.iter().any(|i| i["text"] == "/gws-calendar"),
            "agy must fall back to folder slug when frontmatter name has spaces: {agy_items:?}"
        );

        // Codex discovers `.system/openai-docs` and skips `.trash/deleted-skill`.
        let codex = load(&home, &repo, "codex", None);
        let codex_items = codex["items"].as_array().unwrap();
        assert!(
            codex_items.iter().any(|i| i["text"] == "$openai-docs"),
            "codex must keep .system skills: {codex_items:?}"
        );
        assert!(
            !codex_items.iter().any(|i| i["text"] == "$deleted-skill"),
            ".trash skills must be excluded: {codex_items:?}"
        );

        fs::remove_dir_all(&root).ok();
    }
}
