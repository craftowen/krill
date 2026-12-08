//! 프로바이더 다계정 레지스트리(`accounts.toml`)·계정별 5h/7d 사용량 측정·원클릭 수동 전환(MK-107·MK-108).

pub(crate) mod agy_native;
pub(crate) mod codex_home;
mod identity;
pub(super) use identity::from_credentials as identity_from_credentials;
mod login;
pub(crate) mod orca_vault;
mod policy;
mod profile_name;
pub(crate) mod switch_work;
pub use profile_name::{Keychain, Vault, adopt_email_dirs};

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use krill_proto::usage::{
    AccountInfo, AccountPolicyState, AccountStatus, AccountStatusInfo, AccountsSnapshot,
    AutoSwitchPolicy, OrphanProfile, ProviderKind, ResetConsumeOutcome, Snapshot,
    Window as ProtoWindow,
};
use serde::{Deserialize, Serialize};

use super::{
    AccountUsage, CLAUDE_CACHE, ORCA_CACHE, ProfileUsage, Usage, Window, mtime_secs, own_rollout,
    parse_claude, parse_orca, read_codex,
};
use crate::session::lock;

const ACCOUNTS_FILE: &str = "accounts.toml";
const ACTIVE_ENV_FILE: &str = "active-accounts.env";
/// 실행 중인 Orca가 갱신하는 캐시 행의 이메일을 현재 로그인으로 믿는 최대 나이(초).
const ORCA_EMAIL_MAX_AGE: u64 = 3600;
/// 상태 꼬리 재료: (Orca `error` 원문, `detail` 원문, 갱신 시각 epoch 초).
type StatusMeta = (Option<String>, Option<String>, Option<u64>);
/// `StopFailure` `rate_limit` 감지 계정 기록(OWE-703 2단계 지시·OWE-710).
/// (프로바이더 키, 계정 id) → 감지 시각(epoch 초). 메모리 전용이라 데몬 재기동이면
/// 사라진다. 소진 창 리셋 또는 리셋 미상의 15분 뒤 해제한다.
/// `SAVE_LOCK`과 중첩하지 않게 `refresh_*`는 시작 때 통째로 복사해 쓴다.
static RATE_LIMITED: Mutex<BTreeMap<(String, String), u64>> = Mutex::new(BTreeMap::new());

/// 한도 도달을 기록한다. UI 한도 배지·만료 시각·채팅 한도 배너에 반영되며,
/// 수동 전환(`switch_account`)이나 리셋 크레딧 소진 시 지워진다.
pub fn record_rate_limited(provider: ProviderKind, account_id: &str) {
    let now = now_epoch();
    let now = u64::try_from(now).unwrap_or(u64::MAX);
    lock(&RATE_LIMITED).insert((provider.as_str().to_owned(), account_id.to_owned()), now);
}

/// 한도 기록을 지운다(복구·테스트 정리용). 있었으면 참이다.
pub fn clear_rate_limited(provider: ProviderKind, account_id: &str) -> bool {
    lock(&RATE_LIMITED)
        .remove(&(provider.as_str().to_owned(), account_id.to_owned()))
        .is_some()
}

pub(super) fn evict_login_profile(provider: ProviderKind, dir: &Path) {
    login::evict_profile(provider, dir);
}

fn rate_limited_at(
    limited: &BTreeMap<(String, String), u64>,
    provider: ProviderKind,
    account_id: &str,
) -> Option<u64> {
    limited
        .get(&(provider.as_str().to_owned(), account_id.to_owned()))
        .copied()
}

/// `accounts.toml` 읽기-수정-쓰기 전체를 직렬화하는 프로세스 전역 잠금(K-09).
static SAVE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StoredAccount {
    pub id: String,
    pub provider: String,
    pub label: String,
    #[serde(default)]
    pub email: Option<String>,
    pub profile_dir: String,
}

impl StoredAccount {
    pub fn config_dir(&self) -> &Path {
        Path::new(&self.profile_dir)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountsFile {
    /// provider (`"claude"`, `"codex"` 등) → 활성 account `id`.
    #[serde(default)]
    pub active: BTreeMap<String, String>,
    #[serde(default)]
    pub accounts: Vec<StoredAccount>,
    /// OWE-699: 계정 프로필 프로비저닝(`super::provision`). 키가 없으면 켜짐(Orca처럼 스킬·대화 기록 공유,
    /// 오웬 지시 2026-10-22). 명시한 `provisioning = false`는 그대로 존중한다.
    #[serde(default = "provisioning_default")]
    pub provisioning: bool,
    /// Krill 목록에서 지운 Orca 감지 계정 id. Orca 캐시 파일은 Orca 소유라 건드리지 않고 여기서 숨긴다.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden_accounts: Vec<String>,
}

fn provisioning_default() -> bool {
    true
}

impl Default for AccountsFile {
    fn default() -> Self {
        Self {
            active: BTreeMap::new(),
            accounts: Vec::new(),
            provisioning: provisioning_default(),
            hidden_accounts: Vec::new(),
        }
    }
}

impl AccountsFile {
    pub fn load(state_dir: &Path) -> Self {
        let home = default_home();
        let state = (!state_dir.as_os_str().is_empty()).then_some(state_dir);
        load_file(&home, state)
    }
}

impl Usage {
    pub fn to_proto(&self) -> Snapshot {
        Snapshot {
            five_hour: self.five_hour.as_ref().map(Window::to_proto),
            seven_day: self.seven_day.as_ref().map(Window::to_proto),
        }
    }
}

impl Window {
    pub fn to_proto(&self) -> ProtoWindow {
        ProtoWindow {
            percent: self.percent,
            resets_at: self.resets_at.clone(),
        }
    }
}

/// `accounts.toml` 경로: `state_dir`이 주어지면 `<state_dir>/accounts.toml`, 아니면 `<home>/.config/krill/accounts.toml`.
pub fn config_path(home: &Path, state_dir: Option<&Path>) -> PathBuf {
    if let Some(state) = state_dir {
        state.join(ACCOUNTS_FILE)
    } else {
        krill_proto::user_dirs::config_dir(home).join(ACCOUNTS_FILE)
    }
}

/// K-03: 파일 없음만 기본값으로 처리한다. 파싱 실패·IO 오류는 `Err`로 돌려써서
/// 호출자가 원문을 보존하고 쓰기를 거부하게 한다.
pub fn load_file_result(home: &Path, state_dir: Option<&Path>) -> io::Result<AccountsFile> {
    let path = config_path(home, state_dir);
    let text = std::fs::read_to_string(&path)?;
    toml::from_str::<AccountsFile>(&text).map_err(io::Error::other)
}

/// 쓰기 경로용 로드: 파일 없음은 기본값, 그 밖의 오류는 그대로 돌려써 원문을 보존한다(K-03).
fn load_writable(home: &Path, state_dir: Option<&Path>) -> io::Result<AccountsFile> {
    match load_file_result(home, state_dir) {
        Ok(file) => Ok(file),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(AccountsFile::default()),
        Err(e) => Err(e),
    }
}

pub fn load_file(home: &Path, state_dir: Option<&Path>) -> AccountsFile {
    match load_file_result(home, state_dir) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => AccountsFile::default(),
        // 읽기 전용 경로(히스토리 스캔 등)의 관대한 폴백. 쓰기 경로는
        // `load_file_result`를 직접 써서 손상된 원문을 덮어쓰지 않는다.
        Err(_) => AccountsFile::default(),
    }
}

pub fn save_file(home: &Path, state_dir: Option<&Path>, file: &AccountsFile) -> io::Result<()> {
    {
        let _guard = lock(&SAVE_LOCK);
        save_inner(home, state_dir, file)?;
    }
    agy_native::sync_active_from_disk(home, state_dir);
    Ok(())
}

/// Safely removes obsolete legacy isolated `agy` entries from `accounts.toml` while preserving
/// all Claude, Codex, and `OpenCode` entries and existing TOML comments/formatting.
pub(super) fn prune_legacy_agy_accounts(home: &Path, state_dir: Option<&Path>) -> io::Result<bool> {
    let _guard = lock(&SAVE_LOCK);
    let mut file = load_writable(home, state_dir)?;
    let removed_ids: std::collections::BTreeSet<String> = file
        .accounts
        .iter()
        .filter(|a| ProviderKind::parse(&a.provider) == Some(ProviderKind::Antigravity))
        .map(|a| a.id.clone())
        .collect();
    if removed_ids.is_empty() {
        return Ok(false);
    }
    file.accounts
        .retain(|a| ProviderKind::parse(&a.provider) != Some(ProviderKind::Antigravity));
    if file
        .active
        .get(ProviderKind::Antigravity.as_str())
        .is_some_and(|id| removed_ids.contains(id))
    {
        file.active.remove(ProviderKind::Antigravity.as_str());
    }
    save_inner(home, state_dir, &file)?;
    Ok(true)
}

fn save_inner(home: &Path, state_dir: Option<&Path>, file: &AccountsFile) -> io::Result<()> {
    let path = config_path(home, state_dir);
    let text = krill_proto::config_document::save_toml(&path, file)?;
    write_atomic_0600(&path, text.as_bytes())?;
    if let Err(error) = write_active_env(home, state_dir, file) {
        // accounts.toml은 이미 커밋됐다. env 내보내기 실패를 기록하되 저장 성공은 유지한다.
        tracing::warn!(kind = ?error.kind(), "active account env export failed");
    }
    Ok(())
}

pub(crate) use krill_proto::os::write_atomic_0600;

pub(crate) fn resolve_codex_dir(home: &Path, id: &str, raw_dir: &Path) -> PathBuf {
    let slug = id.strip_prefix("codex-").unwrap_or(id);
    krill_proto::usage::profiles::migrate_long_codex_profile_if_needed(home, slug, raw_dir)
}

fn write_active_env(home: &Path, state_dir: Option<&Path>, file: &AccountsFile) -> io::Result<()> {
    use std::fmt::Write as _;
    let mut lines = String::new();
    for provider in ProviderKind::ALL {
        let key = provider.as_str();
        if let Some(active_id) = file.active.get(key) {
            // OWE-696: `active_profile_env`와 같은 규칙. 폴더가 없는 계정(Orca 감지 포함)은
            // 실행 시 env를 주입하지 않아 호스트 기본 폴더로 뜨므로 여기도 호스트 경로를 적는다.
            let dir = file
                .accounts
                .iter()
                .find(|a| a.id == *active_id && a.config_dir().is_dir())
                .map_or_else(
                    || host_default_dir(home, provider).display().to_string(),
                    |a| {
                        let raw_dir = a.config_dir();
                        if provider == ProviderKind::Codex {
                            resolve_codex_dir(home, &a.id, raw_dir)
                                .display()
                                .to_string()
                        } else {
                            a.profile_dir.clone()
                        }
                    },
                );
            // K-28: `{:?}`(Rust Debug)는 `$`·백틱을 이스케이프하지 않아 source 시 실행·확장된다.
            // 작은따옴표로 감싸고 안의 따옴표만 `'\''`로 끊어 셸에 안전하게 넘긴다.
            writeln!(lines, "export {}={}", provider.env_var(), sh_quote(&dir)).ok();
        }
    }
    let target = state_dir.map_or_else(
        || krill_proto::user_dirs::config_dir(home).join(ACTIVE_ENV_FILE),
        |s| s.join(ACTIVE_ENV_FILE),
    );
    write_atomic_0600(&target, lines.as_bytes())
}

fn sh_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for (i, part) in s.split('\'').enumerate() {
        if i > 0 {
            out.push_str("'\\''");
        }
        out.push_str(part);
    }
    out.push('\'');
    out
}

pub fn default_home() -> PathBuf {
    krill_proto::os::home_dir().unwrap_or_else(std::env::temp_dir)
}

pub fn host_default_dir(home: &Path, provider: ProviderKind) -> PathBuf {
    match provider {
        ProviderKind::Claude => home.join(".claude"),
        ProviderKind::Codex => home.join(".codex"),
        ProviderKind::Gemini => PathBuf::new(),
        ProviderKind::OpenCode => home.join(".config").join("opencode"),
        ProviderKind::Antigravity => home.join(".gemini").join("antigravity-cli"),
    }
}

pub fn host_default_id(provider: ProviderKind) -> String {
    format!("{}-host", provider.as_str())
}

/// OWE-696: Krill이 이 계정으로 실행할 수 있는지. 호스트 기본 계정 외에는 프로필 폴더가 실제로 있어야 한다.
/// Orca 감지 계정은 Krill이 아는 폴더가 없어(`profile_dir` 빈 값) 항상 거짓이다.
fn runnable(a: &AccountInfo) -> bool {
    a.host_default || Path::new(&a.profile_dir).is_dir()
}

/// Claude 사용량 파일 값. 수정 시각이 `updated_at`이다.
fn claude_usage_file(profile_dir: &Path, name: &str) -> Option<ProfileUsage> {
    let path = profile_dir.join(name);
    let usage = parse_claude(&std::fs::read_to_string(&path).ok()?);
    (!usage.is_empty()).then(|| ProfileUsage {
        usage,
        updated_at: mtime_secs(&path),
        ..ProfileUsage::default()
    })
}

/// `krill statusline`이 세션의 `CLAUDE_CONFIG_DIR`에 기록한 값. 폴더가 곧 계정이다.
pub(crate) fn claude_recorded_usage(profile_dir: &Path) -> Option<ProfileUsage> {
    claude_usage_file(profile_dir, krill_proto::statusline::CACHE_FILE)
}

/// 프로필 디렉터리에서 해당 프로바이더 계정의 5h/7d 사용량·상태 근거를 읽는다.
/// 실제로 읽은 파일의 수정 시각을 `updated_at`에 담고, 프로필 파일이 없고
/// Orca 캐시 행에서 받았을 때만 `error`·`detail`이 든다.
pub fn read_profile_usage(
    home: &Path,
    provider: ProviderKind,
    profile_dir: &Path,
    label: &str,
    email: Option<&str>,
    host_default: bool,
) -> ProfileUsage {
    read_profile_usage_in(
        home,
        None,
        provider,
        profile_dir,
        label,
        email,
        host_default,
    )
}

fn read_profile_usage_in(
    home: &Path,
    state_dir: Option<&Path>,
    provider: ProviderKind,
    profile_dir: &Path,
    label: &str,
    email: Option<&str>,
    host_default: bool,
) -> ProfileUsage {
    let direct = super::direct::cached_in(home, state_dir, provider, profile_dir);
    // 실행 중인 세션이 이 프로필에 기록한 값이 직접 조회보다 새롭거나 조회가 실패했으면 그것을 쓴다.
    let recorded = (provider == ProviderKind::Claude)
        .then(|| claude_recorded_usage(profile_dir))
        .flatten();
    // `statusline_cache.json`은 외부 스크립트가 계정과 무관한 경로에 쓸 수 있어(cc-alchemy는
    // 항상 `~/.claude`) 다른 값이 전혀 없을 때만 쓴다.
    let legacy = || {
        (provider == ProviderKind::Claude)
            .then(|| claude_usage_file(profile_dir, CLAUDE_CACHE))
            .flatten()
    };
    match (direct, recorded) {
        (Some(d), Some(l)) if l.updated_at > d.updated_at || d.usage.is_empty() => return l,
        (Some(d), None) if d.usage.is_empty() => return legacy().unwrap_or(d),
        (Some(d), _) => return d,
        (None, Some(l)) => return l,
        (None, None) => {
            if let Some(l) = legacy() {
                return l;
            }
        }
    }
    match provider {
        ProviderKind::Gemini => ProfileUsage::default(),
        ProviderKind::Claude => {
            // 멀티계정 캐시(`orca-usage-cache.json`)에서 일치하는 계정을 찾는다.
            let orca_path = if profile_dir.join(ORCA_CACHE).exists() {
                profile_dir.join(ORCA_CACHE)
            } else {
                home.join(".claude").join(ORCA_CACHE)
            };
            if let Ok(s) = std::fs::read_to_string(&orca_path) {
                let rows = parse_orca(&s);
                let stamp = mtime_secs(&orca_path);
                let dir_uuid = profile_dir.to_str().and_then(orca_uuid_from_profile_dir);
                let found = rows
                    .iter()
                    .find(|r| {
                        dir_uuid.is_some_and(|u| !r.id.is_empty() && r.id.eq_ignore_ascii_case(u))
                            || (!r.label.is_empty()
                                && (r.label.eq_ignore_ascii_case(label)
                                    || email.is_some_and(|e| r.label.eq_ignore_ascii_case(e))
                                    || (primary_email(&r.label).contains('@')
                                        && primary_email(&r.label).eq_ignore_ascii_case(
                                            primary_email(email.unwrap_or(label)),
                                        ))))
                            || r.email.as_deref().is_some_and(|re| {
                                re.eq_ignore_ascii_case(label)
                                    || (primary_email(re).contains('@')
                                        && primary_email(re)
                                            .eq_ignore_ascii_case(primary_email(label)))
                                    || email.is_some_and(|e| {
                                        primary_email(re).eq_ignore_ascii_case(primary_email(e))
                                    })
                            })
                            || (host_default && r.host)
                    })
                    .or_else(|| {
                        if host_default {
                            super::primary(&rows)
                        } else {
                            None
                        }
                    });
                if let Some(acc) = found {
                    return ProfileUsage {
                        usage: acc.usage.clone(),
                        stale: acc.stale,
                        updated_at: acc.updated_at.or(stamp),
                        error: acc.error.clone(),
                        detail: acc.detail.clone(),
                    };
                }
            }
            ProfileUsage::default()
        }
        ProviderKind::Codex => {
            let sessions = profile_dir.join("sessions");
            // `read_codex`와 같은 순서(세션 dir → 프로필 root)로 최신 rollout을 본다.
            let usage = read_codex(&sessions).or_else(|| read_codex(profile_dir));
            if let Some(u) = usage {
                let updated_at = own_rollout(&sessions)
                    .or_else(|| own_rollout(profile_dir))
                    .as_deref()
                    .and_then(mtime_secs);
                return ProfileUsage {
                    usage: u,
                    stale: false,
                    updated_at,
                    error: None,
                    detail: None,
                };
            }
            for name in [CLAUDE_CACHE, "usage_cache.json"] {
                let path = profile_dir.join(name);
                if let Ok(s) = std::fs::read_to_string(&path) {
                    let u = parse_claude(&s);
                    if !u.is_empty() {
                        return ProfileUsage {
                            usage: u,
                            stale: false,
                            updated_at: mtime_secs(&path),
                            error: None,
                            detail: None,
                        };
                    }
                }
            }
            ProfileUsage::default()
        }
        ProviderKind::OpenCode | ProviderKind::Antigravity => {
            for name in [
                CLAUDE_CACHE,
                "usage.json",
                "usage_cache.json",
                "quota.json",
                "stats-cache.json",
                "rate_limits.json",
            ] {
                let path = profile_dir.join(name);
                if let Ok(s) = std::fs::read_to_string(&path) {
                    let u = parse_claude(&s);
                    if !u.is_empty() {
                        return ProfileUsage {
                            usage: u,
                            stale: false,
                            updated_at: mtime_secs(&path),
                            error: None,
                            detail: None,
                        };
                    }
                    let agy = krill_proto::usage::parse_antigravity_usage(&s);
                    if !agy.is_empty() {
                        return ProfileUsage {
                            usage: Usage {
                                five_hour: agy.five_hour.map(|w| Window {
                                    percent: w.percent,
                                    resets_at: w.resets_at,
                                }),
                                seven_day: agy.seven_day.map(|w| Window {
                                    percent: w.percent,
                                    resets_at: w.resets_at,
                                }),
                            },
                            stale: false,
                            updated_at: mtime_secs(&path),
                            error: None,
                            detail: None,
                        };
                    }
                }
            }
            ProfileUsage::default()
        }
    }
}

fn slugify(s: &str) -> String {
    let mut out = String::new();
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if (ch == '-' || ch == '_' || ch == ' ' || ch == '.' || ch == '@')
            && !out.ends_with('-')
            && !out.is_empty()
        {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "account".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Orca 감지 행의 안정 id(OWE-696). uuid 행은 `claude-orca-<uuid>`, 구버전 행만 순번 id.
fn orca_detected_id(idx: usize, row: &AccountUsage) -> String {
    if row.id.is_empty() {
        format!("claude-orca-{idx}-{}", slugify(&row.label))
    } else {
        format!("claude-orca-{}", slugify(&row.id))
    }
}

/// Orca 프로필 경로에서 계정 uuid를 뽑는다(OWE-896).
/// `claude-profiles/<uuid>/home`·`claude-accounts/<uuid>/auth`·`codex-accounts/<uuid>/home`.
/// uuid 형태가 아니면 `None`(사용자 임의 경로와 오인 병합 방지).
pub(super) fn orca_uuid_from_profile_dir(dir: &str) -> Option<&str> {
    let mut parts = dir.split(['/', '\\']).filter(|p| !p.is_empty());
    let leaf = parts.next_back()?;
    let uuid = parts.next_back()?;
    let parent = parts.next_back()?;
    if !matches!(
        parent,
        "claude-profiles" | "claude-accounts" | "codex-accounts"
    ) || !matches!(leaf, "home" | "auth")
    {
        return None;
    }
    is_uuid_shape(uuid).then_some(uuid)
}

/// uuid v4 텍스트 형태(8-4-4-4-12 hex)만 인정한다.
fn is_uuid_shape(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (i, c) in bytes.iter().enumerate() {
        if matches!(i, 8 | 13 | 18 | 23) {
            if *c != b'-' {
                return false;
            }
        } else if !c.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

/// `"email (조직)"` 라벨에서 비교용 이메일만 뽑는다(OWE-896). `@`가 없으면 라벨 전체.
fn primary_email(label: &str) -> &str {
    match label.split_once(" (") {
        Some((head, _)) if head.contains('@') => head.trim(),
        _ => label.trim(),
    }
}

fn push_unique_hidden(hidden: &mut Vec<String>, marker: String) {
    if !marker.is_empty() && !hidden.iter().any(|h| h.eq_ignore_ascii_case(&marker)) {
        hidden.push(marker);
    }
}

fn orca_row_is_hidden(hidden: &[String], idx: usize, row: &AccountUsage) -> bool {
    let id = orca_detected_id(idx, row);
    if hidden.iter().any(|h| {
        h.eq_ignore_ascii_case(&id) || (!row.id.is_empty() && h.eq_ignore_ascii_case(&row.id))
    }) {
        return true;
    }
    let email_marker = row
        .email
        .as_deref()
        .or_else(|| {
            primary_email(&row.label)
                .contains('@')
                .then_some(row.label.as_str())
        })
        .map(primary_email)
        .filter(|e| e.contains('@'))
        .map(|e| format!("email:{}", e.to_ascii_lowercase()));
    if let Some(marker) = email_marker
        && hidden.iter().any(|h| h.eq_ignore_ascii_case(&marker))
    {
        return true;
    }
    let label_trimmed = row.label.trim();
    if !label_trimmed.is_empty() {
        let label_marker = format!("label:{}", label_trimmed.to_ascii_lowercase());
        if hidden.iter().any(|h| h.eq_ignore_ascii_case(&label_marker)) {
            return true;
        }
    }
    false
}

fn orca_row_matches_stored(row: &AccountUsage, stored: &StoredAccount) -> bool {
    if let Some(dir_uuid) = orca_uuid_from_profile_dir(&stored.profile_dir)
        && !row.id.is_empty()
        && row.id.eq_ignore_ascii_case(dir_uuid)
    {
        return true;
    }
    if !row.label.is_empty() && row.label.eq_ignore_ascii_case(&stored.label) {
        return true;
    }
    let stored_mail = stored.email.as_deref().unwrap_or(&stored.label);
    let peer = row.email.as_deref().unwrap_or(row.label.as_str());
    (primary_email(peer).contains('@')
        && primary_email(peer).eq_ignore_ascii_case(primary_email(stored_mail)))
        || stored
            .email
            .as_deref()
            .is_some_and(|e| row.label.eq_ignore_ascii_case(e))
}

fn hide_removed_orca_markers(home: &Path, file: &mut AccountsFile, removed: &StoredAccount) {
    if removed.provider != ProviderKind::Claude.as_str() {
        return;
    }
    if let Some(uuid) = orca_uuid_from_profile_dir(&removed.profile_dir) {
        push_unique_hidden(
            &mut file.hidden_accounts,
            format!("claude-orca-{}", slugify(uuid)),
        );
    }
    let stored_mail = removed.email.as_deref().unwrap_or(&removed.label);
    let mail = primary_email(stored_mail);
    if mail.contains('@') {
        push_unique_hidden(
            &mut file.hidden_accounts,
            format!("email:{}", mail.to_ascii_lowercase()),
        );
    }
    let clean_label = removed.label.trim();
    if !clean_label.is_empty() {
        push_unique_hidden(
            &mut file.hidden_accounts,
            format!("label:{}", clean_label.to_ascii_lowercase()),
        );
    }
    let orca_path = home.join(".claude").join(ORCA_CACHE);
    if let Ok(s) = std::fs::read_to_string(&orca_path) {
        for (idx, row) in parse_orca(&s).into_iter().enumerate() {
            if !row.host && orca_row_matches_stored(&row, removed) {
                push_unique_hidden(&mut file.hidden_accounts, orca_detected_id(idx, &row));
            }
        }
    }
}

fn unhide_stored_orca_markers(home: &Path, file: &mut AccountsFile, stored: &StoredAccount) {
    if stored.provider != ProviderKind::Claude.as_str() {
        file.hidden_accounts
            .retain(|h| !h.eq_ignore_ascii_case(&stored.id));
        return;
    }
    let dir_orca_id = orca_uuid_from_profile_dir(&stored.profile_dir)
        .map(|uuid| format!("claude-orca-{}", slugify(uuid)));
    let stored_mail = stored.email.as_deref().unwrap_or(&stored.label);
    let mail_marker = primary_email(stored_mail)
        .contains('@')
        .then(|| format!("email:{}", primary_email(stored_mail).to_ascii_lowercase()));
    let label_marker = (!stored.label.trim().is_empty())
        .then(|| format!("label:{}", stored.label.trim().to_ascii_lowercase()));
    let mut matched_ids = Vec::new();
    let orca_path = home.join(".claude").join(ORCA_CACHE);
    if let Ok(s) = std::fs::read_to_string(&orca_path) {
        for (idx, row) in parse_orca(&s).into_iter().enumerate() {
            if !row.host && orca_row_matches_stored(&row, stored) {
                matched_ids.push(orca_detected_id(idx, &row));
            }
        }
    }
    file.hidden_accounts.retain(|h| {
        !h.eq_ignore_ascii_case(&stored.id)
            && !dir_orca_id
                .as_deref()
                .is_some_and(|id| h.eq_ignore_ascii_case(id))
            && !mail_marker
                .as_deref()
                .is_some_and(|m| h.eq_ignore_ascii_case(m))
            && !label_marker
                .as_deref()
                .is_some_and(|m| h.eq_ignore_ascii_case(m))
            && !matched_ids.iter().any(|id| h.eq_ignore_ascii_case(id))
    });
}

/// K-04: 비ASCII 라벨은 `slugify`가 모두 `"account"`로 만들어 id·프로필 디렉터리가 충돌한다.
/// 같은 라벨이면 기존 항목을 그대로 고쳐 멱등성을 지키고(기존 id·디렉터리 유지),
/// 다른 라벨이 같은 id를 차지하면 `-2`, `-3` 접미사로 새 id·디렉터리를 만든다.
fn unique_id_and_slug(
    file: &AccountsFile,
    provider: ProviderKind,
    clean_label: &str,
) -> (String, String) {
    let base = slugify(clean_label);
    // 빈 기본 슬롯이 생겨도 접미사·수동 지정 ID가 있는 같은 계정을 먼저 찾는다.
    if let Some(existing) = file
        .accounts
        .iter()
        .find(|a| a.label == clean_label && ProviderKind::parse(&a.provider) == Some(provider))
    {
        let prefix = format!("{}-", provider.as_str());
        let slug = existing
            .id
            .strip_prefix(&prefix)
            .unwrap_or(&base)
            .to_owned();
        return (existing.id.clone(), slug);
    }
    let mut slug = base.clone();
    let mut suffix = 2u32;
    loop {
        let id = format!("{}-{slug}", provider.as_str());
        match file.accounts.iter().find(|a| a.id == id) {
            None => return (id, slug),
            Some(existing)
                if existing.label == clean_label && existing.provider == provider.as_str() =>
            {
                return (id, slug);
            }
            Some(_) => {
                slug = format!("{base}-{suffix}");
                suffix = suffix.saturating_add(1);
            }
        }
    }
}

/// 현재 시각(epoch 초). 실패하면 0(모든 `resets_at`을 미래로 취급해 기존 동작 유지).
fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// K-11: `resets_at`(RFC 3339 또는 epoch 초 문자열)을 epoch 초로 푼다. 형식을 모르면 `None`.
/// OWE-709: 중복 파서를 `krill_proto::time` 하나로 통합했다. 기존 `T`·`Z`·숫자 오프셋·소수초는
/// 같은 값으로 풀리고, `t`/공백 구분자·`±HHMM`·`,` 소수가 추가로 풀린다(실측 캐시 형식은 불변).
/// 테스트에서 리셋 시각 픽스처를 풀 때 쓴다.
#[cfg(test)]
#[cfg(unix)]
pub(crate) use krill_proto::time::parse_reset_epoch;

/// Orca `error` 원문을 상태로 푼다(OWE-703). 로그인 계열 문구면 로그인 필요, 그 밖은 오류다.
/// 실측 행: `error: "재로그인"`, `detail: "token 400"`.
fn classify_error(text: &str) -> AccountStatus {
    let lower = text.to_ascii_lowercase();
    if [
        "재로그인",
        "로그인 필요",
        "login required",
        "not logged in",
        "authentication required",
        "unauthorized",
        "token expired",
        "invalid token",
        "401",
        "403",
    ]
    .iter()
    .any(|k| lower.contains(k))
    {
        AccountStatus::NeedsLogin
    } else {
        AccountStatus::Error
    }
}

/// 계정 상태 분류(OWE-703). 한도 기록이 있으면 값을 덮어쓰고, 오류가 있으면 값을 덮어쓰고,
/// 값이 없으면 모름이다. 모름은 0%가 아니라 자동전환 후보·트리거에서 빠진다(K-10).
/// `limited`는 한도 감지 시각(`record_rate_limited`)으로, 있으면 꼬리 갱신 시각에 든다.
fn classify_account(
    error: Option<&str>,
    stale: bool,
    empty: bool,
    limited: Option<u64>,
) -> (AccountStatus, Option<u64>) {
    if let Some(detected) = limited {
        return (AccountStatus::RateLimited, Some(detected));
    }
    if let Some(text) = error {
        return (classify_error(text), None);
    }
    if empty {
        return (AccountStatus::Unknown, None);
    }
    if stale {
        return (AccountStatus::Stale, None);
    }
    (AccountStatus::Ok, None)
}

/// 호스트 기본 계정 + `orca-usage-cache.json` 감지 계정 + `accounts.toml` 등록 계정을 합쳐
/// 사용량과 상태를 읽기 전용으로 측정해 돌려준다.
pub fn refresh_accounts(home: &Path, state_dir: Option<&Path>) -> AccountsSnapshot {
    // CLI 프로세스를 기다리는 동안 계정 저장 잠금을 잡지 않는다.
    super::direct::refresh_on_request(home, state_dir);
    let auth = login::statuses(home, state_dir);
    refresh_accounts_authenticated(home, state_dir, &auth)
}

fn refresh_accounts_authenticated(
    home: &Path,
    state_dir: Option<&Path>,
    auth: &login::Statuses,
) -> AccountsSnapshot {
    // Run native Antigravity migration/pruning and credential lookup BEFORE acquiring `SAVE_LOCK`
    // so pruning legacy `agy` rows from `accounts.toml` cannot re-enter `SAVE_LOCK` and OS keyring
    // I/O never holds `SAVE_LOCK`.
    let agy_vault_state = agy_native::list_state_for_snapshot(home, state_dir);
    if agy_vault_state
        .as_ref()
        .and_then(krill_proto::usage::AntigravityAccountState::launches_use_account)
        .is_some()
    {
        agy_native::schedule_restore_selected_if_drifted(home, state_dir);
    }
    let save_guard = lock(&SAVE_LOCK);
    // 한도 기록은 잎 잠금이라 여기서 통째로 복사한다(중첩 역전 없음).
    let mut limited: BTreeMap<(String, String), u64> = lock(&RATE_LIMITED).clone();
    // K-03: 손상된 파일은 기본값 스냅샷만 내보내고 저장하지 않는다.
    let (mut file, writable) = match load_file_result(home, state_dir) {
        Ok(file) => (file, true),
        Err(_) => (AccountsFile::default(), false),
    };

    let mut all: Vec<AccountInfo> = Vec::new();
    // 계정 id → 상태 꼬리 재료.
    let mut meta: BTreeMap<String, StatusMeta> = BTreeMap::new();
    // 1. 각 프로바이더의 호스트 기본 계정 추가.
    for provider in ProviderKind::ALL {
        let id = host_default_id(provider);
        let dir = host_default_dir(home, provider);
        let label = format!(
            "Host ({})",
            dir.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("default")
        );
        let pu = read_profile_usage_in(home, state_dir, provider, &dir, &label, None, true);
        meta.insert(id.clone(), (pu.error, pu.detail, pu.updated_at));
        all.push(AccountInfo {
            id,
            provider,
            label,
            email: None,
            profile_dir: dir.display().to_string(),
            active: false,
            host_default: true,
            stale: pu.stale,
            usage: pu.usage.to_proto(),
        });
    }

    // 2. `~/.claude/orca-usage-cache.json`에 있는 추가 멀티계정 자동 감지.
    // OWE-896: uuid 행 id → 감지 id 매핑. 3단계에서 등록 계정의 프로필 경로 속
    // Orca uuid와 대조해 라벨·이메일 형식과 무관하게 같은 계정으로 병합한다.
    let mut orca_uuids: BTreeMap<String, String> = BTreeMap::new();
    let orca_path = home.join(".claude").join(ORCA_CACHE);
    if let Ok(s) = std::fs::read_to_string(&orca_path) {
        let orca_stamp = mtime_secs(&orca_path);
        for (idx, row) in parse_orca(&s).into_iter().enumerate() {
            let row_email = row
                .email
                .clone()
                .or_else(|| (!row.label.is_empty()).then(|| row.label.clone()));
            if row.host {
                // 호스트 기본 계정의 라벨/사용량 보강.
                if let Some(host_acc) = all
                    .iter_mut()
                    .find(|a| a.provider == ProviderKind::Claude && a.host_default)
                {
                    // Orca가 멈춘 뒤의 오래된 행은 지금 로그인을 말해 주지 못한다(이후 프로브가 채운다).
                    let now = u64::try_from(now_epoch()).unwrap_or_default();
                    if orca_stamp.is_some_and(|at| now.saturating_sub(at) < ORCA_EMAIL_MAX_AGE)
                        && let Some(email) = row_email
                    {
                        host_acc.email = Some(email);
                    }
                    if host_acc.usage.is_empty() && !row.usage.is_empty() {
                        host_acc.usage = row.usage.to_proto();
                        host_acc.stale = row.stale;
                        meta.insert(
                            host_acc.id.clone(),
                            (
                                row.error.clone(),
                                row.detail.clone(),
                                row.updated_at.or(orca_stamp),
                            ),
                        );
                    }
                }
                continue;
            }
            // OWE-696: 캐시 행 uuid로 안정 id를 만든다(순번이 바뀌어도 같은 계정). uuid가 없는
            // 구버전 캐시만 순번 id. Orca 프로필 폴더는 Krill이 모르므로 경로를 비워 실행 불가로 둔다.
            if orca_row_is_hidden(&file.hidden_accounts, idx, &row) {
                continue;
            }
            let id = orca_detected_id(idx, &row);
            if !row.id.is_empty() {
                orca_uuids.insert(id.clone(), row.id.clone());
            }
            let profile_dir = String::new();
            meta.insert(
                id.clone(),
                (
                    row.error.clone(),
                    row.detail.clone(),
                    row.updated_at.or(orca_stamp),
                ),
            );
            all.push(AccountInfo {
                id,
                provider: ProviderKind::Claude,
                label: if row.label.is_empty() {
                    format!("Claude #{idx}")
                } else {
                    row.label.clone()
                },
                email: row_email,
                profile_dir,
                active: false,
                host_default: false,
                stale: row.stale,
                usage: row.usage.to_proto(),
            });
        }
    }

    // 3. `accounts.toml`에 사용자가 등록한 계정 병합.
    for stored in &file.accounts {
        let Some(provider) = ProviderKind::parse(&stored.provider) else {
            continue;
        };
        let raw_dir = PathBuf::from(&stored.profile_dir);
        let dir = if provider == ProviderKind::Codex {
            resolve_codex_dir(home, &stored.id, &raw_dir)
        } else {
            raw_dir
        };
        let resolved_profile_dir = dir.display().to_string();
        let pu = read_profile_usage_in(
            home,
            state_dir,
            provider,
            &dir,
            &stored.label,
            stored.email.as_deref(),
            false,
        );
        // 값이 없어도 오류·갱신 시각은 상태 꼬리에 남긴다(로그인 필요 판정).
        meta.insert(
            stored.id.clone(),
            (pu.error.clone(), pu.detail.clone(), pu.updated_at),
        );
        if let Some(existing) = all.iter_mut().find(|a| {
            a.id == stored.id
                || (!a.host_default
                    && a.provider == provider
                    && a.profile_dir.is_empty()
                    && (a.label.eq_ignore_ascii_case(&stored.label)
                        || orca_uuids.get(&a.id).is_some_and(|uuid| {
                            orca_uuid_from_profile_dir(&stored.profile_dir)
                                .is_some_and(|dir_uuid| dir_uuid == uuid)
                        })
                        || stored.email.as_deref().is_some_and(|e| {
                            let peer = a.email.as_deref().unwrap_or(a.label.as_str());
                            (primary_email(peer).contains('@')
                                && primary_email(peer).eq_ignore_ascii_case(primary_email(e)))
                                || a.label.eq_ignore_ascii_case(e)
                        })
                        // OWE-896: 이메일이 없어도 `"email (조직)"` 라벨 속 이메일로 병합한다.
                        // 행에는 조직 정보가 없어 이메일 일치를 같은 계정으로 본다.
                        || {
                            let stored_mail = stored.email.as_deref().unwrap_or(&stored.label);
                            let peer = a.email.as_deref().unwrap_or(a.label.as_str());
                            primary_email(peer).contains('@')
                                && primary_email(peer)
                                    .eq_ignore_ascii_case(primary_email(stored_mail))
                        }))
        }) {
            if existing.id != stored.id {
                if let Some((m_error, m_detail, m_updated)) = meta.remove(&existing.id) {
                    let entry = meta.entry(stored.id.clone()).or_default();
                    if pu.usage.is_empty() {
                        if entry.0.is_none() {
                            entry.0 = m_error;
                        }
                        if entry.1.is_none() {
                            entry.1 = m_detail;
                        }
                    }
                    if entry.2.is_none() {
                        entry.2 = m_updated;
                    }
                }
                existing.id.clone_from(&stored.id);
            }
            existing.label.clone_from(&stored.label);
            if stored.email.is_some() {
                existing.email.clone_from(&stored.email);
            }
            existing.profile_dir.clone_from(&resolved_profile_dir);
            if !pu.usage.is_empty() {
                existing.usage = pu.usage.to_proto();
                existing.stale = pu.stale;
            }
        } else {
            let usage = pu.usage.to_proto();
            let stale = pu.stale;
            all.push(AccountInfo {
                id: stored.id.clone(),
                provider,
                label: stored.label.clone(),
                email: stored.email.clone(),
                profile_dir: resolved_profile_dir,
                active: false,
                host_default: false,
                stale,
                usage,
            });
        }
    }

    // 3b. Native Antigravity encrypted vault projection (1:1 Orca native-account-service).
    // Native Antigravity owns all non-host agy rows in production (and in tests once any native
    // login or vault account exists), eliminating stale legacy `[Login required]` ghost rows.
    let mut agy_vault_meters: BTreeMap<String, krill_proto::usage::AccountMeters> = BTreeMap::new();
    let mut agy_vault_ids: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let host_agy_id = host_default_id(ProviderKind::Antigravity);
    let native_owns_agy = agy_vault_state.as_ref().is_some_and(|agy_state| {
        !cfg!(test) || !agy_state.accounts.is_empty() || agy_state.current_account.is_some()
    });
    let agy_host_native_logged_in = if native_owns_agy {
        agy_vault_state
            .as_ref()
            .map(|s| s.current_account.is_some())
    } else {
        None
    };
    if native_owns_agy && let Some(agy_state) = agy_vault_state.as_ref() {
        let host_agy_dir = host_default_dir(home, ProviderKind::Antigravity);
        let host_agy_dir_str = host_agy_dir.display().to_string();
        let live_host_usage = all
            .iter()
            .find(|a| a.id == host_agy_id)
            .map(|a| (a.usage.clone(), a.stale))
            .unwrap_or_default();
        let live_host_meta = meta.get(&host_agy_id).cloned();
        let live_host_meters = all
            .iter()
            .find(|a| a.id == host_agy_id)
            .map(|a| super::meters::read(home, a));

        // Remove legacy non-host agy rows when native Antigravity model owns agy accounts.
        all.retain(|a| a.provider != ProviderKind::Antigravity || a.host_default);
        let slot_drifted = agy_state.launches_use_account().is_some();
        let effective_active_id = agy_state
            .launches_use_account()
            .or(agy_state.active_account_id.as_deref());
        if effective_active_id.is_some() {
            // Active login belongs to a saved account; hide duplicate System default row (Orca parity).
            all.retain(|a| a.id != host_agy_id);
        } else if let Some(host_acc) = all.iter_mut().find(|a| a.id == host_agy_id) {
            host_acc.email = agy_state
                .current_account
                .as_ref()
                .and_then(|curr| curr.email.clone());
        }
        for saved in &agy_state.accounts {
            let is_active = effective_active_id == Some(saved.id.as_str());
            let (usage, stale, updated_at, meters) =
                if !slot_drifted && is_active && !live_host_usage.0.is_empty() {
                    let m = live_host_meters.clone().map(|mut am| {
                        am.account_id.clone_from(&saved.id);
                        am
                    });
                    (
                        live_host_usage.0.clone(),
                        live_host_usage.1,
                        live_host_meta.as_ref().and_then(|(_, _, ts)| *ts),
                        m,
                    )
                } else if let Some(stored) = saved.usage.as_ref() {
                    let m = krill_proto::usage::AccountMeters {
                        account_id: saved.id.clone(),
                        plan: None,
                        meters: stored.meters.clone(),
                    };
                    (
                        stored.usage.clone(),
                        false,
                        Some(stored.updated_at),
                        Some(m),
                    )
                } else {
                    (Snapshot::default(), false, None, None)
                };
            if let Some(m) = meters {
                agy_vault_meters.insert(saved.id.clone(), m);
            }
            meta.insert(saved.id.clone(), (None, None, updated_at));
            agy_vault_ids.insert(saved.id.clone());
            all.push(AccountInfo {
                id: saved.id.clone(),
                provider: ProviderKind::Antigravity,
                label: saved
                    .email
                    .clone()
                    .unwrap_or_else(|| "Saved Google account".into()),
                email: saved.email.clone(),
                profile_dir: host_agy_dir_str.clone(),
                active: is_active,
                host_default: false,
                stale,
                usage,
            });
        }
    }

    // 로그인 프로브의 현재 신원은 등록 이름이나 오래된 사용량 캐시보다 우선한다.
    // 격리된 Antigravity 프로필에서 확인된 이메일은 `accounts.toml`에 영속화하고,
    // 자동 생성 라벨(`Antigravity Profile #N`)도 이메일로 승격해 로그아웃(`NeedsLogin`)
    // 뒤에도 현재 활성 이메일은 비우되(`None`) 어느 계정인지 식별할 수 있게 유지한다.
    let mut email_dirty = false;
    for account in &mut all {
        if agy_vault_ids.contains(&account.id)
            || (account.id == host_agy_id && agy_host_native_logged_in.is_some())
        {
            // Native Antigravity vault & host accounts preserve their verified identity from agy_native.
            continue;
        }
        let status = auth.get(&(account.provider, PathBuf::from(&account.profile_dir)));
        if account.provider == ProviderKind::Antigravity && status.is_some() {
            let live_email = status
                .filter(|status| status.logged_in)
                .and_then(|status| status.identity.as_ref())
                .map(|identity| identity.email.clone());
            // 재로그인·로그아웃 뒤 이전 등록 이메일을 현재 로그인 신원으로 남기지 않는다.
            account.email.clone_from(&live_email);
            if let Some(email) = live_email
                && !account.host_default
                && let Some(stored) = file
                    .accounts
                    .iter_mut()
                    .find(|stored| stored.id == account.id)
            {
                if stored.email.as_deref() != Some(email.as_str()) {
                    stored.email = Some(email.clone());
                    email_dirty = true;
                }
                if stored.label.starts_with("Antigravity Profile #") && stored.label != email {
                    stored.label.clone_from(&email);
                    account.label = email;
                    email_dirty = true;
                }
            }
        } else if let Some(identity) = status
            .filter(|status| status.logged_in)
            .and_then(|status| status.identity.as_ref())
        {
            account.email = Some(identity.email.clone());
        }
    }
    let now = now_epoch();
    let now_secs = u64::try_from(now).unwrap_or_default();
    let mut rate_limits = Vec::new();
    for a in &all {
        let key = (a.provider.as_str().to_owned(), a.id.clone());
        if let Some(&detected) = limited.get(&key) {
            let clears_at = policy::clears_at(&a.usage, detected);
            if now_secs >= clears_at {
                limited.remove(&key);
                // 감지 직후의 새 기록을 이전 refresh가 지우지 않는다.
                let mut global = lock(&RATE_LIMITED);
                if global.get(&key) == Some(&detected) {
                    global.remove(&key);
                }
            } else {
                rate_limits.push(krill_proto::usage::RateLimitExpiry {
                    account_id: a.id.clone(),
                    clears_at,
                });
            }
        }
    }
    // 4. 프로바이더별 현재 활성 계정 표시(수동 선택만 반영).
    let mut readings: BTreeMap<_, _> = all
        .iter()
        .map(|a| (a.id.clone(), super::meters::read(home, a)))
        .collect();
    for (id, meters) in agy_vault_meters {
        readings.insert(id, meters);
    }

    for provider in ProviderKind::ALL {
        let key = provider.as_str();
        let default_id = host_default_id(provider);
        let active_id = file
            .active
            .get(key)
            .filter(|id| all.iter().any(|a| a.provider == provider && a.id == **id))
            .cloned()
            .unwrap_or(default_id);

        for acc in all.iter_mut().filter(|a| a.provider == provider) {
            if provider == ProviderKind::Antigravity
                && native_owns_agy
                && let Some(agy_state) = agy_vault_state.as_ref()
            {
                let effective_active_id = agy_state
                    .launches_use_account()
                    .or(agy_state.active_account_id.as_deref());
                if let Some(active_vault_id) = effective_active_id {
                    acc.active = acc.id == active_vault_id;
                } else {
                    acc.active = acc.host_default;
                }
            } else {
                acc.active = acc.id == active_id;
            }
        }
    }

    // K-03: 손상된 파일(`writable=false`)에서는 저장하지 않는다. `SAVE_LOCK`을 쥐고 있어
    // `save_file`이 아니라 `save_inner`를 쓴다.
    if email_dirty
        && writable
        && let Err(error) = save_inner(home, state_dir, &file)
    {
        tracing::warn!(kind = ?error.kind(), "account email persist failed");
    }
    drop(save_guard);
    let advanced = AccountPolicyState {
        supported: true,
        model_windows: policy::model_windows(home, &all),
        rate_limits,
        ..AccountPolicyState::default()
    };
    // OWE-703 1단계: 계정별 상태 꼬리를 채운다(표시·N-1용).
    // OWE-703 2단계 지시: 한도 기록은 감지 시각을 갱신 시각에 넣는다.
    let details = krill_proto::usage::ProviderDetails {
        supported: true,
        accounts: readings.into_values().collect(),
        handoffs: Vec::new(),
    };
    let statuses = all
        .iter()
        .map(|a| {
            let profile_path = PathBuf::from(&a.profile_dir);
            let codex_auth_rejected = a.provider == ProviderKind::Codex
                && super::direct::has_auth_failure(home, a.provider, &profile_path);
            let (mut error, mut detail, updated_at) = meta.remove(&a.id).unwrap_or_default();
            // 새 로그인 성공은 오래된 사용량 캐시의 인증 오류보다 우선한다.
            if !codex_auth_rejected
                && auth
                    .get(&(a.provider, profile_path.clone()))
                    .is_some_and(|s| s.logged_in)
                && error
                    .as_deref()
                    .is_some_and(|e| classify_error(e) == AccountStatus::NeedsLogin)
            {
                error = None;
                detail = None;
            }
            let detected = rate_limited_at(&limited, a.provider, &a.id);
            let (status, detected_at) = if agy_vault_ids.contains(&a.id) {
                let empty = details
                    .accounts
                    .iter()
                    .find(|m| m.account_id == a.id)
                    .is_none_or(|m| m.meters.is_empty())
                    && a.usage.is_empty();
                classify_account(error.as_deref(), a.stale, empty, detected)
            } else if a.id == host_agy_id
                && let Some(logged_in) = agy_host_native_logged_in
            {
                if logged_in {
                    let empty = details
                        .accounts
                        .iter()
                        .find(|m| m.account_id == a.id)
                        .is_none_or(|m| m.meters.is_empty())
                        && a.usage.is_empty();
                    classify_account(error.as_deref(), a.stale, empty, detected)
                } else {
                    (AccountStatus::NeedsLogin, None)
                }
            } else if auth
                .get(&(a.provider, profile_path))
                .is_some_and(|status| !status.logged_in)
                || (codex_auth_rejected && detected.is_none())
            {
                (AccountStatus::NeedsLogin, None)
            } else {
                let empty = details
                    .accounts
                    .iter()
                    .find(|m| m.account_id == a.id)
                    .is_none_or(|m| m.meters.is_empty());
                classify_account(error.as_deref(), a.stale, empty, detected)
            };
            AccountStatusInfo {
                status,
                account_id: a.id.clone(),
                updated_at: detected_at.or(updated_at),
                detail,
            }
        })
        .collect();

    let connections = krill_proto::usage::ConnectionsSnapshot {
        supported: true,
        direct_usage: true, // 구버전 클라이언트용 필드. 사용량은 항상 자동 수집한다.
        accounts: all
            .iter()
            .map(|a| {
                let path = Path::new(&a.profile_dir);
                let status = if agy_vault_ids.contains(&a.id) {
                    krill_proto::usage::ConnectionStatus::Connected
                } else if a.id == host_agy_id
                    && let Some(logged_in) = agy_host_native_logged_in
                {
                    if logged_in {
                        krill_proto::usage::ConnectionStatus::Connected
                    } else {
                        krill_proto::usage::ConnectionStatus::NeedsLogin
                    }
                } else if a.provider == ProviderKind::Codex
                    && super::direct::has_auth_failure(home, a.provider, path)
                {
                    krill_proto::usage::ConnectionStatus::NeedsLogin
                } else {
                    login::connection(a.provider, path)
                };
                krill_proto::usage::AccountConnection {
                    account_id: a.id.clone(),
                    status,
                }
            })
            .collect(),
    };
    AccountsSnapshot {
        accounts: all,
        auto_switch: AutoSwitchPolicy::default(),
        switched: Vec::new(),
        statuses,
        advanced,
        connections: Box::new(connections),
        details: Box::new(details),
    }
}

#[cfg(test)]
mod login_regression_tests {
    use super::*;

    #[test]
    fn auth_timeout_cache_error_is_not_a_login_request() {
        assert_eq!(
            classify_error("authentication probe timed out"),
            AccountStatus::Error
        );
        assert_eq!(classify_error("token lookup failed"), AccountStatus::Error);
        // 사용량 API 429(값 없음)는 로그인 요청이 아니라 조회 오류다.
        assert_eq!(classify_error("Rate limited"), AccountStatus::Error);
        assert_eq!(classify_error("not logged in"), AccountStatus::NeedsLogin);
    }

    #[test]
    fn logged_in_probe_overrides_old_orca_login_error() {
        let root = std::env::temp_dir().join(format!("owe719-auth-{}", std::process::id()));
        let home = root.join("home");
        let state = root.join("state");
        let dir = home.join(".claude");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(ORCA_CACHE),
            r#"{"accounts":[{"host":true,"error":"재로그인","detail":"token 400"}]}"#,
        )
        .unwrap();
        let auth = BTreeMap::from([(
            (ProviderKind::Claude, dir),
            krill_proto::account_login::AuthStatus {
                logged_in: true,
                identity: None,
            },
        )]);
        let snap = refresh_accounts_authenticated(&home, Some(&state), &auth);
        assert_ne!(
            snap.status_for("claude-host").unwrap().status,
            AccountStatus::NeedsLogin
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn login_required_overrides_cached_usage_and_excludes_candidate() {
        let root = std::env::temp_dir().join(format!("owe700-daemon-{}", std::process::id()));
        let home = root.join("home");
        let state = root.join("state");
        std::fs::create_dir_all(&home).unwrap();
        let host = host_default_dir(&home, ProviderKind::Claude);
        std::fs::create_dir_all(&host).unwrap();
        std::fs::write(
            host.join(CLAUDE_CACHE),
            r#"{"five_hour":{"utilization":95}}"#,
        )
        .unwrap();
        let snap = add_account(
            &home,
            Some(&state),
            ProviderKind::Claude,
            "Logged out",
            None,
            "",
        )
        .unwrap();
        let account = snap
            .accounts
            .iter()
            .find(|a| a.label == "Logged out")
            .unwrap();
        let dir = PathBuf::from(&account.profile_dir);
        std::fs::write(
            dir.join(CLAUDE_CACHE),
            r#"{"five_hour":{"utilization":10}}"#,
        )
        .unwrap();
        // 같은 경로를 지정한 다른 제공자의 로그인 상태가 Claude 판정을 덮지 않는다.
        let auth = BTreeMap::from([
            (
                (ProviderKind::Claude, dir.clone()),
                krill_proto::account_login::AuthStatus {
                    logged_in: false,
                    identity: None,
                },
            ),
            (
                (ProviderKind::Codex, dir),
                krill_proto::account_login::AuthStatus {
                    logged_in: true,
                    identity: None,
                },
            ),
        ]);
        let snap = refresh_accounts_authenticated(&home, Some(&state), &auth);
        assert!(snap.switched.is_empty());
        assert_eq!(
            snap.statuses
                .iter()
                .find(|s| s.account_id == account.id)
                .unwrap()
                .status,
            AccountStatus::NeedsLogin
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn codex_http_401_marks_needs_login_and_clears_immediately_when_auth_json_changes() {
        let root =
            std::env::temp_dir().join(format!("krill-codex-401-relogin-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let home = root.join("home");
        let state = root.join("state");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&state).unwrap();

        let added = add_account(
            &home,
            Some(&state),
            ProviderKind::Codex,
            "Codex Profile #1",
            None,
            "",
        )
        .unwrap();
        let account = added
            .accounts
            .iter()
            .find(|a| a.id == "codex-codex-profile-1")
            .unwrap();
        let dir = PathBuf::from(&account.profile_dir);

        std::fs::write(
            dir.join("auth.json"),
            br#"{"tokens":{"access_token":"expired-token","account_id":"acc-401"}}"#,
        )
        .unwrap();
        crate::usage::direct::fail_for_tests(&home, ProviderKind::Codex, &dir);

        let auth = BTreeMap::from([(
            (ProviderKind::Codex, dir.clone()),
            krill_proto::account_login::AuthStatus {
                logged_in: true,
                identity: None,
            },
        )]);

        let snap = refresh_accounts_authenticated(&home, Some(&state), &auth);
        let first = snap.status_for("codex-codex-profile-1").unwrap();
        assert_eq!(first.status, AccountStatus::NeedsLogin, "{first:?}");
        assert!(
            first
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("HTTP 401")),
            "{first:?}"
        );
        assert_eq!(
            snap.connection_for("codex-codex-profile-1"),
            krill_proto::usage::ConnectionStatus::NeedsLogin
        );

        std::fs::write(
            dir.join("auth.json"),
            br#"{"tokens":{"access_token":"fresh-token","account_id":"acc-401"}}"#,
        )
        .unwrap();
        std::fs::write(dir.join(".krill-login-completed"), b"").unwrap();

        let snap2 = refresh_accounts_authenticated(&home, Some(&state), &auth);
        let second = snap2.status_for("codex-codex-profile-1").unwrap();
        assert_ne!(second.status, AccountStatus::NeedsLogin, "{second:?}");
        assert!(second.detail.is_none(), "{second:?}");
        assert_ne!(
            snap2.connection_for("codex-codex-profile-1"),
            krill_proto::usage::ConnectionStatus::NeedsLogin
        );

        crate::usage::direct::evict_profile(&home, ProviderKind::Codex, &dir);
        std::fs::remove_dir_all(&root).ok();
    }
}

/// 대표 사용량(`UsageRequest::Get` 응답용): 활성 Claude 계정 우선, 비었으면 활성 Codex 계정.
pub fn primary_snapshot(home: &Path, state_dir: Option<&Path>) -> Snapshot {
    let snap = refresh_accounts(home, state_dir);
    let claude = snap
        .accounts
        .iter()
        .find(|a| a.provider == ProviderKind::Claude && a.active && !a.usage.is_empty());
    let codex = snap
        .accounts
        .iter()
        .find(|a| a.provider == ProviderKind::Codex && a.active && !a.usage.is_empty());
    claude
        .or(codex)
        .or_else(|| snap.accounts.iter().find(|a| !a.usage.is_empty()))
        .map(|a| a.usage.clone())
        .unwrap_or_default()
}

/// 원클릭 수동 계정 전환(MK-108).
pub fn switch_account(
    home: &Path,
    state_dir: Option<&Path>,
    provider: ProviderKind,
    account_id: &str,
) -> io::Result<AccountsSnapshot> {
    if provider == ProviderKind::Antigravity
        && agy_native::vault_has_account(home, state_dir, account_id)
    {
        agy_native::handle_op(
            home,
            state_dir,
            &krill_proto::usage::AntigravityAccountOp::Select {
                account_id: account_id.to_owned(),
            },
        )
        .map_err(io::Error::other)?;
        clear_rate_limited(provider, account_id);
        return Ok(refresh_accounts(home, state_dir));
    }
    if provider == ProviderKind::Codex {
        codex_home::migrate_for_switch(home, state_dir, account_id)?;
    }
    let snap = refresh_accounts(home, state_dir);
    let Some(target) = snap
        .accounts
        .iter()
        .find(|a| a.provider == provider && a.id == account_id)
    else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("account not found: {account_id}"),
        ));
    };
    // OWE-696: 폴더 없는 계정(Orca 감지 등)을 활성으로 두면 실행은 호스트로 떠서 표시와 갈라진다.
    if !runnable(target) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("account has no krill profile dir: {account_id}"),
        ));
    }
    {
        let _guard = lock(&SAVE_LOCK);
        let mut file = load_writable(home, state_dir)?;
        file.active
            .insert(provider.as_str().to_owned(), account_id.to_owned());
        save_inner(home, state_dir, &file)?;
        // 사용자가 한도 계정을 직접 고르면 이전 한도 기록을 `SAVE_LOCK` 안에서 함께 지운다.
        clear_rate_limited(provider, account_id);
    }
    agy_native::sync_active_from_disk(home, state_dir);

    Ok(refresh_accounts(home, state_dir))
}

pub(crate) fn redacted_account_id(account_id: &str) -> String {
    use sha2::{Digest as _, Sha256};
    crate::mobile::devices::hex(&Sha256::digest(account_id.as_bytes()))
        .chars()
        .take(12)
        .collect()
}

/// 리셋 크레딧 1개를 소진해 해당 계정의 사용량 창을 초기화한다. Codex(banked reset)와
/// Claude(주간 세션 리셋·프로모션 grant)를 지원한다. 소진 성공(`Reset`·`AlreadyRedeemed`)에는
/// 로컬 한도 기록을 지우고, 소진 전 캐시를 버린 뒤 스냅샷을 새로고침한다.
/// 네트워크·자격증명 실패는 `Err`다(호출자가 자동 재시도하지 않는다: 멱등 키가 호출마다 새 값이라
/// 재시도가 새 소진이 된다. 타임아웃은 크레딧부터 다시 확인한다).
pub fn consume_reset_credit(
    home: &Path,
    state_dir: Option<&Path>,
    provider: ProviderKind,
    account_id: &str,
) -> Result<(AccountsSnapshot, ResetConsumeOutcome, u64), krill_proto::usage::ResetConsumeError> {
    use krill_proto::usage::ResetConsumeError;
    if provider != ProviderKind::Codex && provider != ProviderKind::Claude {
        return Err(ResetConsumeError::InvalidTarget);
    }
    let snap = refresh_accounts(home, state_dir);
    let Some(target) = snap
        .accounts
        .iter()
        .find(|a| a.provider == provider && a.id == account_id)
    else {
        return Err(ResetConsumeError::AccountNotFound);
    };
    if !runnable(target) {
        return Err(ResetConsumeError::InvalidTarget);
    }
    let dir = PathBuf::from(&target.profile_dir);
    let outcome_windows = if provider == ProviderKind::Codex {
        super::direct::consume_reset_credit(provider, &dir, target.host_default, home, state_dir)
    } else {
        consume_claude_reset(home, state_dir, &dir, target.host_default)
    };
    let (outcome, windows) = match outcome_windows {
        Ok(res) => res,
        Err(err) => {
            if err == ResetConsumeError::TimedOut {
                super::direct::evict_profile(home, provider, &dir);
                super::direct::refresh_on_request(home, state_dir);
            }
            return Err(err);
        }
    };
    if matches!(
        outcome,
        ResetConsumeOutcome::Reset | ResetConsumeOutcome::AlreadyRedeemed
    ) {
        clear_rate_limited(provider, account_id);
    }
    super::direct::evict_profile(home, provider, &dir);
    Ok((refresh_accounts(home, state_dir), outcome, windows))
}

fn consume_claude_reset(
    home: &Path,
    state_dir: Option<&Path>,
    dir: &Path,
    host: bool,
) -> Result<(ResetConsumeOutcome, u64), krill_proto::usage::ResetConsumeError> {
    super::direct::consume_claude_reset_credit(dir, host, home, state_dir)
}

/// 새 계정 프로필 등록(MK-107). `profile_dir`이 비어 있으면 기본 프로필 경로를 자동 생성한다.
pub fn add_account(
    home: &Path,
    state_dir: Option<&Path>,
    provider: ProviderKind,
    label: &str,
    email: Option<String>,
    profile_dir: &str,
) -> io::Result<AccountsSnapshot> {
    let clean_label = label.trim();
    if clean_label.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "account label cannot be empty",
        ));
    }
    // K-09: id 결정·디렉터리 생성·파일 저장을 같은 잠금 안에서 한다.
    let resolved = {
        let _guard = lock(&SAVE_LOCK);
        let file = load_writable(home, state_dir)?;
        // K-04: 비ASCII 라벨 충돌 시 접미사 id·디렉터리로 새 계정을 만든다(기존 id 유지).
        let (id, slug) = unique_id_and_slug(&file, provider, clean_label);
        let mut file = file;
        let resolved_dir = if profile_dir.trim().is_empty() {
            file.accounts.iter().find(|a| a.id == id).map_or_else(
                || {
                    Ok(krill_proto::usage::profiles::default_profile_dir(
                        home, provider, &slug,
                    ))
                },
                |existing| {
                    let current = PathBuf::from(&existing.profile_dir);
                    if provider == ProviderKind::Codex {
                        krill_proto::usage::profiles::try_migrate_long_codex_profile(
                            home, &slug, &current,
                        )
                    } else {
                        Ok(current)
                    }
                },
            )?
        } else if let Some(stripped) = profile_dir.trim().strip_prefix("~/") {
            home.join(stripped)
        } else {
            PathBuf::from(profile_dir.trim())
        };

        std::fs::create_dir_all(&resolved_dir)?;
        let resolved_dir = if provider == ProviderKind::Codex {
            codex_home::prepare(home, &resolved_dir)?
        } else {
            resolved_dir
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&resolved_dir, std::fs::Permissions::from_mode(0o700)).ok();
        }

        let stored = StoredAccount {
            id: id.clone(),
            provider: provider.as_str().to_owned(),
            label: clean_label.to_owned(),
            email: email.filter(|e| !e.trim().is_empty()),
            profile_dir: resolved_dir.display().to_string(),
        };
        unhide_stored_orca_markers(home, &mut file, &stored);
        if let Some(existing) = file.accounts.iter_mut().find(|a| a.id == id) {
            *existing = stored;
        } else {
            file.accounts.push(stored);
        }
        save_inner(home, state_dir, &file)?;
        resolved_dir
    };
    agy_native::sync_active_from_disk(home, state_dir);
    // OWE-699: 켜져 있으면 추가 직후 프로비저닝한다(실패는 경고만). 잠금 밖에서 프로필 폴더만 쓴다.
    if let Some(dir) = resolved.to_str() {
        super::provision::provision_if_enabled(home, state_dir, provider, dir);
    }
    Ok(refresh_accounts(home, state_dir))
}

/// 등록한 계정 삭제(MK-107). 호스트 기본 계정은 삭제할 수 없다.
pub fn remove_account(
    home: &Path,
    state_dir: Option<&Path>,
    provider: ProviderKind,
    account_id: &str,
) -> io::Result<AccountsSnapshot> {
    if provider == ProviderKind::Antigravity
        && agy_native::vault_has_account(home, state_dir, account_id)
    {
        agy_native::handle_op(
            home,
            state_dir,
            &krill_proto::usage::AntigravityAccountOp::Remove {
                account_id: account_id.to_owned(),
            },
        )
        .map_err(|msg| io::Error::new(io::ErrorKind::InvalidInput, msg))?;
        return Ok(refresh_accounts(home, state_dir));
    }
    if account_id == host_default_id(provider) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cannot remove host default account",
        ));
    }
    // K-09: 로드-수정-저장을 잠금 안에서 한다.
    {
        let _guard = lock(&SAVE_LOCK);
        let mut file = load_writable(home, state_dir)?;
        let Some(idx) = file
            .accounts
            .iter()
            .position(|a| a.id == account_id && a.provider == provider.as_str())
        else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("account not found: {account_id}"),
            ));
        };
        let removed = file.accounts.remove(idx);
        hide_removed_orca_markers(home, &mut file, &removed);
        if file.active.get(provider.as_str()).map(String::as_str) == Some(account_id) {
            file.active.remove(provider.as_str());
        }
        save_inner(home, state_dir, &file)?;
    }
    agy_native::sync_active_from_disk(home, state_dir);
    Ok(refresh_accounts(home, state_dir))
}

/// 라벨·이메일만 바꾼다. id·프로필 디렉터리·활성·규칙은 그대로다(OWE-705).
pub fn rename_account(
    home: &Path,
    state_dir: Option<&Path>,
    provider: ProviderKind,
    account_id: &str,
    label: &str,
    email: Option<String>,
) -> io::Result<AccountsSnapshot> {
    let clean = label.trim();
    if clean.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "account label cannot be empty",
        ));
    }
    {
        let _guard = lock(&SAVE_LOCK);
        let mut file = load_writable(home, state_dir)?;
        let account = file
            .accounts
            .iter_mut()
            .find(|a| a.id == account_id && a.provider == provider.as_str())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("account not found: {account_id}"),
                )
            })?;
        clean.clone_into(&mut account.label);
        if let Some(email) = email {
            let email = email.trim();
            account.email = (!email.is_empty()).then(|| email.to_owned());
        }
        save_inner(home, state_dir, &file)?;
    }
    agy_native::sync_active_from_disk(home, state_dir);
    Ok(refresh_accounts(home, state_dir))
}

/// 등록을 지우고 Krill 관리 프로필 폴더를 휴지통으로 옮긴다(OWE-704). `in_use`(세션이 실행에 쓴
/// 프로필 폴더)에 있으면 `EBUSY`로 거부한다. 관리 루트 밖 폴더는 등록만 지운다. 휴지통 이동이 실패하면
/// 등록은 이미 지워졌으므로 폴더는 고아로 남아 [`purge_orphan_profiles`]가 다시 정리한다.
pub fn delete_account(
    home: &Path,
    state_dir: Option<&Path>,
    provider: ProviderKind,
    account_id: &str,
    in_use: &[PathBuf],
) -> io::Result<AccountsSnapshot> {
    if provider == ProviderKind::Antigravity
        && agy_native::vault_has_account(home, state_dir, account_id)
    {
        agy_native::handle_op(
            home,
            state_dir,
            &krill_proto::usage::AntigravityAccountOp::Remove {
                account_id: account_id.to_owned(),
            },
        )
        .map_err(|msg| io::Error::new(io::ErrorKind::InvalidInput, msg))?;
        return Ok(refresh_accounts(home, state_dir));
    }
    if account_id == host_default_id(provider) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cannot remove host default account",
        ));
    }
    let dir = {
        let _guard = lock(&SAVE_LOCK);
        let mut file = load_writable(home, state_dir)?;
        if let Some(idx) = file
            .accounts
            .iter()
            .position(|a| a.id == account_id && a.provider == provider.as_str())
        {
            let removed = file.accounts.remove(idx);
            let dir = PathBuf::from(&removed.profile_dir);
            if profile_in_use(&dir, in_use) {
                return Err(io::Error::from_raw_os_error(libc::EBUSY));
            }
            hide_removed_orca_markers(home, &mut file, &removed);
            if file.active.get(provider.as_str()).map(String::as_str) == Some(account_id) {
                file.active.remove(provider.as_str());
            }
            save_inner(home, state_dir, &file)?;
            Some(dir)
        } else if provider == ProviderKind::Claude && is_orca_detected(account_id) {
            // Orca 감지 계정 삭제 = Krill 목록에서 숨김. Orca 프로필·캐시는 Orca 소유라 지우지 않는다.
            if !file.hidden_accounts.iter().any(|id| id == account_id) {
                file.hidden_accounts.push(account_id.to_owned());
            }
            if file.active.get(provider.as_str()).map(String::as_str) == Some(account_id) {
                file.active.remove(provider.as_str());
            }
            save_inner(home, state_dir, &file)?;
            None
        } else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("account not found: {account_id}"),
            ));
        }
    };
    agy_native::sync_active_from_disk(home, state_dir);
    if let Some(dir) = dir
        && krill_proto::usage::profiles::is_managed(home, &dir)
        && let Err(e) = krill_proto::usage::profiles::move_to_trash(home, &dir)
    {
        tracing::warn!(kind = ?e.kind(), errno = e.raw_os_error(), "account profile left as orphan");
    }
    Ok(refresh_accounts(home, state_dir))
}

fn is_orca_detected(account_id: &str) -> bool {
    account_id.starts_with("claude-orca-")
}

// 세션이 같은 폴더를 symlink·정규화된 경로로 기록했어도 보호한다.
fn profile_in_use(dir: &Path, in_use: &[PathBuf]) -> bool {
    let resolved = dir.canonicalize().ok();
    in_use.iter().any(|other| {
        other == dir
            || resolved
                .as_ref()
                .is_some_and(|path| other.canonicalize().is_ok_and(|other| other == *path))
    })
}

/// 등록되지 않은 Krill 관리 프로필 폴더(OWE-704). `in_use` 폴더는 빼지 않는다(목록에는 보이되 정리에서 건너뜀).
pub fn orphan_profiles(home: &Path, state_dir: Option<&Path>) -> Vec<OrphanProfile> {
    let keep: Vec<PathBuf> = load_file(home, state_dir)
        .accounts
        .iter()
        .map(|a| PathBuf::from(&a.profile_dir))
        .collect();
    krill_proto::usage::profiles::orphans(home, &keep)
}

/// 고아 프로필 폴더를 휴지통으로 옮기고 남은 목록을 돌려준다. 세션이 쓰는 폴더는 건너뛴다.
/// 계정 추가가 같은 폴더를 만드는 중에 옮기지 않도록 `SAVE_LOCK` 안에서 한다.
pub fn purge_orphan_profiles(
    home: &Path,
    state_dir: Option<&Path>,
    in_use: &[PathBuf],
) -> io::Result<Vec<OrphanProfile>> {
    let _guard = lock(&SAVE_LOCK);
    let registered: Vec<PathBuf> = load_writable(home, state_dir)?
        .accounts
        .iter()
        .map(|a| PathBuf::from(&a.profile_dir))
        .collect();
    let keep: Vec<PathBuf> = registered.iter().chain(in_use).cloned().collect();
    for orphan in krill_proto::usage::profiles::orphans(home, &keep) {
        if profile_in_use(Path::new(&orphan.dir), in_use) {
            continue;
        }
        if let Err(e) = krill_proto::usage::profiles::move_to_trash(home, Path::new(&orphan.dir)) {
            tracing::warn!(kind = ?e.kind(), errno = e.raw_os_error(), "orphan profile not moved");
        }
    }
    Ok(krill_proto::usage::profiles::orphans(home, &registered))
}

/// 에이전트 실행(`krilld::agent::launch_in`·`resume_in`) 시 활성 계정의 격리 프로필 환경 변수를 돌려준다.
/// `accounts.toml`에 비-기본 활성 계정이 지정되어 있을 때만 `Some((env_key, profile_dir))`을 반환해
/// 기존 기본 실행 테스트와 충돌하지 않게 한다.
pub fn active_profile_env(
    home: &Path,
    state_dir: Option<&Path>,
    program: &str,
) -> Option<(&'static str, String)> {
    let (provider, active) = active_account_info(home, state_dir, program)?;
    Some((provider.env_var(), active.profile_dir))
}

/// 에이전트 실행 시 비-기본 활성 계정의 `(ProviderKind, AccountInfo)`를 돌려준다.
pub fn active_account_info(
    home: &Path,
    state_dir: Option<&Path>,
    program: &str,
) -> Option<(ProviderKind, AccountInfo)> {
    let name = Path::new(program).file_name()?.to_str()?;
    let provider = ProviderKind::parse(name)?;
    if !has_configured_accounts(home, state_dir) {
        return None;
    }
    let snap = refresh_accounts(home, state_dir);
    let active = snap
        .accounts
        .into_iter()
        .find(|a| a.provider == provider && a.active && !a.host_default && runnable(a))?;
    Some((provider, active))
}

/// 로그인 셸 시작(`krilld::agent::login_in`) 시 모든 프로바이더의 비-기본 활성 계정을 한 번의 스냅샷으로 조회한다.
pub fn active_accounts(home: &Path, state_dir: Option<&Path>) -> Vec<(ProviderKind, AccountInfo)> {
    if !has_configured_accounts(home, state_dir) {
        return Vec::new();
    }
    refresh_accounts(home, state_dir)
        .accounts
        .into_iter()
        .filter(|a| a.active && !a.host_default && runnable(a))
        .map(|a| (a.provider, a))
        .collect()
}

fn has_configured_accounts(home: &Path, state_dir: Option<&Path>) -> bool {
    config_path(home, state_dir).exists()
        && load_file_result(home, state_dir).is_ok_and(|file| !file.accounts.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_profile_usage_parses_usage_cache_json_and_antigravity_envelope() {
        let dir = std::env::temp_dir().join(format!("mk-usage-cache-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("usage_cache.json"),
            r#"{"five_hour":{"utilization":42,"resets_at":"2026-10-16T12:00:00Z"},"seven_day":{"utilization":67,"resets_at":"2026-10-20T00:00:00Z"}}"#,
        )
        .unwrap();

        for provider in [
            ProviderKind::Antigravity,
            ProviderKind::OpenCode,
            ProviderKind::Claude,
            ProviderKind::Codex,
        ] {
            let pu = read_profile_usage(&dir, provider, &dir, "test-profile", None, false);
            assert!(!pu.stale);
            assert!(pu.error.is_none());
            assert!(pu.updated_at.is_some());
            assert_eq!(pu.usage.five_hour.as_ref().map(|w| w.percent), Some(42));
            assert_eq!(pu.usage.seven_day.as_ref().map(|w| w.percent), Some(67));
        }

        // Antigravity native `agy -p /usage --output-format json` envelope
        let agy_dir = dir.join("agy-profile");
        std::fs::create_dir_all(&agy_dir).unwrap();
        std::fs::write(
            agy_dir.join("usage.json"),
            r#"{
              "status": "SUCCESS",
              "command": {
                "name": "usage",
                "data": {
                  "groups": [
                    {
                      "name": "Gemini Models",
                      "buckets": [
                        {"id": "g-5h", "window": "5h", "remaining_fraction": 0.65, "reset_time": "2026-10-16T15:00:00Z"},
                        {"id": "g-wk", "window": "weekly", "remaining_fraction": 0.20, "reset_time": "2026-10-22T00:00:00Z"},
                        {"id": "g-dis", "window": "5h", "remaining_fraction": 0.0, "disabled": true}
                      ]
                    }
                  ]
                }
              }
            }"#,
        )
        .unwrap();
        let pu = read_profile_usage(
            &dir,
            ProviderKind::Antigravity,
            &agy_dir,
            "agy-profile",
            None,
            false,
        );
        assert!(!pu.stale);
        assert!(pu.error.is_none());
        assert!(pu.updated_at.is_some());
        assert_eq!(pu.usage.five_hour.as_ref().map(|w| w.percent), Some(35));
        assert_eq!(pu.usage.seven_day.as_ref().map(|w| w.percent), Some(80));
        assert!(pu.usage.warn());

        std::fs::remove_dir_all(&dir).ok();
    }
}

#[cfg(test)]
#[test]
fn consume_reset_credit_rejects_without_network() {
    use krill_proto::usage::ResetConsumeError;
    let root = std::env::temp_dir().join(format!("reset-credit-{}", std::process::id()));
    std::fs::remove_dir_all(&root).ok();
    let home = root.join("home");
    let state = root.join("state");
    let profile = home.join("codex-a");
    std::fs::create_dir_all(&profile).unwrap();
    assert_eq!(
        consume_reset_credit(&home, Some(&state), ProviderKind::Antigravity, "x").unwrap_err(),
        ResetConsumeError::InvalidTarget
    );
    for provider in [ProviderKind::Codex, ProviderKind::Claude] {
        assert_eq!(
            consume_reset_credit(&home, Some(&state), provider, "missing").unwrap_err(),
            ResetConsumeError::AccountNotFound
        );
    }
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(
        state.join("accounts.toml"),
        format!(
            "[[accounts]]\nid = 'codex-a'\nprovider = 'codex'\nlabel = 'a'\nprofile_dir = '{}'\n",
            profile.display()
        ),
    )
    .unwrap();
    assert_eq!(
        consume_reset_credit(&home, Some(&state), ProviderKind::Codex, "codex-a").unwrap_err(),
        ResetConsumeError::AuthRequired
    );
    std::fs::write(
        state.join("accounts.toml"),
        format!(
            "[[accounts]]\nid = 'claude-a'\nprovider = 'claude'\nlabel = 'a'\nprofile_dir = '{}'\n",
            profile.display()
        ),
    )
    .unwrap();
    assert_eq!(
        consume_reset_credit(&home, Some(&state), ProviderKind::Claude, "claude-a").unwrap_err(),
        ResetConsumeError::AuthRequired
    );
    std::fs::remove_dir_all(&root).ok();
}

#[cfg(test)]
#[test]
fn as12_daemon_accounts_save_preserves_future_fields() {
    let dir = std::env::temp_dir().join(format!("as12-daemon-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = config_path(&dir, Some(&dir));
    let raw = "# future writer\nfuture = 'root'\n[[accounts]]\nid = 'one'\nprovider = 'claude'\nlabel = 'old'\nprofile_dir = '/tmp/one'\nfuture = 'nested'\n[auto_switch]\nfuture = 'policy'\n";
    std::fs::write(&path, raw).unwrap();
    let mut file = load_file_result(&dir, Some(&dir)).unwrap();
    file.accounts[0].label = "edited".into();
    save_file(&dir, Some(&dir), &file).unwrap();
    let body = std::fs::read_to_string(&path).unwrap();
    let value: toml::Value = toml::from_str(&body).unwrap();
    assert!(body.contains("# future writer"));
    assert_eq!(value["future"].as_str(), Some("root"));
    assert_eq!(value["accounts"][0]["future"].as_str(), Some("nested"));
    assert_eq!(value["auto_switch"]["future"].as_str(), Some("policy"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(test)]
mod policy_regressions {
    use super::*;

    #[test]
    fn old_rate_limit_expires_without_new_hook() {
        let root = std::env::temp_dir().join(format!("owe712-expiry-{}", std::process::id()));
        let home = root.join("home");
        let state = root.join("state");
        let profile = home.join("backup");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        let mut file = AccountsFile::default();
        file.accounts.push(StoredAccount {
            id: "claude-expiry-regression".into(),
            provider: "claude".into(),
            label: "Expiry".into(),
            email: None,
            profile_dir: profile.display().to_string(),
        });
        save_file(&home, Some(&state), &file).unwrap();
        std::fs::write(
            profile.join(CLAUDE_CACHE),
            r#"{"five_hour":{"utilization":15}}"#,
        )
        .unwrap();
        lock(&RATE_LIMITED).insert(("claude".into(), "claude-expiry-regression".into()), 0);
        let snap = refresh_accounts(&home, Some(&state));
        clear_rate_limited(ProviderKind::Claude, "claude-expiry-regression");
        assert_eq!(
            snap.status_for("claude-expiry-regression").unwrap().status,
            AccountStatus::Ok
        );
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn legacy_auto_switch_keys_in_accounts_toml_load_and_save_without_switching() {
        let root = std::env::temp_dir().join(format!("legacy-autoswitch-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let home = root.join("home");
        let state = root.join("state");
        let host_dir = home.join(".claude");
        let backup_dir = home.join("claude-backup");
        std::fs::create_dir_all(&host_dir).unwrap();
        std::fs::create_dir_all(&backup_dir).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(
            host_dir.join(CLAUDE_CACHE),
            r#"{"five_hour":{"utilization":100}}"#,
        )
        .unwrap();
        std::fs::write(
            backup_dir.join(CLAUDE_CACHE),
            r#"{"five_hour":{"utilization":5}}"#,
        )
        .unwrap();
        let raw = format!(
            "[auto_switch]\nenabled = true\nthreshold_percent = 70\nswitch_on_rate_limit = true\n\n[[auto_switch.rules]]\nprovider = 'Claude'\nfrom_account_id = 'claude-host'\nenabled = true\nthreshold_percent = 50\nmetric = 'five_hour'\ntarget_account_id = 'claude-backup'\n\n[advanced_policy]\npredict_exhaustion = true\nprefer_soonest_reset = true\ncooldown_secs = 300\n\n[active]\nclaude = 'claude-host'\n\n[[accounts]]\nid = 'claude-backup'\nprovider = 'claude'\nlabel = 'Backup'\nprofile_dir = '{}'\n",
            backup_dir.display()
        );
        let path = config_path(&home, Some(&state));
        std::fs::write(&path, raw).unwrap();

        let loaded = load_file_result(&home, Some(&state)).unwrap();
        assert_eq!(loaded.accounts.len(), 1);
        assert_eq!(
            loaded.active.get("claude").map(String::as_str),
            Some("claude-host")
        );

        record_rate_limited(ProviderKind::Claude, "claude-host");
        let snap = refresh_accounts(&home, Some(&state));
        clear_rate_limited(ProviderKind::Claude, "claude-host");
        assert!(snap.switched.is_empty());
        assert!(!snap.auto_switch.enabled);
        assert!(snap.auto_switch.rules.is_empty());
        assert!(
            snap.accounts
                .iter()
                .any(|a| a.id == "claude-host" && a.active)
        );

        // Manual switch and rename save cleanly without deserialization or roundtrip errors.
        let switched =
            switch_account(&home, Some(&state), ProviderKind::Claude, "claude-backup").unwrap();
        assert!(
            switched
                .accounts
                .iter()
                .any(|a| a.id == "claude-backup" && a.active)
        );
        let renamed = rename_account(
            &home,
            Some(&state),
            ProviderKind::Claude,
            "claude-backup",
            "Backup Renamed",
            None,
        )
        .unwrap();
        assert!(
            renamed
                .accounts
                .iter()
                .any(|a| a.id == "claude-backup" && a.label == "Backup Renamed")
        );
        std::fs::remove_dir_all(root).ok();
    }
}

#[cfg(test)]
mod provisioning_regressions {
    use super::*;

    #[test]
    fn provisioning_toggle_preserves_other_and_unknown_fields() {
        let root = std::env::temp_dir().join(format!("owe722-preserve-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let path = config_path(&root, Some(&root));
        let raw = "# future writer\nfuture = 'root'\ndirect_usage = false\n[[accounts]]\nid = 'one'\nprovider = 'claude'\nlabel = 'unchanged'\nprofile_dir = '/tmp/one'\nfuture = 'nested'\n[auto_switch]\nenabled = false\nthreshold_percent = 77\nfuture = 'policy'\n[active]\nclaude = 'one'\n[advanced_policy]\npredict_exhaustion = true\n";
        std::fs::write(&path, raw).unwrap();
        let before: toml::Value = toml::from_str(raw).unwrap();
        // 키가 없으면 이미 켜짐이라, 끈 뒤 다시 켜는 순서로 두 값이 모두 파일에 적히는지 본다.
        for enabled in [false, true] {
            assert_eq!(
                set_provisioning(&root, Some(&root), enabled).unwrap(),
                enabled
            );
            assert_eq!(provisioning(&root, Some(&root)).unwrap(), enabled);
            let body = std::fs::read_to_string(&path).unwrap();
            let after: toml::Value = toml::from_str(&body).unwrap();
            assert!(body.contains("# future writer"));
            assert_eq!(after["provisioning"].as_bool(), Some(enabled));
            for key in [
                "future",
                "accounts",
                "active",
                "auto_switch",
                "advanced_policy",
                "direct_usage",
            ] {
                // 이미 알려진 기본 필드는 저장 때 채워질 수 있다. 입력에 있던 값만 비교한다.
                if let Some(table) = before[key].as_table() {
                    for (field, value) in table {
                        assert_eq!(&after[key][field], value);
                    }
                } else if let Some(accounts) = before[key].as_array() {
                    for (index, account) in accounts.iter().enumerate() {
                        for (field, value) in account.as_table().unwrap() {
                            assert_eq!(&after[key][index][field], value);
                        }
                    }
                } else {
                    assert_eq!(after[key], before[key]);
                }
            }
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn provisioning_default_status_is_read_only_and_corruption_is_preserved() {
        let root = std::env::temp_dir().join(format!("owe722-corrupt-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let path = config_path(&root, Some(&root));
        assert!(
            provisioning(&root, Some(&root)).unwrap(),
            "파일 없음 = 켜짐"
        );
        assert!(!path.exists());
        let raw = "provisioning = [broken";
        std::fs::write(&path, raw).unwrap();
        assert!(provisioning(&root, Some(&root)).is_err());
        assert!(set_provisioning(&root, Some(&root), true).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
        std::fs::remove_dir_all(root).unwrap();
    }
}

/// 프로비저닝 opt-in만 바꾼다. 기존 계정·정책·미지 필드는 보존한다(OWE-722).
/// 설정 변경 자체는 프로필을 건드리지 않으며, 다음 계정 추가·실행 때 적용된다.
pub fn set_provisioning(home: &Path, state_dir: Option<&Path>, enabled: bool) -> io::Result<bool> {
    let _guard = lock(&SAVE_LOCK);
    let mut file = load_writable(home, state_dir)?;
    file.provisioning = enabled;
    save_inner(home, state_dir, &file)?;
    Ok(file.provisioning)
}

/// 파일 없음은 기본 켜짐으로 읽는다. 손상된 설정은 오류로 돌려주며 쓰지 않는다.
pub fn provisioning(home: &Path, state_dir: Option<&Path>) -> io::Result<bool> {
    let _guard = lock(&SAVE_LOCK);
    Ok(load_writable(home, state_dir)?.provisioning)
}

#[cfg(test)]
#[cfg(unix)]
mod removal_alias_tests {
    use super::*;

    #[test]
    fn removal_and_orphan_cleanup_preserve_in_use_profile_alias() {
        let home = std::env::temp_dir().join(format!("owe704-alias-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let state = home.join("state");
        let snap =
            add_account(&home, Some(&state), ProviderKind::Claude, "Work", None, "").unwrap();
        let account = snap.accounts.iter().find(|a| a.label == "Work").unwrap();
        let profile = PathBuf::from(&account.profile_dir);
        std::fs::write(profile.join("partial-login"), b"fake data").unwrap();
        let alias = home.join("running-profile");
        std::os::unix::fs::symlink(&profile, &alias).unwrap();
        let before = std::fs::read(config_path(&home, Some(&state))).unwrap();

        let result = delete_account(
            &home,
            Some(&state),
            ProviderKind::Claude,
            &account.id,
            std::slice::from_ref(&alias),
        );
        assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EBUSY));
        assert_eq!(
            std::fs::read(config_path(&home, Some(&state))).unwrap(),
            before
        );
        assert!(profile.join("partial-login").is_file());

        remove_account(&home, Some(&state), ProviderKind::Claude, &account.id).unwrap();
        let left =
            purge_orphan_profiles(&home, Some(&state), std::slice::from_ref(&alias)).unwrap();
        assert_eq!(left.len(), 1);
        assert!(alias.join("partial-login").is_file());
        assert!(!home.join(".Trash").exists());
        assert!(
            purge_orphan_profiles(&home, Some(&state), &[])
                .unwrap()
                .is_empty()
        );
        assert!(
            home.join(".Trash/krill-claude-work/partial-login")
                .is_file()
        );
        std::fs::remove_dir_all(home).unwrap();
    }
}

#[cfg(test)]
mod orca_identity_regressions {
    use super::*;

    #[test]
    fn removal_hides_cache_aliases_and_reregistration_restores_them() {
        let home = std::env::temp_dir().join(format!("krill-orca-identity-{}", std::process::id()));
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        let uuid = "96f8c826-8b89-4470-a327-f4918efb8177";
        let raw = format!(
            r#"{{"accounts":[{{"id":"{uuid}","label":"Personal","email":"USER@example.com"}}]}}"#
        );
        std::fs::write(home.join(".claude").join(ORCA_CACHE), &raw).unwrap();
        let mut stored = StoredAccount {
            id: "claude-work".into(),
            provider: "claude".into(),
            label: "Work".into(),
            email: Some("user@example.com (Team)".into()),
            profile_dir: home
                .join("claude-profiles")
                .join(uuid)
                .join("home")
                .display()
                .to_string(),
        };
        let mut file = AccountsFile::default();
        hide_removed_orca_markers(&home, &mut file, &stored);
        let rows = parse_orca(&raw);
        assert!(orca_row_is_hidden(&file.hidden_accounts, 0, &rows[0]));
        // Cache refresh may assign a new UUID; the email marker must still hide it.
        let refreshed = parse_orca(&raw.replace(uuid, "432d5922-d39e-4df0-9255-6de3443b3df0"));
        assert!(orca_row_is_hidden(&file.hidden_accounts, 0, &refreshed[0]));
        let before = file.hidden_accounts.clone();
        stored.provider = "codex".into();
        unhide_stored_orca_markers(&home, &mut file, &stored);
        hide_removed_orca_markers(&home, &mut file, &stored);
        assert_eq!(file.hidden_accounts, before);
        stored.provider = "claude".into();
        unhide_stored_orca_markers(&home, &mut file, &stored);
        assert!(!orca_row_is_hidden(&file.hidden_accounts, 0, &rows[0]));
        assert!(!orca_row_is_hidden(&file.hidden_accounts, 0, &refreshed[0]));
        assert!(orca_uuid_from_profile_dir("/custom/claude-profiles/not-a-uuid/home").is_none());
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn active_accounts_fast_paths_empty_config_and_returns_configured_active_profiles() {
        let root = std::env::temp_dir().join(format!("mk-active-accounts-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let home = root.join("home");
        let state = root.join("state");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&state).unwrap();

        assert!(!has_configured_accounts(&home, Some(&state)));
        assert!(active_accounts(&home, Some(&state)).is_empty());

        std::fs::write(state.join("accounts.toml"), "accounts = []\n").unwrap();
        assert!(!has_configured_accounts(&home, Some(&state)));
        assert!(active_accounts(&home, Some(&state)).is_empty());

        let claude_dir = root.join("claude-work");
        let codex_dir = root.join("codex-work");
        std::fs::create_dir_all(&claude_dir).unwrap();
        std::fs::create_dir_all(&codex_dir).unwrap();
        let file = AccountsFile {
            active: BTreeMap::from([
                ("claude".to_owned(), "claude-work".to_owned()),
                ("codex".to_owned(), "codex-work".to_owned()),
            ]),
            accounts: vec![
                StoredAccount {
                    id: "claude-work".into(),
                    provider: "claude".into(),
                    label: "Work".into(),
                    email: None,
                    profile_dir: claude_dir.display().to_string(),
                },
                StoredAccount {
                    id: "codex-work".into(),
                    provider: "codex".into(),
                    label: "Work".into(),
                    email: None,
                    profile_dir: codex_dir.display().to_string(),
                },
            ],
            ..AccountsFile::default()
        };
        save_inner(&home, Some(&state), &file).unwrap();
        assert!(has_configured_accounts(&home, Some(&state)));
        let found = active_accounts(&home, Some(&state));
        assert_eq!(found.len(), 2);
        assert!(
            found
                .iter()
                .any(|(p, a)| *p == ProviderKind::Claude && a.id == "claude-work")
        );
        assert!(
            found
                .iter()
                .any(|(p, a)| *p == ProviderKind::Codex && a.id == "codex-work")
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn antigravity_isolated_profile_persists_discovered_email_and_keeps_it_when_logged_out() {
        let root =
            std::env::temp_dir().join(format!("krill-agy-email-persist-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let home = root.join("home");
        let state = root.join("state");
        std::fs::create_dir_all(&home).unwrap();
        let snap = add_account(
            &home,
            Some(&state),
            ProviderKind::Antigravity,
            "Antigravity Profile #1",
            None,
            "",
        )
        .unwrap();
        let acc = snap
            .accounts
            .iter()
            .find(|a| a.provider == ProviderKind::Antigravity && !a.host_default)
            .unwrap()
            .clone();
        let dir = PathBuf::from(&acc.profile_dir);
        let host_dir = host_default_dir(&home, ProviderKind::Antigravity);

        // 1. Live login probe discovers email and persists it to accounts.toml.
        let auth_in = BTreeMap::from([
            (
                (ProviderKind::Antigravity, dir.clone()),
                krill_proto::account_login::AuthStatus {
                    logged_in: true,
                    identity: Some(krill_proto::account_login::Identity {
                        email: "isolated@example.test".into(),
                        org_id: None,
                        org_name: None,
                    }),
                },
            ),
            (
                (ProviderKind::Antigravity, host_dir.clone()),
                krill_proto::account_login::AuthStatus {
                    logged_in: true,
                    identity: Some(krill_proto::account_login::Identity {
                        email: "host@example.test".into(),
                        org_id: None,
                        org_name: None,
                    }),
                },
            ),
        ]);
        let snap_in = refresh_accounts_authenticated(&home, Some(&state), &auth_in);
        let iso_in = snap_in.accounts.iter().find(|a| a.id == acc.id).unwrap();
        assert_eq!(iso_in.email.as_deref(), Some("isolated@example.test"));

        // Verify persisted on disk in accounts.toml (both email and promoted placeholder label).
        let file = load_file(&home, Some(&state));
        let stored = file.accounts.iter().find(|a| a.id == acc.id).unwrap();
        assert_eq!(stored.email.as_deref(), Some("isolated@example.test"));
        assert_eq!(stored.label, "isolated@example.test");
        assert_eq!(iso_in.label, "isolated@example.test");

        // 2. When logged out later, active email clears to None (no stale active identity),
        // while the promoted label in accounts.toml keeps the account identifiable instead of
        // falling back to "Antigravity Profile #1".
        let auth_out = BTreeMap::from([
            (
                (ProviderKind::Antigravity, dir),
                krill_proto::account_login::AuthStatus {
                    logged_in: false,
                    identity: None,
                },
            ),
            (
                (ProviderKind::Antigravity, host_dir),
                krill_proto::account_login::AuthStatus {
                    logged_in: false,
                    identity: None,
                },
            ),
        ]);
        let snap_out = refresh_accounts_authenticated(&home, Some(&state), &auth_out);
        let iso_out = snap_out.accounts.iter().find(|a| a.id == acc.id).unwrap();
        assert_eq!(iso_out.email, None);
        assert_eq!(iso_out.label, "isolated@example.test");
        let file_out = load_file(&home, Some(&state));
        let stored_out = file_out.accounts.iter().find(|a| a.id == acc.id).unwrap();
        assert_eq!(stored_out.email.as_deref(), Some("isolated@example.test"));
        let host_out = snap_out
            .accounts
            .iter()
            .find(|a| a.provider == ProviderKind::Antigravity && a.host_default)
            .unwrap();
        assert_eq!(host_out.email, None);

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn delete_registered_account_named_orca_removes_entry_and_trashes_dir() {
        let root = std::env::temp_dir().join(format!("dc42-orca-label-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let home = root.join("home");
        let state = root.join("state");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&state).unwrap();

        let added = add_account(
            &home,
            Some(&state),
            ProviderKind::Claude,
            "Orca Work",
            None,
            "",
        )
        .unwrap();
        let acc = added
            .accounts
            .iter()
            .find(|a| a.label == "Orca Work")
            .unwrap()
            .clone();
        assert_eq!(acc.id, "claude-orca-work");
        let dir = PathBuf::from(&acc.profile_dir);
        assert!(dir.is_dir());

        // Mismatched provider for unregistered claude-orca-* ID must return NotFound.
        let err = delete_account(
            &home,
            Some(&state),
            ProviderKind::Codex,
            "claude-orca-unregistered",
            &[],
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);

        let after =
            delete_account(&home, Some(&state), ProviderKind::Claude, &acc.id, &[]).unwrap();
        assert!(
            after.accounts.iter().all(|a| a.id != acc.id),
            "registered claude-orca-* account must actually be deleted"
        );
        assert!(!dir.exists(), "managed profile dir must be trashed");
        let refreshed = refresh_accounts(&home, Some(&state));
        assert!(refreshed.accounts.iter().all(|a| a.id != acc.id));
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn remove_account_requires_matching_provider() {
        let root =
            std::env::temp_dir().join(format!("dc51-remove-provider-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let home = root.join("home");
        let state = root.join("state");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&state).unwrap();

        add_account(&home, Some(&state), ProviderKind::Claude, "Work", None, "").unwrap();
        switch_account(&home, Some(&state), ProviderKind::Claude, "claude-work").unwrap();
        let err =
            remove_account(&home, Some(&state), ProviderKind::Codex, "claude-work").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        let file = load_file(&home, Some(&state));
        assert!(file.accounts.iter().any(|a| a.id == "claude-work"));
        assert_eq!(
            file.active.get("claude").map(String::as_str),
            Some("claude-work")
        );
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn orca_uuid_from_profile_dir_handles_windows_separators_and_trailing_slashes() {
        let uuid = "96f8c826-8b89-4470-a327-f4918efb8177";
        assert_eq!(
            orca_uuid_from_profile_dir(&format!(
                r"C:\Users\me\AppData\Roaming\orca\claude-profiles\{uuid}\home"
            )),
            Some(uuid)
        );
        assert_eq!(
            orca_uuid_from_profile_dir(&format!(r"C:\Users\me\orca\claude-accounts\{uuid}\auth\")),
            Some(uuid)
        );
        assert_eq!(
            orca_uuid_from_profile_dir(&format!("/tmp/orca/codex-accounts/{uuid}/home/")),
            Some(uuid)
        );
    }

    #[test]
    fn merge_registered_claude_with_orca_preserves_status_metadata_and_email() {
        let root = std::env::temp_dir().join(format!("dc50-orca-merge-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let home = root.join("home");
        let state = root.join("state");
        let profile = root.join("custom-profile");
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        std::fs::create_dir_all(&profile).unwrap();

        std::fs::write(
            home.join(".claude").join(ORCA_CACHE),
            r#"{"updated_at":1700000123,"accounts":[{"id":"432d5922-d39e-4df0-9255-6de3443b3df0","label":"Personal","email":"user@example.com","error":"재로그인","detail":"token 400"}]}"#,
        )
        .unwrap();

        let file = AccountsFile {
            accounts: vec![StoredAccount {
                id: "claude-org-user".into(),
                provider: "claude".into(),
                label: "user@example.com (Org)".into(),
                email: None,
                profile_dir: profile.display().to_string(),
            }],
            ..AccountsFile::default()
        };
        save_inner(&home, Some(&state), &file).unwrap();

        let snap = refresh_accounts(&home, Some(&state));
        let acc = snap
            .accounts
            .iter()
            .find(|a| a.id == "claude-org-user")
            .unwrap();
        assert_eq!(acc.email.as_deref(), Some("user@example.com"));
        let status = snap.status_for("claude-org-user").unwrap();
        assert_eq!(status.status, AccountStatus::NeedsLogin);
        assert_eq!(status.detail.as_deref(), Some("token 400"));
        assert_eq!(status.updated_at, Some(1_700_000_123));
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn manual_switch_clears_rate_limit_and_keeps_selection_on_refresh() {
        let root = std::env::temp_dir().join(format!("dc47-switch-rl-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let home = root.join("home");
        let state = root.join("state");
        let p1 = root.join("p1");
        let p2 = root.join("p2");
        std::fs::create_dir_all(&p1).unwrap();
        std::fs::create_dir_all(&p2).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(p1.join(CLAUDE_CACHE), r#"{"five_hour":{"utilization":90}}"#).unwrap();
        std::fs::write(p2.join(CLAUDE_CACHE), r#"{"five_hour":{"utilization":10}}"#).unwrap();
        let file = AccountsFile {
            active: BTreeMap::from([("claude".into(), "claude-dc47-b".into())]),
            accounts: vec![
                StoredAccount {
                    id: "claude-dc47-a".into(),
                    provider: "claude".into(),
                    label: "A".into(),
                    email: None,
                    profile_dir: p1.display().to_string(),
                },
                StoredAccount {
                    id: "claude-dc47-b".into(),
                    provider: "claude".into(),
                    label: "B".into(),
                    email: None,
                    profile_dir: p2.display().to_string(),
                },
            ],
            ..AccountsFile::default()
        };
        save_inner(&home, Some(&state), &file).unwrap();
        record_rate_limited(ProviderKind::Claude, "claude-dc47-a");

        let switched =
            switch_account(&home, Some(&state), ProviderKind::Claude, "claude-dc47-a").unwrap();
        assert!(
            switched
                .accounts
                .iter()
                .any(|a| a.id == "claude-dc47-a" && a.active)
        );
        assert!(
            !lock(&RATE_LIMITED).contains_key(&("claude".to_owned(), "claude-dc47-a".to_owned()))
        );
        let refreshed = refresh_accounts(&home, Some(&state));
        assert!(
            refreshed
                .accounts
                .iter()
                .any(|a| a.id == "claude-dc47-a" && a.active),
            "manual selection must hold on subsequent refresh after clearing rate limit"
        );
        clear_rate_limited(ProviderKind::Claude, "claude-dc47-a");
        std::fs::remove_dir_all(root).ok();
    }
}
