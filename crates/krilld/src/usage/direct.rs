//! OWE-719: 계정별 읽기 전용 직접 사용량. 토큰·응답 원문은 캐시·로그·IPC에 넣지 않는다.
//! Orca(MIT)의 rate-limits/claude-oauth-usage-request.ts, codex-backend-usage-client.ts,
//! claude-accounts/keychain.ts의 엔드포인트·저장소 규약을 참고한 독립 Rust 구현이다.
//! Copyright (c) 2026 Lovecast Inc., MIT License (Orca reference).

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use krill_proto::account_login::AuthStatus;
use krill_proto::usage::{ProviderKind, ResetConsumeError, ResetConsumeOutcome};
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

use super::{ProfileUsage, Usage, Window, accounts};
use crate::session::lock;

mod codex_reset;

type Key = (PathBuf, ProviderKind, PathBuf);
type Credentials = (Zeroizing<String>, Option<String>);
type StoredDigest = (Option<PathBuf>, Option<[u8; 32]>);
static CACHE: Mutex<BTreeMap<Key, (Instant, ProfileUsage)>> = Mutex::new(BTreeMap::new());
static PENDING: Mutex<BTreeSet<Key>> = Mutex::new(BTreeSet::new());
static CREDENTIAL_DIGESTS: Mutex<BTreeMap<Key, StoredDigest>> = Mutex::new(BTreeMap::new());
static AUTH_REJECTED: Mutex<BTreeSet<Key>> = Mutex::new(BTreeSet::new());
/// 실패·429 뒤 다음 조회 가능 시각과 연속 실패 수. 이 시각 전에는 같은 프로필을 다시 조회하지 않는다.
static RETRY: Mutex<BTreeMap<Key, Retry>> = Mutex::new(BTreeMap::new());
// 아래 값은 Orca(MIT) rate-limits/service/service-types.ts·usage-retry-after.ts를 따른다.
// 사용량 엔드포인트는 예산이 빡빡하고 사용량은 참고용이라, 촘촘히 조회하기보다 최근 값을 쓴다.
/// 주기 틱의 조회 간격.
const POLL_INTERVAL: Duration = Duration::from_mins(15);
/// `ListAccounts`·창 활성화 같은 자동 요청이 다시 조회하기 전 최소 간격.
const MIN_REFETCH: Duration = Duration::from_mins(5);
/// Claude 세션 statusline 값이 이보다 새로우면 자동 조회를 건너뛴다.
const LIVE_FRESH: Duration = MIN_REFETCH;
/// 이보다 오래된 정상 값은 버린다.
const CACHE_TTL: Duration = Duration::from_mins(30);
/// 실패 재시도 간격: 30초부터 실패마다 두 배, 15분 상한.
const FAILURE_RETRY: Duration = Duration::from_secs(30);
const MAX_FAILURE_RETRY: Duration = Duration::from_mins(15);
/// 영구 인증 오류(401/403/만료)는 자격증명 지문이 바뀔 때까지(또는 6시간) 대기해
/// 주기마다 `curl`·`/usr/bin/security`와 WARN 로그를 반복하지 않는다.
const AUTH_FAILURE_BACKOFF: Duration = Duration::from_hours(6);
/// macOS 로그인 키체인이 잠긴 동안은 WARN이나 오류 캐시 없이 조용히 미룬다.
const KEYCHAIN_LOCKED_DEFER: Duration = Duration::from_mins(5);
/// 429에 Retry-After가 없거나 못 읽을 때(HTTP-date·curl 7.84 미만) 기다리는 시간.
const RATE_LIMIT_RETRY: Duration = Duration::from_mins(5);
/// 손상된 Retry-After가 며칠씩 조회를 막지 않게 하는 상한. 429 동안 마지막 정상 값도 이만큼 유지한다.
const MAX_RATE_LIMIT_WAIT: Duration = Duration::from_hours(24);
const MAX_BYTES: u64 = 512 * 1024;
const DEFAULT_HTTP_TIMEOUT_SECS: &str = "10";
const CODEX_CONSUME_TIMEOUT_SECS: &str = "30";
const CLAUDE_CONSUME_TIMEOUT_SECS: &str = "15";

/// 소진 직후나 호스트 자격증명 교체 직후 스냅샷이 이전 수치를 내놓지 않게 해당 프로필 캐시만 버린다.
/// 다음 `refresh_on_request`가 백그라운드에서 다시 읽는다.
pub(crate) fn evict_profile(home: &Path, provider: ProviderKind, dir: &Path) {
    let key = (home.to_path_buf(), provider, dir.to_path_buf());
    lock(&CACHE).remove(&key);
    lock(&RETRY).remove(&key);
    lock(&CREDENTIAL_DIGESTS).remove(&key);
    lock(&AUTH_REJECTED).remove(&key);
    if provider == ProviderKind::Antigravity {
        agy::evict_profile(home, dir);
    }
    super::meters::evict_profile(home, provider, dir);
}

fn credential_digest(
    home: &Path,
    state: Option<&Path>,
    provider: ProviderKind,
    dir: &Path,
    host: bool,
) -> Option<[u8; 32]> {
    let cred = match provider {
        ProviderKind::Antigravity if host => read_file(&dir.join("antigravity-oauth-token")),
        ProviderKind::Antigravity => {
            read_file(&dir.join(".gemini/antigravity-cli/antigravity-oauth-token"))
        }
        ProviderKind::Codex => read_file(&dir.join("auth.json")),
        ProviderKind::Claude => read_file(&dir.join(".credentials.json"))
            .or_else(|| read_file(&dir.join("credentials.json"))),
        ProviderKind::OpenCode if host => read_file(&opencode_host_auth_path(home)),
        ProviderKind::OpenCode => read_file(&dir.join("data/opencode/auth.json")),
        ProviderKind::Gemini => return None,
    };
    let override_key = if provider == ProviderKind::OpenCode && host {
        opencode_go_override(home, state)
    } else {
        None
    };
    let login_ns = std::fs::symlink_metadata(dir.join(".krill-login-completed"))
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos());
    if cred.is_none() && override_key.is_none() && login_ns.is_none() {
        return None;
    }
    let mut hasher = Sha256::new();
    if let Some(bytes) = cred {
        hasher.update(b"cred\0");
        hasher.update(u64::try_from(bytes.len()).unwrap_or(u64::MAX).to_le_bytes());
        hasher.update(&bytes);
    }
    if let Some(key) = override_key {
        hasher.update(b"override\0");
        hasher.update(u64::try_from(key.len()).unwrap_or(u64::MAX).to_le_bytes());
        hasher.update(key.as_bytes());
    }
    if let Some(ns) = login_ns {
        hasher.update(b"login\0");
        hasher.update(ns.to_le_bytes());
    }
    Some(hasher.finalize().into())
}

fn evict_if_credentials_changed(
    home: &Path,
    state: Option<&Path>,
    provider: ProviderKind,
    dir: &Path,
    host: bool,
) {
    let key = (home.to_path_buf(), provider, dir.to_path_buf());
    let recorded = lock(&CREDENTIAL_DIGESTS).get(&key).cloned();
    if let Some((stored_state, prev)) = recorded {
        let effective_state = state.or(stored_state.as_deref());
        if credential_digest(home, effective_state, provider, dir, host) != prev {
            evict_profile(home, provider, dir);
            accounts::evict_login_profile(provider, dir);
        }
    }
}

pub(super) fn has_auth_failure(home: &Path, provider: ProviderKind, dir: &Path) -> bool {
    let host = dir == accounts::host_default_dir(home, provider);
    evict_if_credentials_changed(home, None, provider, dir, host);
    let key = (home.to_path_buf(), provider, dir.to_path_buf());
    lock(&AUTH_REJECTED).contains(&key)
        && lock(&CACHE).get(&key).is_some_and(|(at, u)| alive(*at, u))
}

#[cfg(test)]
pub(super) fn cached(home: &Path, provider: ProviderKind, dir: &Path) -> Option<ProfileUsage> {
    cached_in(home, None, provider, dir)
}

pub(super) fn cached_in(
    home: &Path,
    state: Option<&Path>,
    provider: ProviderKind,
    dir: &Path,
) -> Option<ProfileUsage> {
    if provider == ProviderKind::Antigravity {
        return agy::cached(home, dir);
    }
    let host = dir == accounts::host_default_dir(home, provider);
    evict_if_credentials_changed(home, state, provider, dir, host);
    lock(&CACHE)
        .get(&(home.to_path_buf(), provider, dir.to_path_buf()))
        .filter(|(at, usage)| alive(*at, usage))
        .map(|(_, usage)| usage.clone())
}

/// 정상 값은 `CACHE_TTL`, 429로 오래됨 처리된 값은 마지막 성공 시각부터 하루까지 쓴다.
fn alive(at: Instant, usage: &ProfileUsage) -> bool {
    at.elapsed()
        < if usage.stale && usage.error.is_none() {
            MAX_RATE_LIMIT_WAIT
        } else {
            CACHE_TTL
        }
}

/// OWE-702의 주기 틱이 호출한다. 네트워크·자격증명 IO는 별도 스레드에서만 수행한다.
pub fn refresh(home: &Path, state: Option<&Path>) {
    refresh_with(home, state, POLL_INTERVAL, false);
}

/// `ListAccounts`·계정 변경 요청이 호출한다. 앱 폴링·창 전환이 몰려도 5분에 한 번만 조회한다.
pub fn refresh_on_request(home: &Path, state: Option<&Path>) {
    refresh_with(home, state, MIN_REFETCH, false);
}

/// 사용자가 누른 '사용량 새로고침'. Orca처럼 주기·Retry-After·statusline 대기를 모두 무시하고 바로 조회한다.
pub fn refresh_manual(home: &Path, state: Option<&Path>) {
    refresh_with(home, state, Duration::ZERO, true);
}

fn refresh_with(home: &Path, state: Option<&Path>, interval: Duration, force: bool) {
    let file = accounts::load_file(home, state);
    if cfg!(test)
        || krill_log::is_test_process()
        || std::env::var_os("KRILL_TEST_OFFLINE").is_some_and(|v| !v.is_empty() && v != "0")
    {
        return;
    } // 실제 자격증명·네트워크는 테스트·오프라인 모드에서 금지.
    accounts::agy_native::migrate_codex_host_once(home, state, &file.accounts);
    agy::refresh(home, state, &file, interval);
    let profiles = [
        ProviderKind::Claude,
        ProviderKind::Codex,
        ProviderKind::OpenCode,
    ]
    .into_iter()
    .map(|p| (p, accounts::host_default_dir(home, p), true))
    .chain(file.accounts.iter().filter_map(|a| {
        let provider = ProviderKind::parse(&a.provider)?;
        let raw_dir = PathBuf::from(&a.profile_dir);
        let dir = if provider == ProviderKind::Codex {
            accounts::resolve_codex_dir(home, &a.id, &raw_dir)
        } else {
            raw_dir
        };
        Some((provider, dir, false))
    }));
    for (provider, dir, host) in profiles {
        if !matches!(
            provider,
            ProviderKind::Claude | ProviderKind::Codex | ProviderKind::OpenCode
        ) || !(dir.is_dir() || provider == ProviderKind::OpenCode && host)
        {
            continue;
        }
        evict_if_credentials_changed(home, state, provider, &dir, host);
        let key = (home.to_path_buf(), provider, dir);
        // 실패·429는 `RETRY` 시각만 보고, 정상 값은 주기(`interval`)만 본다.
        if !force
            && (lock(&RETRY)
                .get(&key)
                .is_some_and(|retry| Instant::now() < retry.until)
                || (live_fresh(provider, &key.2)
                    && super::meters::has_cached(&key.0, provider, &key.2)))
            || lock(&CACHE)
                .get(&key)
                .is_some_and(|(at, u)| u.error.is_none() && !u.stale && at.elapsed() < interval)
            || !lock(&PENDING).insert(key.clone())
        {
            continue;
        }
        spawn(&key, host, state.map(Path::to_path_buf));
    }
}

fn spawn(key: &Key, host: bool, state: Option<PathBuf>) {
    let job = key.clone();
    let launched = std::thread::Builder::new()
        .name("account-usage".into())
        .spawn(move || {
            run_fetch_job(&job, host, state.as_deref(), || {
                fetch(job.1, &job.2, host, &job.0, state.as_deref())
            });
        });
    if launched.is_err() {
        lock(&PENDING).remove(key);
    }
}

fn run_fetch_job(job: &Key, host: bool, state: Option<&Path>, run_fetch: impl FnOnce() -> Fetched) {
    let before = credential_digest(&job.0, state, job.1, &job.2, host);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run_fetch))
        .unwrap_or(Fetched::Failed(Failure::Internal));
    let after = credential_digest(&job.0, state, job.1, &job.2, host);
    if before != after {
        lock(&PENDING).remove(job);
        return;
    }
    lock(&CREDENTIAL_DIGESTS).insert(job.clone(), (state.map(Path::to_path_buf), after));
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs());
    if let Some(usage) = apply_result(job, result, now) {
        let mut cache = lock(&CACHE);
        cache.retain(|_, (at, u)| alive(*at, u));
        cache.insert(job.clone(), (Instant::now(), usage));
        let mut rejected = lock(&AUTH_REJECTED);
        rejected.retain(|k| cache.contains_key(k));
    }
    lock(&PENDING).remove(job);
}

fn apply_result(job: &Key, result: Fetched, now: Option<u64>) -> Option<ProfileUsage> {
    match result {
        Fetched::Usage(usage, meters) => {
            lock(&AUTH_REJECTED).remove(job);
            if lock(&RETRY)
                .remove(job)
                .is_some_and(|retry| retry.reason.is_some())
            {
                tracing::info!(provider = job.1.as_str(), profile = %profile_id(&job.2), "direct usage refresh recovered");
            }
            super::meters::remember(&job.0, job.1, &job.2, meters);
            Some(ProfileUsage {
                usage,
                updated_at: now,
                ..ProfileUsage::default()
            })
        }
        // 429는 오류가 아니다: 서버가 말한 시각까지 쉬고 마지막 정상 값을 오래됨으로 유지한다.
        Fetched::RateLimited(wait) => {
            lock(&AUTH_REJECTED).remove(job);
            let mut retry = lock(&RETRY);
            let entry = retry.entry(job.clone()).or_insert_with(Retry::new);
            entry.until =
                Instant::now() + wait.unwrap_or(RATE_LIMIT_RETRY).min(MAX_RATE_LIMIT_WAIT);
            drop(retry);
            mark_rate_limited(&mut lock(&CACHE), job, now);
            None
        }
        // OS 키체인 잠금 등 일시적 전제조건 미충족: WARN이나 거짓 Credentials 오류 없이 조용히 미룬다.
        Fetched::Deferred(wait) => {
            let mut retry = lock(&RETRY);
            let entry = retry.entry(job.clone()).or_insert_with(Retry::new);
            entry.until = Instant::now() + wait;
            drop(retry);
            tracing::debug!(
                provider = job.1.as_str(),
                profile = %profile_id(&job.2),
                "direct usage refresh deferred while OS keychain is locked"
            );
            None
        }
        Fetched::Failed(reason) => {
            if job.1 == ProviderKind::Codex && reason == Failure::Http(401) {
                lock(&AUTH_REJECTED).insert(job.clone());
            } else {
                lock(&AUTH_REJECTED).remove(job);
            }
            let mut retry = lock(&RETRY);
            if retry
                .entry(job.clone())
                .or_insert_with(Retry::new)
                .fail(reason, Instant::now())
            {
                tracing::warn!(provider = job.1.as_str(), profile = %profile_id(&job.2), reason = %reason.detail(), "direct usage refresh failed");
            }
            drop(retry);
            mark_failed(&mut lock(&CACHE), job, now, reason);
            None
        }
    }
}

enum Fetched {
    Usage(Usage, krill_proto::usage::AccountMeters),
    /// HTTP 429와 Retry-After. 같은 토큰을 다른 도구(Claude Code·Orca)와 함께 쓰면 자주 걸린다.
    RateLimited(Option<Duration>),
    /// macOS 기본 키체인 잠금 등 일시적 전제조건 미충족으로 조용히 미룬다.
    Deferred(Duration),
    Failed(Failure),
}

/// Only fixed diagnostics are retained; credentials and server response text never enter logs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Failure {
    Credentials,
    Expired,
    Request,
    Transport,
    Http(u16),
    Response,
    Internal,
}

impl Failure {
    fn detail(self) -> String {
        match self {
            Self::Credentials => "Failed to read usage credentials".into(),
            Self::Expired => {
                "Usage credentials expired. Refresh them in that account's CLI or sign in again"
                    .into()
            }
            Self::Request => "Failed to build the usage request".into(),
            Self::Transport => "Usage API connection failed".into(),
            Self::Http(401) => {
                "Usage API rejected the sign-in (HTTP 401). Check the account login".into()
            }
            Self::Http(403) => "Usage API denied access (HTTP 403)".into(),
            Self::Http(code) => format!("Usage API error (HTTP {code})"),
            Self::Response => "Failed to read the usage API response".into(),
            Self::Internal => "Usage lookup failed".into(),
        }
    }
}

struct Retry {
    until: Instant,
    failures: u32,
    reason: Option<Failure>,
}

const fn is_permanent_auth_failure(reason: Failure) -> bool {
    matches!(reason, Failure::Expired | Failure::Http(401 | 403))
}

impl Retry {
    fn new() -> Self {
        Self {
            until: Instant::now(),
            failures: 0,
            reason: None,
        }
    }

    /// Like the scheduler failure streak: warn once, double the wait, reset on success.
    /// Permanent auth failures (`Expired`, `Http(401)`, `Http(403)`) park for
    /// [`AUTH_FAILURE_BACKOFF`] (6h) until credentials change (`evict_if_credentials_changed`).
    /// A transient `Transport` blip while a profile is already in a persistent auth failure
    /// keeps the auth streak and backoff intact instead of ping-ponging warnings on offline/wake.
    fn fail(&mut self, reason: Failure, now: Instant) -> bool {
        let persistent_auth = self.reason.is_some_and(is_permanent_auth_failure);
        if persistent_auth && reason == Failure::Transport {
            self.failures = self.failures.saturating_add(1);
            self.until = now + AUTH_FAILURE_BACKOFF;
            return false;
        }
        let report = self.reason != Some(reason);
        if report {
            self.failures = 0;
        }
        self.reason = Some(reason);
        self.failures = self.failures.saturating_add(1);
        let wait = if is_permanent_auth_failure(reason) {
            AUTH_FAILURE_BACKOFF
        } else {
            failure_wait(self.failures)
        };
        self.until = now + wait;
        report
    }
}

/// Stable diagnostic identifier without paths, account emails or credential material.
fn profile_id(dir: &Path) -> String {
    crate::mobile::devices::hex(&Sha256::digest(dir.as_os_str().as_encoded_bytes()))
        .chars()
        .take(12)
        .collect()
}

/// 이 프로필의 Claude 세션이 statusline으로 방금 사용량을 남겼는가. 같은 값을 API로 또 받지 않는다.
fn live_fresh(provider: ProviderKind, dir: &Path) -> bool {
    provider == ProviderKind::Claude
        && accounts::claude_recorded_usage(dir)
            .and_then(|u| u.updated_at)
            .is_some_and(|at| {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .is_ok_and(|now| now.as_secs().saturating_sub(at) < LIVE_FRESH.as_secs())
            })
}

/// `streak`번째 연속 실패 뒤 기다릴 시간(30초·60초·…·15분).
fn failure_wait(streak: u32) -> Duration {
    FAILURE_RETRY
        .saturating_mul(1 << streak.saturating_sub(1).min(5))
        .min(MAX_FAILURE_RETRY)
}

/// 429 때: 마지막 정상 값은 받은 시각을 그대로 둔 채 오래됨으로 바꾼다. 정상 값이 없으면
/// '모름(--)' 대신 요청 제한 오류로 둔다(값은 지어내지 않는다). 사용량이 빈 오류 행이라
/// 프로필 사용량 파일(statusline 캐시)이 있으면 그 값이 이긴다.
fn mark_rate_limited(
    cache: &mut BTreeMap<Key, (Instant, ProfileUsage)>,
    key: &Key,
    now: Option<u64>,
) {
    match cache.get_mut(key) {
        Some((at, u)) if alive(*at, u) && !u.usage.is_empty() => {
            u.stale = true;
            u.error = None;
            u.detail = Some("Usage API rate limited (429) — last successful value".into());
        }
        _ => {
            cache.insert(
                key.clone(),
                (
                    Instant::now(),
                    ProfileUsage {
                        error: Some("Rate limited".into()),
                        detail: Some("Usage API rate limited (429)".into()),
                        updated_at: now,
                        ..ProfileUsage::default()
                    },
                ),
            );
        }
    }
}

/// 일시적인 조회 실패가 마지막 수치를 지우지 않게 하되, 성공 시각과 오류를 보존한다.
/// 오래된 실패 값에는 일반 캐시 TTL을 적용한다(429의 하루 유예와 다름).
fn mark_failed(
    cache: &mut BTreeMap<Key, (Instant, ProfileUsage)>,
    key: &Key,
    now: Option<u64>,
    reason: Failure,
) {
    cache.retain(|_, (at, usage)| alive(*at, usage));
    if let Some((at, usage)) = cache.get_mut(key)
        && alive(*at, usage)
        && !usage.usage.is_empty()
    {
        usage.stale = true;
        usage.error = Some("Refresh failed".into());
        usage.detail = Some(format!("{} — last successful value", reason.detail()));
        return;
    }
    cache.insert(
        key.clone(),
        (
            Instant::now(),
            ProfileUsage {
                error: Some("Refresh failed".into()),
                detail: Some(reason.detail()),
                updated_at: now,
                ..ProfileUsage::default()
            },
        ),
    );
}

/// 테스트용: 직접 조회가 401로 실패한 상태를 만든다(이전 정상값 없음).
#[cfg(all(test, unix))]
pub(super) fn fail_for_tests(home: &Path, provider: ProviderKind, dir: &Path) {
    let host = dir == accounts::host_default_dir(home, provider);
    let key = (home.to_path_buf(), provider, dir.to_path_buf());
    lock(&CREDENTIAL_DIGESTS).insert(
        key.clone(),
        (None, credential_digest(home, None, provider, dir, host)),
    );
    lock(&AUTH_REJECTED).insert(key.clone());
    mark_failed(&mut lock(&CACHE), &key, None, Failure::Http(401));
}

/// 단위 테스트는 네트워크·실제 키체인을 절대 읽지 않는다.
#[cfg(test)]
fn fetch(_: ProviderKind, _: &Path, _: bool, _: &Path, _: Option<&Path>) -> Fetched {
    Fetched::Failed(Failure::Internal)
}

#[cfg(not(test))]
fn fetch(
    provider: ProviderKind,
    dir: &Path,
    host: bool,
    home: &Path,
    state: Option<&Path>,
) -> Fetched {
    let (token, account) = match usage_credentials_checked(provider, dir, host, home, state) {
        Ok(credentials) => credentials,
        Err(CredentialReadError::KeychainLocked) => {
            return Fetched::Deferred(KEYCHAIN_LOCKED_DEFER);
        }
        Err(CredentialReadError::Failed(reason)) => return Fetched::Failed(reason),
    };
    let (usage, mut meters) = match fetch_usage(provider, &token, account.as_deref(), curl_response)
    {
        Fetched::Usage(usage, meters) => (usage, meters),
        failure => return failure,
    };
    if provider == ProviderKind::Codex {
        codex_reset::supplement(&mut meters, &token, account.as_deref(), get_text);
    }
    // Claude 리셋(주간 세션·프로모션)은 일반 사용량과 같은 주기로 프로브한다.
    // 프로브 실패는 조용히 건너뛰고 기존 미터를 유지한다.
    if provider == ProviderKind::Claude
        && let Some((count, expiries)) = claude_reset_credits(&token, get_text)
    {
        meters.meters.push(krill_proto::usage::UsageMeter {
            key: krill_proto::usage::RESET_CREDITS_METER_KEY.into(),
            label: krill_proto::usage::RESET_CREDITS_METER_LABEL.into(),
            window: None,
            value: Some(count.to_string()),
        });
        meters.meters.extend(expiries);
    }
    Fetched::Usage(usage, meters)
}

pub(super) type HttpResponse = (u16, Option<Duration>, Zeroizing<Vec<u8>>);

fn fetch_usage(
    provider: ProviderKind,
    token: &str,
    account: Option<&str>,
    send: impl FnOnce(&str) -> Option<HttpResponse>,
) -> Fetched {
    let mut failure = Failure::Request;
    let mut limited = None;
    let out = query(provider, token, account, |config| {
        failure = Failure::Transport;
        let (code, retry_after, body) = send(config)?;
        if code == 429 {
            limited = Some(retry_after);
        }
        if !(200..300).contains(&code) {
            failure = Failure::Http(code);
            return None;
        }
        failure = Failure::Response;
        Some(body)
    });
    match out {
        Some((usage, meters)) => Fetched::Usage(usage, meters),
        None => limited.map_or(Fetched::Failed(failure), Fetched::RateLimited),
    }
}

/// curl GET 전송. 설정·본문에 비밀(토큰)은 로그에 남기지 않는다.
#[cfg(not(test))]
fn get_text(config: &str) -> Option<Zeroizing<Vec<u8>>> {
    pipe_command(
        system_curl(),
        &[
            "-q",
            "--config",
            "-",
            "--silent",
            "--fail",
            "--max-time",
            "10",
            "--max-filesize",
            "524288",
        ],
        config.as_bytes(),
    )
}

fn query(
    provider: ProviderKind,
    token: &str,
    account: Option<&str>,
    send: impl FnOnce(&str) -> Option<Zeroizing<Vec<u8>>>,
) -> Option<(Usage, krill_proto::usage::AccountMeters)> {
    let config = request_config(provider, token, account)?;
    let body = send(&config)?;
    let text = std::str::from_utf8(&body).ok()?;
    let meters = super::meters::parse(provider, text);
    let usage = if provider == ProviderKind::Claude {
        super::parse_claude(text)
    } else if provider == ProviderKind::OpenCode {
        let window = |label| {
            meters
                .meters
                .iter()
                .find(|m| m.label == label)
                .and_then(|m| m.window.as_ref())
                .map(|w| Window {
                    percent: w.percent,
                    resets_at: w.resets_at.clone(),
                })
        };
        Usage {
            five_hour: window("5h"),
            seven_day: window("7d"),
        }
    } else {
        parse_codex_backend(text)
    };
    (!usage.is_empty() || !meters.meters.is_empty()).then_some((usage, meters))
}

/// Codex banked reset 크레딧 소진(사용량 초기화). 성공하면 `(결과, 초기화된 창 수)`.
/// 토큰·요청 ID·원문은 로그·캐시·IPC에 넣지 않는다. 재시도는 새 멱등 키로 새 소진이 되니
/// 호출자가 자동 재시도하지 않는다(타임아웃은 크레딧부터 다시 확인). CC-BY: Orca MIT 참고 구현과
/// 별개의 Wham `rate-limit-reset-credits/consume` 호출이다.
pub(crate) fn consume_reset_credit(
    provider: ProviderKind,
    dir: &Path,
    host: bool,
    home: &Path,
    state: Option<&Path>,
) -> Result<(ResetConsumeOutcome, u64), ResetConsumeError> {
    if provider != ProviderKind::Codex {
        return Err(ResetConsumeError::InvalidTarget);
    }
    let key = (home.to_path_buf(), provider, dir.to_path_buf());
    let now = now_epoch_u64();
    let (token, account) = match usage_credentials(provider, dir, host, home, state) {
        Ok(creds) => creds,
        Err(reason) => {
            record_failure(&key, state, reason, now);
            return Err(ResetConsumeError::AuthRequired);
        }
    };
    let redeem_id = redeem_request_id().ok_or(ResetConsumeError::UpstreamRejected)?;
    consume_request(provider, &token, account.as_deref(), &redeem_id, |config| {
        let res = curl_exchange(config, CODEX_CONSUME_TIMEOUT_SECS);
        if let Ok((code, retry_after, _)) = &res {
            record_reset_http(&key, state, *code, *retry_after, now);
        }
        res
    })
}

fn consume_request(
    provider: ProviderKind,
    token: &str,
    account: Option<&str>,
    redeem_id: &str,
    send: impl FnOnce(&str) -> Result<HttpResponse, CurlError>,
) -> Result<(ResetConsumeOutcome, u64), ResetConsumeError> {
    let config = consume_config(provider, token, account, redeem_id)
        .ok_or(ResetConsumeError::InvalidTarget)?;
    let (status, _, body) = send(&config).map_err(CurlError::into_reset_error)?;
    match status {
        401 | 403 => Err(ResetConsumeError::AuthRequired),
        429 => Err(ResetConsumeError::RateLimited),
        200..=299 => std::str::from_utf8(&body)
            .ok()
            .and_then(parse_consume_response)
            .ok_or(ResetConsumeError::UpstreamRejected),
        400 | 409 | 422 => std::str::from_utf8(&body)
            .ok()
            .and_then(parse_consume_response)
            .filter(|(outcome, _)| *outcome != ResetConsumeOutcome::Reset)
            .ok_or(ResetConsumeError::UpstreamRejected),
        _ => Err(ResetConsumeError::UpstreamRejected),
    }
}

/// 소진 요청 curl 설정. `curl --config`는 큰따옴표(`"..."`)만 인용 부호로 해석하고
/// 작은따옴표는 공백에서 값을 잘라 버리므로 JSON 큰따옴표는 `\"`로 이스케이프한다.
fn consume_config(
    provider: ProviderKind,
    token: &str,
    account: Option<&str>,
    redeem_id: &str,
) -> Option<Zeroizing<String>> {
    if provider != ProviderKind::Codex || !check_credential_text(token, account) {
        return None;
    }
    if redeem_id.is_empty()
        || !redeem_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return None;
    }
    let mut config = Zeroizing::new(format!(
        "url = \"https://chatgpt.com/backend-api/wham/rate-limit-reset-credits/consume\"\nrequest = \"POST\"\nheader = \"Authorization: Bearer {token}\"\nheader = \"User-Agent: codex-cli\"\nheader = \"OpenAI-Beta: codex-1\"\nheader = \"originator: Codex Desktop\"\nheader = \"Content-Type: application/json\"\nheader = \"Accept: application/json\"\n"
    ));
    if let Some(account) = account {
        config.push_str("header = \"ChatGPT-Account-Id: ");
        config.push_str(account);
        config.push_str("\"\n");
    }
    config.push_str("data = \"{\\\"redeem_request_id\\\": \\\"");
    config.push_str(redeem_id);
    config.push_str("\\\"}\"\n");
    Some(config)
}

/// `consume` 응답 `code` 그대로의 결과와 초기화된 창 수. 모르는 코드는 `None`이다.
fn parse_consume_response(text: &str) -> Option<(ResetConsumeOutcome, u64)> {
    let json: serde_json::Value = serde_json::from_str(text).ok()?;
    let outcome = match json.get("code")?.as_str()? {
        "reset" => ResetConsumeOutcome::Reset,
        "nothing_to_reset" => ResetConsumeOutcome::NothingToReset,
        "no_credit" => ResetConsumeOutcome::NoCredit,
        "already_redeemed" => ResetConsumeOutcome::AlreadyRedeemed,
        _ => return None,
    };
    let windows = json
        .get("windows_reset")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    Some((outcome, windows))
}

/// Claude 리셋 프로브 종류. 서버가 아는 쿼리만 쓴다.
#[derive(Clone, Copy)]
enum ClaudeResetProbe {
    /// 주간 세션 리셋(`juniper_tide`).
    Juniper,
    /// 프로모션 grant(`cedar_ember`).
    Cedar,
}

/// Claude 소진 프로그램. 서버가 아는 값만 쓴다.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ClaudeResetProgram {
    Juniper,
    Cedar,
}

impl ClaudeResetProgram {
    fn as_str(self) -> &'static str {
        match self {
            Self::Juniper => "juniper_tide",
            Self::Cedar => "cedar_ember",
        }
    }
}

/// Claude 리셋 2종 프로브 합산(주간 세션 제공 1 + 사용 가능 grant). 두 프로브가 모두 실패하면
/// `None`(기존 미터를 유지하고 다음 주기에 다시 시도한다).
#[cfg(test)]
fn claude_reset_count(
    token: &str,
    send: impl Fn(&str) -> Option<Zeroizing<Vec<u8>>>,
) -> Option<u64> {
    claude_reset_credits(token, send).map(|(count, _)| count)
}

fn claude_reset_credits(
    token: &str,
    send: impl Fn(&str) -> Option<Zeroizing<Vec<u8>>>,
) -> Option<(u64, Vec<krill_proto::usage::UsageMeter>)> {
    let mut expiries = Vec::new();
    let juniper = claude_probe_config(token, ClaudeResetProbe::Juniper)
        .and_then(|cfg| send(&cfg))
        .and_then(|body| {
            let text = std::str::from_utf8(&body).ok()?;
            let offered = parse_juniper_status(text)?;
            if offered {
                let json: serde_json::Value = serde_json::from_str(text).ok()?;
                let block = json.get("juniper_tide")?;
                expiries.push(krill_proto::usage::reset_credit_expiry_meter(
                    0,
                    1,
                    reset_expiry(block),
                ));
            }
            Some(offered)
        })
        .map(u64::from);
    let cedar = claude_probe_config(token, ClaudeResetProbe::Cedar)
        .and_then(|cfg| send(&cfg))
        .and_then(|body| parse_cedar_grants(std::str::from_utf8(&body).ok()?, now_secs()))
        .map(|grants| {
            let mut total = 0_u64;
            for (count, expiry) in grants {
                total = total.saturating_add(count);
                expiries.push(krill_proto::usage::reset_credit_expiry_meter(
                    expiries.len(),
                    count,
                    expiry,
                ));
            }
            total
        });
    let count = match (juniper, cedar) {
        (Some(j), Some(c)) => Some(j.saturating_add(c)),
        (Some(j), None) => Some(j),
        (None, Some(c)) => Some(c),
        (None, None) => None,
    }?;
    Some((count, expiries))
}

fn reset_expiry(raw: &serde_json::Value) -> Option<i64> {
    ["ends_at", "expires_at"]
        .iter()
        .find_map(|key| raw.get(key).and_then(super::resets))
        .and_then(|at| krill_proto::time::parse_reset_epoch(&at))
        .filter(|at| *at > 0)
}

/// 소진 시점에 제공 중인 프로그램. 바깥은 `None`(프로브 실패)과 제공 없음(`Some(None)`)을
/// 구분한다. 실패는 `Err`(재시도 유도), 제공 없음은 `NoCredit`으로 답한다.
#[expect(clippy::option_option, reason = "프로브 실패와 제공 없음을 구분한다")]
pub(super) fn claude_offered_program(
    token: &str,
    mut send: impl FnMut(&str) -> Option<Zeroizing<Vec<u8>>>,
) -> Option<Option<ClaudeResetProgram>> {
    let juniper = claude_probe_config(token, ClaudeResetProbe::Juniper)
        .and_then(|cfg| send(&cfg))
        .and_then(|body| parse_juniper_status(std::str::from_utf8(&body).ok()?));
    if juniper == Some(true) {
        return Some(Some(ClaudeResetProgram::Juniper));
    }
    let cedar = claude_probe_config(token, ClaudeResetProbe::Cedar)
        .and_then(|cfg| send(&cfg))
        .and_then(|body| parse_cedar_status(std::str::from_utf8(&body).ok()?, now_secs()));
    match (juniper, cedar) {
        (_, Some(usable)) if usable > 0 => Some(Some(ClaudeResetProgram::Cedar)),
        (Some(_), _) | (_, Some(_)) => Some(None),
        (None, None) => None,
    }
}

/// Claude 리셋 상태 조회 설정. 프로브마다 고정 쿼리를 쓴다.
fn claude_probe_config(token: &str, probe: ClaudeResetProbe) -> Option<Zeroizing<String>> {
    if !check_credential_text(token, None) {
        return None;
    }
    let query = match probe {
        ClaudeResetProbe::Juniper => "at_wall=1&skip_spend=1",
        ClaudeResetProbe::Cedar => "cedar_ember=1&skip_spend=1",
    };
    Some(Zeroizing::new(format!(
        "url = \"https://api.anthropic.com/api/oauth/usage?{query}\"\nrequest = \"GET\"\nheader = \"Authorization: Bearer {token}\"\nheader = \"User-Agent: claude-code/2.1.0\"\nheader = \"anthropic-beta: oauth-2025-04-20\"\nheader = \"Accept: application/json\"\n"
    )))
}

/// `juniper_tide` 블록의 주간 세션 리셋 제공 여부. `None`은 읽을 수 없음이다.
fn parse_juniper_status(text: &str) -> Option<bool> {
    let json: serde_json::Value = serde_json::from_str(text).ok()?;
    let block = json.get("juniper_tide")?;
    if block.is_null() {
        return Some(false);
    }
    let offered = block.get("eligible").and_then(serde_json::Value::as_bool) == Some(true)
        && block.get("arm").and_then(serde_json::Value::as_str) == Some("reset")
        && block.get("available").and_then(serde_json::Value::as_bool) == Some(true);
    Some(offered)
}

/// `cedar_ember` 블록의 사용 가능 grant 합. `None`은 읽을 수 없음이다.
fn parse_cedar_status(text: &str, now: i64) -> Option<u64> {
    Some(
        parse_cedar_grants(text, now)?
            .into_iter()
            .fold(0_u64, |total, (left, _)| total.saturating_add(left)),
    )
}

fn parse_cedar_grants(text: &str, now: i64) -> Option<Vec<(u64, Option<i64>)>> {
    let json: serde_json::Value = serde_json::from_str(text).ok()?;
    let block = json.get("cedar_ember")?;
    if block.is_null() {
        return Some(Vec::new());
    }
    if block.get("eligible").and_then(serde_json::Value::as_bool) == Some(false) {
        return Some(Vec::new());
    }
    let mut grants = Vec::new();
    for grant in block.get("grants").and_then(serde_json::Value::as_array)? {
        if grant.get("usable_now").and_then(serde_json::Value::as_bool) != Some(true) {
            continue;
        }
        if grant.get("paused").and_then(serde_json::Value::as_bool) == Some(true) {
            continue;
        }
        let left = grant
            .get("resets_left")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        if left == 0 {
            continue;
        }
        if let Some(start) = grant.get("starts_at").and_then(serde_json::Value::as_str) {
            let Some(start) = krill_proto::time::parse_reset_epoch(start) else {
                continue;
            };
            if start > now {
                continue;
            }
        }
        if let Some(end) = grant.get("ends_at").and_then(serde_json::Value::as_str) {
            let Some(end) = krill_proto::time::parse_reset_epoch(end) else {
                continue;
            };
            if end <= now {
                continue;
            }
        }
        let expiry = reset_expiry(grant);
        if expiry.is_some_and(|at| at <= now) {
            continue;
        }
        grants.push((left, expiry));
    }
    Some(grants)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CurlError {
    TimedOut,
    Transport,
}

impl CurlError {
    const fn into_reset_error(self) -> ResetConsumeError {
        match self {
            Self::TimedOut => ResetConsumeError::TimedOut,
            Self::Transport => ResetConsumeError::Transport,
        }
    }
}

fn now_epoch_u64() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

fn record_failure(key: &Key, state: Option<&Path>, reason: Failure, now: Option<u64>) {
    let host = key.2 == accounts::host_default_dir(&key.0, key.1);
    lock(&CREDENTIAL_DIGESTS).insert(
        key.clone(),
        (
            state.map(Path::to_path_buf),
            credential_digest(&key.0, state, key.1, &key.2, host),
        ),
    );
    if key.1 == ProviderKind::Codex && reason == Failure::Http(401) {
        lock(&AUTH_REJECTED).insert(key.clone());
    } else {
        lock(&AUTH_REJECTED).remove(key);
    }
    let mut retry = lock(&RETRY);
    retry
        .entry(key.clone())
        .or_insert_with(Retry::new)
        .fail(reason, Instant::now());
    drop(retry);
    mark_failed(&mut lock(&CACHE), key, now, reason);
}

fn record_reset_http(
    key: &Key,
    state: Option<&Path>,
    status: u16,
    retry_after: Option<Duration>,
    now: Option<u64>,
) {
    if status == 429 {
        let mut retry = lock(&RETRY);
        let entry = retry.entry(key.clone()).or_insert_with(Retry::new);
        entry.until = Instant::now()
            + retry_after
                .unwrap_or(RATE_LIMIT_RETRY)
                .min(MAX_RATE_LIMIT_WAIT);
        drop(retry);
        mark_rate_limited(&mut lock(&CACHE), key, now);
    } else if status == 401 || status == 403 {
        record_failure(key, state, Failure::Http(status), now);
    }
}

pub(super) fn consume_claude_reset_credit(
    dir: &Path,
    host: bool,
    home: &Path,
    state: Option<&Path>,
) -> Result<(ResetConsumeOutcome, u64), ResetConsumeError> {
    let key = (home.to_path_buf(), ProviderKind::Claude, dir.to_path_buf());
    let now = now_epoch_u64();
    let (token, _) = match usage_credentials(ProviderKind::Claude, dir, host, home, state) {
        Ok(creds) => creds,
        Err(reason) => {
            record_failure(&key, state, reason, now);
            return Err(ResetConsumeError::AuthRequired);
        }
    };
    let send_probe = |config: &str| -> Result<Zeroizing<Vec<u8>>, ResetConsumeError> {
        let (status, retry_after, body) = curl_exchange(config, DEFAULT_HTTP_TIMEOUT_SECS)
            .map_err(CurlError::into_reset_error)?;
        record_reset_http(&key, state, status, retry_after, now);
        match status {
            401 | 403 => Err(ResetConsumeError::AuthRequired),
            429 => Err(ResetConsumeError::RateLimited),
            200..=299 => Ok(body),
            _ => Err(ResetConsumeError::UpstreamRejected),
        }
    };
    let org = claude_org_uuid_checked(&token, send_probe)?;
    let mut last_probe_err = None;
    let offered = claude_offered_program(&token, |cfg| match send_probe(cfg) {
        Ok(body) => Some(body),
        Err(err) => {
            last_probe_err = Some(err);
            None
        }
    });
    match offered {
        Some(Some(program)) => claude_claim_reset(&token, &org, program, |cfg| {
            let res = curl_exchange(cfg, CLAUDE_CONSUME_TIMEOUT_SECS);
            if let Ok((code, retry_after, _)) = &res {
                record_reset_http(&key, state, *code, *retry_after, now);
            }
            res
        }),
        Some(None) => Ok((ResetConsumeOutcome::NoCredit, 0)),
        None => Err(last_probe_err.unwrap_or(ResetConsumeError::UpstreamRejected)),
    }
}

fn claude_org_uuid_checked(
    token: &str,
    send: impl FnOnce(&str) -> Result<Zeroizing<Vec<u8>>, ResetConsumeError>,
) -> Result<String, ResetConsumeError> {
    if !check_credential_text(token, None) {
        return Err(ResetConsumeError::InvalidTarget);
    }
    let config = Zeroizing::new(format!(
        "url = \"https://api.anthropic.com/api/oauth/profile\"\nrequest = \"GET\"\nheader = \"Authorization: Bearer {token}\"\nheader = \"User-Agent: claude-code/2.1.0\"\nheader = \"anthropic-beta: oauth-2025-04-20\"\nheader = \"Accept: application/json\"\n"
    ));
    let body = send(&config)?;
    let json: serde_json::Value =
        serde_json::from_slice(&body).map_err(|_| ResetConsumeError::UpstreamRejected)?;
    let uuid = json
        .pointer("/organization/uuid")
        .and_then(serde_json::Value::as_str)
        .ok_or(ResetConsumeError::UpstreamRejected)?;
    if uuid.is_empty() || !uuid.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err(ResetConsumeError::UpstreamRejected);
    }
    Ok(uuid.to_owned())
}

#[cfg(test)]
pub(super) fn claude_org_uuid(
    token: &str,
    send: impl FnOnce(&str) -> Option<Zeroizing<Vec<u8>>>,
) -> Option<String> {
    claude_org_uuid_checked(token, |cfg| {
        send(cfg).ok_or(ResetConsumeError::UpstreamRejected)
    })
    .ok()
}

/// Claude 리셋 소진. 성공하면 `(결과, 초기화된 창 수)`. 멱등 키가 없어 재시도 금지:
/// 타임아웃 후 재소진은 서버의 `already_used` 가드로 막힌다.
pub(super) fn claude_claim_reset(
    token: &str,
    org_uuid: &str,
    program: ClaudeResetProgram,
    send: impl FnOnce(&str) -> Result<HttpResponse, CurlError>,
) -> Result<(ResetConsumeOutcome, u64), ResetConsumeError> {
    if !check_credential_text(token, None) {
        return Err(ResetConsumeError::InvalidTarget);
    }
    if org_uuid.is_empty()
        || !org_uuid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(ResetConsumeError::InvalidTarget);
    }
    let config = Zeroizing::new(format!(
        "url = \"https://api.anthropic.com/api/organizations/{org_uuid}/reset_rate_limits\"\nrequest = \"POST\"\nheader = \"Authorization: Bearer {token}\"\nheader = \"User-Agent: claude-code/2.1.0\"\nheader = \"anthropic-beta: oauth-2025-04-20\"\nheader = \"Content-Type: application/json\"\nheader = \"Accept: application/json\"\ndata = \"{{\\\"program\\\": \\\"{}\\\"}}\"\n",
        program.as_str()
    ));
    let (status, _, body) = send(&config).map_err(CurlError::into_reset_error)?;
    match status {
        401 | 403 => return Err(ResetConsumeError::AuthRequired),
        429 => return Err(ResetConsumeError::RateLimited),
        200..=299 | 400 | 409 | 422 => {}
        _ => return Err(ResetConsumeError::UpstreamRejected),
    }
    let parsed = serde_json::from_slice::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| match v.get("result")?.as_str()? {
            "reset" if (200..300).contains(&status) => Some((ResetConsumeOutcome::Reset, 1)),
            "already_used" => Some((ResetConsumeOutcome::AlreadyRedeemed, 0)),
            "not_limited" => Some((ResetConsumeOutcome::NothingToReset, 0)),
            "ineligible" | "unavailable" => Some((ResetConsumeOutcome::NoCredit, 0)),
            _ => None,
        });
    parsed.ok_or(ResetConsumeError::UpstreamRejected)
}

#[cfg(not(test))]
fn curl_response(config: &str) -> Option<HttpResponse> {
    curl_exchange(config, DEFAULT_HTTP_TIMEOUT_SECS).ok()
}

pub(super) fn curl_exchange(config: &str, max_time_secs: &str) -> Result<HttpResponse, CurlError> {
    let mut command = krill_proto::os::background_command(system_curl());
    let mut child = command
        .args([
            "-q",
            "--config",
            "-",
            "--silent",
            "--max-time",
            max_time_secs,
            "--max-filesize",
            "524288",
            "-w",
            "\n%{http_code} %header{retry-after}",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| CurlError::Transport)?;
    let write = child
        .stdin
        .take()
        .ok_or(CurlError::Transport)?
        .write_all(config.as_bytes());
    if write.is_err() {
        child.kill().ok();
        child.wait().ok();
        return Err(CurlError::Transport);
    }
    let output = child.wait_with_output().map_err(|_| CurlError::Transport)?;
    if !output.status.success() {
        return Err(if output.status.code() == Some(28) {
            CurlError::TimedOut
        } else {
            CurlError::Transport
        });
    }
    if !u64::try_from(output.stdout.len()).is_ok_and(|len| len <= MAX_BYTES) {
        return Err(CurlError::Transport);
    }
    let out = Zeroizing::new(output.stdout);
    let split = out
        .iter()
        .rposition(|&b| b == b'\n')
        .ok_or(CurlError::Transport)?;
    let (body, tail) = out.split_at(split);
    let tail_str = std::str::from_utf8(tail).map_err(|_| CurlError::Transport)?;
    let (code, retry_after) = parse_status_tail(tail_str).ok_or(CurlError::Transport)?;
    if code == 0 {
        return Err(CurlError::Transport);
    }
    Ok((code, retry_after, Zeroizing::new(body.to_vec())))
}

/// `-w` 꼬리(`429 191`)를 푼다. Retry-After는 초 단위만 읽고 HTTP-date·빈 값은 `None`이다.
fn parse_status_tail(tail: &str) -> Option<(u16, Option<Duration>)> {
    let mut parts = tail.split_whitespace();
    let code = parts.next()?.parse().ok()?;
    let retry_after = parts
        .next()
        .and_then(|s| s.parse().ok())
        .filter(|&secs| secs > 0)
        .map(Duration::from_secs);
    Some((code, retry_after))
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

/// 멱등 키(UUID v4). `ring`은 이미 `krilld` 직접 의존성이다(새 크레이트 없음).
fn redeem_request_id() -> Option<String> {
    use ring::rand::SecureRandom as _;
    let mut bytes = [0_u8; 16];
    ring::rand::SystemRandom::new().fill(&mut bytes).ok()?;
    if let Some(b) = bytes.get_mut(6) {
        *b = (*b & 0x0f) | 0x40;
    }
    if let Some(b) = bytes.get_mut(8) {
        *b = (*b & 0x3f) | 0x80;
    }
    let mut id = String::with_capacity(36);
    for (i, b) in bytes.iter().enumerate() {
        if i == 4 || i == 6 || i == 8 || i == 10 {
            id.push('-');
        }
        for shift in [4, 0] {
            id.push(char::from_digit(u32::from((b >> shift) & 0xf), 16).unwrap_or('0'));
        }
    }
    Some(id)
}

/// 토큰이 명령행·환경 변수에 노출되지 않도록 curl 설정을 stdin으로 전한다.
/// curl 설정에 그대로 들어가는 토큰·계정 ID 검증(인젝션 방지). 소진 요청도 같은 규칙이다.
fn check_credential_text(token: &str, account: Option<&str>) -> bool {
    if token.is_empty()
        || !token
            .bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b'\\'))
    {
        return false;
    }
    !account.is_some_and(|a| {
        !a.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    })
}

fn request_config(
    provider: ProviderKind,
    token: &str,
    account: Option<&str>,
) -> Option<Zeroizing<String>> {
    if !check_credential_text(token, account) {
        return None;
    }
    let (url, headers) = match provider {
        ProviderKind::Claude => (
            "https://api.anthropic.com/api/oauth/usage",
            "header = \"anthropic-beta: oauth-2025-04-20\"\nheader = \"User-Agent: claude-code/2.1.0\"\n",
        ),
        ProviderKind::Codex => (
            "https://chatgpt.com/backend-api/wham/usage",
            "header = \"User-Agent: codex-cli\"\nheader = \"OpenAI-Beta: codex-1\"\nheader = \"originator: Codex Desktop\"\n",
        ),
        ProviderKind::OpenCode => (
            "https://opencode.ai/zen/go/v1/usage",
            "header = \"Accept: application/json\"\n",
        ),
        _ => return None,
    };
    let mut config = Zeroizing::new(format!(
        "url = \"{url}\"\nrequest = \"GET\"\nheader = \"Authorization: Bearer {token}\"\n{headers}"
    ));
    if let Some(account) = account {
        config.push_str("header = \"ChatGPT-Account-Id: ");
        config.push_str(account);
        config.push_str("\"\n");
    }
    Some(config)
}

pub(super) fn read_file(path: &Path) -> Option<Zeroizing<Vec<u8>>> {
    let file = std::fs::File::open(path).ok()?;
    if file.metadata().ok()?.len() > MAX_BYTES {
        return None;
    }
    let mut bytes = Zeroizing::new(Vec::new());
    file.take(MAX_BYTES).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

fn opencode_go_override(home: &Path, state: Option<&Path>) -> Option<Zeroizing<String>> {
    let candidates = [
        state.map(|s| s.join("opencode-go-api-key")),
        Some(krill_proto::user_dirs::config_dir(home).join("opencode-go-api-key")),
    ];
    for path in candidates.into_iter().flatten() {
        if let Some(raw) = read_file(&path) {
            let trimmed = String::from_utf8_lossy(&raw).trim().to_owned();
            if !trimmed.is_empty() {
                return Some(Zeroizing::new(trimmed));
            }
        }
    }
    None
}

fn is_default_home(home: &Path) -> bool {
    let Some(real_home) = krill_proto::os::home_dir() else {
        return false;
    };
    home == real_home
        || home
            .canonicalize()
            .ok()
            .zip(real_home.canonicalize().ok())
            .is_some_and(|(a, b)| a == b)
}

fn opencode_host_auth_path_with(
    home: &Path,
    use_xdg_env: bool,
    xdg_data_home: Option<&std::ffi::OsStr>,
) -> PathBuf {
    let base = use_xdg_env
        .then_some(xdg_data_home)
        .flatten()
        .filter(|v| !v.is_empty())
        .map_or_else(|| home.join(".local/share"), PathBuf::from);
    base.join("opencode/auth.json")
}

pub(super) fn opencode_host_auth_path(home: &Path) -> PathBuf {
    let use_xdg_env = is_default_home(home);
    let xdg = use_xdg_env
        .then(|| std::env::var_os("XDG_DATA_HOME"))
        .flatten();
    opencode_host_auth_path_with(home, use_xdg_env, xdg.as_deref())
}

fn other_credentials(
    provider: ProviderKind,
    dir: &Path,
    host: bool,
    home: &Path,
    state: Option<&Path>,
) -> Option<Credentials> {
    let env_key = if provider == ProviderKind::OpenCode && host {
        std::env::var("OPENCODE_API_KEY").ok()
    } else {
        None
    };
    other_credentials_with_env(provider, dir, host, home, state, env_key.as_deref())
}

fn other_credentials_with_env(
    provider: ProviderKind,
    dir: &Path,
    host: bool,
    home: &Path,
    state: Option<&Path>,
    opencode_env_key: Option<&str>,
) -> Option<Credentials> {
    if provider == ProviderKind::OpenCode {
        if host && let Some(key) = opencode_go_override(home, state) {
            return Some((key, None));
        }
        let auth = if host {
            opencode_host_auth_path(home)
        } else {
            dir.join("data/opencode/auth.json")
        };
        let from_auth = read_file(&auth).and_then(|raw| {
            let mut json: serde_json::Value = serde_json::from_slice(&raw).ok()?;
            ["opencode-go", "opencode"].into_iter().find_map(|name| {
                let credential = json.get_mut(name)?;
                if credential.get("type").and_then(serde_json::Value::as_str) != Some("api") {
                    return None;
                }
                match credential.get_mut("key")?.take() {
                    serde_json::Value::String(s) if !s.is_empty() => Some(Zeroizing::new(s)),
                    _ => None,
                }
            })
        });
        if let Some(key) = from_auth {
            return Some((key, None));
        }
        if !host {
            return None;
        }
        let env_key = opencode_env_key
            .map(str::trim)
            .filter(|s| !s.is_empty())?
            .to_owned();
        return Some((Zeroizing::new(env_key), None));
    }
    parse_credentials(provider, &read_file(&dir.join("auth.json"))?)
}

enum KeychainLookup {
    Found(Zeroizing<Vec<u8>>),
    NotFound,
    #[cfg(any(target_os = "macos", test))]
    Locked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CredentialReadError {
    KeychainLocked,
    Failed(Failure),
}

#[cfg(test)]
fn credentials(
    provider: ProviderKind,
    dir: &Path,
    host: bool,
    home: &Path,
    state: Option<&Path>,
) -> Option<Credentials> {
    usage_credentials_checked(provider, dir, host, home, state).ok()
}

fn usage_credentials(
    provider: ProviderKind,
    dir: &Path,
    host: bool,
    home: &Path,
    state: Option<&Path>,
) -> Result<Credentials, Failure> {
    match usage_credentials_checked(provider, dir, host, home, state) {
        Ok(c) => Ok(c),
        Err(CredentialReadError::Failed(reason)) => Err(reason),
        Err(CredentialReadError::KeychainLocked) => Err(Failure::Credentials),
    }
}

fn usage_credentials_checked(
    provider: ProviderKind,
    dir: &Path,
    host: bool,
    home: &Path,
    state: Option<&Path>,
) -> Result<Credentials, CredentialReadError> {
    if provider == ProviderKind::Claude {
        return claude_credentials_at_with_lookup(
            dir,
            host,
            keychain_lookup,
            now_secs().saturating_mul(1000),
        );
    }
    other_credentials(provider, dir, host, home, state)
        .ok_or(CredentialReadError::Failed(Failure::Credentials))
}

#[cfg(test)]
fn claude_credentials_at(
    dir: &Path,
    host: bool,
    read_secret: impl Fn(&str, &str) -> Option<Zeroizing<Vec<u8>>>,
    now_ms: i64,
) -> Result<Credentials, Failure> {
    match claude_credentials_at_with_lookup(
        dir,
        host,
        |s, a| match read_secret(s, a) {
            Some(bytes) => KeychainLookup::Found(bytes),
            None => KeychainLookup::NotFound,
        },
        now_ms,
    ) {
        Ok(c) => Ok(c),
        Err(CredentialReadError::Failed(f)) => Err(f),
        Err(CredentialReadError::KeychainLocked) => Err(Failure::Credentials),
    }
}

/// Re-read the CLI-owned store on every attempt. Never rotate its refresh token or
/// fall through to a different account just because the selected token expired.
/// When macOS default Keychain is locked and no disk credentials file exists, returns
/// [`CredentialReadError::KeychainLocked`] so the caller defers silently instead of logging WARN.
fn claude_credentials_at_with_lookup(
    dir: &Path,
    host: bool,
    read_secret: impl Fn(&str, &str) -> KeychainLookup,
    now_ms: i64,
) -> Result<Credentials, CredentialReadError> {
    let user = claude_keychain_user();
    let mut dirs = vec![dir.to_path_buf()];
    for candidate in [
        krill_proto::os::canonicalize(dir).ok(),
        dir.canonicalize().ok(),
    ]
    .into_iter()
    .flatten()
    {
        if !dirs.contains(&candidate) {
            dirs.push(candidate);
        }
    }
    let accounts: &[&str] = if user == "claude-code-user" {
        &["claude-code-user"]
    } else {
        &[user.as_str(), "claude-code-user"]
    };
    #[cfg(any(target_os = "macos", test))]
    let mut saw_locked = false;
    #[cfg(not(any(target_os = "macos", test)))]
    let saw_locked = false;
    let mut selected: Option<Result<Credentials, Failure>> = None;
    'keychain_scan: for d in &dirs {
        let Some(service) = claude_service((!host).then_some(d.as_path())) else {
            continue;
        };
        for account in accounts {
            match read_secret(&service, account) {
                KeychainLookup::Found(raw) => {
                    if let Some(res) = claude_credential(&raw, now_ms) {
                        selected = Some(res);
                        break 'keychain_scan;
                    }
                }
                KeychainLookup::NotFound => {}
                #[cfg(any(target_os = "macos", test))]
                KeychainLookup::Locked => {
                    saw_locked = true;
                    break 'keychain_scan;
                }
            }
        }
    }
    if let Some(res) = selected {
        return res.map_err(CredentialReadError::Failed);
    }
    if let Some(res) = [".credentials.json", "credentials.json"]
        .iter()
        .find_map(|name| claude_credential(&read_file(&dir.join(name))?, now_ms))
    {
        return res.map_err(CredentialReadError::Failed);
    }
    if saw_locked {
        Err(CredentialReadError::KeychainLocked)
    } else {
        Err(CredentialReadError::Failed(Failure::Credentials))
    }
}

fn claude_credential(raw: &[u8], now_ms: i64) -> Option<Result<Credentials, Failure>> {
    let credentials = parse_credentials(ProviderKind::Claude, raw)?;
    let text = credential_utf8(raw)?;
    let json: serde_json::Value = serde_json::from_str(&text).ok()?;
    if json
        .pointer("/claudeAiOauth/expiresAt")
        .and_then(serde_json::Value::as_i64)
        .is_some_and(|expires| expires <= now_ms)
    {
        return Some(Err(Failure::Expired));
    }
    Some(Ok(credentials))
}

fn credential_utf8(raw: &[u8]) -> Option<Zeroizing<String>> {
    let raw = raw.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(raw);
    if let Ok(text) = std::str::from_utf8(raw)
        && !text.trim_end_matches('\0').contains('\0')
    {
        return Some(Zeroizing::new(text.trim_end_matches('\0').to_owned()));
    }
    let (raw, big_endian) = if let Some(body) = raw.strip_prefix(&[0xfe, 0xff]) {
        (body, true)
    } else {
        (raw.strip_prefix(&[0xff, 0xfe]).unwrap_or(raw), false)
    };
    if raw.len() >= 2 && raw.len().is_multiple_of(2) {
        let units = Zeroizing::new(
            raw.as_chunks::<2>()
                .0
                .iter()
                .copied()
                .map(|unit| {
                    if big_endian {
                        u16::from_be_bytes(unit)
                    } else {
                        u16::from_le_bytes(unit)
                    }
                })
                .collect::<Vec<_>>(),
        );
        let text = Zeroizing::new(String::from_utf16(&units).ok()?);
        let text = text.trim_end_matches('\0');
        return (!text.contains('\0')).then(|| Zeroizing::new(text.to_owned()));
    }
    None
}

fn decode_base64(input: &str) -> Option<Zeroizing<Vec<u8>>> {
    let mut bits = 0_u32;
    let mut count = 0_u32;
    let mut pad = 0_u8;
    let mut out = Zeroizing::new(Vec::with_capacity(input.len() * 3 / 4));
    for byte in input.bytes() {
        if byte.is_ascii_whitespace() {
            continue;
        }
        if byte == b'=' {
            pad = pad.saturating_add(1);
            if pad > 2 {
                return None;
            }
            continue;
        }
        if pad > 0 {
            return None;
        }
        let val = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        };
        bits = (bits << 6) | u32::from(val);
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push(u8::try_from((bits >> count) & 0xff).ok()?);
        }
        if u64::try_from(out.len()).ok()? > MAX_BYTES {
            return None;
        }
    }
    if count >= 6 {
        return None;
    }
    Some(out)
}

fn parse_credentials(provider: ProviderKind, raw: &[u8]) -> Option<Credentials> {
    let text = credential_utf8(raw)?;
    let mut json: serde_json::Value = serde_json::from_str(&text).ok()?;
    let (token_path, account_path) = if provider == ProviderKind::Claude {
        ("/claudeAiOauth/accessToken", "")
    } else {
        ("/tokens/access_token", "/tokens/account_id")
    };
    let account = json
        .pointer(account_path)
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    let token = json.pointer_mut(token_path)?.take();
    let serde_json::Value::String(token) = token else {
        return None;
    };
    (!token.is_empty()).then(|| (Zeroizing::new(token), account))
}

/// Claude Code가 키체인 항목 account로 쓰는 사용자 이름.
pub(crate) fn claude_keychain_user() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .ok()
        .filter(|s| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
        .unwrap_or_else(|| "claude-code-user".into())
}

/// Claude Code 자격증명 키체인 서비스 이름. 프로필 폴더면 경로(NFC) SHA-256 앞 8자를 붙인다.
pub(crate) fn claude_service(dir: Option<&Path>) -> Option<String> {
    let Some(dir) = dir else {
        return Some("Claude Code-credentials".into());
    };
    let path = dir.to_str()?;
    // macOS 파일명은 분해형일 수 있어 Claude의 NFC 해시 규약에 맞춘다. Windows·Linux는 이미 NFC다.
    #[cfg(target_os = "macos")]
    let normalized = if path.is_ascii() {
        path.as_bytes().to_vec()
    } else {
        pipe_command(
            "/usr/bin/iconv",
            &["-f", "UTF-8-MAC", "-t", "UTF-8"],
            path.as_bytes(),
        )?
        .to_vec()
    };
    #[cfg(not(target_os = "macos"))]
    let normalized = path.as_bytes().to_vec();
    let digest = crate::mobile::devices::hex(&Sha256::digest(&normalized));
    Some(format!(
        "Claude Code-credentials-{}",
        digest.chars().take(8).collect::<String>()
    ))
}

/// Decodes `/usr/bin/security find-generic-password -w` stdout on macOS.
///
/// Apple's `security` tool prints the entire secret as lowercase ASCII hex whenever the stored
/// value contains any byte outside printable ASCII `0x20..=0x7e` (such as newlines or UTF-8
/// Korean/CJK/accented text). Decode hex back to raw bytes when that round-trips into valid
/// UTF-8/UTF-16 containing at least one non-printable-ASCII byte.
#[cfg(any(not(windows), test))]
pub(crate) fn decode_macos_security_password(raw: &[u8]) -> Zeroizing<Vec<u8>> {
    let trimmed = raw.strip_suffix(b"\n").unwrap_or(raw);
    if !trimmed.is_empty()
        && trimmed.len().is_multiple_of(2)
        && trimmed
            .iter()
            .all(|&b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        let mut decoded = Zeroizing::new(Vec::with_capacity(trimmed.len() / 2));
        let mut ok = true;
        for pair in trimmed.as_chunks::<2>().0 {
            if let Ok(text) = std::str::from_utf8(pair)
                && let Ok(byte) = u8::from_str_radix(text, 16)
            {
                decoded.push(byte);
            } else {
                ok = false;
                break;
            }
        }
        if ok
            && decoded.iter().any(|&b| !(0x20..=0x7e).contains(&b))
            && (std::str::from_utf8(&decoded).is_ok()
                || ((decoded.starts_with(&[0xfe, 0xff]) || decoded.starts_with(&[0xff, 0xfe]))
                    && credential_utf8(&decoded).is_some())
                || is_json_object_credential(&decoded))
        {
            return decoded;
        }
    }
    Zeroizing::new(trimmed.to_vec())
}

#[cfg(any(not(windows), test))]
pub(crate) fn is_json_object_credential(raw: &[u8]) -> bool {
    credential_utf8(raw).is_some_and(|text| {
        serde_json::from_str::<serde_json::Value>(&text).is_ok_and(|v| v.is_object())
    })
}

// Claude Code·agy(go-keyring)는 `/usr/bin/security`로 항목을 만들어 ACL이 그 도구만 믿는다.
// krilld가 SecItem으로 직접 읽으면 macOS가 매번 로그인 키체인 암호를 묻는다 — Orca처럼 같은 도구로 읽는다.
#[cfg(all(not(test), not(windows)))]
fn keychain_lookup(service: &str, account: &str) -> KeychainLookup {
    #[cfg(target_os = "macos")]
    if !crate::keychain_key::is_default_keychain_unlocked() {
        return KeychainLookup::Locked;
    }
    let mut cmd = krill_proto::os::background_command("/usr/bin/security");
    cmd.args(["find-generic-password", "-s", service, "-a", account, "-w"]);
    let Some((status, stdout)) = accounts::agy_native::run_command_with_timeout(
        &mut cmd,
        None,
        true,
        MAX_BYTES,
        accounts::agy_native::KEYCHAIN_TIMEOUT,
    ) else {
        return KeychainLookup::NotFound;
    };
    if status.success() {
        KeychainLookup::Found(decode_macos_security_password(&stdout))
    } else {
        KeychainLookup::NotFound
    }
}
// Windows 자격 증명 관리자: go-keyring(`service:account`), keytar/Bun(`service/account`), keyring-rs(`account.service`) 순으로 찾는다.
#[cfg(all(not(test), windows))]
fn keychain_lookup(service: &str, account: &str) -> KeychainLookup {
    [
        format!("{service}:{account}"),
        format!("{service}/{account}"),
        format!("{account}.{service}"),
        service.to_owned(),
    ]
    .into_iter()
    .find_map(|target| crate::sys::generic_credential(&target))
    .map_or(KeychainLookup::NotFound, KeychainLookup::Found)
}
#[cfg(test)]
fn keychain_lookup(_: &str, _: &str) -> KeychainLookup {
    KeychainLookup::NotFound
}

fn keychain(service: &str, account: &str) -> Option<Zeroizing<Vec<u8>>> {
    match keychain_lookup(service, account) {
        KeychainLookup::Found(bytes) => Some(bytes),
        KeychainLookup::NotFound => None,
        #[cfg(any(target_os = "macos", test))]
        KeychainLookup::Locked => None,
    }
}

/// 인증 정보를 전달하므로 PATH를 검색하지 않고 OS 기본 curl을 쓴다.
fn system_curl() -> PathBuf {
    if cfg!(windows) {
        std::env::var_os("SystemRoot")
            .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from)
            .join("System32")
            .join("curl.exe")
    } else {
        PathBuf::from("/usr/bin/curl")
    }
}

fn pipe_command(
    exe: impl AsRef<std::ffi::OsStr>,
    args: &[&str],
    input: &[u8],
) -> Option<Zeroizing<Vec<u8>>> {
    let mut command = krill_proto::os::background_command(exe);
    let mut child = command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let write = child.stdin.take()?.write_all(input);
    if write.is_err() {
        child.kill().ok();
        child.wait().ok();
        return None;
    }
    let output = child.wait_with_output().ok()?;
    (output.status.success() && u64::try_from(output.stdout.len()).ok()? <= MAX_BYTES)
        .then(|| Zeroizing::new(output.stdout))
}

pub(super) fn antigravity_auth_file(dir: &Path, host: bool) -> Option<AuthStatus> {
    if !host {
        // 로그인 판정은 krill-proto와 공유한다. 신원은 로그인된 프로필에서만 읽는다.
        let logged_in = krill_proto::account_login::agy_token_logged_in(dir);
        return Some(AuthStatus {
            logged_in,
            identity: logged_in
                .then(|| {
                    read_file(&dir.join(".gemini/antigravity-cli/antigravity-oauth-token"))
                        .and_then(|raw| {
                            accounts::identity_from_credentials(ProviderKind::Antigravity, &raw)
                        })
                })
                .flatten(),
        });
    }
    let token = dir.join("antigravity-oauth-token");
    if std::fs::symlink_metadata(&token)
        .is_ok_and(|m| m.is_file() && !m.file_type().is_symlink() && m.len() > 0)
    {
        return Some(AuthStatus {
            logged_in: true,
            identity: read_file(&token).and_then(|raw| {
                accounts::identity_from_credentials(ProviderKind::Antigravity, &raw)
            }),
        });
    }
    None
}

pub(super) fn antigravity_auth(dir: &Path, host: bool) -> Option<AuthStatus> {
    if !host {
        return antigravity_auth_file(dir, false);
    }
    // 호스트(Orca native-credential-backend.ts & agy 1.5.16 패리티):
    // AGY_CLI_FORCE_FILE_TOKEN_STORAGE=1 등 파일 저장 호스트가 아니면 키체인을 먼저 보고,
    // 없을 때만 파일 토큰으로 폴백한다.
    let env = accounts::agy_native::backend::current_process_env();
    let force_file = accounts::agy_native::is_antigravity_file_storage_host(&env);
    if !force_file
        && let Some(raw) = keychain("gemini", "antigravity")
        && let Some(status) = parse_antigravity_auth(&raw)
    {
        return Some(status);
    }
    if let Some(status) = antigravity_auth_file(dir, true) {
        return Some(status);
    }
    None
}

fn parse_antigravity_auth(raw: &[u8]) -> Option<AuthStatus> {
    let raw_text = credential_utf8(raw)?;
    let text = raw_text.trim();
    let decoded = if let Some(encoded) = text.strip_prefix("go-keyring-base64:") {
        decode_base64(encoded)?
    } else if let Some(encoded) = text.strip_prefix("go-keyring-encoded:") {
        let (pairs, remainder) = encoded.as_bytes().as_chunks::<2>();
        if !remainder.is_empty() {
            return None;
        }
        let bytes = pairs
            .iter()
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
            .collect::<Option<Vec<_>>>()?;
        Zeroizing::new(bytes)
    } else {
        Zeroizing::new(text.as_bytes().to_vec())
    };
    let json: serde_json::Value = serde_json::from_slice(&decoded).ok()?;
    let valid = json
        .get("auth_method")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|s| !s.is_empty())
        && json
            .pointer("/token/access_token")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|s| !s.is_empty());
    Some(AuthStatus {
        logged_in: valid,
        identity: valid
            .then(|| accounts::identity_from_credentials(ProviderKind::Antigravity, &decoded))
            .flatten(),
    })
}

fn parse_codex_backend(text: &str) -> Usage {
    let Ok(json) = serde_json::from_str::<serde_json::Value>(text) else {
        return Usage::default();
    };
    let mut usage = Usage::default();
    for name in ["primary_window", "secondary_window"] {
        let Some(raw) = json.get("rate_limit").and_then(|v| v.get(name)) else {
            continue;
        };
        let slot = match raw
            .get("limit_window_seconds")
            .and_then(serde_json::Value::as_u64)
        {
            Some(18_000) => &mut usage.five_hour,
            Some(604_800) => &mut usage.seven_day,
            _ => continue,
        };
        let Some(percent) = raw.get("used_percent").and_then(super::percent) else {
            continue;
        };
        *slot = Some(Window {
            percent,
            resets_at: raw.get("reset_at").and_then(super::resets),
        });
    }
    usage
}

/// OWE-901: agy 프로필·호스트 사용량 실조회.
///
/// `agy [--gemini_dir=<프로필>/.gemini] -p /usage --output-format json --print-timeout 20s`를
/// `SSH_CONNECTION=krill`과 함께 백그라운드 스레드에서 주기 실행한다. `--disable-slash-commands`는
/// 절대 붙이지 않는다(일반 프롬프트 실행과 구분이 안 되면 모델 턴을 소모할 수 있다).
/// 토큰·응답 원문은 캐시·로그·IPC에 넣지 않고 파싱된 5h/7d 수치만 둔다.
///
/// 안전장치:
/// - agy 1.1.11 미만·버전 미상이면 건너뛴다(구버전은 `/usage`를 프롬프트로 받아 모델 턴을 쓸 수 있다).
/// - 응답에 모델 턴(`num_turns`>0) 흔적이 있으면 프로세스 전역 래치로 영구 중단한다.
/// - 출력 512KB 상한·실행 30초 타임아웃.
pub(crate) mod agy {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::{Path, PathBuf};
    use std::process::Stdio;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use krill_proto::usage::ProviderKind;

    use super::super::{ProfileUsage, Usage, Window, accounts};
    use super::MAX_BYTES;
    use crate::session::lock;

    type Key = (PathBuf, PathBuf);
    static CACHE: Mutex<BTreeMap<Key, (Instant, ProfileUsage)>> = Mutex::new(BTreeMap::new());
    static FAILED: Mutex<BTreeMap<Key, Instant>> = Mutex::new(BTreeMap::new());
    static PENDING: Mutex<BTreeSet<Key>> = Mutex::new(BTreeSet::new());
    /// 주기 실행 간격(5분)·캐시 유효(10분). 5h·주간 창에는 충분하고 agy 실행 부담을 낮춘다.
    const TTL: Duration = super::CACHE_TTL;
    /// `agy -p /usage` 실행 타임아웃(agy 자체 `--print-timeout 20s`보다 길게).
    const TIMEOUT: Duration = Duration::from_secs(30);
    /// `/usage`를 지원하는 최소 agy 버전(OWE-901).
    const MIN_VERSION: (u64, u64, u64) = (1, 1, 11);
    /// 버전 확인용 `agy --version` 타임아웃.
    const VERSION_TIMEOUT: Duration = Duration::from_secs(5);

    /// 모델 턴 흔적을 본 뒤에는 이 프로세스에서 agy 사용량 조회를 영구 중단한다.
    static MODEL_TURN_LATCH: AtomicBool = AtomicBool::new(false);

    pub(super) fn latched() -> bool {
        MODEL_TURN_LATCH.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    #[cfg(unix)]
    pub(super) fn reset_latch_for_tests() {
        MODEL_TURN_LATCH.store(false, Ordering::SeqCst);
        lock(&CACHE).clear();
        lock(&FAILED).clear();
        lock(&PENDING).clear();
        lock(&VERSION_CACHE).clear();
        lock(&VERSION_TEXT_CACHE).clear();
    }

    pub(super) fn evict_profile(home: &Path, dir: &Path) {
        let key = (home.to_path_buf(), dir.to_path_buf());
        lock(&CACHE).remove(&key);
        lock(&FAILED).remove(&key);
    }

    pub(super) fn cached(home: &Path, dir: &Path) -> Option<ProfileUsage> {
        if latched() {
            return None;
        }
        let host = dir == accounts::host_default_dir(home, ProviderKind::Antigravity);
        super::evict_if_credentials_changed(home, None, ProviderKind::Antigravity, dir, host);
        lock(&CACHE)
            .get(&(home.to_path_buf(), dir.to_path_buf()))
            .filter(|(at, _)| at.elapsed() < TTL)
            .map(|(_, usage)| usage.clone())
    }

    /// `direct::refresh`가 `SAVE_LOCK` 없이 호출한다. 실제 실행은 스레드에서만.
    pub(super) fn refresh(
        home: &Path,
        state: Option<&Path>,
        file: &accounts::AccountsFile,
        interval: Duration,
    ) {
        if cfg!(test) || latched() {
            return;
        }
        refresh_with(home, state, file, interval, spawn);
    }

    fn refresh_with(
        home: &Path,
        state: Option<&Path>,
        file: &accounts::AccountsFile,
        interval: Duration,
        mut schedule: impl FnMut(&Key, bool, Option<PathBuf>),
    ) {
        let mut profiles = vec![(
            accounts::host_default_dir(home, ProviderKind::Antigravity),
            true,
        )];
        // Native Antigravity model (Orca parity): only the active native host login is polled —
        // never probe stale legacy accounts.toml agy rows or switch inactive accounts.
        if cfg!(test) && !accounts::agy_native::vault_path(home, state).is_file() {
            for a in &file.accounts {
                if ProviderKind::parse(&a.provider) != Some(ProviderKind::Antigravity) {
                    continue;
                }
                let dir = PathBuf::from(&a.profile_dir);
                if dir.as_os_str().is_empty() || !dir.is_dir() {
                    continue;
                }
                profiles.push((dir, false));
            }
        }
        for (dir, host) in profiles {
            super::evict_if_credentials_changed(home, state, ProviderKind::Antigravity, &dir, host);
            let key = (home.to_path_buf(), dir);
            if lock(&CACHE)
                .get(&key)
                .is_some_and(|(at, _)| at.elapsed() < interval)
                || lock(&FAILED)
                    .get(&key)
                    .is_some_and(|at| at.elapsed() < interval)
                || lock(&PENDING).contains(&key)
            {
                continue;
            }
            // Deduplicate before authentication: host login checks may wait on
            // the macOS keychain and must run on the worker, never on Create/hook.
            if !lock(&PENDING).insert(key.clone()) {
                continue;
            }
            schedule(&key, host, state.map(Path::to_path_buf));
        }
    }

    fn record_failed(key: &Key) {
        let mut failed = lock(&FAILED);
        failed.retain(|_, at| at.elapsed() < TTL);
        if failed.len() >= 256 {
            failed.pop_first();
        }
        failed.insert(key.clone(), Instant::now());
    }

    fn should_probe(dir: &Path, host: bool) -> bool {
        super::antigravity_auth(dir, host).is_some_and(|a| a.logged_in)
    }

    fn spawn(key: &Key, host: bool, state: Option<PathBuf>) {
        let job = key.clone();
        let launched = std::thread::Builder::new()
            .name("agy-usage".into())
            .spawn(move || {
                if host
                    && let Err(err) =
                        accounts::agy_native::restore_selected_if_drifted(&job.0, state.as_deref())
                {
                    tracing::debug!(
                        error = %err,
                        "Antigravity drift restore before usage read failed"
                    );
                }
                run_agy_job(
                    &job,
                    host,
                    state.as_deref(),
                    || {
                        let file = accounts::load_file(&job.0, state.as_deref());
                        accounts::agy_native::reconcile_host_to_profiles_then(
                            &job.0,
                            &file.accounts,
                            || {
                                let ok = should_probe(&job.1, host);
                                let digest = super::credential_digest(
                                    &job.0,
                                    state.as_deref(),
                                    ProviderKind::Antigravity,
                                    &job.1,
                                    host,
                                );
                                (ok, digest)
                            },
                        )
                    },
                    || {
                        let exe = super::agy_exe()?;
                        fetch(&exe, &job.0, &job.1, host)
                    },
                );
            });
        if launched.is_err() {
            lock(&PENDING).remove(key);
        }
    }

    fn run_agy_job(
        job: &Key,
        host: bool,
        state: Option<&Path>,
        check_auth: impl FnOnce() -> (bool, Option<[u8; 32]>),
        run_fetch: impl FnOnce() -> Option<(Usage, krill_proto::usage::AccountMeters)>,
    ) {
        let direct_key = (job.0.clone(), ProviderKind::Antigravity, job.1.clone());
        let before_auth =
            super::credential_digest(&job.0, state, ProviderKind::Antigravity, &job.1, host);
        // An unauthenticated profile must never run `/usage` (it can
        // start interactive OAuth). Keep this check off request threads
        // and serialized with `agy_native` host token mutations.
        let started = Instant::now();
        let (authenticated, before_fetch) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(check_auth))
                .unwrap_or((false, before_auth));
        if started.elapsed() >= Duration::from_secs(2) {
            tracing::info!(
                host,
                elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                "agy authentication check slow"
            );
        }
        if !authenticated {
            let after =
                super::credential_digest(&job.0, state, ProviderKind::Antigravity, &job.1, host);
            if before_auth == after {
                lock(&super::CREDENTIAL_DIGESTS)
                    .insert(direct_key, (state.map(Path::to_path_buf), after));
                record_failed(job);
            }
            lock(&PENDING).remove(job);
            return;
        }
        // Orca `beginUsageRead`: snapshot the active native login before running `agy -p /usage`
        // so mid-read account switches cannot misattribute usage.
        let usage_read_login = if host {
            accounts::agy_native::AntigravityAccountService::for_host(&job.0, state)
                .begin_usage_read()
                .ok()
                .flatten()
                .and_then(|start| start.login)
        } else {
            None
        };
        let usage = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run_fetch))
            .ok()
            .flatten();
        let after =
            super::credential_digest(&job.0, state, ProviderKind::Antigravity, &job.1, host);
        if before_fetch != after {
            lock(&PENDING).remove(job);
            return;
        }
        lock(&super::CREDENTIAL_DIGESTS).insert(direct_key, (state.map(Path::to_path_buf), after));
        if let Some((usage, meters)) = usage {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .map(|d| d.as_secs());
            let mut committed_vault_id: Option<String> = None;
            if host && let Some(login) = usage_read_login.as_ref() {
                let stored = krill_proto::usage::AntigravityStoredUsage {
                    usage: usage.to_proto(),
                    meters: meters.meters.clone(),
                    updated_at: now.unwrap_or(0),
                };
                match accounts::agy_native::AntigravityAccountService::for_host(&job.0, state)
                    .finish_usage_read(login, Some(stored))
                {
                    Ok(accounts::agy_native::AntigravityUsageReadFinish::Switched) => {
                        // Native account changed mid-read; drop rather than misattribute.
                        lock(&PENDING).remove(job);
                        return;
                    }
                    Ok(accounts::agy_native::AntigravityUsageReadFinish::Committed {
                        account_id,
                        ..
                    }) => {
                        committed_vault_id = account_id;
                    }
                    Err(_) => {}
                }
            }
            lock(&FAILED).remove(job);
            super::super::meters::remember(&job.0, ProviderKind::Antigravity, &job.1, meters);
            // `/usage` 폴링에서는 런타임 훅 전용 `RATE_LIMITED`를 찍지 않는다.
            // Gemini 기본 사용량이 100% 미만으로 회복되면 기존 한도 표기를 지운다.
            if usage_max(&usage) < 100 {
                if let Some(id) = account_id_for(&job.0, state, &job.1, host) {
                    accounts::clear_rate_limited(ProviderKind::Antigravity, &id);
                }
                if let Some(vault_id) = committed_vault_id.as_deref() {
                    accounts::clear_rate_limited(ProviderKind::Antigravity, vault_id);
                }
            }
            let mut cache = lock(&CACHE);
            cache.retain(|_, (at, _)| at.elapsed() < TTL);
            if cache.len() >= 256 {
                cache.pop_first();
            }
            cache.insert(
                job.clone(),
                (
                    Instant::now(),
                    ProfileUsage {
                        usage,
                        updated_at: now,
                        ..ProfileUsage::default()
                    },
                ),
            );
        } else {
            record_failed(job);
        }
        lock(&PENDING).remove(job);
    }

    fn usage_max(usage: &Usage) -> u8 {
        usage
            .five_hour
            .as_ref()
            .map_or(0, |w| w.percent)
            .max(usage.seven_day.as_ref().map_or(0, |w| w.percent))
    }

    /// 프로필 폴더로 계정 id를 찾는다(읽기 전용). 호스트는 호스트 id다.
    fn account_id_for(home: &Path, state: Option<&Path>, dir: &Path, host: bool) -> Option<String> {
        if host {
            return Some(accounts::host_default_id(ProviderKind::Antigravity));
        }
        let file = accounts::load_file(home, state);
        file.accounts.iter().find_map(|a| {
            (ProviderKind::parse(&a.provider) == Some(ProviderKind::Antigravity)
                && Path::new(&a.profile_dir) == dir)
                .then(|| a.id.clone())
        })
    }

    /// 버전 게이트를 포함한 실조회 한 번. `exe`는 호출자가 정한다(실행은 로그인 셸 PATH의 agy,
    /// 테스트는 가짜 바이너리).
    fn fetch(
        exe: &Path,
        home: &Path,
        dir: &Path,
        host: bool,
    ) -> Option<(Usage, krill_proto::usage::AccountMeters)> {
        if latched() {
            return None;
        }
        if !version_supported(exe) {
            return None;
        }
        let mut argv: Vec<String> = Vec::new();
        if !host {
            let gemini_dir = dir.join(".gemini");
            let text = gemini_dir.to_str()?;
            argv.push(format!("--gemini_dir={text}"));
        } else if home.is_absolute()
            && let Some(text) = home.join(".gemini").to_str()
        {
            // Pass the absolute host `.gemini` dir so `agy 1.5.17` does not emit
            // `Failed to resolve GeminiDir ".gemini": path is not absolute`, while
            // keeping `ssh_connection = false` so native OS keyring stays active.
            argv.push(format!("--gemini_dir={text}"));
        }
        argv.extend(
            [
                "-p",
                "/usage",
                "--output-format",
                "json",
                "--print-timeout",
                "20s",
            ]
            .into_iter()
            .map(str::to_owned),
        );
        // `--disable-slash-commands`는 절대 붙이지 않는다(OWE-901).
        debug_assert!(!argv.iter().any(|a| a.contains("disable-slash-commands")));
        // Orca parity: native host usage runs `agy --gemini_dir=<home>/.gemini -p /usage`
        // without fake SSH_CONNECTION, letting agy 1.5.16+ read its native OS keyring (or file
        // when AGY_CLI_FORCE_FILE_TOKEN_STORAGE=1). Legacy isolated profile dirs (`!host`) force
        // file storage into `--gemini_dir`.
        let ssh_connection = !host;
        let body = run_agy(exe, &argv, ssh_connection, TIMEOUT, MAX_BYTES)?;
        let text = std::str::from_utf8(&body).ok()?;
        if has_model_turn_trace(text) {
            MODEL_TURN_LATCH.store(true, Ordering::SeqCst);
            return None;
        }
        let usage = krill_proto::usage::parse_antigravity_usage(text);
        let meters = super::super::meters::parse(ProviderKind::Antigravity, text);
        (!usage.is_empty() || !meters.meters.is_empty())
            .then_some((from_proto_snapshot(&usage), meters))
    }

    /// krill-proto 봉투를 krilld 내부 사용량으로 옮긴다(토큰·원문은 버린다).
    fn from_proto_snapshot(snap: &krill_proto::usage::Snapshot) -> Usage {
        let window = |w: Option<&krill_proto::usage::Window>| {
            w.map(|w| Window {
                percent: w.percent,
                resets_at: w.resets_at.clone(),
            })
        };
        Usage {
            five_hour: window(snap.five_hour.as_ref()),
            seven_day: window(snap.seven_day.as_ref()),
        }
    }

    #[cfg(test)]
    #[cfg(unix)]
    pub(super) fn fetch_for_tests(exe: &Path, dir: &Path, host: bool) -> Option<Usage> {
        fetch(exe, Path::new(""), dir, host).map(|(usage, _)| usage)
    }

    #[cfg(test)]
    #[cfg(unix)]
    pub(super) fn probe_version_for_tests(exe: &Path) -> bool {
        version_supported(exe)
    }

    /// `agy --version` 첫 `X.Y.Z`가 1.1.11 이상이면 참. 모르면 거짓(건너뜀).
    /// 캐시 키는 (실행 경로, mtime, 버전 문자열)이라 업그레이드하면 자동으로 다시 본다.
    fn version_supported(exe: &Path) -> bool {
        let (mtime, len) = std::fs::symlink_metadata(exe)
            .and_then(|m| {
                m.modified().map(|t| {
                    (
                        t.duration_since(std::time::UNIX_EPOCH)
                            .map_or(0, |d| d.as_secs()),
                        m.len(),
                    )
                })
            })
            .unwrap_or((0, 0));
        let version = version_string(exe, mtime, len);
        if let Some(cached) = lock(&VERSION_CACHE)
            .get(&(exe.to_path_buf(), mtime, version.clone()))
            .map(|(_, supported)| *supported)
        {
            return cached;
        }
        let supported = parse_version(&version).is_some_and(|v| v >= MIN_VERSION);
        let mut cache = lock(&VERSION_CACHE);
        if cache.len() >= 64 {
            cache.pop_first();
        }
        cache.insert(
            (exe.to_path_buf(), mtime, version),
            (Instant::now(), supported),
        );
        supported
    }

    /// 버전 문자열 조회(바이너리 식별용 캐시). 내용은 파싱 전 원문 그대로 둔다.
    fn version_string(exe: &Path, mtime: u64, len: u64) -> String {
        if let Some(hit) = lock(&VERSION_TEXT_CACHE).get(&(exe.to_path_buf(), mtime, len)) {
            return hit.clone();
        }
        let text = run_agy(
            exe,
            &["--version".to_owned()],
            true,
            VERSION_TIMEOUT,
            64 * 1024,
        )
        .and_then(|b| String::from_utf8(b).ok());
        let Some(text) = text.filter(|s| parse_version(s).is_some()) else {
            // A failed/partial cold-start probe says nothing about the installed
            // version. Retry at the next usage poll instead of caching failure
            // until the executable is replaced.
            return String::new();
        };
        // 키 팽창 방지: 앞 64글자만 쓴다(버전 표기는 앞에 있다).
        let text = text.chars().take(64).collect::<String>();
        let mut cache = lock(&VERSION_TEXT_CACHE);
        if cache.len() >= 64 {
            cache.pop_first();
        }
        cache.insert((exe.to_path_buf(), mtime, len), text.clone());
        text
    }

    #[cfg(test)]
    #[cfg(unix)]
    pub(crate) fn version_text_for_guard(exe: &Path) -> String {
        let (mtime, len) = std::fs::symlink_metadata(exe)
            .and_then(|m| {
                m.modified().map(|t| {
                    (
                        t.duration_since(std::time::UNIX_EPOCH)
                            .map_or(0, |d| d.as_secs()),
                        m.len(),
                    )
                })
            })
            .unwrap_or((0, 0));
        version_string(exe, mtime, len)
    }

    type VersionKey = (PathBuf, u64, String);
    static VERSION_CACHE: Mutex<BTreeMap<VersionKey, (Instant, bool)>> =
        Mutex::new(BTreeMap::new());
    static VERSION_TEXT_CACHE: Mutex<BTreeMap<(PathBuf, u64, u64), String>> =
        Mutex::new(BTreeMap::new());

    /// 출력에서 첫 `X.Y.Z`를 찾는다. 인덱싱 없이 `.get()`으로만 읽는다.
    fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
        let bytes = text.as_bytes();
        let mut pos = 0;
        while pos < bytes.len() {
            if !bytes.get(pos).is_some_and(u8::is_ascii_digit) {
                pos += 1;
                continue;
            }
            let mut parts = [0u64; 3];
            let mut cur = pos;
            let mut ok = true;
            for (idx, slot) in parts.iter_mut().enumerate() {
                let start = cur;
                while bytes.get(cur).is_some_and(u8::is_ascii_digit) {
                    cur += 1;
                }
                if start == cur {
                    ok = false;
                    break;
                }
                *slot = text.get(start..cur)?.parse().ok()?;
                if idx < 2 {
                    if bytes.get(cur) != Some(&b'.') {
                        ok = false;
                        break;
                    }
                    cur += 1;
                }
            }
            if ok {
                let [first, second, third] = parts;
                return Some((first, second, third));
            }
            pos += 1;
        }
        None
    }

    const NUM_TURNS_PAT: &str = "\"num_turns\"";

    /// 모델 턴 흔적(`num_turns`>0). 파싱되면 재귀 탐색, 아니면 `"num_turns":<0이 아닌 숫자>`.
    fn has_model_turn_trace(text: &str) -> bool {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(text) {
            return contains_num_turns(&value);
        }
        let mut rest = text;
        while let Some(found) = rest.find(NUM_TURNS_PAT) {
            let Some(tail) = rest.get(found + NUM_TURNS_PAT.len()..) else {
                return false;
            };
            rest = tail;
            let after = tail.trim_start_matches([' ', '\t', '\r', '\n']);
            let Some(num) = after.strip_prefix(':') else {
                continue;
            };
            let num = num.trim_start_matches([' ', '\t', '\r', '\n']);
            if let Some(d) = num.as_bytes().first()
                && d.is_ascii_digit()
                && *d != b'0'
            {
                return true;
            }
        }
        false
    }

    fn contains_num_turns(value: &serde_json::Value) -> bool {
        match value {
            serde_json::Value::Object(map) => map.iter().any(|(k, v)| {
                (k == "num_turns"
                    && match v {
                        serde_json::Value::Number(n) => {
                            n.as_u64().is_some_and(|n| n > 0) || n.as_f64().is_some_and(|f| f > 0.0)
                        }
                        _ => false,
                    })
                    || contains_num_turns(v)
            }),
            serde_json::Value::Array(items) => items.iter().any(contains_num_turns),
            _ => false,
        }
    }

    /// Reason an `agy` subprocess failed when invoked through [`run_agy_cancellable`].
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) enum RunAgyError {
        /// Cancelled by [`ListingGate`] before an account sign-in/switch operation.
        Stopped,
        /// Non-zero exit, spawn error, timeout, or oversized stdout.
        Failed,
    }

    /// Error returned when a model listing is refused or stopped by [`ListingGate`] (Orca `#46647`).
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) struct ListingStoppedError;

    struct ListingGateState {
        active_ops: usize,
        generation: u64,
        next_id: u64,
        in_flight: BTreeMap<u64, std::sync::Arc<std::sync::atomic::AtomicBool>>,
    }

    static LISTING_GATE: std::sync::LazyLock<(Mutex<ListingGateState>, std::sync::Condvar)> =
        std::sync::LazyLock::new(|| {
            (
                Mutex::new(ListingGateState {
                    active_ops: 0,
                    generation: 0,
                    next_id: 1,
                    in_flight: BTreeMap::new(),
                }),
                std::sync::Condvar::new(),
            )
        });

    /// RAII registration for one in-flight `agy` model-catalog listing.
    pub(crate) struct ListingGuard {
        id: u64,
        generation: u64,
        cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }

    impl ListingGuard {
        pub(crate) fn cancel_flag(&self) -> &std::sync::atomic::AtomicBool {
            &self.cancel
        }

        pub(crate) fn generation(&self) -> u64 {
            self.generation
        }

        pub(crate) fn is_stopped(&self) -> bool {
            self.cancel.load(std::sync::atomic::Ordering::Acquire)
        }
    }

    impl Drop for ListingGuard {
        fn drop(&mut self) {
            let (mtx, cvar) = &*LISTING_GATE;
            let mut st = lock(mtx);
            st.in_flight.remove(&self.id);
            if st.in_flight.is_empty() {
                cvar.notify_all();
            }
        }
    }

    /// Enters the Antigravity listing launch gate. Refuses new listings while an account sign-in,
    /// token sync, or switch is running (`ListingStoppedError`).
    pub(crate) fn enter_listing() -> Result<ListingGuard, ListingStoppedError> {
        let (mtx, _) = &*LISTING_GATE;
        let mut st = lock(mtx);
        if st.active_ops > 0 {
            return Err(ListingStoppedError);
        }
        let id = st.next_id;
        st.next_id = st.next_id.saturating_add(1);
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        st.in_flight.insert(id, std::sync::Arc::clone(&cancel));
        Ok(ListingGuard {
            id,
            generation: st.generation,
            cancel,
        })
    }

    pub(crate) fn current_listing_generation() -> u64 {
        let (mtx, _) = &*LISTING_GATE;
        lock(mtx).generation
    }

    /// Stops all in-flight `agy` model listings, refuses new listings while `op` runs, and clears
    /// stale model catalog entries afterward so a stale server cannot race with or delete a new
    /// token (Orca `fcc3027d` / `#46647`).
    pub(crate) fn run_account_op<T>(op: impl FnOnce() -> T) -> T {
        struct OpGuard;
        impl Drop for OpGuard {
            fn drop(&mut self) {
                let (mtx, cvar) = &*LISTING_GATE;
                let mut st = lock(mtx);
                st.active_ops = st.active_ops.saturating_sub(1);
                cvar.notify_all();
            }
        }
        let (mtx, cvar) = &*LISTING_GATE;
        {
            let mut st = lock(mtx);
            st.active_ops = st.active_ops.saturating_add(1);
            st.generation = st.generation.saturating_add(1);
            for flag in st.in_flight.values() {
                flag.store(true, std::sync::atomic::Ordering::Release);
            }
            let deadline = Instant::now() + Duration::from_secs(2);
            while !st.in_flight.is_empty() {
                let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                if rem.is_zero() {
                    break;
                }
                let (next, res) = cvar
                    .wait_timeout(st, rem)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                st = next;
                if res.timed_out() {
                    break;
                }
            }
        }
        let _guard = OpGuard;
        let out = op();
        crate::mobile::evict_agy_models_cache();
        out
    }

    /// agy 한 번 실행. 타임아웃·출력 상한·취소 플래그를 지킨다. 파이프 교착을 피하려고 stdout은 별도 스레드에서 읽는다.
    pub(crate) fn run_agy_cancellable(
        exe: &Path,
        args: &[String],
        ssh_connection: bool,
        timeout: Duration,
        max_bytes: u64,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<Vec<u8>, RunAgyError> {
        if cancel.load(std::sync::atomic::Ordering::Acquire) {
            return Err(RunAgyError::Stopped);
        }
        let mut cmd = krill_proto::os::background_command(exe);
        cmd.args(args)
            .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if ssh_connection {
            cmd.env("SSH_CONNECTION", "krill")
                .env("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "1");
        } else {
            cmd.env_remove("SSH_CONNECTION")
                .env_remove("AGY_CLI_FORCE_FILE_TOKEN_STORAGE");
        }
        let mut child = crate::child::spawn(crate::child::own_group(&mut cmd))
            .map_err(|_| RunAgyError::Failed)?;
        let stdout = child.stdout.take().ok_or(RunAgyError::Failed)?;
        let reader = std::thread::Builder::new()
            .name("agy-read".into())
            .spawn(move || {
                use std::io::Read as _;
                let mut buf = Vec::new();
                let limit = max_bytes.saturating_add(1);
                stdout.take(limit).read_to_end(&mut buf).ok()?;
                (u64::try_from(buf.len()).ok()? <= max_bytes).then_some(buf)
            })
            .map_err(|_| RunAgyError::Failed)?;
        let deadline = Instant::now() + timeout;
        let mut stopped = false;
        let ok = loop {
            if cancel.load(std::sync::atomic::Ordering::Acquire) {
                stopped = true;
                break false;
            }
            match child.try_wait() {
                Ok(Some(status)) => break status.success(),
                Ok(None) if Instant::now() >= deadline => break false,
                Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                _ => break false,
            }
        };
        // Drop the job/group before joining stdout so lingering grandchild helpers cannot block EOF.
        drop(child);
        if stopped || cancel.load(std::sync::atomic::Ordering::Acquire) {
            drop(reader.join());
            return Err(RunAgyError::Stopped);
        }
        if !ok {
            drop(reader.join());
            return Err(RunAgyError::Failed);
        }
        reader.join().ok().flatten().ok_or(RunAgyError::Failed)
    }

    /// agy 한 번 실행. 타임아웃·출력 상한을 지킨다. 파이프 교착을 피하려고 stdout은 별도 스레드에서 읽는다.
    pub(crate) fn run_agy(
        exe: &Path,
        args: &[String],
        ssh_connection: bool,
        timeout: Duration,
        max_bytes: u64,
    ) -> Option<Vec<u8>> {
        let never = std::sync::atomic::AtomicBool::new(false);
        run_agy_cancellable(exe, args, ssh_connection, timeout, max_bytes, &never).ok()
    }

    // 가짜 agy 실행 파일(셸 스크립트·실행 권한)을 쓰므로 unix 전용이다.
    #[cfg(test)]
    #[cfg(unix)]
    mod tests {
        use std::os::unix::fs::PermissionsExt as _;

        use super::*;
        use crate::session::lock;

        /// 래치·캐시는 프로세스 전역이라 agy 테스트끼리 직렬화한다.
        static SERIAL: Mutex<()> = Mutex::new(());

        fn serial() -> std::sync::MutexGuard<'static, ()> {
            lock(&SERIAL)
        }

        fn write_fake_agy(dir: &std::path::Path, name: &str, script: &str) -> PathBuf {
            let exe = dir.join(name);
            std::fs::write(&exe, script).unwrap();
            std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
            exe
        }

        #[test]
        fn refresh_queues_authentication_without_waiting_or_launching_duplicates() {
            let _serial = serial();
            reset_latch_for_tests();
            let home =
                std::env::temp_dir().join(format!("agy-auth-schedule-{}", std::process::id()));
            let file = accounts::AccountsFile::default();
            let mut scheduled = Vec::new();
            // No credentials: refresh must still queue the auth check, rather than
            // synchronously querying the keychain before it can schedule the job.
            for _ in 0..2 {
                refresh_with(
                    &home,
                    None,
                    &file,
                    Duration::from_secs(300),
                    |key, host, _| {
                        scheduled.push((key.clone(), host));
                    },
                );
            }
            let key = (
                home.clone(),
                accounts::host_default_dir(&home, ProviderKind::Antigravity),
            );
            let pending = lock(&PENDING).contains(&key);
            reset_latch_for_tests();
            assert_eq!(scheduled, vec![(key, true)]);
            assert!(
                pending,
                "authentication must be deduplicated while it is queued"
            );
        }

        #[test]
        fn signed_out_auth_worker_caches_failure_until_credentials_change_or_evict() {
            let _serial = serial();
            reset_latch_for_tests();
            let root =
                std::env::temp_dir().join(format!("agy-auth-signed-out-{}", std::process::id()));
            std::fs::remove_dir_all(&root).ok();
            let home = root.join("home");
            let profile = root.join("profile");
            std::fs::create_dir_all(profile.join(".gemini/antigravity-cli")).unwrap();
            let key = (home.clone(), profile.clone());
            assert!(lock(&PENDING).insert(key.clone()));
            spawn(&key, false, None);
            let deadline = Instant::now() + Duration::from_secs(2);
            while lock(&PENDING).contains(&key) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(
                !lock(&PENDING).contains(&key),
                "signed-out authentication must release its job"
            );
            assert!(
                lock(&FAILED).contains_key(&key),
                "signed-out profile must be cached in FAILED to avoid re-spawning every poll"
            );
            let mut file = accounts::AccountsFile::default();
            file.accounts.push(accounts::StoredAccount {
                id: "agy-signed-out".into(),
                provider: "agy".into(),
                label: "SignedOut".into(),
                email: None,
                profile_dir: profile.display().to_string(),
            });
            let mut scheduled = Vec::new();
            refresh_with(&home, None, &file, Duration::from_secs(300), |k, _, _| {
                scheduled.push(k.clone());
            });
            assert!(
                !scheduled.contains(&key),
                "cached unauthenticated profile must not re-schedule within interval"
            );
            // Logging in writes the OAuth token; credential digest change must evict FAILED immediately.
            std::fs::write(
                profile.join(".gemini/antigravity-cli/antigravity-oauth-token"),
                br#"{"auth_method":"consumer","token":{"access_token":"fresh"}}"#,
            )
            .unwrap();
            scheduled.clear();
            refresh_with(&home, None, &file, Duration::from_secs(300), |k, _, _| {
                scheduled.push(k.clone());
            });
            assert!(
                scheduled.contains(&key),
                "a subsequent login must immediately evict FAILED and re-schedule"
            );
            reset_latch_for_tests();
            std::fs::remove_dir_all(root).ok();
        }

        const USAGE_ENVELOPE: &str = r#"{
          "status": "SUCCESS",
          "command": {"name": "usage", "data": {"groups": [
            {"name": "Gemini Models", "buckets": [
              {"id": "g-5h", "window": "5h", "remaining_fraction": 0.65, "reset_time": "2026-10-16T15:00:00Z"},
              {"id": "g-wk", "window": "weekly", "remaining_fraction": 0.20, "reset_time": "2026-10-22T00:00:00Z"}
            ]}
          ]}}
        }"#;

        /// 가짜 agy: `--version`은 버전 출력, 그 밖은 인자·환경 검증 뒤 봉투 출력.
        /// 프로필(`--gemini_dir=*`)은 `SSH_CONNECTION=krill` + `AGY_CLI_FORCE_FILE_TOKEN_STORAGE=1`을 요구하고,
        /// 호스트 조회는 가짜 `SSH_CONNECTION=krill` 없이 네이티브로 실행하며 항상 `AGY_CLI_DISABLE_AUTO_UPDATE=true`다.
        fn usage_script(version: &str, body: &str) -> String {
            format!(
                "#!/bin/sh\n\
                 if [ \"$1\" = '--version' ]; then printf '%s\\n' '{version}'; exit 0; fi\n\
                 [ \"$AGY_CLI_DISABLE_AUTO_UPDATE\" = true ] || exit 2\n\
                 case \" $* \" in *'--disable-slash-commands'*) exit 4;; esac\n\
                 case \"$1\" in\n\
                   --gemini_dir=*) [ \"$SSH_CONNECTION\" = krill ] && [ \"$AGY_CLI_FORCE_FILE_TOKEN_STORAGE\" = 1 ] || exit 3; shift;;\n\
                   *) [ \"$SSH_CONNECTION\" != krill ] || exit 3;;\n\
                 esac\n\
                 [ \"$1 $2 $3 $4 $5 $6\" = '-p /usage --output-format json --print-timeout 20s' ] || exit 5\n\
                 printf '%s' '{body}'\n",
            )
        }

        #[test]
        fn failed_version_probe_is_retried_without_reinstalling_agy() {
            let _serial = serial();
            reset_latch_for_tests();
            let root =
                std::env::temp_dir().join(format!("agy-version-retry-{}", std::process::id()));
            std::fs::create_dir_all(&root).unwrap();
            let ready = root.join("ready");
            let exe = write_fake_agy(
                &root,
                "agy",
                &format!(
                    "#!/bin/sh\n[ -f '{}' ] || exit 1\nprintf 'agy 1.1.11\\n'\n",
                    ready.display()
                ),
            );
            assert!(!probe_version_for_tests(&exe));
            std::fs::write(&ready, b"ready").unwrap();
            assert!(
                probe_version_for_tests(&exe),
                "a transient launch failure must not disable usage until the binary changes"
            );
            std::fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn version_gate_parses_first_triplet_and_rejects_old_or_unknown() {
            let _serial = serial();
            reset_latch_for_tests();
            let root = std::env::temp_dir().join(format!("owe901-agy-ver-{}", std::process::id()));
            std::fs::remove_dir_all(&root).ok();
            std::fs::create_dir_all(&root).unwrap();
            let old = write_fake_agy(&root, "agy-old", "#!/bin/sh\necho 'agy 1.1.10'\n");
            let min = write_fake_agy(
                &root,
                "agy-min",
                "#!/bin/sh\necho 'agy version 1.1.11 (darwin arm64)'\n",
            );
            let new = write_fake_agy(&root, "agy-new", "#!/bin/sh\necho '2.0.0'\n");
            let unknown =
                write_fake_agy(&root, "agy-unknown", "#!/bin/sh\necho 'no version here'\n");
            let failing = write_fake_agy(&root, "agy-fail", "#!/bin/sh\nexit 1\n");
            assert!(!probe_version_for_tests(&old));
            assert!(probe_version_for_tests(&min));
            assert!(probe_version_for_tests(&new));
            assert!(!probe_version_for_tests(&unknown));
            assert!(!probe_version_for_tests(&failing));
            assert!(!probe_version_for_tests(&root.join("missing")));
            assert_eq!(parse_version("agy 1.2.3-beta"), Some((1, 2, 3)));
            assert_eq!(parse_version(""), None);
            std::fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn live_query_checks_env_and_flags_then_parses_envelope() {
            let _serial = serial();
            reset_latch_for_tests();
            let root = std::env::temp_dir().join(format!("owe901-agy-live-{}", std::process::id()));
            std::fs::remove_dir_all(&root).ok();
            std::fs::create_dir_all(&root).unwrap();
            let exe = write_fake_agy(&root, "agy", &usage_script("agy 1.1.11", USAGE_ENVELOPE));
            assert!(probe_version_for_tests(&exe));
            // 프로필 조회는 `--gemini_dir=<profile>/.gemini`을 붙인다.
            let profile = root.join("profile");
            std::fs::create_dir_all(&profile).unwrap();
            let usage = fetch_for_tests(&exe, &profile, false).unwrap();
            assert_eq!(usage.five_hour.unwrap().percent, 35);
            assert_eq!(usage.seven_day.unwrap().percent, 80);
            // 호스트 조회는 플래그 없이 뜬다.
            let usage = fetch_for_tests(&exe, &root, true).unwrap();
            assert_eq!(usage.five_hour.unwrap().percent, 35);
            // 오래된 버전이면 건너뛴다.
            let old = write_fake_agy(
                &root,
                "agy-old",
                &usage_script("agy 1.1.10", USAGE_ENVELOPE),
            );
            assert!(fetch_for_tests(&old, &profile, false).is_none());
            std::fs::remove_dir_all(root).unwrap();
        }

        /// 로그인 안 된 agy는 `/usage`가 대화형 로그인을 띄우므로 조회 대상이 아니다(설 실기).
        #[test]
        fn probe_only_logged_in_profiles() {
            let root = std::env::temp_dir().join(format!("agy-probe-gate-{}", std::process::id()));
            std::fs::remove_dir_all(&root).ok();
            let host_dir = root.join("home/.gemini/antigravity-cli");
            std::fs::create_dir_all(&host_dir).unwrap();
            assert!(
                !should_probe(&host_dir, true),
                "host without token or keychain"
            );
            let profile = root.join("profile");
            std::fs::create_dir_all(profile.join(".gemini/antigravity-cli")).unwrap();
            assert!(!should_probe(&profile, false), "profile without token");
            std::fs::write(
                profile.join(".gemini/antigravity-cli/antigravity-oauth-token"),
                "x",
            )
            .unwrap();
            assert!(should_probe(&profile, false));
            std::fs::write(host_dir.join("antigravity-oauth-token"), "x").unwrap();
            assert!(should_probe(&host_dir, true));
            std::fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn model_turn_trace_latches_permanently() {
            let _serial = serial();
            reset_latch_for_tests();
            let root =
                std::env::temp_dir().join(format!("owe901-agy-latch-{}", std::process::id()));
            std::fs::remove_dir_all(&root).ok();
            std::fs::create_dir_all(&root).unwrap();
            assert!(!latched());
            let turning = write_fake_agy(
                &root,
                "agy-turn",
                &usage_script(
                    "agy 1.1.11",
                    r#"{"command":{"name":"usage"},"num_turns":2}"#,
                ),
            );
            assert!(fetch_for_tests(&turning, &root, true).is_none());
            assert!(latched());
            // 래치 뒤에는 정상 봉투도 조회하지 않는다.
            let good = write_fake_agy(
                &root,
                "agy-good",
                &usage_script("agy 1.1.11", USAGE_ENVELOPE),
            );
            assert!(fetch_for_tests(&good, &root, true).is_none());
            assert!(cached(&root, &root).is_none());
            // 순수 함수 수준 확인.
            assert!(has_model_turn_trace(r#"{"a":{"num_turns":1}}"#));
            assert!(!has_model_turn_trace(USAGE_ENVELOPE));
            assert!(!has_model_turn_trace(r#"{"num_turns":0}"#));
            assert!(!has_model_turn_trace("not json at all"));
            reset_latch_for_tests();
            assert!(!latched());
            std::fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn output_over_cap_is_rejected() {
            let _serial = serial();
            reset_latch_for_tests();
            let root = std::env::temp_dir().join(format!("owe901-agy-cap-{}", std::process::id()));
            std::fs::remove_dir_all(&root).ok();
            std::fs::create_dir_all(&root).unwrap();
            let big = write_fake_agy(
                &root,
                "agy-big",
                "#!/bin/sh\nif [ \"$1\" = '--version' ]; then echo 'agy 1.1.11'; exit 0; fi\nhead -c 600000 /dev/zero | tr '\\0' 'x'\n",
            );
            assert!(probe_version_for_tests(&big));
            assert!(fetch_for_tests(&big, &root, true).is_none());
            std::fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn host_auth_falls_back_to_token_file_without_reading_it() {
            let _serial = serial();
            reset_latch_for_tests();
            let root = std::env::temp_dir().join(format!("owe901-agy-auth-{}", std::process::id()));
            std::fs::remove_dir_all(&root).ok();
            // 단위 테스트의 키체인은 항상 비어 있다. 토큰 파일만으로 호스트 로그인이 선다.
            let host = root.join("home").join(".gemini").join("antigravity-cli");
            std::fs::create_dir_all(&host).unwrap();
            assert!(super::super::antigravity_auth(&host, true).is_none());
            let token = host.join("antigravity-oauth-token");
            std::fs::write(&token, b"fixture-only-exists").unwrap();
            assert!(
                super::super::antigravity_auth(&host, true)
                    .unwrap()
                    .logged_in
            );
            // 프로필 판정은 공유 헬퍼와 같다.
            let profile = root.join("profile");
            std::fs::create_dir_all(&profile).unwrap();
            assert!(
                !super::super::antigravity_auth(&profile, false)
                    .unwrap()
                    .logged_in
            );
            let profile_token = profile.join(".gemini/antigravity-cli/antigravity-oauth-token");
            std::fs::create_dir_all(profile_token.parent().unwrap()).unwrap();
            std::fs::write(&profile_token, b"fixture").unwrap();
            assert!(
                super::super::antigravity_auth(&profile, false)
                    .unwrap()
                    .logged_in
            );
            assert_eq!(
                std::fs::read(&token).unwrap(),
                b"fixture-only-exists",
                "the check must not read the contents"
            );
            std::fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn agy_job_discards_stale_failure_and_usage_on_login_and_logout_transitions() {
            let _serial = serial();
            reset_latch_for_tests();
            let root =
                std::env::temp_dir().join(format!("dc45-agy-transitions-{}", std::process::id()));
            std::fs::remove_dir_all(&root).ok();
            let home = root.join("home");
            let profile = root.join("profile");
            let token_path = profile.join(".gemini/antigravity-cli/antigravity-oauth-token");
            std::fs::create_dir_all(token_path.parent().unwrap()).unwrap();
            let key = (home.clone(), profile.clone());
            let direct_key = (home.clone(), ProviderKind::Antigravity, profile.clone());

            // 1. None -> Some during !authenticated must not store FAILED or CREDENTIAL_DIGESTS.
            lock(&PENDING).insert(key.clone());
            run_agy_job(
                &key,
                false,
                None,
                || {
                    std::fs::write(
                        &token_path,
                        br#"{"auth_method":"consumer","token":{"access_token":"new-login"}}"#,
                    )
                    .unwrap();
                    (false, None)
                },
                || panic!("unauthenticated path must not invoke fetch"),
            );
            assert!(!lock(&PENDING).contains(&key));
            assert!(
                !lock(&FAILED).contains_key(&key),
                "stale unauthenticated failure must not be cached after concurrent login"
            );
            assert!(!lock(&super::super::CREDENTIAL_DIGESTS).contains_key(&direct_key));

            // 2. Some -> None during fetch must not cache logged-out account's usage.
            let before_digest = super::super::credential_digest(
                &home,
                None,
                ProviderKind::Antigravity,
                &profile,
                false,
            );
            assert!(before_digest.is_some());
            lock(&PENDING).insert(key.clone());
            run_agy_job(
                &key,
                false,
                None,
                || (true, before_digest),
                || {
                    std::fs::remove_file(&token_path).unwrap();
                    Some((
                        Usage {
                            five_hour: Some(Window {
                                percent: 42,
                                resets_at: None,
                            }),
                            seven_day: None,
                        },
                        krill_proto::usage::AccountMeters::default(),
                    ))
                },
            );
            assert!(!lock(&PENDING).contains(&key));
            assert!(
                !lock(&CACHE).contains_key(&key),
                "stale usage from logged-out account must not be cached"
            );
            assert!(!lock(&super::super::CREDENTIAL_DIGESTS).contains_key(&direct_key));

            lock(&super::super::CREDENTIAL_DIGESTS).remove(&direct_key);
            reset_latch_for_tests();
            std::fs::remove_dir_all(root).ok();
        }
    }
}

/// `PATH`에서 agy를 찾는다(테스트·오프라인에서는 호출하지 않는다).
#[cfg(not(test))]
pub(crate) fn agy_exe() -> Option<PathBuf> {
    use krill_proto::os::ffi::OsStrExt as _;
    let path = std::ffi::OsStr::from_bytes(crate::shell::login_path());
    krill_proto::agent::which("agy", path)
}

#[cfg(test)]
pub(crate) fn agy_exe() -> Option<PathBuf> {
    None
}

#[cfg(test)]
pub(crate) mod failure_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_usage_failure_diagnostics_distinguish_stages_without_body_or_tokens() {
        let reason = |result: Fetched| match result {
            Fetched::Failed(reason) => reason,
            _ => panic!("expected failed usage"),
        };
        let token = "fixture-token-never-in-diagnostic";
        let body = b"fixture-response-never-in-diagnostic";
        for code in [401, 403, 500] {
            let failure = reason(fetch_usage(ProviderKind::Claude, token, None, |_| {
                Some((code, None, body.to_vec().into()))
            }));
            assert_eq!(failure, Failure::Http(code));
            assert!(failure.detail().contains(&code.to_string()));
            assert!(!failure.detail().contains(token));
            assert!(!failure.detail().contains("fixture-response"));
        }
        assert_eq!(
            reason(fetch_usage(ProviderKind::Claude, token, None, |_| None)),
            Failure::Transport
        );
        assert_eq!(
            reason(fetch_usage(ProviderKind::Claude, token, None, |_| Some((
                200,
                None,
                body.to_vec().into()
            )))),
            Failure::Response
        );
        assert_eq!(
            reason(fetch_usage(
                ProviderKind::Claude,
                "bad\ntoken",
                None,
                |_| panic!("invalid credentials must not reach transport")
            )),
            Failure::Request
        );
        assert!(
            matches!(fetch_usage(ProviderKind::Claude, token, None, |_| Some((429, Some(Duration::from_secs(123)), body.to_vec().into()))), Fetched::RateLimited(Some(wait)) if wait == Duration::from_secs(123))
        );
        assert!(
            matches!(fetch_usage(ProviderKind::Claude, token, None, |_| Some((200, None, br#"{"five_hour":{"utilization":42}}"#.to_vec().into()))), Fetched::Usage(usage, _) if usage.five_hour.as_ref().unwrap().percent == 42)
        );
    }

    #[test]
    fn direct_usage_failure_detail_reaches_host_account_snapshot() {
        let root =
            std::env::temp_dir().join(format!("usage-diagnostic-snapshot-{}", std::process::id()));
        let home = root.join("home");
        let state = root.join("state");
        let dir = accounts::host_default_dir(&home, ProviderKind::Claude);
        std::fs::create_dir_all(&dir).unwrap();
        let key = (home.clone(), ProviderKind::Claude, dir);
        for reason in [
            Failure::Expired,
            Failure::Credentials,
            Failure::Request,
            Failure::Transport,
            Failure::Http(401),
            Failure::Http(403),
            Failure::Response,
            Failure::Internal,
        ] {
            mark_failed(&mut lock(&CACHE), &key, Some(123), reason);
            let snap = accounts::refresh_accounts(&home, Some(&state));
            let status = snap.status_for("claude-host").unwrap();
            assert_eq!(status.status, krill_proto::usage::AccountStatus::Error);
            assert_eq!(status.detail.as_deref(), Some(reason.detail().as_str()));
            assert_eq!(status.updated_at, Some(123));
            assert!(
                snap.accounts
                    .iter()
                    .find(|a| a.id == "claude-host")
                    .unwrap()
                    .usage
                    .is_empty()
            );
        }
        lock(&CACHE).remove(&key);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn malformed_claude_sources_do_not_mask_current_file_credentials() {
        let root =
            std::env::temp_dir().join(format!("claude-source-fallback-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let primary = root.join(".credentials.json");
        let fallback = root.join("credentials.json");
        let valid = br#"{"claudeAiOauth":{"accessToken":"current-fixture-only"}}"#;
        std::fs::write(&fallback, valid).unwrap();
        for broken in [
            b"not json".as_slice(),
            b"{}",
            br#"{"claudeAiOauth":{}}"#,
            br#"{"claudeAiOauth":{"accessToken":""}}"#,
        ] {
            std::fs::write(&primary, broken).unwrap();
            let found =
                claude_credentials_at(&root, true, |_, _| Some(broken.to_vec().into()), 0).unwrap();
            assert_eq!(&*found.0, "current-fixture-only");
            assert_eq!(std::fs::read(&primary).unwrap(), broken);
            assert_eq!(std::fs::read(&fallback).unwrap(), valid);
        }
        // 정상 키체인은 기존 우선순위를 유지한다.
        let from_keychain = claude_credentials_at(
            &root,
            true,
            |_, _| {
                Some(
                    br#"{"claudeAiOauth":{"accessToken":"keychain-fixture-only"}}"#
                        .to_vec()
                        .into(),
                )
            },
            0,
        )
        .unwrap();
        assert_eq!(&*from_keychain.0, "keychain-fixture-only");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn failed_refresh_retains_last_good_value_and_success_time_until_normal_ttl() {
        let key = (
            PathBuf::from("/failed-home"),
            ProviderKind::Claude,
            PathBuf::from("/failed-home/.claude"),
        );
        let at = Instant::now();
        let good = ProfileUsage {
            usage: Usage {
                five_hour: Some(Window {
                    percent: 42,
                    resets_at: None,
                }),
                seven_day: None,
            },
            updated_at: Some(100),
            ..ProfileUsage::default()
        };
        let mut cache = BTreeMap::from([(key.clone(), (at, good.clone()))]);
        for now in [200, 300] {
            mark_failed(&mut cache, &key, Some(now), Failure::Internal);
            let (kept_at, kept) = &cache[&key];
            assert_eq!(*kept_at, at);
            assert_eq!(kept.usage, good.usage);
            assert_eq!(kept.updated_at, Some(100));
            assert!(kept.stale);
            assert_eq!(kept.error.as_deref(), Some("Refresh failed"));
        }
        // 반복 실패는 마지막 성공 시각을 갱신하거나 정상 TTL을 하루로 늘리지 않는다.
        let expired_at = at.checked_sub(CACHE_TTL + Duration::from_secs(1)).unwrap();
        cache.get_mut(&key).unwrap().0 = expired_at;
        assert!(!alive(expired_at, &cache[&key].1));
        mark_failed(&mut cache, &key, Some(400), Failure::Internal);
        assert!(cache[&key].1.usage.is_empty());
        assert_eq!(cache[&key].1.updated_at, Some(400));
        assert_eq!(cache[&key].1.error.as_deref(), Some("Refresh failed"));
    }

    #[test]
    fn legacy_direct_usage_opt_out_does_not_hide_refresh_failures() {
        let root =
            std::env::temp_dir().join(format!("usage-disabled-completion-{}", std::process::id()));
        let home = root.join("home");
        let state = root.join("state");
        let key = (home.clone(), ProviderKind::Claude, home.join(".claude"));
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(state.join("accounts.toml"), "direct_usage = false\n").unwrap();
        lock(&PENDING).insert(key.clone());
        // 사용량은 항상 자동 수집한다. 구버전 opt-out은 완료 오류를 숨기지 않는다.
        spawn(&key, true, Some(state));
        let deadline = Instant::now() + Duration::from_secs(5);
        while lock(&PENDING).contains(&key) {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            lock(&CACHE)[&key].1.error.as_deref(),
            Some("Refresh failed")
        );
        assert!(lock(&RETRY).contains_key(&key));
        lock(&CACHE).remove(&key);
        lock(&RETRY).remove(&key);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn credential_files_accept_windows_bom_encodings() {
        let json = r#"{"claudeAiOauth":{"accessToken":"fixture-bom-token"}}"#;
        let mut utf8 = vec![0xef, 0xbb, 0xbf];
        utf8.extend_from_slice(json.as_bytes());
        let mut utf16le = vec![0xff, 0xfe];
        let mut utf16be = vec![0xfe, 0xff];
        for unit in json.encode_utf16() {
            utf16le.extend_from_slice(&unit.to_le_bytes());
            utf16be.extend_from_slice(&unit.to_be_bytes());
        }
        for (encoding, raw) in [("utf8", utf8), ("utf16le", utf16le), ("utf16be", utf16be)] {
            let parsed = parse_credentials(ProviderKind::Claude, &raw);
            assert_eq!(
                parsed.map(|(token, _)| token.to_string()).as_deref(),
                Some("fixture-bom-token"),
                "{encoding}"
            );
        }
    }

    /// 로그인 정보만 있는 기본 계정도 조회할 수 있다. HTTP 대신 로컬 fixture를 읽어
    /// 실제 OS curl 실행·stdin 설정 전달·응답 파싱을 네트워크 없이 검증한다.
    #[test]
    fn host_account_usage_uses_system_curl_without_statusline_cache() {
        let root = std::env::temp_dir().join(format!("host-usage-curl-{}", std::process::id()));
        let dir = root.join(".claude");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(".credentials.json"),
            br#"{"claudeAiOauth":{"accessToken":"host-fixture-only"}}"#,
        )
        .unwrap();
        let response = root.join("usage response.json");
        std::fs::write(
            &response,
            br#"{"five_hour":{"utilization":42},"seven_day":{"utilization":8}}"#,
        )
        .unwrap();
        let path = response.to_str().unwrap().replace('\\', "/");
        let encoded: String = path
            .bytes()
            .map(|b| {
                if b.is_ascii_alphanumeric() || b"/:-._~".contains(&b) {
                    char::from(b).to_string()
                } else {
                    format!("%{b:02X}")
                }
            })
            .collect();
        let url = format!("file://{}{encoded}", if cfg!(windows) { "/" } else { "" });
        let (token, account) = credentials(ProviderKind::Claude, &dir, true, &root, None).unwrap();
        assert_eq!(&*token, "host-fixture-only");
        let (usage, meters) = query(ProviderKind::Claude, &token, account.as_deref(), |config| {
            let config =
                Zeroizing::new(config.replace("https://api.anthropic.com/api/oauth/usage", &url));
            pipe_command(
                system_curl(),
                &[
                    "-q",
                    "--config",
                    "-",
                    "--silent",
                    "--fail",
                    "--max-time",
                    "2",
                ],
                config.as_bytes(),
            )
        })
        .unwrap();
        assert_eq!(usage.five_hour.unwrap().percent, 42);
        assert_eq!(usage.seven_day.unwrap().percent, 8);
        assert!(!meters.meters.is_empty());
        assert!(!dir.join("statusline_cache.json").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn credential_file_fallback_reads_only_the_selected_profile() {
        let root = std::env::temp_dir().join(format!("owe719-credentials-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join(".credentials.json");
        let raw = br#"{"claudeAiOauth":{"accessToken":"fixture-only"}}"#;
        std::fs::write(&path, raw).unwrap();
        let (token, _) = credentials(ProviderKind::Claude, &root, false, &root, None).unwrap();
        assert_eq!(&*token, "fixture-only");
        assert_eq!(std::fs::read(&path).unwrap(), raw);
        assert!(credentials(ProviderKind::Codex, &root, false, &root, None).is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn provider_credentials_and_headers_stay_scoped_and_read_only() {
        let (token, account) = parse_credentials(
            ProviderKind::Codex,
            br#"{"tokens":{"access_token":"test-only","account_id":"acct-1"}}"#,
        )
        .unwrap();
        assert_eq!(&*token, "test-only");
        assert_eq!(account.as_deref(), Some("acct-1"));
        assert!(
            parse_credentials(
                ProviderKind::Claude,
                br#"{"tokens":{"access_token":"wrong"}}"#
            )
            .is_none()
        );
        let config = request_config(ProviderKind::Codex, &token, account.as_deref()).unwrap();
        assert!(config.contains("request = \"GET\""));
        assert!(config.contains("ChatGPT-Account-Id: acct-1"));
        // 소진 설정도 같은 자격증명 검증·계정 스코프를 쓴다.
        let consume = consume_config(
            ProviderKind::Codex,
            &token,
            account.as_deref(),
            "55cbe0c1-71ab-4c52-b855-70746ff52",
        )
        .unwrap();
        assert!(consume.contains("rate-limit-reset-credits/consume"));
        assert!(consume.contains("request = \"POST\""));
        assert!(consume.contains("ChatGPT-Account-Id: acct-1"));
        assert!(consume.contains(
            "data = \"{\\\"redeem_request_id\\\": \\\"55cbe0c1-71ab-4c52-b855-70746ff52\\\"}\""
        ));
        assert!(consume_config(ProviderKind::Claude, &token, None, "k").is_none());
        assert!(consume_config(ProviderKind::Codex, &token, None, "bad id!").is_none());
        for invalid in ["token\r\ninjected", "token\"", "token\\"] {
            assert!(consume_config(ProviderKind::Codex, invalid, None, "k").is_none());
        }
        for invalid in ["token\r\ninjected", "token\"", "token\\"] {
            assert!(request_config(ProviderKind::Claude, invalid, None).is_none());
        }
        assert_eq!(
            claude_service(None).as_deref(),
            Some("Claude Code-credentials")
        );
        // 기대값은 Python `hashlib.sha256(b"/tmp/a").hexdigest()[:8]`. Claude Code가 찾는 키체인 이름이다.
        assert_eq!(
            claude_service(Some(Path::new("/tmp/a"))).as_deref(),
            Some("Claude Code-credentials-d9b741ea")
        );
    }

    #[test]
    fn consume_response_maps_backend_codes_and_rejects_unknown() {
        use ResetConsumeOutcome::*;
        for (code, want) in [
            ("reset", Reset),
            ("nothing_to_reset", NothingToReset),
            ("no_credit", NoCredit),
            ("already_redeemed", AlreadyRedeemed),
        ] {
            let text = format!(r#"{{"code": "{code}", "windows_reset": 2}}"#);
            assert_eq!(parse_consume_response(&text), Some((want, 2)));
        }
        assert!(parse_consume_response(r#"{"code": "reset"}"#).is_some());
        assert_eq!(
            parse_consume_response(r#"{"code": "reset"}"#),
            Some((Reset, 0))
        );
        for bad in [
            r#"{"code": "redeemed"}"#,
            "{}",
            "not json",
            r#"{"code": 7}"#,
        ] {
            assert!(parse_consume_response(bad).is_none(), "{bad}");
        }
        assert!(
            consume_config(
                ProviderKind::Codex,
                "t",
                Some("a-1"),
                "550e8400-e29b-41d4-a716-446655440000"
            )
            .is_some()
        );
        assert!(consume_config(ProviderKind::Codex, "t", None, "").is_none());
        assert!(consume_config(ProviderKind::Claude, "t", None, "abc").is_none());
    }
    #[test]
    fn antigravity_native_metadata_is_validated_without_a_model_turn() {
        use std::fmt::Write as _;

        let raw = br#"{"auth_method":"oauth","token":{"access_token":"fixture-only"}}"#;
        assert!(parse_antigravity_auth(raw).unwrap().logged_in);
        assert!(
            !parse_antigravity_auth(br#"{"auth_method":"oauth","token":{}}"#)
                .unwrap()
                .logged_in
        );
        assert!(parse_antigravity_auth(b"invalid").is_none());
        assert!(parse_antigravity_auth(b"go-keyring-encoded:7").is_none());
        let wrapped =
            b"go-keyring-base64:eyJhdXRoX21ldGhvZCI6Im9hdXRoIiwidG9rZW4iOnsiYWNjZXNzX3Rva2VuIjoiZml4dHVyZS1vbmx5In19\n";
        assert!(parse_antigravity_auth(wrapped).unwrap().logged_in);
        let native = br#"{"auth_method":"consumer","token":{"access_token":"synthetic-access"},"id_token_email":"native@example.test"}"#;
        let mut encoded = String::from("go-keyring-encoded:");
        for byte in native {
            write!(&mut encoded, "{byte:02x}").unwrap();
        }
        for raw in [native.as_slice(), encoded.as_bytes()] {
            let status = parse_antigravity_auth(raw).unwrap();
            assert!(status.logged_in);
            assert_eq!(status.identity.unwrap().email, "native@example.test");
        }
        let utf16_claude: Vec<u8> = br#"{"claudeAiOauth":{"accessToken":"utf16-token"}}"#
            .iter()
            .flat_map(|&b| [b, 0])
            .collect();
        assert_eq!(
            parse_credentials(ProviderKind::Claude, &utf16_claude)
                .unwrap()
                .0
                .as_str(),
            "utf16-token"
        );
        #[cfg(target_os = "macos")]
        assert_eq!(
            claude_service(Some(Path::new("/tmp/é"))),
            claude_service(Some(Path::new("/tmp/e\u{301}")))
        );
    }

    #[test]
    fn injected_http_reads_quota_and_maps_failures_to_unknown() {
        let (usage, meters) = query(ProviderKind::Claude, "fixture-only", None, |config| {
            assert!(config.contains("request = \"GET\""));
            assert!(config.contains("anthropic-beta: oauth-2025-04-20"));
            Some(Zeroizing::new(
                br#"{"five_hour":{"utilization":42},"seven_day":{"utilization":8}}"#.to_vec(),
            ))
        })
        .unwrap();
        assert_eq!(meters.meters.len(), 2);
        assert_eq!(usage.five_hour.unwrap().percent, 42);
        assert_eq!(usage.seven_day.unwrap().percent, 8);
        assert!(query(ProviderKind::Claude, "fixture-only", None, |_| None).is_none());
        assert!(
            query(ProviderKind::Codex, "fixture-only", None, |_| Some(
                Zeroizing::new(b"invalid response".to_vec())
            ))
            .is_none()
        );
    }

    #[test]
    fn consume_response_codes_map_to_outcomes_without_network() {
        let send_json = |status: u16, code: &str, windows: u64| {
            consume_request(
                ProviderKind::Codex,
                "fixture-only",
                Some("acct-1"),
                "k",
                |_| {
                    Ok((
                        status,
                        None,
                        Zeroizing::new(
                            format!("{{\"code\":\"{code}\",\"windows_reset\":{windows}}}")
                                .into_bytes(),
                        ),
                    ))
                },
            )
        };
        assert_eq!(
            send_json(200, "reset", 2),
            Ok((ResetConsumeOutcome::Reset, 2))
        );
        assert_eq!(
            send_json(200, "nothing_to_reset", 0),
            Ok((ResetConsumeOutcome::NothingToReset, 0))
        );
        assert_eq!(
            send_json(200, "no_credit", 0),
            Ok((ResetConsumeOutcome::NoCredit, 0))
        );
        assert_eq!(
            send_json(400, "no_credit", 0),
            Ok((ResetConsumeOutcome::NoCredit, 0))
        );
        assert_eq!(
            send_json(409, "already_redeemed", 1),
            Ok((ResetConsumeOutcome::AlreadyRedeemed, 1))
        );
        assert_eq!(
            send_json(200, "bogus", 0),
            Err(ResetConsumeError::UpstreamRejected)
        );
        for status in [401_u16, 403] {
            assert_eq!(
                send_json(status, "reset", 0),
                Err(ResetConsumeError::AuthRequired)
            );
        }
        assert_eq!(
            send_json(429, "reset", 0),
            Err(ResetConsumeError::RateLimited)
        );
        assert_eq!(
            consume_request(ProviderKind::Codex, "fixture-only", None, "k", |_| {
                Err(CurlError::TimedOut)
            }),
            Err(ResetConsumeError::TimedOut)
        );
        assert_eq!(
            consume_request(ProviderKind::Codex, "fixture-only", None, "k", |_| {
                Err(CurlError::Transport)
            }),
            Err(ResetConsumeError::Transport)
        );
        let retry_key = (
            PathBuf::from("/tmp/krill-evict-test"),
            ProviderKind::Codex,
            PathBuf::from("/tmp/krill-evict-test/.codex"),
        );
        lock(&RETRY).insert(retry_key.clone(), Retry::new());
        evict_profile(&retry_key.0, retry_key.1, &retry_key.2);
        assert!(!lock(&RETRY).contains_key(&retry_key));
        // 멱등 키는 UUID v4 형태다(서버는 불투명 키로 취급한다).
        let id = redeem_request_id().unwrap();
        assert_eq!(id.len(), 36);
        let parts: Vec<&str> = id.split('-').collect();
        assert_eq!(
            parts.iter().map(|p| p.len()).collect::<Vec<_>>(),
            [8, 4, 4, 4, 12]
        );
        assert!(
            parts
                .iter()
                .all(|p| p.bytes().all(|b| b.is_ascii_hexdigit()))
        );
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            use std::io::{Read as _, Write as _};
            let mut received = Vec::with_capacity(3);
            for (status_line, reply) in [
                (
                    "HTTP/1.1 200 OK",
                    br#"{"code":"reset","windows_reset":2}"#.as_slice(),
                ),
                ("HTTP/1.1 200 OK", br#"{"result":"reset"}"#.as_slice()),
                (
                    "HTTP/1.1 401 Unauthorized",
                    br#"{"detail":"expired"}"#.as_slice(),
                ),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut buf = [0_u8; 4096];
                let n = stream.read(&mut buf).unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                let body = req
                    .split_once("\r\n\r\n")
                    .map(|(_, b)| b.to_owned())
                    .unwrap_or_default();
                received.push(body);
                let resp = format!(
                    "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    reply.len()
                );
                stream.write_all(resp.as_bytes()).unwrap();
                stream.write_all(reply).unwrap();
            }
            received
        });
        let codex_res = consume_request(
            ProviderKind::Codex,
            "fixture-only",
            Some("acct-1"),
            &id,
            |config| {
                let config = Zeroizing::new(config.replace(
                    "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits/consume",
                    &format!("http://{addr}/consume"),
                ));
                curl_exchange(&config, "2")
            },
        );
        assert_eq!(codex_res, Ok((ResetConsumeOutcome::Reset, 2)));
        let claude_res = claude_claim_reset(
            "fixture-only",
            "12345678-1234-1234-1234-1234567890ab",
            ClaudeResetProgram::Juniper,
            |config| {
                let config = Zeroizing::new(config.replace(
                    "https://api.anthropic.com/api/organizations/12345678-1234-1234-1234-1234567890ab/reset_rate_limits",
                    &format!("http://{addr}/reset_rate_limits"),
                ));
                curl_exchange(&config, "2")
            },
        );
        assert_eq!(claude_res, Ok((ResetConsumeOutcome::Reset, 1)));
        let codex_401 = consume_request(
            ProviderKind::Codex,
            "fixture-only",
            Some("acct-1"),
            &id,
            |config| {
                let config = Zeroizing::new(config.replace(
                    "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits/consume",
                    &format!("http://{addr}/consume"),
                ));
                curl_exchange(&config, "2")
            },
        );
        assert_eq!(codex_401, Err(ResetConsumeError::AuthRequired));
        let bodies = server.join().unwrap();
        let codex_json: serde_json::Value = serde_json::from_str(&bodies[0]).unwrap();
        assert_eq!(
            codex_json.get("redeem_request_id").and_then(|v| v.as_str()),
            Some(id.as_str())
        );
        let claude_json: serde_json::Value = serde_json::from_str(&bodies[1]).unwrap();
        assert_eq!(
            claude_json.get("program").and_then(|v| v.as_str()),
            Some("juniper_tide")
        );
    }

    #[test]
    fn claude_reset_probes_detect_offer_and_count_grants() {
        // 주간 세션 리셋 제공 조건: eligible + arm=reset + available.
        assert_eq!(
            parse_juniper_status(
                r#"{"juniper_tide":{"eligible":true,"arm":"reset","available":true}}"#
            ),
            Some(true)
        );
        for body in [
            r#"{"juniper_tide":{"eligible":true,"arm":"control","available":true}}"#,
            r#"{"juniper_tide":{"eligible":false,"arm":"reset","available":true}}"#,
            r#"{"juniper_tide":{"eligible":true,"arm":"reset","available":false}}"#,
            r#"{"juniper_tide":null}"#,
        ] {
            assert_eq!(parse_juniper_status(body), Some(false), "{body}");
        }
        assert!(parse_juniper_status(r#"{"juniper_tide":{}}"#).is_some());
        assert!(parse_juniper_status("{}").is_none());
        assert!(parse_juniper_status("not json").is_none());

        // grant 합산: 사용 가능·기간 내·일시정지 아님만 센다.
        let now = 1_780_000_000;
        let grants = |inner: &str| {
            parse_cedar_status(
                &format!("{{\"cedar_ember\":{{\"eligible\":true,\"grants\":[{inner}]}}}}"),
                now,
            )
        };
        let grant = |id: &str, left: u64, extra: &str| {
            format!("{{\"id\":\"{id}\",\"resets_left\":{left},\"usable_now\":true{extra}}}")
        };
        assert_eq!(
            grants(&format!(
                "{}, {}",
                grant("a", 2, ""),
                grant("b", 1, ",\"paused\":true")
            )),
            Some(2)
        );
        // 만료·미래·사용 불가·0회는 제외한다.
        assert_eq!(
            grants(&format!(
                "{}, {}, {}, {}",
                grant("a", 1, ",\"ends_at\":\"2020-01-01T00:00:00Z\""),
                grant("b", 1, ",\"starts_at\":\"2030-01-01T00:00:00Z\""),
                grant("c", 1, ""),
                r#"{"id":"d","resets_left":3,"usable_now":false}"#,
            )),
            Some(1)
        );
        assert_eq!(
            parse_cedar_status(
                r#"{"cedar_ember":{"eligible":false,"grants":[{"id":"a","resets_left":2,"usable_now":true}]}}"#,
                now
            ),
            Some(0)
        );
        assert_eq!(parse_cedar_status(r#"{"cedar_ember":null}"#, now), Some(0));
        assert!(parse_cedar_status("{}", now).is_none());
        assert!(parse_cedar_status(r#"{"cedar_ember":{}}"#, now).is_none());
        assert!(parse_cedar_status("not json", now).is_none());

        // 프로브 설정은 고정 쿼리·검증된 토큰만 쓴다.
        let juniper = claude_probe_config("fixture-only", ClaudeResetProbe::Juniper).unwrap();
        assert!(juniper.contains("?at_wall=1&skip_spend=1"));
        let cedar = claude_probe_config("fixture-only", ClaudeResetProbe::Cedar).unwrap();
        assert!(cedar.contains("?cedar_ember=1&skip_spend=1"));
        assert!(claude_probe_config("bad\ntoken", ClaudeResetProbe::Juniper).is_none());

        // 제공 프로그램 판정: juniper 우선, 다음 cedar, 없으면 제공 없음.
        let offered = |juniper_body: &str, cedar_body: &str| {
            claude_offered_program("fixture-only", |config| {
                let body = if config.contains("at_wall") {
                    juniper_body
                } else {
                    cedar_body
                };
                Some(Zeroizing::new(body.as_bytes().to_vec()))
            })
        };
        assert_eq!(
            offered(
                r#"{"juniper_tide":{"eligible":true,"arm":"reset","available":true}}"#,
                r#"{"cedar_ember":null}"#
            ),
            Some(Some(ClaudeResetProgram::Juniper))
        );
        assert_eq!(
            offered(
                r#"{"juniper_tide":{"eligible":false}}"#,
                r#"{"cedar_ember":{"eligible":true,"grants":[{"id":"g","resets_left":1,"usable_now":true}]}}"#
            ),
            Some(Some(ClaudeResetProgram::Cedar))
        );
        assert_eq!(
            offered(r#"{"juniper_tide":null}"#, r#"{"cedar_ember":null}"#),
            Some(None)
        );
        assert_eq!(
            offered(
                "{}",
                r#"{"cedar_ember":{"eligible":true,"grants":[{"id":"g","resets_left":1,"usable_now":true}]}}"#
            ),
            Some(Some(ClaudeResetProgram::Cedar))
        );
        assert_eq!(
            claude_reset_count("fixture-only", |config| {
                let body = if config.contains("at_wall") {
                    "{}"
                } else {
                    r#"{"cedar_ember":{"eligible":true,"grants":[{"id":"g","resets_left":2,"usable_now":true}]}}"#
                };
                Some(Zeroizing::new(body.as_bytes().to_vec()))
            }),
            Some(2)
        );
        assert!(
            claude_offered_program("fixture-only", |_| None).is_none(),
            "probe failure must not look like no offer"
        );
    }

    #[test]
    fn reset_credit_probes_preserve_each_usable_grants_expiry() {
        let (count, meters) = claude_reset_credits("fixture-only", |config| {
            let body = if config.contains("at_wall") {
                r#"{"juniper_tide":{"eligible":true,"arm":"reset","available":true}}"#
            } else {
                r#"{"cedar_ember":{"eligible":true,"grants":[
                    {"resets_left":2,"usable_now":true,"ends_at":"2099-01-01T00:00:00Z"},
                    {"resets_left":1,"usable_now":true,"expires_at":"2099-02-01T00:00:00Z"},
                    {"resets_left":9,"usable_now":true,"ends_at":"2000-01-01T00:00:00Z"},
                    {"resets_left":8,"usable_now":true,"paused":true}
                ]}}"#
            };
            Some(Zeroizing::new(body.as_bytes().to_vec()))
        })
        .unwrap();
        assert_eq!(count, 4);
        assert_eq!(meters.len(), 3);
        assert_eq!(meters[0].value.as_deref(), Some("unknown"));
        assert_eq!(meters[1].value.as_deref(), Some("4070908800"));
        assert_eq!(meters[2].value.as_deref(), Some("4073587200"));
        assert_ne!(meters[0].key, meters[1].key);
    }

    #[test]
    fn claude_reset_claim_maps_business_results() {
        let claim = |status: u16, body: &str| {
            claude_claim_reset(
                "fixture-only",
                "12345678-1234-1234-1234-1234567890ab",
                ClaudeResetProgram::Juniper,
                |_| Ok((status, None, body.as_bytes().to_vec().into())),
            )
        };
        assert_eq!(
            claim(200, r#"{"result":"reset"}"#),
            Ok((ResetConsumeOutcome::Reset, 1))
        );
        assert_eq!(
            claim(200, r#"{"result":"already_used"}"#),
            Ok((ResetConsumeOutcome::AlreadyRedeemed, 0))
        );
        assert_eq!(
            claim(200, r#"{"result":"not_limited"}"#),
            Ok((ResetConsumeOutcome::NothingToReset, 0))
        );
        assert_eq!(
            claim(200, r#"{"result":"ineligible"}"#),
            Ok((ResetConsumeOutcome::NoCredit, 0))
        );
        assert_eq!(
            claim(200, r#"{"result":"unavailable"}"#),
            Ok((ResetConsumeOutcome::NoCredit, 0))
        );
        assert_eq!(
            claim(409, r#"{"result":"already_used"}"#),
            Ok((ResetConsumeOutcome::AlreadyRedeemed, 0))
        );
        assert_eq!(
            claim(200, r#"{"result":"bogus"}"#),
            Err(ResetConsumeError::UpstreamRejected)
        );
        assert_eq!(claim(200, "{}"), Err(ResetConsumeError::UpstreamRejected));
        assert_eq!(
            claim(500, r#"{"result":"reset"}"#),
            Err(ResetConsumeError::UpstreamRejected)
        );
        assert_eq!(claim(429, "{}"), Err(ResetConsumeError::RateLimited));
        assert_eq!(claim(401, "{}"), Err(ResetConsumeError::AuthRequired));
        assert_eq!(
            claude_claim_reset("bad\ntoken", "org", ClaudeResetProgram::Cedar, |_| Err(
                CurlError::Transport
            ),),
            Err(ResetConsumeError::InvalidTarget)
        );
        assert_eq!(
            claude_claim_reset(
                "fixture-only",
                "bad uuid!",
                ClaudeResetProgram::Cedar,
                |_| Err(CurlError::Transport),
            ),
            Err(ResetConsumeError::InvalidTarget)
        );
        let mut claim_cfg = String::new();
        assert_eq!(
            claude_claim_reset(
                "fixture-only",
                "12345678-1234-1234-1234-1234567890ab",
                ClaudeResetProgram::Juniper,
                |cfg| {
                    claim_cfg = cfg.to_owned();
                    Ok((200, None, br#"{"result":"reset"}"#.to_vec().into()))
                },
            ),
            Ok((ResetConsumeOutcome::Reset, 1))
        );
        assert!(claim_cfg.contains("data = \"{\\\"program\\\": \\\"juniper_tide\\\"}\""));
        let org = |body: &str| {
            claude_org_uuid("fixture-only", |_| {
                Some(Zeroizing::new(body.as_bytes().to_vec()))
            })
        };
        assert_eq!(
            org(r#"{"organization":{"uuid":"12345678-1234-1234-1234-1234567890ab"}}"#),
            Some("12345678-1234-1234-1234-1234567890ab".to_owned())
        );
        assert!(org(r#"{"organization":{}}"#).is_none());
        assert!(org("{}").is_none());
        assert!(claude_org_uuid("bad\ntoken", |_| None).is_none());
    }

    #[test]
    fn backend_windows_use_duration_not_primary_order() {
        let usage = parse_codex_backend(
            r#"{"rate_limit":{"primary_window":{"limit_window_seconds":604800,"used_percent":12.4,"reset_at":1900000000},"secondary_window":{"limit_window_seconds":18000,"used_percent":76}}}"#,
        );
        assert_eq!(usage.five_hour.unwrap().percent, 76);
        assert_eq!(usage.seven_day.unwrap().percent, 12);
        assert!(parse_codex_backend("bad").is_empty());
        assert!(parse_codex_backend(r#"{"rate_limit":{"primary_window":{"limit_window_seconds":60,"used_percent":100}}}"#).is_empty());
    }
    /// 이전 버전에서 꺼 둔 설정이 남아 있어도 자동 수집 결과를 버리지 않는다.
    #[test]
    fn legacy_disabled_setting_keeps_automatic_usage() {
        let root = std::env::temp_dir().join(format!("auto-usage-{}", std::process::id()));
        let home = root.join("home");
        let state = root.join("state");
        let dir = home.join(".claude");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        let config = accounts::config_path(&home, Some(&state));
        let raw = "direct_usage = false\n[auto_switch]\nenabled = false\n";
        std::fs::write(&config, raw).unwrap();
        let key = (home.clone(), ProviderKind::Claude, dir.clone());
        let usage = Usage {
            five_hour: Some(Window {
                percent: 42,
                resets_at: None,
            }),
            seven_day: None,
        };
        lock(&CACHE).insert(
            key.clone(),
            (
                Instant::now(),
                ProfileUsage {
                    usage: usage.clone(),
                    ..ProfileUsage::default()
                },
            ),
        );
        refresh(&home, Some(&state));
        let snap = accounts::refresh_accounts(&home, Some(&state));
        assert!(snap.connections.direct_usage);
        let host = snap
            .accounts
            .iter()
            .find(|a| a.id == "claude-host")
            .unwrap();
        assert_eq!(host.usage, usage.to_proto());
        assert_eq!(
            cached(&home, ProviderKind::Claude, &dir).unwrap().usage,
            usage
        );
        assert_eq!(std::fs::read_to_string(config).unwrap(), raw);
        lock(&CACHE).remove(&key);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// 429는 마지막 정상 값은 오래됨으로 남기고, 정상 값이 없을 때는 제한 이유를 보존한다.
    #[test]
    fn rate_limit_keeps_last_good_usage_as_stale() {
        let key = (
            PathBuf::from("/h"),
            ProviderKind::Claude,
            PathBuf::from("/h/.claude"),
        );
        let good = ProfileUsage {
            usage: Usage {
                five_hour: Some(Window {
                    percent: 2,
                    resets_at: None,
                }),
                seven_day: None,
            },
            updated_at: Some(100),
            ..ProfileUsage::default()
        };
        let at = Instant::now();
        let mut cache = BTreeMap::from([(key.clone(), (at, good.clone()))]);
        mark_rate_limited(&mut cache, &key, Some(200));
        let (kept_at, kept) = &cache[&key];
        assert_eq!(*kept_at, at);
        assert!(kept.stale && kept.updated_at == Some(100) && kept.usage == good.usage);
        // 성공 → 일시 실패 → 429에서도 성공 수치·시각은 그대로 남는다.
        mark_failed(&mut cache, &key, Some(200), Failure::Internal);
        assert!(cache[&key].1.error.is_some());
        mark_rate_limited(&mut cache, &key, Some(201));
        let (kept_at, kept) = &cache[&key];
        assert_eq!(*kept_at, at);
        assert_eq!(kept.usage, good.usage);
        assert_eq!(kept.updated_at, Some(100));
        assert!(kept.stale && kept.error.is_none());
        assert!(kept.detail.as_deref().is_some_and(|s| s.contains("429")));
        // 실패 수치의 정상 TTL이 지난 뒤에는 429가 값을 되살리면 안 된다.
        mark_failed(&mut cache, &key, Some(202), Failure::Internal);
        cache.get_mut(&key).unwrap().0 =
            at.checked_sub(CACHE_TTL + Duration::from_secs(1)).unwrap();
        mark_rate_limited(&mut cache, &key, Some(203));
        // 정상 값이 없으면 지어낸 값 없이 요청 제한 오류(조회 오류 표시)로 남는다.
        let (_, limited) = &cache[&key];
        assert!(limited.usage.is_empty() && limited.updated_at == Some(203));
        assert_eq!(limited.error.as_deref(), Some("Rate limited"));
        cache.clear();
        mark_rate_limited(&mut cache, &key, None);
        assert_eq!(cache[&key].1.error.as_deref(), Some("Rate limited"));
    }

    /// Orca 패리티: 방금 쓴 statusline 값이 있으면 자동 조회를 건너뛰고, 직접 조회 값보다 새롭거나
    /// 조회가 실패했으면 statusline 값을 보여 준다.
    #[test]
    fn live_statusline_beats_older_or_failed_direct_usage() {
        let root = std::env::temp_dir().join(format!("krill-live-usage-{}", std::process::id()));
        let home = root.join("home");
        let dir = home.join(".claude");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(krill_proto::statusline::CACHE_FILE),
            r#"{"rate_limits":{"five_hour":{"used_percentage":44,"resets_at":"2026-10-23T10:30:00.000Z"}}}"#,
        )
        .unwrap();
        assert!(live_fresh(ProviderKind::Claude, &dir));
        assert!(!live_fresh(ProviderKind::Codex, &dir));
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let key = (home.clone(), ProviderKind::Claude, dir.clone());
        let direct = |percent, updated_at| ProfileUsage {
            usage: Usage {
                five_hour: Some(Window {
                    percent,
                    resets_at: None,
                }),
                seven_day: None,
            },
            updated_at: Some(updated_at),
            ..ProfileUsage::default()
        };
        let five_hour = || {
            accounts::read_profile_usage(&home, ProviderKind::Claude, &dir, "Host", None, true)
                .usage
                .five_hour
                .map(|w| w.percent)
        };
        lock(&CACHE).insert(key.clone(), (Instant::now(), direct(2, now - 600)));
        assert_eq!(five_hour(), Some(44));
        lock(&CACHE).insert(key.clone(), (Instant::now(), direct(2, now + 600)));
        assert_eq!(five_hour(), Some(2));
        let failed = ProfileUsage {
            error: Some("Refresh failed".into()),
            updated_at: Some(now + 600),
            ..ProfileUsage::default()
        };
        lock(&CACHE).insert(key.clone(), (Instant::now(), failed));
        assert_eq!(five_hour(), Some(44));
        lock(&CACHE).remove(&key);
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn retry_waits_follow_orca_policy() {
        assert_eq!(failure_wait(1), Duration::from_secs(30));
        assert_eq!(failure_wait(2), Duration::from_secs(60));
        assert_eq!(failure_wait(6), MAX_FAILURE_RETRY);
        assert_eq!(failure_wait(u32::MAX), MAX_FAILURE_RETRY);
        assert_eq!(
            parse_status_tail("\n429 191"),
            Some((429, Some(Duration::from_secs(191))))
        );
        assert_eq!(parse_status_tail("\n200 "), Some((200, None)));
        assert_eq!(
            parse_status_tail("\n429 Wed, 21 Oct 2026 07:28:00 GMT"),
            Some((429, None))
        );
        assert_eq!(parse_status_tail("\n"), None);
    }

    #[test]
    fn permanent_auth_failures_park_for_six_hours_until_credentials_change_and_locked_keychain_defers()
     {
        let t0 = Instant::now();
        for auth_err in [Failure::Http(401), Failure::Http(403), Failure::Expired] {
            let mut retry = Retry::new();
            assert!(retry.fail(auth_err, t0));
            assert_eq!(
                retry.until,
                t0 + AUTH_FAILURE_BACKOFF,
                "auth failure {auth_err:?} must park for >= 6h"
            );
            // Transient transport blip while parked must NOT shorten backoff or re-warn.
            assert!(!retry.fail(Failure::Transport, t0 + Duration::from_secs(10)));
            assert_eq!(
                retry.until,
                t0 + Duration::from_secs(10) + AUTH_FAILURE_BACKOFF
            );
        }

        // Transient non-auth failure keeps normal exponential backoff (30s -> 60s -> ... -> 15m).
        let mut transient = Retry::new();
        assert!(transient.fail(Failure::Transport, t0));
        assert_eq!(transient.until, t0 + FAILURE_RETRY);

        // Credential fingerprint change immediately evicts parked retry state.
        let root =
            std::env::temp_dir().join(format!("krilld-usage-auth-park-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let home = root.join("home");
        let dir = root.join("codex-profile");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("auth.json"),
            r#"{"tokens":{"access_token":"old"}}"#,
        )
        .unwrap();

        let key = (home.clone(), ProviderKind::Codex, dir.clone());
        run_fetch_job(&key, false, None, || Fetched::Failed(Failure::Http(401)));
        assert!(
            lock(&RETRY)
                .get(&key)
                .is_some_and(|r| r.until > Instant::now() + Duration::from_hours(5)),
            "401 failure must park profile in RETRY for ~6h"
        );
        // Updating auth.json changes the credential digest and immediately unparks the profile.
        std::fs::write(
            dir.join("auth.json"),
            r#"{"tokens":{"access_token":"new"}}"#,
        )
        .unwrap();
        evict_if_credentials_changed(&home, None, ProviderKind::Codex, &dir, false);
        assert!(
            !lock(&RETRY).contains_key(&key),
            "credential update must immediately clear parked auth failure"
        );

        // Locked macOS Keychain returns KeychainLocked and defers silently without error cache.
        let claude_dir = root.join("claude-locked");
        std::fs::create_dir_all(&claude_dir).unwrap();
        let err = claude_credentials_at_with_lookup(
            &claude_dir,
            false,
            |_, _| KeychainLookup::Locked,
            1_000,
        );
        assert_eq!(err, Err(CredentialReadError::KeychainLocked));

        let locked_key = (home.clone(), ProviderKind::Claude, claude_dir.clone());
        evict_profile(&home, ProviderKind::Claude, &claude_dir);
        let outcome = apply_result(
            &locked_key,
            Fetched::Deferred(KEYCHAIN_LOCKED_DEFER),
            Some(1),
        );
        assert!(outcome.is_none());
        assert!(!lock(&CACHE).contains_key(&locked_key));
        assert!(!lock(&AUTH_REJECTED).contains(&locked_key));
        assert!(
            lock(&RETRY)
                .get(&locked_key)
                .is_some_and(|r| r.reason.is_none() && r.until > Instant::now()),
            "locked keychain defer must schedule retry without recording a failure reason"
        );

        evict_profile(&home, ProviderKind::Claude, &claude_dir);
        evict_profile(&home, ProviderKind::Codex, &dir);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn opencode_isolated_profile_ignores_host_override_and_env_while_host_uses_home_param() {
        let root = std::env::temp_dir().join(format!("dc43-opencode-iso-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let home = root.join("home");
        let state = root.join("state");
        let host_dir = accounts::host_default_dir(&home, ProviderKind::OpenCode);
        let isolated = root.join("isolated-profile");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        std::fs::create_dir_all(&isolated).unwrap();

        std::fs::write(state.join("opencode-go-api-key"), "sk-global-override\n").unwrap();
        let host_auth = home.join(".local/share/opencode/auth.json");
        std::fs::create_dir_all(host_auth.parent().unwrap()).unwrap();
        std::fs::write(
            &host_auth,
            br#"{"opencode":{"type":"api","key":"sk-host-home"}}"#,
        )
        .unwrap();

        // Isolated logged-out profile must never inherit global override or daemon OPENCODE_API_KEY.
        assert!(
            other_credentials_with_env(
                ProviderKind::OpenCode,
                &isolated,
                false,
                &home,
                Some(&state),
                Some("sk-daemon-env"),
            )
            .is_none()
        );

        // Once isolated profile has its own auth.json, it reads only that key.
        let iso_auth = isolated.join("data/opencode/auth.json");
        std::fs::create_dir_all(iso_auth.parent().unwrap()).unwrap();
        std::fs::write(
            &iso_auth,
            br#"{"opencode-go":{"type":"api","key":"sk-isolated"}}"#,
        )
        .unwrap();
        assert_eq!(
            other_credentials_with_env(
                ProviderKind::OpenCode,
                &isolated,
                false,
                &home,
                Some(&state),
                Some("sk-daemon-env"),
            )
            .map(|(k, _)| k.to_string())
            .as_deref(),
            Some("sk-isolated")
        );

        // Host profile uses the `home` parameter (not accounts::default_home()) and applies overrides.
        assert_eq!(
            other_credentials_with_env(
                ProviderKind::OpenCode,
                &host_dir,
                true,
                &home,
                None,
                Some("sk-daemon-env"),
            )
            .map(|(k, _)| k.to_string())
            .as_deref(),
            Some("sk-host-home")
        );
        assert_eq!(
            other_credentials_with_env(
                ProviderKind::OpenCode,
                &host_dir,
                true,
                &home,
                Some(&state),
                Some("sk-daemon-env"),
            )
            .map(|(k, _)| k.to_string())
            .as_deref(),
            Some("sk-global-override")
        );
        std::fs::remove_file(&host_auth).unwrap();
        assert_eq!(
            other_credentials_with_env(
                ProviderKind::OpenCode,
                &host_dir,
                true,
                &home,
                None,
                Some("sk-daemon-env"),
            )
            .map(|(k, _)| k.to_string())
            .as_deref(),
            Some("sk-daemon-env")
        );

        // XDG_DATA_HOME resolution helper respects non-empty env only when using default home.
        assert_eq!(
            opencode_host_auth_path_with(&home, true, Some(std::ffi::OsStr::new("/xdg-data"))),
            PathBuf::from("/xdg-data").join("opencode/auth.json")
        );
        assert_eq!(
            opencode_host_auth_path_with(&home, true, Some(std::ffi::OsStr::new(""))),
            home.join(".local/share").join("opencode/auth.json")
        );
        assert_eq!(
            opencode_host_auth_path_with(&home, false, Some(std::ffi::OsStr::new("/xdg-data"))),
            home.join(".local/share").join("opencode/auth.json")
        );

        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn host_opencode_credential_digest_evicts_cache_and_retry_on_auth_or_override_change() {
        let root =
            std::env::temp_dir().join(format!("dc44-opencode-digest-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let home = root.join("home");
        let state = root.join("state");
        let host_dir = accounts::host_default_dir(&home, ProviderKind::OpenCode);
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        let key = (home.clone(), ProviderKind::OpenCode, host_dir.clone());

        assert!(
            credential_digest(&home, Some(&state), ProviderKind::OpenCode, &host_dir, true)
                .is_none()
        );
        lock(&CREDENTIAL_DIGESTS).insert(key.clone(), (Some(state.clone()), None));
        lock(&RETRY).insert(key.clone(), Retry::new());
        mark_failed(&mut lock(&CACHE), &key, Some(100), Failure::Credentials);

        // Writing host ~/.local/share/opencode/auth.json must change digest and evict CACHE + RETRY.
        let host_auth = home.join(".local/share/opencode/auth.json");
        std::fs::create_dir_all(host_auth.parent().unwrap()).unwrap();
        std::fs::write(&host_auth, br#"{"opencode":{"type":"api","key":"sk-1"}}"#).unwrap();
        let digest1 =
            credential_digest(&home, Some(&state), ProviderKind::OpenCode, &host_dir, true);
        assert!(digest1.is_some());
        assert!(cached_in(&home, Some(&state), ProviderKind::OpenCode, &host_dir).is_none());
        assert!(!lock(&CACHE).contains_key(&key));
        assert!(!lock(&RETRY).contains_key(&key));

        // Saving/rotating state/opencode-go-api-key must also change digest and evict even via cached().
        lock(&CREDENTIAL_DIGESTS).insert(key.clone(), (Some(state.clone()), digest1));
        lock(&RETRY).insert(key.clone(), Retry::new());
        mark_failed(&mut lock(&CACHE), &key, Some(200), Failure::Http(401));
        std::fs::write(state.join("opencode-go-api-key"), "sk-go-rotated\n").unwrap();
        assert_ne!(
            credential_digest(&home, Some(&state), ProviderKind::OpenCode, &host_dir, true),
            digest1
        );
        assert!(cached(&home, ProviderKind::OpenCode, &host_dir).is_none());
        assert!(!lock(&CACHE).contains_key(&key));
        assert!(!lock(&RETRY).contains_key(&key));

        evict_profile(&home, ProviderKind::OpenCode, &host_dir);
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn fetch_job_discards_results_across_none_some_and_some_none_transitions() {
        let root = std::env::temp_dir().join(format!("dc45-direct-job-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let home = root.join("home");
        let profile = root.join("codex-profile");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&profile).unwrap();
        let key = (home.clone(), ProviderKind::Codex, profile.clone());
        let auth_path = profile.join("auth.json");

        // 1. None -> Some during failed fetch must not cache failure or record new digest.
        lock(&PENDING).insert(key.clone());
        run_fetch_job(&key, false, None, || {
            std::fs::write(&auth_path, br#"{"tokens":{"access_token":"fresh"}}"#).unwrap();
            Fetched::Failed(Failure::Credentials)
        });
        assert!(!lock(&PENDING).contains(&key));
        assert!(!lock(&CACHE).contains_key(&key));
        assert!(!lock(&RETRY).contains_key(&key));
        assert!(!lock(&CREDENTIAL_DIGESTS).contains_key(&key));

        // 2. Some -> None during fetch must not cache logged-out account's usage.
        lock(&PENDING).insert(key.clone());
        run_fetch_job(&key, false, None, || {
            std::fs::remove_file(&auth_path).unwrap();
            Fetched::Usage(
                Usage {
                    five_hour: Some(Window {
                        percent: 33,
                        resets_at: None,
                    }),
                    seven_day: None,
                },
                krill_proto::usage::AccountMeters::default(),
            )
        });
        assert!(!lock(&PENDING).contains(&key));
        assert!(!lock(&CACHE).contains_key(&key));
        assert!(!lock(&CREDENTIAL_DIGESTS).contains_key(&key));

        evict_profile(&home, ProviderKind::Codex, &profile);
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn decode_macos_security_password_handles_hex_encoded_utf8_and_multiline_json() {
        let to_hex = |bytes: &[u8]| -> Vec<u8> {
            use std::fmt::Write as _;
            let mut s = String::with_capacity(bytes.len() * 2 + 1);
            for b in bytes {
                write!(s, "{b:02x}").ok();
            }
            s.push('\n');
            s.into_bytes()
        };

        // 1. Non-ASCII Korean UTF-8 JSON hex-encoded by macOS `security find-generic-password -w`
        let korean_json =
            r#"{"claudeAiOauth":{"accessToken":"tok-ko","org":"김철수 조직"}}"#.as_bytes();
        let hex_korean = to_hex(korean_json);
        let decoded = decode_macos_security_password(&hex_korean);
        assert_eq!(decoded.as_slice(), korean_json);
        assert!(is_json_object_credential(&decoded));
        let parsed = parse_credentials(ProviderKind::Claude, &decoded).expect("parse Korean JSON");
        assert_eq!(parsed.0.as_str(), "tok-ko");

        // 2. Pretty-printed multiline JSON with `\n` hex-encoded by `security -w`
        let multiline_json = b"{\n  \"claudeAiOauth\": {\n    \"accessToken\": \"tok-nl\"\n  }\n}";
        let hex_multiline = to_hex(multiline_json);
        let decoded_nl = decode_macos_security_password(&hex_multiline);
        assert_eq!(decoded_nl.as_slice(), multiline_json);
        assert_eq!(
            parse_credentials(ProviderKind::Claude, &decoded_nl)
                .unwrap()
                .0
                .as_str(),
            "tok-nl"
        );

        // 3. Plain single-line ASCII JSON passes through untouched (trailing `\n` stripped).
        let plain_json = br#"{"claudeAiOauth":{"accessToken":"tok-ascii"}}"#;
        let mut with_nl = plain_json.to_vec();
        with_nl.push(b'\n');
        assert_eq!(
            decode_macos_security_password(&with_nl).as_slice(),
            plain_json
        );

        // 4. Pure ASCII hex literal whose decoded bytes are invalid UTF-8 is not falsely decoded.
        assert_eq!(
            decode_macos_security_password(b"deadbeef\n").as_slice(),
            b"deadbeef"
        );
    }
}
