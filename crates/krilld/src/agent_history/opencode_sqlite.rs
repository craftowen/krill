//! Read-only `OpenCode` SQLite adapter. Schema reference: Orca ai-vault scanner,
//! Copyright (c) 2026 Lovecast Inc., MIT. No provider CLI, migrations or exports run.
use std::collections::{BTreeSet, HashMap};
use std::ffi::OsString;
use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags, limits::Limit};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

const MAX_SESSIONS: usize = 256;
const MAX_MESSAGES: usize = 2048;
const MAX_PARTS: usize = 4096;
const MAX_PREFIX_ROWS: usize = 100_000;
const MAX_BYTES: usize = 8 * 1024 * 1024;
const CURSOR_CACHE_CAP: usize = 32;
const MAX_CHECKPOINTS_PER_ENTRY: usize = 512;
#[cfg(unix)]
const CONN_POOL_CAP: usize = 4;
#[cfg(unix)]
const CONN_IDLE_TTL: Duration = Duration::from_secs(15);
const META_CACHE_CAP: usize = 64;
#[cfg(windows)]
const WIN_SCHEMA_CACHE_CAP: usize = 16;

struct CachedConn {
    #[cfg(unix)]
    path: PathBuf,
    conn: Connection,
    #[cfg(unix)]
    file_id: Option<(u64, u64)>,
    #[cfg(unix)]
    last_used: Instant,
    schema_version: i64,
    columns_cache: HashMap<&'static str, BTreeSet<String>>,
}

#[cfg(unix)]
fn conn_pool() -> &'static Mutex<Vec<CachedConn>> {
    static POOL: OnceLock<Mutex<Vec<CachedConn>>> = OnceLock::new();
    POOL.get_or_init(Mutex::default)
}

#[cfg(windows)]
type WinSchemaCache = HashMap<(PathBuf, i64), HashMap<&'static str, BTreeSet<String>>>;

#[cfg(windows)]
fn win_schema_cache() -> &'static Mutex<WinSchemaCache> {
    static CACHE: OnceLock<Mutex<WinSchemaCache>> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

type SessionMetaCache = HashMap<(PathBuf, String), (DbStamp, Option<SessionMeta>)>;

fn session_meta_cache() -> &'static Mutex<SessionMetaCache> {
    static CACHE: OnceLock<Mutex<SessionMetaCache>> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

#[cfg(unix)]
fn path_file_id(path: &Path) -> Option<(u64, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
}

fn open_readonly_conn(path: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(50))?;
    db.set_limit(Limit::SQLITE_LIMIT_LENGTH, 1024 * 1024)?;
    db.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF; PRAGMA temp_store=MEMORY;")?;
    Ok(db)
}

struct ReadTxGuard {
    entry: Option<CachedConn>,
}

impl ReadTxGuard {
    fn finish(mut self) -> Option<CachedConn> {
        if let Some(mut entry) = self.entry.take() {
            entry.conn.progress_handler(0, None::<fn() -> bool>).ok();
            entry.conn.execute_batch("ROLLBACK;").ok();
            Some(entry)
        } else {
            None
        }
    }
}

impl Drop for ReadTxGuard {
    fn drop(&mut self) {
        if let Some(mut entry) = self.entry.take() {
            entry.conn.progress_handler(0, None::<fn() -> bool>).ok();
            entry.conn.execute_batch("ROLLBACK;").ok();
        }
    }
}

fn with_opencode_db<T>(
    path: &Path,
    deadline: Option<Instant>,
    f: impl FnOnce(&mut CachedConn) -> rusqlite::Result<T>,
) -> rusqlite::Result<T> {
    #[cfg(unix)]
    let file_id = path_file_id(path);
    #[cfg(unix)]
    let entry = {
        let mut pool = crate::session::lock(conn_pool());
        pool.retain(|c| c.last_used.elapsed() < CONN_IDLE_TTL);
        if let Some(pos) = pool
            .iter()
            .position(|c| c.path == path && c.file_id == file_id && file_id.is_some())
        {
            pool.swap_remove(pos)
        } else {
            drop(pool);
            CachedConn {
                path: path.to_path_buf(),
                conn: open_readonly_conn(path)?,
                file_id,
                last_used: Instant::now(),
                schema_version: -1,
                columns_cache: HashMap::new(),
            }
        }
    };
    #[cfg(windows)]
    let entry = CachedConn {
        conn: open_readonly_conn(path)?,
        schema_version: -1,
        columns_cache: HashMap::new(),
    };

    let mut tx_guard = ReadTxGuard { entry: Some(entry) };
    let result = if let Some(entry) = tx_guard.entry.as_mut() {
        if let Some(dl) = deadline {
            entry
                .conn
                .progress_handler(1000, Some(move || scan_now() >= dl))?;
        }
        entry.conn.execute_batch("BEGIN;")?;
        let schema_ver: i64 = entry
            .conn
            .query_row("PRAGMA schema_version", [], |r| r.get(0))
            .unwrap_or(-1);
        if schema_ver != entry.schema_version {
            entry.schema_version = schema_ver;
            entry.columns_cache.clear();
            #[cfg(windows)]
            if let Some(cached) =
                crate::session::lock(win_schema_cache()).get(&(path.to_path_buf(), schema_ver))
            {
                entry.columns_cache.clone_from(cached);
            }
        }
        f(entry)
    } else {
        Err(rusqlite::Error::InvalidQuery)
    };
    #[cfg(unix)]
    let Some(mut entry) = tx_guard.finish() else {
        return result;
    };
    #[cfg(windows)]
    let Some(entry) = tx_guard.finish() else {
        return result;
    };

    #[cfg(windows)]
    if result.is_ok() && !entry.columns_cache.is_empty() {
        let mut cache = crate::session::lock(win_schema_cache());
        let key = (path.to_path_buf(), entry.schema_version);
        if cache.len() >= WIN_SCHEMA_CACHE_CAP && !cache.contains_key(&key) {
            cache.clear();
        }
        cache.insert(key, entry.columns_cache);
    }
    #[cfg(unix)]
    if result.is_ok() && path_file_id(path) == entry.file_id && entry.file_id.is_some() {
        entry.last_used = Instant::now();
        let mut pool = crate::session::lock(conn_pool());
        pool.retain(|c| c.last_used.elapsed() < CONN_IDLE_TTL && c.path != entry.path);
        while pool.len() >= CONN_POOL_CAP {
            if let Some((oldest_idx, _)) = pool.iter().enumerate().min_by_key(|(_, c)| c.last_used)
            {
                pool.swap_remove(oldest_idx);
            } else {
                break;
            }
        }
        pool.push(entry);
    }
    result
}

fn cached_columns(
    entry: &mut CachedConn,
    table: &'static str,
) -> rusqlite::Result<BTreeSet<String>> {
    if let Some(cols) = entry.columns_cache.get(table) {
        return Ok(cols.clone());
    }
    let cols = columns(&entry.conn, table)?;
    entry.columns_cache.insert(table, cols.clone());
    Ok(cols)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp<const N: usize> {
    len: u64,
    modified_ns: Option<u128>,
    header: [u8; N],
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DbStamp {
    db: FileStamp<4>,
    wal: Option<FileStamp<32>>,
    shm: Option<FileStamp<96>>,
}

struct CursorEntry {
    path: PathBuf,
    sid: String,
    stamp: DbStamp,
    cwd: String,
    title: String,
    modified: u64,
    created: u64,
    message_count: u64,
    checkpoints: Vec<(u64, Sha256)>,
}

fn cursor_cache() -> &'static Mutex<Vec<CursorEntry>> {
    static CACHE: OnceLock<Mutex<Vec<CursorEntry>>> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

fn sidecar_path(path: &Path, suffix: &str) -> PathBuf {
    let mut os: OsString = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn file_stamp_from<const N: usize>(mut file: File, header_offset: u64) -> Option<FileStamp<N>> {
    let meta = file.metadata().ok()?;
    let modified_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos());
    let mut header = [0u8; N];
    file.seek(SeekFrom::Start(header_offset)).ok()?;
    let mut read = 0;
    while read < N {
        let Some(buf) = header.get_mut(read..N) else {
            break;
        };
        match file.read(buf) {
            Ok(0) => break,
            Ok(n) => read += n,
            Err(_) => return None,
        }
    }
    Some(FileStamp {
        len: meta.len(),
        modified_ns,
        header,
    })
}

fn file_stamp<const N: usize>(path: &Path, header_offset: u64) -> Option<FileStamp<N>> {
    file_stamp_from(File::open(path).ok()?, header_offset)
}

enum SidecarStamp<const N: usize> {
    Present(FileStamp<N>),
    Missing,
    Unreadable,
}

fn optional_file_stamp<const N: usize>(path: &Path, header_offset: u64) -> SidecarStamp<N> {
    match File::open(path) {
        Ok(file) => file_stamp_from(file, header_offset)
            .map_or(SidecarStamp::Unreadable, SidecarStamp::Present),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => SidecarStamp::Missing,
        Err(_) => SidecarStamp::Unreadable,
    }
}

fn read_db_stamp(path: &Path) -> Option<DbStamp> {
    let db = file_stamp::<4>(path, 24)?;
    let wal = match optional_file_stamp::<32>(&sidecar_path(path, "-wal"), 0) {
        SidecarStamp::Present(stamp) => Some(stamp),
        SidecarStamp::Missing => None,
        SidecarStamp::Unreadable => return None,
    };
    let shm = match optional_file_stamp::<96>(&sidecar_path(path, "-shm"), 0) {
        SidecarStamp::Present(stamp) => Some(stamp),
        SidecarStamp::Missing => None,
        SidecarStamp::Unreadable => return None,
    };
    // Reject a torn WalIndexHdr (bytes 0..48 vs 48..96) captured mid-commit.
    if let Some(shm_stamp) = &shm
        && shm_stamp.len >= 96
        && shm_stamp.header.get(..48) != shm_stamp.header.get(48..96)
    {
        return None;
    }
    Some(DbStamp { db, wal, shm })
}

struct CachedResume {
    fast_idle_batch: Option<Batch>,
    start_offset: u64,
    start_digest: Option<Sha256>,
}

fn lookup_cursor(
    path: &Path,
    sid: &str,
    stamp: &DbStamp,
    offset: u64,
    verify_end: Option<u64>,
) -> Option<CachedResume> {
    let mut cache = cursor_cache().lock().ok()?;
    let idx = cache
        .iter()
        .position(|e| e.path == path && e.sid == sid && &e.stamp == stamp)?;
    let entry = cache.get(idx)?;
    let hasher = entry
        .checkpoints
        .iter()
        .find(|(pos, _)| *pos == offset)
        .map(|(_, h)| h.clone())?;
    let idle_batch = if verify_end.is_none() && offset == entry.message_count {
        let prefix_digest: [u8; 32] = hasher.clone().finalize().into();
        Some(Batch {
            sessions: vec![Session {
                id: sid.to_owned(),
                cwd: entry.cwd.clone(),
                title: entry.title.clone(),
                modified: entry.modified,
                created: entry.created,
                messages: Vec::new(),
                message_count: entry.message_count,
                prefix_digest,
                message_digests: Vec::new(),
                verified_end: None,
            }],
            truncated: false,
            skipped: false,
            bytes: 0,
        })
    } else {
        None
    };
    let moved = cache.remove(idx);
    cache.push(moved);
    Some(CachedResume {
        fast_idle_batch: idle_batch,
        start_offset: offset,
        start_digest: Some(hasher),
    })
}

fn store_cursor(
    path: &Path,
    sid: &str,
    stamp: DbStamp,
    session: &Session,
    new_checkpoints: Vec<(u64, Sha256)>,
) {
    let Ok(mut cache) = cursor_cache().lock() else {
        return;
    };
    if let Some(idx) = cache.iter().position(|e| e.path == path && e.sid == sid) {
        let mut entry = cache.remove(idx);
        if entry.stamp != stamp {
            entry.stamp = stamp;
            entry.checkpoints.clear();
        }
        entry.cwd.clone_from(&session.cwd);
        entry.title.clone_from(&session.title);
        entry.modified = session.modified;
        entry.created = session.created;
        entry.message_count = session.message_count;
        merge_checkpoints(&mut entry.checkpoints, new_checkpoints);
        cache.push(entry);
        return;
    }
    if cache.len() >= CURSOR_CACHE_CAP {
        cache.remove(0);
    }
    let mut checkpoints = Vec::new();
    merge_checkpoints(&mut checkpoints, new_checkpoints);
    cache.push(CursorEntry {
        path: path.to_path_buf(),
        sid: sid.to_owned(),
        stamp,
        cwd: session.cwd.clone(),
        title: session.title.clone(),
        modified: session.modified,
        created: session.created,
        message_count: session.message_count,
        checkpoints,
    });
}

fn merge_checkpoints(dst: &mut Vec<(u64, Sha256)>, added: Vec<(u64, Sha256)>) {
    for (pos, hasher) in added {
        if let Some(slot) = dst.iter_mut().find(|(p, _)| *p == pos) {
            *slot = (pos, hasher);
        } else {
            dst.push((pos, hasher));
        }
    }
    dst.sort_by_key(|(pos, _)| *pos);
    if dst.len() > MAX_CHECKPOINTS_PER_ENTRY {
        let drop_count = dst.len() - MAX_CHECKPOINTS_PER_ENTRY;
        dst.drain(..drop_count);
    }
}

fn scan_now() -> Instant {
    #[cfg(test)]
    if let Some(now) = test_clock::now() {
        return now;
    }
    Instant::now()
}

#[cfg(test)]
pub(in crate::agent_history) mod test_clock {
    use super::*;
    use std::cell::Cell;

    thread_local! {
        static CLOCK: Cell<Option<(Instant, usize)>> = const { Cell::new(None) };
    }

    pub(super) fn now() -> Option<Instant> {
        CLOCK.with(|clock| {
            clock.get().map(|(at, remaining)| {
                clock.set(Some((at, remaining.saturating_sub(1))));
                if remaining == 0 {
                    at + Duration::from_secs(1)
                } else {
                    at
                }
            })
        })
    }

    /// Hold time for data-contract tests, or expire after a deterministic number
    /// of checks. Real SQLite/JSON work and every row/byte/part bound still run.
    pub(in crate::agent_history) fn run<T>(checks: usize, f: impl FnOnce() -> T) -> T {
        struct Restore(Option<(Instant, usize)>);
        impl Drop for Restore {
            fn drop(&mut self) {
                CLOCK.with(|clock| clock.set(self.0));
            }
        }
        let _restore = Restore(CLOCK.with(|clock| clock.replace(Some((Instant::now(), checks)))));
        f()
    }
}

pub(super) struct Session {
    pub id: String,
    pub cwd: String,
    pub title: String,
    pub modified: u64,
    pub created: u64,
    pub messages: Vec<Value>,
    pub message_count: u64,
    pub prefix_digest: [u8; 32],
    pub message_digests: Vec<[u8; 32]>,
    pub verified_end: Option<[u8; 32]>,
}

pub(super) struct Batch {
    pub sessions: Vec<Session>,
    pub truncated: bool,
    pub skipped: bool,
    pub bytes: usize,
}

pub(super) fn candidates(root: &Path) -> Vec<PathBuf> {
    let mut paths = vec![
        root.join("opencode.db"),
        root.join("data/opencode/opencode.db"),
        root.join("data/opencode.db"),
    ];
    if root.extension().is_some_and(|ext| ext == "db") {
        paths.insert(0, root.into());
    }
    if root.ends_with(".config/opencode")
        && let Some(home) = root.parent().and_then(Path::parent)
    {
        paths.push(home.join(".local/share/opencode/opencode.db"));
    }
    paths.into_iter().filter(|p| p.is_file()).collect()
}

fn columns(db: &Connection, table: &str) -> rusqlite::Result<BTreeSet<String>> {
    // Names are internal constants, and views are deliberately not accepted.
    let exists: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
        [table],
        |row| row.get(0),
    )?;
    if !exists {
        return Ok(BTreeSet::new());
    }
    db.prepare(&format!("PRAGMA table_info(\"{table}\")"))?
        .query_map([], |row| row.get(1))?
        .collect()
}

fn needs(columns: &BTreeSet<String>, names: &[&str]) -> rusqlite::Result<()> {
    if names.iter().all(|name| columns.contains(*name)) {
        Ok(())
    } else {
        Err(rusqlite::Error::InvalidQuery)
    }
}

/// The read transaction sees committed WAL content without checkpointing or creating a DB.
/// Busy waits, VM work, cell size, row count and decoded bytes all have explicit bounds.
pub(super) fn read(path: &Path, id: Option<&str>, messages: bool) -> rusqlite::Result<Batch> {
    read_window(path, id, messages, 0, None, None)
}

pub(super) fn read_page(path: &Path, id: &str, offset: u64) -> rusqlite::Result<Batch> {
    read_page_verified(path, id, offset, None)
}

pub(super) fn read_page_verified(
    path: &Path,
    id: &str,
    offset: u64,
    end: Option<u64>,
) -> rusqlite::Result<Batch> {
    read_window(path, Some(id), true, offset, Some(128), end)
}

/// Lightweight message count for a single `OpenCode` session without loading or hashing messages.
pub(super) fn message_count(path: &Path, sid: &str) -> rusqlite::Result<Option<u64>> {
    if sid.is_empty() {
        return Ok(None);
    }
    let deadline = scan_now() + Duration::from_millis(200);
    with_opencode_db(path, Some(deadline), |entry| {
        let v2_schema = cached_columns(entry, "session_v2")?;
        let v1_schema = cached_columns(entry, "session")?;
        let has_v2 = v2_schema.contains("id") && v2_schema.contains("directory");
        let has_v1 = v1_schema.contains("id") && v1_schema.contains("directory");
        if !has_v2 && !has_v1 {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let kind = if has_v2
            && entry.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM session_v2 WHERE id=?1)",
                [sid],
                |row| row.get::<_, bool>(0),
            )? {
            SessionSchema::V2
        } else if has_v1
            && entry.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM session WHERE id=?1)",
                [sid],
                |row| row.get::<_, bool>(0),
            )?
        {
            SessionSchema::V1
        } else {
            return Ok(None);
        };
        let source = prepare_message_source_cached(entry, kind)?;
        let count = u64::try_from(entry.conn.query_row(
            &format!(
                "SELECT count(*) FROM {} WHERE session_id=?1",
                source.msg_table
            ),
            [sid],
            |row| row.get::<_, i64>(0),
        )?)
        .map_err(|_| rusqlite::Error::InvalidQuery)?;
        Ok(Some(count))
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionSchema {
    V1,
    V2,
}

/// Lightweight model/effort/token metadata for an `OpenCode` session, read directly from SQLite.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SessionMeta {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub tokens_used: Option<u64>,
}

fn format_opencode_model(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('{')
        && let Ok(val) = serde_json::from_str::<Value>(trimmed)
    {
        return format_opencode_model_value(&val);
    }
    Some(trimmed.to_owned())
}

fn format_opencode_model_value(val: &Value) -> Option<String> {
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        return (!trimmed.is_empty()).then(|| trimmed.to_owned());
    }
    let id = val
        .get("id")
        .or_else(|| val.get("modelID"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let provider = val
        .get("providerID")
        .or_else(|| val.get("provider"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(provider) = provider
        && !id.starts_with(&format!("{provider}/"))
    {
        Some(format!("{provider}/{id}"))
    } else {
        Some(id.to_owned())
    }
}

/// Read model, variant (effort), and total token usage for `sid` from an `OpenCode` SQLite DB
/// without scanning transcripts as JSONL. Supports both v2 (`session_v2`/`session_message`)
/// and v1 (`session`/`message`) schemas.
pub(crate) fn read_session_meta(path: &Path, sid: &str) -> Option<SessionMeta> {
    if sid.is_empty() || !path.is_file() {
        return None;
    }
    let stamp = read_db_stamp(path);
    let cache_key = (path.to_path_buf(), sid.to_owned());
    if let Some(ref st) = stamp {
        let guard = crate::session::lock(session_meta_cache());
        if let Some((cached_stamp, cached_meta)) = guard.get(&cache_key)
            && cached_stamp == st
        {
            return cached_meta.clone();
        }
    }
    let outcome = with_opencode_db(path, None, |entry| {
        let mut meta = SessionMeta::default();
        let v2_cols = cached_columns(entry, "session_v2").unwrap_or_default();
        if v2_cols.contains("id") {
            let model_col = if v2_cols.contains("model") {
                "model"
            } else {
                "NULL"
            };
            let tok_in = if v2_cols.contains("tokens_input") {
                "tokens_input"
            } else {
                "0"
            };
            let tok_out = if v2_cols.contains("tokens_output") {
                "tokens_output"
            } else {
                "0"
            };
            let tok_reason = if v2_cols.contains("tokens_reasoning") {
                "tokens_reasoning"
            } else {
                "0"
            };
            if let Ok((model_raw, tin, tout, treas)) = entry.conn.query_row(
                &format!(
                    "SELECT {model_col},{tok_in},{tok_out},{tok_reason} FROM session_v2 WHERE id=?1 LIMIT 1"
                ),
                [sid],
                |row| {
                    Ok((
                        row.get::<_, Option<String>>(0)?,
                        row.get::<_, Option<i64>>(1)?,
                        row.get::<_, Option<i64>>(2)?,
                        row.get::<_, Option<i64>>(3)?,
                    ))
                },
            ) {
                if let Some(raw) = model_raw.as_deref() {
                    meta.model = format_opencode_model(raw);
                }
                let sum = u64::try_from(tin.unwrap_or(0))
                    .unwrap_or(0)
                    .saturating_add(u64::try_from(tout.unwrap_or(0)).unwrap_or(0))
                    .saturating_add(u64::try_from(treas.unwrap_or(0)).unwrap_or(0));
                if sum > 0 {
                    meta.tokens_used = Some(sum);
                }
                let msg_cols = cached_columns(entry, "session_message").unwrap_or_default();
                if msg_cols.contains("session_id") && msg_cols.contains("data") {
                    let order = if msg_cols.contains("seq") {
                        "seq DESC, id DESC"
                    } else if msg_cols.contains("time_created") {
                        "time_created DESC, id DESC"
                    } else {
                        "id DESC"
                    };
                    let type_filter = if msg_cols.contains("type") {
                        "AND type='assistant'"
                    } else {
                        ""
                    };
                    if let Ok(data) = entry.conn.query_row(
                        &format!(
                            "SELECT data FROM session_message WHERE session_id=?1 {type_filter} ORDER BY {order} LIMIT 1"
                        ),
                        [sid],
                        |row| row.get::<_, String>(0),
                    ) && let Ok(val) = serde_json::from_str::<Value>(&data)
                        && let Some(model_val) = val.get("model")
                    {
                        if let Some(m) = format_opencode_model_value(model_val) {
                            meta.model = Some(m);
                        }
                        if let Some(variant) = model_val
                            .get("variant")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|v| !v.is_empty() && !v.eq_ignore_ascii_case("default"))
                        {
                            meta.effort = Some(variant.to_owned());
                        }
                    }
                }
                return Ok(Some(meta));
            }
        }

        let v1_msg_cols = cached_columns(entry, "message").unwrap_or_default();
        if v1_msg_cols.contains("session_id") && v1_msg_cols.contains("data") {
            let order = if v1_msg_cols.contains("time_created") {
                "time_created DESC, id DESC"
            } else {
                "id DESC"
            };
            if let Ok(mut stmt) = entry.conn.prepare(&format!(
                "SELECT data FROM message WHERE session_id=?1 ORDER BY {order} LIMIT 16"
            )) && let Ok(mut rows) = stmt.query([sid])
            {
                while let Ok(Some(row)) = rows.next() {
                    if let Ok(data) = row.get::<_, String>(0)
                        && let Ok(val) = serde_json::from_str::<Value>(&data)
                    {
                        if let Some(m) = val
                            .get("model")
                            .and_then(format_opencode_model_value)
                            .or_else(|| format_opencode_model_value(&val))
                        {
                            meta.model = Some(m);
                        }
                        if let Some(variant) = val
                            .get("variant")
                            .or_else(|| val.pointer("/model/variant"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|v| !v.is_empty() && !v.eq_ignore_ascii_case("default"))
                        {
                            meta.effort = Some(variant.to_owned());
                        }
                        if meta.model.is_some() {
                            break;
                        }
                    }
                }
            }
        }
        Ok((meta.model.is_some() || meta.effort.is_some() || meta.tokens_used.is_some())
            .then_some(meta))
    })
    .ok()
    .flatten();

    if let Some(st) = stamp
        && read_db_stamp(path).as_ref() == Some(&st)
    {
        let mut guard = crate::session::lock(session_meta_cache());
        if guard.len() >= META_CACHE_CAP && !guard.contains_key(&cache_key) {
            guard.clear();
        }
        guard.insert(cache_key, (st, outcome.clone()));
    }
    outcome
}

struct SessionQuery<'a> {
    table: &'static str,
    schema: &'a BTreeSet<String>,
    kind: SessionSchema,
    id: Option<&'a str>,
    verify_end: Option<u64>,
    deadline: Instant,
}

fn query_sessions_from_table(
    db: &Connection,
    query: &SessionQuery<'_>,
    batch: &mut Batch,
) -> rusqlite::Result<Vec<(Session, SessionSchema)>> {
    let schema = query.schema;
    let table = query.table;
    let id = query.id;
    let title = if schema.contains("title") {
        "title"
    } else {
        "''"
    };
    let modified = if schema.contains("time_updated") {
        "time_updated"
    } else {
        "0"
    };
    let created = if schema.contains("time_created") {
        "time_created"
    } else {
        "0"
    };
    let mut filters = vec!["(?1 IS NULL OR id=?1)"];
    if id.is_none() {
        if schema.contains("parent_id") {
            filters.push("parent_id IS NULL");
        }
        if schema.contains("time_archived") {
            filters.push("time_archived IS NULL");
        }
    }
    let where_clause = filters.join(" AND ");
    let mut stmt = db.prepare(&format!(
        "SELECT id,directory,{title},{modified},{created} FROM {table} WHERE {where_clause} ORDER BY 4 DESC,id LIMIT ?2"
    ))?;
    let limit = i64::try_from(MAX_SESSIONS.saturating_add(1)).unwrap_or(257);
    let mut rows = stmt.query(rusqlite::params![id, limit])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        if out.len() >= MAX_SESSIONS || batch.bytes >= MAX_BYTES || scan_now() >= query.deadline {
            batch.truncated = true;
            break;
        }
        let sid: String = row.get(0)?;
        let cwd: String = row.get(1)?;
        let title: Option<String> = row.get(2)?;
        let millis: Option<i64> = row.get(3)?;
        let created_ms: Option<i64> = row.get(4)?;
        let title = title.unwrap_or_default();
        batch.bytes = batch
            .bytes
            .saturating_add(sid.len())
            .saturating_add(cwd.len())
            .saturating_add(title.len());
        out.push((
            Session {
                id: sid,
                cwd,
                title,
                modified: u64::try_from(millis.unwrap_or(0)).unwrap_or(0) / 1000,
                created: u64::try_from(created_ms.unwrap_or(0)).unwrap_or(0) / 1000,
                messages: Vec::new(),
                message_count: 0,
                prefix_digest: Sha256::digest([]).into(),
                message_digests: Vec::new(),
                verified_end: query
                    .verify_end
                    .filter(|n| *n == 0)
                    .map(|_| Sha256::digest([]).into()),
            },
            query.kind,
        ));
    }
    Ok(out)
}

struct MessageSource {
    msg_table: &'static str,
    has_type: bool,
    has_time_created: bool,
    msg_order: &'static str,
    part_sql: Option<String>,
}

fn prepare_message_source_cached(
    entry: &mut CachedConn,
    kind: SessionSchema,
) -> rusqlite::Result<MessageSource> {
    match kind {
        SessionSchema::V2 => {
            let schema = cached_columns(entry, "session_message")?;
            needs(&schema, &["id", "session_id", "data"])?;
            let has_type = schema.contains("type");
            let has_time_created = schema.contains("time_created");
            let msg_order = if schema.contains("seq") {
                "seq,id"
            } else if has_time_created {
                "time_created,id"
            } else {
                "id"
            };
            let parts = cached_columns(entry, "session_part")?;
            let part_sql = if parts.is_empty() {
                None
            } else {
                needs(&parts, &["message_id", "data"])?;
                let part_order = if parts.contains("ordinal") {
                    "ordinal,rowid"
                } else if parts.contains("time_created") {
                    "time_created,rowid"
                } else {
                    "rowid"
                };
                Some(format!(
                    "SELECT data FROM session_part WHERE message_id=?1 ORDER BY {part_order} LIMIT ?2"
                ))
            };
            Ok(MessageSource {
                msg_table: "session_message",
                has_type,
                has_time_created,
                msg_order,
                part_sql,
            })
        }
        SessionSchema::V1 => {
            let mut schema = cached_columns(entry, "message")?;
            let msg_table = if schema.is_empty() {
                schema = cached_columns(entry, "session_message")?;
                "session_message"
            } else {
                "message"
            };
            needs(&schema, &["id", "session_id", "data"])?;
            let has_type = msg_table == "session_message" && schema.contains("type");
            let has_time_created = schema.contains("time_created");
            let msg_order = if has_time_created {
                "time_created,id"
            } else {
                "id"
            };
            let parts = cached_columns(entry, "part")?;
            let part_sql = if parts.is_empty() {
                None
            } else {
                needs(&parts, &["message_id", "data"])?;
                let part_order = if parts.contains("time_created") {
                    "time_created,rowid"
                } else {
                    "rowid"
                };
                Some(format!(
                    "SELECT data FROM part WHERE message_id=?1 ORDER BY {part_order} LIMIT ?2"
                ))
            };
            Ok(MessageSource {
                msg_table,
                has_type,
                has_time_created,
                msg_order,
                part_sql,
            })
        }
    }
}

fn read_window(
    path: &Path,
    id: Option<&str>,
    messages: bool,
    offset: u64,
    page_size: Option<usize>,
    verify_end: Option<u64>,
) -> rusqlite::Result<Batch> {
    let stamp = if messages && page_size.is_some() && id.is_some() {
        read_db_stamp(path)
    } else {
        None
    };
    let resumed = if let (Some(sid), Some(stamp)) = (id, stamp.as_ref())
        && messages
        && page_size.is_some()
        && verify_end.is_none_or(|end| end >= offset)
    {
        lookup_cursor(path, sid, stamp, offset, verify_end)
    } else {
        None
    };
    if let Some(CachedResume {
        fast_idle_batch: Some(batch),
        ..
    }) = &resumed
    {
        return Ok(Batch {
            sessions: batch
                .sessions
                .iter()
                .map(|s| Session {
                    id: s.id.clone(),
                    cwd: s.cwd.clone(),
                    title: s.title.clone(),
                    modified: s.modified,
                    created: s.created,
                    messages: Vec::new(),
                    message_count: s.message_count,
                    prefix_digest: s.prefix_digest,
                    message_digests: Vec::new(),
                    verified_end: s.verified_end,
                })
                .collect(),
            truncated: batch.truncated,
            skipped: batch.skipped,
            bytes: batch.bytes,
        });
    }
    let (sql_offset, resume_hasher) = match resumed {
        Some(CachedResume {
            start_offset,
            start_digest: Some(hasher),
            ..
        }) => (start_offset, Some(hasher)),
        _ => (0, None),
    };

    let deadline = scan_now() + Duration::from_millis(200);
    with_opencode_db(path, Some(deadline), |entry| {
        let v2_schema = cached_columns(entry, "session_v2")?;
        let v1_schema = cached_columns(entry, "session")?;
        let has_v2 = v2_schema.contains("id") && v2_schema.contains("directory");
        let has_v1 = v1_schema.contains("id") && v1_schema.contains("directory");
        if !has_v2 && !has_v1 {
            return Err(rusqlite::Error::InvalidQuery);
        }
        // Re-read the stamp once the first SELECT inside BEGIN; has pinned the SQLite read snapshot.
        // Reuse cached checkpoints and update the cursor cache only when before == after.
        let stamp_after = if stamp.is_some() {
            read_db_stamp(path)
        } else {
            None
        };
        let stamp_stable = stamp.is_some() && stamp == stamp_after;
        let (sql_offset, resume_hasher) = if stamp_stable {
            (sql_offset, resume_hasher)
        } else {
            (0, None)
        };
        let mut batch = Batch {
            sessions: Vec::new(),
            truncated: false,
            skipped: false,
            bytes: 0,
        };
        let mut loaded: Vec<(Session, SessionSchema)> = Vec::new();
        if has_v2 {
            loaded.extend(query_sessions_from_table(
                &entry.conn,
                &SessionQuery {
                    table: "session_v2",
                    schema: &v2_schema,
                    kind: SessionSchema::V2,
                    id,
                    verify_end,
                    deadline,
                },
                &mut batch,
            )?);
        }
        if has_v1 && (id.is_none() || loaded.is_empty()) {
            let mut seen: BTreeSet<String> = loaded.iter().map(|(s, _)| s.id.clone()).collect();
            let v1_rows = query_sessions_from_table(
                &entry.conn,
                &SessionQuery {
                    table: "session",
                    schema: &v1_schema,
                    kind: SessionSchema::V1,
                    id,
                    verify_end,
                    deadline,
                },
                &mut batch,
            )?;
            for (sess, kind) in v1_rows {
                if seen.insert(sess.id.clone()) {
                    loaded.push((sess, kind));
                }
            }
        }
        if has_v2 && has_v1 && id.is_none() {
            loaded.sort_by(|(a, _), (b, _)| {
                b.modified.cmp(&a.modified).then_with(|| a.id.cmp(&b.id))
            });
            if loaded.len() > MAX_SESSIONS {
                batch.truncated = true;
                loaded.truncate(MAX_SESSIONS);
            }
        }
        let mut session_kinds: Vec<SessionSchema> = Vec::with_capacity(loaded.len());
        for (sess, kind) in loaded {
            batch.sessions.push(sess);
            session_kinds.push(kind);
        }
        if messages && !batch.sessions.is_empty() {
            let v1_source = session_kinds
                .contains(&SessionSchema::V1)
                .then(|| prepare_message_source_cached(entry, SessionSchema::V1))
                .transpose()?;
            let v2_source = session_kinds
                .contains(&SessionSchema::V2)
                .then(|| prepare_message_source_cached(entry, SessionSchema::V2))
                .transpose()?;
            let db = &entry.conn;
            let mut v1_part_stmt = v1_source
                .as_ref()
                .and_then(|src| src.part_sql.as_deref())
                .map(|sql| db.prepare(sql))
                .transpose()?;
            let mut v2_part_stmt = v2_source
                .as_ref()
                .and_then(|src| src.part_sql.as_deref())
                .map(|sql| db.prepare(sql))
                .transpose()?;
            let mut message_count = 0usize;
            let mut part_count = 0usize;
            let mut page_part_count = 0usize;
            for (session, kind) in batch.sessions.iter_mut().zip(session_kinds) {
                let (source, part_stmt) = match kind {
                    SessionSchema::V2 => (
                        v2_source.as_ref().ok_or(rusqlite::Error::InvalidQuery)?,
                        &mut v2_part_stmt,
                    ),
                    SessionSchema::V1 => (
                        v1_source.as_ref().ok_or(rusqlite::Error::InvalidQuery)?,
                        &mut v1_part_stmt,
                    ),
                };
                let table = source.msg_table;
                let order = source.msg_order;
                if id.is_some() {
                    session.message_count = u64::try_from(db.query_row(
                        &format!("SELECT count(*) FROM {table} WHERE session_id=?1"),
                        [&session.id],
                        |row| row.get::<_, i64>(0),
                    )?)
                    .map_err(|_| rusqlite::Error::InvalidQuery)?;
                }
                let type_col = if source.has_type { "type" } else { "''" };
                let time_col = if source.has_time_created {
                    "time_created"
                } else {
                    "NULL"
                };
                let mut stmt = db.prepare(&format!(
                    "SELECT id,data,{type_col},{time_col} FROM {table} WHERE session_id=?1 ORDER BY {order} LIMIT ?2 OFFSET ?3"
                ))?;
                let total_rows = page_size.map_or(MAX_MESSAGES.saturating_add(1), |size| {
                    usize::try_from(
                        offset
                            .saturating_add(u64::try_from(size).unwrap_or(128))
                            .max(verify_end.unwrap_or(0)),
                    )
                    .unwrap_or(usize::MAX)
                });
                let remaining_rows =
                    total_rows.saturating_sub(usize::try_from(sql_offset).unwrap_or(0));
                let mut rows = stmt.query(rusqlite::params![
                    session.id,
                    i64::try_from(remaining_rows).map_err(|_| rusqlite::Error::InvalidQuery)?,
                    i64::try_from(sql_offset).map_err(|_| rusqlite::Error::InvalidQuery)?
                ])?;
                let mut digest = resume_hasher.clone().unwrap_or_default();
                let initial_proof: [u8; 32] = digest.clone().finalize().into();
                if sql_offset > 0 {
                    session.prefix_digest = initial_proof;
                    if verify_end == Some(sql_offset) {
                        session.verified_end = Some(initial_proof);
                    }
                }
                let mut position = sql_offset;
                let mut recorded_checkpoints = Vec::new();
                if id.is_some() {
                    recorded_checkpoints.push((position, digest.clone()));
                }
                while let Some(row) = rows.next()? {
                    if message_count
                        >= if page_size.is_some() {
                            MAX_PREFIX_ROWS
                        } else {
                            MAX_MESSAGES
                        }
                        || batch.bytes >= MAX_BYTES
                        || scan_now() >= deadline
                    {
                        batch.truncated = true;
                        break;
                    }
                    message_count = message_count.saturating_add(1);
                    let message_id: String = row.get(0)?;
                    let data: String = row.get(1)?;
                    let msg_type: String = row.get::<_, Option<String>>(2)?.unwrap_or_default();
                    let time_created: Option<i64> = row.get(3)?;
                    batch.bytes = batch
                        .bytes
                        .saturating_add(data.len())
                        .saturating_add(message_id.len());
                    digest.update(b"message");
                    hash_field(&mut digest, message_id.as_bytes());
                    if source.has_type {
                        hash_field(&mut digest, msg_type.as_bytes());
                    }
                    if source.has_time_created {
                        hash_field(&mut digest, &time_created.unwrap_or(0).to_le_bytes());
                    }
                    hash_field(&mut digest, data.as_bytes());
                    let Ok(mut value) = serde_json::from_str::<Value>(&data) else {
                        batch.skipped = true;
                        continue;
                    };
                    let Some(object) = value.as_object_mut() else {
                        batch.skipped = true;
                        continue;
                    };
                    object.insert("id".into(), Value::String(message_id.clone()));
                    if source.has_type && !msg_type.is_empty() && !object.contains_key("role") {
                        object.insert("role".into(), Value::String(msg_type));
                    }
                    if let Some(ts) = time_created.filter(|&n| n > 0)
                        && !object.contains_key("time")
                    {
                        let mut time_obj = serde_json::Map::new();
                        time_obj.insert("created".into(), Value::from(ts));
                        object.insert("time".into(), Value::Object(time_obj));
                    }
                    if let Some(stmt) = part_stmt {
                        let mut rows = stmt.query(rusqlite::params![
                            message_id,
                            i64::try_from(MAX_PARTS.saturating_add(1)).unwrap_or(4097)
                        ])?;
                        let mut parts = Vec::new();
                        while let Some(row) = rows.next()? {
                            let visible = position >= offset
                                && page_size.is_none_or(|size| {
                                    position
                                        < offset.saturating_add(u64::try_from(size).unwrap_or(128))
                                });
                            if parts.len() >= MAX_PARTS
                                || part_count
                                    >= if page_size.is_some() {
                                        MAX_PREFIX_ROWS
                                    } else {
                                        MAX_PARTS
                                    }
                                || (visible && page_part_count >= MAX_PARTS)
                                || batch.bytes >= MAX_BYTES
                                || scan_now() >= deadline
                            {
                                batch.truncated = true;
                                break;
                            }
                            part_count = part_count.saturating_add(1);
                            if visible {
                                page_part_count = page_part_count.saturating_add(1);
                            }
                            let data: String = row.get(0)?;
                            batch.bytes = batch.bytes.saturating_add(data.len());
                            digest.update(b"part");
                            hash_field(&mut digest, data.as_bytes());
                            match serde_json::from_str::<Value>(&data) {
                                Ok(part) => parts.push(part),
                                Err(_) => batch.skipped = true,
                            }
                        }
                        if kind == SessionSchema::V1 || !parts.is_empty() {
                            object.insert("parts".into(), Value::Array(parts));
                        }
                    }
                    position = position.saturating_add(1);
                    let proof: [u8; 32] = digest.clone().finalize().into();
                    if id.is_some() {
                        recorded_checkpoints.push((position, digest.clone()));
                    }
                    if position <= offset {
                        session.prefix_digest = proof;
                    } else if page_size.is_none_or(|size| {
                        position <= offset.saturating_add(u64::try_from(size).unwrap_or(128))
                    }) {
                        session.messages.push(value);
                        session.message_digests.push(proof);
                    }
                    if verify_end == Some(position) {
                        session.verified_end = Some(proof);
                    }
                }
                batch.truncated |= batch.bytes > MAX_BYTES || scan_now() >= deadline;
                if let (Some(sid), Some(stamp)) = (id, stamp.as_ref())
                    && stamp_stable
                    && !batch.truncated
                    && !batch.skipped
                    && page_size.is_some()
                    && session.id == sid
                {
                    store_cursor(path, sid, stamp.clone(), session, recorded_checkpoints);
                }
            }
        }
        batch.truncated |= batch.bytes > MAX_BYTES || scan_now() >= deadline;
        Ok(batch)
    })
}

fn hash_field(digest: &mut Sha256, bytes: &[u8]) {
    digest.update(u64::try_from(bytes.len()).unwrap_or(u64::MAX).to_le_bytes());
    digest.update(bytes);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_history::{chat, vault};
    use krill_proto::agent_history::{SearchQuery, VaultAgent};

    mod prefix_budget;

    fn fixture(name: &str) -> (PathBuf, PathBuf, Connection) {
        let root = std::env::temp_dir().join(format!(
            "krill-opencode-sqlite-{name}-{}",
            std::process::id()
        ));
        std::fs::remove_dir_all(&root).ok();
        std::fs::create_dir_all(root.join("data/opencode")).unwrap();
        let path = root.join("data/opencode/opencode.db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
            CREATE TABLE session(id TEXT PRIMARY KEY,directory TEXT,title TEXT,time_created INTEGER,time_updated INTEGER);
            CREATE TABLE message(id TEXT PRIMARY KEY,session_id TEXT,data TEXT,time_created INTEGER);
            CREATE TABLE part(id TEXT PRIMARY KEY,message_id TEXT,data TEXT,time_created INTEGER);
            INSERT INTO session VALUES('ses_sqlite_001','/workspace/sqlite','SQLite fixture',1000,2000);
            INSERT INTO message VALUES('msg1','ses_sqlite_001','{\"role\":\"user\"}',1000);
            INSERT INTO message VALUES('msg2','ses_sqlite_001','{\"role\":\"assistant\"}',2000);
            INSERT INTO part VALUES('p1','msg1','{\"type\":\"text\",\"text\":\"alpha in first turn\"}',1000);
            INSERT INTO part VALUES('p2','msg2','{\"type\":\"text\",\"text\":\"beta in second turn\"}',2000);").unwrap();
        (root, path, db)
    }

    #[cfg(unix)]
    #[test]
    fn wal_only_transcript_search_and_chat_binding_are_readonly_and_incremental() {
        test_clock::run(usize::MAX, || {
            let (root, path, writer) = fixture("wal");
            let before_db = std::fs::read(&path).unwrap();
            let wal = path.with_extension("db-wal");
            let before_wal = std::fs::read(&wal).unwrap();
            let roots = vault::VaultRoots {
                opencode: vec![root.clone()],
                ..Default::default()
            };
            let result = vault::search_in(
                &roots,
                &SearchQuery {
                    query: "alpha beta".into(),
                    ..Default::default()
                },
            );
            assert_eq!(result.hits.len(), 1);
            assert_eq!(result.hits.first().unwrap().agent, VaultAgent::OpenCode);
            assert!(!result.skipped && !result.truncated);
            let mut accounts = crate::usage::accounts::AccountsFile::default();
            accounts
                .accounts
                .push(crate::usage::accounts::StoredAccount {
                    id: "opencode-isolated".into(),
                    provider: "opencode".into(),
                    label: "SQLite fixture".into(),
                    email: None,
                    profile_dir: root.display().to_string(),
                });
            let mut target = result.hits.first().unwrap().target();
            assert_eq!(
                vault::profile_dir_for_vault_target_in(&accounts, &target, None, None),
                Some(root.clone())
            );
            target.cwd.clear();
            assert_eq!(
                vault::profile_dir_for_vault_target_in(&accounts, &target, None, None),
                Some(root.clone())
            );
            let stored = crate::agent::control::StoredLaunch {
                profile: "opencode".into(),
                permission: krill_proto::agent::Permission::Manual,
                session_id: Some("ses_sqlite_001".into()),
                transcript_path: None,
                cwd: b"/workspace/sqlite".to_vec(),
                hibernation_blocked: false,
                account: None,
                bot_instructions: None,
                launched_at: None,
            };
            let page = chat::poll_session_in(&roots, Some(&stored), b"", 0);
            assert!(page.bound);
            assert_eq!(page.items.len(), 2);
            assert_eq!(page.items.first().unwrap().text, "alpha in first turn");
            assert_eq!(page.items.get(1).unwrap().text, "beta in second turn");
            let idle = chat::poll_transcript_file(
                VaultAgent::OpenCode,
                "ses_sqlite_001",
                &path,
                page.next_offset,
            );
            assert!(idle.bound && !idle.reset && idle.items.is_empty());
            let (latest, start) = chat::latest_page(page.clone(), None).unwrap();
            assert_eq!(start, 0);
            assert_eq!(latest.items, page.items);
            assert_eq!(
                chat::replay_page(page.clone(), 0, page.next_offset)
                    .unwrap()
                    .items,
                page.items
            );
            assert_eq!(std::fs::read(&path).unwrap(), before_db);
            assert_eq!(std::fs::read(&wal).unwrap(), before_wal);
            writer
                .execute(
                    "UPDATE part SET data=?1 WHERE id='p2'",
                    [r#"{"type":"text","text":"gamma changed"}"#],
                )
                .unwrap();
            let changed = chat::poll_transcript_file(
                VaultAgent::OpenCode,
                "ses_sqlite_001",
                &path,
                page.next_offset,
            );
            assert!(changed.bound && changed.reset);
            assert_eq!(changed.items.get(1).unwrap().text, "gamma changed");
            drop(writer);
            std::fs::remove_dir_all(root).unwrap();
        });
    }

    #[test]
    fn absent_or_unsupported_database_is_not_created_or_migrated() {
        let (root, path, db) = fixture("schema");
        let missing = root.join("missing.db");
        assert!(read(&missing, None, true).is_err());
        assert!(!missing.exists());
        db.execute_batch("DROP TABLE message; CREATE TABLE message(unrecognized TEXT);")
            .unwrap();
        let before = std::fs::read(path.with_extension("db-wal")).unwrap();
        assert!(read(&path, None, true).is_err());
        assert_eq!(
            std::fs::read(path.with_extension("db-wal")).unwrap(),
            before
        );
        let result = vault::search_in(
            &vault::VaultRoots {
                opencode: vec![root.clone()],
                ..Default::default()
            },
            &SearchQuery::default(),
        );
        assert!(result.skipped);
        drop(db);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn minimal_schema_has_no_optional_columns_and_session_ids_are_bound_parameters() {
        let (root, path, db) = fixture("minimal");
        db.execute_batch("DROP TABLE session; CREATE TABLE session(id TEXT PRIMARY KEY,directory TEXT); INSERT INTO session VALUES('ses_sqlite_001','/workspace/sqlite');").unwrap();
        let batch = read(&path, Some("ses_sqlite_001"), true).unwrap();
        assert_eq!(batch.sessions.len(), 1);
        assert!(batch.sessions.first().unwrap().title.is_empty());
        assert!(
            read(&path, Some("' OR 1=1 --"), false)
                .unwrap()
                .sessions
                .is_empty()
        );
        drop(db);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn large_transcript_pages_reach_end_and_then_show_new_appends() {
        // The time budget has its own tests in prefix_budget. Here it would only measure machine load.
        test_clock::run(usize::MAX, large_transcript_pages_contract);
    }

    fn large_transcript_pages_contract() {
        let (root, path, mut db) = fixture("bounds");
        let tx = db.transaction().unwrap();
        for index in 0..MAX_MESSAGES {
            tx.execute(
                "INSERT INTO message VALUES(?1,'ses_sqlite_001',?2,3000)",
                rusqlite::params![
                    format!("extra{index:05}"),
                    r#"{"role":"user","content":"bounded"}"#
                ],
            )
            .unwrap();
        }
        tx.commit().unwrap();
        let batch = read(&path, Some("ses_sqlite_001"), true).unwrap();
        assert!(batch.truncated);
        let mut page = chat::poll_transcript_file(VaultAgent::OpenCode, "ses_sqlite_001", &path, 0);
        let mut seen = page.items.len();
        while page.next_offset < (1 << 52) {
            let offset = page.next_offset;
            page =
                chat::poll_transcript_file(VaultAgent::OpenCode, "ses_sqlite_001", &path, offset);
            assert!(page.bound && !page.reset && page.next_offset > offset);
            seen += page.items.len();
        }
        assert_eq!(seen, MAX_MESSAGES + 2);
        db.execute(
            "INSERT INTO message VALUES('last','ses_sqlite_001',?1,4000)",
            [r#"{"role":"user","content":"after-boundary"}"#],
        )
        .unwrap();
        let appended = chat::poll_transcript_file(
            VaultAgent::OpenCode,
            "ses_sqlite_001",
            &path,
            page.next_offset,
        );
        assert!(appended.bound && !appended.reset);
        assert_eq!(appended.items.len(), 1);
        assert_eq!(appended.items.first().unwrap().text, "after-boundary");
        let (latest, start) = chat::latest_page(appended.clone(), None).unwrap();
        assert!(start > 0);
        assert_eq!(latest.items.last().unwrap().text, "after-boundary");
        assert_eq!(
            chat::replay_page(appended.clone(), start, appended.next_offset)
                .unwrap()
                .items,
            latest.items
        );
        db.execute("UPDATE message SET data='invalid JSON' WHERE id='msg1'", [])
            .unwrap();
        let failed = chat::poll_transcript_file(
            VaultAgent::OpenCode,
            "ses_sqlite_001",
            &path,
            appended.next_offset,
        );
        assert!(!failed.bound && failed.reset && failed.next_offset == 0);
        drop(db);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn independent_2307_rows_order_history_reset_wal_rollback_and_rebind() {
        // The time budget has its own tests in prefix_budget. Here it would only measure machine load.
        test_clock::run(usize::MAX, independent_2307_rows_contract);
    }

    fn independent_2307_rows_contract() {
        let (root, path, mut db) = fixture("independent-large");
        let tx = db.transaction().unwrap();
        tx.execute_batch("DELETE FROM part; DELETE FROM message;")
            .unwrap();
        for n in 0..2307 {
            tx.execute(
                "INSERT INTO message VALUES(?1,'ses_sqlite_001',?2,?3)",
                rusqlite::params![
                    format!("m{n:06}"),
                    format!(r#"{{"role":"user","content":"row-{n}"}}"#),
                    n
                ],
            )
            .unwrap();
        }
        tx.commit().unwrap();
        let mut cursor = 0;
        let mut texts = Vec::new();
        let mut last;
        loop {
            last =
                chat::poll_transcript_file(VaultAgent::OpenCode, "ses_sqlite_001", &path, cursor);
            assert!(last.bound && !last.reset);
            texts.extend(last.items.iter().map(|i| i.text.clone()));
            assert!(last.next_offset > cursor);
            cursor = last.next_offset;
            if cursor >= (1 << 52) {
                break;
            }
        }
        assert_eq!(
            texts,
            (0..2307).map(|n| format!("row-{n}")).collect::<Vec<_>>()
        );
        let (latest, start) = chat::latest_page(last.clone(), None).unwrap();
        assert_eq!(start, 2179);
        assert_eq!(
            latest
                .items
                .iter()
                .map(|i| i.text.clone())
                .collect::<Vec<_>>(),
            texts[2179..]
        );
        let (older, older_start) = chat::latest_page(last.clone(), Some(start)).unwrap();
        assert_eq!(older_start, 2051);
        assert_eq!(
            older
                .items
                .iter()
                .map(|i| i.text.clone())
                .collect::<Vec<_>>(),
            texts[2051..2179]
        );
        assert_eq!(
            chat::replay_page(last, older_start, start).unwrap().items,
            older.items
        );
        let before_db = std::fs::read(&path).unwrap();
        let before_wal = std::fs::read(path.with_extension("db-wal")).unwrap();
        db.execute_batch("BEGIN IMMEDIATE; UPDATE message SET data='invalid' WHERE id='m000000';")
            .unwrap();
        let idle =
            chat::poll_transcript_file(VaultAgent::OpenCode, "ses_sqlite_001", &path, cursor);
        assert!(idle.bound && idle.items.is_empty());
        db.execute_batch("ROLLBACK;").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), before_db);
        assert_eq!(
            std::fs::read(path.with_extension("db-wal")).unwrap(),
            before_wal
        );
        db.execute("DELETE FROM message WHERE time_created>130", [])
            .unwrap();
        let reset =
            chat::poll_transcript_file(VaultAgent::OpenCode, "ses_sqlite_001", &path, cursor);
        assert!(reset.bound && reset.reset && reset.items.len() == 128);
        assert_eq!(reset.items.first().unwrap().text, "row-0");
        let resumed = chat::poll_transcript_file(
            VaultAgent::OpenCode,
            "ses_sqlite_001",
            &path,
            reset.next_offset,
        );
        assert!(resumed.bound && !resumed.reset && resumed.items.len() == 3);
        assert_eq!(resumed.items.last().unwrap().text, "row-130");
        db.execute("DELETE FROM session", []).unwrap();
        let missing =
            chat::poll_transcript_file(VaultAgent::OpenCode, "ses_sqlite_001", &path, cursor);
        assert!(!missing.bound && missing.reset);
        db.execute(
            "INSERT INTO session VALUES('ses_sqlite_001','/workspace/sqlite','rebound',1,1)",
            [],
        )
        .unwrap();
        let rebound = chat::poll_transcript_file(VaultAgent::OpenCode, "ses_sqlite_001", &path, 0);
        assert!(rebound.bound && !rebound.items.is_empty());
        drop(db);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn independent_append_with_equal_timestamp_lower_id_must_not_lose_new_turn() {
        test_clock::run(usize::MAX, || {
            let (root, path, db) = fixture("independent-tied-append");
            let initial =
                chat::poll_transcript_file(VaultAgent::OpenCode, "ses_sqlite_001", &path, 0);
            db.execute(
                "INSERT INTO message VALUES('msg0','ses_sqlite_001',?1,2000)",
                [r#"{"role":"user","content":"new tied turn"}"#],
            )
            .unwrap();
            let next = chat::poll_transcript_file(
                VaultAgent::OpenCode,
                "ses_sqlite_001",
                &path,
                initial.next_offset,
            );
            let observed = next
                .items
                .iter()
                .map(|i| i.text.clone())
                .collect::<Vec<_>>();
            drop(db);
            std::fs::remove_dir_all(root).unwrap();
            assert!(next.bound && next.reset);
            assert!(observed.contains(&"new tied turn".to_owned()));
            assert!(
                next.reset || observed.contains(&"new tied turn".to_owned()),
                "new row lost without reset: {observed:?}"
            );
        });
    }

    #[test]
    fn independent_edit_and_append_must_refresh_previously_emitted_turn() {
        test_clock::run(usize::MAX, || {
            let (root, path, db) = fixture("independent-edit-append");
            let initial =
                chat::poll_transcript_file(VaultAgent::OpenCode, "ses_sqlite_001", &path, 0);
            db.execute_batch(r#"BEGIN; UPDATE part SET data='{"type":"text","text":"updated streaming response"}' WHERE id='p2'; INSERT INTO message VALUES('msg3','ses_sqlite_001','{"role":"user","content":"next turn"}',3000); COMMIT;"#).unwrap();
            let next = chat::poll_transcript_file(
                VaultAgent::OpenCode,
                "ses_sqlite_001",
                &path,
                initial.next_offset,
            );
            let observed = next
                .items
                .iter()
                .map(|i| i.text.clone())
                .collect::<Vec<_>>();
            drop(db);
            std::fs::remove_dir_all(root).unwrap();
            assert!(next.bound && next.reset);
            assert!(observed.contains(&"updated streaming response".to_owned()));
            assert!(observed.contains(&"next turn".to_owned()));
            assert!(
                next.reset || observed.contains(&"updated streaming response".to_owned()),
                "edit lost without reset: {observed:?}"
            );
        });
    }
    #[test]
    fn partial_live_cursor_verifies_old_content_and_order_before_continuing() {
        test_clock::run(usize::MAX, || {
            let (root, path, mut db) = fixture("partial-prefix");
            let tx = db.transaction().unwrap();
            for n in 0..300 {
                tx.execute(
                    "INSERT INTO message VALUES(?1,'ses_sqlite_001',?2,3000)",
                    rusqlite::params![format!("m{n:06}"), r#"{"role":"user","content":"tail"}"#],
                )
                .unwrap();
            }
            tx.commit().unwrap();
            let first =
                chat::poll_transcript_file(VaultAgent::OpenCode, "ses_sqlite_001", &path, 0);
            assert!(first.bound && !first.reset && first.next_offset < (1 << 52));
            assert_eq!(first.items.len(), 128);
            let partial_replay = chat::replay_page(first.clone(), 100, first.next_offset).unwrap();
            assert!(partial_replay.bound && !partial_replay.reset);
            assert_eq!(partial_replay.items, first.items[100..]);
            assert_eq!(partial_replay.next_offset, first.next_offset);
            db.execute_batch(r#"BEGIN; UPDATE part SET data='{"type":"text","text":"changed prefix"}' WHERE id='p1';
            INSERT INTO message VALUES('new-last','ses_sqlite_001','{"role":"user","content":"append"}',4000); COMMIT;"#).unwrap();
            let refreshed = chat::poll_transcript_file(
                VaultAgent::OpenCode,
                "ses_sqlite_001",
                &path,
                first.next_offset,
            );
            assert!(refreshed.bound && refreshed.reset);
            assert_eq!(refreshed.items.first().unwrap().text, "changed prefix");
            let continuation = chat::poll_transcript_file(
                VaultAgent::OpenCode,
                "ses_sqlite_001",
                &path,
                refreshed.next_offset,
            );
            assert!(continuation.bound && !continuation.reset && continuation.items.len() == 128);
            let stale_replay = chat::replay_page(first.clone(), 0, first.next_offset).unwrap();
            assert!(!stale_replay.bound && stale_replay.reset);
            let unknown = chat::poll_transcript_file(
                VaultAgent::OpenCode,
                "ses_sqlite_001",
                &path,
                (1 << 52) | 0x7b,
            );
            assert!(unknown.bound && unknown.reset && unknown.items.len() == 128);
            drop(db);
            std::fs::remove_dir_all(root).unwrap();
        });
    }

    #[test]
    fn oversized_page_and_cell_refuse_successful_binding() {
        test_clock::run(usize::MAX, || {
            let (root, path, mut db) = fixture("explicit-budget");
            let tx = db.transaction().unwrap();
            for n in 0..10 {
                let content = format!(r#"{{"role":"user","content":"{}"}}"#, "x".repeat(900_000));
                tx.execute(
                    "INSERT INTO message VALUES(?1,'ses_sqlite_001',?2,3000)",
                    rusqlite::params![format!("large{n}"), content],
                )
                .unwrap();
            }
            tx.commit().unwrap();
            let too_big =
                chat::poll_transcript_file(VaultAgent::OpenCode, "ses_sqlite_001", &path, 0);
            assert!(!too_big.bound && too_big.next_offset == 0);
            db.execute(
                "UPDATE message SET data=?1 WHERE id='msg1'",
                ["x".repeat(1024 * 1024 + 1)],
            )
            .unwrap();
            let cell = chat::poll_transcript_file(VaultAgent::OpenCode, "ses_sqlite_001", &path, 0);
            assert!(!cell.bound && cell.next_offset == 0);
            drop(db);
            std::fs::remove_dir_all(root).unwrap();
        });
    }

    #[test]
    fn cursor_cache_handles_idle_hit_sequential_continuation_and_wal_invalidation() {
        test_clock::run(usize::MAX, || {
            let (root, path, mut db) = fixture("cursor-cache");
            let tx = db.transaction().unwrap();
            tx.execute_batch("DELETE FROM part; DELETE FROM message;")
                .unwrap();
            for n in 0..300 {
                tx.execute(
                    "INSERT INTO message VALUES(?1,'ses_sqlite_001',?2,?3)",
                    rusqlite::params![
                        format!("m{n:06}"),
                        format!(r#"{{"role":"user","content":"msg-{n}"}}"#),
                        n
                    ],
                )
                .unwrap();
            }
            tx.commit().unwrap();

            let p1 = chat::poll_transcript_file(VaultAgent::OpenCode, "ses_sqlite_001", &path, 0);
            assert!(p1.bound && !p1.reset && p1.items.len() == 128);
            let p2 = chat::poll_transcript_file(
                VaultAgent::OpenCode,
                "ses_sqlite_001",
                &path,
                p1.next_offset,
            );
            assert!(p2.bound && !p2.reset && p2.items.len() == 128);
            assert_eq!(p2.items[0].text, "msg-128");
            let p3 = chat::poll_transcript_file(
                VaultAgent::OpenCode,
                "ses_sqlite_001",
                &path,
                p2.next_offset,
            );
            assert!(p3.bound && !p3.reset && p3.items.len() == 44);
            assert_eq!(p3.items.last().unwrap().text, "msg-299");

            // Idle poll hits O(1) cache cleanly.
            let idle = chat::poll_transcript_file(
                VaultAgent::OpenCode,
                "ses_sqlite_001",
                &path,
                p3.next_offset,
            );
            assert!(idle.bound && !idle.reset && idle.items.is_empty());
            assert_eq!(idle.next_offset, p3.next_offset);

            // Appending invalidates stamp and returns only the new item.
            db.execute(
            "INSERT INTO message VALUES('m000300','ses_sqlite_001','{\"role\":\"user\",\"content\":\"msg-300\"}',300)",
            [],
        )
        .unwrap();
            let appended = chat::poll_transcript_file(
                VaultAgent::OpenCode,
                "ses_sqlite_001",
                &path,
                p3.next_offset,
            );
            assert!(appended.bound && !appended.reset);
            assert_eq!(appended.items.len(), 1);
            assert_eq!(appended.items[0].text, "msg-300");

            // Prefix UPDATE invalidates cache and resets.
            db.execute(
            "UPDATE message SET data='{\"role\":\"user\",\"content\":\"edited-0\"}' WHERE id='m000000'",
            [],
        )
        .unwrap();
            let edited = chat::poll_transcript_file(
                VaultAgent::OpenCode,
                "ses_sqlite_001",
                &path,
                appended.next_offset,
            );
            assert!(edited.bound && edited.reset);
            assert_eq!(edited.items[0].text, "edited-0");

            drop(db);
            std::fs::remove_dir_all(root).unwrap();
        });
    }

    #[test]
    fn db_stamp_tracks_shm_header_rejects_torn_header_and_revalidates_wal_reuse() {
        test_clock::run(usize::MAX, || {
            let (root, path, db) = fixture("dc30-shm");

            // 1. Standalone sidecar stamp test: changing -shm WalIndexHdr (bytes 0..96) must change
            //    DbStamp even when .db and -wal are untouched, and torn headers (0..48 != 48..96)
            //    must return None so callers fail closed to SQLite.
            let synth_dir = root.join("synthetic");
            std::fs::create_dir_all(&synth_dir).unwrap();
            let synth_db = synth_dir.join("test.db");
            let synth_wal = sidecar_path(&synth_db, "-wal");
            let synth_shm = sidecar_path(&synth_db, "-shm");
            std::fs::write(&synth_db, vec![0u8; 100]).unwrap();
            std::fs::write(&synth_wal, vec![0u8; 64]).unwrap();
            let mut shm_bytes = vec![0u8; 128];
            shm_bytes[8] = 1;
            shm_bytes[56] = 1;
            std::fs::write(&synth_shm, &shm_bytes).unwrap();

            let stamp1 = read_db_stamp(&synth_db).expect("consistent shm stamp");
            assert!(stamp1.shm.is_some());

            // Bump iChange in both header copies without touching .db or -wal.
            shm_bytes[8] = 2;
            shm_bytes[56] = 2;
            std::fs::write(&synth_shm, &shm_bytes).unwrap();
            let stamp2 = read_db_stamp(&synth_db).expect("updated consistent shm stamp");
            assert_ne!(
                stamp1, stamp2,
                "-shm WalIndexHdr update must change DbStamp"
            );

            // Simulate a mid-commit torn WalIndexHdr (copy 1 != copy 2).
            shm_bytes[8] = 3;
            std::fs::write(&synth_shm, &shm_bytes).unwrap();
            assert!(
                read_db_stamp(&synth_db).is_none(),
                "torn -shm WalIndexHdr must disable cursor caching"
            );

            // 2. Real SQLite WAL checkpoint + WAL frame reuse must invalidate the cursor cache
            //    and surface the newly committed message on the very next poll.
            let initial =
                chat::poll_transcript_file(VaultAgent::OpenCode, "ses_sqlite_001", &path, 0);
            assert!(initial.bound && initial.items.len() == 2);
            let idle = chat::poll_transcript_file(
                VaultAgent::OpenCode,
                "ses_sqlite_001",
                &path,
                initial.next_offset,
            );
            assert!(idle.bound && !idle.reset && idle.items.is_empty());

            db.execute_batch("PRAGMA wal_checkpoint(PASSIVE);").unwrap();
            db.execute(
                "INSERT INTO message VALUES('msg3','ses_sqlite_001',?1,3000)",
                [r#"{"role":"user","content":"reused wal frame"}"#],
            )
            .unwrap();
            let next = chat::poll_transcript_file(
                VaultAgent::OpenCode,
                "ses_sqlite_001",
                &path,
                initial.next_offset,
            );
            assert!(next.bound && !next.reset);
            assert_eq!(next.items.len(), 1);
            assert_eq!(next.items[0].text, "reused wal frame");

            drop(db);
            std::fs::remove_dir_all(root).unwrap();
        });
    }

    #[test]
    fn mixed_v1_and_v2_sqlite_reads_session_v2_messages_parts_inline_content_and_meta() {
        test_clock::run(usize::MAX, || {
            let (root, path, db) = fixture("v2-mixed");
            let ws_v1 = root.join("ws-v1").to_string_lossy().into_owned();
            let ws_v2 = root.join("ws-v2").to_string_lossy().into_owned();
            db.execute(
                "UPDATE session SET directory=?1 WHERE id='ses_sqlite_001'",
                [&ws_v1],
            )
            .unwrap();
            db.execute_batch(
                "CREATE TABLE session_v2(
                id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL,
                parent_id TEXT,
                directory TEXT NOT NULL,
                title TEXT,
                model TEXT,
                tokens_input INTEGER DEFAULT 0,
                tokens_output INTEGER DEFAULT 0,
                tokens_reasoning INTEGER DEFAULT 0,
                time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL,
                time_archived INTEGER
            );
            CREATE TABLE session_message(
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                type TEXT NOT NULL,
                seq INTEGER NOT NULL,
                time_created INTEGER NOT NULL,
                data TEXT NOT NULL
            );
            CREATE TABLE session_part(
                message_id TEXT NOT NULL,
                session_id TEXT NOT NULL,
                ordinal INTEGER NOT NULL,
                type TEXT NOT NULL,
                call_id TEXT,
                time_created INTEGER NOT NULL,
                data TEXT NOT NULL
            );",
            )
            .unwrap();
            db.execute(
                "INSERT INTO session_v2 VALUES(
                'ses_v2_root', 'proj1', NULL, ?1, 'OpenCode v2 session',
                '{\"id\":\"deepseek-v4.1\",\"providerID\":\"opencode-go\"}',
                1200, 300, 100, 5000, 9000, NULL
            )",
                [&ws_v2],
            )
            .unwrap();
            db.execute(
                "INSERT INTO session_v2 VALUES(
                'ses_v2_child', 'proj1', 'ses_v2_root', ?1, 'Child subagent',
                NULL, 0, 0, 0, 6000, 8000, NULL
            )",
                [&ws_v2],
            )
            .unwrap();
            db.execute_batch(
            "INSERT INTO session_message VALUES(
                'm1', 'ses_v2_root', 'user', 1, 5000,
                '{\"text\":\"check v2 sqlite\",\"files\":[],\"agents\":[]}'
            );
            INSERT INTO session_message VALUES(
                'm2', 'ses_v2_root', 'assistant', 2, 6000,
                '{\"agent\":\"build\",\"model\":{\"id\":\"muse-spark-1.3\",\"providerID\":\"opencode-go\",\"variant\":\"high\"},\"content\":[]}'
            );
            INSERT INTO session_part VALUES(
                'm2', 'ses_v2_root', 0, 'reasoning', NULL, 6001,
                '{\"type\":\"reasoning\",\"text\":\"thinking step\"}'
            );
            INSERT INTO session_part VALUES(
                'm2', 'ses_v2_root', 1, 'tool', 'call_1', 6002,
                '{\"type\":\"tool\",\"name\":\"read\",\"callID\":\"call_1\",\"state\":{\"status\":\"completed\",\"input\":{\"file_path\":\"a.rs\"},\"content\":\"fn main() {}\"}}'
            );
            INSERT INTO session_part VALUES(
                'm2', 'ses_v2_root', 2, 'text', NULL, 6003,
                '{\"type\":\"text\",\"text\":\"all good in v2\"}'
            );
            INSERT INTO session_message VALUES(
                'm3', 'ses_v2_root', 'agent-switched', 3, 7000,
                '{\"from\":\"build\",\"to\":\"plan\"}'
            );
            INSERT INTO session_message VALUES(
                'm4', 'ses_v2_root', 'idle', 4, 8000,
                '{\"outcome\":\"failed\",\"error\":{\"message\":\"quota exceeded\"}}'
            );",
        )
        .unwrap();

            // Vault scan returns both v2 root session and legacy v1 session, excluding child subagent.
            let roots = vault::VaultRoots {
                opencode: vec![root.clone()],
                ..Default::default()
            };
            let all = vault::search_in(&roots, &SearchQuery::default());
            let ids: Vec<&str> = all.hits.iter().map(|h| h.id.as_str()).collect();
            assert!(ids.contains(&"ses_v2_root"), "got {ids:?}");
            assert!(ids.contains(&"ses_sqlite_001"), "got {ids:?}");
            assert!(
                !ids.contains(&"ses_v2_child"),
                "child subagent must be excluded"
            );

            // Chat transcript poll decodes user, reasoning, tool call+result, assistant text, and idle error.
            let page = chat::poll_transcript_file(VaultAgent::OpenCode, "ses_v2_root", &path, 0);
            assert!(page.bound);
            let texts: Vec<&str> = page.items.iter().map(|i| i.text.as_str()).collect();
            assert!(
                texts.contains(&"check v2 sqlite"),
                "items: {:?}",
                page.items
            );
            assert!(texts.contains(&"thinking step"), "items: {:?}", page.items);
            assert!(texts.contains(&"fn main() {}"), "items: {:?}", page.items);
            assert!(texts.contains(&"all good in v2"), "items: {:?}", page.items);
            assert!(
                page.items
                    .iter()
                    .any(|i| i.is_error && i.text == "quota exceeded"),
                "idle failed error must be surfaced: {:?}",
                page.items
            );

            // Session metadata lookup extracts latest assistant providerID/id, variant, and tokens.
            let meta = read_session_meta(&path, "ses_v2_root").unwrap();
            assert_eq!(meta.model.as_deref(), Some("opencode-go/muse-spark-1.3"));
            assert_eq!(meta.effort.as_deref(), Some("high"));
            assert_eq!(meta.tokens_used, Some(1600));

            // Updating a session_part invalidates digest & triggers refresh.
            db.execute(
                "UPDATE session_part SET data=?1 WHERE message_id='m2' AND ordinal=2",
                [r#"{"type":"text","text":"updated v2 text"}"#],
            )
            .unwrap();
            let next = chat::poll_transcript_file(
                VaultAgent::OpenCode,
                "ses_v2_root",
                &path,
                page.next_offset,
            );
            assert!(next.bound && next.reset);
            assert!(next.items.iter().any(|i| i.text == "updated v2 text"));

            drop(db);
            std::fs::remove_dir_all(root).unwrap();
        });
    }

    #[test]
    fn daemon18_and_daemon23_time_created_attachment_and_lightweight_message_count() {
        test_clock::run(usize::MAX, || {
            let (root, path, db) = fixture("daemon18-23");
            // 1. Existing message rows without JSON "time" get time.created from SQLite column.
            let batch = read(&path, Some("ses_sqlite_001"), true).unwrap();
            let msgs = &batch.sessions[0].messages;
            assert_eq!(msgs.len(), 2);
            assert_eq!(
                msgs[0].pointer("/time/created").and_then(Value::as_i64),
                Some(1000)
            );
            assert_eq!(
                msgs[1].pointer("/time/created").and_then(Value::as_i64),
                Some(2000)
            );

            // Explicit JSON "time" inside data must NOT be overwritten by SQLite column.
            db.execute(
            "INSERT INTO message VALUES('msg3','ses_sqlite_001','{\"role\":\"user\",\"content\":\"explicit time\",\"time\":{\"created\":9999}}',3000)",
            [],
        )
        .unwrap();
            let batch2 = read(&path, Some("ses_sqlite_001"), true).unwrap();
            assert_eq!(
                batch2.sessions[0].messages[2]
                    .pointer("/time/created")
                    .and_then(Value::as_i64),
                Some(9999)
            );

            // 2. Lightweight message_count matches actual count without altering DB/WAL.
            let before_db = std::fs::read(&path).unwrap();
            let before_wal = std::fs::read(path.with_extension("db-wal")).unwrap();
            assert_eq!(message_count(&path, "ses_sqlite_001").unwrap(), Some(3));
            assert_eq!(message_count(&path, "nonexistent").unwrap(), None);
            assert_eq!(message_count(&path, "").unwrap(), None);
            assert_eq!(std::fs::read(&path).unwrap(), before_db);
            assert_eq!(
                std::fs::read(path.with_extension("db-wal")).unwrap(),
                before_wal
            );

            // 3. Chat poll & latest_page propagate item.at and strip leading image paths on User items.
            db.execute(
            "INSERT INTO message VALUES('msg4','ses_sqlite_001','{\"role\":\"user\",\"content\":\"@\\\"/tmp/My Shot.png\\\" check this\"}',4500)",
            [],
        )
        .unwrap();
            let polled =
                chat::poll_transcript_file(VaultAgent::OpenCode, "ses_sqlite_001", &path, 0);
            assert!(polled.bound);
            assert_eq!(polled.items[0].at, "1000");
            assert_eq!(polled.items[1].at, "2000");
            assert_eq!(polled.items[2].at, "9999");
            assert_eq!(polled.items[3].at, "4500");
            assert_eq!(polled.items[3].text, "check this");
            assert_eq!(polled.items[3].file_path, "/tmp/My Shot.png");

            let (latest, start) = chat::latest_page(polled.clone(), None).unwrap();
            assert_eq!(start, 0);
            assert_eq!(latest.items, polled.items);

            // 4. Schema without time_created column works without error.
            db.execute_batch(
            "DROP TABLE message;
             CREATE TABLE message(id TEXT PRIMARY KEY,session_id TEXT,data TEXT);
             INSERT INTO message VALUES('m_no_ts','ses_sqlite_001','{\"role\":\"user\",\"content\":\"no ts\"}');",
        )
        .unwrap();
            assert_eq!(message_count(&path, "ses_sqlite_001").unwrap(), Some(1));
            let no_ts = read(&path, Some("ses_sqlite_001"), true).unwrap();
            assert!(no_ts.sessions[0].messages[0].get("time").is_none());

            drop(db);
            std::fs::remove_dir_all(root).unwrap();
        });
    }

    #[test]
    fn busy_session_polls_over_512_do_not_evict_idle_session_live_proof() {
        // The time budget has its own tests in prefix_budget. Here 560 sequential SQLite polls
        // would only measure host scheduling / CI CPU contention.
        test_clock::run(usize::MAX, || {
            let (root, path, db) = fixture("per-session-proof-lru");
            db.execute(
                "INSERT INTO session VALUES('ses_sqlite_002','/tmp/opencode-two','Idle session',1000,1000)",
                [],
            )
            .unwrap();
            db.execute(
                "INSERT INTO message VALUES('b_msg1','ses_sqlite_002','{\"role\":\"user\",\"content\":\"idle hello\"}',1000)",
                [],
            )
            .unwrap();

            let idle_initial =
                chat::poll_transcript_file(VaultAgent::OpenCode, "ses_sqlite_002", &path, 0);
            assert!(idle_initial.bound && !idle_initial.reset);
            assert_eq!(idle_initial.items.len(), 1);
            let idle_cursor = idle_initial.next_offset;

            // Drive >512 distinct proof allocations on busy session A (`ses_sqlite_001`).
            let mut busy_cursor =
                chat::poll_transcript_file(VaultAgent::OpenCode, "ses_sqlite_001", &path, 0)
                    .next_offset;
            for step in 0..560_u64 {
                let msg_id = format!("busy_{step:04}");
                let body = format!(r#"{{"role":"assistant","content":"chunk {step}"}}"#);
                db.execute(
                    "INSERT INTO message VALUES(?1,'ses_sqlite_001',?2,?3)",
                    rusqlite::params![msg_id, body, i64::try_from(3000 + step).unwrap()],
                )
                .unwrap();
                let snap = chat::poll_transcript_file(
                    VaultAgent::OpenCode,
                    "ses_sqlite_001",
                    &path,
                    busy_cursor,
                );
                assert!(snap.bound && !snap.reset);
                busy_cursor = snap.next_offset;
            }

            // Session B's idle cursor MUST remain intact (no spurious reset from session A's churn).
            let idle_recheck = chat::poll_transcript_file(
                VaultAgent::OpenCode,
                "ses_sqlite_002",
                &path,
                idle_cursor,
            );
            assert!(
                idle_recheck.bound && !idle_recheck.reset,
                "busy session A must not evict idle session B's proof cursor: {idle_recheck:?}"
            );
            assert!(idle_recheck.items.is_empty());
            assert_eq!(idle_recheck.next_offset, idle_cursor);

            // Appending a new turn on session B resumes incrementally from `idle_cursor`.
            db.execute(
                "INSERT INTO message VALUES('b_msg2','ses_sqlite_002','{\"role\":\"assistant\",\"content\":\"idle reply\"}',5000)",
                [],
            )
            .unwrap();
            let idle_append = chat::poll_transcript_file(
                VaultAgent::OpenCode,
                "ses_sqlite_002",
                &path,
                idle_cursor,
            );
            assert!(idle_append.bound && !idle_append.reset);
            assert_eq!(idle_append.items.len(), 1);
            assert_eq!(idle_append.items[0].text, "idle reply");

            drop(db);
            std::fs::remove_dir_all(root).unwrap();
        });
    }
}
