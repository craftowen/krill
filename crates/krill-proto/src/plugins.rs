//! 플러그인 매니페스트·발견·활성화 상태의 와이어/디스크 표현.
//! 엔진·UI 무관. 디스크 I/O는 여기서만 하며, 실패는 패닉 대신 오류·오류 항목으로 반환한다.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 플러그인 디렉터리 루트에서 찾는 매니페스트 파일 이름.
pub const PLUGIN_MANIFEST_FILE: &str = "krill-plugin.json";

/// 매니페스트 파일을 읽을 때 적용하는 상한(바이트). 초과분은 읽지 않는다.
const MAX_PLUGIN_MANIFEST_BYTES: u64 = 256 * 1024;

/// 플러그인이 동작하는 신뢰 계층. 숫자가 클수록 강한 권한을 가진다.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginTier {
    /// 순수 데이터만 제공한다. 권한을 선언할 수 없다.
    Data,
    /// 선언적 설정·알림만 허용한다.
    Declarative,
    /// 격리된 UI. 파일 쓰기·백그라운드 서비스는 금지한다.
    SandboxedUi,
    /// 신뢰된 워커. 모든 권한을 허용한다.
    TrustedWorker,
}

impl PluginTier {
    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "공개 API가 &self 시그니처를 요구한다"
    )]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Data => "data",
            Self::Declarative => "declarative",
            Self::SandboxedUi => "sandboxed_ui",
            Self::TrustedWorker => "trusted_worker",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "data" => Some(Self::Data),
            "declarative" => Some(Self::Declarative),
            "sandboxed_ui" => Some(Self::SandboxedUi),
            "trusted_worker" => Some(Self::TrustedWorker),
            _ => None,
        }
    }
}

/// 플러그인이 요청할 수 있는 권한.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginPermission {
    ConfigRead,
    ConfigWrite,
    FilesystemRead,
    FilesystemWrite,
    Network,
    Notifications,
    AgentInfo,
    BackgroundService,
}

impl PluginPermission {
    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "공개 API가 &self 시그니처를 요구한다"
    )]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ConfigRead => "config_read",
            Self::ConfigWrite => "config_write",
            Self::FilesystemRead => "filesystem_read",
            Self::FilesystemWrite => "filesystem_write",
            Self::Network => "network",
            Self::Notifications => "notifications",
            Self::AgentInfo => "agent_info",
            Self::BackgroundService => "background_service",
        }
    }
}

/// 플러그인 매니페스트(`krill-plugin.json`). 파싱 시 항상 검증을 거친다.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginManifest {
    pub schema_version: u32,
    pub id: String,
    pub name: String,
    pub version: String,
    pub author: String,
    #[serde(default)]
    pub description: String,
    pub tier: PluginTier,
    #[serde(default)]
    pub permissions: Vec<PluginPermission>,
    #[serde(default)]
    pub entry: Option<String>,
}

/// 매니페스트 읽기·파싱·검증 실패.
#[derive(Debug)]
pub enum PluginError {
    Io(io::Error),
    Parse(String),
    Invalid(String),
}

impl fmt::Display for PluginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "plugin io error: {err}"),
            Self::Parse(msg) => write!(f, "plugin manifest parse error: {msg}"),
            Self::Invalid(msg) => write!(f, "plugin manifest invalid: {msg}"),
        }
    }
}

impl std::error::Error for PluginError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Parse(_) | Self::Invalid(_) => None,
        }
    }
}

impl From<serde_json::Error> for PluginError {
    fn from(err: serde_json::Error) -> Self {
        Self::Parse(err.to_string())
    }
}

impl From<io::Error> for PluginError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// 발견된 플러그인 하나. 매니페스트가 잘못됐으면 `manifest`가 `None`이고 `error`에 이유가 들어간다.
#[derive(Debug, Clone)]
pub struct DiscoveredPlugin {
    /// 유효한 매니페스트에서는 그 id, 오류 항목에서는 폴더 이름.
    pub id: String,
    pub dir: PathBuf,
    pub manifest: Option<PluginManifest>,
    pub enabled: bool,
    pub approved_permissions: Vec<PluginPermission>,
    pub error: Option<String>,
}

/// 활성화된 플러그인의 승인된 권한.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnabledPlugin {
    pub approved_permissions: Vec<PluginPermission>,
}

/// 플러그인 활성화 상태(디스크에 저장되는 형태).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginsState {
    pub enabled: BTreeMap<String, EnabledPlugin>,
}

/// 매니페스트 문자열을 파싱하고 검증한다.
pub fn parse_manifest_str(raw: &str) -> Result<PluginManifest, PluginError> {
    let manifest: PluginManifest = serde_json::from_str(raw)?;
    validate_manifest(&manifest)?;
    Ok(manifest)
}

/// 파일에서 매니페스트를 상한 바이트까지만 읽어 파싱·검증한다.
fn read_manifest_file(path: &Path) -> Result<PluginManifest, PluginError> {
    let mut limited = fs::File::open(path)?.take(MAX_PLUGIN_MANIFEST_BYTES);
    let mut buf = Vec::new();
    limited.read_to_end(&mut buf)?;
    let raw = std::str::from_utf8(&buf).map_err(|err| PluginError::Parse(err.to_string()))?;
    parse_manifest_str(raw)
}

/// id는 비어 있지 않은 소문자 ascii `[a-z0-9-_.]` 문자열이며 최대 64자여야 한다.
fn validate_id(id: &str) -> Result<(), PluginError> {
    if id.is_empty() {
        return Err(PluginError::Invalid("id must not be empty".to_owned()));
    }
    if id.len() > 64 {
        return Err(PluginError::Invalid(
            "id must be at most 64 bytes".to_owned(),
        ));
    }
    if !id.bytes().all(|b| {
        b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_' || b == b'.'
    }) {
        return Err(PluginError::Invalid(
            "id must contain only [a-z0-9-_.]".to_owned(),
        ));
    }
    Ok(())
}

/// 계층별 권한 제약을 포함한 매니페스트 검증.
fn validate_manifest(manifest: &PluginManifest) -> Result<(), PluginError> {
    if manifest.schema_version != 1 {
        return Err(PluginError::Invalid(format!(
            "unsupported schema_version {}",
            manifest.schema_version
        )));
    }
    validate_id(&manifest.id)?;
    if manifest.name.is_empty() {
        return Err(PluginError::Invalid("name must not be empty".to_owned()));
    }
    if manifest.version.is_empty() {
        return Err(PluginError::Invalid("version must not be empty".to_owned()));
    }
    if manifest.author.is_empty() {
        return Err(PluginError::Invalid("author must not be empty".to_owned()));
    }

    match manifest.tier {
        PluginTier::Data => {
            if !manifest.permissions.is_empty() {
                return Err(PluginError::Invalid(
                    "data tier must not declare permissions".to_owned(),
                ));
            }
        }
        PluginTier::Declarative => {
            let disallowed = manifest.permissions.iter().any(|p| {
                !matches!(
                    p,
                    PluginPermission::ConfigRead | PluginPermission::Notifications
                )
            });
            if disallowed {
                return Err(PluginError::Invalid(
                    "declarative tier allows only config_read and notifications".to_owned(),
                ));
            }
        }
        PluginTier::SandboxedUi => {
            let disallowed = manifest.permissions.iter().any(|p| {
                matches!(
                    p,
                    PluginPermission::FilesystemWrite | PluginPermission::BackgroundService
                )
            });
            if disallowed {
                return Err(PluginError::Invalid(
                    "sandboxed_ui tier forbids filesystem_write and background_service".to_owned(),
                ));
            }
        }
        PluginTier::TrustedWorker => {}
    }
    Ok(())
}

/// `dir` 아래 하위 디렉터리의 플러그인을 발견한다. 심볼릭 링크 디렉터리는 건너뛴다.
/// 유효한 항목을 id 순으로 먼저, 오류 항목을 폴더 이름 순으로 뒤에 배치한다. 절대 패닉하지 않는다.
pub fn discover_plugins_in(dir: &Path, state: &PluginsState) -> Vec<DiscoveredPlugin> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return out;
    };

    for entry in entries {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            continue;
        }

        let folder = entry.file_name().to_string_lossy().into_owned();
        let manifest_path = path.join(PLUGIN_MANIFEST_FILE);
        match read_manifest_file(&manifest_path) {
            Ok(manifest) => {
                let id = manifest.id.clone();
                let enabled = state.enabled.contains_key(&id);
                let approved_permissions = state
                    .enabled
                    .get(&id)
                    .map_or_else(Vec::new, |p| p.approved_permissions.clone());
                out.push(DiscoveredPlugin {
                    id,
                    dir: path,
                    manifest: Some(manifest),
                    enabled,
                    approved_permissions,
                    error: None,
                });
            }
            Err(err) => out.push(DiscoveredPlugin {
                id: folder,
                dir: path,
                manifest: None,
                enabled: false,
                approved_permissions: Vec::new(),
                error: Some(err.to_string()),
            }),
        }
    }

    out.sort_by(|a, b| {
        let a_valid = a.manifest.is_some();
        let b_valid = b.manifest.is_some();
        a_valid
            .cmp(&b_valid)
            .reverse()
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}

/// 기본 상태 디렉터리에서 상태 파일을 읽고 플러그인을 발견한다.
pub fn discover_plugins(state_dir: &Path) -> Vec<DiscoveredPlugin> {
    let state = load_plugins_state(&default_plugins_state_path(state_dir));
    discover_plugins_in(&default_plugins_dir(state_dir), &state)
}

/// 상태 파일이 없거나 깨졌으면 기본값을 반환한다.
pub fn load_plugins_state(path: &Path) -> PluginsState {
    let Ok(raw) = fs::read_to_string(path) else {
        return PluginsState::default();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

/// 상태를 임시 파일에 쓴 뒤 rename으로 저장한다(부모 디렉터리는 자동 생성).
pub fn save_plugins_state(path: &Path, state: &PluginsState) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    let raw = serde_json::to_vec(state).map_err(io::Error::other)?;
    fs::write(&tmp, raw)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

pub fn enable_plugin(state: &mut PluginsState, manifest: &PluginManifest) {
    state.enabled.insert(
        manifest.id.clone(),
        EnabledPlugin {
            approved_permissions: manifest.permissions.clone(),
        },
    );
}

pub fn disable_plugin(state: &mut PluginsState, id: &str) {
    state.enabled.remove(id);
}

pub fn default_plugins_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("plugins")
}

pub fn default_plugins_state_path(state_dir: &Path) -> PathBuf {
    state_dir.join("plugins-state.json")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let seq = TEST_COUNTER.fetch_add(1, AtomicOrdering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "krill-plugin-test-{}-{}-{}",
            label,
            std::process::id(),
            seq
        ));
        let _cleanup = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn manifest(id: &str, tier: PluginTier, permissions: Vec<PluginPermission>) -> PluginManifest {
        PluginManifest {
            schema_version: 1,
            id: id.to_owned(),
            name: "Test Plugin".to_owned(),
            version: "1.0.0".to_owned(),
            author: "tester".to_owned(),
            description: String::new(),
            tier,
            permissions,
            entry: None,
        }
    }

    fn manifest_json(m: &PluginManifest) -> String {
        serde_json::to_string(m).unwrap()
    }

    #[test]
    fn valid_data_plugin_parses() {
        let parsed = parse_manifest_str(&manifest_json(&manifest(
            "my-plugin",
            PluginTier::Data,
            Vec::new(),
        )))
        .unwrap();
        assert_eq!(parsed.id, "my-plugin");
        assert_eq!(parsed.tier, PluginTier::Data);
        assert_eq!(parsed.permissions.len(), 0);
        assert_eq!(
            PluginTier::parse("sandboxed_ui"),
            Some(PluginTier::SandboxedUi)
        );
        assert_eq!(PluginTier::TrustedWorker.as_str(), "trusted_worker");
        assert_eq!(PluginPermission::ConfigRead.as_str(), "config_read");
    }

    #[test]
    fn invalid_schema_version_rejected() {
        let mut m = manifest("plug", PluginTier::Data, Vec::new());
        m.schema_version = 2;
        let err = parse_manifest_str(&manifest_json(&m)).unwrap_err();
        assert!(matches!(err, PluginError::Invalid(_)));
    }

    #[test]
    fn declarative_with_filesystem_write_rejected() {
        let m = manifest(
            "plug",
            PluginTier::Declarative,
            vec![PluginPermission::FilesystemWrite],
        );
        assert!(parse_manifest_str(&manifest_json(&m)).is_err());
    }

    #[test]
    fn data_with_permissions_rejected() {
        let m = manifest("plug", PluginTier::Data, vec![PluginPermission::ConfigRead]);
        assert!(parse_manifest_str(&manifest_json(&m)).is_err());
    }

    #[test]
    fn discover_reports_valid_then_errors_without_panic() {
        let root = temp_dir("discover");

        let good = root.join("good");
        fs::create_dir_all(&good).unwrap();
        fs::write(
            good.join(PLUGIN_MANIFEST_FILE),
            manifest_json(&manifest("good", PluginTier::Data, Vec::new())),
        )
        .unwrap();

        let broken = root.join("broken");
        fs::create_dir_all(&broken).unwrap();
        let mut bad = manifest("broken", PluginTier::Data, Vec::new());
        bad.schema_version = 99;
        fs::write(broken.join(PLUGIN_MANIFEST_FILE), manifest_json(&bad)).unwrap();

        let missing = root.join("missing");
        fs::create_dir_all(&missing).unwrap();

        #[cfg(unix)]
        std::os::unix::fs::symlink(&good, root.join("linked")).unwrap();

        let found = discover_plugins_in(&root, &PluginsState::default());
        assert_eq!(found.len(), 3);
        assert!(found.first().unwrap().manifest.is_some());
        assert_eq!(found.first().unwrap().id, "good");
        let errors: Vec<_> = found.iter().filter(|p| p.manifest.is_none()).collect();
        assert_eq!(errors.len(), 2);
        assert!(errors.iter().all(|p| p.error.is_some()));
    }

    #[test]
    fn save_load_state_roundtrip() {
        let root = temp_dir("state");
        let path = root.join("nested").join("plugins-state.json");
        let mut state = PluginsState::default();
        enable_plugin(
            &mut state,
            &manifest(
                "plug",
                PluginTier::TrustedWorker,
                vec![PluginPermission::Network],
            ),
        );
        save_plugins_state(&path, &state).unwrap();
        assert_eq!(load_plugins_state(&path), state);

        assert_eq!(
            load_plugins_state(&root.join("does-not-exist.json")),
            PluginsState::default()
        );
        let corrupt = root.join("corrupt.json");
        fs::write(&corrupt, "not json").unwrap();
        assert_eq!(load_plugins_state(&corrupt), PluginsState::default());
    }

    #[test]
    fn enable_disable() {
        let mut state = PluginsState::default();
        let m = manifest(
            "plug",
            PluginTier::Declarative,
            vec![PluginPermission::ConfigRead],
        );
        enable_plugin(&mut state, &m);
        assert_eq!(
            state.enabled.get("plug").unwrap().approved_permissions,
            vec![PluginPermission::ConfigRead]
        );
        disable_plugin(&mut state, "plug");
        assert!(!state.enabled.contains_key("plug"));
    }
}
