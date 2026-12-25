//! 에이전트 전역 설정과 생성 당시 권한. 설정·메타데이터를 spawn 전에 저장한다.
//!
//! 서명 규칙 파일(MK-091)이 있고 서명이 맞으면 프로필·화면 규칙을 겹친다. 없거나
//! 틀리면 내장 규칙을 유지한다. 전역 권한은 서명 파일로 바꾸지 않는다.
use krill_proto::os::write_atomic_0600;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use krill_proto::SessionId;
use krill_proto::agent::rules::{PUBLIC_KEY_FILE_NAME, RULES_FILE_NAME, RulesPayload, ScreenRules};
use krill_proto::agent::{Agents, FILE_NAME, Permission};
use krill_proto::control::{
    AgentLaunch, AgentProfile, AgentRulesReply, AgentRulesStatus, AgentSettings,
    MAX_AGENT_PROFILES, MAX_AGENT_TEXT, RulesSourceKind,
};
use krill_proto::usage::ProviderKind;

use crate::session::lock;
pub(crate) mod cache;

/// 디스크(`agent-launches/<id>.json`)에 남기는 에이전트 실행 기록.
/// `session_id`와 `cwd`는 `#[serde(default)]`라 구 버전 기록도 그대로 읽는다.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct StoredLaunch {
    pub profile: String,
    pub permission: Permission,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cwd: Vec<u8>,
    /// 구 기록은 roster 관측이 없으므로 자동 종료를 허용하지 않는다.
    #[serde(default = "unknown_roster")]
    pub hibernation_blocked: bool,
    /// 실행에 쓴 계정(OWE-698). 구 기록은 `None`이라 재개가 대화가 든 프로필을 찾는다.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<LaunchAccount>,
    /// 시스템 프롬프트로 넘긴 봇 지침. 재개 때 다시 넘긴다(대화 기록에 없어서).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_instructions: Option<String>,
    /// 최초 실행 시각(epoch 초). 원자적 재기록으로 파일 inode가 바뀌어도 유지한다.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launched_at: Option<u64>,
}

/// 실행 당시 적용한 계정 프로필(OWE-698). 재개·휴면 깨우기는 지금 활성 계정이 아니라 이 프로필로 이어 간다.
/// `dir`이 비면 호스트 기본 프로필(환경 변수를 덮어쓰지 않음)이다. `id`는 모르면 빈 값이다(Orca 감지 계정 등).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct LaunchAccount {
    #[serde(default)]
    pub id: String,
    pub env_key: String,
    #[serde(default)]
    pub dir: String,
}

/// Per-session record of conversations explicitly cleared via `/clear` (persisted as
/// `agent-launches/<id>.cleared.json`) so polling, live handle discovery, and delayed
/// pre-clear hooks never resurrect cleared transcripts.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct ClearedBindings {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub session_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transcript_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleared_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleared_at_ms: Option<u64>,
}

const MAX_CLEARED_ENTRIES: usize = 32;
const MAX_CONTROL_SESSION_CACHE: usize = 512;

#[derive(Debug)]
struct ClaimedCache {
    dir_stamp: Option<cache::Stamp>,
    by_session: std::collections::HashMap<SessionId, (Option<String>, Option<PathBuf>)>,
}

impl ClearedBindings {
    pub(crate) fn is_empty(&self) -> bool {
        self.session_ids.is_empty()
            && self.transcript_paths.is_empty()
            && self.cleared_at.is_none()
            && self.cleared_at_ms.is_none()
    }

    pub(crate) fn effective_cleared_at_ms(&self) -> Option<u64> {
        self.cleared_at_ms
            .or_else(|| self.cleared_at.map(|s| s.saturating_mul(1_000)))
    }

    fn stamp_cleared_now(&mut self) -> Option<u64> {
        let now_ms = now_epoch_ms();
        self.cleared_at_ms = now_ms;
        self.cleared_at = now_ms.map(|ms| ms / 1_000).or_else(now_epoch_secs);
        self.effective_cleared_at_ms()
    }

    pub(crate) fn contains(&self, sid: Option<&str>, path: Option<&Path>) -> bool {
        if let Some(id) = sid.map(str::trim).filter(|s| !s.is_empty())
            && self.session_ids.iter().any(|old| old == id)
        {
            return true;
        }
        if let Some(p) = path
            .and_then(Path::to_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && self.transcript_paths.iter().any(|old| old == p)
        {
            return true;
        }
        false
    }

    fn record_id(&mut self, id: &str) {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return;
        }
        if !self.session_ids.iter().any(|old| old == trimmed) {
            if self.session_ids.len() >= MAX_CLEARED_ENTRIES {
                self.session_ids.remove(0);
            }
            self.session_ids.push(trimmed.to_owned());
        }
    }

    fn record_path(&mut self, path: &str) {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return;
        }
        if !self.transcript_paths.iter().any(|old| old == trimmed) {
            if self.transcript_paths.len() >= MAX_CLEARED_ENTRIES {
                self.transcript_paths.remove(0);
            }
            self.transcript_paths.push(trimmed.to_owned());
        }
    }

    fn unrecord(&mut self, sid: Option<&str>, path: Option<&str>) -> bool {
        let before = (self.session_ids.len(), self.transcript_paths.len());
        if let Some(id) = sid.map(str::trim).filter(|s| !s.is_empty()) {
            self.session_ids.retain(|old| old != id);
        }
        if let Some(p) = path.map(str::trim).filter(|s| !s.is_empty()) {
            self.transcript_paths.retain(|old| old != p);
        }
        (self.session_ids.len(), self.transcript_paths.len()) != before
    }
}

type ClearedCacheMap = std::collections::HashMap<
    SessionId,
    (Option<cache::Stamp>, Option<cache::Stamp>, ClearedBindings),
>;
type StoredCacheMap =
    std::collections::HashMap<SessionId, (Option<cache::Stamp>, Option<StoredLaunch>)>;

#[derive(Debug)]
pub(crate) struct Control {
    dir: Option<PathBuf>,
    /// 한 데몬의 설정 변경·조회가 서로 덮어쓰지 않게 한다.
    config: Mutex<()>,
    signed_cache: Mutex<Option<cache::Signed>>,
    veto: Mutex<std::collections::HashSet<SessionId>>,
    /// Only in-flight account replacements are watched. Launch metadata is an expectation,
    /// while this observation comes from a hook attributed to the replacement process.
    account_resumes: Mutex<std::collections::HashMap<SessionId, Option<String>>>,
    /// 한도 초과(`StopFailure` / `agy_rate_limited`)로 중단돼 계정 전환 뒤 작업을 이어갈 세션.
    rate_limited: Mutex<std::collections::HashSet<SessionId>>,
    account_retirements: Mutex<std::collections::HashSet<SessionId>>,
    /// In-memory mirror of `agent-launches/<id>.cleared.json` for fast polling lookups.
    /// Stores `(dir_stamp_when_absent, file_stamp, bindings)` so empty lookups are negative-cached
    /// without repeated `open()` ENOENT while still picking up external test/disk writes.
    cleared: Mutex<ClearedCacheMap>,
    /// Bounded cache of `agent-launches/<id>.json` keyed by `SessionId` and validated by file stamp.
    stored_cache: Mutex<StoredCacheMap>,
    /// Cached summary of `claimed_transcripts` keyed by `agent-launches/` directory stamp.
    claimed_cache: Mutex<Option<ClaimedCache>>,
    /// Non-authoritative CWD-fallback session IDs (`agent-launches/<id>.fallback.json`, `DAEMON-4`).
    /// Used for chat history re-entry, `claimed_transcripts`, and `Registry::resume`, while
    /// preserving account-switch authoritative identity invariants.
    fallback_bindings: Mutex<std::collections::HashMap<SessionId, Option<String>>>,
    /// Bounded cache of `agy` transcript paths verified to contain a real user turn (`USER_EXPLICIT`),
    /// avoiding repeated disk reads during steady-state chat polling.
    verified_agy_user_transcripts: Mutex<std::collections::HashSet<String>>,
    /// Last signed-rules verification/install error for `krill agent rules status` and `explain`.
    rules_last_error: Mutex<Option<String>>,
}

impl Control {
    pub fn new(dir: Option<&Path>) -> Self {
        Self {
            dir: dir.map(Path::to_owned),
            config: Mutex::new(()),
            signed_cache: Mutex::new(None),
            veto: Mutex::default(),
            account_resumes: Mutex::default(),
            rate_limited: Mutex::default(),
            account_retirements: Mutex::default(),
            cleared: Mutex::default(),
            stored_cache: Mutex::default(),
            claimed_cache: Mutex::default(),
            fallback_bindings: Mutex::default(),
            verified_agy_user_transcripts: Mutex::default(),
            rules_last_error: Mutex::default(),
        }
    }

    pub(crate) fn is_verified_agy_user_transcript(&self, path: &str) -> bool {
        lock(&self.verified_agy_user_transcripts).contains(path)
    }

    pub(crate) fn mark_verified_agy_user_transcript(&self, path: &str) {
        let mut cache = lock(&self.verified_agy_user_transcripts);
        if cache.len() >= 256 && !cache.contains(path) {
            cache.clear();
        }
        cache.insert(path.to_owned());
    }

    pub fn mark_rate_limited(&self, session: SessionId) {
        lock(&self.rate_limited).insert(session);
    }

    pub fn clear_rate_limited(&self, session: SessionId) {
        lock(&self.rate_limited).remove(&session);
    }

    pub fn take_rate_limited(&self, session: SessionId) -> bool {
        lock(&self.rate_limited).remove(&session)
    }

    pub fn is_rate_limited(&self, session: SessionId) -> bool {
        lock(&self.rate_limited).contains(&session)
    }

    pub fn watch_account_resume(&self, session: SessionId) {
        lock(&self.account_resumes).insert(session, None);
    }

    pub fn observe_account_resume(&self, session: SessionId, id: &str) {
        if valid_session_id(id)
            && let Some(observed) = lock(&self.account_resumes).get_mut(&session)
        {
            *observed = Some(id.to_owned());
        }
    }

    pub fn account_resume_observed(&self, session: SessionId, id: &str) -> bool {
        lock(&self.account_resumes)
            .get(&session)
            .and_then(|id| id.as_deref())
            == Some(id)
    }

    pub fn finish_account_resume(&self, session: SessionId) {
        lock(&self.account_resumes).remove(&session);
    }

    fn user(&self) -> io::Result<Option<String>> {
        let Some(dir) = &self.dir else {
            return Ok(None);
        };
        match fs::read_to_string(dir.join(FILE_NAME)) {
            Ok(s) => Ok(Some(s)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn agents(&self) -> io::Result<Agents> {
        let _guard = lock(&self.config);
        self.agents_locked(self.user()?.as_deref())
    }

    /// 서명 규칙이 유효하면 그 화면 규칙, 아니면 내장 규칙. 서명 파일 교체는 다음
    /// 조회부터 반영된다(재시작 없음).
    pub fn screen_rules(&self) -> ScreenRules {
        let _guard = lock(&self.config);
        self.signed()
            .map(|signed| signed.screen.clone())
            .unwrap_or_default()
    }

    /// Inspect current signed/builtin agent rules metadata.
    pub fn rules_status(&self) -> AgentRulesStatus {
        let _guard = lock(&self.config);
        self.rules_status_locked()
    }

    /// Force-reload signed rules from disk immediately without daemon restart.
    pub fn reload_rules(&self) -> AgentRulesStatus {
        let _guard = lock(&self.config);
        *lock(&self.signed_cache) = None;
        *lock(&self.rules_last_error) = None;
        self.rules_status_locked()
    }

    /// Verify Ed25519 signature + anti-rollback serial, atomically install `agent-rules.signed`,
    /// and hot-reload immediately. Fails closed if trust anchor is absent or verification fails.
    pub fn install_signed_rules(&self, bytes: &[u8]) -> io::Result<AgentRulesReply> {
        let _guard = lock(&self.config);
        let dir = self.dir.as_ref().ok_or(io::ErrorKind::NotFound)?;
        let key_path = dir.join(PUBLIC_KEY_FILE_NAME);
        let key_text = fs::read_to_string(&key_path).map_err(|_| {
            *lock(&self.rules_last_error) = Some("missing agent-rules.pub trust anchor".into());
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                "signed rules trust anchor (agent-rules.pub) is missing",
            )
        })?;
        let public = krill_proto::agent::rules::decode_public_key(&key_text).ok_or_else(|| {
            *lock(&self.rules_last_error) = Some("invalid agent-rules.pub trust anchor".into());
            io::Error::new(
                io::ErrorKind::InvalidData,
                "signed rules trust anchor (agent-rules.pub) is invalid",
            )
        })?;
        let current_serial = self.signed().map_or(0, |s| s.serial);
        let parsed = krill_proto::agent::rules::load_signed_checked(&public, bytes, current_serial)
            .map_err(|reason| {
                *lock(&self.rules_last_error) = Some(reason.to_string());
                io::Error::new(io::ErrorKind::InvalidData, reason.to_string())
            })?;
        write_atomic_0600(&dir.join(RULES_FILE_NAME), bytes)?;
        *lock(&self.signed_cache) = None;
        *lock(&self.rules_last_error) = None;
        // Re-verify through `signed()` so cache is hot right away.
        let _ = parsed;
        let status = self.rules_status_locked();
        Ok(AgentRulesReply {
            status,
            updated: true,
        })
    }

    fn rules_status_locked(&self) -> AgentRulesStatus {
        let has_public_key = self
            .dir
            .as_ref()
            .and_then(|d| fs::read_to_string(d.join(PUBLIC_KEY_FILE_NAME)).ok())
            .and_then(|t| krill_proto::agent::rules::decode_public_key(&t))
            .is_some();
        if let Some(signed) = self.signed() {
            AgentRulesStatus {
                source: RulesSourceKind::Signed,
                serial: signed.serial,
                published_at: signed.published_at.clone(),
                has_public_key,
                signed_profiles: u32::try_from(signed.profiles.len()).unwrap_or(u32::MAX),
                last_error: None,
            }
        } else {
            AgentRulesStatus {
                source: RulesSourceKind::Builtin,
                serial: 0,
                published_at: None,
                has_public_key,
                signed_profiles: 0,
                last_error: lock(&self.rules_last_error).clone(),
            }
        }
    }

    /// 서명 규칙(있고 서명이 맞을 때). 없거나 틀리면 `None` → 호출자는 내장을 유지한다.
    fn signed(&self) -> Option<Arc<RulesPayload>> {
        let dir = self.dir.as_ref()?;
        let key_path = dir.join(PUBLIC_KEY_FILE_NAME);
        let rules_path = dir.join(RULES_FILE_NAME);
        let stamps = (cache::stamp(&key_path), cache::stamp(&rules_path));
        let mut cached = lock(&self.signed_cache);
        if let Some(old) = cached.as_ref()
            && old.stamps == stamps
        {
            return old.payload.clone();
        }
        // Fail closed on deletion/missing files while negative-caching absent stamps so
        // steady-state polling does not repeat `open()` ENOENT syscalls.
        if stamps.0.is_none() || stamps.1.is_none() {
            if stamps.0.is_some()
                && let Ok(key_text) = fs::read_to_string(&key_path)
                && krill_proto::agent::rules::decode_public_key(&key_text).is_none()
            {
                *lock(&self.rules_last_error) = Some("invalid agent-rules.pub trust anchor".into());
            }
            *cached = Some(cache::Signed {
                stamps,
                payload: None,
            });
            return None;
        }
        *cached = None;
        let key_text = fs::read_to_string(&key_path).ok()?;
        let Some(public) = krill_proto::agent::rules::decode_public_key(&key_text) else {
            *lock(&self.rules_last_error) = Some("invalid agent-rules.pub trust anchor".into());
            return None;
        };
        let bytes = fs::read(&rules_path).ok()?;
        let payload = match krill_proto::agent::rules::load_signed(&public, &bytes) {
            Ok(signed) => {
                *lock(&self.rules_last_error) = None;
                Some(Arc::new(signed))
            }
            Err(reason) => {
                *lock(&self.rules_last_error) = Some(reason.to_string());
                tracing::warn!(?reason, "signed agent rules rejected, keeping builtin");
                None
            }
        };
        if stamps == (cache::stamp(&key_path), cache::stamp(&rules_path)) {
            *cached = Some(cache::Signed {
                stamps,
                payload: payload.clone(),
            });
        }
        payload
    }

    /// 내장 ← 서명 ← 사용자 순으로 겹친다. 사용자 파일이 마지막이라 로컬이 우선이다.
    fn agents_locked(&self, user: Option<&str>) -> io::Result<Agents> {
        let mut agents = Agents::load(None).map_err(io::Error::other)?;
        if let Some(signed) = self.signed() {
            signed.apply(&mut agents);
        }
        if let Some(text) = user {
            let overlay: Agents = toml::from_str(text).map_err(io::Error::other)?;
            agents.permission = overlay.permission;
            agents.profiles.extend(overlay.profiles);
        }
        check_limits(&agents)?;
        Ok(agents)
    }

    pub fn settings(&self, permission: Option<Permission>) -> io::Result<AgentSettings> {
        let _guard = lock(&self.config);
        let user = self.user()?;
        let mut agents = self.agents_locked(user.as_deref())?;
        if let Some(permission) = permission {
            let dir = self.dir.as_ref().ok_or(io::ErrorKind::NotFound)?;
            // 사용자 프로필·모르는 확장 키도 보존한다. TOML 주석·공백은 정규화된다.
            let mut table: toml::Table =
                toml::from_str(user.as_deref().unwrap_or_default()).map_err(io::Error::other)?;
            table.insert(
                "permission".into(),
                toml::Value::String(
                    match permission {
                        Permission::Manual => "manual",
                        Permission::Yolo => "yolo",
                    }
                    .into(),
                ),
            );
            let text = toml::to_string(&table).map_err(io::Error::other)?;
            write_atomic_0600(&dir.join(FILE_NAME), text.as_bytes())?;
            agents.permission = permission;
        }
        let mut profiles: Vec<_> = agents
            .profiles
            .into_iter()
            .map(|(id, p)| AgentProfile { id, name: p.name })
            .collect();
        profiles.sort_by(|a, b| {
            krill_proto::agent::profile_rank(&a.id)
                .cmp(&krill_proto::agent::profile_rank(&b.id))
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(AgentSettings {
            permission: agents.permission,
            profiles,
        })
    }

    fn launch_path(&self, session: SessionId) -> io::Result<PathBuf> {
        Ok(self
            .dir
            .as_ref()
            .ok_or(io::ErrorKind::NotFound)?
            .join("agent-launches")
            .join(format!("{}.json", session.0)))
    }

    fn cleared_path(&self, session: SessionId) -> io::Result<PathBuf> {
        Ok(self
            .dir
            .as_ref()
            .ok_or(io::ErrorKind::NotFound)?
            .join("agent-launches")
            .join(format!("{}.cleared.json", session.0)))
    }

    fn fallback_path(&self, session: SessionId) -> io::Result<PathBuf> {
        Ok(self
            .dir
            .as_ref()
            .ok_or(io::ErrorKind::NotFound)?
            .join("agent-launches")
            .join(format!("{}.fallback.json", session.0)))
    }

    fn osc_resume_path(&self, session: SessionId) -> io::Result<PathBuf> {
        Ok(self
            .dir
            .as_ref()
            .ok_or(io::ErrorKind::NotFound)?
            .join("agent-launches")
            .join(format!("{}.osc-resume.json", session.0)))
    }

    /// Persist or clear a validated OSC 7577 resume argv for cold/reboot session resume.
    pub fn remember_osc_resume_argv(
        &self,
        session: SessionId,
        argv: Option<Vec<String>>,
    ) -> io::Result<()> {
        let _guard = lock(&self.config);
        let path = self.osc_resume_path(session)?;
        match argv {
            None => {
                if let Err(e) = fs::remove_file(path)
                    && e.kind() != io::ErrorKind::NotFound
                {
                    return Err(e);
                }
                Ok(())
            }
            Some(args) => {
                if !krill_proto::agent::rules::validate_osc_resume_argv(&args) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "invalid OSC 7577 resume argv",
                    ));
                }
                let bytes = serde_json::to_vec(&args).map_err(io::Error::other)?;
                write_atomic_0600(&path, &bytes)
            }
        }
    }

    /// Read and re-validate any persisted OSC 7577 resume argv for `session`.
    pub fn osc_resume_argv(&self, session: SessionId) -> Option<Vec<String>> {
        let _guard = lock(&self.config);
        let path = self.osc_resume_path(session).ok()?;
        let bytes = fs::read(path).ok()?;
        let argv: Vec<String> = serde_json::from_slice(&bytes).ok()?;
        krill_proto::agent::rules::validate_osc_resume_argv(&argv).then_some(argv)
    }

    /// Returns `true` when `prog` matches `launch.first()` of any currently configured agent
    /// profile (built-in + signed rules + user `agents.toml`), comparing either exact path or
    /// lowercase executable basename with `.exe`/`.cmd` stripped.
    pub fn is_configured_agent_program(&self, prog: &str) -> bool {
        let trimmed = prog.trim();
        let Some(prog_base) = osc_program_basename(trimmed) else {
            return false;
        };
        let _guard = lock(&self.config);
        let agents = if let Ok(agents) = self.user().and_then(|u| self.agents_locked(u.as_deref()))
        {
            agents
        } else {
            let Ok(mut fallback) = Agents::load(None) else {
                return false;
            };
            if let Some(signed) = self.signed() {
                signed.apply(&mut fallback);
            }
            fallback
        };
        agents.profiles.values().any(|profile| {
            let Some(cfg_prog) = profile
                .launch
                .first()
                .map(String::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return false;
            };
            trimmed == cfg_prog
                || (cfg!(windows) && trimmed.eq_ignore_ascii_case(cfg_prog))
                || osc_program_basename(cfg_prog).as_deref() == Some(prog_base.as_str())
        })
    }

    fn read_fallback_sid_locked(&self, session: SessionId) -> Option<String> {
        if let Some(cached) = lock(&self.fallback_bindings).get(&session) {
            return cached.clone();
        }
        let loaded = self
            .fallback_path(session)
            .ok()
            .and_then(|path| fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice::<String>(&bytes).ok())
            .filter(|s| !s.trim().is_empty());
        lock(&self.fallback_bindings).insert(session, loaded.clone());
        loaded
    }

    fn write_fallback_sid_locked(&self, session: SessionId, sid: Option<&str>) {
        let normalized = sid
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        lock(&self.fallback_bindings).insert(session, normalized.clone());
        let Ok(path) = self.fallback_path(session) else {
            return;
        };
        match normalized {
            Some(ref id) => {
                if let Ok(bytes) = serde_json::to_vec(id) {
                    write_atomic_0600(&path, &bytes).ok();
                }
            }
            None => {
                fs::remove_file(path).ok();
            }
        }
    }

    /// Returns `true` when `session`'s current `StoredLaunch.session_id` was recorded only from
    /// CWD/recency fallback discovery (`DAEMON-4`), never from a hook or live process handle.
    pub(crate) fn is_fallback_binding(&self, session: SessionId, sid: Option<&str>) -> bool {
        let _guard = lock(&self.config);
        let Some(recorded) = self.read_fallback_sid_locked(session) else {
            return false;
        };
        sid.is_none_or(|current| current == recorded)
    }

    fn launches_dir_stamp(&self) -> Option<cache::Stamp> {
        let dir = self.dir.as_ref()?.join("agent-launches");
        cache::stamp(&dir)
    }

    fn record_stored_cache_locked(
        &self,
        session: SessionId,
        path: &Path,
        stored: Option<&StoredLaunch>,
    ) {
        let stamp = cache::stamp(path);
        {
            let mut cache = lock(&self.stored_cache);
            if cache.len() >= MAX_CONTROL_SESSION_CACHE && !cache.contains_key(&session) {
                cache.clear();
            }
            cache.insert(session, (stamp, stored.cloned()));
        }
        let mut claimed = lock(&self.claimed_cache);
        if let Some(entry) = claimed.as_mut() {
            match stored {
                Some(s) => {
                    let sid = s.session_id.clone().filter(|v| !v.trim().is_empty());
                    let tp = s
                        .transcript_path
                        .as_deref()
                        .filter(|v| !v.trim().is_empty())
                        .map(PathBuf::from);
                    if sid.is_some() || tp.is_some() {
                        entry.by_session.insert(session, (sid, tp));
                    } else {
                        entry.by_session.remove(&session);
                    }
                }
                None => {
                    entry.by_session.remove(&session);
                }
            }
            entry.dir_stamp = self.launches_dir_stamp();
        }
    }

    fn write_stored_locked(
        &self,
        session: SessionId,
        path: &Path,
        stored: &StoredLaunch,
    ) -> io::Result<()> {
        let bytes = serde_json::to_vec(stored).map_err(io::Error::other)?;
        write_atomic_0600(path, &bytes)?;
        self.record_stored_cache_locked(session, path, Some(stored));
        Ok(())
    }

    fn read_cleared_locked(&self, session: SessionId) -> ClearedBindings {
        let dir_stamp = self.launches_dir_stamp();
        let Ok(path) = self.cleared_path(session) else {
            return ClearedBindings::default();
        };
        if let Some((cached_dir, cached_file, bindings)) = lock(&self.cleared).get(&session) {
            if cached_file.is_none() && *cached_dir == dir_stamp {
                return bindings.clone();
            }
            if cached_file.is_some() && *cached_file == cache::stamp(&path) {
                return bindings.clone();
            }
        }
        let file_stamp = cache::stamp(&path);
        let loaded = if file_stamp.is_some() {
            fs::read(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<ClearedBindings>(&bytes).ok())
                .unwrap_or_default()
        } else {
            ClearedBindings::default()
        };
        let mut cache = lock(&self.cleared);
        if cache.len() >= MAX_CONTROL_SESSION_CACHE && !cache.contains_key(&session) {
            cache.clear();
        }
        cache.insert(session, (dir_stamp, file_stamp, loaded.clone()));
        loaded
    }

    fn write_cleared_locked(
        &self,
        session: SessionId,
        bindings: &ClearedBindings,
    ) -> io::Result<()> {
        if bindings.is_empty() {
            if let Ok(path) = self.cleared_path(session) {
                fs::remove_file(path).ok();
            }
            let dir_stamp = self.launches_dir_stamp();
            let mut cache = lock(&self.cleared);
            if cache.len() >= MAX_CONTROL_SESSION_CACHE && !cache.contains_key(&session) {
                cache.clear();
            }
            cache.insert(session, (dir_stamp, None, ClearedBindings::default()));
            return Ok(());
        }
        let mut file_stamp = None;
        if let Ok(path) = self.cleared_path(session) {
            let bytes = serde_json::to_vec(bindings).map_err(io::Error::other)?;
            write_atomic_0600(&path, &bytes)?;
            file_stamp = cache::stamp(&path);
        }
        let dir_stamp = self.launches_dir_stamp();
        let mut cache = lock(&self.cleared);
        if cache.len() >= MAX_CONTROL_SESSION_CACHE && !cache.contains_key(&session) {
            cache.clear();
        }
        cache.insert(session, (dir_stamp, file_stamp, bindings.clone()));
        Ok(())
    }

    /// Returns the conversations explicitly retired by `/clear` for `session`.
    pub(crate) fn cleared_bindings(&self, session: SessionId) -> ClearedBindings {
        let _guard = lock(&self.config);
        self.read_cleared_locked(session)
    }

    /// Detaches the current conversation from `session` and retires any previously bound
    /// conversation IDs / transcript paths so subsequent polls and delayed hooks never
    /// resurrect pre-clear messages. Preserves profile, permission, account, and bot metadata.
    pub(crate) fn clear_chat_binding(
        &self,
        session: SessionId,
        extra_sids: &[&str],
        extra_paths: &[&str],
    ) -> io::Result<Option<u64>> {
        let _guard = lock(&self.config);
        let mut cleared = self.read_cleared_locked(session);
        for sid in extra_sids {
            cleared.record_id(sid);
        }
        for path in extra_paths {
            cleared.record_path(path);
        }
        if let Ok(Some(mut stored)) = self.read_stored(session) {
            if let Some(old_sid) = stored.session_id.take() {
                cleared.record_id(&old_sid);
            }
            if let Some(old_tp) = stored.transcript_path.take() {
                cleared.record_path(&old_tp);
            }
            self.write_stored_preserving_launched_at(session, &mut stored)?;
        }
        let cleared_at_ms = cleared.stamp_cleared_now();
        self.write_fallback_sid_locked(session, None);
        self.write_cleared_locked(session, &cleared)?;
        Ok(cleared_at_ms)
    }

    #[cfg(all(test, unix))]
    pub fn has(&self, session: SessionId) -> bool {
        self.launch_path(session).is_ok_and(|p| p.exists())
    }

    #[cfg_attr(
        not(all(test, unix)),
        expect(dead_code, reason = "단위 테스트용 축약 진입점")
    )]
    pub fn remember(&self, session: SessionId, launch: &AgentLaunch) -> io::Result<()> {
        self.remember_session(session, launch, None, Vec::new(), None)
    }

    pub fn remember_session(
        &self,
        session: SessionId,
        launch: &AgentLaunch,
        session_id: Option<String>,
        cwd: Vec<u8>,
        account: Option<LaunchAccount>,
    ) -> io::Result<()> {
        let _guard = lock(&self.config);
        self.write_fallback_sid_locked(session, None);
        let stored = StoredLaunch {
            profile: launch.profile.clone(),
            permission: launch.permission,
            session_id,
            transcript_path: None,
            cwd,
            hibernation_blocked: false,
            account,
            bot_instructions: None,
            launched_at: now_epoch_secs(),
        };
        let path = self.launch_path(session)?;
        self.write_stored_locked(session, &path, &stored)
    }

    /// Persists a resumed session's launch metadata while preserving `old_launched_at` and
    /// `old_transcript_path` from the predecessor session (`DAEMON-4`) so chat polling's
    /// `min_birth` filter never hides pre-resume transcripts.
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors remember_session plus predecessor metadata carried across Registry::resume"
    )]
    pub fn remember_resumed_session(
        &self,
        session: SessionId,
        old_session: SessionId,
        launch: &AgentLaunch,
        session_id: Option<String>,
        transcript_path: Option<String>,
        cwd: Vec<u8>,
        account: Option<LaunchAccount>,
        old_launched_at: Option<u64>,
    ) -> io::Result<()> {
        let _guard = lock(&self.config);
        let carried_fallback = self
            .read_fallback_sid_locked(old_session)
            .filter(|old_fb| session_id.as_deref() == Some(old_fb.as_str()));
        self.write_fallback_sid_locked(session, carried_fallback.as_deref());
        let valid_tp = transcript_path.filter(|p| valid_transcript_path(p));
        let stored = StoredLaunch {
            profile: launch.profile.clone(),
            permission: launch.permission,
            session_id,
            transcript_path: valid_tp,
            cwd,
            hibernation_blocked: false,
            account,
            bot_instructions: None,
            launched_at: old_launched_at.or_else(now_epoch_secs),
        };
        let path = self.launch_path(session)?;
        self.write_stored_locked(session, &path, &stored)
    }

    /// 기존 파일의 불변 `launched_at`을 보존하며 원자적으로 기록한다. 구버전 파일에 필드가 없으면
    /// 교체 전에 기존 파일의 생성/수정 시각을 채워 넣어 `write_atomic_0600`에 의한 리셋을 막는다.
    fn write_stored_preserving_launched_at(
        &self,
        session: SessionId,
        stored: &mut StoredLaunch,
    ) -> io::Result<()> {
        let path = self.launch_path(session)?;
        if stored.launched_at.is_none() {
            stored.launched_at = file_launched_at(&path);
        }
        self.write_stored_locked(session, &path, stored)
    }

    /// 이 세션이 시스템 프롬프트로 받은 봇 지침을 실행 기록에 남긴다.
    pub fn remember_bot_instructions(&self, session: SessionId, text: &str) -> io::Result<()> {
        let _guard = lock(&self.config);
        let Some(mut stored) = self.read_stored(session)? else {
            return Ok(());
        };
        stored.bot_instructions = Some(text.to_owned());
        self.write_stored_preserving_launched_at(session, &mut stored)
    }

    /// 봇 소유가 해제된 세션(`TakeOverWorkspace` 등)의 `bot_instructions`를 비운다.
    pub fn clear_bot_instructions(&self, session: SessionId) -> io::Result<()> {
        let _guard = lock(&self.config);
        let Some(mut stored) = self.read_stored(session)? else {
            return Ok(());
        };
        if stored.bot_instructions.is_none() {
            return Ok(());
        }
        stored.bot_instructions = None;
        self.write_stored_preserving_launched_at(session, &mut stored)
    }

    pub fn stored(&self, session: SessionId) -> io::Result<Option<StoredLaunch>> {
        let _guard = lock(&self.config);
        self.read_stored(session)
    }

    /// Merge process-attributed switch metadata without overwriting a concurrent hook.
    pub fn bind_switch_identity(
        &self,
        session: SessionId,
        discovered: &StoredLaunch,
    ) -> io::Result<StoredLaunch> {
        let _guard = lock(&self.config);
        let existing = self.read_stored(session)?;
        let was_fallback = self.read_fallback_sid_locked(session).is_some_and(|fb| {
            existing
                .as_ref()
                .and_then(|e| e.session_id.as_deref())
                .is_some_and(|cur| cur == fb)
        });
        let mut stored = existing.clone().unwrap_or_else(|| discovered.clone());
        if stored.profile != discovered.profile
            || (!was_fallback
                && stored.session_id.is_some()
                && stored.session_id != discovered.session_id)
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        stored.session_id.clone_from(&discovered.session_id);
        self.write_fallback_sid_locked(session, None);
        let should_upgrade_db_path = stored
            .transcript_path
            .as_deref()
            .is_some_and(is_agy_conversation_db_path)
            && discovered
                .transcript_path
                .as_deref()
                .is_some_and(|p| valid_transcript_path(p) && !is_agy_conversation_db_path(p));
        if stored.transcript_path.is_none() || should_upgrade_db_path {
            stored.transcript_path = discovered
                .transcript_path
                .clone()
                .filter(|p| valid_transcript_path(p));
        }
        if stored.account.is_none() {
            stored.account.clone_from(&discovered.account);
        }
        if stored.permission == Permission::Manual && discovered.permission == Permission::Yolo {
            stored.permission = Permission::Yolo;
        }
        if stored.launched_at.is_none() {
            stored.launched_at = discovered.launched_at;
        }
        if existing.as_ref() != Some(&stored) {
            self.write_stored_preserving_launched_at(session, &mut stored)?;
        }
        Ok(stored)
    }

    fn read_stored(&self, session: SessionId) -> io::Result<Option<StoredLaunch>> {
        if self.dir.is_none() {
            return Ok(None);
        }
        let path = self.launch_path(session)?;
        let current_stamp = cache::stamp(&path);
        {
            let cache = lock(&self.stored_cache);
            if let Some((cached_stamp, cached_val)) = cache.get(&session)
                && *cached_stamp == current_stamp
            {
                return Ok(cached_val.clone());
            }
        }
        let loaded = if current_stamp.is_some() {
            match fs::read(&path) {
                Ok(bytes) => Some(serde_json::from_slice(&bytes).map_err(io::Error::other)?),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(e) => return Err(e),
            }
        } else {
            None
        };
        let mut cache = lock(&self.stored_cache);
        if cache.len() >= MAX_CONTROL_SESSION_CACHE && !cache.contains_key(&session) {
            cache.clear();
        }
        cache.insert(session, (current_stamp, loaded.clone()));
        Ok(loaded)
    }

    pub fn launch(&self, session: SessionId) -> io::Result<Option<AgentLaunch>> {
        Ok(self.stored(session)?.map(|s| AgentLaunch {
            profile: s.profile,
            permission: s.permission,
        }))
    }

    /// 서브에이전트·팀원의 명시적 훅(`agent_id`·`parent_session_id`·`teammate_id`·`is_subagent`·`Subagent*`·`Teammate*`)인지 판정한다.
    pub fn is_explicit_subagent_hook(payload: &[u8]) -> bool {
        serde_json::from_slice::<serde_json::Value>(payload)
            .is_ok_and(|p| is_explicit_subagent_payload(&p))
    }

    /// 서브에이전트·팀원 훅이거나 이미 바인딩된 부모 `session_id`와 다른 보조 프로세스(`claude -p` 등)의
    /// 외래 훅인지 판정한다(#30067, #29429, #28966).
    pub fn is_subagent_or_foreign_hook(&self, session: SessionId, payload: &[u8]) -> bool {
        let Ok(p) = serde_json::from_slice::<serde_json::Value>(payload) else {
            return false;
        };
        if is_explicit_subagent_payload(&p) {
            return true;
        }
        if extract_hook_transcript_path(&p)
            .is_some_and(|tp| is_agy_system_only_transcript(Path::new(tp)))
        {
            return true;
        }
        let Some(id) = extract_hook_session_id(&p) else {
            return false;
        };
        if hook_event(&p).is_some_and(|event| is_legitimate_session_id_rotation(event, &p)) {
            return false;
        }
        let _guard = lock(&self.config);
        let cleared = self.read_cleared_locked(session);
        if cleared.contains(Some(id), None) {
            return true;
        }
        let current_is_fallback = self.read_fallback_sid_locked(session).is_some_and(|fb| {
            self.read_stored(session)
                .ok()
                .flatten()
                .and_then(|s| s.session_id)
                .is_some_and(|cur| cur == fb)
        });
        if current_is_fallback {
            return false;
        }
        self.read_stored(session)
            .ok()
            .flatten()
            .and_then(|s| s.session_id)
            .is_some_and(|existing| existing != id)
    }

    /// hook JSON payload에 `"session_id"`·`"conversation_id"`·`"transcript_path"`가 있으면 디스크 기록에 적어 둔다(MK-052, OWE-944).
    /// 서브에이전트·보조 세션의 외래 훅이면 부모 `session_id`·`transcript_path`를 덮어쓰지 않고 `true`를 반환한다(#30067).
    #[cfg_attr(
        not(all(test, unix)),
        expect(dead_code, reason = "단위 테스트용 축약 진입점")
    )]
    pub fn record_hook_session(&self, session: SessionId, payload: &[u8]) -> bool {
        self.record_hook_session_with_context(session, payload, None, None)
    }

    /// 로그인 셸(`Program::Login`) 안에서 사용자가 직접 실행한 에이전트(`claude`·`codex`·`agy`·`opencode`)가
    /// 첫 훅 이벤트를 보낼 때도 `StoredLaunch`가 없으면 자동 바인딩한다(OWE-944 / MK-241).
    pub fn record_hook_session_with_context(
        &self,
        session: SessionId,
        payload: &[u8],
        agent_hint: Option<&str>,
        cwd_hint: Option<&[u8]>,
    ) -> bool {
        self.record_hook_session_with_context_and_live_agy(
            session, payload, agent_hint, cwd_hint, None,
        )
    }

    pub(crate) fn record_hook_session_with_context_and_live_agy(
        &self,
        session: SessionId,
        payload: &[u8],
        agent_hint: Option<&str>,
        cwd_hint: Option<&[u8]>,
        live_agy_presence: Option<&str>,
    ) -> bool {
        self.record_hook_identity(
            session,
            payload,
            agent_hint,
            cwd_hint,
            HookBinding::Existing,
            live_agy_presence,
        )
    }

    /// Only the registry's live foreground/caller ancestry check grants this authority.
    #[cfg_attr(
        not(all(test, unix)),
        expect(
            dead_code,
            reason = "unix unit-test wrapper without live agy presence lock"
        )
    )]
    pub(crate) fn record_foreground_hook_session(
        &self,
        session: SessionId,
        payload: &[u8],
        agent_hint: &str,
        cwd_hint: Option<&[u8]>,
    ) -> bool {
        self.record_foreground_hook_session_with_live_agy(
            session, payload, agent_hint, cwd_hint, None,
        )
    }

    /// Foreground hook recording with optional live `agy` `presence/<id>.lock` evidence so
    /// in-process subagent and native `/swarm` worker `PreInvocation` hooks never hijack the
    /// parent conversation or poison `<id>.cleared.json`.
    pub(crate) fn record_foreground_hook_session_with_live_agy(
        &self,
        session: SessionId,
        payload: &[u8],
        agent_hint: &str,
        cwd_hint: Option<&[u8]>,
        live_agy_presence: Option<&str>,
    ) -> bool {
        self.record_hook_identity(
            session,
            payload,
            Some(agent_hint),
            cwd_hint,
            HookBinding::Foreground,
            live_agy_presence,
        )
    }

    fn record_hook_identity(
        &self,
        session: SessionId,
        payload: &[u8],
        agent_hint: Option<&str>,
        cwd_hint: Option<&[u8]>,
        binding: HookBinding,
        live_agy_presence: Option<&str>,
    ) -> bool {
        if lock(&self.account_retirements).contains(&session) {
            return true;
        }
        let payload = serde_json::from_slice::<serde_json::Value>(payload);
        let id = payload.as_ref().ok().and_then(extract_hook_session_id);
        let transcript_path = payload.as_ref().ok().and_then(extract_hook_transcript_path);
        let mut explicit_subagent = payload.as_ref().is_ok_and(is_explicit_subagent_payload);
        let incoming_provider = agent_hint.and_then(ProviderKind::parse);
        let is_agy_hint = incoming_provider == Some(ProviderKind::Antigravity)
            || infer_profile_from_transcript(transcript_path) == Some("agy");
        if !explicit_subagent
            && is_agy_hint
            && is_agy_in_process_subagent_hook(
                live_agy_presence,
                None,
                id,
                transcript_path,
                payload.as_ref().ok(),
            )
        {
            explicit_subagent = true;
        }
        // provider 내부 roster는 종료를 추정하지 않는다. 한 번 사용하면 이 프로세스 수명 동안 veto한다.
        let blocked = payload.as_ref().map_or(true, |p| {
            let tool: String = p
                .get("tool_name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .chars()
                .filter(char::is_ascii_alphanumeric)
                .flat_map(char::to_lowercase)
                .collect();
            explicit_subagent
                || matches!(
                    tool.as_str(),
                    "task" | "agent" | "spawnagent" | "createteam" | "teamcreate"
                )
        });
        if blocked {
            self.block_hibernation(session);
        }
        let _guard = lock(&self.config);
        let is_explicit_resume = payload.as_ref().is_ok_and(|p| {
            hook_event(p).is_some_and(|event| matches!(event, "SessionStart" | "sessionStart"))
                && p.get("source").and_then(serde_json::Value::as_str) == Some("resume")
        });
        let mut cleared = self.read_cleared_locked(session);
        if cleared.contains(id, transcript_path.map(Path::new)) {
            if is_explicit_resume {
                if cleared.unrecord(id, transcript_path) {
                    self.write_cleared_locked(session, &cleared).ok();
                }
            } else {
                // Delayed hook from a conversation retired by `/clear` must never resurrect it.
                return true;
            }
        }
        let mut stored = match self.read_stored(session) {
            Ok(Some(stored)) => stored,
            Ok(None) => {
                let profile = agent_hint
                    .map(str::trim)
                    .filter(|s| valid_session_id(s))
                    .map(|s| {
                        let c = krill_proto::agent::canonical_id(s);
                        if c.eq_ignore_ascii_case("claude-code") {
                            "claude"
                        } else if c.eq_ignore_ascii_case("codex-cli") {
                            "codex"
                        } else {
                            c
                        }
                    })
                    .or_else(|| infer_profile_from_transcript(transcript_path));
                if payload.is_err()
                    || explicit_subagent
                    || (id.is_none() && transcript_path.is_none() && profile.is_none())
                {
                    return explicit_subagent;
                }
                let payload_cwd = payload
                    .as_ref()
                    .ok()
                    .and_then(|p| p.get("cwd").and_then(serde_json::Value::as_str))
                    .filter(|s| !s.is_empty() && s.len() <= 4096)
                    .map(|s| s.as_bytes().to_vec());
                let cwd = payload_cwd
                    .or_else(|| cwd_hint.filter(|c| !c.is_empty()).map(<[u8]>::to_vec))
                    .unwrap_or_default();
                // 로그인 셸에서 수동 실행된 에이전트는 셸 자체를 종료하면 안 되므로 휴면 종료를 막는다.
                self.block_hibernation(session);
                let bound = StoredLaunch {
                    profile: profile.unwrap_or("claude").to_owned(),
                    permission: Permission::Manual,
                    session_id: id.map(str::to_owned),
                    transcript_path: transcript_path.map(str::to_owned),
                    cwd,
                    hibernation_blocked: true,
                    account: None,
                    bot_instructions: None,
                    launched_at: now_epoch_secs(),
                };
                if let Ok(path) = self.launch_path(session) {
                    self.write_stored_locked(session, &path, &bound).ok();
                }
                return false;
            }
            Err(_) => return explicit_subagent,
        };
        let incoming_canon = agent_hint
            .map(str::trim)
            .filter(|s| valid_session_id(s))
            .map(krill_proto::agent::canonical_id);
        let stored_canon = self
            .user()
            .and_then(|user| self.agents_locked(user.as_deref()))
            .ok()
            .and_then(|agents| {
                let (_, profile) = agents.resolve(&stored.profile)?;
                Some(krill_proto::agent::executable_id(profile.program()?).to_owned())
            })
            .unwrap_or_else(|| krill_proto::agent::canonical_id(&stored.profile).to_owned());
        let stored_is_known_agent = ProviderKind::parse(&stored_canon).is_some()
            || krill_proto::agent::hooks::Agent::parse(&stored_canon).is_some();
        let provider_changed = if !stored_is_known_agent {
            false
        } else if let Some(incoming) = incoming_provider {
            ProviderKind::parse(&stored_canon).is_none_or(|existing| existing != incoming)
        } else if let Some(incoming) = incoming_canon {
            !stored_canon.eq_ignore_ascii_case(incoming)
        } else {
            false
        };
        let is_agy_session =
            is_agy_hint || ProviderKind::parse(&stored_canon) == Some(ProviderKind::Antigravity);
        if !explicit_subagent
            && !provider_changed
            && is_agy_session
            && is_agy_in_process_subagent_hook(
                live_agy_presence,
                stored.session_id.as_deref(),
                id,
                transcript_path,
                payload.as_ref().ok(),
            )
        {
            explicit_subagent = true;
            self.block_hibernation(session);
        }
        let is_fallback_stored = self
            .read_fallback_sid_locked(session)
            .is_some_and(|fb| stored.session_id.as_deref() == Some(fb.as_str()));
        let identity_changed =
            id.is_some_and(|incoming| stored.session_id.as_deref() != Some(incoming));
        let legitimate_rotation = payload.as_ref().is_ok_and(|p| {
            hook_event(p).is_some_and(|event| is_legitimate_session_id_rotation(event, p))
        });
        // A shell can start a different CLI after the previous one exits. Replace the
        // entire binding only with live caller evidence, never a nested tool's hint.
        let event_name = payload.as_ref().ok().and_then(hook_event);
        let rebind = binding == HookBinding::Foreground
            && !explicit_subagent
            && id.is_some()
            && (provider_changed
                || (!is_fallback_stored
                    && stored.session_id.is_some()
                    && identity_changed
                    && !legitimate_rotation))
            && event_name.is_some_and(|event| {
                matches!(event, "SessionStart" | "sessionStart" | "PreInvocation")
            });
        let watching_resume = lock(&self.account_resumes).contains_key(&session);
        if rebind && !watching_resume {
            let in_process_agy_rotation = !provider_changed && event_name == Some("PreInvocation");
            if in_process_agy_rotation {
                // In-process Antigravity (`agy`) `/clear` rotation: `agy` emits `PreInvocation`
                // (not `SessionStart`) with a new conversation ID inside the same live process.
                // Retire the previous conversation and preserve permission, account, and bot metadata.
                let mut cleared_changed = false;
                if let Some(old_sid) = stored.session_id.as_deref() {
                    cleared.record_id(old_sid);
                    cleared_changed = true;
                }
                if let Some(old_tp) = stored.transcript_path.as_deref()
                    && transcript_path != Some(old_tp)
                {
                    cleared.record_path(old_tp);
                    cleared_changed = true;
                }
                if cleared_changed {
                    cleared.stamp_cleared_now();
                    self.write_cleared_locked(session, &cleared).ok();
                }
            } else {
                if let Some(provider) = incoming_provider {
                    provider.as_str().clone_into(&mut stored.profile);
                } else if let Some(canon) = incoming_canon {
                    canon.clone_into(&mut stored.profile);
                }
                stored.permission = Permission::Manual;
                stored.account = None;
                stored.hibernation_blocked = true;
                self.block_hibernation(session);
            }
            stored.session_id = id.map(str::to_owned);
            stored.transcript_path = transcript_path.map(str::to_owned);
            let next_cwd = payload
                .as_ref()
                .ok()
                .and_then(|p| p.get("cwd").and_then(serde_json::Value::as_str))
                .filter(|cwd| !cwd.is_empty() && cwd.len() <= 4096)
                .map(|cwd| cwd.as_bytes().to_vec())
                .or_else(|| cwd_hint.filter(|c| !c.is_empty()).map(<[u8]>::to_vec));
            if in_process_agy_rotation {
                if let Some(cwd) = next_cwd {
                    stored.cwd = cwd;
                }
            } else {
                stored.cwd = next_cwd.unwrap_or_default();
            }
            self.write_stored_preserving_launched_at(session, &mut stored)
                .ok();
            return false;
        }
        // A matching ID alone cannot authenticate a different provider's hook, nor
        // can an unexpected foreground conversation confirm an in-flight resume.
        if provider_changed || (watching_resume && identity_changed) {
            self.block_hibernation(session);
            return true;
        }
        let foreign_session_id = if is_fallback_stored {
            false
        } else {
            match (stored.session_id.as_deref(), id, payload.as_ref().ok()) {
                (Some(existing), Some(incoming), Some(p)) if existing != incoming => {
                    match hook_event(p) {
                        Some(event) => !is_legitimate_session_id_rotation(event, p),
                        None => true,
                    }
                }
                _ => false,
            }
        };
        let is_subagent_or_foreign = explicit_subagent || foreign_session_id;
        if !is_subagent_or_foreign
            && let Some(id) = id
            && payload
                .as_ref()
                .ok()
                .and_then(hook_event)
                .is_some_and(|event| {
                    matches!(
                        event,
                        "SessionStart"
                            | "sessionStart"
                            | "PreInvocation"
                            | "UserPromptSubmit"
                            | "PreToolUse"
                    )
                })
        {
            self.observe_account_resume(session, id);
        }

        if foreign_session_id {
            self.block_hibernation(session);
        }
        let next_blocked = blocked || explicit_subagent || foreign_session_id;
        let had_session_id = stored.session_id.is_some();
        let is_terminal_clear_rotation = !is_subagent_or_foreign
            && event_name.is_some_and(|event| matches!(event, "SessionStart" | "sessionStart"))
            && payload
                .as_ref()
                .ok()
                .and_then(|p| p.get("source").and_then(serde_json::Value::as_str))
                == Some("clear")
            && had_session_id
            && id != stored.session_id.as_deref();
        if is_terminal_clear_rotation {
            if let Some(old_sid) = stored.session_id.as_deref() {
                cleared.record_id(old_sid);
            }
            if let Some(old_tp) = stored.transcript_path.as_deref()
                && transcript_path != Some(old_tp)
            {
                cleared.record_path(old_tp);
            }
            cleared.stamp_cleared_now();
            self.write_cleared_locked(session, &cleared).ok();
        }
        let should_promote_fallback = !is_subagent_or_foreign && is_fallback_stored && id.is_some();
        let should_update_id = !is_subagent_or_foreign
            && id.is_some_and(|incoming| stored.session_id.as_deref() != Some(incoming));
        let should_clear_stale_id = is_terminal_clear_rotation && id.is_none();
        let should_update_transcript = !is_subagent_or_foreign
            && transcript_path
                .is_some_and(|incoming| stored.transcript_path.as_deref() != Some(incoming));
        let should_clear_stale_transcript = (should_update_id || should_clear_stale_id)
            && had_session_id
            && transcript_path.is_none()
            && stored.transcript_path.is_some();
        if !should_update_id
            && !should_clear_stale_id
            && !should_update_transcript
            && !should_clear_stale_transcript
            && !should_promote_fallback
            && (!next_blocked || stored.hibernation_blocked)
        {
            return is_subagent_or_foreign;
        }
        if should_update_id && let Some(id) = id {
            stored.session_id = Some(id.to_owned());
            self.write_fallback_sid_locked(session, None);
        } else if should_promote_fallback {
            self.write_fallback_sid_locked(session, None);
        } else if should_clear_stale_id {
            stored.session_id = None;
            self.write_fallback_sid_locked(session, None);
        }
        if should_update_transcript && let Some(tp) = transcript_path {
            stored.transcript_path = Some(tp.to_owned());
        } else if should_clear_stale_transcript {
            stored.transcript_path = None;
        }
        stored.hibernation_blocked |= next_blocked;
        self.write_stored_preserving_launched_at(session, &mut stored)
            .ok();
        is_subagent_or_foreign
    }

    /// 실행 중인 에이전트 프로세스(`presence/<id>.lock` 등)에서 발견한 대화 ID·트랜스크립트 경로를
    /// 아직 `session_id` 또는 `transcript_path`가 비어 있는 기존 `StoredLaunch`에 기록한다.
    pub fn bind_discovered_session(
        &self,
        session: SessionId,
        session_id: &str,
        transcript_path: Option<&Path>,
    ) {
        if !valid_session_id(session_id) {
            return;
        }
        let _guard = lock(&self.config);
        let cleared = self.read_cleared_locked(session);
        if cleared.contains(Some(session_id), transcript_path) {
            return;
        }
        let Ok(Some(mut stored)) = self.read_stored(session) else {
            return;
        };
        let was_fallback = self
            .read_fallback_sid_locked(session)
            .is_some_and(|fb| stored.session_id.as_deref() == Some(fb.as_str()));
        if !was_fallback
            && stored
                .session_id
                .as_deref()
                .is_some_and(|existing| existing != session_id)
        {
            return;
        }
        let mut changed = false;
        if stored.session_id.is_none()
            || (was_fallback && stored.session_id.as_deref() != Some(session_id))
        {
            stored.session_id = Some(session_id.to_owned());
            changed = true;
        }
        if was_fallback {
            self.write_fallback_sid_locked(session, None);
        }
        if let Some(tp) = transcript_path
            .and_then(Path::to_str)
            .map(str::trim)
            .filter(|p| valid_transcript_path(p))
        {
            let should_upgrade_db_path = stored
                .transcript_path
                .as_deref()
                .is_some_and(|old| should_upgrade_agy_transcript_path(old, tp));
            if stored.transcript_path.is_none() || should_upgrade_db_path || was_fallback {
                stored.transcript_path = Some(tp.to_owned());
                changed = true;
            }
        }
        if !changed {
            return;
        }
        self.write_stored_preserving_launched_at(session, &mut stored)
            .ok();
    }

    /// Records an unambiguous CWD/recency-discovered conversation `(session_id, transcript_path)`
    /// for hookless runtimes (`opencode`, `pi`, hookless `codex`, `DAEMON-4`) ONLY while the
    /// session has no authoritative `session_id`, tagging it as a non-authoritative fallback binding
    /// so `claimed_transcripts`, chat re-entry, and `Registry::resume` work reliably while
    /// account-switch retirement still requires authoritative hook/process-handle proof.
    /// When `session` already has a fallback binding for `session_id`, fills or upgrades
    /// `transcript_path` WITHOUT clearing the `.fallback.json` marker (no self-promotion).
    pub fn bind_fallback_session(
        &self,
        session: SessionId,
        session_id: &str,
        transcript_path: Option<&Path>,
    ) {
        if !valid_session_id(session_id) {
            return;
        }
        let _guard = lock(&self.config);
        let cleared = self.read_cleared_locked(session);
        if cleared.contains(Some(session_id), transcript_path) {
            return;
        }
        let Ok(Some(mut stored)) = self.read_stored(session) else {
            return;
        };
        let was_fallback = self
            .read_fallback_sid_locked(session)
            .is_some_and(|fb| stored.session_id.as_deref() == Some(fb.as_str()));
        let mut changed = false;
        if stored.session_id.is_none() {
            stored.session_id = Some(session_id.to_owned());
            changed = true;
        } else if !was_fallback || stored.session_id.as_deref() != Some(session_id) {
            return;
        }
        if let Some(tp) = transcript_path
            .and_then(Path::to_str)
            .map(str::trim)
            .filter(|p| valid_transcript_path(p))
        {
            let should_upgrade_db_path = stored
                .transcript_path
                .as_deref()
                .is_some_and(|old| should_upgrade_agy_transcript_path(old, tp));
            if stored.transcript_path.is_none() || should_upgrade_db_path {
                stored.transcript_path = Some(tp.to_owned());
                changed = true;
            }
        }
        if !changed {
            return;
        }
        self.write_fallback_sid_locked(session, Some(session_id));
        self.write_stored_preserving_launched_at(session, &mut stored)
            .ok();
    }

    /// 세션 실행 기록(`agent-launches/<id>.json`)의 최초 생성 시각(epoch 초).
    /// JSON의 불변 `launched_at` 필드를 우선 반환하고, 구버전 파일만 파일 메타데이터로 폴백한다.
    pub fn launched_at(&self, session: SessionId) -> Option<u64> {
        let _guard = lock(&self.config);
        if let Ok(Some(stored)) = self.read_stored(session)
            && let Some(launched) = stored.launched_at
        {
            return Some(launched);
        }
        let path = self.launch_path(session).ok()?;
        file_launched_at(&path)
    }

    /// 다른 세션(`exclude` 제외)이 이미 바인딩한 `session_id`와 `transcript_path` 집합을 반환한다.
    pub fn claimed_transcripts(
        &self,
        exclude: SessionId,
    ) -> (
        std::collections::BTreeSet<String>,
        std::collections::BTreeSet<PathBuf>,
    ) {
        let mut sids = std::collections::BTreeSet::new();
        let mut paths = std::collections::BTreeSet::new();
        let Some(dir) = self.dir.as_ref().map(|d| d.join("agent-launches")) else {
            return (sids, paths);
        };
        let _guard = lock(&self.config);
        let dir_stamp = cache::stamp(&dir);
        let mut claimed = lock(&self.claimed_cache);
        let cache_hit = claimed
            .as_ref()
            .is_some_and(|c| c.dir_stamp == dir_stamp && dir_stamp.is_some());
        if !cache_hit {
            let mut by_session = std::collections::HashMap::new();
            if let Ok(entries) = fs::read_dir(&dir) {
                for (sid_num, entry) in entries
                    .flatten()
                    .filter_map(|entry| {
                        let sid_num = entry
                            .file_name()
                            .to_str()
                            .and_then(|n| n.strip_suffix(".json"))
                            .and_then(|s| s.parse::<u64>().ok())?;
                        Some((SessionId(sid_num), entry))
                    })
                    .take(512)
                {
                    let Ok(bytes) = fs::read(entry.path()) else {
                        continue;
                    };
                    let Ok(stored) = serde_json::from_slice::<StoredLaunch>(&bytes) else {
                        continue;
                    };
                    let sid = stored.session_id.filter(|s| !s.trim().is_empty());
                    let tp = stored
                        .transcript_path
                        .filter(|s| !s.trim().is_empty())
                        .map(PathBuf::from);
                    if sid.is_some() || tp.is_some() {
                        by_session.insert(sid_num, (sid, tp));
                    }
                }
            }
            *claimed = Some(ClaimedCache {
                dir_stamp,
                by_session,
            });
        }
        if let Some(entry) = claimed.as_ref() {
            for (&session, (sid, tp)) in &entry.by_session {
                if session == exclude {
                    continue;
                }
                if let Some(sid) = sid {
                    sids.insert(sid.clone());
                }
                if let Some(tp) = tp {
                    paths.insert(tp.clone());
                }
            }
        }
        (sids, paths)
    }

    /// Self-heals an `agy` session whose stored binding was hijacked by an in-process subagent or
    /// native `/swarm` worker transcript (`SYSTEM`-only) while the live `agy` process still holds
    /// `presence/<live_id>.lock` for the real interactive conversation.
    pub(crate) fn repair_agy_hijacked_binding(
        &self,
        session: SessionId,
        live_id: &str,
        live_path: &Path,
    ) -> bool {
        if !valid_session_id(live_id) {
            return false;
        }
        let Some(live_path_str) = live_path.to_str().filter(|p| valid_transcript_path(p)) else {
            return false;
        };
        if is_agy_system_only_transcript(live_path) {
            return false;
        }
        let _guard = lock(&self.config);
        let Ok(Some(mut stored)) = self.read_stored(session) else {
            return false;
        };
        if stored.session_id.as_deref() == Some(live_id) {
            return false;
        }
        let hijacked_by_system_only = stored
            .transcript_path
            .as_deref()
            .is_some_and(|tp| is_agy_system_only_transcript(Path::new(tp)));
        if !hijacked_by_system_only {
            return false;
        }

        let mut cleared = self.read_cleared_locked(session);
        let mut system_only_ids: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        for tp in &cleared.transcript_paths {
            let p = Path::new(tp);
            if is_agy_system_only_transcript(p)
                && let Some((_, cid)) = crate::agent_history::vault::agy_root_and_id_from_path(p)
            {
                system_only_ids.insert(cid);
            }
        }
        cleared.unrecord(Some(live_id), Some(live_path_str));
        cleared
            .session_ids
            .retain(|sid| sid != live_id && !system_only_ids.contains(sid));
        cleared.transcript_paths.retain(|tp| {
            let p = Path::new(tp);
            if is_agy_system_only_transcript(p) {
                return false;
            }
            crate::agent_history::vault::agy_root_and_id_from_path(p)
                .is_none_or(|(_, cid)| cid != live_id)
        });
        if cleared.session_ids.is_empty() && cleared.transcript_paths.is_empty() {
            cleared.cleared_at = None;
            cleared.cleared_at_ms = None;
        }
        self.write_cleared_locked(session, &cleared).ok();

        stored.session_id = Some(live_id.to_owned());
        stored.transcript_path = Some(live_path_str.to_owned());
        self.write_fallback_sid_locked(session, None);
        if self
            .write_stored_preserving_launched_at(session, &mut stored)
            .is_err()
        {
            return false;
        }
        if matches!(inspect_agy_transcript(live_path), AgyTranscriptKind::User) {
            self.mark_verified_agy_user_transcript(live_path_str);
        }
        true
    }

    pub fn block_hibernation(&self, session: SessionId) {
        lock(&self.veto).insert(session);
    }

    /// Freeze only hook identity updates, allowing the holder's exit observer to run.
    /// The caller serializes this transition with hooks through `Registry::hook_commit`.
    pub(crate) fn retire_account_binding(&self, session: SessionId) -> RetiringBinding<'_> {
        lock(&self.account_retirements).insert(session);
        RetiringBinding {
            control: self,
            session,
        }
    }

    pub(crate) fn account_binding_retiring(&self, session: SessionId) -> bool {
        lock(&self.account_retirements).contains(&session)
    }

    pub fn hibernation_blocked(&self, session: SessionId) -> bool {
        lock(&self.veto).contains(&session)
    }

    /// Prune expired orphan metadata before the daemon accepts new launches. Keep holder-owned
    /// sessions (including failed reader reattachments), cold history and hibernation resumes.
    /// This is startup-only: a running daemon may have remembered a launch before registering it.
    pub fn sweep(&self, kept: &[SessionId], now: std::time::SystemTime) -> io::Result<()> {
        let Some(root) = &self.dir else { return Ok(()) };
        let _guard = lock(&self.config);
        let entries = match fs::read_dir(root.join("agent-launches")) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            result => result?,
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let Some(id) = name
                .to_str()
                .and_then(|name| {
                    name.strip_suffix(".cleared.json")
                        .or_else(|| name.strip_suffix(".fallback.json"))
                        .or_else(|| name.strip_suffix(".osc-resume.json"))
                        .or_else(|| name.strip_suffix(".json"))
                })
                .and_then(|name| name.parse::<u64>().ok())
                .map(SessionId)
            else {
                continue;
            };
            if kept.contains(&id) {
                continue;
            }
            let metadata = entry.metadata()?;
            if !metadata.is_file()
                || now.duration_since(metadata.modified()?).unwrap_or_default()
                    <= crate::store::Limits::default().keep_closed
                || root
                    .join("sessions")
                    .join(format!("{}.noindex", id.0))
                    .try_exists()?
                || root
                    .join("hibernated")
                    .join(id.0.to_string())
                    .try_exists()?
            {
                continue;
            }
            fs::remove_file(entry.path())?;
            lock(&self.stored_cache).remove(&id);
            lock(&self.cleared).remove(&id);
            *lock(&self.claimed_cache) = None;
        }
        Ok(())
    }

    pub fn forget(&self, session: SessionId) {
        self.finish_account_resume(session);
        lock(&self.veto).remove(&session);
        self.clear_rate_limited(session);
        let _guard = lock(&self.config);
        lock(&self.cleared).remove(&session);
        lock(&self.stored_cache).remove(&session);
        if let Some(claimed) = lock(&self.claimed_cache).as_mut() {
            claimed.by_session.remove(&session);
        }
        lock(&self.fallback_bindings).remove(&session);
        if let Ok(path) = self.launch_path(session) {
            fs::remove_file(path).ok();
        }
        if let Ok(path) = self.cleared_path(session) {
            fs::remove_file(path).ok();
        }
        if let Ok(path) = self.fallback_path(session) {
            fs::remove_file(path).ok();
        }
        if let Ok(path) = self.osc_resume_path(session) {
            fs::remove_file(path).ok();
        }
        if let Some(claimed) = lock(&self.claimed_cache).as_mut() {
            claimed.dir_stamp = self.launches_dir_stamp();
        }
    }
}

pub(crate) struct RetiringBinding<'a> {
    control: &'a Control,
    session: SessionId,
}

impl Drop for RetiringBinding<'_> {
    fn drop(&mut self) {
        lock(&self.control.account_retirements).remove(&self.session);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HookBinding {
    Existing,
    Foreground,
}

fn unknown_roster() -> bool {
    true
}

fn now_epoch_secs() -> Option<u64> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

fn now_epoch_ms() -> Option<u64> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn file_launched_at(path: &Path) -> Option<u64> {
    let meta = fs::metadata(path).ok()?;
    meta.created()
        .or_else(|_| meta.modified())
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

pub(crate) fn hook_payload_session_id(payload: &[u8]) -> Option<String> {
    let value = serde_json::from_slice::<serde_json::Value>(payload).ok()?;
    extract_hook_session_id(&value).map(str::to_owned)
}

fn extract_hook_session_id(p: &serde_json::Value) -> Option<&str> {
    p.get("session_id")
        .or_else(|| p.get("conversation_id"))
        .or_else(|| p.get("conversationId"))
        .and_then(serde_json::Value::as_str)
        .filter(|id| valid_session_id(id))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AgyTranscriptKind {
    User,
    SystemOnly,
    Unknown,
}

fn inspect_agy_jsonl_file(path: &Path) -> AgyTranscriptKind {
    use std::io::{BufRead, Read};
    let Ok(file) = fs::File::open(path) else {
        return AgyTranscriptKind::Unknown;
    };
    let mut reader = std::io::BufReader::with_capacity(8192, file.take(64 * 1024));
    let mut line = Vec::new();
    let mut saw_system = false;
    let mut parsed_records = 0usize;
    for _ in 0..64 {
        line.clear();
        let Ok(n) = reader.read_until(b'\n', &mut line) else {
            break;
        };
        if n == 0 {
            break;
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let Ok(v) = serde_json::from_slice::<serde_json::Value>(&line) else {
            // A huge user prompt line truncated at the 64 KiB cap still carries its source/type
            // keys near the start of the JSON object; never misclassify it as SystemOnly.
            let prefix = line
                .get(..line.len().min(512))
                .and_then(|s| std::str::from_utf8(s).ok())
                .unwrap_or("");
            if prefix.contains("\"USER_EXPLICIT\"")
                || prefix.contains("\"USER_INPUT\"")
                || prefix.contains("\"role\":\"user\"")
                || prefix.contains("\"role\": \"user\"")
            {
                return AgyTranscriptKind::User;
            }
            continue;
        };
        parsed_records += 1;
        let source = v
            .get("source")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let rec_type = v
            .get("type")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let role = v
            .get("role")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        if matches!(source, "USER_EXPLICIT" | "USER") || rec_type == "USER_INPUT" || role == "user"
        {
            return AgyTranscriptKind::User;
        }
        if source == "SYSTEM" || rec_type == "SYSTEM_MESSAGE" || role == "system" {
            saw_system = true;
        }
    }
    if parsed_records > 0 && saw_system {
        AgyTranscriptKind::SystemOnly
    } else {
        AgyTranscriptKind::Unknown
    }
}

/// Inspects an `agy` transcript `.jsonl` file (bounded to 64 KiB / 64 lines) to distinguish real
/// user-initiated conversations (`USER_EXPLICIT`) from in-process subagents and native `/swarm`
/// workers (`SYSTEM` / `SYSTEM_MESSAGE` with zero user turns).
pub(crate) fn inspect_agy_transcript(path: &Path) -> AgyTranscriptKind {
    if !path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("jsonl"))
    {
        return AgyTranscriptKind::Unknown;
    }
    let kind = inspect_agy_jsonl_file(path);
    if kind != AgyTranscriptKind::Unknown {
        return kind;
    }
    if path.file_name().and_then(|n| n.to_str()) == Some("transcript_full.jsonl")
        && let Some(compact) = path.parent().map(|d| d.join("transcript.jsonl"))
    {
        return inspect_agy_jsonl_file(&compact);
    }
    AgyTranscriptKind::Unknown
}

pub(crate) fn is_agy_system_only_transcript(path: &Path) -> bool {
    inspect_agy_transcript(path) == AgyTranscriptKind::SystemOnly
}

fn agy_sibling_presence_lacks_incoming(
    existing_id: &str,
    incoming_id: &str,
    transcript_path: Option<&str>,
) -> bool {
    let Some(tp) = transcript_path else {
        return false;
    };
    let Some((agy_root, conv_id)) =
        crate::agent_history::vault::agy_root_and_id_from_path(Path::new(tp))
    else {
        return false;
    };
    if conv_id != incoming_id {
        return false;
    }
    let presence = agy_root.join("presence");
    presence.is_dir()
        && presence.join(format!("{existing_id}.lock")).is_file()
        && !presence.join(format!("{incoming_id}.lock")).exists()
}

fn is_agy_in_process_subagent_hook(
    live_agy_presence: Option<&str>,
    stored_sid: Option<&str>,
    incoming_id: Option<&str>,
    transcript_path: Option<&str>,
    payload: Option<&serde_json::Value>,
) -> bool {
    if let Some(live_id) = live_agy_presence {
        if let Some(incoming) = incoming_id {
            return incoming != live_id;
        }
        return false;
    }
    if transcript_path.is_some_and(|tp| is_agy_system_only_transcript(Path::new(tp))) {
        return true;
    }
    if let (Some(existing), Some(incoming)) = (stored_sid, incoming_id)
        && existing != incoming
    {
        if agy_sibling_presence_lacks_incoming(existing, incoming, transcript_path) {
            return true;
        }
        if payload.is_some_and(|p| {
            hook_event(p) == Some("PreInvocation")
                && p.get("lastUserInput")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|s| s.trim().is_empty())
        }) {
            return true;
        }
    }
    false
}

pub(crate) fn is_agy_conversation_db_path(path: &str) -> bool {
    let p = Path::new(path);
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("db"))
        && p.parent()
            .and_then(Path::file_name)
            .and_then(|n| n.to_str())
            == Some("conversations")
        && p.file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(valid_session_id)
}

pub(crate) fn is_agy_compact_transcript_path(path: &str) -> bool {
    let p = Path::new(path);
    p.file_name().and_then(|n| n.to_str()) == Some("transcript.jsonl")
        && p.parent()
            .is_some_and(|d| d.ends_with(".system_generated/logs"))
}

pub(crate) fn should_upgrade_agy_transcript_path(existing: &str, incoming: &str) -> bool {
    (is_agy_conversation_db_path(existing) && !is_agy_conversation_db_path(incoming))
        || (is_agy_compact_transcript_path(existing)
            && Path::new(incoming).file_name().and_then(|n| n.to_str())
                == Some("transcript_full.jsonl"))
}

pub(crate) fn valid_transcript_path(path: &str) -> bool {
    if path.is_empty() || path.len() > 4096 || path.contains('\0') {
        return false;
    }
    let p = Path::new(path);
    p.is_absolute()
        && !p
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        && (p.extension().and_then(|e| e.to_str()).is_some_and(|ext| {
            ext.eq_ignore_ascii_case("jsonl") || ext.eq_ignore_ascii_case("json")
        }) || p.file_name().is_some_and(|name| name == "opencode.db")
            || is_agy_conversation_db_path(path))
}

fn extract_hook_transcript_path(p: &serde_json::Value) -> Option<&str> {
    p.get("transcript_path")
        .or_else(|| p.get("transcriptPath"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|path| valid_transcript_path(path))
}

fn infer_profile_from_transcript(transcript_path: Option<&str>) -> Option<&'static str> {
    let path = transcript_path?;
    if path.contains(".codex") || path.contains("/codex/") {
        Some("codex")
    } else if path.contains(".gemini") || path.contains("antigravity") {
        Some("agy")
    } else if path.contains("opencode") {
        Some("opencode")
    } else if path.contains(".pi/") || path.contains(".pi\\") {
        Some("pi")
    } else if path.contains(".claude") || path.contains("/claude/") {
        Some("claude")
    } else {
        None
    }
}

fn hook_event(p: &serde_json::Value) -> Option<&str> {
    p.get("hook_event_name")
        .or_else(|| p.get("hookEventName"))
        .or_else(|| p.get("event"))
        .and_then(serde_json::Value::as_str)
}

fn is_explicit_subagent_payload(p: &serde_json::Value) -> bool {
    let event = hook_event(p).unwrap_or("");
    if event.starts_with("Subagent") || event.starts_with("Teammate") {
        return true;
    }
    if p.get("is_subagent")
        .or_else(|| p.get("isSubagent"))
        .and_then(serde_json::Value::as_bool)
        == Some(true)
    {
        return true;
    }
    [
        "agent_id",
        "agentId",
        "subagent_id",
        "subagentId",
        "parent_session_id",
        "parentSessionId",
        "teammate_id",
        "teammateId",
    ]
    .iter()
    .any(|key| {
        p.get(*key)
            .and_then(serde_json::Value::as_str)
            .is_some_and(|s| !s.is_empty())
    })
}

fn is_legitimate_session_id_rotation(event: &str, p: &serde_json::Value) -> bool {
    matches!(event, "SessionStart" | "sessionStart")
        && matches!(
            p.get("source").and_then(serde_json::Value::as_str),
            Some("clear" | "resume" | "compact")
        )
}

/// 대화 ID를 옵션이나 경로로 해석하지 않게 ASCII 식별자로 제한한다.
pub(crate) fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_AGENT_TEXT
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn osc_program_basename(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    if base.is_empty() {
        return None;
    }
    let lower = base.to_ascii_lowercase();
    let stem = lower
        .strip_suffix(".exe")
        .or_else(|| lower.strip_suffix(".cmd"))
        .unwrap_or(&lower);
    (!stem.is_empty()).then(|| stem.to_owned())
}

fn check_limits(agents: &Agents) -> io::Result<()> {
    if agents.profiles.len() > MAX_AGENT_PROFILES
        || agents
            .profiles
            .iter()
            .any(|(id, profile)| id.len() > MAX_AGENT_TEXT || profile.name.len() > MAX_AGENT_TEXT)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "agent profiles exceed limit",
        ));
    }
    Ok(())
}

#[cfg(test)]
#[cfg(unix)]
mod tests;
