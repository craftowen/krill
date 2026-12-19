//! Rotating JSONL audit & diagnostic log for Krill plugins (`<state_dir>/plugins-data/audit.log`).
//!
//! Rotates at 10 MiB to `audit.log.1`. Every state-mutating operation logs an audit entry
//! before applying its side effect.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead as _, BufReader, Write as _};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use krill_proto::os::fs::DirBuilderExt as _;
use krill_proto::plugins::rpc::PluginLogEntry;
use krill_proto::plugins::{plugins_audit_log_path, plugins_data_dir};

const MAX_AUDIT_BYTES: u64 = 10 * 1024 * 1024;
const MAX_DETAIL_CHARS: usize = 512;

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Appends one JSONL audit entry to `<state_dir>/plugins-data/audit.log`.
pub fn append(
    state_dir: &Path,
    plugin_key: &str,
    level: &str,
    event: &str,
    detail: &str,
) -> io::Result<()> {
    let data_dir = plugins_data_dir(state_dir);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&data_dir)?;
    let path = plugins_audit_log_path(state_dir);
    if let Ok(meta) = fs::metadata(&path)
        && meta.len() >= MAX_AUDIT_BYTES
    {
        let rotated = data_dir.join("audit.log.1");
        fs::remove_file(&rotated).ok();
        fs::rename(&path, &rotated).ok();
    }
    let clean_detail: String = detail
        .chars()
        .filter(|c| !c.is_control() || *c == ' ')
        .take(MAX_DETAIL_CHARS)
        .collect();
    let entry = PluginLogEntry {
        timestamp_ms: now_unix_ms(),
        plugin_key: plugin_key.to_owned(),
        level: level.to_owned(),
        event: event.to_owned(),
        detail: clean_detail,
    };
    let mut line =
        serde_json::to_string(&entry).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    line.push('\n');

    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let mut file = opts.open(&path)?;
    file.write_all(line.as_bytes())?;
    Ok(())
}

/// Reads the newest `limit` audit/diagnostic entries, optionally filtered by `plugin_key`.
#[must_use]
pub fn read_tail(state_dir: &Path, plugin_key: Option<&str>, limit: u16) -> Vec<PluginLogEntry> {
    let cap = usize::from(limit.clamp(1, 500));
    let path = plugins_audit_log_path(state_dir);
    let Ok(file) = File::open(&path) else {
        return Vec::new();
    };
    let reader = BufReader::new(file);
    let mut matched: Vec<PluginLogEntry> = Vec::new();
    for line in reader.lines().map_while(Result::ok) {
        let Ok(entry) = serde_json::from_str::<PluginLogEntry>(&line) else {
            continue;
        };
        if let Some(filter) = plugin_key
            && !entry.plugin_key.eq_ignore_ascii_case(filter)
        {
            continue;
        }
        matched.push(entry);
    }
    let skip = matched.len().saturating_sub(cap);
    matched.into_iter().skip(skip).collect()
}
