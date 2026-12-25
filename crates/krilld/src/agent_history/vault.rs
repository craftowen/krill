//! AI Vault(MK-181): Claude Code·Codex·Antigravity(`agy`)·`OpenCode` 멀티 에이전트 대화 기록 스캔 및 전문 검색.
//!
//! 요청 시에만 디스크를 읽으며 상주 워커·폴링·감시 프로세스를 두지 않는다.
//! 탐색 노드·바이트·시간 예산 안에서 대화 제목·요약·메시지 본문을 인덱싱하고,
//! 키워드·에이전트·경로 필터와 스니펫 추출·원클릭 재개 프로필 탐색을 수행한다.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File};
use std::hash::{Hash as _, Hasher as _};
use std::io::{self, BufRead as _, BufReader, Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::session::lock;

use krill_proto::agent_history::{
    MAX_ENTRIES, MAX_TEXT, SearchQuery, SearchSnapshot, VaultAgent, VaultHit, VaultTarget,
    is_absolute_history_path, is_claude_mem_cwd, is_claude_mem_project_dir,
};
use serde_json::Value;

const MAX_NODES: usize = 25_000;
const MAX_BYTES: usize = 64 * 1024 * 1024;
const FILE_BYTES: usize = 512 * 1024;
const SCAN_TIME: Duration = Duration::from_secs(3);
const SNIPPET_CHARS: usize = 140;
const TITLE_CHARS: usize = 120;
const MAX_CACHE_ENTRIES: usize = 2048;
/// Cumulative serialized byte budget for `SearchSnapshot`, staying well below
/// `krill_proto::ipc::MAX_FRAME` (1 MiB) so large search results truncate instead of `EMSGSIZE`.
const MAX_SEARCH_RESPONSE_BYTES: usize = 768 * 1024;

fn clamp_utf8_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.get(..end).unwrap_or_default().to_owned()
}

fn estimated_vault_hit_wire_bytes(hit: &VaultHit) -> usize {
    hit.id.len()
        + hit.cwd.len()
        + hit.title.len()
        + hit.summary.len()
        + hit.snippet.len()
        + hit.role.len()
        + 64
}

#[derive(Debug, Clone)]
struct CachedVaultDoc {
    mtime_ns: u128,
    size: u64,
    doc: VaultDoc,
    has_primary_title: bool,
    partial: bool,
    skipped: bool,
}

static VAULT_CACHE: LazyLock<Mutex<BTreeMap<PathBuf, CachedVaultDoc>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

#[cfg(all(test, unix))]
static VAULT_CACHE_HITS: AtomicUsize = AtomicUsize::new(0);

#[cfg(all(test, unix))]
pub(crate) fn vault_cache_hits_for_test() -> usize {
    VAULT_CACHE_HITS.load(Ordering::Relaxed)
}

fn file_stamp(path: &Path) -> Option<(u128, u64)> {
    let meta = fs::metadata(path).ok()?;
    let mtime_ns = meta
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    Some((mtime_ns, meta.len()))
}

fn file_mtime_ns(path: &Path) -> u128 {
    file_stamp(path).map_or(0, |(mtime_ns, _)| mtime_ns)
}

fn lookup_cached_doc(path: &Path, mtime_ns: u128, size: u64) -> Option<CachedVaultDoc> {
    let guard = VAULT_CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let entry = guard.get(path)?;
    if entry.mtime_ns == mtime_ns && entry.size == size {
        #[cfg(all(test, unix))]
        VAULT_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
        Some(entry.clone())
    } else {
        None
    }
}

/// 캐시가 붙드는 힙 총량 상한(데몬 메모리 예산 보호). 항목 수 상한과 별개로 바이트로 막는다.
const MAX_CACHE_BYTES: usize = 8 * 1024 * 1024;
static VAULT_CACHE_BYTES: AtomicUsize = AtomicUsize::new(0);

/// jemalloc이 `bytes` 요청에 실제로 잡는 크기. 크기 등급은 2배 구간마다 4단계이고, 간격은 16바이트에서
/// 16KiB 페이지까지다(aarch64 macOS 실측: 585,120B 요청은 589,824B).
fn allocation(bytes: usize) -> usize {
    match bytes {
        0 => 0,
        1..=8 => 8,
        _ => bytes.next_multiple_of((bytes.next_power_of_two() / 8).clamp(16, 16 * 1024)),
    }
}

impl CachedVaultDoc {
    /// 맵 슬롯·경로 키·문자열·메시지 버퍼를 할당 크기로 센 항목의 힙. 짧은 메시지는 본문보다 구조가 크다.
    fn heap_bytes(&self, key: &Path) -> usize {
        let string = |s: &String| allocation(s.capacity());
        let doc = &self.doc;
        size_of::<(PathBuf, Self)>()
            + allocation(key.as_os_str().len())
            + string(&doc.id)
            + string(&doc.cwd)
            + string(&doc.title)
            + string(&doc.summary)
            + allocation(doc.messages.capacity() * size_of::<(String, String)>())
            + doc
                .messages
                .iter()
                .map(|(role, text)| string(role) + string(text))
                .sum::<usize>()
    }
}

fn store_cached_doc(path: &Path, entry: CachedVaultDoc) {
    store_cached_doc_capped(path, entry, MAX_CACHE_BYTES);
}

fn store_cached_doc_capped(path: &Path, entry: CachedVaultDoc, max_bytes: usize) {
    let mut guard = VAULT_CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // 락을 잡은 채로만 합계를 바꾼다.
    if let Some(old) = guard.remove(path) {
        VAULT_CACHE_BYTES.fetch_sub(old.heap_bytes(path), Ordering::Relaxed);
    }
    let bytes = entry.heap_bytes(path);
    if bytes > max_bytes {
        return;
    }
    while (guard.len() >= MAX_CACHE_ENTRIES
        || VAULT_CACHE_BYTES.load(Ordering::Relaxed) + bytes > max_bytes)
        && let Some(first_key) = guard.keys().next().cloned()
    {
        if let Some(evicted) = guard.remove(&first_key) {
            VAULT_CACHE_BYTES.fetch_sub(evicted.heap_bytes(&first_key), Ordering::Relaxed);
        }
    }
    VAULT_CACHE_BYTES.fetch_add(bytes, Ordering::Relaxed);
    guard.insert(path.to_path_buf(), entry);
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub(crate) struct VaultRoots {
    pub claude: Vec<PathBuf>,
    pub codex: Vec<PathBuf>,
    pub agy: Vec<PathBuf>,
    pub opencode: Vec<PathBuf>,
    pub pi: Vec<PathBuf>,
}

impl VaultRoots {
    fn push_unique(list: &mut Vec<PathBuf>, path: PathBuf) {
        if path.is_absolute() && !list.contains(&path) {
            list.push(path);
        }
    }
}

pub(crate) fn valid_target(target: &VaultTarget) -> bool {
    crate::agent::control::valid_session_id(&target.id)
        && !target.cwd.is_empty()
        && target.cwd.len() <= MAX_TEXT
        && Path::new(&target.cwd).is_absolute()
        && !target.cwd.contains('\0')
}

pub(crate) fn search(state_dir: Option<&Path>, query: &SearchQuery) -> SearchSnapshot {
    let roots = collect_roots(state_dir);
    search_in(&roots, query)
}

const ROOTS_CACHE_TTL: Duration = Duration::from_secs(4);
const MAX_ROOTS_CACHE_ENTRIES: usize = 32;

#[derive(Clone, PartialEq, Eq)]
struct RootsCacheEntry {
    at: Instant,
    accounts_stamp: Option<(Option<SystemTime>, u64)>,
    roots: VaultRoots,
}

fn roots_env_fingerprint(home: Option<&Path>) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    home.hash(&mut hasher);
    for var in [
        "CLAUDE_CONFIG_DIR",
        "CODEX_HOME",
        "ANTIGRAVITY_CLI_HOME",
        "AGY_HOME",
        "OPENCODE_CONFIG_DIR",
        "OPENCODE_DATA_DIR",
        "XDG_DATA_HOME",
        "PI_CODING_AGENT_SESSION_DIR",
        "PI_CODING_AGENT_DIR",
    ] {
        std::env::var_os(var).hash(&mut hasher);
    }
    hasher.finish()
}

fn accounts_file_stamp(home: &Path, state_dir: Option<&Path>) -> Option<(Option<SystemTime>, u64)> {
    let path = crate::usage::accounts::config_path(home, state_dir);
    let meta = fs::metadata(path).ok()?;
    Some((meta.modified().ok(), meta.len()))
}

type RootsCacheMap = HashMap<(Option<PathBuf>, u64), RootsCacheEntry>;

pub(super) fn collect_roots(state_dir: Option<&Path>) -> VaultRoots {
    static CACHE: LazyLock<Mutex<RootsCacheMap>> = LazyLock::new(Mutex::default);

    let home = krill_proto::os::home_dir();
    let home_ref = home.as_deref().unwrap_or_else(|| Path::new(""));
    let env_fp = roots_env_fingerprint(home.as_deref());
    let key = (state_dir.map(Path::to_path_buf), env_fp);
    let accounts_stamp = accounts_file_stamp(home_ref, state_dir);
    {
        let cache = lock(&CACHE);
        if let Some(entry) = cache.get(&key)
            && entry.at.elapsed() < ROOTS_CACHE_TTL
            && entry.accounts_stamp == accounts_stamp
        {
            return entry.roots.clone();
        }
    }

    let env_or_home = |var: &str, default_rel: &str| {
        std::env::var_os(var)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(default_rel)))
    };
    let mut roots = VaultRoots::default();
    if let Some(p) = env_or_home("CLAUDE_CONFIG_DIR", ".claude") {
        VaultRoots::push_unique(&mut roots.claude, p);
    }
    if let Some(p) = env_or_home("CODEX_HOME", ".codex") {
        VaultRoots::push_unique(&mut roots.codex, p);
    }
    if let Some(p) = std::env::var_os("ANTIGRAVITY_CLI_HOME")
        .or_else(|| std::env::var_os("AGY_HOME"))
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
    {
        VaultRoots::push_unique(&mut roots.agy, p);
    } else if let Some(h) = &home {
        VaultRoots::push_unique(&mut roots.agy, h.join(".gemini/antigravity-cli"));
        VaultRoots::push_unique(&mut roots.agy, h.join(".gemini/antigravity"));
    }
    if let Some(p) = std::env::var_os("OPENCODE_CONFIG_DIR")
        .or_else(|| std::env::var_os("OPENCODE_DATA_DIR"))
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
    {
        VaultRoots::push_unique(&mut roots.opencode, p);
    }
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
    {
        VaultRoots::push_unique(&mut roots.opencode, xdg.join("opencode"));
    }
    if let Some(h) = &home {
        VaultRoots::push_unique(&mut roots.opencode, h.join(".local/share/opencode"));
        VaultRoots::push_unique(&mut roots.opencode, h.join(".config/opencode"));
    }
    if let Some(p) = std::env::var_os("PI_CODING_AGENT_SESSION_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
    {
        VaultRoots::push_unique(&mut roots.pi, p);
    }
    if let Some(p) = env_or_home("PI_CODING_AGENT_DIR", ".pi/agent") {
        VaultRoots::push_unique(&mut roots.pi, p);
    }

    let accounts = crate::usage::accounts::load_file(home_ref, state_dir);
    add_account_roots(&mut roots, &accounts, state_dir);

    let mut cache = lock(&CACHE);
    if cache.len() >= MAX_ROOTS_CACHE_ENTRIES && !cache.contains_key(&key) {
        cache.retain(|_, v| v.at.elapsed() < ROOTS_CACHE_TTL);
        if cache.len() >= MAX_ROOTS_CACHE_ENTRIES {
            cache.clear();
        }
    }
    cache.insert(
        key,
        RootsCacheEntry {
            at: Instant::now(),
            accounts_stamp,
            roots: roots.clone(),
        },
    );
    roots
}

fn add_account_roots(
    roots: &mut VaultRoots,
    accounts: &crate::usage::accounts::AccountsFile,
    state_dir: Option<&Path>,
) {
    for account in &accounts.accounts {
        let dir = account.config_dir();
        if !dir.is_absolute() {
            continue;
        }
        let path = dir.to_path_buf();
        if account.provider.eq_ignore_ascii_case("claude") {
            VaultRoots::push_unique(&mut roots.claude, path);
        } else if account.provider.eq_ignore_ascii_case("codex") {
            VaultRoots::push_unique(&mut roots.codex, path);
        } else if account.provider.eq_ignore_ascii_case("agy")
            || account.provider.eq_ignore_ascii_case("antigravity")
        {
            VaultRoots::push_unique(&mut roots.agy, path);
        } else if account.provider.eq_ignore_ascii_case("opencode") {
            VaultRoots::push_unique(&mut roots.opencode, path);
        } else if account.provider.eq_ignore_ascii_case("pi") {
            VaultRoots::push_unique(&mut roots.pi, path);
        }
    }
    if let Some(state) = state_dir {
        let profiles = state.join("profiles");
        for (sub, target) in [
            ("claude", &mut roots.claude),
            ("codex", &mut roots.codex),
            ("agy", &mut roots.agy),
            ("opencode", &mut roots.opencode),
            ("pi", &mut roots.pi),
        ] {
            if let Ok(entries) = fs::read_dir(profiles.join(sub)) {
                for item in entries.take(64).flatten() {
                    if item.file_type().is_ok_and(|k| k.is_dir()) {
                        VaultRoots::push_unique(target, item.path());
                    }
                }
            }
        }
    }
}

/// 볼트 재개 시 해당 대화가 실제로 들어 있는 격리 프로필 디렉터리를 찾는다.
#[cfg(test)]
#[cfg(unix)]
pub(crate) fn profile_dir_for_vault_target(
    accounts: &crate::usage::accounts::AccountsFile,
    target: &VaultTarget,
    host: Option<&Path>,
) -> Option<PathBuf> {
    profile_dir_for_vault_target_in(accounts, target, host, None)
}

pub(crate) fn profile_dir_for_vault_target_in(
    accounts: &crate::usage::accounts::AccountsFile,
    target: &VaultTarget,
    host: Option<&Path>,
    state_dir: Option<&Path>,
) -> Option<PathBuf> {
    if matches!(target.agent, VaultAgent::Claude | VaultAgent::Codex) {
        let entry = krill_proto::agent_history::Entry {
            agent: if target.agent == VaultAgent::Claude {
                krill_proto::agent_history::Agent::Claude
            } else {
                krill_proto::agent_history::Agent::Codex
            },
            id: target.id.clone(),
            cwd: target.cwd.clone(),
            modified: target.modified,
        };
        let found = match host {
            Some(h) => super::profile_dir_for_entry_in(accounts, &entry, h),
            None => super::profile_dir_for_entry(accounts, &entry),
        };
        if found.is_some() {
            return found;
        }
    } else {
        if let Some(h) = host
            && root_contains_target(h, target)
        {
            return Some(h.to_path_buf());
        }
        for account in &accounts.accounts {
            let dir = account.config_dir();
            if !dir.is_absolute() {
                continue;
            }
            let matches_provider = match target.agent {
                VaultAgent::Claude => account.provider.eq_ignore_ascii_case("claude"),
                VaultAgent::Codex => account.provider.eq_ignore_ascii_case("codex"),
                VaultAgent::Agy => {
                    account.provider.eq_ignore_ascii_case("agy")
                        || account.provider.eq_ignore_ascii_case("antigravity")
                }
                VaultAgent::OpenCode => account.provider.eq_ignore_ascii_case("opencode"),
                VaultAgent::Pi => account.provider.eq_ignore_ascii_case("pi"),
            };
            if matches_provider && root_contains_target(dir, target) {
                return Some(dir.to_path_buf());
            }
        }
    }
    if let Some(state) = state_dir {
        let sub = match target.agent {
            VaultAgent::Claude => "claude",
            VaultAgent::Codex => "codex",
            VaultAgent::Agy => "agy",
            VaultAgent::OpenCode => "opencode",
            VaultAgent::Pi => "pi",
        };
        if let Ok(entries) = fs::read_dir(state.join("profiles").join(sub)) {
            for item in entries.take(64).flatten() {
                if item.file_type().is_ok_and(|k| k.is_dir()) {
                    let path = item.path();
                    if root_contains_target(&path, target) {
                        return Some(path);
                    }
                }
            }
        }
    }
    None
}

pub(crate) fn agy_candidate_dirs(dir: &Path, include_sibling: bool) -> Vec<PathBuf> {
    let is_agy_leaf = dir
        .file_name()
        .is_some_and(|n| n == "antigravity-cli" || n == "antigravity");
    let mut dirs = vec![dir.to_path_buf()];
    if !is_agy_leaf {
        dirs.extend([
            dir.join(".gemini/antigravity-cli"),
            dir.join(".gemini/antigravity"),
            dir.join(".gemini"),
            dir.join("antigravity-cli"),
            dir.join("antigravity"),
        ]);
    }
    if include_sibling
        && dir.file_name().is_some_and(|n| n == "antigravity-cli")
        && let Some(parent) = dir.parent()
    {
        dirs.push(parent.join("antigravity"));
    }
    dirs
}

pub(super) fn opencode_candidate_bases(dir: &Path) -> Vec<PathBuf> {
    let mut bases = Vec::new();
    for sub in [
        "storage/session",
        "session",
        "sessions",
        "data/opencode/storage/session",
        "data/opencode/session",
        "data/opencode/sessions",
        "data/storage/session",
        "data/session",
        "data/sessions",
    ] {
        bases.push(dir.join(sub));
    }
    if dir.ends_with(".config/opencode")
        && let Some(home) = dir.parent().and_then(Path::parent)
    {
        for sub in ["storage/session", "session", "sessions"] {
            bases.push(home.join(".local/share/opencode").join(sub));
        }
    }
    bases
}

pub(super) fn pi_session_dirs(dir: &Path) -> Vec<PathBuf> {
    let sessions = dir.join("sessions");
    if sessions.is_dir() {
        vec![sessions]
    } else if dir.is_dir() {
        vec![dir.to_path_buf()]
    } else {
        vec![sessions, dir.to_path_buf()]
    }
}

pub(super) fn pi_file_matches_id(file_name: &str, sid: &str) -> bool {
    let Some(stem) = file_name.strip_suffix(".jsonl") else {
        return false;
    };
    stem == sid
        || stem
            .strip_suffix(sid)
            .is_some_and(|prefix| prefix.ends_with('_'))
}

fn root_contains_target(dir: &Path, target: &VaultTarget) -> bool {
    match target.agent {
        VaultAgent::Claude => super::profile_contains_entry(
            dir,
            &krill_proto::agent_history::Entry {
                agent: krill_proto::agent_history::Agent::Claude,
                id: target.id.clone(),
                cwd: target.cwd.clone(),
                modified: target.modified,
            },
        ),
        VaultAgent::Codex => super::profile_contains_entry(
            dir,
            &krill_proto::agent_history::Entry {
                agent: krill_proto::agent_history::Agent::Codex,
                id: target.id.clone(),
                cwd: target.cwd.clone(),
                modified: target.modified,
            },
        ),
        VaultAgent::Agy => agy_candidate_dirs(dir, true).into_iter().any(|cand| {
            cand.join("brain").join(&target.id).is_dir()
                || cand
                    .join("sessions")
                    .join(format!("{}.jsonl", target.id))
                    .is_file()
                || cand
                    .join("conversations")
                    .join(format!("{}.db", target.id))
                    .is_file()
                || cand
                    .join("annotations")
                    .join(format!("{}.pbtxt", target.id))
                    .is_file()
        }),
        VaultAgent::OpenCode => {
            for path in super::opencode_sqlite::candidates(dir) {
                if super::opencode_sqlite::read(&path, Some(&target.id), false).is_ok_and(|batch| {
                    batch.sessions.iter().any(|session| {
                        target.cwd.is_empty()
                            || (krill_proto::agent_history::path_inside_or_equal(
                                &session.cwd,
                                &target.cwd,
                            ) && krill_proto::agent_history::path_inside_or_equal(
                                &target.cwd,
                                &session.cwd,
                            ))
                    })
                }) {
                    return true;
                }
            }
            for base in opencode_candidate_bases(dir) {
                if base.join(format!("{}.json", target.id)).is_file()
                    || base.join(format!("{}.jsonl", target.id)).is_file()
                {
                    return true;
                }
                if let Ok(listing) = fs::read_dir(&base) {
                    for group in listing.take(256).flatten() {
                        if group.file_type().is_ok_and(|k| k.is_dir())
                            && (group.path().join(format!("{}.json", target.id)).is_file()
                                || group.path().join(format!("{}.jsonl", target.id)).is_file())
                        {
                            return true;
                        }
                    }
                }
            }
            false
        }
        VaultAgent::Pi => {
            for base in pi_session_dirs(dir) {
                let Ok(listing) = fs::read_dir(&base) else {
                    continue;
                };
                for entry in listing.take(512).flatten() {
                    let Ok(ft) = entry.file_type() else {
                        continue;
                    };
                    if ft.is_symlink() {
                        continue;
                    }
                    if ft.is_file() {
                        let name = entry.file_name();
                        if pi_file_matches_id(&name.to_string_lossy(), &target.id) {
                            return true;
                        }
                    } else if ft.is_dir()
                        && let Ok(files) = fs::read_dir(entry.path())
                    {
                        for file in files.take(512).flatten() {
                            if file.file_type().is_ok_and(|t| t.is_file())
                                && pi_file_matches_id(
                                    &file.file_name().to_string_lossy(),
                                    &target.id,
                                )
                            {
                                return true;
                            }
                        }
                    }
                }
            }
            false
        }
    }
}

pub(crate) fn search_in(roots: &VaultRoots, query: &SearchQuery) -> SearchSnapshot {
    search_in_with_budget(roots, query, SCAN_TIME)
}

#[cfg(all(test, unix))]
pub(crate) fn search_in_with_time_budget(
    roots: &VaultRoots,
    query: &SearchQuery,
    scan_time: Duration,
) -> SearchSnapshot {
    search_in_with_budget(roots, query, scan_time)
}

fn search_in_with_budget(
    roots: &VaultRoots,
    query: &SearchQuery,
    scan_time: Duration,
) -> SearchSnapshot {
    let parsed_query = ParsedQuery::parse(query);
    let mut indexer = Indexer {
        docs: BTreeMap::new(),
        nodes: 0,
        bytes: 0,
        start: Instant::now(),
        scan_time,
        truncated: false,
        skipped: false,
    };

    let wants =
        |agent: VaultAgent| parsed_query.agents.is_empty() || parsed_query.agents.contains(&agent);
    if wants(VaultAgent::Claude) {
        for root in &roots.claude {
            indexer.scan_claude(root);
        }
    }
    if wants(VaultAgent::Codex) {
        for root in &roots.codex {
            indexer.scan_codex(root);
        }
    }
    if wants(VaultAgent::Agy) {
        for root in &roots.agy {
            indexer.scan_agy(root);
        }
    }
    if wants(VaultAgent::OpenCode) {
        for root in &roots.opencode {
            indexer.scan_opencode(root);
        }
    }
    if wants(VaultAgent::Pi) {
        for root in &roots.pi {
            indexer.scan_pi(root);
        }
    }

    let mut hits: Vec<VaultHit> = indexer
        .docs
        .into_values()
        .filter(|doc| parsed_query.matches_path(&doc.cwd))
        .filter_map(|doc| parsed_query.evaluate(&doc))
        .collect();

    if parsed_query.terms.is_empty() {
        hits.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| a.id.cmp(&b.id)));
    } else {
        hits.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then_with(|| b.modified.cmp(&a.modified))
                .then_with(|| a.id.cmp(&b.id))
        });
    }

    let limit = if query.limit == 0 {
        MAX_ENTRIES
    } else {
        usize::from(query.limit).min(MAX_ENTRIES)
    };
    let mut truncated = indexer.truncated || hits.len() > limit;
    let mut kept = Vec::with_capacity(hits.len().min(limit));
    let mut used_bytes = 0usize;
    for hit in hits.into_iter().take(limit) {
        let size = estimated_vault_hit_wire_bytes(&hit);
        if !kept.is_empty() && used_bytes.saturating_add(size) > MAX_SEARCH_RESPONSE_BYTES {
            truncated = true;
            break;
        }
        used_bytes = used_bytes.saturating_add(size);
        kept.push(hit);
    }

    SearchSnapshot {
        hits: kept,
        truncated,
        skipped: indexer.skipped,
    }
}

#[derive(Debug, Clone)]
struct VaultDoc {
    agent: VaultAgent,
    id: String,
    cwd: String,
    modified: u64,
    title: String,
    summary: String,
    messages: Vec<(String, String)>,
}

struct ParsedQuery {
    raw_lower: String,
    terms: Vec<String>,
    agents: BTreeSet<VaultAgent>,
    paths: Vec<String>,
}

impl ParsedQuery {
    fn parse(req: &SearchQuery) -> Self {
        let mut agents: BTreeSet<VaultAgent> = req.agents.iter().copied().collect();
        let mut paths: Vec<String> = req
            .paths
            .iter()
            .filter(|p| !p.is_empty())
            .cloned()
            .collect();
        let mut terms = Vec::new();
        for token in req.query.split_whitespace() {
            if let Some(rest) = token.strip_prefix("agent:")
                && let Some(a) = VaultAgent::parse(rest)
            {
                agents.insert(a);
                continue;
            }
            if let Some(rest) = token
                .strip_prefix("path:")
                .or_else(|| token.strip_prefix("repo:"))
            {
                // Native identity lookup needs the original spelling, particularly
                // in Windows directories with case sensitivity enabled.
                if !rest.is_empty() {
                    paths.push(rest.to_owned());
                }
                continue;
            }
            let lower = token.to_lowercase();
            if !lower.is_empty() {
                terms.push(lower);
            }
        }
        let raw_lower = terms.join(" ");
        Self {
            raw_lower,
            terms,
            agents,
            paths,
        }
    }

    fn matches_path(&self, cwd: &str) -> bool {
        if self.paths.is_empty() {
            return true;
        }
        let clean_cwd = strip_windows_verbatim(cwd);
        self.paths.iter().any(|filter| {
            let clean_filter = strip_windows_verbatim(filter);
            if krill_proto::agent_history::is_absolute_history_path(&clean_filter) {
                krill_proto::agent_history::path_inside_or_equal(&clean_cwd, &clean_filter)
            } else {
                normalize_path(&clean_cwd)
                    .to_lowercase()
                    .contains(&filter.to_lowercase())
            }
        })
    }

    fn evaluate(&self, doc: &VaultDoc) -> Option<VaultHit> {
        let title = if doc.title.is_empty() {
            doc.id.clone()
        } else {
            doc.title.clone()
        };
        if self.terms.is_empty() {
            let snippet = if doc.summary.is_empty() {
                truncate_chars(&one_line(&title), SNIPPET_CHARS)
            } else {
                truncate_chars(&one_line(&doc.summary), SNIPPET_CHARS)
            };
            return Some(VaultHit {
                agent: doc.agent,
                id: clamp_utf8_bytes(&doc.id, MAX_TEXT),
                cwd: clamp_utf8_bytes(&doc.cwd, MAX_TEXT),
                modified: doc.modified,
                title: truncate_chars(&one_line(&title), TITLE_CHARS),
                summary: truncate_chars(&one_line(&doc.summary), SNIPPET_CHARS),
                snippet,
                role: String::new(),
                score: 0,
            });
        }

        let title_lower = title.to_lowercase();
        let summary_lower = doc.summary.to_lowercase();
        let cwd_lower = doc.cwd.to_lowercase();
        let id_lower = doc.id.to_lowercase();
        let msg_lowers: Vec<(&str, &str, String)> = doc
            .messages
            .iter()
            .map(|(r, t)| (r.as_str(), t.as_str(), t.to_lowercase()))
            .collect();

        // 모든 검색어 토큰이 문서 어딘가(제목·요약·본문·경로·ID)에 등장해야 한다.
        for term in &self.terms {
            let found = title_lower.contains(term)
                || summary_lower.contains(term)
                || cwd_lower.contains(term)
                || id_lower.contains(term)
                || msg_lowers.iter().any(|(_, _, lower)| lower.contains(term));
            if !found {
                return None;
            }
        }

        let mut score = 0u32;
        let mut title_hits = 0u32;
        let mut summary_hits = 0u32;
        for term in &self.terms {
            if title_lower.contains(term) {
                score = score.saturating_add(100);
                title_hits = title_hits.saturating_add(1);
            }
            if summary_lower.contains(term) {
                score = score.saturating_add(60);
                summary_hits = summary_hits.saturating_add(1);
            }
            if cwd_lower.contains(term) || id_lower.contains(term) {
                score = score.saturating_add(20);
            }
        }
        if self.terms.len() > 1 {
            if title_lower.contains(&self.raw_lower) {
                score = score.saturating_add(50);
            }
            if summary_lower.contains(&self.raw_lower) {
                score = score.saturating_add(30);
            }
        }

        let mut best_msg: Option<(&str, &str, u32)> = None;
        for (role, raw_text, lower) in &msg_lowers {
            let mut msg_score = 0u32;
            for term in &self.terms {
                if lower.contains(term) {
                    msg_score = msg_score.saturating_add(40);
                }
            }
            if msg_score > 0 {
                if self.terms.len() > 1 && lower.contains(&self.raw_lower) {
                    msg_score = msg_score.saturating_add(35);
                }
                if *role == "user" || *role == "assistant" {
                    msg_score = msg_score.saturating_add(5);
                }
                if best_msg.is_none_or(|(_, _, prev)| msg_score > prev) {
                    best_msg = Some((*role, *raw_text, msg_score));
                }
            }
        }

        if let Some((_, _, msg_score)) = best_msg {
            score = score.saturating_add(msg_score);
        }

        let (role, snippet) = if let Some((r, text, _)) = best_msg {
            (
                clamp_utf8_bytes(r, MAX_TEXT),
                extract_snippet(text, &self.terms),
            )
        } else if summary_hits > 0 {
            (
                "summary".to_owned(),
                extract_snippet(&doc.summary, &self.terms),
            )
        } else if title_hits > 0 {
            ("title".to_owned(), extract_snippet(&title, &self.terms))
        } else {
            (
                "path".to_owned(),
                truncate_chars(&one_line(&doc.cwd), SNIPPET_CHARS),
            )
        };

        Some(VaultHit {
            agent: doc.agent,
            id: clamp_utf8_bytes(&doc.id, MAX_TEXT),
            cwd: clamp_utf8_bytes(&doc.cwd, MAX_TEXT),
            modified: doc.modified,
            title: truncate_chars(&one_line(&title), TITLE_CHARS),
            summary: truncate_chars(&one_line(&doc.summary), SNIPPET_CHARS),
            snippet,
            role,
            score: score.max(1),
        })
    }
}

/// Comparison only; never rewrite a transcript's stored filesystem path.
pub(crate) fn strip_windows_verbatim(path: &str) -> std::borrow::Cow<'_, str> {
    let trimmed = path.trim();
    for unc_prefix in [r"\\?\", "//?/"] {
        if let Some(after_qm) = trimmed.strip_prefix(unc_prefix)
            && let Some((tag, rest)) = after_qm.split_at_checked(4)
            && (tag.eq_ignore_ascii_case(r"unc\") || tag.eq_ignore_ascii_case("unc/"))
        {
            return std::borrow::Cow::Owned(format!(r"\\{rest}"));
        }
    }
    if let Some(rest) = trimmed
        .strip_prefix(r"\\?\")
        .or_else(|| trimmed.strip_prefix("//?/"))
    {
        return std::borrow::Cow::Borrowed(rest);
    }
    std::borrow::Cow::Borrowed(trimmed)
}

fn split_drive_tail(drive: u8, after_drive: &str) -> Option<String> {
    if !drive.is_ascii_alphabetic() {
        return None;
    }
    let ch = char::from(drive);
    if after_drive.is_empty() {
        return Some(format!("{ch}:/"));
    }
    after_drive
        .strip_prefix('/')
        .or_else(|| after_drive.strip_prefix('\\'))
        .map(|rest| format!("{ch}:/{rest}"))
}

/// Comparison only; maps MSYS (`/d/...`) or Cygwin (`/cygdrive/d/...`) drive paths to Windows syntax.
pub(crate) fn msys_or_cygwin_to_windows(path: &str) -> Option<String> {
    let s = path.trim();
    if let Some((prefix, rest)) = s.split_at_checked(10)
        && prefix.eq_ignore_ascii_case("/cygdrive/")
    {
        let drive = *rest.as_bytes().first()?;
        let after = rest.get(1..)?;
        return split_drive_tail(drive, after);
    }
    if let Some(rest) = s.strip_prefix('/') {
        let drive = *rest.as_bytes().first()?;
        let after = rest.get(1..)?;
        return split_drive_tail(drive, after);
    }
    None
}

/// Comparison only; never rewrite a transcript's stored filesystem path.
pub(crate) fn normalize_path(path: &str) -> String {
    let stripped = strip_windows_verbatim(path);
    #[cfg(windows)]
    if let Some(win) = msys_or_cygwin_to_windows(&stripped) {
        return krill_proto::agent_history::normalize_path_for_comparison(&win);
    }
    krill_proto::agent_history::normalize_path_for_comparison(&stripped)
}

fn one_line(s: &str) -> String {
    normalized_line(s, MAX_TEXT)
}

fn normalized_line(s: &str, limit: usize) -> String {
    let mut out = String::with_capacity(s.len().min(MAX_TEXT));
    let mut last_space = false;
    for ch in s.chars() {
        if ch.is_control() {
            if matches!(ch, '\n' | '\r' | '\t') && !last_space && !out.is_empty() {
                out.push(' ');
                last_space = true;
            }
            continue;
        }
        if ch.is_whitespace() {
            if !last_space && !out.is_empty() {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(ch);
            last_space = false;
        }
        if out.len() >= limit {
            break;
        }
    }
    out.trim().to_owned()
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    if out.len() > MAX_TEXT {
        out.clear();
        for ch in s.chars() {
            if out.len() + ch.len_utf8() > MAX_TEXT {
                break;
            }
            out.push(ch);
        }
    }
    out
}

fn extract_snippet(text: &str, terms: &[String]) -> String {
    // Search before applying the display cap: a hit may be beyond MAX_TEXT.
    let clean = normalized_line(text, usize::MAX);
    let chars: Vec<char> = clean.chars().collect();
    if chars.len() <= SNIPPET_CHARS && clean.len() <= MAX_TEXT {
        return clean;
    }
    let lower = clean.to_lowercase();
    let hit = terms
        .iter()
        .filter(|term| !term.is_empty())
        .filter_map(|term| {
            lower
                .find(term.as_str())
                .map(|start| (start, start + term.len()))
        })
        .min_by_key(|&(start, _)| start);
    // Unicode lowercasing can expand one source character (İ -> i + combining dot).
    // Map the lowercase byte range back to the original character range.
    let (match_start, match_end) = hit.map_or((0, 0), |(start, end)| {
        let mut offset = 0;
        let mut first = None;
        let mut last = 0;
        for (i, ch) in chars.iter().enumerate() {
            let next = offset + ch.to_lowercase().map(char::len_utf8).sum::<usize>();
            if next > start && offset < end {
                first.get_or_insert(i);
                last = i + 1;
            }
            offset = next;
            if offset >= end {
                break;
            }
        }
        (first.unwrap_or(0), last)
    });
    let width = SNIPPET_CHARS.max(match_end.saturating_sub(match_start));
    let context = width.saturating_sub(match_end.saturating_sub(match_start)) / 2;
    let start = match_start
        .saturating_sub(context)
        .min(chars.len().saturating_sub(width));
    let end = start.saturating_add(width).min(chars.len());
    let leading_ellipsis = start > 0;
    let trailing_ellipsis = end < chars.len();
    let ellipsis_len = '…'.len_utf8();
    let slice = chars.get(start..end).unwrap_or_default();
    let slice_bytes: usize = slice.iter().copied().map(char::len_utf8).sum();
    let ellipsis_bytes = (usize::from(leading_ellipsis) + usize::from(trailing_ellipsis))
        .saturating_mul(ellipsis_len);
    let mut out = String::new();
    if leading_ellipsis {
        out.push('…');
    }
    if slice_bytes.saturating_add(ellipsis_bytes) <= MAX_TEXT {
        for &c in slice {
            out.push(c);
        }
        if trailing_ellipsis {
            out.push('…');
        }
    } else {
        let body_limit = MAX_TEXT.saturating_sub(ellipsis_len);
        for &c in slice {
            if out.len().saturating_add(c.len_utf8()) > body_limit {
                break;
            }
            out.push(c);
        }
        if out.len().saturating_add(ellipsis_len) <= MAX_TEXT {
            out.push('…');
        }
    }
    out
}

struct ReadOutcome {
    modified: u64,
    file_partial: bool,
    file_skipped: bool,
    budget_capped: bool,
}

struct Indexer {
    docs: BTreeMap<(VaultAgent, String), VaultDoc>,
    nodes: usize,
    bytes: usize,
    start: Instant,
    scan_time: Duration,
    truncated: bool,
    skipped: bool,
}

impl Indexer {
    fn is_exhausted(&self) -> bool {
        self.nodes >= MAX_NODES || self.bytes >= MAX_BYTES || self.start.elapsed() >= self.scan_time
    }

    fn exhausted(&mut self) -> bool {
        let done = self.is_exhausted();
        self.truncated |= done;
        done
    }

    fn insert(&mut self, doc: VaultDoc) {
        if is_claude_mem_cwd(&doc.cwd) {
            return;
        }
        let target = VaultTarget {
            agent: doc.agent,
            id: doc.id.clone(),
            cwd: doc.cwd.clone(),
            modified: doc.modified,
        };
        if !valid_target(&target) {
            self.skipped = true;
            return;
        }
        let key = (doc.agent, doc.id.clone());
        if self
            .docs
            .get(&key)
            .is_none_or(|old| old.modified < doc.modified)
        {
            self.docs.insert(key, doc);
        }
    }

    fn read_lines(
        &mut self,
        path: &Path,
        mut on_line: impl FnMut(&[u8]),
    ) -> io::Result<ReadOutcome> {
        let mut file = File::open(path)?;
        let meta = file.metadata()?;
        let modified = meta
            .modified()?
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let file_len = meta.len();
        let file_limit = u64::try_from(FILE_BYTES).unwrap_or(u64::MAX);
        let remaining = u64::try_from(MAX_BYTES.saturating_sub(self.bytes)).unwrap_or(u64::MAX);
        let limit = file_limit.min(remaining);
        let file_partial = file_len > file_limit;
        let budget_capped = file_len > limit && remaining < file_limit;
        self.truncated |= file_partial || budget_capped;
        if limit == 0 {
            self.truncated = true;
            return Ok(ReadOutcome {
                modified,
                file_partial,
                file_skipped: false,
                budget_capped: true,
            });
        }

        let mut file_skipped = false;
        let mut line = Vec::new();
        if file_len <= limit || limit < 2 {
            let mut reader = BufReader::with_capacity(8192, file.take(limit));
            loop {
                line.clear();
                match reader.read_until(b'\n', &mut line) {
                    Ok(0) => break,
                    Ok(_) => on_line(&line),
                    Err(_) => {
                        file_skipped = true;
                        self.skipped = true;
                        break;
                    }
                }
            }
            let read = limit.saturating_sub(reader.get_ref().limit());
            self.bytes = self
                .bytes
                .saturating_add(usize::try_from(read).unwrap_or(usize::MAX));
            return Ok(ReadOutcome {
                modified,
                file_partial,
                file_skipped,
                budget_capped,
            });
        }

        self.truncated = true;
        // 파일 크기가 FILE_BYTES(512KiB) 예산을 초과할 때는 Head(절반) + Tail(절반)을 분할해 읽는다.
        // 앞부분의 세션 메타데이터(sessionId·cwd·첫 프롬프트)와 뒷부분의 최신 대화·customTitle·summary를 함께 보존한다.
        let head_budget = limit / 2;
        let tail_budget = limit.saturating_sub(head_budget);
        let head_read = {
            let mut head_reader = BufReader::with_capacity(8192, (&mut file).take(head_budget));
            loop {
                line.clear();
                match head_reader.read_until(b'\n', &mut line) {
                    Ok(0) => break,
                    Ok(_) => on_line(&line),
                    Err(_) => {
                        file_skipped = true;
                        self.skipped = true;
                        break;
                    }
                }
            }
            head_budget.saturating_sub(head_reader.get_ref().limit())
        };

        let tail_start = file_len.saturating_sub(tail_budget);
        let mut tail_read = 0u64;
        if tail_start > 0
            && file
                .seek(SeekFrom::Start(tail_start.saturating_sub(1)))
                .is_ok()
        {
            let mut prev = [0u8; 1];
            let starts_mid_line = file.read_exact(&mut prev).is_ok() && prev[0] != b'\n';
            let mut tail_reader = BufReader::with_capacity(8192, (&mut file).take(tail_budget));
            if starts_mid_line {
                line.clear();
                drop(tail_reader.read_until(b'\n', &mut line));
            }
            loop {
                line.clear();
                match tail_reader.read_until(b'\n', &mut line) {
                    Ok(0) => break,
                    Ok(_) => on_line(&line),
                    Err(_) => {
                        file_skipped = true;
                        self.skipped = true;
                        break;
                    }
                }
            }
            tail_read = tail_budget.saturating_sub(tail_reader.get_ref().limit());
        }

        let total_read = head_read.saturating_add(tail_read);
        self.bytes = self
            .bytes
            .saturating_add(usize::try_from(total_read).unwrap_or(usize::MAX));
        Ok(ReadOutcome {
            modified,
            file_partial,
            file_skipped,
            budget_capped,
        })
    }

    fn scan_claude(&mut self, root: &Path) {
        self.walk_jsonl(&root.join("projects"), 2, false, |this, path| {
            this.parse_claude_file(path);
        });
    }

    fn scan_codex(&mut self, root: &Path) {
        let titles = self.read_codex_title_index(&root.join("session_index.jsonl"));
        self.walk_jsonl(&root.join("sessions"), 4, true, |this, path| {
            this.parse_codex_file(path, &titles);
        });
    }

    fn scan_agy(&mut self, root: &Path) {
        for cand in agy_candidate_dirs(root, false) {
            if self.exhausted() {
                break;
            }
            self.scan_agy_dir(&cand);
        }
    }

    fn scan_agy_dir(&mut self, root: &Path) {
        let brain = root.join("brain");
        let sessions = root.join("sessions");
        if !brain.is_dir() && !sessions.is_dir() {
            return;
        }
        let history = self.read_agy_history(root);
        if let Ok(dir) = fs::read_dir(&brain) {
            let mut candidates: Vec<(u128, String, PathBuf)> = Vec::new();
            for item in dir {
                if self.exhausted() {
                    break;
                }
                self.nodes = self.nodes.saturating_add(1);
                let Ok(item) = item else {
                    self.skipped = true;
                    continue;
                };
                let Ok(kind) = item.file_type() else {
                    self.skipped = true;
                    continue;
                };
                if kind.is_symlink() || !kind.is_dir() {
                    continue;
                }
                let conv_id = item.file_name().to_string_lossy().into_owned();
                let conv_dir = item.path();
                let logs = conv_dir.join(".system_generated/logs");
                let candidate = [
                    logs.join("transcript.jsonl"),
                    logs.join("transcript_full.jsonl"),
                    conv_dir.join("transcript.jsonl"),
                ]
                .into_iter()
                .find(|p| p.is_file());
                if let Some(transcript) = candidate {
                    candidates.push((file_mtime_ns(&transcript), conv_id, transcript));
                }
            }
            candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            for (_, conv_id, transcript) in candidates {
                if self.exhausted() {
                    break;
                }
                self.parse_agy_file(root, &transcript, Some(&conv_id), &history);
            }
        }
        if sessions.is_dir() {
            self.walk_jsonl(&sessions, 2, false, |this, path| {
                let stem = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                this.parse_agy_file(root, path, Some(&stem), &history);
            });
        }
    }

    fn scan_opencode(&mut self, root: &Path) {
        for path in super::opencode_sqlite::candidates(root) {
            if self.exhausted() {
                break;
            }
            match super::opencode_sqlite::read(&path, None, true) {
                Ok(batch) => {
                    self.truncated |= batch.truncated;
                    self.skipped |= batch.skipped;
                    self.bytes = self.bytes.saturating_add(batch.bytes);
                    for session in batch.sessions {
                        let mut messages = Vec::new();
                        for value in session.messages {
                            let role = value.get("role").and_then(Value::as_str).unwrap_or("user");
                            if matches!(role, "system" | "developer" | "agent-switched" | "idle") {
                                continue;
                            }
                            extract_content_messages(role, &value, &mut messages);
                            if let Some(parts) = value.get("parts").and_then(Value::as_array) {
                                for part in parts {
                                    extract_content_messages(role, part, &mut messages);
                                }
                            }
                        }
                        self.insert(VaultDoc {
                            agent: VaultAgent::OpenCode,
                            id: session.id,
                            cwd: session.cwd,
                            title: session.title,
                            modified: session.modified,
                            summary: String::new(),
                            messages,
                        });
                    }
                }
                Err(_) => self.skipped = true,
            }
        }
        for session_dir in opencode_candidate_bases(root) {
            if !session_dir.is_dir() {
                continue;
            }
            let storage_root = session_dir.parent().map(Path::to_path_buf);
            self.walk_opencode_dir(&session_dir, storage_root.as_deref(), 3);
        }
    }

    fn scan_pi(&mut self, root: &Path) {
        for session_dir in pi_session_dirs(root) {
            if self.exhausted() {
                break;
            }
            if !session_dir.is_dir() {
                continue;
            }
            self.walk_jsonl(&session_dir, 2, false, |this, path| {
                this.parse_pi_file(path);
            });
        }
    }

    fn parse_pi_file(&mut self, path: &Path) {
        let stamp = file_stamp(path);
        if let Some((mtime_ns, size)) = stamp
            && let Some(cached) = lookup_cached_doc(path, mtime_ns, size)
        {
            self.truncated |= cached.partial;
            self.skipped |= cached.skipped;
            self.insert(cached.doc);
            return;
        }

        let mut id = String::new();
        let mut cwd = String::new();
        let mut custom_title = String::new();
        let mut first_user = String::new();
        let mut summary = String::new();
        let mut first_assistant = String::new();
        let mut messages = Vec::new();
        let mut saw_json = false;

        let res = self.read_lines(path, |line| {
            let Ok(v) = serde_json::from_slice::<Value>(line) else {
                return;
            };
            saw_json = true;
            let rec_type = v.get("type").and_then(Value::as_str).unwrap_or("");
            match rec_type {
                "session" => {
                    if id.is_empty()
                        && let Some(s) = v.get("id").and_then(Value::as_str)
                        && !s.trim().is_empty()
                    {
                        s.trim().clone_into(&mut id);
                    }
                    if cwd.is_empty()
                        && let Some(c) = v.get("cwd").and_then(Value::as_str)
                        && !c.trim().is_empty()
                    {
                        c.trim().clone_into(&mut cwd);
                    }
                }
                "session_info" => {
                    if let Some(name) = v.get("name").and_then(Value::as_str)
                        && !name.trim().is_empty()
                    {
                        name.trim().clone_into(&mut custom_title);
                    }
                }
                "compaction" | "branch_summary" => {
                    if let Some(s) = v.get("summary").and_then(Value::as_str)
                        && !s.trim().is_empty()
                    {
                        s.trim().clone_into(&mut summary);
                    }
                }
                "message" => {
                    let Some(msg) = v.get("message") else {
                        return;
                    };
                    let role = msg.get("role").and_then(Value::as_str).unwrap_or("");
                    match role {
                        "user" => {
                            let before = messages.len();
                            extract_content_messages("user", msg, &mut messages);
                            if first_user.is_empty()
                                && let Some((_, text)) = messages
                                    .get(before..)
                                    .and_then(|added| added.iter().find(|(r, _)| r == "user"))
                            {
                                first_user = truncate_chars(&one_line(text), TITLE_CHARS);
                            }
                        }
                        "assistant" => {
                            let before = messages.len();
                            extract_content_messages("assistant", msg, &mut messages);
                            if first_assistant.is_empty()
                                && let Some((_, text)) = messages
                                    .get(before..)
                                    .and_then(|added| added.iter().find(|(r, _)| r == "assistant"))
                            {
                                first_assistant = truncate_chars(&one_line(text), SNIPPET_CHARS);
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        });

        let Ok(outcome) = res else {
            self.skipped = true;
            return;
        };
        if id.is_empty()
            && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
        {
            let candidate = stem.rsplit_once('_').map_or(stem, |(_, suffix)| suffix);
            if crate::agent::control::valid_session_id(candidate) {
                candidate.clone_into(&mut id);
            } else if crate::agent::control::valid_session_id(stem) {
                stem.clone_into(&mut id);
            }
        }
        if !saw_json || id.is_empty() || cwd.is_empty() {
            self.skipped = true;
            return;
        }
        let title = first_non_empty(&[&custom_title, &first_user, &summary, &id]);
        let sum = first_non_empty(&[&summary, &first_assistant]);
        let doc = VaultDoc {
            agent: VaultAgent::Pi,
            id,
            cwd,
            modified: outcome.modified,
            title,
            summary: sum,
            messages,
        };
        if let Some((mtime_ns, size)) = stamp
            && !outcome.budget_capped
            && !self.is_exhausted()
        {
            store_cached_doc(
                path,
                CachedVaultDoc {
                    partial: outcome.file_partial,
                    skipped: outcome.file_skipped,
                    mtime_ns,
                    size,
                    doc: doc.clone(),
                    has_primary_title: !custom_title.is_empty(),
                },
            );
        }
        self.insert(doc);
    }

    fn walk_jsonl(
        &mut self,
        path: &Path,
        depth: usize,
        codex_rollout_only: bool,
        mut on_file: impl FnMut(&mut Self, &Path),
    ) {
        let mut files = Vec::new();
        self.collect_jsonl_files(path, depth, codex_rollout_only, &mut files);
        files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        for (_, file_path) in files {
            if self.exhausted() {
                break;
            }
            on_file(self, &file_path);
        }
    }

    fn collect_jsonl_files(
        &mut self,
        path: &Path,
        depth: usize,
        codex_rollout_only: bool,
        files: &mut Vec<(u128, PathBuf)>,
    ) {
        if depth == 0 || self.exhausted() {
            return;
        }
        let dir = match fs::read_dir(path) {
            Ok(d) => d,
            Err(e) => {
                self.skipped |= e.kind() != io::ErrorKind::NotFound;
                return;
            }
        };
        let mut items: Vec<_> = dir.collect();
        if codex_rollout_only {
            items.sort_unstable_by(|a, b| {
                let a_name = a.as_ref().ok().map(fs::DirEntry::file_name);
                let b_name = b.as_ref().ok().map(fs::DirEntry::file_name);
                b_name.cmp(&a_name)
            });
        }
        for item in items {
            if self.exhausted() {
                break;
            }
            self.nodes = self.nodes.saturating_add(1);
            let Ok(item) = item else {
                self.skipped = true;
                continue;
            };
            let Ok(kind) = item.file_type() else {
                self.skipped = true;
                continue;
            };
            if kind.is_symlink() {
                continue;
            }
            let name = item.file_name();
            let name_str = name.to_string_lossy();
            if kind.is_dir() {
                if name_str == "subagents" || is_claude_mem_project_dir(&name_str) {
                    continue;
                }
                self.collect_jsonl_files(
                    &item.path(),
                    depth.saturating_sub(1),
                    codex_rollout_only,
                    files,
                );
            } else if kind.is_file() {
                let p = item.path();
                if p.extension().is_none_or(|ext| ext != "jsonl") {
                    continue;
                }
                if codex_rollout_only && !name_str.starts_with("rollout-") {
                    continue;
                }
                files.push((file_mtime_ns(&p), p));
            }
        }
    }

    fn parse_claude_file(&mut self, path: &Path) {
        let stamp = file_stamp(path);
        if let Some((mtime_ns, size)) = stamp
            && let Some(cached) = lookup_cached_doc(path, mtime_ns, size)
        {
            self.truncated |= cached.partial;
            self.skipped |= cached.skipped;
            self.insert(cached.doc);
            return;
        }

        let mut id = String::new();
        let mut cwd = String::new();
        let mut custom_title = String::new();
        let mut ai_title = String::new();
        let mut first_user = String::new();
        let mut summary = String::new();
        let mut last_prompt = String::new();
        let mut first_assistant = String::new();
        let mut sidechain = false;
        let mut messages = Vec::new();
        let mut saw_json = false;

        let res = self.read_lines(path, |line| {
            let Ok(v) = serde_json::from_slice::<Value>(line) else {
                return;
            };
            saw_json = true;
            if v.get("isSidechain").and_then(Value::as_bool) == Some(true) {
                sidechain = true;
                return;
            }
            if v.get("isMeta").and_then(Value::as_bool) == Some(true)
                || v.get("isCompactSummary").and_then(Value::as_bool) == Some(true)
            {
                return;
            }
            if id.is_empty()
                && let Some(s) = v
                    .get("sessionId")
                    .or_else(|| v.get("id"))
                    .and_then(Value::as_str)
            {
                s.trim().clone_into(&mut id);
            }
            if cwd.is_empty()
                && let Some(c) = v.get("cwd").and_then(Value::as_str)
            {
                c.clone_into(&mut cwd);
            }
            if let Some(t) = v
                .get("customTitle")
                .or_else(|| v.get("title"))
                .and_then(Value::as_str)
                && !t.trim().is_empty()
            {
                t.trim().clone_into(&mut custom_title);
            }
            if let Some(t) = v
                .get("aiTitle")
                .or_else(|| v.get("agentName"))
                .and_then(Value::as_str)
                && !t.trim().is_empty()
            {
                t.trim().clone_into(&mut ai_title);
            }
            if let Some(s) = v.get("summary").and_then(Value::as_str)
                && !s.trim().is_empty()
            {
                s.trim().clone_into(&mut summary);
            }
            if let Some(lp) = v.get("lastPrompt").and_then(Value::as_str)
                && !lp.trim().is_empty()
            {
                lp.trim().clone_into(&mut last_prompt);
            }
            let kind = v
                .get("type")
                .or_else(|| v.get("role"))
                .and_then(Value::as_str)
                .unwrap_or("");
            match kind {
                "user" => {
                    let msg_val = v.get("message").unwrap_or(&v);
                    extract_content_messages("user", msg_val, &mut messages);
                    if first_user.is_empty()
                        && let Some((_, text)) = messages.iter().rfind(|(r, _)| r == "user")
                    {
                        first_user = truncate_chars(&one_line(text), TITLE_CHARS);
                    }
                }
                "assistant" => {
                    let msg_val = v.get("message").unwrap_or(&v);
                    extract_content_messages("assistant", msg_val, &mut messages);
                    if first_assistant.is_empty()
                        && let Some((_, text)) = messages.iter().rfind(|(r, _)| r == "assistant")
                    {
                        first_assistant = truncate_chars(&one_line(text), SNIPPET_CHARS);
                    }
                }
                _ => {
                    if let Some(c) = v
                        .get("content")
                        .or_else(|| v.get("text"))
                        .and_then(Value::as_str)
                    {
                        let cleaned = clean_vault_user_text(c);
                        if !cleaned.is_empty() {
                            messages.push(("user".to_owned(), cleaned));
                        }
                    }
                }
            }
        });

        let Ok(outcome) = res else {
            self.skipped = true;
            return;
        };
        if sidechain || is_claude_mem_cwd(&cwd) {
            return;
        }
        if id.is_empty()
            && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
            && crate::agent::control::valid_session_id(stem)
        {
            stem.clone_into(&mut id);
        }
        if !saw_json || id.is_empty() || cwd.is_empty() {
            self.skipped = true;
            return;
        }
        let title = first_non_empty(&[&custom_title, &ai_title, &first_user, &summary, &id]);
        let sum = first_non_empty(&[&summary, &last_prompt, &first_assistant]);
        let doc = VaultDoc {
            agent: VaultAgent::Claude,
            id,
            cwd,
            modified: outcome.modified,
            title,
            summary: sum,
            messages,
        };
        if let Some((mtime_ns, size)) = stamp
            && !outcome.budget_capped
            && !self.is_exhausted()
        {
            store_cached_doc(
                path,
                CachedVaultDoc {
                    partial: outcome.file_partial,
                    skipped: outcome.file_skipped,
                    mtime_ns,
                    size,
                    doc: doc.clone(),
                    has_primary_title: true,
                },
            );
        }
        self.insert(doc);
    }

    fn read_codex_title_index(&mut self, path: &Path) -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        if !path.is_file() {
            return map;
        }
        if self
            .read_lines(path, |line| {
                let Ok(v) = serde_json::from_slice::<Value>(line) else {
                    return;
                };
                let id = v
                    .get("id")
                    .or_else(|| v.get("session_id"))
                    .and_then(Value::as_str);
                let title = v
                    .get("thread_name")
                    .or_else(|| v.get("title"))
                    .and_then(Value::as_str);
                if let (Some(id), Some(title)) = (id, title)
                    && !title.trim().is_empty()
                {
                    map.insert(id.to_owned(), title.trim().to_owned());
                }
            })
            .is_err()
        {
            self.skipped = true;
        }
        map
    }

    fn parse_codex_file(&mut self, path: &Path, titles: &BTreeMap<String, String>) {
        let stamp = file_stamp(path);
        if let Some((mtime_ns, size)) = stamp
            && let Some(cached) = lookup_cached_doc(path, mtime_ns, size)
        {
            self.truncated |= cached.partial;
            self.skipped |= cached.skipped;
            let mut doc = cached.doc;
            if !cached.has_primary_title
                && let Some(t) = titles.get(&doc.id)
                && !t.trim().is_empty()
            {
                t.trim().clone_into(&mut doc.title);
            }
            self.insert(doc);
            return;
        }

        let mut id = String::new();
        let mut cwd = String::new();
        let mut meta_title = String::new();
        let mut first_user = String::new();
        let mut summary = String::new();
        let mut first_assistant = String::new();
        let mut subagent = false;
        let mut messages = Vec::new();
        let mut saw_json = false;

        let res = self.read_lines(path, |line| {
            let Ok(v) = serde_json::from_slice::<Value>(line) else {
                return;
            };
            saw_json = true;
            let rec_type = v.get("type").and_then(Value::as_str).unwrap_or("");
            if rec_type == "session_meta" {
                let Some(payload) = v.get("payload") else {
                    return;
                };
                if payload
                    .get("source")
                    .and_then(Value::as_object)
                    .is_some_and(|s| s.contains_key("subagent"))
                {
                    subagent = true;
                    return;
                }
                if id.is_empty()
                    && let Some(s) = payload.get("id").and_then(Value::as_str)
                {
                    s.clone_into(&mut id);
                }
                if cwd.is_empty()
                    && let Some(c) = payload.get("cwd").and_then(Value::as_str)
                {
                    c.clone_into(&mut cwd);
                }
                if let Some(t) = payload
                    .get("title")
                    .or_else(|| payload.get("name"))
                    .and_then(Value::as_str)
                    && !t.trim().is_empty()
                {
                    t.trim().clone_into(&mut meta_title);
                }
                if let Some(s) = payload
                    .get("summary")
                    .or_else(|| payload.get("instructions"))
                    .and_then(Value::as_str)
                    && !s.trim().is_empty()
                {
                    s.trim().clone_into(&mut summary);
                }
                return;
            }
            if rec_type == "turn_context" {
                if cwd.is_empty()
                    && let Some(c) = v
                        .get("payload")
                        .and_then(|p| p.get("cwd"))
                        .and_then(Value::as_str)
                {
                    c.clone_into(&mut cwd);
                }
                return;
            }
            if rec_type == "response_item"
                && let Some(payload) = v.get("payload")
            {
                let p_type = payload.get("type").and_then(Value::as_str).unwrap_or("");
                if p_type == "message" {
                    let role = payload
                        .get("role")
                        .and_then(Value::as_str)
                        .unwrap_or("user");
                    if role == "developer" || role == "system" {
                        return;
                    }
                    extract_content_messages(role, payload, &mut messages);
                    if role == "user"
                        && first_user.is_empty()
                        && let Some((_, t)) = messages.iter().rfind(|(r, _)| r == "user")
                    {
                        first_user = truncate_chars(&one_line(t), TITLE_CHARS);
                    } else if role == "assistant"
                        && first_assistant.is_empty()
                        && let Some((_, t)) = messages.iter().rfind(|(r, _)| r == "assistant")
                    {
                        first_assistant = truncate_chars(&one_line(t), SNIPPET_CHARS);
                    }
                } else if matches!(p_type, "function_call" | "custom_tool_call") {
                    let name = payload
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("tool");
                    let args = payload
                        .get("arguments")
                        .or_else(|| payload.get("input"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let combined = format!("{name} {args}");
                    if !combined.trim().is_empty() {
                        messages.push(("tool".to_owned(), combined));
                    }
                } else if matches!(p_type, "function_call_output" | "custom_tool_call_output")
                    && let Some(out) = payload.get("output").and_then(Value::as_str)
                    && !out.trim().is_empty()
                {
                    messages.push(("tool".to_owned(), out.to_owned()));
                }
                return;
            }
            if rec_type == "event_msg"
                && let Some(payload) = v.get("payload")
            {
                let p_type = payload.get("type").and_then(Value::as_str).unwrap_or("");
                if matches!(p_type, "user_message" | "agent_message") {
                    let role = if p_type == "user_message" {
                        "user"
                    } else {
                        "assistant"
                    };
                    if let Some(msg) = payload
                        .get("message")
                        .or_else(|| payload.get("text"))
                        .and_then(Value::as_str)
                    {
                        if role == "user" {
                            let cleaned = clean_vault_user_text(msg);
                            if !cleaned.is_empty() {
                                if first_user.is_empty() {
                                    first_user = truncate_chars(&one_line(&cleaned), TITLE_CHARS);
                                }
                                messages.push(("user".to_owned(), cleaned));
                            }
                        } else if !msg.trim().is_empty() {
                            if first_assistant.is_empty() {
                                first_assistant = truncate_chars(&one_line(msg), SNIPPET_CHARS);
                            }
                            messages.push((role.to_owned(), msg.to_owned()));
                        }
                    }
                } else if p_type == "item_completed"
                    && let Some(item) = payload.get("item")
                {
                    let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
                    let role = if matches!(item_type, "UserMessage" | "user_message") {
                        "user"
                    } else if matches!(item_type, "AgentMessage" | "agent_message") {
                        "assistant"
                    } else {
                        ""
                    };
                    if !role.is_empty() {
                        extract_content_messages(role, item, &mut messages);
                    }
                }
                return;
            }
            // 단순 메시지 줄 폴백
            if let Some(msg) = v
                .get("content")
                .or_else(|| v.get("text"))
                .or_else(|| v.get("message"))
                .and_then(Value::as_str)
            {
                let role = v.get("role").and_then(Value::as_str).unwrap_or("user");
                if role == "user" {
                    let cleaned = clean_vault_user_text(msg);
                    if !cleaned.is_empty() {
                        messages.push(("user".to_owned(), cleaned));
                    }
                } else if role != "developer" && role != "system" && !msg.trim().is_empty() {
                    messages.push((role.to_owned(), msg.to_owned()));
                }
            }
        });

        let Ok(outcome) = res else {
            self.skipped = true;
            return;
        };
        if subagent {
            return;
        }
        if !saw_json || id.is_empty() || cwd.is_empty() {
            self.skipped = true;
            return;
        }
        let indexed_title = titles.get(&id).map_or("", String::as_str);
        let title = first_non_empty(&[&meta_title, indexed_title, &first_user, &summary, &id]);
        let sum = first_non_empty(&[&summary, &first_assistant]);
        let doc = VaultDoc {
            agent: VaultAgent::Codex,
            id,
            cwd,
            modified: outcome.modified,
            title,
            summary: sum,
            messages,
        };
        if let Some((mtime_ns, size)) = stamp
            && !outcome.budget_capped
            && !self.is_exhausted()
        {
            store_cached_doc(
                path,
                CachedVaultDoc {
                    partial: outcome.file_partial,
                    skipped: outcome.file_skipped,
                    mtime_ns,
                    size,
                    doc: doc.clone(),
                    has_primary_title: !meta_title.is_empty(),
                },
            );
        }
        self.insert(doc);
    }

    fn read_agy_history(&mut self, root: &Path) -> BTreeMap<String, (String, String)> {
        let mut map = BTreeMap::new();
        let history_path = root.join("history.jsonl");
        if history_path.is_file()
            && self
                .read_lines(&history_path, |line| {
                    let Ok(v) = serde_json::from_slice::<Value>(line) else {
                        return;
                    };
                    let id = v
                        .get("conversationId")
                        .or_else(|| v.get("id"))
                        .and_then(Value::as_str);
                    let ws = v
                        .get("workspace")
                        .or_else(|| v.get("cwd"))
                        .and_then(Value::as_str);
                    let display = v
                        .get("display")
                        .or_else(|| v.get("title"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if let (Some(id), Some(ws)) = (id, ws)
                        && !ws.trim().is_empty()
                    {
                        map.insert(
                            id.to_owned(),
                            (ws.trim().to_owned(), display.trim().to_owned()),
                        );
                    }
                })
                .is_err()
        {
            self.skipped = true;
        }
        map
    }

    fn parse_agy_file(
        &mut self,
        agy_root: &Path,
        path: &Path,
        fallback_id: Option<&str>,
        history: &BTreeMap<String, (String, String)>,
    ) {
        let stamp = file_stamp(path);
        if let Some((mtime_ns, size)) = stamp
            && let Some(cached) = lookup_cached_doc(path, mtime_ns, size)
        {
            self.truncated |= cached.partial;
            self.skipped |= cached.skipped;
            let mut doc = cached.doc;
            if !cached.has_primary_title {
                if let Some(ann_title) = read_agy_annotation_title(agy_root, &doc.id) {
                    doc.title = ann_title;
                } else if let Some((_, hist_display)) = history.get(&doc.id)
                    && !hist_display.is_empty()
                {
                    doc.title.clone_from(hist_display);
                }
            }
            self.insert(doc);
            return;
        }

        let mut id = fallback_id.unwrap_or("").to_owned();
        let mut cwd = String::new();
        let mut title = String::new();
        let mut summary = String::new();
        let mut first_user = String::new();
        let mut first_assistant = String::new();
        let mut messages = Vec::new();
        let mut saw_json = false;

        let res = self.read_lines(path, |line| {
            let Ok(v) = serde_json::from_slice::<Value>(line) else {
                return;
            };
            saw_json = true;
            let is_session_header = matches!(
                v.get("type").and_then(Value::as_str),
                Some("session" | "session_meta")
            );
            if let Some(cid) = v
                .get("conversationId")
                .or_else(|| v.get("sessionId"))
                .or_else(|| {
                    if is_session_header || id.is_empty() {
                        v.get("id")
                    } else {
                        None
                    }
                })
                .and_then(Value::as_str)
                && !cid.trim().is_empty()
            {
                cid.trim().clone_into(&mut id);
            }
            if cwd.is_empty()
                && let Some(c) = v
                    .get("cwd")
                    .or_else(|| v.get("workspace"))
                    .and_then(Value::as_str)
                && !c.trim().is_empty()
            {
                c.trim().clone_into(&mut cwd);
            }
            if let Some(t) = v.get("title").and_then(Value::as_str)
                && !t.trim().is_empty()
            {
                t.trim().clone_into(&mut title);
            }
            if let Some(s) = v.get("summary").and_then(Value::as_str)
                && !s.trim().is_empty()
            {
                s.trim().clone_into(&mut summary);
            }

            let source = v.get("source").and_then(Value::as_str).unwrap_or("");
            let rec_type = v.get("type").and_then(Value::as_str).unwrap_or("");
            let role = v.get("role").and_then(Value::as_str).unwrap_or("");
            let content = v
                .get("content")
                .or_else(|| v.get("text"))
                .and_then(Value::as_str)
                .unwrap_or("");

            if cwd.is_empty()
                && let Some(extracted_cwd) = extract_agy_workspace_from_record(&v)
            {
                cwd = extracted_cwd;
            }

            if source.eq_ignore_ascii_case("SYSTEM") && !content.contains("<USER_REQUEST>") {
                return;
            }

            if matches!(source, "USER_EXPLICIT" | "USER")
                || matches!(rec_type, "USER_INPUT" | "REQUEST")
                || role == "user"
            {
                let req = extract_agy_user_request(content);
                if !req.is_empty() && !is_injected_user_context(&req) {
                    if first_user.is_empty() {
                        let cleaned = krill_proto::git::clean_user_prompt(&req);
                        let candidate = if cleaned.is_empty() { &req } else { &cleaned };
                        first_user = truncate_chars(&one_line(candidate), TITLE_CHARS);
                    }
                    messages.push(("user".to_owned(), req));
                }
            } else if source == "MODEL" || rec_type == "PLANNER_RESPONSE" || role == "assistant" {
                if !content.trim().is_empty() {
                    if first_assistant.is_empty() {
                        first_assistant = truncate_chars(&one_line(content), SNIPPET_CHARS);
                    }
                    messages.push(("assistant".to_owned(), content.to_owned()));
                }
                if let Some(thinking) = v.get("thinking").and_then(Value::as_str)
                    && !thinking.trim().is_empty()
                {
                    messages.push(("assistant".to_owned(), thinking.to_owned()));
                }
            }
        });

        let Ok(outcome) = res else {
            self.skipped = true;
            return;
        };
        if title.is_empty()
            && let Some(ann_title) = read_agy_annotation_title(agy_root, &id)
        {
            title = ann_title;
        }
        let has_primary_title = !title.is_empty();
        if let Some((hist_cwd, hist_display)) = history.get(&id) {
            if cwd.is_empty() {
                cwd.clone_from(hist_cwd);
            }
            if title.is_empty() && !hist_display.is_empty() {
                title.clone_from(hist_display);
            }
        }
        if !saw_json || id.is_empty() || cwd.is_empty() {
            self.skipped = true;
            return;
        }
        let resolved_title = first_non_empty(&[&title, &first_user, &summary, &id]);
        let resolved_summary = first_non_empty(&[&summary, &first_assistant]);
        let doc = VaultDoc {
            agent: VaultAgent::Agy,
            id,
            cwd,
            modified: outcome.modified,
            title: resolved_title,
            summary: resolved_summary,
            messages,
        };
        if let Some((mtime_ns, size)) = stamp
            && !outcome.budget_capped
            && !self.is_exhausted()
        {
            store_cached_doc(
                path,
                CachedVaultDoc {
                    partial: outcome.file_partial,
                    skipped: outcome.file_skipped,
                    mtime_ns,
                    size,
                    doc: doc.clone(),
                    has_primary_title,
                },
            );
        }
        self.insert(doc);
    }

    fn walk_opencode_dir(&mut self, dir: &Path, storage_root: Option<&Path>, depth: usize) {
        let mut files = Vec::new();
        self.collect_opencode_files(dir, depth, &mut files);
        files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        for (_, path, is_json) in files {
            if self.exhausted() {
                break;
            }
            if is_json {
                self.parse_opencode_json(&path, storage_root);
            } else {
                self.parse_opencode_jsonl(&path);
            }
        }
    }

    fn collect_opencode_files(
        &mut self,
        dir: &Path,
        depth: usize,
        files: &mut Vec<(u128, PathBuf, bool)>,
    ) {
        if depth == 0 || self.exhausted() {
            return;
        }
        let Ok(listing) = fs::read_dir(dir) else {
            return;
        };
        for item in listing {
            if self.exhausted() {
                break;
            }
            self.nodes = self.nodes.saturating_add(1);
            let Ok(item) = item else {
                self.skipped = true;
                continue;
            };
            let Ok(kind) = item.file_type() else {
                self.skipped = true;
                continue;
            };
            if kind.is_symlink() {
                continue;
            }
            let path = item.path();
            if kind.is_dir() {
                self.collect_opencode_files(&path, depth.saturating_sub(1), files);
            } else if kind.is_file() {
                let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
                if ext == "json" {
                    files.push((file_mtime_ns(&path), path, true));
                } else if ext == "jsonl" {
                    files.push((file_mtime_ns(&path), path, false));
                }
            }
        }
    }

    fn read_bounded_file(&mut self, path: &Path) -> Option<Vec<u8>> {
        if self.exhausted() {
            return None;
        }
        let meta = fs::symlink_metadata(path).ok()?;
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return None;
        }
        let remaining = MAX_BYTES.saturating_sub(self.bytes);
        let limit = u64::try_from(FILE_BYTES.min(remaining)).unwrap_or(u64::MAX);
        if limit == 0 {
            self.truncated = true;
            return None;
        }
        let file = File::open(path).ok()?;
        let len = file.metadata().ok()?.len();
        if len > limit {
            self.truncated = true;
            return None;
        }
        let mut bytes = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
        if file.take(limit).read_to_end(&mut bytes).is_err() {
            self.skipped = true;
            return None;
        }
        self.bytes = self.bytes.saturating_add(bytes.len());
        Some(bytes)
    }

    fn parse_opencode_json(&mut self, path: &Path, storage_root: Option<&Path>) {
        let mut bytes = Vec::new();
        let Ok(modified) = File::open(path).and_then(|f| {
            let meta = f.metadata()?;
            let m = meta
                .modified()?
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            let limit = u64::try_from(FILE_BYTES.min(MAX_BYTES.saturating_sub(self.bytes)))
                .unwrap_or(u64::MAX);
            if meta.len() > limit {
                self.truncated = true;
            }
            f.take(limit).read_to_end(&mut bytes)?;
            Ok(m)
        }) else {
            self.skipped = true;
            return;
        };
        self.bytes = self.bytes.saturating_add(bytes.len());
        let Ok(v) = serde_json::from_slice::<Value>(&bytes) else {
            self.skipped = true;
            return;
        };
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        let id = v
            .get("id")
            .or_else(|| v.get("sessionId"))
            .and_then(Value::as_str)
            .unwrap_or(stem)
            .trim()
            .to_owned();
        let cwd = v
            .get("directory")
            .or_else(|| v.get("cwd"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        if !crate::agent::control::valid_session_id(&id) || cwd.is_empty() {
            self.skipped = true;
            return;
        }
        let mut title = v
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        let mut summary = extract_summary_field(v.get("summary"));
        let mut messages = Vec::new();

        if let Some(arr) = v.get("messages").and_then(Value::as_array) {
            for item in arr {
                let role = item.get("role").and_then(Value::as_str).unwrap_or("user");
                extract_content_messages(role, item, &mut messages);
                if summary.is_empty() {
                    summary = extract_summary_field(item.get("summary"));
                }
            }
        }

        if let Some(sr) = storage_root {
            self.read_opencode_message_dir(
                &sr.join("message").join(&id),
                sr,
                &mut title,
                &mut summary,
                &mut messages,
            );
        }

        let first_user = messages
            .iter()
            .find(|(r, _)| r == "user")
            .map(|(_, t)| truncate_chars(&one_line(t), TITLE_CHARS))
            .unwrap_or_default();
        let first_assistant = messages
            .iter()
            .find(|(r, _)| r == "assistant")
            .map(|(_, t)| truncate_chars(&one_line(t), SNIPPET_CHARS))
            .unwrap_or_default();

        let resolved_title = first_non_empty(&[&title, &first_user, &summary, &id]);
        let resolved_summary = first_non_empty(&[&summary, &first_assistant]);
        self.insert(VaultDoc {
            agent: VaultAgent::OpenCode,
            id,
            cwd,
            modified,
            title: resolved_title,
            summary: resolved_summary,
            messages,
        });
    }

    fn read_opencode_message_dir(
        &mut self,
        msg_dir: &Path,
        storage_root: &Path,
        title: &mut String,
        summary: &mut String,
        messages: &mut Vec<(String, String)>,
    ) {
        if !fs::symlink_metadata(msg_dir)
            .is_ok_and(|m| !m.file_type().is_symlink() && m.file_type().is_dir())
        {
            return;
        }
        let Ok(entries) = fs::read_dir(msg_dir) else {
            return;
        };
        let mut files: Vec<PathBuf> = entries
            .take(128)
            .flatten()
            .filter(|e| {
                e.file_type().is_ok_and(|k| !k.is_symlink() && k.is_file())
                    && e.path().extension().is_some_and(|ext| ext == "json")
            })
            .map(|e| e.path())
            .collect();
        files.sort();
        for file in files {
            if self.exhausted() {
                break;
            }
            self.nodes = self.nodes.saturating_add(1);
            let Some(bytes) = self.read_bounded_file(&file) else {
                continue;
            };
            let Ok(v) = serde_json::from_slice::<Value>(&bytes) else {
                continue;
            };
            let role = v.get("role").and_then(Value::as_str).unwrap_or("user");
            if title.is_empty() {
                let s = extract_summary_field(v.get("summary"));
                if !s.is_empty() {
                    title.clone_from(&s);
                }
            }
            if summary.is_empty() {
                *summary = extract_summary_field(v.get("summary"));
            }
            extract_content_messages(role, &v, messages);
            if role != "developer"
                && role != "system"
                && let Some(msg_id) = v.get("id").and_then(Value::as_str)
                && crate::agent::control::valid_session_id(msg_id)
            {
                let part_dir = storage_root.join("part").join(msg_id);
                if fs::symlink_metadata(&part_dir)
                    .is_ok_and(|m| !m.file_type().is_symlink() && m.file_type().is_dir())
                    && let Ok(parts) = fs::read_dir(&part_dir)
                {
                    let mut part_files: Vec<PathBuf> = parts
                        .take(32)
                        .flatten()
                        .filter(|p| {
                            p.file_type().is_ok_and(|k| !k.is_symlink() && k.is_file())
                                && p.path().extension().is_some_and(|ext| ext == "json")
                        })
                        .map(|p| p.path())
                        .collect();
                    part_files.sort();
                    for part_path in part_files {
                        if self.exhausted() {
                            break;
                        }
                        self.nodes = self.nodes.saturating_add(1);
                        let Some(pt) = self.read_bounded_file(&part_path) else {
                            continue;
                        };
                        if let Ok(pv) = serde_json::from_slice::<Value>(&pt)
                            && let Some(t) = pv
                                .get("text")
                                .or_else(|| pv.get("content"))
                                .and_then(Value::as_str)
                        {
                            if role == "user" {
                                let cleaned = clean_vault_user_text(t);
                                if !cleaned.is_empty() {
                                    messages.push(("user".to_owned(), cleaned));
                                }
                            } else if !t.trim().is_empty() {
                                messages.push((role.to_owned(), t.to_owned()));
                            }
                        }
                    }
                }
            }
        }
    }

    fn parse_opencode_jsonl(&mut self, path: &Path) {
        let stamp = file_stamp(path);
        if let Some((mtime_ns, size)) = stamp
            && let Some(cached) = lookup_cached_doc(path, mtime_ns, size)
        {
            self.truncated |= cached.partial;
            self.skipped |= cached.skipped;
            self.insert(cached.doc);
            return;
        }

        let mut id = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_owned();
        let mut cwd = String::new();
        let mut title = String::new();
        let mut summary = String::new();
        let mut messages = Vec::new();
        let mut saw_json = false;

        let res = self.read_lines(path, |line| {
            let Ok(v) = serde_json::from_slice::<Value>(line) else {
                return;
            };
            saw_json = true;
            let is_session_header = matches!(
                v.get("type").and_then(Value::as_str),
                Some("session" | "session_meta")
            );
            if let Some(s) = v
                .get("sessionId")
                .or_else(|| {
                    if is_session_header || id.is_empty() {
                        v.get("id")
                    } else {
                        None
                    }
                })
                .and_then(Value::as_str)
                && !s.trim().is_empty()
            {
                s.trim().clone_into(&mut id);
            }
            if cwd.is_empty()
                && let Some(c) = v
                    .get("directory")
                    .or_else(|| v.get("cwd"))
                    .and_then(Value::as_str)
                && !c.trim().is_empty()
            {
                c.trim().clone_into(&mut cwd);
            }
            if let Some(t) = v.get("title").and_then(Value::as_str)
                && !t.trim().is_empty()
            {
                t.trim().clone_into(&mut title);
            }
            let sum = extract_summary_field(v.get("summary"));
            if !sum.is_empty() {
                summary = sum;
            }
            let role = v.get("role").and_then(Value::as_str).unwrap_or("user");
            extract_content_messages(role, &v, &mut messages);
        });

        let Ok(outcome) = res else {
            self.skipped = true;
            return;
        };
        if !saw_json || id.is_empty() || cwd.is_empty() {
            self.skipped = true;
            return;
        }
        let first_user = messages
            .iter()
            .find(|(r, _)| r == "user")
            .map(|(_, t)| truncate_chars(&one_line(t), TITLE_CHARS))
            .unwrap_or_default();
        let resolved_title = first_non_empty(&[&title, &first_user, &summary, &id]);
        let doc = VaultDoc {
            agent: VaultAgent::OpenCode,
            id,
            cwd,
            modified: outcome.modified,
            title: resolved_title,
            summary,
            messages,
        };
        if let Some((mtime_ns, size)) = stamp
            && !outcome.budget_capped
            && !self.is_exhausted()
        {
            store_cached_doc(
                path,
                CachedVaultDoc {
                    partial: outcome.file_partial,
                    skipped: outcome.file_skipped,
                    mtime_ns,
                    size,
                    doc: doc.clone(),
                    has_primary_title: true,
                },
            );
        }
        self.insert(doc);
    }
}

fn first_non_empty(candidates: &[&str]) -> String {
    candidates
        .iter()
        .map(|s| s.trim())
        .find(|s| !s.is_empty())
        .unwrap_or("")
        .to_owned()
}

fn extract_summary_field(val: Option<&Value>) -> String {
    let Some(val) = val else {
        return String::new();
    };
    if let Some(s) = val.as_str() {
        return s.trim().to_owned();
    }
    let title = val
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let body = val.get("body").and_then(Value::as_str).unwrap_or("").trim();
    first_non_empty(&[body, title])
}

fn extract_content_messages(role: &str, record: &Value, out: &mut Vec<(String, String)>) {
    if role == "developer" || role == "system" {
        return;
    }
    let content = record
        .get("content")
        .or_else(|| record.get("text"))
        .or_else(|| record.get("message"));
    let Some(content) = content else {
        return;
    };
    if let Some(s) = content.as_str() {
        if role == "user" {
            let cleaned = clean_vault_user_text(s);
            if !cleaned.is_empty() {
                out.push(("user".to_owned(), cleaned));
            }
        } else if !s.trim().is_empty() {
            out.push((role.to_owned(), s.to_owned()));
        }
        return;
    }
    if let Some(arr) = content.as_array() {
        let mut text_parts = Vec::new();
        for block in arr {
            if let Some(s) = block.as_str() {
                if role == "user" {
                    let cleaned = clean_vault_user_text(s);
                    if !cleaned.is_empty() {
                        text_parts.push(cleaned);
                    }
                } else if !s.trim().is_empty() {
                    text_parts.push(s.to_owned());
                }
                continue;
            }
            let b_type = block
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_lowercase();
            if b_type == "tool_use" {
                let name = block.get("name").and_then(Value::as_str).unwrap_or("tool");
                let input = block.get("input").map(Value::to_string).unwrap_or_default();
                out.push(("tool".to_owned(), format!("{name} {input}")));
            } else if b_type == "tool_result" {
                if let Some(s) = block.get("content").and_then(Value::as_str)
                    && !s.trim().is_empty()
                {
                    out.push(("tool".to_owned(), s.to_owned()));
                }
            } else if let Some(t) = block
                .get("text")
                .or_else(|| block.get("content"))
                .and_then(Value::as_str)
            {
                if role == "user" {
                    let cleaned = clean_vault_user_text(t);
                    if !cleaned.is_empty() {
                        text_parts.push(cleaned);
                    }
                } else if !t.trim().is_empty() {
                    text_parts.push(t.to_owned());
                }
            }
        }
        if !text_parts.is_empty() {
            out.push((role.to_owned(), text_parts.join("\n")));
        }
    }
}

const INJECTED_USER_BLOCK_TAGS: &[(&str, &str)] = &[
    ("<ADDITIONAL_METADATA>", "</ADDITIONAL_METADATA>"),
    ("<USER_SETTINGS_CHANGE>", "</USER_SETTINGS_CHANGE>"),
    ("<EPHEMERAL_MESSAGE>", "</EPHEMERAL_MESSAGE>"),
    ("<system-reminder>", "</system-reminder>"),
    ("<system_instruction>", "</system_instruction>"),
    ("<system-instruction>", "</system-instruction>"),
];

/// 사용자 메시지 안에 섞여 들어온 `<pasted_content>` 래퍼와 런타임 메타데이터·알림·지침 XML 블록을 걷어낸다.
pub(crate) fn strip_injected_user_blocks(raw: &str) -> String {
    let unwrapped = krill_proto::git::unwrap_claude_pasted_content(raw);
    let raw = unwrapped.as_ref();
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while !rest.is_empty() {
        let next = INJECTED_USER_BLOCK_TAGS
            .iter()
            .filter_map(|&(opener, closer)| rest.find(opener).map(|idx| (idx, opener, closer)))
            .min_by_key(|&(idx, _, _)| idx);
        let Some((open_idx, opener, closer)) = next else {
            out.push_str(rest);
            break;
        };
        if let Some(before) = rest.get(..open_idx) {
            out.push_str(before);
        }
        let after_open = open_idx.saturating_add(opener.len());
        let Some(tail) = rest.get(after_open..) else {
            break;
        };
        let Some(close_rel) = tail.find(closer) else {
            // 닫는 태그 없이 잘린 후행 메타데이터는 여는 태그부터 끝까지 제거한다.
            break;
        };
        let after_close = close_rel.saturating_add(closer.len());
        let mut next_rest = tail.get(after_close..).unwrap_or("");
        if out.ends_with('\n') {
            if let Some(stripped) = next_rest.strip_prefix("\r\n") {
                next_rest = stripped;
            } else if let Some(stripped) = next_rest.strip_prefix('\n') {
                next_rest = stripped;
            }
        } else if out.ends_with(' ')
            && let Some(stripped) = next_rest.strip_prefix(' ')
        {
            next_rest = stripped;
        }
        rest = next_rest;
    }
    let trimmed = out.trim();
    if !raw.contains("<USER_REQUEST>") && trimmed.starts_with("<CONTEXT_SUMMARY>") {
        return String::new();
    }
    trimmed.to_owned()
}

pub(super) fn clean_vault_user_text(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let stripped = strip_injected_user_blocks(trimmed);
    if is_injected_user_context(&stripped) {
        String::new()
    } else {
        stripped
    }
}

/// 에이전트 런타임(`codex`·`claude`·`agy`·`opencode`)이 `role: "user"` 메시지로 주입하는
/// 시스템 지침·환경 컨텍스트·스킬 본문·이미지 래퍼·알림 블록인지 판별한다.
pub(crate) fn is_injected_user_context(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return true;
    }
    if trimmed == "[plan review]"
        || trimmed.starts_with("[plan review]\n")
        || trimmed.starts_with("[plan review]\r\n")
        || trimmed.starts_with("[plan review] ")
    {
        return true;
    }
    if trimmed == "[Request interrupted by user]"
        || (trimmed.starts_with("[Request interrupted by user") && trimmed.ends_with(']'))
    {
        return true;
    }
    if trimmed.starts_with("# AGENTS.md instructions for ")
        || (trimmed.starts_with("# ")
            && trimmed.contains("\n<INSTRUCTIONS>")
            && trimmed.ends_with("</INSTRUCTIONS>"))
    {
        return true;
    }
    if (trimmed.starts_with("<CONTEXT_SUMMARY>") || trimmed.starts_with("<ADDITIONAL_METADATA>"))
        && !trimmed.contains("<USER_REQUEST>")
    {
        return true;
    }
    for prefix in [
        "<INSTRUCTIONS>",
        "<user_instructions>",
        "<instructions>",
        "<environment_context>",
        "<permissions instructions>",
        "<collaboration_mode>",
        "<skills_instructions>",
        "<multi_agent_role>",
        "<multi_agent_mode>",
        "<subagent_notification>",
        "<task-notification>",
        "<local-command-caveat>",
        "<local-command-stdout>",
        "<local-command-stderr>",
        "<command-name>",
        "<command-message>",
        "<system-reminder>",
        "<USER_SETTINGS_CHANGE>",
        "<EPHEMERAL_MESSAGE>",
        "<system_instruction>",
        "<system-instruction>",
        "<turn_aborted>",
        "Caveat: The messages below were generated by the user while running local commands",
    ] {
        if trimmed.starts_with(prefix) {
            return true;
        }
    }
    if trimmed.starts_with("<skill>\n")
        || (trimmed.starts_with("<skill>") && trimmed.ends_with("</skill>"))
    {
        return true;
    }
    trimmed == "<image>"
        || trimmed == "</image>"
        || (trimmed.starts_with("<image ") && trimmed.ends_with('>'))
}

pub(crate) fn extract_agy_user_request(content: &str) -> String {
    let opener = "<USER_REQUEST>";
    let closer = "</USER_REQUEST>";
    if let Some(start) = content.find(opener) {
        let after = start.saturating_add(opener.len());
        if let Some(tail) = content.get(after..) {
            let inner = if let Some(end) = tail.find(closer) {
                tail.get(..end).unwrap_or(tail)
            } else {
                tail
            };
            let cleaned = strip_injected_user_blocks(inner);
            return if is_injected_user_context(&cleaned) {
                String::new()
            } else {
                cleaned
            };
        }
    }
    let stripped = strip_injected_user_blocks(content);
    if is_injected_user_context(&stripped) {
        String::new()
    } else {
        stripped
    }
}

/// Protobuf text-format 문자열 리터럴(`"..."`)의 C/octal/hex 이스케이프를 UTF-8로 복원한다.
fn unescape_pbtxt_string(quoted: &str) -> String {
    let inner = quoted
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(quoted);
    let mut iter = inner.bytes().peekable();
    let mut out = Vec::with_capacity(inner.len());
    while let Some(b) = iter.next() {
        if b == b'\\'
            && let Some(esc) = iter.next()
        {
            match esc {
                b'n' => out.push(b'\n'),
                b'r' => out.push(b'\r'),
                b't' => out.push(b'\t'),
                b'\\' | b'"' | b'\'' => out.push(esc),
                b'0'..=b'7' => {
                    let mut val = u32::from(esc.saturating_sub(b'0'));
                    for _ in 0..2 {
                        if let Some(&next) = iter.peek()
                            && (b'0'..=b'7').contains(&next)
                        {
                            iter.next();
                            val = val
                                .saturating_mul(8)
                                .saturating_add(u32::from(next.saturating_sub(b'0')));
                        } else {
                            break;
                        }
                    }
                    if let Ok(decoded) = u8::try_from(val) {
                        out.push(decoded);
                    }
                }
                b'x' | b'X' => {
                    let h1 = iter.peek().copied().and_then(|c| (c as char).to_digit(16));
                    if let Some(d1) = h1 {
                        iter.next();
                        if let Some(d2) =
                            iter.peek().copied().and_then(|c| (c as char).to_digit(16))
                        {
                            iter.next();
                            if let Ok(decoded) =
                                u8::try_from(d1.saturating_mul(16).saturating_add(d2))
                            {
                                out.push(decoded);
                            }
                        } else if let Ok(decoded) = u8::try_from(d1) {
                            out.push(decoded);
                        }
                    } else {
                        out.push(esc);
                    }
                }
                other => out.push(other),
            }
        } else {
            out.push(b);
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn truncate_live_title(s: &str) -> Option<String> {
    const ELLIPSIS: char = '…';
    let max_bytes = krill_proto::control::MAX_TITLE_TEXT;
    if s.len() <= max_bytes && s.chars().take(TITLE_CHARS + 1).count() <= TITLE_CHARS {
        return krill_proto::control::display_title(s);
    }
    let body_budget = max_bytes.saturating_sub(ELLIPSIS.len_utf8());
    let mut out = String::with_capacity(max_bytes);
    for (i, ch) in s.chars().enumerate() {
        if i >= TITLE_CHARS || out.len().saturating_add(ch.len_utf8()) > body_budget {
            out.push(ELLIPSIS);
            break;
        }
        out.push(ch);
    }
    krill_proto::control::display_title(&out)
}

/// Antigravity `annotations/<id>.pbtxt`의 `title:"..."` 줄을 파싱한다.
pub(crate) fn parse_pbtxt_title(bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?;
    for line in text.lines() {
        let Some(rest) = line.trim().strip_prefix("title:") else {
            continue;
        };
        let rest = rest.trim();
        if !rest.starts_with('"') || !rest.ends_with('"') || rest.len() < 2 {
            continue;
        }
        let decoded =
            serde_json::from_str::<String>(rest).unwrap_or_else(|_| unescape_pbtxt_string(rest));
        let cleaned = krill_proto::git::clean_user_prompt(&decoded);
        let candidate = if cleaned.is_empty() {
            decoded.as_str()
        } else {
            cleaned.as_str()
        };
        let single = one_line(candidate);
        if single.chars().any(char::is_alphanumeric) && !single.starts_with('{') {
            return truncate_live_title(&single);
        }
    }
    None
}

pub(crate) fn read_agy_annotation_title(agy_root: &Path, conv_id: &str) -> Option<String> {
    if !crate::agent::control::valid_session_id(conv_id) {
        return None;
    }
    for cand in agy_candidate_dirs(agy_root, true) {
        let path = cand.join("annotations").join(format!("{conv_id}.pbtxt"));
        let Ok(file) = File::open(&path) else {
            continue;
        };
        let mut buf = Vec::with_capacity(256);
        if file.take(4096).read_to_end(&mut buf).is_ok()
            && let Some(title) = parse_pbtxt_title(&buf)
        {
            return Some(title);
        }
    }
    None
}

pub(crate) fn agy_root_and_id_from_path(path: &Path) -> Option<(PathBuf, String)> {
    if let Some(parent_name) = path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
    {
        let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let conv_id = match parent_name {
            "presence" => file_name.strip_suffix(".lock"),
            "conversations" => file_name
                .strip_suffix(".db-wal")
                .or_else(|| file_name.strip_suffix(".db-shm"))
                .or_else(|| file_name.strip_suffix(".db")),
            "annotations" => file_name.strip_suffix(".pbtxt"),
            "sessions" => file_name.strip_suffix(".jsonl"),
            _ => None,
        };
        if let Some(conv_id) = conv_id
            && crate::agent::control::valid_session_id(conv_id)
        {
            return Some((path.parent()?.parent()?.to_path_buf(), conv_id.to_owned()));
        }
    }
    for ancestor in path.ancestors() {
        if ancestor
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            == Some("brain")
        {
            let conv_id = ancestor.file_name()?.to_str()?;
            if crate::agent::control::valid_session_id(conv_id) {
                return Some((
                    ancestor.parent()?.parent()?.to_path_buf(),
                    conv_id.to_owned(),
                ));
            }
        }
    }
    None
}

pub(crate) fn is_agy_presence_lock(path: &Path) -> bool {
    path.parent().is_some_and(|d| d.ends_with("presence"))
        && path.extension().is_some_and(|e| e == "lock")
}

#[cfg(test)]
fn agy_root_and_id_from_vnodes(paths: &[PathBuf]) -> Option<(PathBuf, String)> {
    agy_root_and_id_from_vnodes_excluding(paths, &[])
}

fn agy_root_and_id_from_vnodes_excluding(
    paths: &[PathBuf],
    exclude_ids: &[String],
) -> Option<(PathBuf, String)> {
    let mut found: Option<(PathBuf, String)> = None;
    for p in paths {
        if !is_agy_presence_lock(p) {
            continue;
        }
        let Some(candidate) = agy_root_and_id_from_path(p) else {
            continue;
        };
        if exclude_ids.iter().any(|ex| ex == &candidate.1) {
            continue;
        }
        if let Some(previous) = &found {
            if previous != &candidate {
                return None;
            }
        } else {
            found = Some(candidate);
        }
    }
    found
}

/// Fast open-vnode `presence/<id>.lock` lookup restricted to the direct caller ancestry
/// (`start_pid` -> `root_pid`, max 16 steps, never scans `all_pids()`). Used on `agy` hooks when
/// `conversationId` differs from the bound session so in-process subagent and native `/swarm`
/// worker hooks never trigger false `/clear` rotation.
pub(crate) fn agy_presence_id_for_ancestry(
    root_pid: u32,
    start_pid: Option<u32>,
) -> Option<String> {
    let mut seen = Vec::new();
    let mut paths = Vec::new();
    let mut cur = start_pid.filter(|&p| p > 1).unwrap_or(root_pid);
    for _ in 0..16 {
        if cur <= 1 || seen.contains(&cur) {
            break;
        }
        seen.push(cur);
        paths.extend(crate::sys::open_vnode_paths(cur));
        if cur == root_pid {
            break;
        }
        let Ok(parent) = crate::sys::parent_pid(cur) else {
            break;
        };
        if parent == cur {
            break;
        }
        cur = parent;
    }
    if root_pid > 1 && !seen.contains(&root_pid) {
        paths.extend(crate::sys::open_vnode_paths(root_pid));
    }
    agy_root_and_id_from_vnodes_excluding(&paths, &[]).map(|(_, id)| id)
}

fn discover_agy_from_pids_excluding(
    root_pid: u32,
    fg_pid: Option<u32>,
    exclude_ids: &[String],
) -> Option<(PathBuf, String)> {
    let mut seeds = Vec::new();
    let mut seed_paths = Vec::new();
    let mut cur = fg_pid.unwrap_or(root_pid);
    for _ in 0..16 {
        if cur <= 1 || seeds.contains(&cur) {
            break;
        }
        seeds.push(cur);
        seed_paths.extend(crate::sys::open_vnode_paths(cur));
        if cur == root_pid {
            break;
        }
        let Ok(parent) = crate::sys::parent_pid(cur) else {
            break;
        };
        if parent == cur {
            break;
        }
        cur = parent;
    }
    if root_pid > 1 && !seeds.contains(&root_pid) {
        seeds.push(root_pid);
        seed_paths.extend(crate::sys::open_vnode_paths(root_pid));
    }
    if let Some(found) = agy_root_and_id_from_vnodes_excluding(&seed_paths, exclude_ids) {
        return Some(found);
    }
    if !seeds.is_empty()
        && let Ok(pids) = crate::sys::all_pids()
    {
        let mut seen = seeds;
        let mut frontier = seen.clone();
        let mut desc_paths = Vec::new();
        for _ in 0..3 {
            let mut next = Vec::new();
            for &pid in &pids {
                if pid <= 1 || seen.contains(&pid) {
                    continue;
                }
                if crate::sys::parent_pid(pid).is_ok_and(|ppid| frontier.contains(&ppid)) {
                    seen.push(pid);
                    next.push(pid);
                    desc_paths.extend(crate::sys::open_vnode_paths(pid));
                }
            }
            if next.is_empty() {
                break;
            }
            frontier = next;
        }
        if let Some(found) = agy_root_and_id_from_vnodes_excluding(&desc_paths, exclude_ids) {
            return Some(found);
        }
    }
    None
}

fn agy_transcript_for_conv(agy_root: &Path, conv_id: &str) -> Option<PathBuf> {
    let conv_dir = agy_root.join("brain").join(conv_id);
    let logs = conv_dir.join(".system_generated/logs");
    [
        logs.join("transcript_full.jsonl"),
        logs.join("transcript.jsonl"),
        conv_dir.join("transcript.jsonl"),
        agy_root.join("sessions").join(format!("{conv_id}.jsonl")),
        agy_root.join("conversations").join(format!("{conv_id}.db")),
    ]
    .into_iter()
    .find(|p| p.is_file())
}

pub(crate) fn clear_live_agy_cache(session: krill_proto::SessionId) {
    if let Some(cache_mutex) = AGY_LIVE_TITLE_CACHE.get() {
        lock(cache_mutex).remove(&session.0);
    }
}

pub(crate) fn cached_live_agy_identity(
    session: krill_proto::SessionId,
) -> Option<(PathBuf, String, PathBuf)> {
    let cache_mutex = AGY_LIVE_TITLE_CACHE.get()?;
    let (agy_root, conv_id) = {
        let cache = lock(cache_mutex);
        let entry = cache.get(&session.0)?;
        (entry.agy_root.clone()?, entry.conv_id.clone()?)
    };
    if !crate::agent::control::valid_session_id(&conv_id) {
        return None;
    }
    let path = agy_transcript_for_conv(&agy_root, &conv_id)
        .unwrap_or_else(|| agy_root.join("conversations").join(format!("{conv_id}.db")));
    Some((agy_root, conv_id, path))
}

pub(crate) fn discover_live_agy_identity(
    root_pid: u32,
    fg_pid: Option<u32>,
) -> Option<(PathBuf, String, PathBuf)> {
    discover_live_agy_identity_excluding(root_pid, fg_pid, &[])
}

pub(crate) fn discover_live_agy_identity_excluding(
    root_pid: u32,
    fg_pid: Option<u32>,
    exclude_ids: &[String],
) -> Option<(PathBuf, String, PathBuf)> {
    let (agy_root, conv_id) = discover_agy_from_pids_excluding(root_pid, fg_pid, exclude_ids)?;
    let path = agy_transcript_for_conv(&agy_root, &conv_id)
        .unwrap_or_else(|| agy_root.join("conversations").join(format!("{conv_id}.db")));
    Some((agy_root, conv_id, path))
}

fn read_agy_first_user_prompt(agy_root: &Path, conv_id: &str) -> Option<String> {
    if !crate::agent::control::valid_session_id(conv_id) {
        return None;
    }
    for cand in agy_candidate_dirs(agy_root, true) {
        let conv_dir = cand.join("brain").join(conv_id);
        let logs = conv_dir.join(".system_generated/logs");
        for file_path in [
            logs.join("transcript.jsonl"),
            logs.join("transcript_full.jsonl"),
            conv_dir.join("transcript.jsonl"),
        ] {
            let Ok(file) = File::open(&file_path) else {
                continue;
            };
            let mut reader = BufReader::with_capacity(8192, file.take(64 * 1024));
            let mut line = Vec::new();
            for _ in 0..64 {
                line.clear();
                let Ok(n) = reader.read_until(b'\n', &mut line) else {
                    break;
                };
                if n == 0 {
                    break;
                }
                let Ok(v) = serde_json::from_slice::<Value>(&line) else {
                    continue;
                };
                let source = v.get("source").and_then(Value::as_str).unwrap_or("");
                let rec_type = v.get("type").and_then(Value::as_str).unwrap_or("");
                let role = v.get("role").and_then(Value::as_str).unwrap_or("");
                if matches!(source, "USER_EXPLICIT" | "USER")
                    || matches!(rec_type, "USER_INPUT" | "REQUEST")
                    || role == "user"
                {
                    let content = v
                        .get("content")
                        .or_else(|| v.get("text"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if source.eq_ignore_ascii_case("SYSTEM") && !content.contains("<USER_REQUEST>")
                    {
                        continue;
                    }
                    let req = extract_agy_user_request(content);
                    if req.is_empty() || is_injected_user_context(&req) {
                        continue;
                    }
                    let cleaned = krill_proto::git::clean_user_prompt(&req);
                    let candidate = if cleaned.is_empty() {
                        req.as_str()
                    } else {
                        cleaned.as_str()
                    };
                    let single = one_line(candidate);
                    if !single.is_empty() {
                        return truncate_live_title(&single);
                    }
                }
            }
        }
    }
    None
}

struct AgyLiveTitleEntry {
    agy_root: Option<PathBuf>,
    conv_id: Option<String>,
    discovered_tp: Option<PathBuf>,
    title: Option<String>,
    pbtxt_mtime_ns: u128,
    checked_at: Instant,
}

static AGY_LIVE_TITLE_CACHE: OnceLock<Mutex<BTreeMap<u64, AgyLiveTitleEntry>>> = OnceLock::new();
static AGY_LIVE_TITLE_INFLIGHT: OnceLock<Mutex<BTreeSet<u64>>> = OnceLock::new();
static AGY_SWR_REVISION: AtomicU64 = AtomicU64::new(0);

const MAX_AGY_SWR_INFLIGHT: usize = 64;

pub(crate) fn agy_swr_revision() -> u64 {
    AGY_SWR_REVISION.load(Ordering::Acquire)
}

pub(crate) fn bump_agy_swr_revision() {
    AGY_SWR_REVISION.fetch_add(1, Ordering::Release);
}

pub(crate) fn try_claim_agy_swr(
    sessions: &[krill_proto::SessionId],
) -> Vec<krill_proto::SessionId> {
    let mutex = AGY_LIVE_TITLE_INFLIGHT.get_or_init(|| Mutex::new(BTreeSet::new()));
    let mut inflight = lock(mutex);
    let mut claimed = Vec::new();
    for &id in sessions {
        if inflight.len() >= MAX_AGY_SWR_INFLIGHT {
            break;
        }
        if inflight.insert(id.0) {
            claimed.push(id);
        }
    }
    claimed
}

pub(crate) fn release_agy_swr(sessions: &[krill_proto::SessionId]) {
    let Some(mutex) = AGY_LIVE_TITLE_INFLIGHT.get() else {
        return;
    };
    let mut inflight = lock(mutex);
    for id in sessions {
        inflight.remove(&id.0);
    }
}

fn needs_agy_store_binding(stored: Option<&crate::agent::control::StoredLaunch>) -> bool {
    stored.is_some_and(|s| {
        s.session_id.is_none()
            || s.transcript_path.is_none()
            || s.transcript_path
                .as_deref()
                .is_some_and(crate::agent::control::is_agy_conversation_db_path)
    })
}

fn agy_discovered_from_entry(
    entry: &AgyLiveTitleEntry,
    stored: Option<&crate::agent::control::StoredLaunch>,
) -> Option<(String, Option<PathBuf>)> {
    if !needs_agy_store_binding(stored) {
        return None;
    }
    entry.conv_id.as_ref().and_then(|cid| {
        (stored.is_some_and(|s| s.session_id.is_none()) || entry.discovered_tp.is_some())
            .then(|| (cid.clone(), entry.discovered_tp.clone()))
    })
}

pub(crate) struct CachedAgyTitle {
    pub title: Option<String>,
    pub discovered: Option<(String, Option<PathBuf>)>,
    pub stale: bool,
}

/// 캐시된 `agy` 제목·바인딩 정보만 즉시 반환하고 백그라운드 갱신 필요 여부(`stale`)를 알린다.
/// 동기 OS PID/vnode 탐색을 수행하지 않아 모바일 대시보드 스냅샷이 절대 블로킹되지 않는다.
pub(crate) fn cached_live_agy_title(
    session: krill_proto::SessionId,
    stored: Option<&crate::agent::control::StoredLaunch>,
) -> CachedAgyTitle {
    let cache_mutex = AGY_LIVE_TITLE_CACHE.get_or_init(|| Mutex::new(BTreeMap::new()));
    let cache = lock(cache_mutex);
    let Some(entry) = cache.get(&session.0) else {
        return CachedAgyTitle {
            title: None,
            discovered: None,
            stale: true,
        };
    };
    let ttl = if entry.title.is_some() || entry.conv_id.is_some() {
        Duration::from_secs(2)
    } else {
        Duration::from_secs(1)
    };
    let stale = entry.checked_at.elapsed() >= ttl;
    let discovered = agy_discovered_from_entry(entry, stored);
    CachedAgyTitle {
        title: entry.title.clone(),
        discovered,
        stale,
    }
}

/// 실행 중인 Antigravity(`agy`) 세션의 대화 제목·요약을 조회한다.
/// OSC 0/2 터미널 타이틀을 내보내지 않는 `agy`를 위해 `annotations/<id>.pbtxt`와 트랜스크립트 첫 프롬프트를 읽는다.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "production callers use resolve_live_agy_title_excluding"
    )
)]
pub(crate) fn resolve_live_agy_title(
    session: krill_proto::SessionId,
    root_pid: u32,
    fg_pid: Option<u32>,
    exited: bool,
    stored: Option<&crate::agent::control::StoredLaunch>,
) -> (Option<String>, Option<(String, Option<PathBuf>)>) {
    resolve_live_agy_title_excluding(session, root_pid, fg_pid, exited, stored, &[])
}

pub(crate) fn resolve_live_agy_title_excluding(
    session: krill_proto::SessionId,
    root_pid: u32,
    fg_pid: Option<u32>,
    exited: bool,
    stored: Option<&crate::agent::control::StoredLaunch>,
    exclude_ids: &[String],
) -> (Option<String>, Option<(String, Option<PathBuf>)>) {
    let cache_mutex = AGY_LIVE_TITLE_CACHE.get_or_init(|| Mutex::new(BTreeMap::new()));
    let needs_store_binding = needs_agy_store_binding(stored);
    let cached_snapshot = {
        let cache = lock(cache_mutex);
        if let Some(entry) = cache.get(&session.0) {
            let ttl = if entry.title.is_some() || entry.conv_id.is_some() {
                Duration::from_secs(2)
            } else {
                Duration::from_secs(1)
            };
            if entry.checked_at.elapsed() < ttl {
                let discovered = if needs_store_binding {
                    agy_discovered_from_entry(entry, stored)
                } else {
                    None
                };
                return (entry.title.clone(), discovered);
            }
            Some((
                entry.agy_root.clone(),
                entry.conv_id.clone(),
                entry.title.clone(),
                entry.pbtxt_mtime_ns,
            ))
        } else {
            None
        }
    };

    let mut resolved_pair: Option<(PathBuf, String)> = None;
    let mut discovered_for_store: Option<(String, Option<PathBuf>)> = None;

    if let Some(s) = stored {
        if let Some(tp) = s.transcript_path.as_deref() {
            resolved_pair = agy_root_and_id_from_path(Path::new(tp));
        }
        if resolved_pair.is_none()
            && let Some(sid) = s
                .session_id
                .as_deref()
                .filter(|id| crate::agent::control::valid_session_id(id))
        {
            let mut bases = Vec::new();
            if let Some(acc) = &s.account
                && !acc.dir.is_empty()
            {
                bases.push(PathBuf::from(&acc.dir));
            }
            bases.push(crate::usage::accounts::default_home());
            'search: for base in bases {
                for cand in agy_candidate_dirs(&base, true) {
                    if cand
                        .join("annotations")
                        .join(format!("{sid}.pbtxt"))
                        .is_file()
                        || cand.join("brain").join(sid).is_dir()
                        || cand.join("presence").join(format!("{sid}.lock")).is_file()
                        || cand
                            .join("conversations")
                            .join(format!("{sid}.db"))
                            .is_file()
                        || cand.join("sessions").join(format!("{sid}.jsonl")).is_file()
                    {
                        resolved_pair = Some((cand, sid.to_owned()));
                        break 'search;
                    }
                }
            }
        }
    }

    if resolved_pair.is_none()
        && !exited
        && let Some((agy_root, conv_id)) =
            discover_agy_from_pids_excluding(root_pid, fg_pid, exclude_ids)
    {
        resolved_pair = Some((agy_root, conv_id));
    }

    if resolved_pair.is_none()
        && let Some((Some(prev_root), Some(prev_id), _, _)) = &cached_snapshot
        && !exclude_ids.iter().any(|ex| ex == prev_id)
    {
        resolved_pair = Some((prev_root.clone(), prev_id.clone()));
    }

    if let Some((ref agy_root, ref conv_id)) = resolved_pair
        && stored.is_some_and(|s| {
            s.session_id.is_none()
                || s.transcript_path.is_none()
                || s.transcript_path
                    .as_deref()
                    .is_some_and(crate::agent::control::is_agy_conversation_db_path)
        })
    {
        let tp = agy_transcript_for_conv(agy_root, conv_id);
        if stored.is_some_and(|s| s.session_id.is_none()) || tp.is_some() {
            discovered_for_store = Some((conv_id.clone(), tp));
        }
    }

    let Some((agy_root, conv_id)) = resolved_pair else {
        let mut cache = lock(cache_mutex);
        let changed = cache.get(&session.0).is_some_and(|prev| {
            prev.title.is_some() || prev.conv_id.is_some() || prev.discovered_tp.is_some()
        });
        if cache.len() >= 128 && !cache.contains_key(&session.0) {
            cache.pop_first();
        }
        cache.insert(
            session.0,
            AgyLiveTitleEntry {
                agy_root: None,
                conv_id: None,
                discovered_tp: None,
                title: None,
                pbtxt_mtime_ns: 0,
                checked_at: Instant::now(),
            },
        );
        drop(cache);
        if changed {
            bump_agy_swr_revision();
        }
        return (None, None);
    };

    let pbtxt_path = agy_root
        .join("annotations")
        .join(format!("{conv_id}.pbtxt"));
    let mtime_ns = file_mtime_ns(&pbtxt_path);
    if let Some((_, Some(prev_id), Some(prev_title), prev_mtime)) = &cached_snapshot
        && prev_id == &conv_id
        && (*prev_mtime == u128::MAX || (mtime_ns > 0 && *prev_mtime == mtime_ns))
    {
        let mut cache = lock(cache_mutex);
        let next_tp = discovered_for_store.as_ref().and_then(|(_, tp)| tp.clone());
        let mut tp_changed = false;
        if let Some(entry) = cache.get_mut(&session.0) {
            tp_changed = entry.discovered_tp != next_tp;
            entry.discovered_tp = next_tp;
            entry.checked_at = Instant::now();
        }
        drop(cache);
        if tp_changed {
            bump_agy_swr_revision();
        }
        return (Some(prev_title.clone()), discovered_for_store);
    }

    // Antigravity의 `annotations/<id>.pbtxt`는 한국어 대화도 항상 영어로 요약하므로
    // 사용자가 입력한 첫 프롬프트(첨부 경로·태그 제거본)를 우선 표시하고, 없을 때만 `.pbtxt`로 폴백한다.
    let prompt_title = read_agy_first_user_prompt(&agy_root, &conv_id);
    let recorded_mtime = if prompt_title.is_some() {
        u128::MAX
    } else {
        mtime_ns
    };
    let title = prompt_title.or_else(|| {
        if mtime_ns > 0 {
            read_agy_annotation_title(&agy_root, &conv_id)
        } else {
            None
        }
    });
    let recorded_mtime = if title.is_some() { recorded_mtime } else { 0 };
    let next_tp = discovered_for_store.as_ref().and_then(|(_, tp)| tp.clone());
    let mut cache = lock(cache_mutex);
    let changed = cache.get(&session.0).is_none_or(|prev| {
        prev.conv_id.as_deref() != Some(conv_id.as_str())
            || prev.title != title
            || prev.discovered_tp != next_tp
    });
    if cache.len() >= 128 && !cache.contains_key(&session.0) {
        cache.pop_first();
    }
    cache.insert(
        session.0,
        AgyLiveTitleEntry {
            agy_root: Some(agy_root),
            conv_id: Some(conv_id),
            discovered_tp: next_tp,
            title: title.clone(),
            pbtxt_mtime_ns: recorded_mtime,
            checked_at: Instant::now(),
        },
    );
    drop(cache);
    if changed {
        bump_agy_swr_revision();
    }
    (title, discovered_for_store)
}

fn extract_agy_workspace_from_text(content: &str) -> Option<String> {
    for line in content.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Command Working Directory:") {
            let p = rest.trim();
            if is_absolute_history_path(p) {
                return Some(p.to_owned());
            }
        }
    }
    None
}

pub(super) fn extract_agy_workspace_from_record(v: &Value) -> Option<String> {
    if let Some(c) = v
        .get("cwd")
        .or_else(|| v.get("workspace"))
        .and_then(Value::as_str)
        .map(|s| s.trim().trim_matches('"'))
        && is_absolute_history_path(c)
    {
        return Some(c.to_owned());
    }
    let content = v
        .get("content")
        .or_else(|| v.get("text"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if let Some(cwd) = extract_agy_workspace_from_text(content) {
        return Some(cwd);
    }
    if let Some(calls) = v.get("tool_calls").and_then(Value::as_array) {
        for call in calls {
            let Some(args) = call.get("args").or_else(|| call.get("arguments")) else {
                continue;
            };
            for key in ["Cwd", "cwd", "SearchDirectory", "DirectoryPath"] {
                if let Some(val) = args
                    .get(key)
                    .and_then(Value::as_str)
                    .map(|s| s.trim().trim_matches('"'))
                    && is_absolute_history_path(val)
                {
                    return Some(val.to_owned());
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod agy_title_tests {
    use super::*;

    #[test]
    fn parse_pbtxt_title_decodes_utf8_and_octal_escapes() {
        let raw = "last_user_view_time {\n  seconds: 1776937878\n}\ntitle: \"Fix \\354\\225\\210\\355\\213\\260\\352\\267\\270\\353\\236\\230\\353\\271\\204\\355\\213\\260 Title & \\\"Photo\\\"\"\n";
        assert_eq!(
            parse_pbtxt_title(raw.as_bytes()).as_deref(),
            Some("Fix 안티그래비티 Title & \"Photo\"")
        );
    }

    #[test]
    fn resolve_live_agy_title_prefers_cleaned_prompt_over_english_annotations_and_falls_back() {
        let root = std::env::temp_dir().join(format!("krill-agy-title-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let agy_root = root.join(".gemini/antigravity-cli");
        let conv_id = "c28a49fb-6183-4c21-b219-2d9e17531a04";
        let log_dir = agy_root
            .join("brain")
            .join(conv_id)
            .join(".system_generated/logs");
        fs::create_dir_all(&log_dir).unwrap();
        let transcript = log_dir.join("transcript.jsonl");

        let stored = crate::agent::control::StoredLaunch {
            profile: "agy".into(),
            permission: krill_proto::agent::Permission::Manual,
            session_id: Some(conv_id.into()),
            transcript_path: Some(transcript.to_string_lossy().into_owned()),
            cwd: Vec::new(),
            hibernation_blocked: false,
            account: None,
            bot_instructions: None,
            launched_at: None,
        };

        let ann_dir = agy_root.join("annotations");
        fs::create_dir_all(&ann_dir).unwrap();
        fs::write(
            ann_dir.join(format!("{conv_id}.pbtxt")),
            "title: \"Fix Antigravity Session Titles & Mobile Photo Button\"\n",
        )
        .unwrap();

        let (ann_fallback, discovered) =
            resolve_live_agy_title(krill_proto::SessionId(9001), 0, None, false, Some(&stored));
        assert!(discovered.is_none());
        assert_eq!(
            ann_fallback.as_deref(),
            Some("Fix Antigravity Session Titles & Mobile Photo Button")
        );

        fs::write(
            &transcript,
            "{\"type\":\"USER_INPUT\",\"content\":\"<USER_REQUEST>\\n'/var/folders/nm/jz7t2dm539597y551gd3tzw40000gn/T/krill-paste/mobile-f14066a1.jpg' 안티그래비티도 제목인지 내용 요약 뜨게하고\\n</USER_REQUEST>\"}\n",
        )
        .unwrap();

        let (prompt_title, _) =
            resolve_live_agy_title(krill_proto::SessionId(9002), 0, None, false, Some(&stored));
        assert_eq!(
            prompt_title.as_deref(),
            Some("안티그래비티도 제목인지 내용 요약 뜨게하고")
        );

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn resolve_live_agy_title_caps_multibyte_utf8_within_control_max_title_text() {
        use krill_proto::screen::Msg as _;

        let root =
            std::env::temp_dir().join(format!("krill-agy-title-utf8-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let agy_root = root.join(".gemini/antigravity-cli");
        let conv_id = "d3462946-8e91-41c8-a596-f077854ed0ac";
        let log_dir = agy_root
            .join("brain")
            .join(conv_id)
            .join(".system_generated/logs");
        fs::create_dir_all(&log_dir).unwrap();
        let transcript = log_dir.join("transcript.jsonl");
        let long_korean = "우리 서비스 광고 10만원 돌렸는데 매출이 0이야. ".repeat(8);
        fs::write(
            &transcript,
            format!(
                "{{\"type\":\"USER_INPUT\",\"content\":\"<USER_REQUEST>\\n{long_korean}\\n</USER_REQUEST>\"}}\n"
            ),
        )
        .unwrap();

        let stored = crate::agent::control::StoredLaunch {
            profile: "agy".into(),
            permission: krill_proto::agent::Permission::Manual,
            session_id: Some(conv_id.into()),
            transcript_path: Some(transcript.to_string_lossy().into_owned()),
            cwd: Vec::new(),
            hibernation_blocked: false,
            account: None,
            bot_instructions: None,
            launched_at: None,
        };

        let (title, _) =
            resolve_live_agy_title(krill_proto::SessionId(9003), 0, None, false, Some(&stored));
        let title = title.expect("title resolved");
        assert!(title.len() <= krill_proto::control::MAX_TITLE_TEXT);
        assert!(title.ends_with('…'));

        let mut status = krill_proto::control::AgentStatus::UNKNOWN;
        status.title = Some(title);
        let reply =
            krill_proto::control::Reply::States(vec![krill_proto::control::SessionStatus {
                session: krill_proto::SessionId(9003),
                status,
            }]);
        let frame = reply.encode().expect("encode States");
        let decoded =
            krill_proto::control::Reply::decode(frame[4], frame.get(5..).expect("ipc body"))
                .expect("decode States must succeed for multibyte agy title");
        assert_eq!(decoded, reply);

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn agy_live_title_cache_applies_cooldowns_when_unbound() {
        let session = krill_proto::SessionId(u64::MAX - 42);
        let cache_mutex = AGY_LIVE_TITLE_CACHE.get_or_init(|| Mutex::new(BTreeMap::new()));
        lock(cache_mutex).remove(&session.0);

        let root = std::env::temp_dir().join(format!(
            "krill-agy-live-title-cooldown-{}",
            std::process::id()
        ));
        fs::remove_dir_all(&root).ok();
        let agy_root = root.join(".gemini/antigravity-cli");
        let conv_id = "e7142b83-5c02-49d0-9b7a-112233445566";
        let log_dir = agy_root
            .join("brain")
            .join(conv_id)
            .join(".system_generated/logs");
        fs::create_dir_all(&log_dir).unwrap();
        let transcript = log_dir.join("transcript.jsonl");
        fs::write(
            &transcript,
            "{\"type\":\"USER_INPUT\",\"content\":\"<USER_REQUEST>\\nDisk Title\\n</USER_REQUEST>\"}\n",
        )
        .unwrap();

        let unbound = crate::agent::control::StoredLaunch {
            profile: "agy".into(),
            permission: krill_proto::agent::Permission::Manual,
            session_id: None,
            transcript_path: None,
            cwd: Vec::new(),
            hibernation_blocked: false,
            account: None,
            bot_instructions: None,
            launched_at: None,
        };
        let missing_transcript = crate::agent::control::StoredLaunch {
            session_id: Some(conv_id.into()),
            account: Some(crate::agent::control::LaunchAccount {
                id: String::new(),
                env_key: String::new(),
                dir: root.to_string_lossy().into_owned(),
            }),
            ..unbound.clone()
        };

        assert_eq!(
            resolve_live_agy_title(session, 0, None, false, Some(&unbound)),
            (None, None)
        );
        assert_eq!(
            resolve_live_agy_title(session, 0, None, false, Some(&missing_transcript)),
            (None, None),
            "1s negative cooldown holds even when transcript_path is unbound"
        );

        lock(cache_mutex)
            .get_mut(&session.0)
            .expect("negative entry recorded")
            .checked_at = Instant::now()
            .checked_sub(Duration::from_millis(1100))
            .expect("backdate 1.1s");
        assert_eq!(
            resolve_live_agy_title(session, 0, None, false, Some(&missing_transcript)),
            (
                Some("Disk Title".into()),
                Some((conv_id.into(), Some(transcript.clone())))
            )
        );

        let seeded_tp = agy_root.join("sessions").join(format!("{conv_id}.jsonl"));
        lock(cache_mutex).insert(
            session.0,
            AgyLiveTitleEntry {
                agy_root: Some(agy_root.clone()),
                conv_id: Some(conv_id.into()),
                discovered_tp: Some(seeded_tp.clone()),
                title: Some("Preseeded Live Title".into()),
                pbtxt_mtime_ns: 0,
                checked_at: Instant::now()
                    .checked_sub(Duration::from_millis(1200))
                    .expect("backdate 1.2s"),
            },
        );

        assert_eq!(
            resolve_live_agy_title(session, 0, None, false, Some(&unbound)),
            (
                Some("Preseeded Live Title".into()),
                Some((conv_id.into(), Some(seeded_tp)))
            ),
            "2s positive cooldown serves cached title and discovered binding when unbound"
        );

        lock(cache_mutex)
            .get_mut(&session.0)
            .expect("positive entry retained")
            .checked_at = Instant::now()
            .checked_sub(Duration::from_millis(2100))
            .expect("backdate 2.1s");
        assert_eq!(
            resolve_live_agy_title(session, 0, None, false, Some(&unbound)),
            (
                Some("Disk Title".into()),
                Some((conv_id.into(), Some(transcript)))
            )
        );

        lock(cache_mutex).remove(&session.0);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn agy_root_and_id_from_vnodes_requires_unambiguous_presence_lock() {
        let root = PathBuf::from("/tmp/krill-agy-vnodes/.gemini/antigravity-cli");
        let conv_id = "0373fc46-0d68-498c-9c95-c8dd17bd4352";
        let other_id = "1f11082a-215d-4b11-941a-28f6acdc1b75";

        assert!(
            agy_root_and_id_from_vnodes(&[
                root.join("conversations").join(format!("{conv_id}.db")),
                root.join("conversations").join(format!("{conv_id}.db-wal")),
                root.join("conversations").join(format!("{conv_id}.db-shm")),
                root.join("annotations").join(format!("{conv_id}.pbtxt")),
                root.join("sessions").join(format!("{conv_id}.jsonl")),
                root.join("brain")
                    .join(conv_id)
                    .join(".system_generated/logs/transcript.jsonl"),
                root.join("brain").join(conv_id).join("scratch.lock"),
            ])
            .is_none()
        );

        let found = agy_root_and_id_from_vnodes(&[
            root.join("conversations").join(format!("{other_id}.db")),
            root.join("annotations").join(format!("{other_id}.pbtxt")),
            root.join("brain").join(other_id).join("scratch.lock"),
            root.join("presence").join(format!("{conv_id}.lock")),
        ])
        .expect("presence lock identifies active conversation");
        assert_eq!(found, (root.clone(), conv_id.to_owned()));

        assert!(
            agy_root_and_id_from_vnodes(&[
                root.join("presence").join(format!("{conv_id}.lock")),
                root.join("presence").join(format!("{other_id}.lock")),
            ])
            .is_none()
        );
    }
}

#[cfg(test)]
mod excerpt_window_tests {
    use super::*;

    #[test]
    fn vault_excerpt_preserves_late_hit_and_balances_context() {
        let text = format!("{}needle{}", "앞".repeat(MAX_TEXT), "뒤".repeat(500));
        let snippet = extract_snippet(&text, &["needle".to_owned()]);
        assert!(snippet.contains("needle"));
        assert!(snippet.starts_with('…') && snippet.ends_with('…'));
        let prefix = snippet
            .split("needle")
            .next()
            .unwrap_or_default()
            .chars()
            .count();
        assert!((60..80).contains(&prefix));
    }

    #[test]
    fn vault_excerpt_unicode_lowercase_expansion_and_long_hit() {
        let text = format!("{}TARGET{}", "İ".repeat(500), "한".repeat(500));
        assert!(extract_snippet(&text, &["target".to_owned()]).contains("TARGET"));
        let term = "검색".repeat(SNIPPET_CHARS);
        let text = format!("{}{}{}", "앞".repeat(200), term, "뒤".repeat(200));
        assert!(extract_snippet(&text, std::slice::from_ref(&term)).contains(&term));
        assert_eq!(extract_snippet("짧은 문장", &[]), "짧은 문장");
        assert!(extract_snippet(&"끝".repeat(300), &[]).ends_with('…'));
    }
}

#[cfg(test)]
mod path_scope_regressions {
    use super::*;
    #[test]
    fn query_paths_and_inline_drive_filters_use_directory_boundaries() {
        for query in [
            SearchQuery {
                paths: vec![r"C:\work\app".into()],
                ..Default::default()
            },
            SearchQuery {
                query: "path:C:/work/app".into(),
                ..Default::default()
            },
        ] {
            let parsed = ParsedQuery::parse(&query);
            assert!(parsed.matches_path(r"C:\WORK\app\sub"));
            assert!(!parsed.matches_path("c:/work/app-old"));
        }
        let parsed = ParsedQuery::parse(&SearchQuery {
            paths: vec!["/work/App".into()],
            ..Default::default()
        });
        assert!(!parsed.matches_path("/work/app"));
    }
    #[cfg(windows)]
    #[test]
    fn native_query_scope_keeps_case_sensitive_filesystem_identity() {
        let root =
            std::env::temp_dir().join(format!("krill-vault-query-case-{}", std::process::id()));
        let upper = root.join("Case");
        let lower = root.join("case");
        std::fs::create_dir_all(upper.join("sub")).unwrap();
        std::fs::create_dir_all(lower.join("sub")).unwrap();
        let same = same_file::is_same_file(&upper, &lower).unwrap();
        for requested in [&upper, &lower] {
            for query in [
                SearchQuery {
                    paths: vec![requested.display().to_string()],
                    ..Default::default()
                },
                SearchQuery {
                    query: format!("path:{}", requested.display()),
                    ..Default::default()
                },
            ] {
                let parsed = ParsedQuery::parse(&query);
                assert!(parsed.matches_path(&requested.join("sub").display().to_string()));
                let other = if requested == &upper { &lower } else { &upper };
                assert_eq!(
                    parsed.matches_path(&other.join("sub").display().to_string()),
                    same
                );
            }
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod cache_budget_tests {
    use super::*;

    fn entry(bytes: usize) -> CachedVaultDoc {
        CachedVaultDoc {
            mtime_ns: 1,
            size: 1,
            doc: VaultDoc {
                agent: VaultAgent::Claude,
                id: String::new(),
                cwd: String::new(),
                modified: 0,
                title: String::new(),
                summary: String::new(),
                messages: vec![(String::new(), "x".repeat(bytes))],
            },
            has_primary_title: true,
            partial: false,
            skipped: false,
        }
    }

    #[test]
    fn cache_is_bounded_by_bytes() {
        let (a, b, c) = (Path::new("/a"), Path::new("/b"), Path::new("/c"));
        store_cached_doc_capped(a, entry(600), 1000);
        let one = VAULT_CACHE_BYTES.load(Ordering::Relaxed);
        store_cached_doc_capped(b, entry(600), 1000);
        assert!(lookup_cached_doc(a, 1, 1).is_none(), "oldest entry evicted");
        assert!(lookup_cached_doc(b, 1, 1).is_some());
        store_cached_doc_capped(c, entry(2000), 1000);
        assert!(
            lookup_cached_doc(c, 1, 1).is_none(),
            "oversized doc not retained"
        );
        assert!(lookup_cached_doc(b, 1, 1).is_some());
        assert_eq!(
            VAULT_CACHE_BYTES.load(Ordering::Relaxed),
            one,
            "evicted entries give back exactly what they counted"
        );
    }

    /// 검색이 캐시에 남긴 실제 힙(jemalloc 스레드 카운터)이 예산 안이고, 회계가 그 힙을 따라간다.
    #[cfg(not(windows))]
    #[test]
    fn cache_budget_bounds_the_heap_it_retains() {
        use tikv_jemalloc_ctl::thread::{allocatedp, deallocatedp};
        let (allocated, deallocated) = (allocatedp::read().unwrap(), deallocatedp::read().unwrap());
        let heap = || i128::from(allocated.get()) - i128::from(deallocated.get());
        let root = std::env::temp_dir().join(format!("vault-cache-heap-{}", std::process::id()));
        // 42바이트 줄(한 글자 메시지)과 437바이트 줄 대화. 둘 다 캐시 예산보다 크다.
        for (content, files) in [(1, 16), (396, 20)] {
            fs::remove_dir_all(&root).ok();
            let dir = root.join("claude/projects/-tmp-heap");
            fs::create_dir_all(&dir).unwrap();
            let line = format!(
                "{{\"type\":\"user\",\"message\":{{\"content\":\"{}\"}}}}\n",
                "x".repeat(content)
            );
            for i in 0..files {
                let id = format!("{i:08x}-2222-4333-8444-555555555555");
                let mut body = format!("{{\"sessionId\":\"{id}\",\"cwd\":\"/tmp/heap\"}}\n");
                while body.len() + line.len() <= 500 * 1024 {
                    body.push_str(&line);
                }
                fs::write(dir.join(format!("{id}.jsonl")), body).unwrap();
            }
            let roots = VaultRoots {
                claude: vec![root.join("claude")],
                ..VaultRoots::default()
            };
            let clear = || {
                VAULT_CACHE.lock().unwrap().clear();
                VAULT_CACHE_BYTES.store(0, Ordering::Relaxed);
            };
            // 첫 검색은 지연 초기화되는 전역까지 할당하므로 비우고 다시 잰다.
            drop(search_in_with_time_budget(
                &roots,
                &SearchQuery::default(),
                Duration::from_secs(60),
            ));
            clear();
            let before = heap();
            let snapshot = search_in_with_time_budget(
                &roots,
                &SearchQuery::default(),
                Duration::from_secs(60),
            );
            assert!(
                !snapshot.truncated,
                "{content}: scan budget must not cut the corpus"
            );
            drop(snapshot);
            let retained = heap() - before;
            let counted = i128::try_from(VAULT_CACHE_BYTES.load(Ordering::Relaxed)).unwrap();
            let budget = i128::try_from(MAX_CACHE_BYTES).unwrap();
            assert!(
                retained <= budget && (retained - counted).abs() <= counted / 50,
                "{content}-byte messages: retained {retained} B, counted {counted} B, budget {budget} B"
            );
            clear();
        }
        fs::remove_dir_all(&root).ok();
    }
}

#[cfg(test)]
mod injected_transcript_filter_tests {
    use super::*;

    #[test]
    fn strip_injected_user_blocks_handles_multiple_tags_utf8_and_unclosed_truncation() {
        let mixed = "한글 첫 문장\n<ADDITIONAL_METADATA>{\"k\":\"값\"}</ADDITIONAL_METADATA>\n<system-reminder>\n내부 지시\n</system-reminder>\n한글 둘째 문장\n<USER_SETTINGS_CHANGE>{\"model\":\"x\"}</USER_SETTINGS_CHANGE>\n<EPHEMERAL_MESSAGE>임시</EPHEMERAL_MESSAGE>\n<system_instruction>지침1</system_instruction>\n<system-instruction>지침2</system-instruction>";
        assert_eq!(
            strip_injected_user_blocks(mixed),
            "한글 첫 문장\n한글 둘째 문장"
        );

        // Unclosed trailing block with multibyte UTF-8 text before it must not panic or leak.
        let truncated = "한글 질문 끝\n<ADDITIONAL_METADATA>{\"broken\":\"한글 잘림";
        assert_eq!(strip_injected_user_blocks(truncated), "한글 질문 끝");
        assert_eq!(strip_injected_user_blocks("<system-reminder>잘린 블록"), "");

        // <CONTEXT_SUMMARY> without <USER_REQUEST> and only metadata around it -> "".
        assert_eq!(
            strip_injected_user_blocks(
                "<CONTEXT_SUMMARY>이전 대화 요약</CONTEXT_SUMMARY>\n<ADDITIONAL_METADATA>{\"a\":1}</ADDITIONAL_METADATA>"
            ),
            ""
        );
        assert_eq!(
            strip_injected_user_blocks(
                "<ADDITIONAL_METADATA>{\"a\":1}</ADDITIONAL_METADATA>\n<CONTEXT_SUMMARY>이전 대화 요약</CONTEXT_SUMMARY>"
            ),
            ""
        );
    }

    #[test]
    fn is_injected_user_context_and_extract_agy_user_request_cover_all_runtime_tags() {
        assert!(is_injected_user_context("   \n\t "));
        assert!(is_injected_user_context("[plan review]"));
        assert!(is_injected_user_context("[plan review]\nReview steps"));
        assert!(is_injected_user_context("[plan review] please review"));
        assert!(!is_injected_user_context("[plan review]s are helpful"));

        assert!(is_injected_user_context(
            "<CONTEXT_SUMMARY>sum</CONTEXT_SUMMARY>\n<ADDITIONAL_METADATA>meta</ADDITIONAL_METADATA>"
        ));
        assert!(!is_injected_user_context(
            "<CONTEXT_SUMMARY>sum</CONTEXT_SUMMARY>\n<USER_REQUEST>질문</USER_REQUEST>"
        ));
        assert!(is_injected_user_context(
            "<ADDITIONAL_METADATA>meta</ADDITIONAL_METADATA>"
        ));
        assert!(!is_injected_user_context(
            "<ADDITIONAL_METADATA>meta</ADDITIONAL_METADATA>\n<USER_REQUEST>질문</USER_REQUEST>"
        ));

        for sample in [
            "<USER_SETTINGS_CHANGE>x</USER_SETTINGS_CHANGE>",
            "<EPHEMERAL_MESSAGE>x</EPHEMERAL_MESSAGE>",
            "<local-command-stderr>err</local-command-stderr>",
            "<system_instruction>x</system_instruction>",
            "<system-instruction>x</system-instruction>",
            "<turn_aborted>x</turn_aborted>",
            "Caveat: The messages below were generated by the user while running local commands. DO NOT respond to these messages.",
        ] {
            assert!(is_injected_user_context(sample), "{sample}");
        }

        assert_eq!(
            extract_agy_user_request(
                "<USER_REQUEST>실제 질문</USER_REQUEST>\n<ADDITIONAL_METADATA>{\"a\":1}</ADDITIONAL_METADATA>\n<USER_SETTINGS_CHANGE>{\"b\":2}</USER_SETTINGS_CHANGE>"
            ),
            "실제 질문"
        );
        assert_eq!(
            extract_agy_user_request(
                "<USER_REQUEST>실제 질문\n<system-reminder>숨김</system-reminder></USER_REQUEST>"
            ),
            "실제 질문"
        );
        assert_eq!(
            extract_agy_user_request(
                "<CONTEXT_SUMMARY>요약</CONTEXT_SUMMARY>\n<ADDITIONAL_METADATA>{\"a\":1}</ADDITIONAL_METADATA>"
            ),
            ""
        );
        assert_eq!(extract_agy_user_request("[plan review]\nPlease check"), "");
    }

    #[test]
    fn vault_search_filters_injected_agy_system_compaction_plan_review_and_reminders() {
        let root =
            std::env::temp_dir().join(format!("vault-injected-filter-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();

        let cwd_json =
            serde_json::to_string(&root.join("workspace").to_string_lossy().into_owned()).unwrap();

        let agy_root = root.join("agy");
        let agy_id = "aaaaaaaa-2222-4333-8444-555555555555";
        let agy_logs = agy_root
            .join("brain")
            .join(agy_id)
            .join(".system_generated/logs");
        fs::create_dir_all(&agy_logs).unwrap();
        fs::write(
            agy_logs.join("transcript.jsonl"),
            format!(
                concat!(
                    "{{\"step_index\":0,\"source\":\"SYSTEM\",\"type\":\"USER_INPUT\",\"cwd\":{cwd},\"content\":\"SystemSecretAlpha <system_instruction>hidden</system_instruction>\"}}\n",
                    "{{\"step_index\":1,\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\",\"content\":\"<CONTEXT_SUMMARY>CompactionSecretBeta</CONTEXT_SUMMARY>\\n<ADDITIONAL_METADATA>{{\\\"meta\\\":\\\"MetaSecretGamma\\\"}}</ADDITIONAL_METADATA>\"}}\n",
                    "{{\"step_index\":2,\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\",\"content\":\"<USER_REQUEST>[plan review]\\nPlanReviewSecretDelta</USER_REQUEST>\"}}\n",
                    "{{\"step_index\":3,\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\",\"content\":\"<USER_REQUEST>실제 질문</USER_REQUEST>\\n<ADDITIONAL_METADATA>{{\\\"meta\\\":\\\"MetaSecretEpsilon\\\"}}</ADDITIONAL_METADATA>\\n<USER_SETTINGS_CHANGE>{{\\\"setting\\\":\\\"SettingsSecretZeta\\\"}}</USER_SETTINGS_CHANGE>\"}}\n",
                    "{{\"step_index\":4,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"content\":\"정상 답변입니다\"}}\n"
                ),
                cwd = cwd_json,
            ),
        )
        .unwrap();

        let claude_root = root.join("claude");
        let claude_proj = claude_root.join("projects/-tmp-vault-filter");
        fs::create_dir_all(&claude_proj).unwrap();
        let claude_id = "bbbbbbbb-2222-4333-8444-555555555555";
        fs::write(
            claude_proj.join(format!("{claude_id}.jsonl")),
            format!(
                concat!(
                    "{{\"type\":\"user\",\"sessionId\":\"bbbbbbbb-2222-4333-8444-555555555555\",\"cwd\":{cwd},\"message\":{{\"role\":\"user\",\"content\":\"<system-reminder>StandaloneReminderSecret</system-reminder>\"}}}}\n",
                    "{{\"type\":\"user\",\"sessionId\":\"bbbbbbbb-2222-4333-8444-555555555555\",\"cwd\":{cwd},\"message\":{{\"role\":\"user\",\"content\":\"<system-reminder>MixedReminderSecret</system-reminder>\\n클로드 실제 질문\"}}}}\n"
                ),
                cwd = cwd_json,
            ),
        )
        .unwrap();

        let roots = VaultRoots {
            claude: vec![claude_root],
            agy: vec![agy_root.clone()],
            ..VaultRoots::default()
        };

        // Title uses the real user prompt ("실제 질문"), never [plan review], compaction, or SYSTEM.
        let snap = search_in(
            &roots,
            &SearchQuery {
                query: "실제 질문".into(),
                ..SearchQuery::default()
            },
        );
        assert_eq!(snap.hits.len(), 2);
        let agy_hit = snap
            .hits
            .iter()
            .find(|h| h.agent == VaultAgent::Agy)
            .expect("agy hit");
        assert_eq!(agy_hit.title, "실제 질문");
        assert!(!agy_hit.snippet.contains("ADDITIONAL_METADATA"));
        assert!(!agy_hit.snippet.contains("USER_SETTINGS_CHANGE"));

        let claude_hit = snap
            .hits
            .iter()
            .find(|h| h.agent == VaultAgent::Claude)
            .expect("claude hit");
        assert_eq!(claude_hit.title, "클로드 실제 질문");

        // None of the hidden/injected secrets may be indexed in Vault.
        for leaked in [
            "SystemSecretAlpha",
            "CompactionSecretBeta",
            "MetaSecretGamma",
            "PlanReviewSecretDelta",
            "MetaSecretEpsilon",
            "SettingsSecretZeta",
            "StandaloneReminderSecret",
            "MixedReminderSecret",
        ] {
            let hidden = search_in(
                &roots,
                &SearchQuery {
                    query: leaked.into(),
                    ..SearchQuery::default()
                },
            );
            assert!(hidden.hits.is_empty(), "secret leaked into vault: {leaked}");
        }

        // Live agy title resolution also skips SYSTEM / compaction / [plan review].
        let stored = crate::agent::control::StoredLaunch {
            profile: "agy".into(),
            permission: krill_proto::agent::Permission::Manual,
            session_id: Some(agy_id.into()),
            transcript_path: Some(
                agy_logs
                    .join("transcript.jsonl")
                    .to_string_lossy()
                    .into_owned(),
            ),
            cwd: Vec::new(),
            hibernation_blocked: false,
            account: None,
            bot_instructions: None,
            launched_at: None,
        };
        let (live_title, _) =
            resolve_live_agy_title(krill_proto::SessionId(9099), 0, None, false, Some(&stored));
        assert_eq!(live_title.as_deref(), Some("실제 질문"));

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn normalize_path_strips_windows_verbatim_prefixes_while_preserving_posix_case() {
        assert_eq!(normalize_path(r"\\?\D:\work\App\"), "d:/work/app");
        assert_eq!(
            normalize_path(r"\\?\UNC\server\share\Repo\"),
            "//server/share/repo"
        );
        assert_eq!(normalize_path("/work/App"), "/work/App");
        assert_eq!(normalize_path("/work/app"), "/work/app");
    }
}

#[cfg(test)]
mod sweep_regressions {
    use super::*;

    #[test]
    fn vault_excerpt_caps_long_ascii_and_multibyte_hits_at_max_text() {
        use krill_proto::screen::Msg as _;

        // 4,094-byte ASCII match surrounded by context so leading/trailing '…' would exceed MAX_TEXT.
        let ascii_term = "a".repeat(MAX_TEXT - 2);
        let ascii_text = format!("prefix {ascii_term} suffix");
        let ascii_snippet = extract_snippet(&ascii_text, std::slice::from_ref(&ascii_term));
        assert!(
            ascii_snippet.len() <= MAX_TEXT,
            "ascii snippet {} > {MAX_TEXT}",
            ascii_snippet.len()
        );
        assert!(ascii_snippet.starts_with('…') && ascii_snippet.ends_with('…'));

        // 1,365-char Korean match (4,095 bytes) surrounded by context.
        let kr_term = "가".repeat(1365);
        let kr_text = format!("앞부분 {kr_term} 뒷부분");
        let kr_snippet = extract_snippet(&kr_text, std::slice::from_ref(&kr_term));
        assert!(
            kr_snippet.len() <= MAX_TEXT,
            "korean snippet {} > {MAX_TEXT}",
            kr_snippet.len()
        );
        assert!(kr_snippet.starts_with('…') && kr_snippet.ends_with('…'));

        // Exact MAX_TEXT ASCII match with no surrounding context must not be spuriously truncated.
        let exact = "b".repeat(MAX_TEXT);
        let exact_snippet = extract_snippet(&exact, std::slice::from_ref(&exact));
        assert_eq!(exact_snippet, exact);

        // Wire roundtrip check via Reply::encode/decode.
        for snippet in [ascii_snippet, kr_snippet, exact_snippet] {
            let hit = VaultHit {
                agent: VaultAgent::Claude,
                id: "11111111-2222-4333-8444-555555555555".into(),
                cwd: "/tmp/ws".into(),
                modified: 1,
                title: "title".into(),
                summary: "summary".into(),
                snippet,
                role: "user".into(),
                score: 10,
            };
            let reply = krill_proto::control::Reply::AgentHistory(
                krill_proto::agent_history::Response::Searched(SearchSnapshot {
                    hits: vec![hit],
                    truncated: false,
                    skipped: false,
                }),
            );
            let frame = reply.encode().expect("encode Searched");
            let decoded =
                krill_proto::control::Reply::decode(frame[4], frame.get(5..).expect("ipc body"))
                    .expect("decode Searched must succeed within MAX_TEXT");
            assert_eq!(decoded, reply);
        }
    }

    #[test]
    fn extract_agy_workspace_accepts_windows_drive_and_unc_paths() {
        assert_eq!(
            extract_agy_workspace_from_text(
                "Command Working Directory: C:\\Users\\owen\\repo\nother"
            )
            .as_deref(),
            Some(r"C:\Users\owen\repo")
        );
        assert_eq!(
            extract_agy_workspace_from_text("Command Working Directory: \\\\server\\share\\proj")
                .as_deref(),
            Some(r"\\server\share\proj")
        );
        assert_eq!(
            extract_agy_workspace_from_text("Command Working Directory: relative/dir"),
            None
        );

        let rec_cwd = serde_json::json!({ "cwd": r"D:\work\krill" });
        assert_eq!(
            extract_agy_workspace_from_record(&rec_cwd).as_deref(),
            Some(r"D:\work\krill")
        );

        let rec_tool = serde_json::json!({
            "tool_calls": [
                { "name": "grep", "args": { "SearchDirectory": "C:/Projects/App" } }
            ]
        });
        assert_eq!(
            extract_agy_workspace_from_record(&rec_tool).as_deref(),
            Some("C:/Projects/App")
        );

        let rec_unc = serde_json::json!({
            "tool_calls": [
                { "name": "run", "args": { "Cwd": r"\\fileserver\team\repo" } }
            ]
        });
        assert_eq!(
            extract_agy_workspace_from_record(&rec_unc).as_deref(),
            Some(r"\\fileserver\team\repo")
        );

        let rec_rel = serde_json::json!({
            "cwd": "relative/path",
            "tool_calls": [{ "name": "run", "args": { "DirectoryPath": "src/lib.rs" } }]
        });
        assert_eq!(extract_agy_workspace_from_record(&rec_rel), None);
    }

    #[test]
    fn vault_cache_tracks_per_file_flags_and_skips_budget_capped_partial_reads() {
        let root = std::env::temp_dir().join(format!("krill-dc29-cache-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let ws = root.join("workspace");
        let clean_root = root.join("clean/projects/p");
        let capped_root = root.join("capped/projects/p");
        for d in [&ws, &clean_root, &capped_root] {
            fs::create_dir_all(d).unwrap();
        }
        let cwd_json = serde_json::to_string(&ws.to_string_lossy().into_owned()).unwrap();

        // 1. A clean file parsed after scan-wide truncated/skipped flags were already set must be
        //    cached with its own per-file flags (false, false), never tainted by earlier files.
        let clean_id = "11111111-1111-4111-8111-111111111111";
        let clean_path = clean_root.join(format!("{clean_id}.jsonl"));
        fs::write(
            &clean_path,
            format!(
                "{{\"type\":\"user\",\"sessionId\":\"{clean_id}\",\"cwd\":{cwd_json},\"message\":{{\"role\":\"user\",\"content\":\"CleanUniqueToken29\"}}}}\n"
            ),
        )
        .unwrap();

        let mut tainted_indexer = Indexer {
            docs: BTreeMap::new(),
            nodes: 0,
            bytes: 0,
            start: Instant::now(),
            scan_time: Duration::from_secs(60),
            truncated: true,
            skipped: true,
        };
        tainted_indexer.parse_claude_file(&clean_path);
        let (clean_mtime, clean_size) = file_stamp(&clean_path).unwrap();
        let cached = lookup_cached_doc(&clean_path, clean_mtime, clean_size)
            .expect("clean file should be cached");
        assert!(
            !cached.partial,
            "clean file must not inherit scan truncated"
        );
        assert!(!cached.skipped, "clean file must not inherit scan skipped");

        let clean_snap = search_in_with_budget(
            &VaultRoots {
                claude: vec![root.join("clean")],
                ..VaultRoots::default()
            },
            &SearchQuery {
                query: "CleanUniqueToken29".into(),
                ..SearchQuery::default()
            },
            Duration::from_secs(60),
        );
        assert_eq!(clean_snap.hits.len(), 1);
        assert!(!clean_snap.truncated && !clean_snap.skipped);

        // 2. A file whose read limit was shrunk below FILE_BYTES by remaining global MAX_BYTES
        //    must NOT be cached partially under its full (mtime_ns, size).
        let capped_id = "22222222-2222-4222-8222-222222222222";
        let capped_path = capped_root.join(format!("{capped_id}.jsonl"));
        let mut body = format!(
            "{{\"type\":\"user\",\"sessionId\":\"{capped_id}\",\"cwd\":{cwd_json},\"message\":{{\"role\":\"user\",\"content\":\"HeaderPrompt\"}}}}\n"
        );
        let pad_line = format!(
            "{{\"type\":\"assistant\",\"message\":{{\"role\":\"assistant\",\"content\":\"{}\"}}}}\n",
            "p".repeat(512)
        );
        for _ in 0..24 {
            body.push_str(&pad_line);
        }
        body.push_str(
            "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"MiddleLostWhenCapped29\"}}\n",
        );
        for _ in 0..24 {
            body.push_str(&pad_line);
        }
        fs::write(&capped_path, &body).unwrap();

        let mut tight_indexer = Indexer {
            docs: BTreeMap::new(),
            nodes: 0,
            bytes: MAX_BYTES - 1024,
            start: Instant::now(),
            scan_time: Duration::from_secs(60),
            truncated: false,
            skipped: false,
        };
        tight_indexer.parse_claude_file(&capped_path);
        assert!(tight_indexer.truncated);
        let (capped_mtime, capped_size) = file_stamp(&capped_path).unwrap();
        assert!(
            lookup_cached_doc(&capped_path, capped_mtime, capped_size).is_none(),
            "global-budget-capped partial read must not be cached"
        );

        let full_snap = search_in_with_budget(
            &VaultRoots {
                claude: vec![root.join("capped")],
                ..VaultRoots::default()
            },
            &SearchQuery {
                query: "MiddleLostWhenCapped29".into(),
                ..SearchQuery::default()
            },
            Duration::from_secs(60),
        );
        assert_eq!(full_snap.hits.len(), 1);
        assert!(!full_snap.truncated);

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn opencode_json_vault_blocks_traversal_symlinks_and_oversized_parts() {
        let root = std::env::temp_dir().join(format!("krill-dc28-opencode-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let ws = root.join("workspace");
        let storage = root.join("opencode/storage");
        let sess_dir = storage.join("session/global");
        let msg_dir = storage.join("message/ses_good_28");
        let ok_part_dir = storage.join("part/msg_ok_28");
        // Placed at `opencode/secret` so `storage/message/../../secret` and
        // `storage/part/../../secret` would resolve directly here without path validation.
        let secret_dir = root.join("opencode/secret");
        for d in [&ws, &sess_dir, &msg_dir, &ok_part_dir, &secret_dir] {
            fs::create_dir_all(d).unwrap();
        }
        let cwd_json = serde_json::to_string(&ws.to_string_lossy().into_owned()).unwrap();

        // Secret JSON outside storage/ that traversal or symlinks attempt to read.
        let secret_file = secret_dir.join("leak.json");
        fs::write(
            &secret_file,
            r#"{"role":"user","text":"SECRET_VAULT_LEAK"}"#,
        )
        .unwrap();

        // Traversal session id (`../../secret`) must be rejected before joining message/<id>.
        fs::write(
            sess_dir.join("bad.json"),
            format!(r#"{{"id":"../../secret","directory":{cwd_json},"title":"bad"}}"#),
        )
        .unwrap();

        // Valid session referencing:
        // - a message whose id traverses to `../../secret`
        // - a message whose JSON file exceeds FILE_BYTES (600 KiB)
        // - a valid message with a normal part, an oversized (>FILE_BYTES) part, and a symlink part
        fs::write(
            sess_dir.join("ses_good_28.json"),
            format!(r#"{{"id":"ses_good_28","directory":{cwd_json},"title":"Safe OpenCode"}}"#),
        )
        .unwrap();
        fs::write(
            msg_dir.join("msg_001_trav.json"),
            r#"{"id":"../../secret","role":"user","content":"normal msg text"}"#,
        )
        .unwrap();
        fs::write(
            msg_dir.join("msg_002_huge.json"),
            format!(
                r#"{{"id":"msg_huge","role":"user","content":"HUGE_MSG_TOKEN {}"}}"#,
                "x".repeat(FILE_BYTES + 1024)
            ),
        )
        .unwrap();
        fs::write(
            msg_dir.join("msg_003_ok.json"),
            r#"{"id":"msg_ok_28","role":"assistant"}"#,
        )
        .unwrap();
        fs::write(
            ok_part_dir.join("part_001_ok.json"),
            r#"{"type":"text","text":"SAFE_PART_TOKEN_28"}"#,
        )
        .unwrap();
        fs::write(
            ok_part_dir.join("part_002_huge.json"),
            format!(
                r#"{{"type":"text","text":"HUGE_PART_TOKEN {}"}}"#,
                "y".repeat(FILE_BYTES + 1024)
            ),
        )
        .unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&secret_file, ok_part_dir.join("part_003_link.json")).unwrap();

        let roots = VaultRoots {
            opencode: vec![root.join("opencode")],
            ..VaultRoots::default()
        };

        let safe = search_in(
            &roots,
            &SearchQuery {
                query: "SAFE_PART_TOKEN_28".into(),
                ..SearchQuery::default()
            },
        );
        assert_eq!(safe.hits.len(), 1);
        assert_eq!(safe.hits[0].id, "ses_good_28");
        assert!(safe.truncated, "oversized message/part must set truncated");

        for forbidden in ["SECRET_VAULT_LEAK", "HUGE_MSG_TOKEN", "HUGE_PART_TOKEN"] {
            let leak = search_in(
                &roots,
                &SearchQuery {
                    query: forbidden.into(),
                    ..SearchQuery::default()
                },
            );
            assert!(
                leak.hits.is_empty(),
                "forbidden content indexed in vault: {forbidden}"
            );
        }

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn vault_search_clamps_oversized_role_and_caps_response_under_max_frame() {
        use krill_proto::agent_history::Response;
        use krill_proto::control::Reply;
        use krill_proto::screen::Msg as _;

        let root = std::env::temp_dir().join(format!("r2d14-vault-budget-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let proj = root.join("claude/projects/huge-proj");
        let oc_proj = root.join("opencode/storage/session/proj-role");
        fs::create_dir_all(&proj).unwrap();
        fs::create_dir_all(&oc_proj).unwrap();

        // 1. Oversized multibyte UTF-8 role (> 4096 bytes) must clamp on a valid UTF-8 boundary.
        let huge_role = "역할".repeat(1000); // 6000 bytes
        assert!(huge_role.len() > MAX_TEXT);
        let role_cwd = root.join("huge-role-proj").to_string_lossy().into_owned();
        let role_file = oc_proj.join("ses-huge-role.json");
        fs::write(
            &role_file,
            serde_json::json!({
                "id": "ses-huge-role",
                "directory": role_cwd,
                "messages": [{
                    "id": "msg-huge-role",
                    "role": huge_role,
                    "content": "FIND_R2D14_ROLE_NEEDLE"
                }]
            })
            .to_string(),
        )
        .unwrap();

        let roots = VaultRoots {
            claude: vec![root.join("claude")],
            opencode: vec![root.join("opencode")],
            ..VaultRoots::default()
        };
        let role_snap = search_in(
            &roots,
            &SearchQuery {
                query: "FIND_R2D14_ROLE_NEEDLE".into(),
                ..SearchQuery::default()
            },
        );
        assert_eq!(role_snap.hits.len(), 1);
        assert!(role_snap.hits[0].role.len() <= MAX_TEXT);
        assert!(role_snap.hits[0].role.starts_with("역할"));
        let wire = Reply::AgentHistory(Response::Searched(role_snap))
            .encode()
            .expect("encode clamped role");
        assert!(
            Reply::decode(wire[4], wire.get(5..).unwrap()).is_ok(),
            "client decode must succeed"
        );

        // 2. 100 hits with ~11 KiB each (> 1 MiB) must cap under ipc::MAX_FRAME and set truncated.
        let long_cwd = format!("{}{}", root.join("bulk-").display(), "d".repeat(3800));
        let long_title = "가".repeat(120); // 360 B
        let long_role = "r".repeat(3800);
        let long_text = format!("FIND_R2D14_BULK {}", "한".repeat(400));
        for i in 0..100 {
            let p = oc_proj.join(format!("ses-bulk-{i:03}.json"));
            let body = serde_json::json!({
                "id": format!("ses-bulk-{i:03}-{}", "i".repeat(3000)),
                "directory": long_cwd,
                "title": long_title,
                "messages": [{
                    "id": format!("msg-bulk-{i:03}"),
                    "role": long_role,
                    "content": long_text
                }]
            })
            .to_string();
            fs::write(&p, body).unwrap();
        }
        let bulk_snap = search_in(
            &roots,
            &SearchQuery {
                query: "FIND_R2D14_BULK".into(),
                limit: 100,
                ..SearchQuery::default()
            },
        );
        assert!(!bulk_snap.hits.is_empty());
        assert!(bulk_snap.hits.len() < 100, "byte budget must cap hit count");
        assert!(
            bulk_snap.truncated,
            "capped SearchSnapshot must set truncated=true"
        );
        let bulk_wire = Reply::AgentHistory(Response::Searched(bulk_snap))
            .encode()
            .expect("SearchSnapshot must fit under ipc::MAX_FRAME");
        assert!(bulk_wire.len() < krill_proto::ipc::MAX_FRAME);
        assert!(Reply::decode(bulk_wire[4], bulk_wire.get(5..).unwrap()).is_ok());

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn vault_empty_query_clamps_oversized_id_and_cwd_for_wire_decode() {
        use krill_proto::agent_history::Response;
        use krill_proto::control::Reply;
        use krill_proto::screen::Msg as _;

        let huge_id = format!("세션-{}", "아".repeat(2000)); // > MAX_TEXT (4096)
        let huge_cwd = format!("/경로/{}", "디".repeat(2000)); // > MAX_TEXT (4096)
        assert!(huge_id.len() > MAX_TEXT);
        assert!(huge_cwd.len() > MAX_TEXT);

        let pq = ParsedQuery::parse(&SearchQuery::default());
        let hit = pq
            .evaluate(&VaultDoc {
                agent: VaultAgent::OpenCode,
                id: huge_id,
                cwd: huge_cwd,
                modified: 1,
                title: "Empty browse entry".into(),
                summary: String::new(),
                messages: Vec::new(),
            })
            .expect("empty query must emit VaultHit");
        assert!(hit.id.len() <= MAX_TEXT);
        assert!(hit.id.starts_with("세션-"));
        assert!(hit.cwd.len() <= MAX_TEXT);
        assert!(hit.cwd.starts_with("/경로/"));

        let snap = SearchSnapshot {
            hits: vec![hit],
            truncated: false,
            skipped: false,
        };
        let wire = Reply::AgentHistory(Response::Searched(snap))
            .encode()
            .expect("empty-query SearchSnapshot must encode");
        assert!(
            Reply::decode(wire[4], wire.get(5..).unwrap()).is_ok(),
            "empty-query SearchSnapshot must decode within MAX_TEXT limits"
        );
    }

    #[test]
    fn daemon22_agy_and_opencode_jsonl_ignore_generic_record_id_on_non_header_lines() {
        let root = std::env::temp_dir().join(format!("daemon22-vault-id-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();

        // 1. Agy brain transcript: fallback_id is the conversation UUID; message/tool "id" must not clobber it.
        let agy_root = root.join("agy");
        let agy_conv_id = "conv-agy-real-001";
        let agy_logs = agy_root
            .join("brain")
            .join(agy_conv_id)
            .join(".system_generated/logs");
        fs::create_dir_all(&agy_logs).unwrap();
        let agy_cwd = root.join("ws-agy").to_string_lossy().into_owned();
        let agy_body = format!(
            "{}\n{}\n",
            serde_json::json!({
                "source": "USER_EXPLICIT",
                "type": "USER_INPUT",
                "id": "msg-step-1",
                "cwd": agy_cwd,
                "content": "DAEMON22_AGY_NEEDLE"
            }),
            serde_json::json!({
                "source": "TOOL",
                "type": "TOOL_RESULT",
                "id": "tool-step-2",
                "output": "ok"
            })
        );
        fs::write(agy_logs.join("transcript_full.jsonl"), agy_body).unwrap();

        // 2. OpenCode JSONL: session header sets id; subsequent message "id" must not clobber it.
        let oc_root = root.join("opencode");
        let oc_sessions = oc_root.join("sessions");
        fs::create_dir_all(&oc_sessions).unwrap();
        let oc_cwd = root.join("ws-oc").to_string_lossy().into_owned();
        let oc_body = format!(
            "{}\n{}\n{}\n",
            serde_json::json!({
                "type": "session",
                "id": "ses-oc-header-001",
                "directory": oc_cwd
            }),
            serde_json::json!({
                "id": "msg-oc-001",
                "role": "user",
                "content": "DAEMON22_OC_NEEDLE"
            }),
            serde_json::json!({
                "id": "msg-oc-002",
                "role": "assistant",
                "content": "reply"
            })
        );
        fs::write(oc_sessions.join("raw-file-name.jsonl"), oc_body).unwrap();

        let roots = VaultRoots {
            agy: vec![agy_root],
            opencode: vec![oc_root],
            ..VaultRoots::default()
        };
        let agy_snap = search_in(
            &roots,
            &SearchQuery {
                query: "DAEMON22_AGY_NEEDLE".into(),
                ..SearchQuery::default()
            },
        );
        assert_eq!(agy_snap.hits.len(), 1);
        assert_eq!(agy_snap.hits[0].id, agy_conv_id);

        let oc_snap = search_in(
            &roots,
            &SearchQuery {
                query: "DAEMON22_OC_NEEDLE".into(),
                ..SearchQuery::default()
            },
        );
        assert_eq!(oc_snap.hits.len(), 1);
        assert_eq!(oc_snap.hits[0].id, "ses-oc-header-001");

        fs::remove_dir_all(&root).ok();
    }
}
