// Adapted from Orca (Copyright (c) 2026 Lovecast Inc., MIT License).
//! Persistent bot registry, home directory lifecycle, `SOUL.md`/`MEMORY.md` guard,
//! conversation links, access requests, group chats, `.zip` packaging, and external bot migration.
//!
//! Layout under `<state_dir>/bots/`:
//! - `bots.json` (`0o600`): index of configured [`BotConfig`] entries.
//! - `<slug>/`: bot home managed by [`krill_proto::bots::home::init_bot_home`].
//! - `links.json` (`0o600`): [`ExternalConversationLink`] mappings.
//! - `access_requests.json` (`0o600`): [`BotAccessRequest`] ledger.
//! - `groups.json` (`0o600`): [`BotGroupChat`] definitions.
//! - `suggestions.json` (`0o600`): cached [`BotSuggestion`] records from Look Around.
//! - `imported_sources.json` (`0o600`): idempotency ledger for external bot migrations.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use krill_proto::SessionId;
use krill_proto::bots::{
    ActsFor, BOT_MEMORY_SEED, BotAccessRequest, BotAccessRequestStatus, BotAvatarData, BotConfig,
    BotConnectorConfig, BotEventRuleConfig, BotFolder, BotGroupChat, BotId, BotItemsStale,
    BotMcpToolConfig, BotMember, BotMemoryHistoryEntry, BotMemoryTopicInfo, BotOffer,
    BotPackageExportOptions, BotScheduleConfig, BotSettingsExtras, BotSlug, BotSuggestion,
    CreateBotParams, CreateBotV2Params, DefaultTrackerBots, ExternalBotCandidate,
    ExternalBotSourceApp, ExternalConversationLink, ExternalSource, FieldPatch, LookAroundEvery,
    MAX_AVATAR_PNG_BYTES, MAX_BOT_FOLDERS, MAX_RPC_AVATAR_PNG_BYTES, MAX_RPC_ZIP_BYTES,
    MemoryDeletionViolation, TidyEvery, UpdateBotExtrasParams, UpdateBotParams, append_memory_fact,
    assert_bot_owns_home, bot_slug_from_name, default_mascot,
    discover_external_bots as proto_discover_external_bots, export_bot_home_zip, find_bot_mcp_app,
    find_bot_template, forget_memory_fact, import_bot_zip, init_bot_home, materialize_bot_skills,
    soul_description, strip_png_metadata, validate_bot_name, validate_bot_slug,
    validate_memory_edit,
};
use krill_proto::os::fs::DirBuilderExt as _;
use krill_proto::os::{canonicalize, write_atomic_0600};
use ring::rand::{SecureRandom as _, SystemRandom};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::bots::connectors::AccessDecision;
use crate::bots::memory_history;
use crate::bots::secrets::ensure_no_symlink_path;
use crate::session::lock;

const MAX_WORKSPACE_PATH_BYTES: usize = 4096;

/// Validates and normalizes an optional linked project/workspace path (`B-05`).
/// Empty/whitespace-only inputs normalize to `Ok(None)`. Rejects control characters or paths
/// exceeding 4096 bytes.
pub(crate) fn validate_workspace_path(raw: &str) -> Result<Option<String>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > MAX_WORKSPACE_PATH_BYTES || trimmed.chars().any(char::is_control) {
        return Err(
            "linked project path must not contain control characters or exceed 4096 bytes"
                .to_owned(),
        );
    }
    Ok(Some(trimmed.to_owned()))
}

const BOT_OFFERS_FILE: &str = "offers.json";
const BOTS_INDEX_FILE: &str = "bots.json";
/// Settings Orca keeps on the bot that the wire `BotConfig` can't carry (see `BotSettingsExtras`).
const SETTINGS_EXTRAS_FILE: &str = "bot-settings.json";
const LINKS_FILE: &str = "links.json";
const ACCESS_REQUESTS_FILE: &str = "access_requests.json";
const ACCESS_META_FILE: &str = "access_meta.json";
const GROUPS_FILE: &str = "groups.json";
const FOLDERS_FILE: &str = "folders.json";
static NEXT_FOLDER_SEQ: AtomicU64 = AtomicU64::new(1);
const SUGGESTIONS_FILE: &str = "suggestions.json";
const IMPORTED_SOURCES_FILE: &str = "imported_sources.json";
const DEFAULT_TRACKERS_FILE: &str = "default-trackers.json";
const EVENTS_FILE: &str = "events.json";
const AVATAR_FILE: &str = "avatar.png";
const MAX_JSON_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const MAX_TEXT_FILE_BYTES: usize = 2 * 1024 * 1024;
const MAX_PENDING_ACCESS_PER_BOT: usize = 50;
const ACCESS_NOTIFY_THROTTLE_MS: u64 = 60_000;
const PAIRING_CODE_CHARS: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const PAIRING_ATTEMPT_WINDOW_MS: u64 = 60_000;
const PAIRING_MAX_FAILURES_PER_WINDOW: usize = 10;

static ID_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct AccessMetaEntry {
    pairing_code: String,
    #[serde(default)]
    workspace_id: Option<String>,
    #[serde(default)]
    last_notified_ms: u64,
}

/// Error returned when a guarded `MEMORY.md` update fails or I/O fails.
#[derive(Debug)]
pub enum MemoryUpdateError {
    DeletionBlocked(MemoryDeletionViolation),
    Io(io::Error),
}

impl fmt::Display for MemoryUpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DeletionBlocked(v) => write!(f, "MemoryDeletionViolation: {v}"),
            Self::Io(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for MemoryUpdateError {}

impl From<io::Error> for MemoryUpdateError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

const MAX_CACHED_AVATARS: usize = 32;
const MAX_CACHED_AVATAR_TOTAL_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
struct StoreFileStamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}

fn file_stamp_from_meta(meta: &fs::Metadata) -> StoreFileStamp {
    #[cfg(unix)]
    let identity = {
        use std::os::unix::fs::MetadataExt as _;
        (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec())
    };
    StoreFileStamp {
        len: meta.len(),
        modified: meta.modified().ok(),
        #[cfg(unix)]
        identity,
    }
}

/// Validates that `path` is not a symlink and returns its [`StoreFileStamp`], or `Ok(None)` if missing.
fn stamp_regular_file(path: &Path) -> io::Result<Option<StoreFileStamp>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "refusing to follow symlink inside bot store",
                ));
            }
            Ok(Some(file_stamp_from_meta(&meta)))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

#[derive(Default)]
struct StoreCache {
    bots: Option<(StoreFileStamp, Vec<BotConfig>)>,
    groups: Option<(StoreFileStamp, Vec<BotGroupChat>)>,
    folders: Option<(StoreFileStamp, Vec<BotFolder>)>,
    offers: Option<(StoreFileStamp, Vec<BotOffer>)>,
    access_requests: Option<(StoreFileStamp, Vec<BotAccessRequest>)>,
    suggestions: Option<(StoreFileStamp, Vec<BotSuggestion>)>,
    settings_extras: Option<(StoreFileStamp, BTreeMap<String, BotSettingsExtras>)>,
    avatars: BTreeMap<PathBuf, (StoreFileStamp, Vec<u8>)>,
    avatar_bytes: usize,
    mutation_rev: u64,
}

impl StoreCache {
    fn invalidate_file(&mut self, filename: &str) {
        self.mutation_rev = self.mutation_rev.wrapping_add(1);
        match filename {
            BOTS_INDEX_FILE => self.bots = None,
            GROUPS_FILE => self.groups = None,
            FOLDERS_FILE => self.folders = None,
            BOT_OFFERS_FILE => self.offers = None,
            ACCESS_REQUESTS_FILE => self.access_requests = None,
            SUGGESTIONS_FILE => self.suggestions = None,
            SETTINGS_EXTRAS_FILE => self.settings_extras = None,
            _ => {}
        }
    }

    fn invalidate_avatar(&mut self, path: &Path) {
        if let Some((_, bytes)) = self.avatars.remove(path) {
            self.avatar_bytes = self.avatar_bytes.saturating_sub(bytes.len());
        }
    }

    fn clear_avatars(&mut self) {
        self.avatars.clear();
        self.avatar_bytes = 0;
    }

    fn insert_avatar(&mut self, path: PathBuf, stamp: StoreFileStamp, bytes: Vec<u8>) {
        if bytes.len() > MAX_CACHED_AVATAR_TOTAL_BYTES {
            return;
        }
        self.invalidate_avatar(&path);
        while self.avatars.len() >= MAX_CACHED_AVATARS
            || self.avatar_bytes.saturating_add(bytes.len()) > MAX_CACHED_AVATAR_TOTAL_BYTES
        {
            let Some((_, (_, evicted))) = self.avatars.pop_first() else {
                break;
            };
            self.avatar_bytes = self.avatar_bytes.saturating_sub(evicted.len());
        }
        self.avatar_bytes = self.avatar_bytes.saturating_add(bytes.len());
        self.avatars.insert(path, (stamp, bytes));
    }
}

/// Persistent store for Krill Bots under `<state_dir>/bots/`.
pub struct BotStore {
    root: PathBuf,
    io_lock: Mutex<()>,
    cache: Mutex<StoreCache>,
    pairing_failures: Mutex<Vec<u64>>,
}

impl fmt::Debug for BotStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BotStore").finish_non_exhaustive()
    }
}

impl BotStore {
    /// Creates a lazy store handle pointing at `<state_dir>/bots`. Does zero I/O.
    #[must_use]
    pub fn new(bots_root: PathBuf) -> Self {
        Self {
            root: bots_root,
            io_lock: Mutex::new(()),
            cache: Mutex::new(StoreCache::default()),
            pairing_failures: Mutex::new(Vec::new()),
        }
    }

    /// Returns `true` if `bots.json` already exists on disk (cheap stat for lazy activation).
    #[must_use]
    pub fn index_exists_at(state_dir: &Path) -> bool {
        state_dir.join("bots").join(BOTS_INDEX_FILE).exists()
    }

    /// Returns the `<state_dir>/bots` root directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Returns the home directory path `<bots_root>/<slug>` for `bot`.
    #[must_use]
    pub fn bot_home(&self, bot: &BotConfig) -> PathBuf {
        self.root.join(bot.slug.as_str())
    }

    /// Lists all persisted bots.
    pub fn list_bots(&self) -> io::Result<Vec<BotConfig>> {
        let _guard = lock(&self.io_lock);
        self.read_bots()
    }

    /// Gets a bot by exact [`BotId`].
    pub fn get_bot(&self, bot_id: &BotId) -> io::Result<Option<BotConfig>> {
        let bots = self.list_bots()?;
        Ok(bots.into_iter().find(|b| &b.id == bot_id))
    }

    /// Resolves a bot by ID, slug, `bot:<slug>`/`bot:<name>`, or case-insensitive display name.
    pub fn resolve_bot(&self, query: &str) -> io::Result<Option<BotConfig>> {
        let raw = query.trim();
        let needle = raw.strip_prefix("bot:").unwrap_or(raw).trim();
        if needle.is_empty() {
            return Ok(None);
        }
        let bots = self.list_bots()?;
        if let Some(found) = bots.iter().find(|b| b.id.as_str() == needle) {
            return Ok(Some(found.clone()));
        }
        if let Some(found) = bots
            .iter()
            .find(|b| b.slug.as_str().eq_ignore_ascii_case(needle))
        {
            return Ok(Some(found.clone()));
        }
        Ok(bots
            .into_iter()
            .find(|b| b.name.eq_ignore_ascii_case(needle)))
    }

    /// Creates a new bot, applies optional built-in template defaults, initializes its home, and saves.
    pub fn create_bot(&self, params: CreateBotParams, now_ms: u64) -> io::Result<BotConfig> {
        self.create_bot_v2(CreateBotV2Params::from(params), now_ms)
    }

    /// Creates a new bot using v2 extended parameters (`slug`, `avatar_color`, `skills`, `events`).
    pub fn create_bot_v2(&self, params: CreateBotV2Params, now_ms: u64) -> io::Result<BotConfig> {
        let _guard = lock(&self.io_lock);
        let mut bots: Vec<BotConfig> = self.read_bots()?;
        let base = params.base;
        let template = base.template_id.as_deref().and_then(find_bot_template);

        let name = validate_bot_name(&base.name)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err.to_string()))?;
        let slug = if let Some(requested) = params.slug {
            validate_bot_slug(requested.as_str())
                .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err.to_string()))?;
            if slug_is_taken(&self.root, &bots, requested.as_str()) {
                // Recreating a deleted template bot (`delete_home: false`) leaves its folder
                // on disk while no active bot owns that slug; auto-disambiguate to `<slug>-2`
                // instead of failing with `AlreadyExists` (`BOT-12`).
                let template_orphan_folder = template.is_some_and(|t| {
                    let tpl_name_slug = bot_slug_from_name(t.name);
                    let req = requested.as_str();
                    let matches_base = |base: &str| {
                        req == base
                            || req
                                .strip_prefix(base)
                                .and_then(|rest| rest.strip_prefix('-'))
                                .is_some_and(|n| {
                                    !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())
                                })
                    };
                    matches_base(t.id) || matches_base(tpl_name_slug.as_str())
                }) && !bots.iter().any(|b| b.slug == requested);
                if template_orphan_folder {
                    allocate_unique_slug(&self.root, &bots, &requested)?
                } else {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!("bot slug already exists: {}", requested.as_str()),
                    ));
                }
            } else {
                requested
            }
        } else {
            let derived = bot_slug_from_name(&name);
            let base_slug = if derived.as_str() == "bot"
                && let Some(t) = template
            {
                let from_name = bot_slug_from_name(t.name);
                if from_name.as_str() != "bot" {
                    from_name
                } else if let Ok(tpl_slug) = BotSlug::new(t.id) {
                    tpl_slug
                } else {
                    derived
                }
            } else {
                derived
            };
            allocate_unique_slug(&self.root, &bots, &base_slug)?
        };
        let id = allocate_unique_id(&bots, slug.as_str())?;

        let agent_id = if base.agent_id.trim().is_empty() {
            "claude".to_owned()
        } else {
            self.validate_agent_id(&base.agent_id)?
        };

        let mut cfg = BotConfig::new(id, &name, &agent_id, now_ms)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err.to_string()))?;
        cfg.slug = slug.clone();
        slug.as_str().clone_into(&mut cfg.folder);
        cfg.emoji = base.emoji;
        cfg.avatar = base
            .avatar
            .or_else(|| template.map(|t| t.mascot.to_owned()));
        // Orca gives a bot made without a picture a random mascot.
        if cfg.avatar.is_none() && cfg.emoji.is_none() {
            cfg.avatar = Some(default_mascot(&format!("{}{now_ms}", cfg.id.as_str())).to_owned());
        }
        cfg.avatar_color = params
            .avatar_color
            .map(|c| c.trim().to_owned())
            .filter(|c| !c.is_empty());
        cfg.model = base.model;
        cfg.effort = base.effort;
        if let Some(perm) = base.permission_mode {
            cfg.permission_mode = perm;
        }
        cfg.workspace = match base.workspace.as_deref() {
            Some(raw) => validate_workspace_path(raw)
                .map_err(|msg| io::Error::new(io::ErrorKind::InvalidInput, msg))?,
            None => None,
        };
        cfg.template_id.clone_from(&base.template_id);
        cfg.can_orchestrate_bots = base
            .can_orchestrate_bots
            .or(params.can_orchestrate_bots)
            .unwrap_or(false);

        let initial_soul = base
            .initial_soul
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| template.map(|t| t.default_soul));

        cfg.description = if !base.description.trim().is_empty() {
            base.description.trim().to_owned()
        } else if let Some(t) = template {
            t.description.to_owned()
        } else {
            initial_soul.and_then(soul_description).unwrap_or_default()
        };

        if let Some(t) = template {
            cfg.skills = t.skills.iter().map(|s| (*s).to_owned()).collect();
            cfg.schedules = t
                .schedules
                .iter()
                .map(|s| BotScheduleConfig {
                    id: s.id.to_owned(),
                    name: s.what.to_owned(),
                    cron: s.cron.to_owned(),
                    prompt: s.prompt.to_owned(),
                    enabled: false,
                    timezone: None,
                    once: false,
                    run_at_ms: None,
                    last_fired_ms: None,
                })
                .collect();
            for app_id in t.mcp_apps {
                if let Some(app) = find_bot_mcp_app(app_id) {
                    cfg.mcp_tools.push(BotMcpToolConfig {
                        id: app.id.to_owned(),
                        name: app.name.to_owned(),
                        endpoint_url: Some(app.endpoint_url.to_owned()),
                        command: Vec::new(),
                        auth_kind: app.auth_kind,
                        header_names: app
                            .header_name
                            .map(|h| vec![h.to_owned()])
                            .unwrap_or_default(),
                        secret_ref: Some(format!("{}:mcp:{}", cfg.id.as_str(), app.id)),
                        enabled: false,
                    });
                }
            }
        }
        if !params.skills.is_empty() {
            cfg.skills = normalize_skill_list(&params.skills)?;
        }

        let events = if !params.events.is_empty() {
            validate_events(&params.events)?;
            params.events
        } else if let Some(t) = template {
            t.events
                .iter()
                .map(|e| BotEventRuleConfig {
                    id: e.id.to_owned(),
                    source: e.source.to_owned(),
                    event: e.event.to_owned(),
                    prompt: e.prompt.to_owned(),
                    enabled: false,
                })
                .collect()
        } else {
            Vec::new()
        };

        validate_mcp_tools(&cfg.mcp_tools)?;
        validate_connector_config(&cfg.connectors)?;
        cfg.validate()
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err.to_string()))?;

        let home_path = self.bot_home(&cfg);
        let home_existed = home_path.exists();
        ensure_bot_subdirs_safe(&home_path)?;

        let result = (|| -> io::Result<()> {
            let home = init_bot_home(&self.root, &cfg, initial_soul)?;
            ensure_bot_subdirs_safe(&home)?;
            materialize_bot_skills(&home, &cfg.skills)?;
            if !events.is_empty() {
                write_bot_events_sidecar(&home, &events)?;
            }
            bots.push(cfg.clone());
            self.write_json(BOTS_INDEX_FILE, &bots)?;
            Ok(())
        })();

        if let Err(err) = result {
            if !home_existed {
                fs::remove_dir_all(&home_path).ok();
            }
            return Err(err);
        }
        Ok(cfg)
    }

    /// Updates v2 extras (`avatar_color`, `skills`, `events`) on an existing bot.
    pub fn update_bot_extras(
        &self,
        params: UpdateBotExtrasParams,
        now_ms: u64,
    ) -> io::Result<BotConfig> {
        let _guard = lock(&self.io_lock);
        let mut bots: Vec<BotConfig> = self.read_bots()?;
        let bot = bots
            .iter_mut()
            .find(|b| b.id == params.bot_id)
            .ok_or_else(|| not_found_bot(&params.bot_id))?;

        let prev_home = self.root.join(&bot.folder);
        ensure_bot_subdirs_safe(&prev_home)?;

        match params.avatar_color {
            FieldPatch::Unchanged => {}
            FieldPatch::Clear => bot.avatar_color = None,
            FieldPatch::Set(c) => {
                let trimmed = c.trim().to_owned();
                bot.avatar_color = (!trimmed.is_empty()).then_some(trimmed);
            }
        }
        if let Some(skills) = params.skills {
            bot.skills = normalize_skill_list(&skills)?;
        }
        if let Some(ref events) = params.events {
            validate_events(events)?;
        }
        bot.updated_at_ms = now_ms;
        bot.validate()
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err.to_string()))?;

        let updated = bot.clone();
        let home = init_bot_home(&self.root, &updated, None)?;
        ensure_bot_subdirs_safe(&home)?;
        materialize_bot_skills(&home, &updated.skills)?;
        if let Some(events) = params.events {
            write_bot_events_sidecar(&home, &events)?;
        }
        self.write_json(BOTS_INDEX_FILE, &bots)?;
        Ok(updated)
    }

    /// Reads the `events.json` sidecar rules for `bot_id`.
    pub fn get_events(&self, bot_id: &BotId) -> io::Result<Vec<BotEventRuleConfig>> {
        let bot = self.get_bot(bot_id)?.ok_or_else(|| not_found_bot(bot_id))?;
        let home = self.bot_home(&bot);
        ensure_bot_subdirs_safe(&home)?;
        let path = home.join(EVENTS_FILE);
        ensure_no_symlink_path(&path)?;
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(err),
        };
        if bytes.len() > MAX_JSON_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "bot events file exceeds size limit",
            ));
        }
        serde_json::from_slice(&bytes)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
    }

    /// Uploads and sanitizes a PNG avatar (`strip_png_metadata`, `0o600`) for `bot_id`.
    pub fn upload_avatar(
        &self,
        bot_id: &BotId,
        png_bytes: &[u8],
        now_ms: u64,
    ) -> io::Result<BotAvatarData> {
        if png_bytes.is_empty() || png_bytes.len() > MAX_RPC_AVATAR_PNG_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "avatar PNG size is invalid",
            ));
        }
        let cleaned = strip_png_metadata(png_bytes)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err.to_string()))?;

        let _guard = lock(&self.io_lock);
        let mut bots: Vec<BotConfig> = self.read_bots()?;
        let bot = bots
            .iter_mut()
            .find(|b| &b.id == bot_id)
            .ok_or_else(|| not_found_bot(bot_id))?;

        let home = init_bot_home(&self.root, bot, None)?;
        ensure_bot_subdirs_safe(&home)?;
        let avatar_path = home.join(AVATAR_FILE);
        ensure_no_symlink_path(&avatar_path)?;
        write_atomic_0600(&avatar_path, &cleaned)?;

        bot.avatar = Some(AVATAR_FILE.to_owned());
        bot.updated_at_ms = now_ms;
        let updated = bot.clone();
        init_bot_home(&self.root, &updated, None)?;
        self.write_json(BOTS_INDEX_FILE, &bots)?;
        lock(&self.cache).invalidate_avatar(&avatar_path);

        Ok(BotAvatarData {
            bot_id: bot_id.clone(),
            mime: "image/png".to_owned(),
            png_bytes: cleaned,
        })
    }

    /// Reads the sanitized PNG avatar for `bot_id`.
    pub fn get_avatar(&self, bot_id: &BotId) -> io::Result<BotAvatarData> {
        let bot = self.get_bot(bot_id)?.ok_or_else(|| not_found_bot(bot_id))?;
        let home = self.bot_home(&bot);
        ensure_bot_subdirs_safe(&home)?;
        let avatar_path = home.join(AVATAR_FILE);
        ensure_no_symlink_path(&avatar_path)?;
        let meta = fs::symlink_metadata(&avatar_path)?;
        if meta.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "refusing to follow symlink inside bot store",
            ));
        }
        if usize::try_from(meta.len()).unwrap_or(usize::MAX) > MAX_RPC_AVATAR_PNG_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "avatar PNG exceeds size limit",
            ));
        }
        let stamp = file_stamp_from_meta(&meta);
        if let Some((cached_stamp, cached_bytes)) = lock(&self.cache).avatars.get(&avatar_path)
            && *cached_stamp == stamp
        {
            return Ok(BotAvatarData {
                bot_id: bot_id.clone(),
                mime: "image/png".to_owned(),
                png_bytes: cached_bytes.clone(),
            });
        }
        let bytes = fs::read(&avatar_path)?;
        lock(&self.cache).insert_avatar(avatar_path, stamp, bytes.clone());
        Ok(BotAvatarData {
            bot_id: bot_id.clone(),
            mime: "image/png".to_owned(),
            png_bytes: bytes,
        })
    }

    /// Gets the global default bots configured for GitHub / Linear tracker webhooks/polling.
    pub fn get_default_tracker_bots(&self) -> io::Result<DefaultTrackerBots> {
        let _guard = lock(&self.io_lock);
        self.read_json_or_default(DEFAULT_TRACKERS_FILE)
    }

    /// Sets or clears the default bot for a tracker `source` (`GitHub` or `Linear`).
    pub fn set_default_tracker_bot(
        &self,
        source: ExternalSource,
        bot_id: Option<BotId>,
    ) -> io::Result<DefaultTrackerBots> {
        if !matches!(source, ExternalSource::GitHub | ExternalSource::Linear) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "default tracker bot only supports GitHub or Linear",
            ));
        }
        let _guard = lock(&self.io_lock);
        let bots: Vec<BotConfig> = self.read_bots()?;
        if let Some(ref bid) = bot_id
            && !bots.iter().any(|b| &b.id == bid)
        {
            return Err(not_found_bot(bid));
        }
        let mut defaults: DefaultTrackerBots = self.read_json_or_default(DEFAULT_TRACKERS_FILE)?;
        match source {
            ExternalSource::GitHub => defaults.github = bot_id,
            ExternalSource::Linear => defaults.linear = bot_id,
            _ => {}
        }
        self.write_json(DEFAULT_TRACKERS_FILE, &defaults)?;
        Ok(defaults)
    }

    /// Applies partial updates to an existing bot and refreshes its managed home files.
    pub fn update_bot(&self, params: UpdateBotParams, now_ms: u64) -> io::Result<BotConfig> {
        let _guard = lock(&self.io_lock);
        let mut bots: Vec<BotConfig> = self.read_bots()?;
        let bot = bots
            .iter_mut()
            .find(|b| b.id == params.bot_id)
            .ok_or_else(|| not_found_bot(&params.bot_id))?;

        if let Some(name) = params.name {
            bot.name = validate_bot_name(&name)
                .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err.to_string()))?;
        }
        if let Some(description) = params.description {
            bot.description = description;
        }
        params.emoji.apply(&mut bot.emoji);
        params.avatar.apply(&mut bot.avatar);
        let mut agent_changed = false;
        if let Some(agent_id) = params.agent_id {
            let next = self.validate_agent_id(&agent_id)?;
            let prev = krill_proto::agent::canonical_id(&bot.agent_id);
            agent_changed = next != prev;
            bot.agent_id = next;
        }
        if agent_changed {
            // Clear stale provider-specific model/effort (and 2-tier worker overrides) unless
            // the caller explicitly sets new ones.
            if matches!(params.model, FieldPatch::Unchanged) {
                bot.model = None;
            }
            if matches!(params.effort, FieldPatch::Unchanged) {
                bot.effort = None;
            }
        }
        params.model.apply(&mut bot.model);
        params.effort.apply(&mut bot.effort);
        if let Some(perm) = params.permission_mode {
            bot.permission_mode = perm;
        }
        match params.workspace {
            FieldPatch::Unchanged => {}
            FieldPatch::Clear => bot.workspace = None,
            FieldPatch::Set(raw) => {
                bot.workspace = validate_workspace_path(&raw)
                    .map_err(|msg| io::Error::new(io::ErrorKind::InvalidInput, msg))?;
            }
        }
        if let Some(paused) = params.paused {
            bot.paused = paused;
        }
        if let Some(completed) = params.first_run_completed {
            bot.first_run_completed = completed;
        }
        if let Some(notifications) = params.notifications {
            bot.notifications = notifications;
        }
        if let Some(schedules) = params.schedules {
            bot.schedules = schedules;
        }
        if let Some(look_around) = params.look_around {
            bot.look_around = look_around;
        }
        if let Some(memory_tidy) = params.memory_tidy {
            bot.memory_tidy = memory_tidy;
        }
        if let Some(mcp_tools) = params.mcp_tools {
            validate_mcp_tools(&mcp_tools)?;
            bot.mcp_tools = mcp_tools;
        }
        if let Some(can_orchestrate_bots) = params.can_orchestrate_bots {
            bot.can_orchestrate_bots = can_orchestrate_bots;
        }
        bot.updated_at_ms = now_ms;
        validate_connector_config(&bot.connectors)?;
        bot.validate()
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err.to_string()))?;

        let updated = bot.clone();
        init_bot_home(&self.root, &updated, None)?;
        self.write_json(BOTS_INDEX_FILE, &bots)?;
        Ok(updated)
    }

    /// Replaces the connector configuration on a bot and refreshes its home `bot.json`.
    pub fn set_connector_config(
        &self,
        bot_id: &BotId,
        connectors: BotConnectorConfig,
        now_ms: u64,
    ) -> io::Result<BotConfig> {
        validate_connector_config(&connectors)?;
        let _guard = lock(&self.io_lock);
        let mut bots: Vec<BotConfig> = self.read_bots()?;
        let bot = bots
            .iter_mut()
            .find(|b| &b.id == bot_id)
            .ok_or_else(|| not_found_bot(bot_id))?;
        bot.connectors = connectors;
        bot.updated_at_ms = now_ms;
        bot.validate()
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err.to_string()))?;
        let updated = bot.clone();
        init_bot_home(&self.root, &updated, None)?;
        self.write_json(BOTS_INDEX_FILE, &bots)?;
        Ok(updated)
    }

    /// Filters newly added fact lines against the 14-day Re-add Guard, archives any blocked lines
    /// to `memory/archive-readd.md`, and returns `(filtered_content, blocked_lines)`.
    pub(crate) fn filter_readd_guarded(
        &self,
        bot_id: &BotId,
        before: &str,
        candidate: &str,
        owner_prompt: Option<&str>,
        now_ms: u64,
    ) -> (String, Vec<String>) {
        let Ok(Some(bot)) = self.get_bot(bot_id) else {
            return (candidate.to_owned(), Vec::new());
        };
        let home = self.bot_home(&bot);
        let removed =
            crate::bots::memory_history::recent_removed_facts(&home, now_ms).unwrap_or_default();
        if removed.is_empty() {
            return (candidate.to_owned(), Vec::new());
        }
        let (filtered, blocked) = crate::bots::memory_history::filter_readd_guarded_facts(
            before,
            candidate,
            &removed,
            owner_prompt,
        );
        if !blocked.is_empty() {
            crate::bots::memory_history::archive_readd_blocked(&home, &blocked).ok();
        }
        (filtered, blocked)
    }

    /// Records a `system:readd_guard` history entry when `UpdateMemory` or MCP `memory_update`
    /// strips a recently removed fact before committing.
    pub(crate) fn record_readd_guard_entry(
        &self,
        bot_id: &BotId,
        before: &str,
        after: &str,
        now_ms: u64,
    ) {
        if before == after {
            return;
        }
        if let Ok(Some(bot)) = self.get_bot(bot_id) {
            let home = self.bot_home(&bot);
            crate::bots::memory_history::record_change(
                &home,
                bot_id,
                "system:readd_guard",
                "readd_guard",
                before,
                after,
                now_ms,
                false,
            )
            .ok();
        }
    }

    /// Marks `first_run_completed = true` if not already completed. Returns `true` if changed.
    pub fn mark_first_run_completed(&self, bot_id: &BotId, now_ms: u64) -> io::Result<bool> {
        let _guard = lock(&self.io_lock);
        let mut bots: Vec<BotConfig> = self.read_bots()?;
        let Some(bot) = bots.iter_mut().find(|b| &b.id == bot_id) else {
            return Ok(false);
        };
        if bot.first_run_completed {
            return Ok(false);
        }
        bot.first_run_completed = true;
        bot.updated_at_ms = now_ms;
        let updated = bot.clone();
        init_bot_home(&self.root, &updated, None)?;
        self.write_json(BOTS_INDEX_FILE, &bots)?;
        Ok(true)
    }

    /// Records `last_fired_ms = Some(now_ms)` for a schedule after successful delivery/spawn, and
    /// sets `enabled = false` when `disable_once` is true (automatic run of a one-shot schedule).
    pub fn mark_schedule_fired(
        &self,
        bot_id: &BotId,
        schedule_id: &str,
        disable_once: bool,
        now_ms: u64,
    ) -> io::Result<bool> {
        let _guard = lock(&self.io_lock);
        let mut bots: Vec<BotConfig> = self.read_bots()?;
        let Some(bot) = bots.iter_mut().find(|b| &b.id == bot_id) else {
            return Ok(false);
        };
        let Some(sched) = bot.schedules.iter_mut().find(|s| s.id == schedule_id) else {
            return Ok(false);
        };
        sched.last_fired_ms = Some(now_ms);
        if disable_once && sched.once {
            sched.enabled = false;
        }
        bot.updated_at_ms = now_ms;
        let updated = bot.clone();
        init_bot_home(&self.root, &updated, None)?;
        self.write_json(BOTS_INDEX_FILE, &bots)?;
        Ok(true)
    }

    /// Deletes a bot from the registry, cleans up links/access requests/groups, and optionally removes its home.
    pub fn delete_bot(&self, bot_id: &BotId, delete_home: bool) -> io::Result<BotConfig> {
        let (removed, _, home_err) = self.delete_bot_with_cleanup(bot_id, delete_home)?;
        if let Some(err) = home_err {
            return Err(err);
        }
        Ok(removed)
    }

    /// Deletes a bot from the registry, cleans up links, access requests/meta, offers, settings
    /// extras, and groups (pruning 0-member groups and returning their IDs).
    /// Any `delete_home` error is returned alongside `(removed, removed_group_ids)` so callers
    /// still execute downstream cleanup (groups, items, secrets, tool relay, workers).
    pub(crate) fn delete_bot_with_cleanup(
        &self,
        bot_id: &BotId,
        delete_home: bool,
    ) -> io::Result<(BotConfig, Vec<String>, Option<io::Error>)> {
        let _guard = lock(&self.io_lock);
        let mut bots: Vec<BotConfig> = self.read_bots()?;
        let Some(pos) = bots.iter().position(|b| &b.id == bot_id) else {
            return Err(not_found_bot(bot_id));
        };
        let removed = bots.remove(pos);
        lock(&self.cache).clear_avatars();
        self.write_json(BOTS_INDEX_FILE, &bots)?;

        let mut links: Vec<ExternalConversationLink> = self.read_json_or_default(LINKS_FILE)?;
        let prev_links = links.len();
        links.retain(|l| &l.bot_id != bot_id);
        if links.len() != prev_links {
            self.write_json(LINKS_FILE, &links)?;
        }

        let mut reqs: Vec<BotAccessRequest> = self.read_json_or_default(ACCESS_REQUESTS_FILE)?;
        let removed_tokens: Vec<String> = reqs
            .iter()
            .filter(|r| &r.bot_id == bot_id)
            .map(|r| r.token.clone())
            .collect();
        if !removed_tokens.is_empty() {
            reqs.retain(|r| &r.bot_id != bot_id);
            self.write_json(ACCESS_REQUESTS_FILE, &reqs)?;
            let mut meta_map: BTreeMap<String, AccessMetaEntry> =
                self.read_json_or_default(ACCESS_META_FILE)?;
            let prev_meta = meta_map.len();
            for token in &removed_tokens {
                meta_map.remove(token);
            }
            if meta_map.len() != prev_meta {
                self.write_json(ACCESS_META_FILE, &meta_map)?;
            }
        }

        let mut offers: Vec<BotOffer> = self.read_json_or_default(BOT_OFFERS_FILE)?;
        let prev_offers = offers.len();
        offers.retain(|o| &o.bot_id != bot_id);
        if offers.len() != prev_offers {
            self.write_json(BOT_OFFERS_FILE, &offers)?;
        }

        let mut extras: BTreeMap<String, BotSettingsExtras> =
            self.read_json_or_default(SETTINGS_EXTRAS_FILE)?;
        if extras.remove(bot_id.as_str()).is_some() {
            self.write_json(SETTINGS_EXTRAS_FILE, &extras)?;
        }

        let mut groups: Vec<BotGroupChat> = self.read_json_or_default(GROUPS_FILE)?;
        let mut groups_changed = false;
        let mut removed_group_ids = Vec::new();
        for group in &mut groups {
            let before = group.bot_ids.len();
            group.bot_ids.retain(|id| id != bot_id);
            if group.bot_ids.len() != before {
                groups_changed = true;
            }
        }
        groups.retain(|group| {
            if group.bot_ids.is_empty() {
                removed_group_ids.push(group.id.clone());
                groups_changed = true;
                false
            } else {
                true
            }
        });
        if groups_changed {
            self.write_json(GROUPS_FILE, &groups)?;
        }

        let mut folders: Vec<BotFolder> = self.read_json_or_default(FOLDERS_FILE)?;
        let mut folders_changed = false;
        for folder in &mut folders {
            let before_bots = folder.bot_ids.len();
            folder.bot_ids.retain(|id| id != bot_id);
            if folder.bot_ids.len() != before_bots {
                folders_changed = true;
            }
            if !removed_group_ids.is_empty() {
                let before_groups = folder.group_ids.len();
                folder
                    .group_ids
                    .retain(|gid| !removed_group_ids.contains(gid));
                if folder.group_ids.len() != before_groups {
                    folders_changed = true;
                }
            }
        }
        if folders_changed {
            self.write_json(FOLDERS_FILE, &folders)?;
        }

        let mut suggestions: Vec<BotSuggestion> = self.read_json_or_default(SUGGESTIONS_FILE)?;
        let prev_sugg = suggestions.len();
        suggestions.retain(|s| &s.bot_id != bot_id);
        if suggestions.len() != prev_sugg {
            self.write_json(SUGGESTIONS_FILE, &suggestions)?;
        }

        let mut defaults: DefaultTrackerBots = self.read_json_or_default(DEFAULT_TRACKERS_FILE)?;
        let mut defaults_changed = false;
        if defaults.github.as_ref() == Some(bot_id) {
            defaults.github = None;
            defaults_changed = true;
        }
        if defaults.linear.as_ref() == Some(bot_id) {
            defaults.linear = None;
            defaults_changed = true;
        }
        if defaults_changed {
            self.write_json(DEFAULT_TRACKERS_FILE, &defaults)?;
        }

        let mut home_err = None;
        if delete_home {
            let home = self.bot_home(&removed);
            if home.exists() {
                let remove_res = (|| -> io::Result<()> {
                    if fs::symlink_metadata(&home)?.file_type().is_symlink() {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "refusing to delete symlinked bot home",
                        ));
                    }
                    assert_bot_owns_home(&home, removed.id.as_str())?;
                    fs::remove_dir_all(&home)?;
                    Ok(())
                })();
                if let Err(err) = remove_res {
                    home_err = Some(err);
                }
            }
        }

        Ok((removed, removed_group_ids, home_err))
    }

    // ---------- Soul & Memory ----------

    /// Reads `<home>/SOUL.md` for `bot_id` without rewriting `<home>` metadata on disk.
    pub fn get_soul(&self, bot_id: &BotId) -> io::Result<String> {
        let bot = self.get_bot(bot_id)?.ok_or_else(|| not_found_bot(bot_id))?;
        let home = self.bot_home(&bot);
        let path = home.join("SOUL.md");
        if !path.exists() {
            return Ok(krill_proto::bots::starter_soul(&bot.name));
        }
        read_text_bounded(&path)
    }

    /// Writes `<home>/SOUL.md` atomically (`0o600`) and updates `description` when empty.
    pub fn set_soul(&self, bot_id: &BotId, content: &str, now_ms: u64) -> io::Result<()> {
        if content.len() > MAX_TEXT_FILE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "SOUL.md exceeds maximum allowed size",
            ));
        }
        let _guard = lock(&self.io_lock);
        let mut bots: Vec<BotConfig> = self.read_bots()?;
        let bot = bots
            .iter_mut()
            .find(|b| &b.id == bot_id)
            .ok_or_else(|| not_found_bot(bot_id))?;
        let home = init_bot_home(&self.root, bot, None)?;
        write_atomic_0600(&home.join("SOUL.md"), content.as_bytes())?;
        if let Some(desc) = soul_description(content)
            && bot.description.is_empty()
        {
            bot.description = desc;
            bot.updated_at_ms = now_ms;
            let snapshot = bot.clone();
            init_bot_home(&self.root, &snapshot, None)?;
            self.write_json(BOTS_INDEX_FILE, &bots)?;
        }
        Ok(())
    }

    /// Reads `<home>/MEMORY.md` for `bot_id` without rewriting `<home>` metadata on disk.
    pub fn get_memory(&self, bot_id: &BotId) -> io::Result<String> {
        let bot = self.get_bot(bot_id)?.ok_or_else(|| not_found_bot(bot_id))?;
        let home = self.bot_home(&bot);
        let path = home.join("MEMORY.md");
        if !path.exists() {
            return Ok(BOT_MEMORY_SEED.to_owned());
        }
        read_text_bounded(&path)
    }

    /// Updates `<home>/MEMORY.md` with deletion guard enforcement unless `allow_deletions` is `true`.
    pub fn update_memory(
        &self,
        bot_id: &BotId,
        content: &str,
        allow_deletions: bool,
    ) -> Result<String, MemoryUpdateError> {
        let now_ms = current_unix_ms();
        self.apply_memory_with_history(
            bot_id,
            content,
            allow_deletions,
            "owner",
            "update",
            now_ms,
        )?;
        Ok(content.to_owned())
    }

    /// Updates `<home>/MEMORY.md` recording an attribution entry in `.history.jsonl`.
    pub(crate) fn apply_memory_with_history(
        &self,
        bot_id: &BotId,
        content: &str,
        allow_deletions: bool,
        actor: &str,
        action: &str,
        now_ms: u64,
    ) -> Result<Option<BotMemoryHistoryEntry>, MemoryUpdateError> {
        let _guard = lock(&self.io_lock);
        self.apply_memory_with_history_locked(
            bot_id,
            None,
            content,
            allow_deletions,
            actor,
            action,
            now_ms,
        )
    }

    /// Compare-and-swap variant of [`Self::apply_memory_with_history`]: rejects with
    /// `io::ErrorKind::WouldBlock` if on-disk `MEMORY.md` diverged from `expected_old`
    /// while the caller transformed it (`BOT-13`).
    #[expect(clippy::too_many_arguments, reason = "CAS memory update inputs")]
    pub(crate) fn apply_memory_with_history_cas(
        &self,
        bot_id: &BotId,
        expected_old: &str,
        content: &str,
        allow_deletions: bool,
        actor: &str,
        action: &str,
        now_ms: u64,
    ) -> Result<Option<BotMemoryHistoryEntry>, MemoryUpdateError> {
        let _guard = lock(&self.io_lock);
        self.apply_memory_with_history_locked(
            bot_id,
            Some(expected_old),
            content,
            allow_deletions,
            actor,
            action,
            now_ms,
        )
    }

    #[expect(clippy::too_many_arguments, reason = "locked memory update inputs")]
    fn apply_memory_with_history_locked(
        &self,
        bot_id: &BotId,
        expected_old: Option<&str>,
        content: &str,
        allow_deletions: bool,
        actor: &str,
        action: &str,
        now_ms: u64,
    ) -> Result<Option<BotMemoryHistoryEntry>, MemoryUpdateError> {
        if content.len() > MAX_TEXT_FILE_BYTES {
            return Err(MemoryUpdateError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "MEMORY.md exceeds maximum allowed size",
            )));
        }
        let bots: Vec<BotConfig> = self.read_bots()?;
        let bot = bots
            .iter()
            .find(|b| &b.id == bot_id)
            .ok_or_else(|| not_found_bot(bot_id))?;
        let home = init_bot_home(&self.root, bot, None)?;
        ensure_bot_subdirs_safe(&home)?;
        let mem_path = home.join("MEMORY.md");
        ensure_no_symlink_path(&mem_path)?;
        let old = if mem_path.exists() {
            read_text_bounded(&mem_path)?
        } else {
            BOT_MEMORY_SEED.to_owned()
        };
        if let Some(expected) = expected_old
            && old != expected
        {
            return Err(MemoryUpdateError::Io(io::Error::new(
                io::ErrorKind::WouldBlock,
                "MEMORY.md changed concurrently",
            )));
        }
        if !allow_deletions {
            validate_memory_edit(&old, content).map_err(MemoryUpdateError::DeletionBlocked)?;
        }
        write_atomic_0600(&mem_path, content.as_bytes())?;
        let entry = memory_history::record_change(
            &home,
            bot_id,
            actor,
            action,
            &old,
            content,
            now_ms,
            old != content,
        )?;
        Ok(entry)
    }

    /// Lists `MEMORY.md` change history entries for `bot_id` (newest first).
    pub fn get_memory_history(
        &self,
        bot_id: &BotId,
        limit: Option<u32>,
    ) -> io::Result<Vec<BotMemoryHistoryEntry>> {
        let bot = self.get_bot(bot_id)?.ok_or_else(|| not_found_bot(bot_id))?;
        let home = self.bot_home(&bot);
        ensure_bot_subdirs_safe(&home)?;
        memory_history::list_history(&home, limit)
    }

    /// Records a bot's proposal of a new bot (Orca `bots.createOffer`). A name an existing bot
    /// already has is refused, as Orca does, so the card never offers a duplicate.
    pub fn offer_bot(
        &self,
        bot_id: &BotId,
        session: Option<u64>,
        name: &str,
        purpose: &str,
        now_ms: u64,
    ) -> io::Result<BotOffer> {
        let (name, purpose) = (name.trim(), purpose.trim());
        // FLOW-15: Require both non-empty name and non-empty purpose.
        if name.is_empty()
            || name.chars().count() > 64
            || purpose.is_empty()
            || purpose.chars().count() > 2_000
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a proposal needs a non-empty name (up to 64 characters) and purpose (up to 2000)",
            ));
        }
        let _guard = lock(&self.io_lock);
        let bots: Vec<BotConfig> = self.read_json_or_default(BOTS_INDEX_FILE)?;
        if !bots.iter().any(|b| &b.id == bot_id) {
            return Err(not_found_bot(bot_id));
        }
        if bots.iter().any(|b| b.name.eq_ignore_ascii_case(name)) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!(
                    "Your owner already has a bot named {name}; no card was shown. Pick another name."
                ),
            ));
        }
        let mut offers: Vec<BotOffer> = self.read_json_or_default(BOT_OFFERS_FILE)?;
        // FLOW-15: Reject duplicate pending offers proposing the same bot name.
        if offers
            .iter()
            .any(|o| !o.dismissed && o.created.is_none() && o.name.eq_ignore_ascii_case(name))
        {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!(
                    "There is already a pending proposal for a bot named {name}; wait for your owner to answer it."
                ),
            ));
        }
        let offer = BotOffer {
            offer_id: format!("offer-{now_ms}-{}", ID_SEQ.fetch_add(1, Ordering::Relaxed)),
            bot_id: bot_id.clone(),
            session_id: session,
            name: name.to_owned(),
            purpose: purpose.to_owned(),
            offered_at_ms: now_ms,
            created: None,
            dismissed: false,
        };
        offers.push(offer.clone());
        // ponytail: keeps the newest 200 proposals across bots; per-bot caps if one bot floods.
        let excess = offers.len().saturating_sub(200);
        offers.drain(..excess);
        self.write_json(BOT_OFFERS_FILE, &offers)?;
        Ok(offer)
    }

    /// `bot_id`'s proposals, oldest first.
    pub fn list_bot_offers(&self, bot_id: &BotId) -> io::Result<Vec<BotOffer>> {
        let offers: Vec<BotOffer> = self.read_offers_cached()?;
        Ok(offers.into_iter().filter(|o| &o.bot_id == bot_id).collect())
    }

    /// The owner answered a proposal: made `created`, or Not now.
    pub fn resolve_bot_offer(&self, offer_id: &str, created: Option<BotId>) -> io::Result<()> {
        let _guard = lock(&self.io_lock);
        let mut offers: Vec<BotOffer> = self.read_json_or_default(BOT_OFFERS_FILE)?;
        let offer = offers
            .iter_mut()
            .find(|o| o.offer_id == offer_id)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such bot proposal"))?;
        // FLOW-15: Reject re-resolving an already resolved/dismissed offer.
        if offer.dismissed || offer.created.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("bot proposal '{}' is already resolved", offer.offer_id),
            ));
        }
        offer.dismissed = created.is_none();
        offer.created = created;
        self.write_json(BOT_OFFERS_FILE, &offers)
    }

    /// Rebinds `offers.json` `session_id` entries from `old_session` to `new_session` (`FLOW-11`).
    pub fn rebind_offer_session(&self, old_session: u64, new_session: u64) -> io::Result<usize> {
        let _guard = lock(&self.io_lock);
        let path = self.root.join(BOT_OFFERS_FILE);
        if !path.exists() {
            return Ok(0);
        }
        let mut offers: Vec<BotOffer> = self.read_json_or_default(BOT_OFFERS_FILE)?;
        let mut rebound = 0_usize;
        for offer in &mut offers {
            if offer.session_id == Some(old_session) {
                offer.session_id = Some(new_session);
                rebound += 1;
            }
        }
        if rebound > 0 {
            self.write_json(BOT_OFFERS_FILE, &offers)?;
        }
        Ok(rebound)
    }

    /// Records the `MEMORY.md` edit a bot's turn in chat `session` made itself (Orca's turn memory receipt).
    pub fn record_turn_memory(
        &self,
        bot_id: &BotId,
        session: u64,
        before: &str,
        after: &str,
        now_ms: u64,
    ) -> io::Result<Option<BotMemoryHistoryEntry>> {
        let _guard = lock(&self.io_lock);
        let bots: Vec<BotConfig> = self.read_bots()?;
        let bot = bots
            .iter()
            .find(|b| &b.id == bot_id)
            .ok_or_else(|| not_found_bot(bot_id))?;
        let home = self.bot_home(bot);
        ensure_bot_subdirs_safe(&home)?;
        memory_history::record_turn_change(&home, bot_id, session, before, after, now_ms)
    }

    /// Rewrites a single fact line in `MEMORY.md` and records history.
    pub fn edit_memory_fact(
        &self,
        bot_id: &BotId,
        old_fact: &str,
        new_fact: &str,
        actor: &str,
        now_ms: u64,
    ) -> io::Result<String> {
        let _guard = lock(&self.io_lock);
        let bots: Vec<BotConfig> = self.read_bots()?;
        let bot = bots
            .iter()
            .find(|b| &b.id == bot_id)
            .ok_or_else(|| not_found_bot(bot_id))?;
        let home = init_bot_home(&self.root, bot, None)?;
        ensure_bot_subdirs_safe(&home)?;
        let mem_path = home.join("MEMORY.md");
        ensure_no_symlink_path(&mem_path)?;
        let current = if mem_path.exists() {
            read_text_bounded(&mem_path)?
        } else {
            BOT_MEMORY_SEED.to_owned()
        };
        let rebuilt = memory_history::rewrite_single_fact(&current, old_fact, new_fact)?;
        self.apply_memory_with_history_locked(
            bot_id,
            None,
            &rebuilt,
            true,
            actor,
            "edit_fact",
            now_ms,
        )
        .map_err(|err| io::Error::other(err.to_string()))?;
        Ok(rebuilt)
    }

    /// Reverts a recorded `.history.jsonl` change on `bot_id`'s `MEMORY.md`.
    pub fn undo_memory_entry(
        &self,
        bot_id: &BotId,
        entry_id: &str,
        actor: &str,
        now_ms: u64,
    ) -> io::Result<String> {
        let _guard = lock(&self.io_lock);
        let bots: Vec<BotConfig> = self.read_bots()?;
        let bot = bots
            .iter()
            .find(|b| &b.id == bot_id)
            .ok_or_else(|| not_found_bot(bot_id))?;
        let home = self.bot_home(bot);
        ensure_bot_subdirs_safe(&home)?;
        let entry = memory_history::find_entry(&home, entry_id)?.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("memory history entry not found: {entry_id}"),
            )
        })?;
        if !entry.undoable || entry.undone {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "memory change is not undoable or was already undone",
            ));
        }
        let restored = entry.before_content.clone();
        self.apply_memory_with_history_locked(
            bot_id,
            None,
            &restored,
            true,
            actor,
            &format!("undo:{entry_id}"),
            now_ms,
        )
        .map_err(|err| io::Error::other(err.to_string()))?;
        memory_history::mark_undone(&home, entry_id)?;
        Ok(restored)
    }

    /// Lists valid topic markdown files under `<home>/memory/<topic>.md`.
    pub fn list_memory_topics(&self, bot_id: &BotId) -> io::Result<Vec<BotMemoryTopicInfo>> {
        let bot = self.get_bot(bot_id)?.ok_or_else(|| not_found_bot(bot_id))?;
        let home = self.bot_home(&bot);
        ensure_bot_subdirs_safe(&home)?;
        memory_history::list_topics(&home)
    }

    /// Reads `<home>/memory/<topic>.md`.
    pub fn get_memory_topic(&self, bot_id: &BotId, topic: &str) -> io::Result<String> {
        let bot = self.get_bot(bot_id)?.ok_or_else(|| not_found_bot(bot_id))?;
        let home = self.bot_home(&bot);
        ensure_bot_subdirs_safe(&home)?;
        memory_history::get_topic(&home, topic)
    }

    /// Writes `<home>/memory/<topic>.md`.
    pub fn set_memory_topic(
        &self,
        bot_id: &BotId,
        topic: &str,
        content: &str,
    ) -> io::Result<BotMemoryTopicInfo> {
        let _guard = lock(&self.io_lock);
        let bots: Vec<BotConfig> = self.read_bots()?;
        let bot = bots
            .iter()
            .find(|b| &b.id == bot_id)
            .ok_or_else(|| not_found_bot(bot_id))?;
        let home = init_bot_home(&self.root, bot, None)?;
        ensure_bot_subdirs_safe(&home)?;
        memory_history::set_topic(&home, topic, content)
    }

    /// Explicitly removes matching fact line(s) from `<home>/MEMORY.md`.
    pub fn forget_memory_fact(
        &self,
        bot_id: &BotId,
        fact: &str,
        actor: &str,
    ) -> io::Result<(String, usize)> {
        let _guard = lock(&self.io_lock);
        let bots: Vec<BotConfig> = self.read_bots()?;
        let bot = bots
            .iter()
            .find(|b| &b.id == bot_id)
            .ok_or_else(|| not_found_bot(bot_id))?;
        let home = init_bot_home(&self.root, bot, None)?;
        ensure_bot_subdirs_safe(&home)?;
        let mem_path = home.join("MEMORY.md");
        ensure_no_symlink_path(&mem_path)?;
        let old = if mem_path.exists() {
            read_text_bounded(&mem_path)?
        } else {
            BOT_MEMORY_SEED.to_owned()
        };
        let (updated, removed) = forget_memory_fact(&old, fact);
        if removed > 0 {
            write_atomic_0600(&mem_path, updated.as_bytes())?;
            memory_history::record_change(
                &home,
                bot_id,
                actor,
                "forget",
                &old,
                &updated,
                current_unix_ms(),
                true,
            )?;
        }
        Ok((updated, removed))
    }

    /// Appends a single dated/sourced fact line to `<home>/MEMORY.md`.
    pub fn append_memory_fact_line(
        &self,
        bot_id: &BotId,
        fact: &str,
        date: Option<&str>,
        source: Option<&str>,
    ) -> io::Result<String> {
        let _guard = lock(&self.io_lock);
        let bots: Vec<BotConfig> = self.read_bots()?;
        let bot = bots
            .iter()
            .find(|b| &b.id == bot_id)
            .ok_or_else(|| not_found_bot(bot_id))?;
        let home = init_bot_home(&self.root, bot, None)?;
        ensure_bot_subdirs_safe(&home)?;
        let mem_path = home.join("MEMORY.md");
        ensure_no_symlink_path(&mem_path)?;
        let old = if mem_path.exists() {
            read_text_bounded(&mem_path)?
        } else {
            BOT_MEMORY_SEED.to_owned()
        };
        let updated = append_memory_fact(&old, fact, date, source);
        if updated.len() > MAX_TEXT_FILE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "MEMORY.md exceeds maximum allowed size",
            ));
        }
        write_atomic_0600(&mem_path, updated.as_bytes())?;
        memory_history::record_change(
            &home,
            bot_id,
            "bot",
            "append",
            &old,
            &updated,
            current_unix_ms(),
            true,
        )?;
        Ok(updated)
    }

    // ---------- External Conversation Links ----------

    /// Lists all external conversation links, optionally filtered by `bot_id`.
    pub fn list_links(&self, bot_id: Option<&BotId>) -> io::Result<Vec<ExternalConversationLink>> {
        let _guard = lock(&self.io_lock);
        let links: Vec<ExternalConversationLink> = self.read_json_or_default(LINKS_FILE)?;
        Ok(links
            .into_iter()
            .filter(|l| bot_id.is_none_or(|id| &l.bot_id == id))
            .collect())
    }

    /// Gets a link by ID.
    pub fn get_link(&self, link_id: &str) -> io::Result<Option<ExternalConversationLink>> {
        let _guard = lock(&self.io_lock);
        let links: Vec<ExternalConversationLink> = self.read_json_or_default(LINKS_FILE)?;
        Ok(links.into_iter().find(|l| l.id == link_id))
    }

    /// Looks up or creates a persistent link for `(bot_id, source, workspace_id, channel_id, thread_id)`.
    #[expect(clippy::too_many_arguments, reason = "external conversation key tuple")]
    pub fn lookup_or_create_link(
        &self,
        bot_id: &BotId,
        source: ExternalSource,
        workspace_id: Option<&str>,
        channel_id: &str,
        thread_id: Option<&str>,
        acts_for: ActsFor,
        now_ms: u64,
    ) -> io::Result<ExternalConversationLink> {
        let _guard = lock(&self.io_lock);
        let mut links: Vec<ExternalConversationLink> = self.read_json_or_default(LINKS_FILE)?;
        if let Some(existing) = links.iter_mut().find(|l| {
            &l.bot_id == bot_id
                && l.source == source
                && l.workspace_id.as_deref() == workspace_id
                && l.channel_id == channel_id
                && l.thread_id.as_deref() == thread_id
        }) {
            existing.updated_at_ms = now_ms;
            let found = existing.clone();
            self.write_json(LINKS_FILE, &links)?;
            return Ok(found);
        }
        let seq = ID_SEQ.fetch_add(1, Ordering::Relaxed);
        let link = ExternalConversationLink {
            id: format!("link-{}-{now_ms}-{seq}", source.as_str()),
            bot_id: bot_id.clone(),
            source,
            workspace_id: workspace_id.map(ToOwned::to_owned),
            channel_id: channel_id.to_owned(),
            thread_id: thread_id.map(ToOwned::to_owned),
            session_id: None,
            acts_for,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        };
        links.push(link.clone());
        self.write_json(LINKS_FILE, &links)?;
        Ok(link)
    }

    /// Associates a live Krill [`SessionId`] with an [`ExternalConversationLink`].
    pub fn bind_link_session(
        &self,
        link_id: &str,
        session_id: SessionId,
        now_ms: u64,
    ) -> io::Result<Option<ExternalConversationLink>> {
        let _guard = lock(&self.io_lock);
        let mut links: Vec<ExternalConversationLink> = self.read_json_or_default(LINKS_FILE)?;
        let Some(link) = links.iter_mut().find(|l| l.id == link_id) else {
            return Ok(None);
        };
        link.session_id = Some(session_id);
        link.updated_at_ms = now_ms;
        let updated = link.clone();
        self.write_json(LINKS_FILE, &links)?;
        Ok(Some(updated))
    }

    /// Clears live session bindings on all external links owned by `bot_id` (e.g. after switching
    /// the bot's main agent/provider so incoming messages launch a fresh session on the new runtime).
    pub fn unbind_bot_links(&self, bot_id: &BotId, now_ms: u64) -> io::Result<usize> {
        let _guard = lock(&self.io_lock);
        let mut links: Vec<ExternalConversationLink> = self.read_json_or_default(LINKS_FILE)?;
        let mut cleared = 0_usize;
        for link in &mut links {
            if &link.bot_id == bot_id && link.session_id.is_some() {
                link.session_id = None;
                link.updated_at_ms = now_ms;
                cleared += 1;
            }
        }
        if cleared > 0 {
            self.write_json(LINKS_FILE, &links)?;
        }
        Ok(cleared)
    }

    /// Clears live session bindings on all external links referencing `session_id` (e.g. when the
    /// human owner takes over a live bot workspace so external messages never re-bind into it).
    pub fn unbind_session_links(&self, session_id: SessionId, now_ms: u64) -> io::Result<usize> {
        let _guard = lock(&self.io_lock);
        let mut links: Vec<ExternalConversationLink> = self.read_json_or_default(LINKS_FILE)?;
        let mut cleared = 0_usize;
        for link in &mut links {
            if link.session_id == Some(session_id) {
                link.session_id = None;
                link.updated_at_ms = now_ms;
                cleared += 1;
            }
        }
        if cleared > 0 {
            self.write_json(LINKS_FILE, &links)?;
        }
        Ok(cleared)
    }

    /// Finds the most recently active link for `bot_id`.
    pub fn latest_link_for_bot(
        &self,
        bot_id: &BotId,
    ) -> io::Result<Option<ExternalConversationLink>> {
        let mut links = self.list_links(Some(bot_id))?;
        links.sort_by_key(|l| std::cmp::Reverse(l.updated_at_ms));
        Ok(links.into_iter().next())
    }

    // ---------- Access Requests ----------

    /// Lists access requests, optionally filtered by `bot_id`.
    pub fn list_access_requests(
        &self,
        bot_id: Option<&BotId>,
    ) -> io::Result<Vec<BotAccessRequest>> {
        let _guard = lock(&self.io_lock);
        let reqs: Vec<BotAccessRequest> = self.read_access_requests_cached()?;
        Ok(reqs
            .into_iter()
            .filter(|r| bot_id.is_none_or(|id| &r.bot_id == id))
            .collect())
    }

    /// Evaluates whether `(source, sender_id, channel_id)` is allowed to message `bot_id`.
    /// If not authorized, creates or returns a pending [`BotAccessRequest`].
    pub fn check_or_request_access(
        &self,
        bot_id: &BotId,
        source: ExternalSource,
        sender_id: &str,
        sender_name: &str,
        channel_id: &str,
        now_ms: u64,
    ) -> io::Result<AccessDecision> {
        self.check_or_request_access_with_workspace(
            bot_id,
            source,
            None,
            sender_id,
            sender_name,
            channel_id,
            now_ms,
        )
    }

    /// Evaluates sender access including an optional `workspace_id` for multi-workspace connectors.
    #[expect(clippy::too_many_arguments, reason = "access decision context tuple")]
    pub fn check_or_request_access_with_workspace(
        &self,
        bot_id: &BotId,
        source: ExternalSource,
        workspace_id: Option<&str>,
        sender_id: &str,
        sender_name: &str,
        channel_id: &str,
        now_ms: u64,
    ) -> io::Result<AccessDecision> {
        let _guard = lock(&self.io_lock);
        let bots: Vec<BotConfig> = self.read_bots()?;
        let bot = bots
            .iter()
            .find(|b| &b.id == bot_id)
            .ok_or_else(|| not_found_bot(bot_id))?;

        if is_sender_allowed_with_workspace(bot, source, workspace_id, sender_id, channel_id) {
            return Ok(AccessDecision::Allowed);
        }
        if matches!(connector_acts_for(bot, source), Some(ActsFor::Member(_))) {
            return Ok(AccessDecision::Denied(
                "connector is restricted to a specific member".to_owned(),
            ));
        }

        let mut reqs: Vec<BotAccessRequest> = self.read_json_or_default(ACCESS_REQUESTS_FILE)?;
        let mut meta_map: BTreeMap<String, AccessMetaEntry> =
            self.read_json_or_default(ACCESS_META_FILE)?;
        if let Some(existing) = reqs.iter().find(|r| {
            &r.bot_id == bot_id
                && r.source == source
                && r.sender_id == sender_id
                && meta_map
                    .get(&r.token)
                    .and_then(|m| m.workspace_id.as_deref())
                    == workspace_id
        }) {
            return Ok(match existing.status {
                BotAccessRequestStatus::Approved => AccessDecision::Allowed,
                BotAccessRequestStatus::Pending => {
                    if let Some(meta) = meta_map.get_mut(&existing.token)
                        && now_ms.saturating_sub(meta.last_notified_ms) >= ACCESS_NOTIFY_THROTTLE_MS
                    {
                        meta.last_notified_ms = now_ms;
                        self.write_json(ACCESS_META_FILE, &meta_map).ok();
                    }
                    AccessDecision::Pending(existing.clone())
                }
                BotAccessRequestStatus::Declined => {
                    AccessDecision::Denied("sender access request was declined".to_owned())
                }
            });
        }

        let pending_for_bot = reqs
            .iter()
            .filter(|r| &r.bot_id == bot_id && r.status == BotAccessRequestStatus::Pending)
            .count();
        if pending_for_bot >= MAX_PENDING_ACCESS_PER_BOT {
            return Ok(AccessDecision::Denied(
                "pending access request queue is full for this bot".to_owned(),
            ));
        }

        let token = generate_random_hex(16)?;
        let pairing_code = generate_pairing_code(8)?;
        let req = BotAccessRequest {
            token: token.clone(),
            bot_id: bot_id.clone(),
            source,
            sender_id: sender_id.to_owned(),
            sender_name: sender_name.to_owned(),
            channel_id: channel_id.to_owned(),
            status: BotAccessRequestStatus::Pending,
            created_at: now_ms,
            decided_at: None,
        };
        meta_map.insert(
            token,
            AccessMetaEntry {
                pairing_code,
                workspace_id: workspace_id.map(ToOwned::to_owned),
                last_notified_ms: now_ms,
            },
        );
        reqs.push(req.clone());
        self.write_json(ACCESS_REQUESTS_FILE, &reqs)?;
        self.write_json(ACCESS_META_FILE, &meta_map)?;
        Ok(AccessDecision::Pending(req))
    }

    /// Returns the human pairing code associated with `token`, if recorded.
    pub fn pairing_code_for_token(&self, token: &str) -> io::Result<Option<String>> {
        let _guard = lock(&self.io_lock);
        let meta_map: BTreeMap<String, AccessMetaEntry> =
            self.read_json_or_default(ACCESS_META_FILE)?;
        Ok(meta_map.get(token).map(|m| m.pairing_code.clone()))
    }

    /// Approves or declines a pending access request by `token`.
    /// Approving adds the sender as a [`BotMember`] on the bot config.
    pub fn decide_access_request(
        &self,
        token: &str,
        approve: bool,
        now_ms: u64,
    ) -> io::Result<BotAccessRequest> {
        let _guard = lock(&self.io_lock);
        let mut reqs: Vec<BotAccessRequest> = self.read_json_or_default(ACCESS_REQUESTS_FILE)?;
        let meta_map: BTreeMap<String, AccessMetaEntry> =
            self.read_json_or_default(ACCESS_META_FILE)?;
        let workspace_id = meta_map.get(token).and_then(|m| m.workspace_id.clone());
        let req = reqs.iter_mut().find(|r| r.token == token).ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "access request token not found")
        })?;
        req.status = if approve {
            BotAccessRequestStatus::Approved
        } else {
            BotAccessRequestStatus::Declined
        };
        req.decided_at = Some(now_ms);
        let decided = req.clone();
        self.write_json(ACCESS_REQUESTS_FILE, &reqs)?;

        if approve {
            let mut bots: Vec<BotConfig> = self.read_bots()?;
            if let Some(bot) = bots.iter_mut().find(|b| b.id == decided.bot_id) {
                let already = bot.members.iter().any(|m| {
                    m.source == decided.source
                        && m.id == decided.sender_id
                        && m.workspace_id == workspace_id
                });
                if !already {
                    bot.members.push(BotMember {
                        id: decided.sender_id.clone(),
                        name: decided.sender_name.clone(),
                        source: decided.source,
                        workspace_id,
                    });
                    bot.updated_at_ms = now_ms;
                    let snapshot = bot.clone();
                    init_bot_home(&self.root, &snapshot, None)?;
                    self.write_json(BOTS_INDEX_FILE, &bots)?;
                }
            }
        } else {
            let mut bots: Vec<BotConfig> = self.read_bots()?;
            if let Some(bot) = bots.iter_mut().find(|b| b.id == decided.bot_id) {
                let prev_len = bot.members.len();
                bot.members.retain(|m| {
                    !(m.source == decided.source
                        && m.id == decided.sender_id
                        && m.workspace_id == workspace_id)
                });
                if bot.members.len() != prev_len {
                    bot.updated_at_ms = now_ms;
                    let snapshot = bot.clone();
                    init_bot_home(&self.root, &snapshot, None)?;
                    self.write_json(BOTS_INDEX_FILE, &bots)?;
                }
            }
        }

        Ok(decided)
    }

    /// Redeems a pending pairing code (or exact request token) with rate-limit throttling.
    pub fn redeem_pairing_code(&self, code: &str, now_ms: u64) -> io::Result<BotAccessRequest> {
        let trimmed = code.trim();
        if trimmed.is_empty() || trimmed.len() > 128 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid pairing code",
            ));
        }
        {
            let mut failures = lock(&self.pairing_failures);
            failures.retain(|&t| now_ms.saturating_sub(t) < PAIRING_ATTEMPT_WINDOW_MS);
            if failures.len() >= PAIRING_MAX_FAILURES_PER_WINDOW {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "too many failed pairing code attempts; try again later",
                ));
            }
        }

        let token = {
            let _guard = lock(&self.io_lock);
            let reqs: Vec<BotAccessRequest> = self.read_json_or_default(ACCESS_REQUESTS_FILE)?;
            let meta_map: BTreeMap<String, AccessMetaEntry> =
                self.read_json_or_default(ACCESS_META_FILE)?;
            reqs.iter()
                .find(|r| {
                    r.status == BotAccessRequestStatus::Pending
                        && (r.token == trimmed
                            || meta_map
                                .get(&r.token)
                                .is_some_and(|m| m.pairing_code.eq_ignore_ascii_case(trimmed)))
                })
                .map(|r| r.token.clone())
        };

        let Some(matched_token) = token else {
            lock(&self.pairing_failures).push(now_ms);
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "pairing code not found or already used",
            ));
        };

        self.decide_access_request(&matched_token, true, now_ms)
    }

    // ---------- Group Chats ----------

    /// Lists all multi-bot group chats.
    pub fn list_groups(&self) -> io::Result<Vec<BotGroupChat>> {
        let _guard = lock(&self.io_lock);
        self.read_groups_cached()
    }

    /// Creates a new multi-bot group chat after validating all member `bot_ids` exist.
    pub fn create_group(
        &self,
        name: &str,
        bot_ids: Vec<BotId>,
        description: String,
        now_ms: u64,
    ) -> io::Result<BotGroupChat> {
        let name = validate_bot_name(name)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err.to_string()))?;
        let _guard = lock(&self.io_lock);
        let bots: Vec<BotConfig> = self.read_bots()?;
        let mut unique_ids = Vec::new();
        for bid in bot_ids {
            if !bots.iter().any(|b| b.id == bid) {
                return Err(not_found_bot(&bid));
            }
            if !unique_ids.contains(&bid) {
                unique_ids.push(bid);
            }
        }
        if unique_ids.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "group must contain at least one bot",
            ));
        }

        let mut groups: Vec<BotGroupChat> = self.read_json_or_default(GROUPS_FILE)?;
        let slug = bot_slug_from_name(&name);
        let mut group_id = format!(
            "grp-{}-{now_ms}-{}",
            slug.as_str(),
            ID_SEQ.fetch_add(1, Ordering::Relaxed)
        );
        while groups.iter().any(|g| g.id == group_id) {
            let seq = ID_SEQ.fetch_add(1, Ordering::Relaxed);
            group_id = format!("grp-{}-{now_ms}-{seq}", slug.as_str());
        }
        let group = BotGroupChat {
            id: group_id,
            name,
            bot_ids: unique_ids,
            description,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        };
        groups.push(group.clone());
        self.write_json(GROUPS_FILE, &groups)?;
        Ok(group)
    }

    /// Finds a group by ID or case-insensitive name.
    pub fn find_group(&self, query: &str) -> io::Result<Option<BotGroupChat>> {
        let trimmed = query.trim().strip_prefix("group:").unwrap_or(query.trim());
        let groups = self.list_groups()?;
        Ok(groups
            .into_iter()
            .find(|g| g.id == trimmed || g.name.eq_ignore_ascii_case(trimmed)))
    }

    /// Gets a group by exact ID.
    pub fn get_group(&self, group_id: &str) -> io::Result<Option<BotGroupChat>> {
        let groups = self.list_groups()?;
        Ok(groups.into_iter().find(|g| g.id == group_id))
    }

    /// Updates a group chat's name, description, and/or member bot list.
    pub fn update_group(
        &self,
        group_id: &str,
        name: Option<&str>,
        description: Option<String>,
        bot_ids: Option<Vec<BotId>>,
        now_ms: u64,
    ) -> io::Result<BotGroupChat> {
        let _guard = lock(&self.io_lock);
        let bots: Vec<BotConfig> = self.read_bots()?;
        let mut groups: Vec<BotGroupChat> = self.read_json_or_default(GROUPS_FILE)?;
        let group = groups
            .iter_mut()
            .find(|g| g.id == group_id)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("group not found: {group_id}"),
                )
            })?;
        if let Some(new_name) = name {
            group.name = validate_bot_name(new_name)
                .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err.to_string()))?;
        }
        if let Some(desc) = description {
            group.description = desc;
        }
        if let Some(ids) = bot_ids {
            let mut unique_ids = Vec::new();
            for bid in ids {
                if !bots.iter().any(|b| b.id == bid) {
                    return Err(not_found_bot(&bid));
                }
                if !unique_ids.contains(&bid) {
                    unique_ids.push(bid);
                }
            }
            if unique_ids.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "group must contain at least one bot",
                ));
            }
            group.bot_ids = unique_ids;
        }
        group.updated_at_ms = now_ms;
        let updated = group.clone();
        self.write_json(GROUPS_FILE, &groups)?;
        Ok(updated)
    }

    /// Deletes a group chat by ID.
    pub fn delete_group(&self, group_id: &str) -> io::Result<()> {
        let _guard = lock(&self.io_lock);
        let mut groups: Vec<BotGroupChat> = self.read_json_or_default(GROUPS_FILE)?;
        let before = groups.len();
        groups.retain(|g| g.id != group_id);
        if groups.len() == before {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("group not found: {group_id}"),
            ));
        }
        self.write_json(GROUPS_FILE, &groups)?;
        let mut folders: Vec<BotFolder> = self.read_json_or_default(FOLDERS_FILE)?;
        let mut folders_changed = false;
        for folder in &mut folders {
            let before_groups = folder.group_ids.len();
            folder.group_ids.retain(|gid| gid != group_id);
            if folder.group_ids.len() != before_groups {
                folders_changed = true;
            }
        }
        if folders_changed {
            self.write_json(FOLDERS_FILE, &folders)?;
        }
        Ok(())
    }

    /// Reorders group chats matching `group_ids` first while keeping any unlisted groups after.
    pub fn reorder_groups(&self, group_ids: &[String]) -> io::Result<Vec<BotGroupChat>> {
        let _guard = lock(&self.io_lock);
        let groups: Vec<BotGroupChat> = self.read_json_or_default(GROUPS_FILE)?;
        let mut by_id: BTreeMap<String, BotGroupChat> =
            groups.into_iter().map(|g| (g.id.clone(), g)).collect();
        let mut reordered = Vec::with_capacity(by_id.len());
        for gid in group_ids {
            let Some(group) = by_id.remove(gid) else {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("group not found in reorder list: {gid}"),
                ));
            };
            reordered.push(group);
        }
        reordered.extend(by_id.into_values());
        self.write_json(GROUPS_FILE, &reordered)?;
        Ok(reordered)
    }

    // ---------- Bot Folders ----------

    /// Lists all persisted sidebar bot folders in display order.
    pub fn list_folders(&self) -> io::Result<Vec<BotFolder>> {
        let _guard = lock(&self.io_lock);
        self.read_folders_cached()
    }

    /// Creates a new sidebar bot folder, enforcing single-folder membership across all folders.
    pub fn create_folder(
        &self,
        name: &str,
        color: Option<String>,
        bot_ids: Vec<BotId>,
        group_ids: Vec<String>,
        now_ms: u64,
    ) -> io::Result<BotFolder> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "folder name must not be empty",
            ));
        }
        if trimmed.len() > 64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "folder name exceeds 64 bytes",
            ));
        }
        let _guard = lock(&self.io_lock);
        let mut folders: Vec<BotFolder> = self.read_json_or_default(FOLDERS_FILE)?;
        if folders.len() >= MAX_BOT_FOLDERS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("maximum number of bot folders ({MAX_BOT_FOLDERS}) reached"),
            ));
        }
        let seq = NEXT_FOLDER_SEQ.fetch_add(1, Ordering::Relaxed);
        let id = format!("folder-{now_ms}-{seq}");
        let mut unique_bots = Vec::new();
        for bid in bot_ids {
            if !unique_bots.contains(&bid) {
                unique_bots.push(bid);
            }
        }
        let mut unique_groups = Vec::new();
        for gid in group_ids {
            let g = gid.trim();
            if !g.is_empty() && !unique_groups.iter().any(|existing: &String| existing == g) {
                unique_groups.push(g.to_owned());
            }
        }
        // Single-folder membership invariant: remove newly assigned bots/groups from other folders.
        for existing in &mut folders {
            existing.bot_ids.retain(|b| !unique_bots.contains(b));
            existing.group_ids.retain(|g| !unique_groups.contains(g));
        }
        let folder = BotFolder {
            id,
            name: trimmed.to_owned(),
            color: color.and_then(|c| {
                let t = c.trim();
                (!t.is_empty()).then(|| t.to_owned())
            }),
            collapsed: false,
            bot_ids: unique_bots,
            group_ids: unique_groups,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        };
        folders.push(folder.clone());
        self.write_json(FOLDERS_FILE, &folders)?;
        Ok(folder)
    }

    /// Updates a sidebar bot folder's metadata or membership while keeping single-folder membership.
    #[expect(clippy::too_many_arguments, reason = "folder patch fields")]
    pub fn update_folder(
        &self,
        folder_id: &str,
        name: Option<String>,
        color: FieldPatch<String>,
        collapsed: Option<bool>,
        bot_ids: Option<Vec<BotId>>,
        group_ids: Option<Vec<String>>,
        now_ms: u64,
    ) -> io::Result<BotFolder> {
        let _guard = lock(&self.io_lock);
        let mut folders: Vec<BotFolder> = self.read_json_or_default(FOLDERS_FILE)?;
        let Some(pos) = folders.iter().position(|f| f.id == folder_id) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("folder not found: {folder_id}"),
            ));
        };
        if let Some(new_name) = name {
            let trimmed = new_name.trim();
            if trimmed.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "folder name must not be empty",
                ));
            }
            if trimmed.len() > 64 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "folder name exceeds 64 bytes",
                ));
            }
            if let Some(target) = folders.get_mut(pos) {
                trimmed.clone_into(&mut target.name);
            }
        }
        if let Some(target) = folders.get_mut(pos) {
            color.apply(&mut target.color);
            if let Some(c) = collapsed {
                target.collapsed = c;
            }
        }
        if let Some(new_bots) = bot_ids {
            let mut unique_bots = Vec::new();
            for bid in new_bots {
                if !unique_bots.contains(&bid) {
                    unique_bots.push(bid);
                }
            }
            for (idx, folder) in folders.iter_mut().enumerate() {
                if idx != pos {
                    folder.bot_ids.retain(|b| !unique_bots.contains(b));
                }
            }
            if let Some(target) = folders.get_mut(pos) {
                target.bot_ids = unique_bots;
            }
        }
        if let Some(new_groups) = group_ids {
            let mut unique_groups = Vec::new();
            for gid in new_groups {
                let g = gid.trim();
                if !g.is_empty() && !unique_groups.iter().any(|existing: &String| existing == g) {
                    unique_groups.push(g.to_owned());
                }
            }
            for (idx, folder) in folders.iter_mut().enumerate() {
                if idx != pos {
                    folder.group_ids.retain(|g| !unique_groups.contains(g));
                }
            }
            if let Some(target) = folders.get_mut(pos) {
                target.group_ids = unique_groups;
            }
        }
        let updated = {
            let Some(target) = folders.get_mut(pos) else {
                return Err(io::Error::other("folder vanished during update"));
            };
            target.updated_at_ms = now_ms;
            target.clone()
        };
        self.write_json(FOLDERS_FILE, &folders)?;
        Ok(updated)
    }

    /// Deletes a sidebar bot folder without deleting any of its member bots or groups.
    pub fn delete_folder(&self, folder_id: &str) -> io::Result<Vec<BotFolder>> {
        let _guard = lock(&self.io_lock);
        let mut folders: Vec<BotFolder> = self.read_json_or_default(FOLDERS_FILE)?;
        let before = folders.len();
        folders.retain(|f| f.id != folder_id);
        if folders.len() == before {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("folder not found: {folder_id}"),
            ));
        }
        self.write_json(FOLDERS_FILE, &folders)?;
        Ok(folders)
    }

    /// Reorders sidebar bot folders matching `folder_ids` first while keeping unlisted folders after.
    pub fn reorder_folders(&self, folder_ids: &[String]) -> io::Result<Vec<BotFolder>> {
        let _guard = lock(&self.io_lock);
        let folders: Vec<BotFolder> = self.read_json_or_default(FOLDERS_FILE)?;
        let mut by_id: BTreeMap<String, BotFolder> =
            folders.into_iter().map(|f| (f.id.clone(), f)).collect();
        let mut reordered = Vec::with_capacity(by_id.len());
        for fid in folder_ids {
            let Some(folder) = by_id.remove(fid) else {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("folder not found in reorder list: {fid}"),
                ));
            };
            reordered.push(folder);
        }
        reordered.extend(by_id.into_values());
        self.write_json(FOLDERS_FILE, &reordered)?;
        Ok(reordered)
    }

    // ---------- Look-Around Suggestions ----------

    /// Loads all persisted suggestions across all bots (cached by file stamp).
    pub fn load_all_suggestions(&self) -> io::Result<Vec<BotSuggestion>> {
        let _guard = lock(&self.io_lock);
        self.read_suggestions_cached()
    }

    /// Loads persisted suggestions for `bot_id`.
    pub fn load_suggestions(&self, bot_id: &BotId) -> io::Result<Vec<BotSuggestion>> {
        let _guard = lock(&self.io_lock);
        let all: Vec<BotSuggestion> = self.read_suggestions_cached()?;
        Ok(all.into_iter().filter(|s| &s.bot_id == bot_id).collect())
    }

    /// Saves the latest suggestions for `bot_id` (replacing previous suggestions for that bot).
    pub fn save_suggestions(&self, bot_id: &BotId, next: &[BotSuggestion]) -> io::Result<()> {
        let _guard = lock(&self.io_lock);
        let mut all: Vec<BotSuggestion> = self.read_json_or_default(SUGGESTIONS_FILE)?;
        all.retain(|s| &s.bot_id != bot_id);
        all.extend_from_slice(next);
        self.write_json(SUGGESTIONS_FILE, &all)
    }

    /// Atomically reads, mutates, and persists the suggestion slice for `bot_id` under `io_lock`.
    /// The closure returns `(changed, value)`; `suggestions.json` is rewritten only when `changed`
    /// is `true`.
    pub fn mutate_suggestions<T>(
        &self,
        bot_id: &BotId,
        f: impl FnOnce(&mut Vec<BotSuggestion>) -> io::Result<(bool, T)>,
    ) -> io::Result<T> {
        let _guard = lock(&self.io_lock);
        let all: Vec<BotSuggestion> = self.read_json_or_default(SUGGESTIONS_FILE)?;
        let (mut for_bot, mut others): (Vec<BotSuggestion>, Vec<BotSuggestion>) =
            all.into_iter().partition(|s| &s.bot_id == bot_id);
        let (changed, out) = f(&mut for_bot)?;
        if changed {
            others.extend(for_bot);
            self.write_json(SUGGESTIONS_FILE, &others)?;
        }
        Ok(out)
    }

    // ---------- Export / Import Zip ----------

    /// Exports a sanitized `.zip` archive of `bot_id` ready for IPC transfer.
    pub fn export_bot_zip(
        &self,
        bot_id: &BotId,
        options: BotPackageExportOptions,
    ) -> io::Result<(String, Vec<u8>)> {
        let bot = self.get_bot(bot_id)?.ok_or_else(|| not_found_bot(bot_id))?;
        let home = self.bot_home(&bot);
        let bytes = export_bot_home_zip(&home, &bot, options)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err.to_string()))?;
        if bytes.len() > MAX_RPC_ZIP_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "exported bot archive ({} bytes) exceeds IPC limit ({MAX_RPC_ZIP_BYTES} bytes)",
                    bytes.len()
                ),
            ));
        }
        let filename = format!("{}.zip", bot.slug.as_str());
        Ok((filename, bytes))
    }

    /// Imports a sanitized `.zip` bot package into the local bot store.
    pub fn import_bot_zip(
        &self,
        zip_bytes: &[u8],
        name_override: Option<&str>,
        agent_override: Option<&str>,
        now_ms: u64,
    ) -> io::Result<BotConfig> {
        self.import_bot_zip_v2(zip_bytes, None, name_override, agent_override, now_ms)
    }

    /// Imports a sanitized `.zip` bot package supporting explicit `slug_override` distinct from `name_override`.
    pub fn import_bot_zip_v2(
        &self,
        zip_bytes: &[u8],
        slug_override: Option<&str>,
        name_override: Option<&str>,
        agent_override: Option<&str>,
        now_ms: u64,
    ) -> io::Result<BotConfig> {
        let pkg = import_bot_zip(zip_bytes)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err.to_string()))?;

        let _guard = lock(&self.io_lock);
        let mut bots: Vec<BotConfig> = self.read_bots()?;

        let final_name = validate_bot_name(name_override.unwrap_or(&pkg.manifest.name))
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err.to_string()))?;
        let slug = if let Some(raw_slug) = slug_override.map(str::trim).filter(|s| !s.is_empty()) {
            validate_bot_slug(raw_slug)
                .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err.to_string()))?;
            let parsed = BotSlug::new(raw_slug)
                .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err.to_string()))?;
            if slug_is_taken(&self.root, &bots, parsed.as_str()) {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("bot slug already exists: {}", parsed.as_str()),
                ));
            }
            parsed
        } else {
            let base_slug = if name_override.is_some() {
                bot_slug_from_name(&final_name)
            } else {
                pkg.manifest.slug.clone()
            };
            allocate_unique_slug(&self.root, &bots, &base_slug)?
        };
        let id = allocate_unique_id(&bots, slug.as_str())?;
        let manifest_agent = krill_proto::agent::canonical_id(pkg.manifest.agent_id.trim());
        let raw_agent_id = agent_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&pkg.manifest.agent_id);
        let agent_id = self.validate_agent_id(raw_agent_id)?;
        let provider_changed = agent_id != manifest_agent;

        let mut cfg = BotConfig::new(id, &final_name, &agent_id, now_ms)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err.to_string()))?;
        cfg.slug = slug.clone();
        slug.as_str().clone_into(&mut cfg.folder);
        cfg.description = pkg.manifest.description;
        cfg.emoji = pkg.manifest.emoji;
        cfg.avatar = pkg.manifest.avatar;
        cfg.avatar_color = pkg.manifest.avatar_color;
        if !provider_changed {
            cfg.model = pkg.manifest.model;
            cfg.effort = pkg.manifest.effort;
        }
        cfg.permission_mode = pkg.manifest.permission_mode;
        cfg.template_id = pkg.manifest.template_id;
        cfg.notifications = pkg.manifest.notifications;
        cfg.schedules = pkg.manifest.schedules;
        cfg.look_around = pkg.manifest.look_around;
        cfg.memory_tidy = pkg.manifest.memory_tidy;
        cfg.skills = pkg.manifest.skills;
        cfg.mcp_tools = pkg
            .manifest
            .mcp_tools
            .into_iter()
            .map(|t| BotMcpToolConfig {
                id: t.id.clone(),
                name: t.name,
                endpoint_url: t.endpoint_url,
                command: Vec::new(),
                auth_kind: t.auth_kind,
                header_names: t.header_names,
                secret_ref: Some(format!("{}:mcp:{}", cfg.id.as_str(), t.id)),
                enabled: false,
            })
            .collect();
        validate_mcp_tools(&cfg.mcp_tools)?;
        validate_connector_config(&cfg.connectors)?;
        cfg.validate()
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err.to_string()))?;

        let home_path = self.bot_home(&cfg);
        let home_existed = home_path.exists();
        ensure_bot_subdirs_safe(&home_path)?;

        let result = (|| -> io::Result<()> {
            let home = init_bot_home(&self.root, &cfg, Some(&pkg.soul))?;
            ensure_bot_subdirs_safe(&home)?;
            write_atomic_0600(&home.join("SOUL.md"), pkg.soul.as_bytes())?;
            materialize_bot_skills(&home, &cfg.skills)?;

            if let Some(mem) = &pkg.memory_md {
                let mem_path = home.join("MEMORY.md");
                ensure_no_symlink_path(&mem_path)?;
                write_atomic_0600(&mem_path, mem.as_bytes())?;
            }
            for (topic_file, content) in &pkg.memory_topics {
                let dest = home.join("memory").join(topic_file);
                ensure_no_symlink_path(&dest)?;
                write_atomic_0600(&dest, content.as_bytes())?;
            }
            for (rel_skill, content) in &pkg.skills {
                let dest = home.join("skills").join(rel_skill);
                if let Some(parent) = dest.parent() {
                    ensure_no_symlink_path(parent)?;
                }
                ensure_no_symlink_path(&dest)?;
                write_atomic_0600(&dest, content.as_bytes())?;
            }
            if let Some(png) = &pkg.avatar_png {
                let clean_png = strip_png_metadata(png)
                    .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err.to_string()))?;
                let avatar_path = home.join(AVATAR_FILE);
                ensure_no_symlink_path(&avatar_path)?;
                write_atomic_0600(&avatar_path, &clean_png)?;
            }

            bots.push(cfg.clone());
            self.write_json(BOTS_INDEX_FILE, &bots)?;
            Ok(())
        })();

        if let Err(err) = result {
            if !home_existed {
                fs::remove_dir_all(&home_path).ok();
            }
            return Err(err);
        }
        Ok(cfg)
    }

    // ---------- External Bot Discovery & Idempotent Migration ----------

    /// Scans the host (or `custom_path`) for Orca, `OpenClaw`, Hermes, and `OpenBot` bots,
    /// and idempotently migrates them when `dry_run == false`.
    pub fn import_external_bots(
        &self,
        source: Option<ExternalBotSourceApp>,
        custom_path: Option<&Path>,
        dry_run: bool,
        now_ms: u64,
    ) -> io::Result<(Vec<ExternalBotCandidate>, Vec<BotConfig>)> {
        let candidates = proto_discover_external_bots(source, custom_path);
        if dry_run || candidates.is_empty() {
            return Ok((candidates, Vec::new()));
        }

        let imported = self.import_external_candidates_batch(&candidates, now_ms, |_| Ok(()))?;
        Ok((candidates, imported))
    }

    fn import_external_candidates_batch(
        &self,
        candidates: &[ExternalBotCandidate],
        now_ms: u64,
        mut on_after_candidate: impl FnMut(&BotConfig) -> io::Result<()>,
    ) -> io::Result<Vec<BotConfig>> {
        let _guard = lock(&self.io_lock);
        let mut bots: Vec<BotConfig> = self.read_bots()?;
        let mut imported_ledger: BTreeMap<String, String> =
            self.read_json_or_default(IMPORTED_SOURCES_FILE)?;
        let mut imported = Vec::new();
        let mut created_homes: Vec<PathBuf> = Vec::new();

        let batch_result = (|| -> io::Result<()> {
            for cand in candidates {
                if let Some((cfg, created_home)) = self.import_external_candidate(
                    cand,
                    None,
                    false,
                    &mut bots,
                    &mut imported_ledger,
                    now_ms,
                )? {
                    if let Some(home) = created_home {
                        created_homes.push(home);
                    }
                    on_after_candidate(&cfg)?;
                    imported.push(cfg);
                }
            }

            if !imported.is_empty() {
                self.write_json(IMPORTED_SOURCES_FILE, &imported_ledger)?;
                self.write_json(BOTS_INDEX_FILE, &bots)?;
            }
            Ok(())
        })();

        if let Err(err) = batch_result {
            for home in created_homes {
                fs::remove_dir_all(&home).ok();
            }
            return Err(err);
        }

        Ok(imported)
    }

    /// Returns active `(canonical_source_path, bot_id)` pairs from `imported_sources.json`.
    pub fn list_imported_sources(&self) -> io::Result<Vec<(String, BotId)>> {
        let _guard = lock(&self.io_lock);
        let bots: Vec<BotConfig> = self.read_json_or_default(BOTS_INDEX_FILE)?;
        let ledger: BTreeMap<String, String> = self.read_json_or_default(IMPORTED_SOURCES_FILE)?;
        Ok(ledger
            .into_iter()
            .filter_map(|(path, id)| {
                bots.iter()
                    .find(|b| b.id.as_str() == id)
                    .map(|b| (path, b.id.clone()))
            })
            .collect())
    }

    /// Imports a single discovered external bot directory, allowing a new copy even when an earlier
    /// bot came from the same source, and applying the owner's chosen `params`.
    pub fn import_external_bot_copy(
        &self,
        source: Option<ExternalBotSourceApp>,
        path: &str,
        params: CreateBotV2Params,
        now_ms: u64,
    ) -> io::Result<BotConfig> {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "import source path cannot be empty",
            ));
        }
        let target_path = Path::new(trimmed);
        let canonical_target = canonicalize(target_path)
            .map_or_else(|_| trimmed.to_owned(), |p| p.to_string_lossy().into_owned());
        let candidates = proto_discover_external_bots(source, Some(target_path));
        let cand = candidates
            .iter()
            .find(|c| {
                let c_canon = canonicalize(Path::new(&c.path))
                    .map_or_else(|_| c.path.clone(), |p| p.to_string_lossy().into_owned());
                c_canon == canonical_target
            })
            .or_else(|| candidates.first())
            .cloned()
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("no external bot found at {trimmed}"),
                )
            })?;

        let _guard = lock(&self.io_lock);
        let mut bots: Vec<BotConfig> = self.read_json_or_default(BOTS_INDEX_FILE)?;
        let mut imported_ledger: BTreeMap<String, String> =
            self.read_json_or_default(IMPORTED_SOURCES_FILE)?;
        let (cfg, created_home) = self
            .import_external_candidate(
                &cand,
                Some(params),
                true,
                &mut bots,
                &mut imported_ledger,
                now_ms,
            )?
            .ok_or_else(|| io::Error::other("import produced no bot"))?;
        let persist = (|| -> io::Result<()> {
            self.write_json(IMPORTED_SOURCES_FILE, &imported_ledger)?;
            self.write_json(BOTS_INDEX_FILE, &bots)?;
            Ok(())
        })();
        if let Err(err) = persist {
            if let Some(home) = created_home {
                fs::remove_dir_all(&home).ok();
            }
            return Err(err);
        }
        Ok(cfg)
    }

    fn import_external_candidate(
        &self,
        cand: &ExternalBotCandidate,
        params: Option<CreateBotV2Params>,
        force_copy: bool,
        bots: &mut Vec<BotConfig>,
        imported_ledger: &mut BTreeMap<String, String>,
        now_ms: u64,
    ) -> io::Result<Option<(BotConfig, Option<PathBuf>)>> {
        let src_dir = Path::new(&cand.path);
        let canonical_key = canonicalize(src_dir)
            .map_or_else(|_| cand.path.clone(), |p| p.to_string_lossy().into_owned());
        if !force_copy
            && let Some(existing_id) = imported_ledger.get(&canonical_key)
            && bots.iter().any(|b| b.id.as_str() == existing_id)
        {
            return Ok(None);
        }

        let manifest = read_external_manifest(src_dir);
        if !force_copy {
            if let Some(ref ext_id) = manifest.id
                && bots.iter().any(|b| b.id.as_str() == ext_id)
            {
                imported_ledger.insert(canonical_key, ext_id.clone());
                return Ok(None);
            }
            if let Some(ref ext_slug) = manifest.slug
                && let Some(existing) = bots.iter().find(|b| b.slug.as_str() == ext_slug)
            {
                imported_ledger.insert(canonical_key, existing.id.as_str().to_owned());
                return Ok(None);
            }
        }

        let soul = read_external_soul(src_dir, &cand.name);
        let memory = read_external_memory(src_dir);
        let explicit_name = params
            .as_ref()
            .map(|p| p.base.name.as_str())
            .filter(|n| !n.trim().is_empty());
        let clean_name = if let Some(requested_name) = explicit_name {
            validate_bot_name(requested_name)
                .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err.to_string()))?
        } else {
            validate_bot_name(&cand.name).unwrap_or_else(|_| "Imported Bot".to_owned())
        };
        let base_slug = manifest
            .slug
            .as_deref()
            .filter(|_| !force_copy)
            .and_then(|s| BotSlug::new(s).ok())
            .unwrap_or_else(|| bot_slug_from_name(&clean_name));
        let slug = allocate_unique_slug(&self.root, bots, &base_slug)?;
        let id = manifest
            .id
            .as_deref()
            .filter(|_| !force_copy)
            .and_then(|raw| BotId::new(raw).ok())
            .filter(|bid| !bots.iter().any(|b| &b.id == bid))
            .map_or_else(|| allocate_unique_id(bots, slug.as_str()), Ok)?;
        let cand_agent = {
            let trimmed = cand.agent.trim();
            if trimmed.is_empty() {
                "claude"
            } else {
                krill_proto::agent::canonical_id(trimmed)
            }
        };
        let explicit_agent = params
            .as_ref()
            .map(|p| p.base.agent_id.trim())
            .filter(|a| !a.is_empty());
        let agent_id = if let Some(raw_agent) = explicit_agent {
            self.validate_agent_id(raw_agent)?
        } else {
            let trimmed = cand.agent.trim();
            if trimmed.is_empty() {
                "claude".to_owned()
            } else {
                self.validate_agent_id(trimmed)
                    .unwrap_or_else(|_| "claude".to_owned())
            }
        };
        let provider_changed = agent_id != cand_agent;

        let mut cfg = BotConfig::new(id, &clean_name, &agent_id, now_ms)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err.to_string()))?;
        cfg.slug = slug.clone();
        slug.as_str().clone_into(&mut cfg.folder);
        cfg.description = manifest
            .description
            .unwrap_or_else(|| soul_description(&soul).unwrap_or_default());
        cfg.emoji = manifest.emoji;
        if !provider_changed {
            cfg.model = manifest.model;
        }
        cfg.avatar_color = manifest.avatar_color;
        cfg.members = manifest.members;
        cfg.skills = manifest.skill_projects;

        if let Some(p) = params {
            if p.base.model.is_some() {
                cfg.model = p.base.model;
            }
            if p.base.effort.is_some() {
                cfg.effort = p.base.effort;
            }
            if let Some(perm) = p.base.permission_mode {
                cfg.permission_mode = perm;
            }
            if p.base.avatar.is_some() {
                cfg.avatar = p.base.avatar;
            }
            if let Some(color) = p
                .avatar_color
                .map(|c| c.trim().to_owned())
                .filter(|c| !c.is_empty())
            {
                cfg.avatar_color = Some(color);
            }
            if let Some(raw_ws) = p.base.workspace.as_deref() {
                cfg.workspace = validate_workspace_path(raw_ws)
                    .map_err(|msg| io::Error::new(io::ErrorKind::InvalidInput, msg))?;
            }
            if !p.base.description.trim().is_empty() {
                p.base.description.trim().clone_into(&mut cfg.description);
            }
            if !p.skills.is_empty() {
                cfg.skills = normalize_skill_list(&p.skills)?;
            }
        }
        cfg.validate()
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err.to_string()))?;

        let home_path = self.bot_home(&cfg);
        let home_existed = home_path.exists();
        let result = (|| -> io::Result<()> {
            let home = init_bot_home(&self.root, &cfg, Some(&soul))?;
            ensure_bot_subdirs_safe(&home)?;
            write_atomic_0600(&home.join("SOUL.md"), soul.as_bytes())?;
            if let Some(mem) = memory {
                write_atomic_0600(&home.join("MEMORY.md"), mem.as_bytes())?;
            }
            copy_external_markdown_dir(&src_dir.join("memory"), &home.join("memory"))?;
            copy_external_skills_dir(&src_dir.join("skills"), &home.join("skills"))?;
            copy_external_skill_projects(src_dir, &cfg.skills, &home.join("skills"))?;
            materialize_bot_skills(&home, &cfg.skills)?;

            if cfg.avatar.is_none() {
                let ext_avatar = src_dir.join(AVATAR_FILE);
                if fs::symlink_metadata(&ext_avatar)
                    .is_ok_and(|m| m.is_file() && !m.file_type().is_symlink())
                    && usize::try_from(fs::symlink_metadata(&ext_avatar)?.len())
                        .unwrap_or(usize::MAX)
                        <= MAX_AVATAR_PNG_BYTES
                    && let Ok(raw_png) = fs::read(&ext_avatar)
                    && let Ok(clean_png) = strip_png_metadata(&raw_png)
                {
                    let dst_avatar = home.join(AVATAR_FILE);
                    ensure_no_symlink_path(&dst_avatar)?;
                    write_atomic_0600(&dst_avatar, &clean_png)?;
                    cfg.avatar = Some(AVATAR_FILE.to_owned());
                    init_bot_home(&self.root, &cfg, None)?;
                }
            }
            Ok(())
        })();

        if let Err(err) = result {
            if !home_existed {
                fs::remove_dir_all(&home_path).ok();
            }
            return Err(err);
        }

        let recorded_active = imported_ledger
            .get(&canonical_key)
            .is_some_and(|existing| bots.iter().any(|b| b.id.as_str() == existing));
        if !recorded_active {
            imported_ledger.insert(canonical_key, cfg.id.as_str().to_owned());
        }
        bots.push(cfg.clone());
        let created_home = (!home_existed).then_some(home_path);
        Ok(Some((cfg, created_home)))
    }

    /// The bot's Items, Look around and Memory upkeep presets; defaults until changed.
    pub fn settings_extras(&self, bot_id: &BotId) -> io::Result<BotSettingsExtras> {
        let _guard = lock(&self.io_lock);
        let all = self.read_settings_extras_cached()?;
        Ok(all.get(bot_id.as_str()).copied().unwrap_or_default())
    }

    /// Changes the presets that are `Some` and returns the bot's presets after it.
    pub fn update_settings_extras(
        &self,
        bot_id: &BotId,
        items_stale: Option<BotItemsStale>,
        look_around_every: Option<LookAroundEvery>,
        tidy_every: Option<TidyEvery>,
    ) -> io::Result<BotSettingsExtras> {
        let _guard = lock(&self.io_lock);
        let bots: Vec<BotConfig> = self.read_json_or_default(BOTS_INDEX_FILE)?;
        if !bots.iter().any(|b| &b.id == bot_id) {
            return Err(not_found_bot(bot_id));
        }
        let mut all: BTreeMap<String, BotSettingsExtras> =
            self.read_json_or_default(SETTINGS_EXTRAS_FILE)?;
        // Deleted bots' presets go with them.
        all.retain(|id, _| bots.iter().any(|b| b.id.as_str() == id));
        let extras = all.entry(bot_id.as_str().to_owned()).or_default();
        if let Some(v) = items_stale {
            extras.items_stale = v;
        }
        if let Some(v) = look_around_every {
            extras.look_around_every = v;
        }
        if let Some(v) = tidy_every {
            extras.tidy_every = v;
        }
        let out = *extras;
        self.write_json(SETTINGS_EXTRAS_FILE, &all)?;
        Ok(out)
    }

    /// Takes `member` off the bot's Who can ask; people join only by an approved request.
    /// Also revokes any persisted `Approved` access requests for that member so they cannot bypass
    /// removal on their next inbound message.
    pub fn remove_member(
        &self,
        bot_id: &BotId,
        member: &BotMember,
        now_ms: u64,
    ) -> io::Result<BotConfig> {
        let _guard = lock(&self.io_lock);
        let mut bots: Vec<BotConfig> = self.read_json_or_default(BOTS_INDEX_FILE)?;
        let bot = bots
            .iter_mut()
            .find(|b| &b.id == bot_id)
            .ok_or_else(|| not_found_bot(bot_id))?;
        bot.members.retain(|m| {
            !(m.source == member.source
                && m.id == member.id
                && m.workspace_id == member.workspace_id)
        });
        bot.updated_at_ms = now_ms;
        let updated = bot.clone();
        init_bot_home(&self.root, &updated, None)?;
        self.write_json(BOTS_INDEX_FILE, &bots)?;

        let mut reqs: Vec<BotAccessRequest> = self.read_json_or_default(ACCESS_REQUESTS_FILE)?;
        let mut meta_map: BTreeMap<String, AccessMetaEntry> =
            self.read_json_or_default(ACCESS_META_FILE)?;
        let mut removed_tokens = Vec::new();
        reqs.retain(|r| {
            let matches_member = &r.bot_id == bot_id
                && r.source == member.source
                && r.sender_id == member.id
                && r.status == BotAccessRequestStatus::Approved
                && meta_map
                    .get(&r.token)
                    .and_then(|m| m.workspace_id.as_deref())
                    == member.workspace_id.as_deref();
            if matches_member {
                removed_tokens.push(r.token.clone());
                false
            } else {
                true
            }
        });
        if !removed_tokens.is_empty() {
            self.write_json(ACCESS_REQUESTS_FILE, &reqs)?;
            let prev_meta = meta_map.len();
            for token in &removed_tokens {
                meta_map.remove(token);
            }
            if meta_map.len() != prev_meta {
                self.write_json(ACCESS_META_FILE, &meta_map)?;
            }
        }
        Ok(updated)
    }

    /// Validates `raw_agent_id` against built-in, preset, and `<state_dir>/agents.toml` profiles,
    /// returning the canonical ID or `InvalidInput` if unknown.
    pub fn validate_agent_id(&self, raw_agent_id: &str) -> io::Result<String> {
        let trimmed = raw_agent_id.trim();
        if trimmed.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "agent_id cannot be empty",
            ));
        }
        let user_toml = self
            .root
            .parent()
            .map(|state_dir| state_dir.join("agents.toml"))
            .and_then(|path| fs::read_to_string(path).ok());
        let agents = krill_proto::agent::Agents::load(user_toml.as_deref())
            .or_else(|_| krill_proto::agent::Agents::load(None))
            .map_err(io::Error::other)?;
        if let Some((resolved, _)) = agents.resolve(trimmed) {
            return Ok(krill_proto::agent::canonical_id(resolved).to_owned());
        }
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unknown agent profile: {trimmed}"),
        ))
    }

    // ---------- Internal JSON Helpers ----------

    /// `bots.json`, with a mascot for a bot saved without any picture (Orca never shows one
    /// bare); the next save keeps it. Validated against file metadata so unchanged reads avoid
    /// re-reading and re-parsing JSON on every RPC.
    fn read_bots(&self) -> io::Result<Vec<BotConfig>> {
        self.read_cached_json(
            BOTS_INDEX_FILE,
            |c| &c.bots,
            |c, v| c.bots = v,
            |mut bots: Vec<BotConfig>| {
                for bot in &mut bots {
                    let bare =
                        |v: &Option<String>| v.as_deref().is_none_or(|s| s.trim().is_empty());
                    if bare(&bot.avatar) && bare(&bot.emoji) {
                        bot.avatar = Some(default_mascot(bot.id.as_str()).to_owned());
                    }
                }
                bots
            },
        )
    }

    fn read_groups_cached(&self) -> io::Result<Vec<BotGroupChat>> {
        self.read_cached_json(GROUPS_FILE, |c| &c.groups, |c, v| c.groups = v, |v| v)
    }

    fn read_folders_cached(&self) -> io::Result<Vec<BotFolder>> {
        self.read_cached_json(FOLDERS_FILE, |c| &c.folders, |c, v| c.folders = v, |v| v)
    }

    fn read_offers_cached(&self) -> io::Result<Vec<BotOffer>> {
        self.read_cached_json(BOT_OFFERS_FILE, |c| &c.offers, |c, v| c.offers = v, |v| v)
    }

    /// Cheap metadata fingerprint over all top-level JSON metadata files in this bot store
    /// (zero file reads or JSON parses), used for pre-ETag cache validation in `bots.hub` /
    /// `bots.workspace`.
    #[must_use]
    pub fn metadata_stamp(&self) -> u64 {
        use std::hash::{Hash as _, Hasher as _};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        lock(&self.cache).mutation_rev.hash(&mut hasher);
        for name in [
            BOTS_INDEX_FILE,
            GROUPS_FILE,
            FOLDERS_FILE,
            BOT_OFFERS_FILE,
            ACCESS_REQUESTS_FILE,
            SUGGESTIONS_FILE,
            SETTINGS_EXTRAS_FILE,
        ] {
            let stamp = stamp_regular_file(&self.root.join(name)).ok().flatten();
            name.hash(&mut hasher);
            stamp.is_some().hash(&mut hasher);
            if let Some(st) = stamp {
                st.len.hash(&mut hasher);
                st.modified.hash(&mut hasher);
                #[cfg(unix)]
                st.identity.hash(&mut hasher);
            }
        }
        hasher.finish()
    }

    fn read_access_requests_cached(&self) -> io::Result<Vec<BotAccessRequest>> {
        self.read_cached_json(
            ACCESS_REQUESTS_FILE,
            |c| &c.access_requests,
            |c, v| c.access_requests = v,
            |v| v,
        )
    }

    fn read_suggestions_cached(&self) -> io::Result<Vec<BotSuggestion>> {
        self.read_cached_json(
            SUGGESTIONS_FILE,
            |c| &c.suggestions,
            |c, v| c.suggestions = v,
            |v| v,
        )
    }

    fn read_settings_extras_cached(&self) -> io::Result<BTreeMap<String, BotSettingsExtras>> {
        self.read_cached_json(
            SETTINGS_EXTRAS_FILE,
            |c| &c.settings_extras,
            |c, v| c.settings_extras = v,
            |v| v,
        )
    }

    fn read_cached_json<T: DeserializeOwned + Default + Clone>(
        &self,
        filename: &str,
        get: impl Fn(&StoreCache) -> &Option<(StoreFileStamp, T)>,
        set: impl Fn(&mut StoreCache, Option<(StoreFileStamp, T)>),
        post: impl FnOnce(T) -> T,
    ) -> io::Result<T> {
        ensure_no_symlink_path(&self.root)?;
        let path = self.root.join(filename);
        let Some(stamp) = stamp_regular_file(&path)? else {
            set(&mut lock(&self.cache), None);
            return Ok(T::default());
        };
        if let Some((cached_stamp, cached_val)) = get(&lock(&self.cache))
            && *cached_stamp == stamp
        {
            return Ok(cached_val.clone());
        }
        ensure_no_symlink_path(&path)?;
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                set(&mut lock(&self.cache), None);
                return Ok(T::default());
            }
            Err(err) => return Err(err),
        };
        if bytes.len() > MAX_JSON_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "bot metadata file exceeds size limit",
            ));
        }
        let parsed: T = serde_json::from_slice(&bytes)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        let value = post(parsed);
        set(&mut lock(&self.cache), Some((stamp, value.clone())));
        Ok(value)
    }

    fn read_json_or_default<T: DeserializeOwned + Default>(&self, filename: &str) -> io::Result<T> {
        ensure_no_symlink_path(&self.root)?;
        let path = self.root.join(filename);
        ensure_no_symlink_path(&path)?;
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(T::default()),
            Err(err) => return Err(err),
        };
        if bytes.len() > MAX_JSON_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "bot metadata file exceeds size limit",
            ));
        }
        serde_json::from_slice(&bytes)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
    }

    fn write_json<T: Serialize>(&self, filename: &str, value: &T) -> io::Result<()> {
        lock(&self.cache).invalidate_file(filename);
        ensure_no_symlink_path(&self.root)?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.root)?;
        let path = self.root.join(filename);
        ensure_no_symlink_path(&path)?;
        let mut bytes = serde_json::to_vec_pretty(value)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        bytes.push(b'\n');
        let res = write_atomic_0600(&path, &bytes);
        lock(&self.cache).invalidate_file(filename);
        res
    }
}

fn not_found_bot(bot_id: &BotId) -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        format!("bot not found: {}", bot_id.as_str()),
    )
}

/// Returns `true` if `candidate` is already used by an active bot or already exists on disk
/// under `bots_root` (e.g. a kept home folder from a deleted bot — never reused, matching Orca).
fn slug_is_taken(bots_root: &Path, existing: &[BotConfig], candidate: &str) -> bool {
    existing
        .iter()
        .any(|b| b.slug.as_str() == candidate || b.folder == candidate)
        || fs::symlink_metadata(bots_root.join(candidate)).is_ok()
}

fn allocate_unique_slug(
    bots_root: &Path,
    existing: &[BotConfig],
    base: &BotSlug,
) -> io::Result<BotSlug> {
    if !slug_is_taken(bots_root, existing, base.as_str()) {
        return Ok(base.clone());
    }
    for n in 2..=9999_u32 {
        let suffix = format!("-{n}");
        let max_prefix = krill_proto::bots::BOT_SLUG_MAX_BYTES.saturating_sub(suffix.len());
        let prefix = base
            .as_str()
            .get(..base.as_str().len().min(max_prefix))
            .unwrap_or("bot")
            .trim_end_matches('-');
        let prefix = if prefix.is_empty() { "bot" } else { prefix };
        let candidate = format!("{prefix}{suffix}");
        if validate_bot_slug(&candidate).is_ok()
            && let Ok(slug) = BotSlug::new(&candidate)
            && !slug_is_taken(bots_root, existing, slug.as_str())
        {
            return Ok(slug);
        }
    }
    Err(io::Error::other("unable to allocate unique bot slug"))
}

/// Allocates a unique per-instance [`BotId`] (`bot-<slug_prefix>-<12 random hex>`) so recreating
/// or deleting a bot never reuses an older bot's identity or inherits stale bindings/state.
fn allocate_unique_id(existing: &[BotConfig], base_slug: &str) -> io::Result<BotId> {
    // Keep prefix <= 40 bytes so `bot-<prefix>-<12hex>` stays <= 57 <= BOT_ID_MAX_BYTES (64).
    let prefix = base_slug
        .get(..base_slug.len().min(40))
        .unwrap_or("bot")
        .trim_end_matches('-');
    let prefix = if prefix.is_empty() { "bot" } else { prefix };
    for _ in 0..32 {
        let suffix = generate_random_hex(6)?;
        let candidate = format!("bot-{prefix}-{suffix}");
        if let Ok(id) = BotId::new(&candidate)
            && !existing.iter().any(|b| b.id == id)
        {
            return Ok(id);
        }
    }
    Err(io::Error::other("unable to allocate unique bot id"))
}

fn generate_random_hex(len_bytes: usize) -> io::Result<String> {
    let mut buf = vec![0u8; len_bytes];
    SystemRandom::new()
        .fill(&mut buf)
        .map_err(|_| io::Error::other("RNG failure"))?;
    Ok(crate::mobile::devices::hex(&buf))
}

fn read_text_bounded(path: &Path) -> io::Result<String> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to read symlink inside bot home",
        ));
    }
    if usize::try_from(meta.len()).unwrap_or(usize::MAX) > MAX_TEXT_FILE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "bot file exceeds maximum size",
        ));
    }
    fs::read_to_string(path)
}

/// Returns the configured [`ActsFor`] policy for messaging connectors (`Telegram`, `Slack`, `Discord`).
#[must_use]
pub(crate) fn connector_acts_for(bot: &BotConfig, source: ExternalSource) -> Option<&ActsFor> {
    match source {
        ExternalSource::Telegram => Some(&bot.connectors.telegram.acts_for),
        ExternalSource::Slack => Some(&bot.connectors.slack.acts_for),
        ExternalSource::Discord => Some(&bot.connectors.discord.acts_for),
        _ => None,
    }
}

fn is_sender_allowed_with_workspace(
    bot: &BotConfig,
    source: ExternalSource,
    workspace_id: Option<&str>,
    sender_id: &str,
    channel_id: &str,
) -> bool {
    if let Some(ActsFor::Member(target)) = connector_acts_for(bot, source) {
        let expected = target.trim();
        return !expected.is_empty() && sender_id == expected;
    }
    if bot.members.iter().any(|m| {
        m.source == source
            && m.id == sender_id
            && match (m.workspace_id.as_deref(), workspace_id) {
                (None, _) => true,
                (Some(expected), Some(actual)) => expected == actual,
                (Some(_), None) => false,
            }
    }) {
        return true;
    }
    match source {
        ExternalSource::Telegram => {
            if bot.connectors.telegram.acts_for == ActsFor::Anyone {
                return true;
            }
            let uid_ok = sender_id
                .parse::<i64>()
                .is_ok_and(|id| bot.connectors.telegram.allowed_user_ids.contains(&id));
            let cid_ok = channel_id
                .parse::<i64>()
                .is_ok_and(|id| bot.connectors.telegram.allowed_chat_ids.contains(&id));
            uid_ok || cid_ok
        }
        ExternalSource::Slack => {
            if bot.connectors.slack.acts_for == ActsFor::Anyone {
                return true;
            }
            bot.connectors
                .slack
                .allowed_user_ids
                .iter()
                .any(|u| u == sender_id)
                || bot
                    .connectors
                    .slack
                    .allowed_channel_ids
                    .iter()
                    .any(|c| c == channel_id)
        }
        ExternalSource::Discord => {
            if bot.connectors.discord.acts_for == ActsFor::Anyone {
                return true;
            }
            bot.connectors
                .discord
                .allowed_user_ids
                .iter()
                .any(|u| u == sender_id)
                || bot
                    .connectors
                    .discord
                    .allowed_channel_ids
                    .iter()
                    .any(|c| c == channel_id)
        }
        ExternalSource::Google
        | ExternalSource::GitHub
        | ExternalSource::Linear
        | ExternalSource::Composio => true,
    }
}

fn validate_mcp_tools(tools: &[BotMcpToolConfig]) -> io::Result<()> {
    for tool in tools {
        let id = tool.id.as_str();
        if id.trim().is_empty() || id.len() > 128 || id.chars().any(|c| c.is_control() || c == '\0')
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "MCP tool id must be 1..=128 non-control characters",
            ));
        }
    }
    Ok(())
}

fn validate_connector_config(connectors: &BotConnectorConfig) -> io::Result<()> {
    for raw in &connectors.github.repos {
        let repo = raw.trim();
        if !crate::bots::trackers::is_valid_github_repo(repo) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid GitHub repository '{raw}' (expected owner/repo)"),
            ));
        }
    }
    Ok(())
}

/// Redacts pairing tokens from [`BotAccessRequest`] records for read-only Observer peers.
#[must_use]
pub fn redact_access_requests_for_observer(reqs: Vec<BotAccessRequest>) -> Vec<BotAccessRequest> {
    reqs.into_iter()
        .map(|mut r| {
            r.token.clear();
            r
        })
        .collect()
}

/// Discovers bots from Orca, `OpenClaw`, Hermes, and `OpenBot` using `krill_proto::bots::external`.
#[must_use]
pub fn discover_external_bots(
    source_filter: Option<ExternalBotSourceApp>,
    custom_path: Option<&Path>,
) -> Vec<ExternalBotCandidate> {
    proto_discover_external_bots(source_filter, custom_path)
}

#[derive(Default)]
struct ExternalManifest {
    id: Option<String>,
    slug: Option<String>,
    description: Option<String>,
    emoji: Option<String>,
    model: Option<String>,
    avatar_color: Option<String>,
    members: Vec<BotMember>,
    skill_projects: Vec<String>,
}

fn read_external_manifest(dir: &Path) -> ExternalManifest {
    let mut out = ExternalManifest::default();
    for file in ["bot.json", "agent.json"] {
        let Ok(raw) = read_text_bounded(&dir.join(file)) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        out.id = val
            .get("id")
            .and_then(serde_json::Value::as_str)
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        out.slug = val
            .get("slug")
            .and_then(serde_json::Value::as_str)
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        out.description = val
            .get("description")
            .and_then(serde_json::Value::as_str)
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        out.emoji = val
            .get("emoji")
            .and_then(serde_json::Value::as_str)
            .map(ToOwned::to_owned);
        out.model = val
            .get("model")
            .and_then(serde_json::Value::as_str)
            .map(ToOwned::to_owned);
        out.avatar_color = val
            .get("avatarColor")
            .or_else(|| val.get("avatar_color"))
            .and_then(serde_json::Value::as_str)
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        if let Some(arr) = val.get("members").and_then(serde_json::Value::as_array) {
            for item in arr {
                if let Ok(member) = serde_json::from_value::<BotMember>(item.clone())
                    && !member.id.trim().is_empty()
                {
                    out.members.push(member);
                }
            }
        }
        if let Some(arr) = val
            .get("skillProjects")
            .or_else(|| val.get("skills"))
            .and_then(serde_json::Value::as_array)
        {
            for item in arr {
                if let Some(skill) = item.as_str()
                    && validate_bot_slug(skill.trim()).is_ok()
                {
                    out.skill_projects.push(skill.trim().to_owned());
                }
            }
        }
        break;
    }
    out
}

fn ensure_bot_subdirs_safe(home: &Path) -> io::Result<()> {
    ensure_no_symlink_path(home)?;
    ensure_no_symlink_path(&home.join("memory"))?;
    ensure_no_symlink_path(&home.join("skills"))?;
    ensure_no_symlink_path(&home.join("SOUL.md"))?;
    ensure_no_symlink_path(&home.join("MEMORY.md"))?;
    ensure_no_symlink_path(&home.join(AVATAR_FILE))?;
    ensure_no_symlink_path(&home.join(EVENTS_FILE))?;
    Ok(())
}

fn write_bot_events_sidecar(home: &Path, events: &[BotEventRuleConfig]) -> io::Result<()> {
    ensure_no_symlink_path(home)?;
    let path = home.join(EVENTS_FILE);
    ensure_no_symlink_path(&path)?;
    let mut bytes = serde_json::to_vec_pretty(events)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    bytes.push(b'\n');
    write_atomic_0600(&path, &bytes)
}

fn normalize_skill_list(raw: &[String]) -> io::Result<Vec<String>> {
    let mut out = Vec::new();
    for s in raw {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            continue;
        }
        validate_bot_slug(trimmed)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err.to_string()))?;
        if !out.iter().any(|existing: &String| existing == trimmed) {
            out.push(trimmed.to_owned());
        }
    }
    Ok(out)
}

fn validate_events(events: &[BotEventRuleConfig]) -> io::Result<()> {
    for ev in events {
        if ev.id.trim().is_empty()
            || ev.source.trim().is_empty()
            || ev.event.trim().is_empty()
            || ev.prompt.trim().is_empty()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "bot event rule requires id, source, event, and prompt",
            ));
        }
    }
    Ok(())
}

fn generate_pairing_code(len: usize) -> io::Result<String> {
    let mut buf = vec![0u8; len];
    SystemRandom::new()
        .fill(&mut buf)
        .map_err(|_| io::Error::other("RNG failure"))?;
    let mut code = String::with_capacity(len);
    for b in buf {
        let idx = usize::from(b) % PAIRING_CODE_CHARS.len();
        if let Some(&ch) = PAIRING_CODE_CHARS.get(idx) {
            code.push(char::from(ch));
        }
    }
    Ok(code)
}

fn current_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn copy_external_skill_projects(
    src_root: &Path,
    skill_projects: &[String],
    dst_skills: &Path,
) -> io::Result<()> {
    for name in skill_projects {
        if validate_bot_slug(name).is_err() {
            continue;
        }
        let candidate_dir = src_root.join(name);
        let candidate_md = candidate_dir.join("SKILL.md");
        if fs::symlink_metadata(&candidate_dir)
            .is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
            && let Ok(text) = read_text_bounded(&candidate_md)
        {
            let skill_dst_dir = dst_skills.join(name);
            ensure_no_symlink_path(&skill_dst_dir)?;
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&skill_dst_dir)?;
            let dst_file = skill_dst_dir.join("SKILL.md");
            ensure_no_symlink_path(&dst_file)?;
            write_atomic_0600(&dst_file, text.as_bytes())?;
        }
    }
    Ok(())
}

fn read_external_soul(dir: &Path, fallback_name: &str) -> String {
    for candidate in ["SOUL.md", "IDENTITY.md", "SYSTEM.md"] {
        if let Ok(text) = read_text_bounded(&dir.join(candidate))
            && !text.trim().is_empty()
        {
            return text;
        }
    }
    krill_proto::bots::starter_soul(fallback_name)
}

fn read_external_memory(dir: &Path) -> Option<String> {
    for candidate in ["MEMORY.md", "memory.md"] {
        if let Ok(text) = read_text_bounded(&dir.join(candidate))
            && !text.trim().is_empty()
        {
            return Some(text);
        }
    }
    None
}

fn copy_external_markdown_dir(src: &Path, dst: &Path) -> io::Result<()> {
    if !src.is_dir() {
        return Ok(());
    }
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dst)?;
    let Ok(entries) = fs::read_dir(src) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && !m.file_type().is_symlink())
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
            && let Some(name) = path.file_name()
            && let Ok(text) = read_text_bounded(&path)
        {
            write_atomic_0600(&dst.join(name), text.as_bytes())?;
        }
    }
    Ok(())
}

fn copy_external_skills_dir(src: &Path, dst: &Path) -> io::Result<()> {
    if !src.is_dir() {
        return Ok(());
    }
    let Ok(entries) = fs::read_dir(src) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
            && let Some(skill_name) = path.file_name().and_then(|n| n.to_str())
            && validate_bot_slug(skill_name).is_ok()
        {
            let skill_md = path.join("SKILL.md");
            if let Ok(text) = read_text_bounded(&skill_md) {
                write_atomic_0600(&dst.join(skill_name).join("SKILL.md"), text.as_bytes())?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "krilld-bot-store-{label}-{}-{n}",
            std::process::id()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_bot_without_a_picture_gets_an_orca_mascot() {
        let root = temp_dir("mascot");
        let store = BotStore::new(root.clone());
        let created = store
            .create_bot(
                CreateBotParams {
                    name: "Shop".to_owned(),
                    agent_id: "claude".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap();
        let mascot = created.avatar.clone().unwrap();
        assert!(krill_proto::bots::catalog::PICKABLE_MASCOTS.contains(&mascot.as_str()));
        // A bot saved bare (before this) reads with a stable mascot of its own.
        let index = root.join(BOTS_INDEX_FILE);
        let raw = fs::read_to_string(&index).unwrap();
        fs::write(&index, raw.replace(&format!("\"{mascot}\""), "null")).unwrap();
        let listed = store.list_bots().unwrap();
        assert_eq!(
            listed[0].avatar.as_deref(),
            Some(default_mascot(created.id.as_str()))
        );
    }

    #[test]
    fn settings_extras_persist_per_bot_and_members_only_leave() {
        let root = temp_dir("extras");
        let store = BotStore::new(root.clone());
        let bot = store
            .create_bot(
                CreateBotParams {
                    name: "Helper".to_owned(),
                    agent_id: "claude".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap();
        assert_eq!(
            store.settings_extras(&bot.id).unwrap(),
            BotSettingsExtras::default()
        );
        let after = store
            .update_settings_extras(&bot.id, Some(BotItemsStale::Never), None, None)
            .unwrap();
        let after = store
            .update_settings_extras(&bot.id, None, Some(LookAroundEvery::Mornings), None)
            .unwrap_or(after);
        assert_eq!(
            after.items_stale,
            BotItemsStale::Never,
            "a later edit keeps it"
        );
        assert_eq!(after.look_around_every, LookAroundEvery::Mornings);
        assert_eq!(store.settings_extras(&bot.id).unwrap(), after);
        let ghost = BotId::new("ghost").unwrap();
        assert!(
            store
                .update_settings_extras(&ghost, None, None, None)
                .is_err()
        );

        let person = BotMember {
            id: "U1".to_owned(),
            name: "Ana".to_owned(),
            source: ExternalSource::Slack,
            workspace_id: None,
        };
        let mut bots: Vec<BotConfig> = store.read_json_or_default(BOTS_INDEX_FILE).unwrap();
        bots[0].members.push(person.clone());
        store.write_json(BOTS_INDEX_FILE, &bots).unwrap();
        let updated = store.remove_member(&bot.id, &person, 2_000).unwrap();
        assert!(updated.members.is_empty());
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_bot_proposes_bots_and_the_owner_answers_each_once() {
        let store = BotStore::new(temp_dir("offers"));
        let params = |name: &str| CreateBotParams {
            name: name.to_owned(),
            agent_id: "claude".to_owned(),
            description: String::new(),
            emoji: None,
            avatar: None,
            model: None,
            effort: None,
            permission_mode: None,
            workspace: None,
            template_id: None,
            initial_soul: None,
            can_orchestrate_bots: None,
        };
        let shop = store.create_bot(params("Shop"), 1_000).unwrap();
        // An existing name is refused, so no card offers a duplicate.
        let taken = store.offer_bot(&shop.id, Some(7), "shop", "again", 2_000);
        assert_eq!(taken.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        let offer = store
            .offer_bot(
                &shop.id,
                Some(7),
                " Ledger ",
                "Keeps the spend sheet.",
                3_000,
            )
            .unwrap();
        assert_eq!((offer.name.as_str(), offer.session_id), ("Ledger", Some(7)));
        // FLOW-15: no empty purpose and no second pending card for the same name.
        assert!(
            store
                .offer_bot(&shop.id, Some(7), "Other", " ", 3_100)
                .is_err()
        );
        let dup = store.offer_bot(&shop.id, Some(7), "ledger", "Again", 3_200);
        assert_eq!(dup.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        // FLOW-11: the card follows its chat when the session is rebound.
        assert_eq!(store.rebind_offer_session(7, 8).unwrap(), 1);
        let offer = BotOffer {
            session_id: Some(8),
            ..offer
        };
        let listed = store.list_bot_offers(&shop.id).unwrap();
        assert_eq!(listed, vec![offer.clone()]);
        let ledger = store.create_bot(params("Ledger"), 4_000).unwrap();
        store
            .resolve_bot_offer(&offer.offer_id, Some(ledger.id.clone()))
            .unwrap();
        let answered = &store.list_bot_offers(&shop.id).unwrap()[0];
        assert_eq!(answered.created.as_ref(), Some(&ledger.id));
        assert!(!answered.dismissed);
        // FLOW-15: an answered card cannot be answered again.
        assert!(store.resolve_bot_offer(&offer.offer_id, None).is_err());
        assert!(store.list_bot_offers(&ledger.id).unwrap().is_empty());
        assert!(store.resolve_bot_offer("missing", None).is_err());
    }

    #[test]
    fn bot_crud_memory_guard_links_access_groups_and_zip_roundtrip() {
        let root = temp_dir("full");
        let store = BotStore::new(root.clone());

        let created = store
            .create_bot(
                CreateBotParams {
                    name: "PR Reviewer".to_owned(),
                    agent_id: "claude".to_owned(),
                    description: String::new(),
                    emoji: Some("R".to_owned()),
                    avatar: None,
                    model: Some("claude-sonnet-4-5".to_owned()),
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: Some("pr-review".to_owned()),
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap();
        assert_eq!(created.slug.as_str(), "pr-reviewer");
        assert!(created.skills.contains(&"pr-review-checklist".to_owned()));

        // Memory append, deletion guard block, and explicit forget.
        let mem = store
            .append_memory_fact_line(
                &created.id,
                "Repo is craftowen/krill",
                Some("2026-11-20"),
                None,
            )
            .unwrap();
        assert!(mem.contains("Repo is craftowen/krill"));
        let err = store
            .update_memory(&created.id, "# Memory\n\n- 2026-11-20 Unrelated\n", false)
            .unwrap_err();
        assert!(matches!(err, MemoryUpdateError::DeletionBlocked(_)));
        let (after_forget, removed) = store
            .forget_memory_fact(&created.id, "Repo is craftowen/krill", "owner")
            .unwrap();
        assert_eq!(removed, 1);
        assert!(!after_forget.contains("Repo is craftowen/krill"));

        // Access request & approval adds member.
        let decision = store
            .check_or_request_access(
                &created.id,
                ExternalSource::Telegram,
                "999",
                "Alice",
                "chat-1",
                2_000,
            )
            .unwrap();
        let token = match decision {
            AccessDecision::Pending(req) => Some(req.token),
            _ => None,
        }
        .unwrap();
        let decided = store.decide_access_request(&token, true, 2_500).unwrap();
        assert_eq!(decided.status, BotAccessRequestStatus::Approved);
        assert_eq!(
            store
                .check_or_request_access(
                    &created.id,
                    ExternalSource::Telegram,
                    "999",
                    "Alice",
                    "chat-1",
                    3_000
                )
                .unwrap(),
            AccessDecision::Allowed
        );

        // Groups & Links.
        let group = store
            .create_group(
                "Engineering",
                vec![created.id.clone()],
                "Core review team".to_owned(),
                3_500,
            )
            .unwrap();
        assert_eq!(store.list_groups().unwrap().len(), 1);
        assert_eq!(store.find_group("Engineering").unwrap(), Some(group));

        let link = store
            .lookup_or_create_link(
                &created.id,
                ExternalSource::Slack,
                Some("T1"),
                "C1",
                Some("123.456"),
                ActsFor::Owner,
                4_000,
            )
            .unwrap();
        store
            .bind_link_session(&link.id, SessionId(7), 4_100)
            .unwrap();
        assert_eq!(
            store.get_link(&link.id).unwrap().and_then(|l| l.session_id),
            Some(SessionId(7))
        );

        // Zip export & import.
        let (filename, zip_bytes) = store
            .export_bot_zip(
                &created.id,
                BotPackageExportOptions {
                    include_memory: true,
                    include_avatar: true,
                },
            )
            .unwrap();
        assert_eq!(filename, "pr-reviewer.zip");
        let imported = store
            .import_bot_zip(&zip_bytes, Some("PR Reviewer Copy"), None, 5_000)
            .unwrap();
        assert_eq!(imported.slug.as_str(), "pr-reviewer-copy");

        // Delete bot.
        store.delete_bot(&created.id, true).unwrap();
        assert!(store.get_bot(&created.id).unwrap().is_none());
        assert!(!root.join("pr-reviewer").exists());

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn external_bot_migration_is_idempotent() {
        let root = temp_dir("migrate");
        let external = temp_dir("orca-src");
        let orca_bot = external.join("release-captain");
        fs::create_dir_all(orca_bot.join("memory")).unwrap();
        fs::write(
            orca_bot.join("bot.json"),
            r#"{"name":"Release Captain","agent":"codex","description":"Ships releases"}"#,
        )
        .unwrap();
        fs::write(
            orca_bot.join("SOUL.md"),
            "# Release Captain\n\nShips every release cleanly.\n",
        )
        .unwrap();
        fs::write(
            orca_bot.join("MEMORY.md"),
            "# Memory\n\n- 2026-11-10 Always tag releases.\n",
        )
        .unwrap();

        let store = BotStore::new(root.clone());
        let (cands_dry, imp_dry) = store
            .import_external_bots(
                Some(ExternalBotSourceApp::Orca),
                Some(&external),
                true,
                1_000,
            )
            .unwrap();
        assert_eq!(cands_dry.len(), 1);
        assert!(imp_dry.is_empty());

        let (cands1, imp1) = store
            .import_external_bots(
                Some(ExternalBotSourceApp::Orca),
                Some(&external),
                false,
                2_000,
            )
            .unwrap();
        assert_eq!(cands1.len(), 1);
        assert_eq!(imp1.len(), 1);
        assert_eq!(imp1.first().map(|b| b.agent_id.as_str()), Some("codex"));

        // Second run must be idempotent (0 newly imported).
        let (cands2, imp2) = store
            .import_external_bots(
                Some(ExternalBotSourceApp::Orca),
                Some(&external),
                false,
                3_000,
            )
            .unwrap();
        assert_eq!(cands2.len(), 1);
        assert!(imp2.is_empty());

        fs::remove_dir_all(&root).ok();
        fs::remove_dir_all(&external).ok();
    }

    #[test]
    fn v2_create_extras_avatars_pairing_and_default_trackers() {
        let root = temp_dir("v2-extras");
        let store = BotStore::new(root.clone());

        let created = store
            .create_bot_v2(
                CreateBotV2Params {
                    base: CreateBotParams {
                        name: "Triage Bot".to_owned(),
                        agent_id: "claude".to_owned(),
                        description: String::new(),
                        emoji: None,
                        avatar: None,
                        model: None,
                        effort: None,
                        permission_mode: None,
                        workspace: None,
                        template_id: None,
                        initial_soul: None,
                        can_orchestrate_bots: None,
                    },
                    slug: Some(BotSlug::new("custom-triage").unwrap()),
                    avatar_color: Some("#3366ff".to_owned()),
                    skills: vec!["pr-review-checklist".to_owned()],
                    events: vec![BotEventRuleConfig {
                        id: "pr-opened".to_owned(),
                        source: "github".to_owned(),
                        event: "pull_request.opened".to_owned(),
                        prompt: "Review the PR".to_owned(),
                        enabled: true,
                    }],
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap();
        assert_eq!(created.slug.as_str(), "custom-triage");
        assert_eq!(created.avatar_color.as_deref(), Some("#3366ff"));
        assert!(
            store
                .bot_home(&created)
                .join("skills/pr-review-checklist/SKILL.md")
                .is_file()
        );
        assert_eq!(store.get_events(&created.id).unwrap().len(), 1);

        // Reject duplicate explicit slug.
        assert!(
            store
                .create_bot_v2(
                    CreateBotV2Params {
                        base: CreateBotParams {
                            name: "Another".to_owned(),
                            agent_id: "claude".to_owned(),
                            description: String::new(),
                            emoji: None,
                            avatar: None,
                            model: None,
                            effort: None,
                            permission_mode: None,
                            workspace: None,
                            template_id: None,
                            initial_soul: None,
                            can_orchestrate_bots: None,
                        },
                        slug: Some(BotSlug::new("custom-triage").unwrap()),
                        avatar_color: None,
                        skills: Vec::new(),
                        events: Vec::new(),
                        can_orchestrate_bots: None,
                    },
                    1_100,
                )
                .is_err()
        );

        // Upload & get PNG avatar (minimal valid 1x1 PNG).
        let png = build_minimal_test_png();
        let saved_avatar = store.upload_avatar(&created.id, &png, 1_200).unwrap();
        assert_eq!(saved_avatar.mime, "image/png");
        let loaded_avatar = store.get_avatar(&created.id).unwrap();
        assert_eq!(loaded_avatar.png_bytes, saved_avatar.png_bytes);

        // Pairing code redemption approves sender with workspace_id.
        let decision = store
            .check_or_request_access_with_workspace(
                &created.id,
                ExternalSource::Slack,
                Some("T_WS_1"),
                "U99",
                "Eve",
                "D1",
                2_000,
            )
            .unwrap();
        let token = match decision {
            AccessDecision::Pending(r) => r.token,
            _ => panic!("expected pending"),
        };
        let pairing_code = store.pairing_code_for_token(&token).unwrap().unwrap();
        let approved = store.redeem_pairing_code(&pairing_code, 2_100).unwrap();
        assert_eq!(approved.status, BotAccessRequestStatus::Approved);
        assert_eq!(
            store
                .check_or_request_access_with_workspace(
                    &created.id,
                    ExternalSource::Slack,
                    Some("T_WS_1"),
                    "U99",
                    "Eve",
                    "D1",
                    2_200,
                )
                .unwrap(),
            AccessDecision::Allowed
        );

        // Default tracker bots.
        let defaults = store
            .set_default_tracker_bot(ExternalSource::GitHub, Some(created.id.clone()))
            .unwrap();
        assert_eq!(defaults.github, Some(created.id.clone()));

        fs::remove_dir_all(&root).ok();
    }

    fn build_minimal_test_png() -> Vec<u8> {
        let mut png = Vec::from(&[137u8, 80, 78, 71, 13, 10, 26, 10][..]);
        let ihdr_data = [0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0];
        push_png_chunk(&mut png, *b"IHDR", &ihdr_data);
        push_png_chunk(
            &mut png,
            *b"IDAT",
            &[0x78, 0x9c, 0x63, 0x60, 0x00, 0x00, 0x00, 0x02, 0x00, 0x01],
        );
        push_png_chunk(&mut png, *b"IEND", &[]);
        png
    }

    fn push_png_chunk(out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
        out.extend_from_slice(&u32::try_from(data.len()).unwrap().to_be_bytes());
        out.extend_from_slice(&kind);
        out.extend_from_slice(data);
        let mut crc_buf = Vec::with_capacity(4 + data.len());
        crc_buf.extend_from_slice(&kind);
        crc_buf.extend_from_slice(data);
        let crc = krill_proto::bots::crc32(&crc_buf);
        out.extend_from_slice(&crc.to_be_bytes());
    }

    #[test]
    fn canonicalizes_antigravity_agent_alias_on_create_update_and_import() {
        let root = std::env::temp_dir().join(format!("krilld-agy-canon-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        fs::create_dir_all(&root).unwrap();
        let store = BotStore::new(root.clone());

        let created = store
            .create_bot(
                CreateBotParams {
                    name: "Agy Alias".to_owned(),
                    agent_id: "Antigravity".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: Some("xhigh".to_owned()),
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap();
        assert_eq!(created.agent_id, "agy");
        assert_eq!(created.effort.as_deref(), Some("xhigh"));

        let updated = store
            .update_bot(
                UpdateBotParams {
                    bot_id: created.id.clone(),
                    name: None,
                    description: None,
                    emoji: FieldPatch::Unchanged,
                    avatar: FieldPatch::Unchanged,
                    agent_id: Some("antigravity".to_owned()),
                    model: FieldPatch::Unchanged,
                    effort: FieldPatch::Unchanged,
                    permission_mode: None,
                    workspace: FieldPatch::Unchanged,
                    paused: None,
                    first_run_completed: None,
                    notifications: None,
                    schedules: None,
                    look_around: None,
                    memory_tidy: None,
                    mcp_tools: None,
                    can_orchestrate_bots: None,
                },
                2_000,
            )
            .unwrap();
        assert_eq!(updated.agent_id, "agy");

        let (_, zip) = store
            .export_bot_zip(&created.id, BotPackageExportOptions::default())
            .unwrap();
        let imported = store
            .import_bot_zip_v2(
                &zip,
                Some("agy-alias-copy"),
                Some("Agy Alias Copy"),
                Some("antigravity"),
                3_000,
            )
            .unwrap();
        assert_eq!(imported.agent_id, "agy");

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn remove_member_revokes_approved_access_and_create_group_avoids_id_collision() {
        let root = std::env::temp_dir().join(format!("krilld-d03-d16-d31-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        fs::create_dir_all(&root).unwrap();
        let store = BotStore::new(root.clone());

        // S-02: unknown agent rejected.
        let bad = store.create_bot(
            CreateBotParams {
                name: "Bad".to_owned(),
                agent_id: "nonexistent-agent".to_owned(),
                description: String::new(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            },
            1_000,
        );
        assert!(bad.is_err());

        let bot = store
            .create_bot(
                CreateBotParams {
                    name: "Gate Bot".to_owned(),
                    agent_id: "claude".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: Some("claude-sonnet-4".to_owned()),
                    effort: Some("high".to_owned()),
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap();

        // D-03: approve access -> allowed -> remove_member -> no longer allowed.
        let pending = store
            .check_or_request_access_with_workspace(
                &bot.id,
                ExternalSource::Slack,
                Some("T1"),
                "U42",
                "Alice",
                "C1",
                1_100,
            )
            .unwrap();
        let AccessDecision::Pending(req) = pending else {
            panic!("expected pending");
        };
        store
            .decide_access_request(&req.token, true, 1_200)
            .unwrap();
        assert_eq!(
            store
                .check_or_request_access_with_workspace(
                    &bot.id,
                    ExternalSource::Slack,
                    Some("T1"),
                    "U42",
                    "Alice",
                    "C1",
                    1_300,
                )
                .unwrap(),
            AccessDecision::Allowed
        );
        let member = BotMember {
            id: "U42".to_owned(),
            name: "Alice".to_owned(),
            source: ExternalSource::Slack,
            workspace_id: Some("T1".to_owned()),
        };
        store.remove_member(&bot.id, &member, 1_400).unwrap();
        let after_remove = store
            .check_or_request_access_with_workspace(
                &bot.id,
                ExternalSource::Slack,
                Some("T1"),
                "U42",
                "Alice",
                "C1",
                1_500,
            )
            .unwrap();
        assert!(
            matches!(after_remove, AccessDecision::Pending(_)),
            "removed member must NOT remain Allowed via stale Approved record: {after_remove:?}"
        );

        // D-16: create_group produces distinct IDs even with identical names/timestamps.
        let g1 = store
            .create_group("Team", vec![bot.id.clone()], String::new(), 2_000)
            .unwrap();
        let g2 = store
            .create_group("Team", vec![bot.id.clone()], String::new(), 2_000)
            .unwrap();
        assert_ne!(g1.id, g2.id);

        // D-31: import_bot_zip_v2 overriding provider clears old provider's model & effort.
        let (_, zip) = store
            .export_bot_zip(&bot.id, BotPackageExportOptions::default())
            .unwrap();
        let imported = store
            .import_bot_zip_v2(
                &zip,
                Some("codex-copy"),
                Some("Codex Copy"),
                Some("codex"),
                3_000,
            )
            .unwrap();
        assert_eq!(imported.agent_id, "codex");
        assert_eq!(imported.model, None);
        assert_eq!(imported.effort, None);

        // R2M-04: unbind_session_links clears ONLY links matching the taken-over session_id.
        let l1 = store
            .lookup_or_create_link(
                &bot.id,
                ExternalSource::Telegram,
                None,
                "c-1",
                None,
                ActsFor::Owner,
                4_000,
            )
            .unwrap();
        let l2 = store
            .lookup_or_create_link(
                &bot.id,
                ExternalSource::Telegram,
                None,
                "c-2",
                None,
                ActsFor::Owner,
                4_000,
            )
            .unwrap();
        store
            .bind_link_session(&l1.id, SessionId(401), 4_010)
            .unwrap();
        store
            .bind_link_session(&l2.id, SessionId(402), 4_010)
            .unwrap();
        assert_eq!(
            store.unbind_session_links(SessionId(401), 4_020).unwrap(),
            1
        );
        assert_eq!(store.get_link(&l1.id).unwrap().unwrap().session_id, None);
        assert_eq!(
            store.get_link(&l2.id).unwrap().unwrap().session_id,
            Some(SessionId(402))
        );

        // R2M-14 / R2P-03: upload_avatar uses MAX_AVATAR_PNG_BYTES constant (rejects MAX+1).
        let oversized = vec![0x89_u8; MAX_AVATAR_PNG_BYTES + 1];
        assert_eq!(
            store
                .upload_avatar(&bot.id, &oversized, 4_030)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );

        // R2M-22: concurrent undo_memory_entry + edit_memory_fact serialized by BotStore::io_lock.
        store
            .update_memory(
                &bot.id,
                "# Memory\n\n- 2026-11-24: fact alpha\n- 2026-11-24: fact beta\n",
                true,
            )
            .unwrap();
        store
            .edit_memory_fact(&bot.id, "fact alpha", "fact alpha v2", "owner", 4_100)
            .unwrap();
        let hist = store.get_memory_history(&bot.id, Some(10)).unwrap();
        let edit_entry_id = hist
            .iter()
            .find(|h| h.action == "edit_fact")
            .unwrap()
            .entry_id
            .clone();
        let store_arc = std::sync::Arc::new(store);
        let s1 = std::sync::Arc::clone(&store_arc);
        let s2 = std::sync::Arc::clone(&store_arc);
        let b1 = bot.id.clone();
        let b2 = bot.id.clone();
        let e1 = edit_entry_id.clone();
        let e2 = edit_entry_id;
        let t1 = std::thread::spawn(move || s1.undo_memory_entry(&b1, &e1, "owner", 4_200));
        let t2 = std::thread::spawn(move || s2.undo_memory_entry(&b2, &e2, "owner", 4_201));
        let r1 = t1.join().unwrap();
        let r2 = t2.join().unwrap();
        let ok_count = usize::from(r1.is_ok()) + usize::from(r2.is_ok());
        assert_eq!(
            ok_count, 1,
            "exactly one concurrent undo_memory_entry must succeed"
        );

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn korean_bot_recreation_never_reuses_deleted_id_or_kept_home_folder() {
        let root = temp_dir("korean-recreate");
        let store = BotStore::new(root.clone());
        let mk = |name: &str| CreateBotParams {
            name: name.to_owned(),
            agent_id: "agy".to_owned(),
            description: String::new(),
            emoji: None,
            avatar: None,
            model: None,
            effort: None,
            permission_mode: None,
            workspace: None,
            template_id: None,
            initial_soul: None,
            can_orchestrate_bots: None,
        };

        let first = store.create_bot(mk("쇼핑봇"), 1_000).unwrap();
        let old_research = store.create_bot(mk("리서치봇"), 2_000).unwrap();
        assert_eq!(first.slug.as_str(), "bot");
        assert_eq!(old_research.slug.as_str(), "bot-2");
        assert_ne!(first.id, old_research.id);
        store
            .set_soul(&old_research.id, "# 리서치봇\n\n이전 봇 영혼\n", 2_500)
            .unwrap();
        store
            .append_memory_fact_line(&old_research.id, "이전 봇 기억", Some("2026-11-22"), None)
            .unwrap();

        // Sidebar "Delete bot" keeps the home folder on disk (`delete_home = false`).
        store.delete_bot(&old_research.id, false).unwrap();
        assert!(root.join(old_research.slug.as_str()).is_dir());

        // Creating a new Korean-named bot must NOT reuse `bot-2` or `old_research.id`,
        // and must NOT inherit the deleted bot's SOUL.md or MEMORY.md.
        let recreated = store.create_bot(mk("크릴 에러 수정봇"), 3_000).unwrap();
        assert_ne!(recreated.id, old_research.id);
        assert_ne!(recreated.slug, old_research.slug);
        assert_eq!(recreated.slug.as_str(), "bot-3");
        let new_soul = store.get_soul(&recreated.id).unwrap();
        assert!(
            new_soul.contains("크릴 에러 수정봇") && !new_soul.contains("리서치봇"),
            "new bot must start with clean SOUL.md, got: {new_soul}"
        );
        let new_mem = store.get_memory(&recreated.id).unwrap();
        assert!(
            !new_mem.contains("이전 봇 기억"),
            "new bot must not inherit deleted bot memory, got: {new_mem}"
        );
        // Kept folder of the deleted bot remains untouched on disk.
        let kept_soul = fs::read_to_string(root.join("bot-2").join("SOUL.md")).unwrap();
        assert!(kept_soul.contains("이전 봇 영혼"));

        // Explicit slug matching a kept folder on disk is also rejected.
        let explicit_err = store
            .create_bot_v2(
                CreateBotV2Params {
                    base: mk("충돌 테스트"),
                    slug: Some(BotSlug::new("bot-2").unwrap()),
                    avatar_color: None,
                    skills: Vec::new(),
                    events: Vec::new(),
                    can_orchestrate_bots: None,
                },
                3_500,
            )
            .unwrap_err();
        assert_eq!(explicit_err.kind(), io::ErrorKind::AlreadyExists);

        // Even when `delete_home = true` removes the folder, recreating a bot gets a brand-new BotId.
        store.delete_bot(&recreated.id, true).unwrap();
        assert!(!root.join("bot-3").exists());
        let after_full_delete = store.create_bot(mk("새 한글 봇"), 4_000).unwrap();
        assert_ne!(after_full_delete.id, recreated.id);
        assert_ne!(after_full_delete.id, old_research.id);

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn store_stamp_cache_hits_and_invalidates_on_internal_and_external_writes() {
        let root = std::env::temp_dir().join(format!(
            "krill-bot-store-cache-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let store = BotStore::new(root.clone());
        let bot = store
            .create_bot(
                CreateBotParams {
                    name: "Cache Bot".to_owned(),
                    agent_id: "agy".to_owned(),
                    description: "v1".to_owned(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap();

        // Repeated reads hit the stamp-validated cache and stay accurate.
        assert_eq!(store.list_bots().unwrap().len(), 1);
        assert_eq!(store.list_bots().unwrap()[0].description, "v1");

        // Internal update invalidates cache immediately.
        store
            .update_bot(
                UpdateBotParams {
                    bot_id: bot.id.clone(),
                    name: None,
                    agent_id: None,
                    description: Some("v2".to_owned()),
                    emoji: FieldPatch::Unchanged,
                    avatar: FieldPatch::Unchanged,
                    model: FieldPatch::Unchanged,
                    effort: FieldPatch::Unchanged,
                    permission_mode: None,
                    paused: None,
                    workspace: FieldPatch::Unchanged,
                    look_around: None,
                    memory_tidy: None,
                    first_run_completed: None,
                    notifications: None,
                    schedules: None,
                    mcp_tools: None,
                    can_orchestrate_bots: None,
                },
                2_000,
            )
            .unwrap();
        assert_eq!(store.list_bots().unwrap()[0].description, "v2");

        // External on-disk modification (different content/length/mtime) also invalidates cache.
        let bots_path = root.join("bots.json");
        let mut on_disk: Vec<BotConfig> =
            serde_json::from_str(&fs::read_to_string(&bots_path).unwrap()).unwrap();
        on_disk[0].description = "v3-external-edit-longer".to_owned();
        fs::write(&bots_path, serde_json::to_vec_pretty(&on_disk).unwrap()).unwrap();
        assert_eq!(
            store.list_bots().unwrap()[0].description,
            "v3-external-edit-longer"
        );

        // Avatar upload/read/overwrite cache consistency.
        let make_png = |rgba: [u8; 4]| {
            let mut out = Vec::new();
            let img = image::RgbaImage::from_pixel(2, 2, image::Rgba(rgba));
            img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
                .unwrap();
            out
        };
        let png_a = make_png([255, 0, 0, 255]);
        let png_b = make_png([0, 128, 255, 255]);
        store.upload_avatar(&bot.id, &png_a, 2_100).unwrap();
        let read_a1 = store.get_avatar(&bot.id).unwrap().png_bytes;
        let read_a2 = store.get_avatar(&bot.id).unwrap().png_bytes;
        assert_eq!(read_a1, read_a2);
        assert!(!read_a1.is_empty());
        store.upload_avatar(&bot.id, &png_b, 2_200).unwrap();
        let read_b = store.get_avatar(&bot.id).unwrap().png_bytes;
        assert_ne!(read_a1, read_b);

        // load_all_suggestions returns the single-read map cleanly.
        assert!(store.load_all_suggestions().unwrap().is_empty());

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn read_only_bot_store_methods_do_not_recreate_deleted_home_or_rewrite_metadata() {
        let root = std::env::temp_dir().join(format!("krill-core23-ro-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let store = BotStore::new(root.clone());
        let bot = store
            .create_bot(
                CreateBotParams {
                    name: "ReadOnlyBot".to_owned(),
                    agent_id: "claude".to_owned(),
                    description: "v1".to_owned(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap();
        let home = store.bot_home(&bot);
        assert!(home.is_dir());

        // Remove the bot home directory to simulate a concurrent DeleteBot / missing home.
        fs::remove_dir_all(&home).unwrap();
        assert!(!home.exists());

        // get_memory and get_soul must NOT recreate the deleted home directory on disk.
        let _ = store.get_memory(&bot.id).unwrap();
        let _ = store.get_soul(&bot.id).unwrap();
        assert!(
            !home.exists(),
            "read-only get_memory/get_soul must NOT recreate bot home via init_bot_home"
        );

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn recreate_korean_template_bot_with_kept_folder_disambiguates_and_long_import_name_errors() {
        let root = std::env::temp_dir().join(format!("krill-store-v040-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let store = BotStore::new(root.clone());

        let tpl = &krill_proto::bots::BUILTIN_BOT_TEMPLATES[0];
        let tpl_slug = bot_slug_from_name(tpl.name);

        // 1. Create a Korean-named template bot with explicit ASCII template slug, then delete
        //    with `delete_home: false` (orphan folder stays on disk).
        let first = store
            .create_bot_v2(
                CreateBotV2Params {
                    base: CreateBotParams {
                        name: "버그 조사".to_owned(),
                        description: String::new(),
                        agent_id: "claude".to_owned(),
                        emoji: None,
                        avatar: None,
                        model: None,
                        effort: None,
                        permission_mode: None,
                        workspace: None,
                        template_id: Some(tpl.id.to_owned()),
                        initial_soul: None,
                        can_orchestrate_bots: None,
                    },
                    slug: Some(tpl_slug.clone()),
                    avatar_color: None,
                    skills: Vec::new(),
                    events: Vec::new(),
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap();
        assert_eq!(first.slug, tpl_slug);
        store.delete_bot(&first.id, false).unwrap();
        assert!(store.bot_home(&first).is_dir());

        // BOT-12: Recreating with the same template slug must disambiguate to `<slug>-2` instead of AlreadyExists.
        let second = store
            .create_bot_v2(
                CreateBotV2Params {
                    base: CreateBotParams {
                        name: "버그 조사".to_owned(),
                        description: String::new(),
                        agent_id: "claude".to_owned(),
                        emoji: None,
                        avatar: None,
                        model: None,
                        effort: None,
                        permission_mode: None,
                        workspace: None,
                        template_id: Some(tpl.id.to_owned()),
                        initial_soul: None,
                        can_orchestrate_bots: None,
                    },
                    slug: Some(tpl_slug.clone()),
                    avatar_color: None,
                    skills: Vec::new(),
                    events: Vec::new(),
                    can_orchestrate_bots: None,
                },
                2_000,
            )
            .unwrap();
        assert_eq!(second.slug.as_str(), format!("{}-2", tpl_slug.as_str()));

        // BOT-24: import_external_bot_copy must return InvalidInput when explicit name > 64 bytes.
        let src_dir = root.join("external-src");
        fs::create_dir_all(&src_dir).unwrap();
        fs::write(src_dir.join("SOUL.md"), "# Soul\n").unwrap();
        let too_long = "a".repeat(80);
        let err = store
            .import_external_bot_copy(
                Some(ExternalBotSourceApp::OpenClaw),
                &src_dir.to_string_lossy(),
                CreateBotV2Params {
                    base: CreateBotParams {
                        name: too_long,
                        description: String::new(),
                        agent_id: "claude".to_owned(),
                        emoji: None,
                        avatar: None,
                        model: None,
                        effort: None,
                        permission_mode: None,
                        workspace: None,
                        template_id: None,
                        initial_soul: None,
                        can_orchestrate_bots: None,
                    },
                    slug: None,
                    avatar_color: None,
                    skills: Vec::new(),
                    events: Vec::new(),
                    can_orchestrate_bots: None,
                },
                3_000,
            )
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn access_requests_and_members_are_scoped_independently_per_workspace() {
        let root =
            std::env::temp_dir().join(format!("krill-store-daemon20-ws-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let store = BotStore::new(root.clone());

        let bot = store
            .create_bot(
                CreateBotParams {
                    name: "MultiGuild Bot".to_owned(),
                    agent_id: "claude".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap();

        // Request and approve user U1 in Guild A.
        let AccessDecision::Pending(req_a) = store
            .check_or_request_access_with_workspace(
                &bot.id,
                ExternalSource::Discord,
                Some("GUILD_A"),
                "U1",
                "Alice",
                "CH_A",
                1_100,
            )
            .unwrap()
        else {
            panic!("expected pending in Guild A");
        };
        store
            .decide_access_request(&req_a.token, true, 1_200)
            .unwrap();
        assert_eq!(
            store
                .check_or_request_access_with_workspace(
                    &bot.id,
                    ExternalSource::Discord,
                    Some("GUILD_A"),
                    "U1",
                    "Alice",
                    "CH_A",
                    1_300,
                )
                .unwrap(),
            AccessDecision::Allowed
        );

        // Same user U1 in Guild B must get an independent Pending request (NOT Denied).
        let AccessDecision::Pending(req_b) = store
            .check_or_request_access_with_workspace(
                &bot.id,
                ExternalSource::Discord,
                Some("GUILD_B"),
                "U1",
                "Alice",
                "CH_B",
                1_400,
            )
            .unwrap()
        else {
            panic!("expected independent pending request in Guild B");
        };
        assert_ne!(req_a.token, req_b.token);

        // Approving Guild B must add a second BotMember scoped to Guild B without deduping against Guild A.
        store
            .decide_access_request(&req_b.token, true, 1_500)
            .unwrap();
        let updated = store.get_bot(&bot.id).unwrap().unwrap();
        let ws_list: Vec<Option<&str>> = updated
            .members
            .iter()
            .filter(|m| m.source == ExternalSource::Discord && m.id == "U1")
            .map(|m| m.workspace_id.as_deref())
            .collect();
        assert_eq!(ws_list, vec![Some("GUILD_A"), Some("GUILD_B")]);

        // Both Guild A and Guild B are now Allowed; Guild C still gets its own Pending request.
        assert_eq!(
            store
                .check_or_request_access_with_workspace(
                    &bot.id,
                    ExternalSource::Discord,
                    Some("GUILD_B"),
                    "U1",
                    "Alice",
                    "CH_B",
                    1_600,
                )
                .unwrap(),
            AccessDecision::Allowed
        );
        assert!(matches!(
            store
                .check_or_request_access_with_workspace(
                    &bot.id,
                    ExternalSource::Discord,
                    Some("GUILD_C"),
                    "U1",
                    "Alice",
                    "CH_C",
                    1_700,
                )
                .unwrap(),
            AccessDecision::Pending(_)
        ));

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn import_external_bots_rolls_back_created_homes_on_mid_batch_error() {
        let root = std::env::temp_dir().join(format!(
            "krill-store-daemon24-import-rollback-{}",
            std::process::id()
        ));
        fs::remove_dir_all(&root).ok();
        let store_root = root.join("store");
        let src_a = root.join("ext-a");
        let src_b = root.join("ext-b");
        fs::create_dir_all(&src_a).unwrap();
        fs::create_dir_all(&src_b).unwrap();
        fs::write(src_a.join("SOUL.md"), "# Alpha Bot\n").unwrap();
        fs::write(src_b.join("SOUL.md"), "# Beta Bot\n").unwrap();

        let store = BotStore::new(store_root.clone());
        let candidates = vec![
            ExternalBotCandidate {
                app: ExternalBotSourceApp::OpenClaw,
                path: src_a.to_string_lossy().into_owned(),
                name: "Alpha Bot".to_owned(),
                agent: "claude".to_owned(),
                soul_preview: Some("# Alpha Bot".to_owned()),
            },
            ExternalBotCandidate {
                app: ExternalBotSourceApp::OpenClaw,
                path: src_b.to_string_lossy().into_owned(),
                name: "Beta Bot".to_owned(),
                agent: "claude".to_owned(),
                soul_preview: Some("# Beta Bot".to_owned()),
            },
        ];

        let mut seen = 0_usize;
        let err = store
            .import_external_candidates_batch(&candidates, 1_000, |_| {
                seen += 1;
                if seen == 2 {
                    Err(io::Error::other("simulated mid-batch failure"))
                } else {
                    Ok(())
                }
            })
            .expect_err("mid-batch failure must bubble up");
        assert_eq!(err.kind(), io::ErrorKind::Other);
        assert!(store.list_bots().unwrap().is_empty());
        assert!(
            !store_root.join("alpha-bot").exists(),
            "orphan bot home from earlier candidate must be cleaned up on batch failure"
        );
        assert!(
            !store_root.join("beta-bot").exists(),
            "orphan bot home from failing candidate must be cleaned up on batch failure"
        );

        // Retrying cleanly must get the original slug `alpha-bot` (not `alpha-bot-2`).
        let imported = store
            .import_external_candidates_batch(&candidates, 2_000, |_| Ok(()))
            .unwrap();
        assert_eq!(imported.len(), 2);
        assert_eq!(imported[0].slug.as_str(), "alpha-bot");
        assert_eq!(imported[1].slug.as_str(), "beta-bot");

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn bot_offers_keep_unique_ids_past_cap() {
        let root = temp_dir("offers-and-workspaces");
        let store = BotStore::new(root.clone());
        let bot = store
            .create_bot(
                CreateBotParams {
                    name: "Scope Bot".to_owned(),
                    agent_id: "claude".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap();

        let mut ids = std::collections::HashSet::new();
        for i in 0..205_u64 {
            let offer = store
                .offer_bot(&bot.id, Some(1), &format!("Bot {i}"), "help", 5_000)
                .unwrap();
            assert!(ids.insert(offer.offer_id), "duplicate offer_id generated");
        }
        let listed = store.list_bot_offers(&bot.id).unwrap();
        assert_eq!(listed.len(), 200);
        let stored_ids: std::collections::HashSet<_> =
            listed.iter().map(|o| o.offer_id.as_str()).collect();
        assert_eq!(stored_ids.len(), 200);

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn create_bot_rejects_control_chars_and_oversized_workspace_paths() {
        let root = temp_dir("b05-ws-validation");
        let store = BotStore::new(root.clone());

        let with_newline = CreateBotParams {
            name: "BadWsNewline".to_owned(),
            agent_id: "claude".to_owned(),
            description: String::new(),
            emoji: None,
            avatar: None,
            model: None,
            effort: None,
            permission_mode: None,
            workspace: Some("/tmp/bad\npath".to_owned()),
            template_id: None,
            initial_soul: None,
            can_orchestrate_bots: None,
        };
        assert!(store.create_bot(with_newline, 1_000).is_err());

        let with_long = CreateBotParams {
            name: "BadWsLong".to_owned(),
            agent_id: "claude".to_owned(),
            description: String::new(),
            emoji: None,
            avatar: None,
            model: None,
            effort: None,
            permission_mode: None,
            workspace: Some(format!("/tmp/{}", "a".repeat(4100))),
            template_id: None,
            initial_soul: None,
            can_orchestrate_bots: None,
        };
        assert!(store.create_bot(with_long, 2_000).is_err());

        let valid = CreateBotParams {
            name: "GoodWs".to_owned(),
            agent_id: "claude".to_owned(),
            description: String::new(),
            emoji: None,
            avatar: None,
            model: None,
            effort: None,
            permission_mode: None,
            workspace: Some("  /tmp/good-project  ".to_owned()),
            template_id: None,
            initial_soul: None,
            can_orchestrate_bots: None,
        };
        let bot = store.create_bot(valid, 3_000).unwrap();
        assert_eq!(bot.workspace.as_deref(), Some("/tmp/good-project"));

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn d11_import_external_candidate_validates_agent_falls_back_to_claude_and_drops_model() {
        let root = temp_dir("d11-import-agent");
        let store = BotStore::new(root.clone());

        // OpenClaw / Hermes / OpenBot directories whose `cand.agent` is a profile/folder name
        // rather than a known Krill agent profile (including one with spaces).
        let src_main = root.join("src-openclaw-main");
        let src_spaces = root.join("src-openbot-spaces");
        let src_codex = root.join("src-orca-codex");
        for dir in [&src_main, &src_spaces, &src_codex] {
            fs::create_dir_all(dir).unwrap();
            fs::write(dir.join("SOUL.md"), "# Bot\n\nHelpful assistant.\n").unwrap();
        }
        fs::write(
            src_main.join("bot.json"),
            r#"{"name":"OpenClaw Main","model":"foreign-provider/gpt-99"}"#,
        )
        .unwrap();
        fs::write(
            src_spaces.join("bot.json"),
            r#"{"name":"OpenBot Space","model":"foreign-provider/deepseek-r9"}"#,
        )
        .unwrap();
        fs::write(
            src_codex.join("bot.json"),
            r#"{"name":"Orca Codex","model":"gpt-5.3-codex"}"#,
        )
        .unwrap();

        let candidates = vec![
            ExternalBotCandidate {
                app: ExternalBotSourceApp::OpenClaw,
                path: src_main.to_string_lossy().into_owned(),
                name: "OpenClaw Main".to_owned(),
                agent: "main".to_owned(),
                soul_preview: Some("# Bot".to_owned()),
            },
            ExternalBotCandidate {
                app: ExternalBotSourceApp::OpenBot,
                path: src_spaces.to_string_lossy().into_owned(),
                name: "OpenBot Space".to_owned(),
                agent: "My Agent Profile".to_owned(),
                soul_preview: Some("# Bot".to_owned()),
            },
            ExternalBotCandidate {
                app: ExternalBotSourceApp::Orca,
                path: src_codex.to_string_lossy().into_owned(),
                name: "Orca Codex".to_owned(),
                agent: "codex".to_owned(),
                soul_preview: Some("# Bot".to_owned()),
            },
        ];

        let imported = store
            .import_external_candidates_batch(&candidates, 1_000, |_| Ok(()))
            .unwrap();
        assert_eq!(imported.len(), 3);
        assert_eq!(imported[0].agent_id, "claude");
        assert_eq!(
            imported[0].model, None,
            "falling back from unknown agent 'main' to 'claude' must drop incompatible manifest.model"
        );
        assert_eq!(imported[1].agent_id, "claude");
        assert_eq!(
            imported[1].model, None,
            "falling back from invalid agent with spaces must drop incompatible manifest.model"
        );
        assert_eq!(imported[2].agent_id, "codex");
        assert_eq!(
            imported[2].model.as_deref(),
            Some("gpt-5.3-codex"),
            "valid external agent profile must preserve manifest.model"
        );

        // Also verify ImportExternalBotCopy with empty params.base.agent_id falls back cleanly.
        let copy = store
            .import_external_bot_copy(
                Some(ExternalBotSourceApp::OpenClaw),
                &src_main.to_string_lossy(),
                CreateBotV2Params {
                    base: CreateBotParams {
                        name: "Copied Main".to_owned(),
                        agent_id: String::new(),
                        description: String::new(),
                        emoji: None,
                        avatar: None,
                        model: None,
                        effort: None,
                        permission_mode: None,
                        workspace: None,
                        template_id: None,
                        initial_soul: None,
                        can_orchestrate_bots: None,
                    },
                    slug: None,
                    avatar_color: None,
                    skills: Vec::new(),
                    events: Vec::new(),
                    can_orchestrate_bots: None,
                },
                2_000,
            )
            .unwrap();
        assert_eq!(copy.agent_id, "claude");
        assert_eq!(copy.model, None);

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn d14_workspace_isolation_decline_after_approve_and_remove_member_name_agnostic() {
        let root = temp_dir("d14-access-control");
        let store = BotStore::new(root.clone());

        let bot = store
            .create_bot(
                CreateBotParams {
                    name: "Access Guard".to_owned(),
                    agent_id: "claude".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap();

        // 1. Approve Alice in workspace W1 ONLY.
        let AccessDecision::Pending(req_w1) = store
            .check_or_request_access_with_workspace(
                &bot.id,
                ExternalSource::Discord,
                Some("W1"),
                "U-alice",
                "Alice Old Name",
                "CH1",
                1_100,
            )
            .unwrap()
        else {
            panic!("expected pending in W1");
        };
        store
            .decide_access_request(&req_w1.token, true, 1_200)
            .unwrap();
        assert_eq!(
            store
                .check_or_request_access_with_workspace(
                    &bot.id,
                    ExternalSource::Discord,
                    Some("W1"),
                    "U-alice",
                    "Alice Old Name",
                    "CH1",
                    1_300,
                )
                .unwrap(),
            AccessDecision::Allowed
        );

        // Workspace-scoped member (Some("W1")) MUST NOT be allowed when workspace_id is None (DM).
        let AccessDecision::Pending(req_dm) = store
            .check_or_request_access_with_workspace(
                &bot.id,
                ExternalSource::Discord,
                None,
                "U-alice",
                "Alice Old Name",
                "DM1",
                1_400,
            )
            .unwrap()
        else {
            panic!("workspace-scoped member must not bypass None-workspace DM check");
        };

        // 2. Approve the DM request too, then decline req_w1 -> W1 member must be removed while DM stays.
        store
            .decide_access_request(&req_dm.token, true, 1_500)
            .unwrap();
        // Wait: now Alice has a None-workspace member which matches (None, _) => true; test decline on Bob!
        let AccessDecision::Pending(bob_w1) = store
            .check_or_request_access_with_workspace(
                &bot.id,
                ExternalSource::Slack,
                Some("W1"),
                "U-bob",
                "Bob",
                "C1",
                1_600,
            )
            .unwrap()
        else {
            panic!("expected pending for Bob in W1");
        };
        let AccessDecision::Pending(bob_w2) = store
            .check_or_request_access_with_workspace(
                &bot.id,
                ExternalSource::Slack,
                Some("W2"),
                "U-bob",
                "Bob",
                "C2",
                1_650,
            )
            .unwrap()
        else {
            panic!("expected pending for Bob in W2");
        };
        store
            .decide_access_request(&bob_w1.token, true, 1_700)
            .unwrap();
        store
            .decide_access_request(&bob_w2.token, true, 1_750)
            .unwrap();
        // Flip Bob's W1 approval to Declined -> must remove Bob from bot.members in W1 only.
        store
            .decide_access_request(&bob_w1.token, false, 1_800)
            .unwrap();
        assert!(matches!(
            store
                .check_or_request_access_with_workspace(
                    &bot.id,
                    ExternalSource::Slack,
                    Some("W1"),
                    "U-bob",
                    "Bob",
                    "C1",
                    1_900,
                )
                .unwrap(),
            AccessDecision::Denied(_)
        ));
        assert_eq!(
            store
                .check_or_request_access_with_workspace(
                    &bot.id,
                    ExternalSource::Slack,
                    Some("W2"),
                    "U-bob",
                    "Bob",
                    "C2",
                    1_950,
                )
                .unwrap(),
            AccessDecision::Allowed
        );

        // 3. remove_member must match (source, id, workspace_id) ignoring display name AND must not
        //    cross-revoke requests across Some("W1") vs None scopes.
        let updated = store
            .remove_member(
                &bot.id,
                &BotMember {
                    id: "U-alice".to_owned(),
                    name: String::new(), // mismatched / empty display name
                    source: ExternalSource::Discord,
                    workspace_id: None,
                },
                2_000,
            )
            .unwrap();
        assert!(
            !updated
                .members
                .iter()
                .any(|m| m.source == ExternalSource::Discord
                    && m.id == "U-alice"
                    && m.workspace_id.is_none()),
            "remove_member must remove None-scoped Alice regardless of display name"
        );
        assert!(
            updated
                .members
                .iter()
                .any(|m| m.source == ExternalSource::Discord
                    && m.id == "U-alice"
                    && m.workspace_id.as_deref() == Some("W1")),
            "removing None-scoped Alice must keep W1-scoped Alice"
        );
        // W1 Approved request must still exist while None-scoped Approved request was deleted.
        let reqs_after = store.list_access_requests(Some(&bot.id)).unwrap();
        assert!(reqs_after.iter().any(|r| r.token == req_w1.token));
        assert!(!reqs_after.iter().any(|r| r.token == req_dm.token));
        // Removing Alice from W1 with a stale name also revokes her completely.
        let updated2 = store
            .remove_member(
                &bot.id,
                &BotMember {
                    id: "U-alice".to_owned(),
                    name: "Completely Different Name".to_owned(),
                    source: ExternalSource::Discord,
                    workspace_id: Some("W1".to_owned()),
                },
                2_100,
            )
            .unwrap();
        assert!(
            !updated2
                .members
                .iter()
                .any(|m| m.source == ExternalSource::Discord && m.id == "U-alice")
        );
        assert!(matches!(
            store
                .check_or_request_access_with_workspace(
                    &bot.id,
                    ExternalSource::Discord,
                    Some("W1"),
                    "U-alice",
                    "Alice",
                    "CH1",
                    2_200,
                )
                .unwrap(),
            AccessDecision::Pending(_)
        ));

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn d34_import_external_copy_validates_workspace_and_config_and_memory_append_enforces_cap() {
        let root = temp_dir("d34-validation-caps");
        let store = BotStore::new(root.clone());

        let src_dir = root.join("ext-copy-src");
        fs::create_dir_all(&src_dir).unwrap();
        fs::write(src_dir.join("SOUL.md"), "# Ext\n\nHelpful bot.\n").unwrap();

        // 1. Control char in workspace must be rejected by validate_workspace_path.
        let bad_ws = store
            .import_external_bot_copy(
                Some(ExternalBotSourceApp::OpenClaw),
                &src_dir.to_string_lossy(),
                CreateBotV2Params {
                    base: CreateBotParams {
                        name: "BadWsCopy".to_owned(),
                        agent_id: "claude".to_owned(),
                        description: String::new(),
                        emoji: None,
                        avatar: None,
                        model: None,
                        effort: None,
                        permission_mode: None,
                        workspace: Some("/tmp/bad\nws".to_owned()),
                        template_id: None,
                        initial_soul: None,
                        can_orchestrate_bots: None,
                    },
                    slug: None,
                    avatar_color: None,
                    skills: Vec::new(),
                    events: Vec::new(),
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap_err();
        assert_eq!(bad_ws.kind(), io::ErrorKind::InvalidInput);

        // 2. Oversized description must be rejected by cfg.validate().
        let bad_desc = store
            .import_external_bot_copy(
                Some(ExternalBotSourceApp::OpenClaw),
                &src_dir.to_string_lossy(),
                CreateBotV2Params {
                    base: CreateBotParams {
                        name: "BadDescCopy".to_owned(),
                        agent_id: "claude".to_owned(),
                        description: "d".repeat(krill_proto::bots::BOT_DESCRIPTION_MAX_BYTES + 10),
                        emoji: None,
                        avatar: None,
                        model: None,
                        effort: None,
                        permission_mode: None,
                        workspace: None,
                        template_id: None,
                        initial_soul: None,
                        can_orchestrate_bots: None,
                    },
                    slug: None,
                    avatar_color: None,
                    skills: Vec::new(),
                    events: Vec::new(),
                    can_orchestrate_bots: None,
                },
                1_500,
            )
            .unwrap_err();
        assert_eq!(bad_desc.kind(), io::ErrorKind::InvalidInput);
        assert!(store.list_bots().unwrap().is_empty());

        // 3. append_memory_fact_line must enforce MAX_TEXT_FILE_BYTES so MEMORY.md stays readable.
        let bot = store
            .create_bot(
                CreateBotParams {
                    name: "MemCapBot".to_owned(),
                    agent_id: "claude".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                2_000,
            )
            .unwrap();
        let near_cap = format!("# Memory\n\n- {}", "x".repeat(MAX_TEXT_FILE_BYTES - 32));
        store.update_memory(&bot.id, &near_cap, true).unwrap();
        let err = store
            .append_memory_fact_line(
                &bot.id,
                &"overflow-fact".repeat(16),
                Some("2026-12-10"),
                Some("test"),
            )
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        // MEMORY.md must remain intact and readable.
        assert_eq!(store.get_memory(&bot.id).unwrap(), near_cap);

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn p3_acts_for_member_restricts_access_and_empty_member_fails_closed() {
        let root = temp_dir("acts-for-member");
        let store = BotStore::new(root.clone());
        let bot = store
            .create_bot(
                CreateBotParams {
                    name: "MemberBot".to_owned(),
                    agent_id: "claude".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap();
        let mut conns = bot.connectors.clone();
        conns.slack.enabled = true;
        conns.slack.allowed_channel_ids = vec!["C_SHARED".to_owned()];
        conns.slack.allowed_user_ids = Vec::new();
        conns.slack.acts_for = ActsFor::Member("U_ONLY".to_owned());
        store.set_connector_config(&bot.id, conns, 1_100).unwrap();

        assert!(matches!(
            store
                .check_or_request_access_with_workspace(
                    &bot.id,
                    ExternalSource::Slack,
                    Some("T1"),
                    "U_ONLY",
                    "Only",
                    "C_SHARED",
                    1_200,
                )
                .unwrap(),
            AccessDecision::Allowed
        ));
        // Non-member denied immediately (no Pending access request) even on allowed channel.
        assert!(matches!(
            store
                .check_or_request_access_with_workspace(
                    &bot.id,
                    ExternalSource::Slack,
                    Some("T1"),
                    "U_OTHER",
                    "Other",
                    "C_SHARED",
                    1_300,
                )
                .unwrap(),
            AccessDecision::Denied(_)
        ));
        assert!(
            store
                .list_access_requests(Some(&bot.id))
                .unwrap()
                .is_empty()
        );

        // Empty Member("") fails closed even for empty sender_id.
        let mut conns_empty = store.get_bot(&bot.id).unwrap().unwrap().connectors;
        conns_empty.slack.acts_for = ActsFor::Member("   ".to_owned());
        store
            .set_connector_config(&bot.id, conns_empty, 1_400)
            .unwrap();
        assert!(matches!(
            store
                .check_or_request_access_with_workspace(
                    &bot.id,
                    ExternalSource::Slack,
                    Some("T1"),
                    "",
                    "Blank",
                    "C_SHARED",
                    1_500,
                )
                .unwrap(),
            AccessDecision::Denied(_)
        ));

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn p5_bot_folder_crud_single_membership_reorder_and_auto_prune() {
        let root = temp_dir("folders");
        let store = BotStore::new(root.clone());
        let mk_bot = |name: &str, ts: u64| {
            store
                .create_bot(
                    CreateBotParams {
                        name: name.to_owned(),
                        agent_id: "claude".to_owned(),
                        description: String::new(),
                        emoji: None,
                        avatar: None,
                        model: None,
                        effort: None,
                        permission_mode: None,
                        workspace: None,
                        template_id: None,
                        initial_soul: None,
                        can_orchestrate_bots: None,
                    },
                    ts,
                )
                .unwrap()
        };
        let b1 = mk_bot("Alpha", 1_000);
        let b2 = mk_bot("Beta", 1_100);
        let grp = store
            .create_group(
                "Team",
                vec![b1.id.clone(), b2.id.clone()],
                "Team".to_owned(),
                1_200,
            )
            .unwrap();

        let f1 = store
            .create_folder(
                "Core",
                Some("#112233".to_owned()),
                vec![b1.id.clone()],
                vec![grp.id.clone()],
                1_300,
            )
            .unwrap();
        let f2 = store
            .create_folder(
                "Ops",
                None,
                vec![b1.id.clone(), b2.id.clone()],
                Vec::new(),
                1_400,
            )
            .unwrap();
        // Single-folder invariant: assigning b1 to f2 removed b1 from f1.
        let folders = store.list_folders().unwrap();
        assert_eq!(folders.len(), 2);
        assert!(folders[0].bot_ids.is_empty());
        assert_eq!(folders[0].group_ids, vec![grp.id.clone()]);
        assert_eq!(folders[1].bot_ids, vec![b1.id.clone(), b2.id.clone()]);

        // Reorder folders.
        let reordered = store
            .reorder_folders(&[f2.id.clone(), f1.id.clone()])
            .unwrap();
        assert_eq!(reordered[0].id, f2.id);
        assert_eq!(reordered[1].id, f1.id);

        // Update collapsed & color clear.
        let updated = store
            .update_folder(
                &f1.id,
                Some("Core Ops".to_owned()),
                FieldPatch::Clear,
                Some(true),
                None,
                None,
                1_500,
            )
            .unwrap();
        assert_eq!(updated.name, "Core Ops");
        assert_eq!(updated.color, None);
        assert!(updated.collapsed);

        // Delete bot auto-prunes folder membership.
        store.delete_bot(&b2.id, true).unwrap();
        let after_bot_del = store.list_folders().unwrap();
        let f2_after = after_bot_del.iter().find(|f| f.id == f2.id).unwrap();
        assert_eq!(f2_after.bot_ids, vec![b1.id.clone()]);

        // Delete group auto-prunes folder membership.
        store.delete_group(&grp.id).unwrap();
        let after_grp_del = store.list_folders().unwrap();
        let f1_after = after_grp_del.iter().find(|f| f.id == f1.id).unwrap();
        assert!(f1_after.group_ids.is_empty());

        // Delete folder preserves bots.
        let remaining = store.delete_folder(&f2.id).unwrap();
        assert_eq!(remaining.len(), 1);
        assert!(store.get_bot(&b1.id).unwrap().is_some());

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn create_bot_seeds_soul_from_description_and_preserves_empty_and_template() {
        let root = temp_dir("soul-seed-desc");
        let store = BotStore::new(root.clone());

        let with_desc = store
            .create_bot(
                CreateBotParams {
                    name: "릴리스봇".to_owned(),
                    agent_id: "claude".to_owned(),
                    description: "릴리스 노트 작성과 배포 전 체크리스트 확인을 맡는다.".to_owned(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap();
        let desc_soul = store.get_soul(&with_desc.id).unwrap();
        assert_eq!(
            desc_soul,
            "# 릴리스봇\n\n릴리스 노트 작성과 배포 전 체크리스트 확인을 맡는다.\n"
        );
        assert_eq!(
            soul_description(&desc_soul).as_deref(),
            Some("릴리스 노트 작성과 배포 전 체크리스트 확인을 맡는다.")
        );

        let empty_desc = store
            .create_bot_v2(
                CreateBotV2Params {
                    base: CreateBotParams {
                        name: "Blank".to_owned(),
                        agent_id: "claude".to_owned(),
                        description: String::new(),
                        emoji: None,
                        avatar: None,
                        model: None,
                        effort: None,
                        permission_mode: None,
                        workspace: None,
                        template_id: None,
                        initial_soul: None,
                        can_orchestrate_bots: None,
                    },
                    slug: None,
                    avatar_color: None,
                    skills: Vec::new(),
                    events: Vec::new(),
                    can_orchestrate_bots: None,
                },
                2_000,
            )
            .unwrap();
        let empty_soul = store.get_soul(&empty_desc.id).unwrap();
        assert_eq!(empty_soul, krill_proto::bots::starter_soul("Blank"));
        assert_eq!(soul_description(&empty_soul), None);

        let tpl = find_bot_template("pr-review").unwrap();
        let templated = store
            .create_bot_v2(
                CreateBotV2Params {
                    base: CreateBotParams {
                        name: "Reviewer".to_owned(),
                        agent_id: "claude".to_owned(),
                        description: "custom summary".to_owned(),
                        emoji: None,
                        avatar: None,
                        model: None,
                        effort: None,
                        permission_mode: None,
                        workspace: None,
                        template_id: Some(tpl.id.to_owned()),
                        initial_soul: None,
                        can_orchestrate_bots: None,
                    },
                    slug: None,
                    avatar_color: None,
                    skills: Vec::new(),
                    events: Vec::new(),
                    can_orchestrate_bots: None,
                },
                3_000,
            )
            .unwrap();
        assert_eq!(store.get_soul(&templated.id).unwrap(), tpl.default_soul);

        fs::remove_dir_all(&root).ok();
    }
}
