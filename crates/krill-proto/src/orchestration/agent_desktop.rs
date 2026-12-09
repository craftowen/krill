use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{LockGuard, invalid};
#[cfg(unix)]
use crate::os::fs::OpenOptionsExt as _;

pub const AGENT_DESKTOP_VERSION: &str = "1.4.0";
pub const AGENT_DESKTOP_TAG: &str = "v1.4.0";
pub const AGENT_DESKTOP_REPO: &str = "vercel-labs/agent-desktop";
pub const MAX_AGENT_DESKTOP_ARCHIVE_BYTES: u64 = 16 * 1024 * 1024;

pub const ENV_BIN_OVERRIDE: &str = "KRILL_AGENT_DESKTOP_BIN";
pub const ENV_ARCHIVE_OVERRIDE: &str = "KRILL_AGENT_DESKTOP_ARCHIVE";
pub const ENV_SHA256_OVERRIDE: &str = "KRILL_AGENT_DESKTOP_SHA256";

const VERSION_STAMP_FILE: &str = ".agent-desktop.version";
#[cfg(any(not(unix), test))]
const CLI_LINK_SHA256_FILE: &str = ".agent-desktop.link.sha256";
const LOCK_FILE: &str = ".krill-agent-desktop.lock";
static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentDesktopTarget {
    MacosArm64,
    MacosX64,
    LinuxArm64,
    LinuxX64,
    WindowsArm64,
    WindowsX64,
}

impl AgentDesktopTarget {
    #[must_use]
    pub const fn current() -> Option<Self> {
        Self::for_target(std::env::consts::OS, std::env::consts::ARCH)
    }

    #[must_use]
    pub const fn for_target(os: &str, arch: &str) -> Option<Self> {
        match (os.as_bytes(), arch.as_bytes()) {
            (b"macos", b"aarch64") => Some(Self::MacosArm64),
            (b"macos", b"x86_64") => Some(Self::MacosX64),
            (b"linux", b"aarch64") => Some(Self::LinuxArm64),
            (b"linux", b"x86_64") => Some(Self::LinuxX64),
            (b"windows", b"aarch64") => Some(Self::WindowsArm64),
            (b"windows", b"x86_64") => Some(Self::WindowsX64),
            _ => None,
        }
    }

    #[must_use]
    pub const fn triple(self) -> &'static str {
        match self {
            Self::MacosArm64 => "aarch64-apple-darwin",
            Self::MacosX64 => "x86_64-apple-darwin",
            Self::LinuxArm64 => "aarch64-unknown-linux-gnu",
            Self::LinuxX64 => "x86_64-unknown-linux-gnu",
            Self::WindowsArm64 => "aarch64-pc-windows-msvc",
            Self::WindowsX64 => "x86_64-pc-windows-msvc",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentDesktopAsset {
    pub target: AgentDesktopTarget,
    pub version: &'static str,
    pub archive_name: &'static str,
    pub url: &'static str,
    pub sha256_hex: &'static str,
    pub sha256_bytes: [u8; 32],
    pub main_binary: &'static str,
    pub colocated_helper: Option<&'static str>,
}

pub const PINNED_ASSETS: &[AgentDesktopAsset] = &[
    AgentDesktopAsset {
        target: AgentDesktopTarget::MacosArm64,
        version: AGENT_DESKTOP_VERSION,
        archive_name: "agent-desktop-v1.4.0-aarch64-apple-darwin.tar.gz",
        url: "https://github.com/vercel-labs/agent-desktop/releases/download/v1.4.0/agent-desktop-v1.4.0-aarch64-apple-darwin.tar.gz",
        sha256_hex: "39f611c44c6e1b3619356bc081f535030b3e096df7e8a39994eb9667417a6fb2",
        sha256_bytes: [
            0x39, 0xf6, 0x11, 0xc4, 0x4c, 0x6e, 0x1b, 0x36, 0x19, 0x35, 0x6b, 0xc0, 0x81, 0xf5,
            0x35, 0x03, 0x0b, 0x3e, 0x09, 0x6d, 0xf7, 0xe8, 0xa3, 0x99, 0x94, 0xeb, 0x96, 0x67,
            0x41, 0x7a, 0x6f, 0xb2,
        ],
        main_binary: "agent-desktop",
        colocated_helper: Some("agent-desktop-macos-helper"),
    },
    AgentDesktopAsset {
        target: AgentDesktopTarget::MacosX64,
        version: AGENT_DESKTOP_VERSION,
        archive_name: "agent-desktop-v1.4.0-x86_64-apple-darwin.tar.gz",
        url: "https://github.com/vercel-labs/agent-desktop/releases/download/v1.4.0/agent-desktop-v1.4.0-x86_64-apple-darwin.tar.gz",
        sha256_hex: "4ebddfbb7f0bb46d6ae08a46f30a02a14943cef0a6bbdefcc5aa9508018c59f6",
        sha256_bytes: [
            0x4e, 0xbd, 0xdf, 0xbb, 0x7f, 0x0b, 0xb4, 0x6d, 0x6a, 0xe0, 0x8a, 0x46, 0xf3, 0x0a,
            0x02, 0xa1, 0x49, 0x43, 0xce, 0xf0, 0xa6, 0xbb, 0xde, 0xfc, 0xc5, 0xaa, 0x95, 0x08,
            0x01, 0x8c, 0x59, 0xf6,
        ],
        main_binary: "agent-desktop",
        colocated_helper: Some("agent-desktop-macos-helper"),
    },
    AgentDesktopAsset {
        target: AgentDesktopTarget::LinuxArm64,
        version: AGENT_DESKTOP_VERSION,
        archive_name: "agent-desktop-v1.4.0-aarch64-unknown-linux-gnu.tar.gz",
        url: "https://github.com/vercel-labs/agent-desktop/releases/download/v1.4.0/agent-desktop-v1.4.0-aarch64-unknown-linux-gnu.tar.gz",
        sha256_hex: "40132c7eb6d9e4393137ba6a6700848c3114966cd75fea45618bbd72e0be898d",
        sha256_bytes: [
            0x40, 0x13, 0x2c, 0x7e, 0xb6, 0xd9, 0xe4, 0x39, 0x31, 0x37, 0xba, 0x6a, 0x67, 0x00,
            0x84, 0x8c, 0x31, 0x14, 0x96, 0x6c, 0xd7, 0x5f, 0xea, 0x45, 0x61, 0x8b, 0xbd, 0x72,
            0xe0, 0xbe, 0x89, 0x8d,
        ],
        main_binary: "agent-desktop",
        colocated_helper: Some("agent-desktop-linux-clipboard-owner"),
    },
    AgentDesktopAsset {
        target: AgentDesktopTarget::LinuxX64,
        version: AGENT_DESKTOP_VERSION,
        archive_name: "agent-desktop-v1.4.0-x86_64-unknown-linux-gnu.tar.gz",
        url: "https://github.com/vercel-labs/agent-desktop/releases/download/v1.4.0/agent-desktop-v1.4.0-x86_64-unknown-linux-gnu.tar.gz",
        sha256_hex: "f602cc8c33374a99bdb03d9af3ebe1abc36b0216d18c6914cb780960139cf6f3",
        sha256_bytes: [
            0xf6, 0x02, 0xcc, 0x8c, 0x33, 0x37, 0x4a, 0x99, 0xbd, 0xb0, 0x3d, 0x9a, 0xf3, 0xeb,
            0xe1, 0xab, 0xc3, 0x6b, 0x02, 0x16, 0xd1, 0x8c, 0x69, 0x14, 0xcb, 0x78, 0x09, 0x60,
            0x13, 0x9c, 0xf6, 0xf3,
        ],
        main_binary: "agent-desktop",
        colocated_helper: Some("agent-desktop-linux-clipboard-owner"),
    },
    AgentDesktopAsset {
        target: AgentDesktopTarget::WindowsArm64,
        version: AGENT_DESKTOP_VERSION,
        archive_name: "agent-desktop-v1.4.0-aarch64-pc-windows-msvc.tar.gz",
        url: "https://github.com/vercel-labs/agent-desktop/releases/download/v1.4.0/agent-desktop-v1.4.0-aarch64-pc-windows-msvc.tar.gz",
        sha256_hex: "acc9a548e0363799fb23db382f8347b2bc8f7942bbd000cd97942ab724658bb7",
        sha256_bytes: [
            0xac, 0xc9, 0xa5, 0x48, 0xe0, 0x36, 0x37, 0x99, 0xfb, 0x23, 0xdb, 0x38, 0x2f, 0x83,
            0x47, 0xb2, 0xbc, 0x8f, 0x79, 0x42, 0xbb, 0xd0, 0x00, 0xcd, 0x97, 0x94, 0x2a, 0xb7,
            0x24, 0x65, 0x8b, 0xb7,
        ],
        main_binary: "agent-desktop.exe",
        colocated_helper: None,
    },
    AgentDesktopAsset {
        target: AgentDesktopTarget::WindowsX64,
        version: AGENT_DESKTOP_VERSION,
        archive_name: "agent-desktop-v1.4.0-x86_64-pc-windows-msvc.tar.gz",
        url: "https://github.com/vercel-labs/agent-desktop/releases/download/v1.4.0/agent-desktop-v1.4.0-x86_64-pc-windows-msvc.tar.gz",
        sha256_hex: "d06458d3780ff3e39816940d863e3e81cb3b5150ce35d9da482b36f0f832dcad",
        sha256_bytes: [
            0xd0, 0x64, 0x58, 0xd3, 0x78, 0x0f, 0xf3, 0xe3, 0x98, 0x16, 0x94, 0x0d, 0x86, 0x3e,
            0x3e, 0x81, 0xcb, 0x3b, 0x51, 0x50, 0xce, 0x35, 0xd9, 0xda, 0x48, 0x2b, 0x36, 0xf0,
            0xf8, 0x32, 0xdc, 0xad,
        ],
        main_binary: "agent-desktop.exe",
        colocated_helper: None,
    },
];

#[must_use]
pub fn current_agent_desktop_asset() -> Option<&'static AgentDesktopAsset> {
    let target = AgentDesktopTarget::current()?;
    PINNED_ASSETS.iter().find(|asset| asset.target == target)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProvisionSource {
    LocalDir(PathBuf),
    LocalArchive {
        path: PathBuf,
        expected_sha256: [u8; 32],
    },
    ColocatedBundle(PathBuf),
    RemoteRelease(&'static AgentDesktopAsset),
    SkippedOffline,
    UnsupportedPlatform,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentDesktopSource {
    AlreadyStaged,
    ColocatedBundle,
    LocalOverride,
    DownloadedRelease,
    Busy,
    SkippedOffline,
    UnsupportedPlatform,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentDesktopLinkStatus {
    Linked(PathBuf),
    ForeignPreserved(PathBuf),
    NotApplicable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentDesktopReport {
    pub executable: PathBuf,
    pub helper: Option<PathBuf>,
    pub source: AgentDesktopSource,
    pub link: AgentDesktopLinkStatus,
}

pub fn parse_sha256_hex(hex: &str) -> io::Result<[u8; 32]> {
    let trimmed = hex.trim();
    if trimmed.len() != 64 || !trimmed.is_ascii() {
        return Err(invalid("SHA-256 hex digest must be 64 hex characters"));
    }
    let mut out = [0u8; 32];
    for (slot, chunk) in out.iter_mut().zip(trimmed.as_bytes().as_chunks::<2>().0) {
        let pair = std::str::from_utf8(chunk).map_err(|_| invalid("invalid hex in SHA-256"))?;
        *slot =
            u8::from_str_radix(pair, 16).map_err(|_| invalid("invalid hex digit in SHA-256"))?;
    }
    Ok(out)
}

pub fn verify_archive_sha256(bytes: &[u8], expected: &[u8; 32]) -> io::Result<()> {
    let actual = ring::digest::digest(&ring::digest::SHA256, bytes);
    if actual.as_ref() == expected.as_slice() {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "agent-desktop archive SHA-256 mismatch",
        ))
    }
}

pub fn resolve_provision_source(
    asset: Option<&'static AgentDesktopAsset>,
    colocated_dir: Option<PathBuf>,
    bin_override: Option<&OsStr>,
    archive_override: Option<&OsStr>,
    sha256_override: Option<&str>,
    offline_or_isolated: bool,
) -> io::Result<ProvisionSource> {
    let Some(asset) = asset else {
        return Ok(ProvisionSource::UnsupportedPlatform);
    };
    if let Some(dir) = bin_override.filter(|v| !v.is_empty()) {
        let path = PathBuf::from(dir);
        let resolved = if path.file_name().is_some_and(|n| n == asset.main_binary) {
            path.parent().map_or(path.clone(), Path::to_path_buf)
        } else {
            path
        };
        return Ok(ProvisionSource::LocalDir(resolved));
    }
    if let Some(archive) = archive_override.filter(|v| !v.is_empty()) {
        let expected_sha256 = match sha256_override.map(str::trim).filter(|s| !s.is_empty()) {
            Some(hex) => parse_sha256_hex(hex)?,
            None => asset.sha256_bytes,
        };
        return Ok(ProvisionSource::LocalArchive {
            path: PathBuf::from(archive),
            expected_sha256,
        });
    }
    if let Some(dir) = colocated_dir {
        return Ok(ProvisionSource::ColocatedBundle(dir));
    }
    if offline_or_isolated {
        return Ok(ProvisionSource::SkippedOffline);
    }
    Ok(ProvisionSource::RemoteRelease(asset))
}

pub fn stage_agent_desktop(
    krill_exe: Option<&Path>,
    home: &Path,
) -> io::Result<Option<AgentDesktopReport>> {
    stage_agent_desktop_with_path(krill_exe, home, None)
}

pub fn stage_agent_desktop_with_path(
    krill_exe: Option<&Path>,
    home: &Path,
    search_path: Option<&OsStr>,
) -> io::Result<Option<AgentDesktopReport>> {
    let Some(asset) = current_agent_desktop_asset() else {
        return Ok(None);
    };
    let bin_override = std::env::var_os(ENV_BIN_OVERRIDE);
    let archive_override = std::env::var_os(ENV_ARCHIVE_OVERRIDE);
    let sha256_override = std::env::var(ENV_SHA256_OVERRIDE).ok();
    let has_override = bin_override.as_ref().is_some_and(|v| !v.is_empty())
        || archive_override.as_ref().is_some_and(|v| !v.is_empty());
    let bin_dir = crate::user_dirs::share_dir(home).join("bin");
    if !has_override && is_staged_version(&bin_dir, asset) {
        super::skills::ensure_directory_safe(&bin_dir)?;
        let lock_path = bin_dir.join(LOCK_FILE);
        if !super::skills::regular_or_missing(&lock_path)? {
            return Err(invalid("agent-desktop lock must not be a symlink"));
        }
        let staged_main = bin_dir.join(asset.main_binary);
        let staged_helper = asset.colocated_helper.map(|h| bin_dir.join(h));
        let link = ensure_agent_desktop_cli_link(home, &staged_main, search_path)?;
        return Ok(Some(AgentDesktopReport {
            executable: staged_main,
            helper: staged_helper,
            source: AgentDesktopSource::AlreadyStaged,
            link,
        }));
    }
    let colocated = find_colocated_dir(krill_exe, asset);
    let source = resolve_provision_source(
        Some(asset),
        colocated,
        bin_override.as_deref(),
        archive_override.as_deref(),
        sha256_override.as_deref(),
        true,
    )?;
    match source {
        ProvisionSource::SkippedOffline
        | ProvisionSource::UnsupportedPlatform
        | ProvisionSource::RemoteRelease(_) => Ok(None),
        ProvisionSource::LocalDir(dir) => {
            provision_from_source(home, asset, ProvisionSource::LocalDir(dir), search_path)
                .map(Some)
        }
        ProvisionSource::ColocatedBundle(dir) => provision_from_source(
            home,
            asset,
            ProvisionSource::ColocatedBundle(dir),
            search_path,
        )
        .map(Some),
        ProvisionSource::LocalArchive {
            path,
            expected_sha256,
        } => provision_from_source(
            home,
            asset,
            ProvisionSource::LocalArchive {
                path,
                expected_sha256,
            },
            search_path,
        )
        .map(Some),
    }
}

pub fn ensure_agent_desktop_installed(
    home: &Path,
    krill_exe: Option<&Path>,
) -> io::Result<AgentDesktopReport> {
    ensure_agent_desktop_installed_with_path(home, krill_exe, None)
}

pub fn ensure_agent_desktop_installed_with_path(
    home: &Path,
    krill_exe: Option<&Path>,
    search_path: Option<&OsStr>,
) -> io::Result<AgentDesktopReport> {
    let bin_dir = crate::user_dirs::share_dir(home).join("bin");
    let Some(asset) = current_agent_desktop_asset() else {
        return Ok(AgentDesktopReport {
            executable: bin_dir.join("agent-desktop"),
            helper: None,
            source: AgentDesktopSource::UnsupportedPlatform,
            link: AgentDesktopLinkStatus::NotApplicable,
        });
    };
    let bin_override = std::env::var_os(ENV_BIN_OVERRIDE);
    let archive_override = std::env::var_os(ENV_ARCHIVE_OVERRIDE);
    let sha256_override = std::env::var(ENV_SHA256_OVERRIDE).ok();
    let has_override = bin_override.as_ref().is_some_and(|v| !v.is_empty())
        || archive_override.as_ref().is_some_and(|v| !v.is_empty());

    super::skills::ensure_directory_safe(&bin_dir)?;
    fs::create_dir_all(&bin_dir)?;
    let lock_path = bin_dir.join(LOCK_FILE);
    if !super::skills::regular_or_missing(&lock_path)? {
        return Err(invalid("agent-desktop lock must not be a symlink"));
    }

    if !has_override && is_staged_version(&bin_dir, asset) {
        let staged_main = bin_dir.join(asset.main_binary);
        let staged_helper = asset.colocated_helper.map(|h| bin_dir.join(h));
        let link = ensure_agent_desktop_cli_link(home, &staged_main, search_path)?;
        return Ok(AgentDesktopReport {
            executable: staged_main,
            helper: staged_helper,
            source: AgentDesktopSource::AlreadyStaged,
            link,
        });
    }

    let offline_or_isolated = is_isolated_or_offline(home);
    let colocated = find_colocated_dir(krill_exe, asset);
    let source = resolve_provision_source(
        Some(asset),
        colocated,
        bin_override.as_deref(),
        archive_override.as_deref(),
        sha256_override.as_deref(),
        offline_or_isolated,
    )?;
    provision_from_source(home, asset, source, search_path)
}

fn is_isolated_or_offline(home: &Path) -> bool {
    if cfg!(test)
        || crate::error_reporting::is_test_process()
        || std::env::var_os("KRILL_TEST_OFFLINE").is_some_and(|v| !v.is_empty() && v != "0")
    {
        return true;
    }
    if let Some(override_dir) = crate::daemon::state_dir_override()
        && crate::daemon::default_state_dir()
            .as_deref()
            .is_none_or(|default| !crate::path::equivalent(default, Path::new(&override_dir)))
    {
        return true;
    }
    crate::os::home_dir()
        .as_deref()
        .is_none_or(|real| !crate::path::equivalent(real, home))
}

fn provision_from_source(
    home: &Path,
    asset: &'static AgentDesktopAsset,
    source: ProvisionSource,
    search_path: Option<&OsStr>,
) -> io::Result<AgentDesktopReport> {
    let bin_dir = crate::user_dirs::share_dir(home).join("bin");
    super::skills::ensure_directory_safe(&bin_dir)?;
    fs::create_dir_all(&bin_dir)?;
    let staged_main = bin_dir.join(asset.main_binary);
    let staged_helper = asset.colocated_helper.map(|h| bin_dir.join(h));

    match source {
        ProvisionSource::SkippedOffline => Ok(AgentDesktopReport {
            executable: staged_main,
            helper: staged_helper,
            source: AgentDesktopSource::SkippedOffline,
            link: AgentDesktopLinkStatus::NotApplicable,
        }),
        ProvisionSource::UnsupportedPlatform => Ok(AgentDesktopReport {
            executable: staged_main,
            helper: staged_helper,
            source: AgentDesktopSource::UnsupportedPlatform,
            link: AgentDesktopLinkStatus::NotApplicable,
        }),
        ProvisionSource::LocalDir(dir) => {
            let Some(_lock) = try_acquire_lock(&bin_dir)? else {
                return Ok(busy_report(staged_main, staged_helper));
            };
            stage_pair_from_dir(&dir, &bin_dir, asset, asset.version)?;
            let link = ensure_agent_desktop_cli_link(home, &staged_main, search_path)?;
            Ok(AgentDesktopReport {
                executable: staged_main,
                helper: staged_helper,
                source: AgentDesktopSource::LocalOverride,
                link,
            })
        }
        ProvisionSource::ColocatedBundle(dir) => {
            let Some(_lock) = try_acquire_lock(&bin_dir)? else {
                return Ok(busy_report(staged_main, staged_helper));
            };
            stage_pair_from_dir(&dir, &bin_dir, asset, asset.version)?;
            let link = ensure_agent_desktop_cli_link(home, &staged_main, search_path)?;
            Ok(AgentDesktopReport {
                executable: staged_main,
                helper: staged_helper,
                source: AgentDesktopSource::ColocatedBundle,
                link,
            })
        }
        ProvisionSource::LocalArchive {
            path,
            expected_sha256,
        } => {
            let bytes = read_bounded_archive(&path, MAX_AGENT_DESKTOP_ARCHIVE_BYTES)?;
            verify_archive_sha256(&bytes, &expected_sha256)?;
            let Some(_lock) = try_acquire_lock(&bin_dir)? else {
                return Ok(busy_report(staged_main, staged_helper));
            };
            extract_and_stage_archive(&bytes, &bin_dir, asset, asset.archive_name, asset.version)?;
            let link = ensure_agent_desktop_cli_link(home, &staged_main, search_path)?;
            Ok(AgentDesktopReport {
                executable: staged_main,
                helper: staged_helper,
                source: AgentDesktopSource::LocalOverride,
                link,
            })
        }
        ProvisionSource::RemoteRelease(pinned) => {
            let Some(_lock) = try_acquire_lock(&bin_dir)? else {
                return Ok(busy_report(staged_main, staged_helper));
            };
            if !is_staged_version(&bin_dir, pinned) {
                let bytes = download_release_archive(&bin_dir, pinned)?;
                verify_archive_sha256(&bytes, &pinned.sha256_bytes)?;
                extract_and_stage_archive(
                    &bytes,
                    &bin_dir,
                    pinned,
                    pinned.archive_name,
                    pinned.version,
                )?;
            }
            let link = ensure_agent_desktop_cli_link(home, &staged_main, search_path)?;
            Ok(AgentDesktopReport {
                executable: staged_main,
                helper: staged_helper,
                source: AgentDesktopSource::DownloadedRelease,
                link,
            })
        }
    }
}

fn busy_report(executable: PathBuf, helper: Option<PathBuf>) -> AgentDesktopReport {
    AgentDesktopReport {
        executable,
        helper,
        source: AgentDesktopSource::Busy,
        link: AgentDesktopLinkStatus::NotApplicable,
    }
}

fn try_acquire_lock(bin_dir: &Path) -> io::Result<Option<LockGuard>> {
    let lock_path = bin_dir.join(LOCK_FILE);
    if !super::skills::regular_or_missing(&lock_path)? {
        return Err(invalid("agent-desktop lock must not be a symlink"));
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    options.mode(0o600);
    let file = options.open(&lock_path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(LockGuard { _file: file })),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(error)) => Err(error),
    }
}

fn is_staged_version(bin_dir: &Path, asset: &AgentDesktopAsset) -> bool {
    fs::read_to_string(bin_dir.join(VERSION_STAMP_FILE))
        .is_ok_and(|version| version.trim() == asset.version)
        && has_pair_in_dir(bin_dir, asset)
}

fn is_regular_executable(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.file_type().is_symlink() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn find_colocated_dir(krill_exe: Option<&Path>, asset: &AgentDesktopAsset) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(exe) = krill_exe
        && let Some(parent) = exe.parent()
    {
        candidates.push(parent.to_path_buf());
        if let Some(contents) = parent.parent() {
            candidates.push(contents.join("Helpers"));
        }
    }
    if let Ok(current) = std::env::current_exe()
        && let Some(parent) = current.parent()
    {
        candidates.push(parent.to_path_buf());
        if let Some(contents) = parent.parent() {
            candidates.push(contents.join("Helpers"));
        }
    }
    candidates
        .into_iter()
        .find(|dir| has_pair_in_dir(dir, asset))
}

fn has_pair_in_dir(dir: &Path, asset: &AgentDesktopAsset) -> bool {
    is_regular_executable(&dir.join(asset.main_binary))
        && asset
            .colocated_helper
            .is_none_or(|helper| is_regular_executable(&dir.join(helper)))
}

fn stage_pair_from_dir(
    src_dir: &Path,
    bin_dir: &Path,
    asset: &AgentDesktopAsset,
    version: &str,
) -> io::Result<()> {
    let main_src = src_dir.join(asset.main_binary);
    if !is_regular_executable(&main_src) {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("missing {}", main_src.display()),
        ));
    }
    if let Some(helper) = asset.colocated_helper {
        let helper_src = src_dir.join(helper);
        if !is_regular_executable(&helper_src) {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("missing colocated helper {}", helper_src.display()),
            ));
        }
        atomic_copy_executable(&helper_src, &bin_dir.join(helper))?;
    }
    let staged_main = bin_dir.join(asset.main_binary);
    #[cfg(any(not(unix), test))]
    backfill_pre_sidecar_link_sha256(bin_dir, &staged_main)?;
    atomic_copy_executable(&main_src, &staged_main)?;
    write_version_stamp(bin_dir, version)
}

#[cfg(any(not(unix), test))]
fn backfill_pre_sidecar_link_sha256(bin_dir: &Path, staged_main: &Path) -> io::Result<()> {
    if read_link_sha256(bin_dir).is_some() {
        return Ok(());
    }
    if let Ok(meta) = fs::symlink_metadata(staged_main)
        && meta.is_file()
        && !meta.file_type().is_symlink()
        && let Ok(digest) = file_sha256(staged_main)
    {
        write_link_sha256(bin_dir, &digest)?;
    }
    Ok(())
}

fn atomic_copy_executable(src: &Path, dst: &Path) -> io::Result<()> {
    if !super::skills::regular_or_missing(dst)? {
        return Err(invalid("staged binary destination must not be a symlink"));
    }
    if fs::canonicalize(src).ok() == fs::canonicalize(dst).ok() && is_regular_executable(dst) {
        return Ok(());
    }
    let parent = dst
        .parent()
        .ok_or_else(|| invalid("staged binary has no parent directory"))?;
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".krill-ad-{}-{seq}.tmp", std::process::id()));
    fs::copy(src, &tmp)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))?;
    }
    let result = fs::rename(&tmp, dst);
    if result.is_err() {
        fs::remove_file(&tmp).ok();
    }
    result
}

fn write_version_stamp(bin_dir: &Path, version: &str) -> io::Result<()> {
    let stamp = bin_dir.join(VERSION_STAMP_FILE);
    if !super::skills::regular_or_missing(&stamp)? {
        return Err(invalid("version stamp must not be a symlink"));
    }
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = bin_dir.join(format!(".krill-ad-ver-{}-{seq}.tmp", std::process::id()));
    let mut file = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
    let write_res = file
        .write_all(format!("{version}\n").as_bytes())
        .and_then(|()| file.sync_all());
    drop(file);
    let rename_res = write_res.and_then(|()| fs::rename(&tmp, &stamp));
    if rename_res.is_err() {
        fs::remove_file(&tmp).ok();
    }
    rename_res
}

fn read_bounded_archive(path: &Path, max_bytes: u64) -> io::Result<Vec<u8>> {
    let file = File::open(path)?;
    let mut bytes = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > max_bytes {
        return Err(invalid("agent-desktop download exceeds size cap"));
    }
    Ok(bytes)
}

fn download_release_archive(bin_dir: &Path, asset: &AgentDesktopAsset) -> io::Result<Vec<u8>> {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_archive = bin_dir.join(format!(".krill-ad-dl-{}-{seq}.tar.gz", std::process::id()));
    let curl_status = crate::os::background_command("curl")
        .args([
            "-fsSL",
            "--retry",
            "2",
            "--connect-timeout",
            "10",
            "--max-time",
            "60",
            "-o",
        ])
        .arg(&tmp_archive)
        .arg(asset.url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .status();

    let downloaded = match curl_status {
        Ok(status) if status.success() && tmp_archive.is_file() => true,
        _ => {
            fs::remove_file(&tmp_archive).ok();
            crate::os::background_command("gh")
                .args([
                    "release",
                    "download",
                    AGENT_DESKTOP_TAG,
                    "--repo",
                    AGENT_DESKTOP_REPO,
                    "--pattern",
                    asset.archive_name,
                    "--output",
                ])
                .arg(&tmp_archive)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success() && tmp_archive.is_file())
        }
    };
    if !downloaded {
        fs::remove_file(&tmp_archive).ok();
        return Err(io::Error::other(format!(
            "failed to download {}",
            asset.url
        )));
    }
    let result = read_bounded_archive(&tmp_archive, MAX_AGENT_DESKTOP_ARCHIVE_BYTES);
    fs::remove_file(&tmp_archive).ok();
    result
}

fn extract_and_stage_archive(
    archive_bytes: &[u8],
    bin_dir: &Path,
    asset: &AgentDesktopAsset,
    archive_name: &str,
    version: &str,
) -> io::Result<()> {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let work_dir = bin_dir.join(format!(".krill-ad-extract-{}-{seq}", std::process::id()));
    fs::create_dir_all(&work_dir)?;
    let archive_path = work_dir.join(archive_name);
    let result = (|| {
        fs::write(&archive_path, archive_bytes)?;
        let mut tar = crate::os::background_command("tar");
        if cfg!(windows)
            && archive_path.parent() == Some(work_dir.as_path())
            && archive_path
                .file_name()
                .and_then(OsStr::to_str)
                .is_some_and(str::is_ascii)
        {
            tar.current_dir(&work_dir)
                .arg("-xzf")
                .arg(archive_path.file_name().unwrap_or_default())
                .arg("-C")
                .arg(".");
        } else {
            tar.arg("-xzf").arg(&archive_path).arg("-C").arg(&work_dir);
        }
        let out = tar.stdin(Stdio::null()).output()?;
        if !out.status.success() {
            return Err(io::Error::other(format!(
                "tar extraction failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        stage_pair_from_dir(&work_dir, bin_dir, asset, version)
    })();
    fs::remove_dir_all(&work_dir).ok();
    result
}

#[cfg(any(target_os = "macos", test))]
fn append_fallback_dirs(base: &OsStr, fallbacks: &[&Path]) -> std::ffi::OsString {
    let mut entries: Vec<PathBuf> = std::env::split_paths(base)
        .filter(|dir| !dir.as_os_str().is_empty())
        .collect();
    for fallback in fallbacks {
        if !fallback.as_os_str().is_empty() && !entries.iter().any(|existing| existing == fallback)
        {
            entries.push((*fallback).to_path_buf());
        }
    }
    std::env::join_paths(entries).unwrap_or_else(|_| base.to_os_string())
}

pub fn ensure_agent_desktop_cli_link(
    home: &Path,
    staged_main: &Path,
    search_path: Option<&OsStr>,
) -> io::Result<AgentDesktopLinkStatus> {
    let default_path;
    let path_env = if let Some(p) = search_path {
        p
    } else {
        let env_path = std::env::var_os("PATH").unwrap_or_default();
        #[cfg(all(target_os = "macos", not(test)))]
        {
            default_path = append_fallback_dirs(
                &env_path,
                &[Path::new("/opt/homebrew/bin"), Path::new("/usr/local/bin")],
            );
        }
        #[cfg(not(all(target_os = "macos", not(test))))]
        {
            default_path = env_path;
        }
        &default_path
    };
    let bin_name = staged_main
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("agent-desktop");
    let local_bin = home.join(".local/bin");
    let link_path = local_bin.join(bin_name);
    let staged_canon = fs::canonicalize(staged_main).ok();
    let link_canon = fs::canonicalize(&link_path).ok();

    if let Some(found) = crate::agent::which("agent-desktop", path_env) {
        let found_canon = fs::canonicalize(&found).ok();
        let is_ours = (staged_canon.is_some() && found_canon == staged_canon)
            || found == link_path
            || (link_canon.is_some() && found_canon == link_canon);
        if !is_ours {
            return Ok(AgentDesktopLinkStatus::ForeignPreserved(found));
        }
    }

    super::skills::ensure_directory_safe(&local_bin)?;
    fs::create_dir_all(&local_bin)?;

    #[cfg(unix)]
    {
        match fs::symlink_metadata(&link_path) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let raw = fs::read_link(&link_path)?;
                let target = if raw.is_absolute() {
                    raw
                } else {
                    local_bin.join(raw)
                };
                let target_canon = fs::canonicalize(&target).ok();
                let points_to_staged = target == staged_main
                    || (staged_canon.is_some() && target_canon == staged_canon);
                if points_to_staged && link_path.is_file() {
                    return Ok(AgentDesktopLinkStatus::Linked(link_path));
                }
                if target.starts_with(crate::user_dirs::share_dir(home))
                    || fs::metadata(&link_path).is_err()
                {
                    fs::remove_file(&link_path)?;
                } else {
                    return Ok(AgentDesktopLinkStatus::ForeignPreserved(link_path));
                }
            }
            Ok(_) => return Ok(AgentDesktopLinkStatus::ForeignPreserved(link_path)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        std::os::unix::fs::symlink(staged_main, &link_path)?;
        Ok(AgentDesktopLinkStatus::Linked(link_path))
    }

    #[cfg(not(unix))]
    {
        sync_copied_cli_link(home, staged_main, &link_path)
    }
}

#[cfg(any(not(unix), test))]
fn sync_copied_cli_link(
    home: &Path,
    staged_main: &Path,
    link_path: &Path,
) -> io::Result<AgentDesktopLinkStatus> {
    let bin_dir = crate::user_dirs::share_dir(home).join("bin");
    let staged_sha = file_sha256(staged_main)?;
    let recorded_sha = read_link_sha256(&bin_dir);

    match fs::symlink_metadata(link_path) {
        Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => {
            let Ok(existing_sha) = file_sha256(link_path) else {
                return Ok(AgentDesktopLinkStatus::ForeignPreserved(
                    link_path.to_path_buf(),
                ));
            };
            if existing_sha == staged_sha {
                if recorded_sha != Some(staged_sha) {
                    write_link_sha256(&bin_dir, &staged_sha)?;
                }
                return Ok(AgentDesktopLinkStatus::Linked(link_path.to_path_buf()));
            }
            if recorded_sha != Some(existing_sha) {
                return Ok(AgentDesktopLinkStatus::ForeignPreserved(
                    link_path.to_path_buf(),
                ));
            }
        }
        Ok(_) => {
            return Ok(AgentDesktopLinkStatus::ForeignPreserved(
                link_path.to_path_buf(),
            ));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }

    atomic_copy_executable(staged_main, link_path)?;
    write_link_sha256(&bin_dir, &staged_sha)?;
    Ok(AgentDesktopLinkStatus::Linked(link_path.to_path_buf()))
}

#[cfg(any(not(unix), test))]
fn file_sha256(path: &Path) -> io::Result<[u8; 32]> {
    let mut file = File::open(path)?;
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = [0u8; 8192];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        ctx.update(
            buf.get(..n)
                .ok_or_else(|| io::Error::other("invalid read size"))?,
        );
    }
    let digest = ctx.finish();
    <[u8; 32]>::try_from(digest.as_ref())
        .map_err(|_| io::Error::other("unexpected SHA-256 digest length"))
}

#[cfg(any(not(unix), test))]
fn read_link_sha256(bin_dir: &Path) -> Option<[u8; 32]> {
    let stamp = bin_dir.join(CLI_LINK_SHA256_FILE);
    if !super::skills::regular_or_missing(&stamp).ok()? {
        return None;
    }
    let text = fs::read_to_string(&stamp).ok()?;
    parse_sha256_hex(&text).ok()
}

#[cfg(any(not(unix), test))]
fn write_link_sha256(bin_dir: &Path, digest: &[u8; 32]) -> io::Result<()> {
    use std::fmt::Write as _;

    super::skills::ensure_directory_safe(bin_dir)?;
    fs::create_dir_all(bin_dir)?;
    let stamp = bin_dir.join(CLI_LINK_SHA256_FILE);
    if !super::skills::regular_or_missing(&stamp)? {
        return Err(invalid("agent-desktop link digest must not be a symlink"));
    }
    let mut hex = String::with_capacity(65);
    for byte in digest {
        write!(hex, "{byte:02x}").map_err(io::Error::other)?;
    }
    hex.push('\n');
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = bin_dir.join(format!(".krill-ad-link-{}-{seq}.tmp", std::process::id()));
    let mut file = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
    let write_res = file
        .write_all(hex.as_bytes())
        .and_then(|()| file.sync_all());
    drop(file);
    let rename_res = write_res.and_then(|()| fs::rename(&tmp, &stamp));
    if rename_res.is_err() {
        fs::remove_file(&tmp).ok();
    }
    rename_res
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_home(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("krill-ad-test-{tag}-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn pinned_assets_carry_their_version_and_hashes() {
        assert_eq!(PINNED_ASSETS.len(), 6);
        for asset in PINNED_ASSETS {
            let parsed = parse_sha256_hex(asset.sha256_hex).unwrap();
            assert_eq!(parsed, asset.sha256_bytes, "{}", asset.archive_name);
            assert!(asset.url.ends_with(asset.archive_name));
            assert!(
                asset
                    .url
                    .contains(&format!("/releases/download/{AGENT_DESKTOP_TAG}/")),
                "{}",
                asset.url
            );
            assert_eq!(asset.version, AGENT_DESKTOP_VERSION);
        }
    }

    #[test]
    #[cfg(unix)]
    fn only_the_pinned_version_counts_as_installed() {
        use std::os::unix::fs::PermissionsExt as _;

        let home = temp_home("pinned-only");
        let asset = current_agent_desktop_asset().unwrap();
        let bin_dir = crate::user_dirs::share_dir(&home).join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        for name in std::iter::once(asset.main_binary).chain(asset.colocated_helper) {
            let path = bin_dir.join(name);
            fs::write(&path, b"#!/bin/sh\n").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::write(bin_dir.join(".agent-desktop.checked"), "0\n").unwrap();

        fs::write(bin_dir.join(VERSION_STAMP_FILE), "9.9.9\n").unwrap();
        let report =
            ensure_agent_desktop_installed_with_path(&home, None, Some(OsStr::new(""))).unwrap();
        assert_ne!(
            report.source,
            AgentDesktopSource::AlreadyStaged,
            "a version not pinned in source must not be trusted"
        );

        fs::write(
            bin_dir.join(VERSION_STAMP_FILE),
            format!("{AGENT_DESKTOP_VERSION}\n"),
        )
        .unwrap();
        let report =
            ensure_agent_desktop_installed_with_path(&home, None, Some(OsStr::new(""))).unwrap();
        assert_eq!(report.source, AgentDesktopSource::AlreadyStaged);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn verify_archive_sha256_accepts_matching_and_rejects_tampered_bytes() {
        let payload = b"agent-desktop-test-archive-payload";
        let digest = ring::digest::digest(&ring::digest::SHA256, payload);
        let mut expected = [0u8; 32];
        expected.copy_from_slice(digest.as_ref());
        verify_archive_sha256(payload, &expected).unwrap();

        let mut tampered = expected;
        *tampered.first_mut().unwrap() ^= 0xff;
        let err = verify_archive_sha256(payload, &tampered).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn resolve_provision_source_honors_override_precedence_and_offline_gate() {
        let asset = PINNED_ASSETS.first().unwrap();
        let src = resolve_provision_source(
            Some(asset),
            Some(PathBuf::from("/bundle/Helpers")),
            Some(OsStr::new("/custom/bin/agent-desktop")),
            Some(OsStr::new("/custom/archive.tar.gz")),
            None,
            true,
        )
        .unwrap();
        assert_eq!(src, ProvisionSource::LocalDir(PathBuf::from("/custom/bin")));

        let archive_src = resolve_provision_source(
            Some(asset),
            Some(PathBuf::from("/bundle/Helpers")),
            None,
            Some(OsStr::new("/custom/archive.tar.gz")),
            None,
            true,
        )
        .unwrap();
        assert_eq!(
            archive_src,
            ProvisionSource::LocalArchive {
                path: PathBuf::from("/custom/archive.tar.gz"),
                expected_sha256: asset.sha256_bytes,
            }
        );

        let bundle_src = resolve_provision_source(
            Some(asset),
            Some(PathBuf::from("/bundle/Helpers")),
            None,
            None,
            None,
            true,
        )
        .unwrap();
        assert_eq!(
            bundle_src,
            ProvisionSource::ColocatedBundle(PathBuf::from("/bundle/Helpers"))
        );

        let offline = resolve_provision_source(Some(asset), None, None, None, None, true).unwrap();
        assert_eq!(offline, ProvisionSource::SkippedOffline);

        let remote = resolve_provision_source(Some(asset), None, None, None, None, false).unwrap();
        assert_eq!(remote, ProvisionSource::RemoteRelease(asset));
    }

    #[test]
    #[cfg(unix)]
    fn archive_provisioning_stages_colocated_helper_links_path_and_preserves_foreign_cli() {
        use std::os::unix::fs::PermissionsExt as _;
        use std::process::Command;

        let root = temp_home("archive-stage");
        let home = root.join("home");
        let src_tar_dir = root.join("tar-src");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&src_tar_dir).unwrap();

        let asset = current_agent_desktop_asset().unwrap();
        let main_path = src_tar_dir.join(asset.main_binary);
        fs::write(
            &main_path,
            format!("#!/bin/sh\necho {AGENT_DESKTOP_VERSION}\n"),
        )
        .unwrap();
        fs::set_permissions(&main_path, fs::Permissions::from_mode(0o755)).unwrap();

        if let Some(helper) = asset.colocated_helper {
            let helper_path = src_tar_dir.join(helper);
            fs::write(&helper_path, b"#!/bin/sh\nexit 0\n").unwrap();
            fs::set_permissions(&helper_path, fs::Permissions::from_mode(0o755)).unwrap();
        }

        let archive_path = root.join(asset.archive_name);
        let mut tar_cmd = Command::new("tar");
        tar_cmd
            .arg("-czf")
            .arg(&archive_path)
            .arg("-C")
            .arg(&src_tar_dir)
            .arg(asset.main_binary);
        if let Some(helper) = asset.colocated_helper {
            tar_cmd.arg(helper);
        }
        assert!(tar_cmd.status().unwrap().success());

        let archive_bytes = fs::read(&archive_path).unwrap();
        let digest = ring::digest::digest(&ring::digest::SHA256, &archive_bytes);
        let mut expected_sha = [0u8; 32];
        expected_sha.copy_from_slice(digest.as_ref());

        let mut bad_sha = expected_sha;
        *bad_sha.first_mut().unwrap() ^= 1;
        let bad = provision_from_source(
            &home,
            asset,
            ProvisionSource::LocalArchive {
                path: archive_path.clone(),
                expected_sha256: bad_sha,
            },
            Some(OsStr::new("")),
        );
        assert!(bad.is_err());

        let report = provision_from_source(
            &home,
            asset,
            ProvisionSource::LocalArchive {
                path: archive_path,
                expected_sha256: expected_sha,
            },
            Some(OsStr::new("")),
        )
        .unwrap();
        assert_eq!(report.source, AgentDesktopSource::LocalOverride);
        assert!(is_regular_executable(&report.executable));
        if let Some(helper_path) = &report.helper {
            assert!(is_regular_executable(helper_path));
            assert_eq!(helper_path.parent(), report.executable.parent());
        }
        let link_path = home.join(".local/bin").join(asset.main_binary);
        assert_eq!(
            report.link,
            AgentDesktopLinkStatus::Linked(link_path.clone())
        );
        assert_eq!(
            fs::canonicalize(&link_path).unwrap(),
            fs::canonicalize(&report.executable).unwrap()
        );

        let foreign_dir = root.join("foreign-bin");
        fs::create_dir_all(&foreign_dir).unwrap();
        let foreign_bin = foreign_dir.join(asset.main_binary);
        fs::write(&foreign_bin, b"#!/bin/sh\necho foreign\n").unwrap();
        fs::set_permissions(&foreign_bin, fs::Permissions::from_mode(0o755)).unwrap();
        let foreign_status =
            ensure_agent_desktop_cli_link(&home, &report.executable, Some(foreign_dir.as_os_str()))
                .unwrap();
        assert_eq!(
            foreign_status,
            AgentDesktopLinkStatus::ForeignPreserved(foreign_bin)
        );

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stage_agent_desktop_skips_recopy_when_colocated_version_is_already_staged() {
        let root = temp_home("colocated-idempotent");
        let home = root.join("home");
        let bundle = root.join("bundle");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&bundle).unwrap();

        let Some(asset) = current_agent_desktop_asset() else {
            fs::remove_dir_all(root).ok();
            return;
        };
        let fake_krill = bundle.join(if cfg!(windows) {
            "krilld.exe"
        } else {
            "krilld"
        });
        fs::write(&fake_krill, b"krilld").unwrap();
        for name in std::iter::once(asset.main_binary).chain(asset.colocated_helper) {
            let path = bundle.join(name);
            fs::write(&path, b"colocated-binary-payload").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
        }

        let first = stage_agent_desktop(Some(&fake_krill), &home)
            .unwrap()
            .unwrap();
        assert_eq!(first.source, AgentDesktopSource::ColocatedBundle);

        let seq_before = TEMP_SEQ.load(Ordering::Relaxed);
        let second = stage_agent_desktop(Some(&fake_krill), &home)
            .unwrap()
            .unwrap();
        assert_eq!(second.source, AgentDesktopSource::AlreadyStaged);
        assert_eq!(
            TEMP_SEQ.load(Ordering::Relaxed),
            seq_before,
            "already-staged binary must not be copied or rewritten again"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn copied_cli_link_upgrades_krill_managed_copy_and_preserves_foreign_binary() {
        let root = temp_home("copied-cli-upgrade");
        let home = root.join("home");
        let bin_dir = crate::user_dirs::share_dir(&home).join("bin");
        let local_bin = home.join(".local/bin");
        fs::create_dir_all(&bin_dir).unwrap();
        fs::create_dir_all(&local_bin).unwrap();

        let staged_main = bin_dir.join("agent-desktop.exe");
        let link_path = local_bin.join("agent-desktop.exe");
        fs::write(&staged_main, b"agent-desktop-v1").unwrap();

        assert_eq!(
            sync_copied_cli_link(&home, &staged_main, &link_path).unwrap(),
            AgentDesktopLinkStatus::Linked(link_path.clone())
        );
        assert_eq!(fs::read(&link_path).unwrap(), b"agent-desktop-v1");
        assert!(bin_dir.join(CLI_LINK_SHA256_FILE).is_file());

        // Re-syncing identical version must not rewrite link or sidecar.
        let seq_before = TEMP_SEQ.load(Ordering::Relaxed);
        assert_eq!(
            sync_copied_cli_link(&home, &staged_main, &link_path).unwrap(),
            AgentDesktopLinkStatus::Linked(link_path.clone())
        );
        assert_eq!(TEMP_SEQ.load(Ordering::Relaxed), seq_before);

        // Upgrading staged binary overwrites Krill's prior copy because the sidecar matches.
        fs::write(&staged_main, b"agent-desktop-v2-upgraded").unwrap();
        assert_eq!(
            sync_copied_cli_link(&home, &staged_main, &link_path).unwrap(),
            AgentDesktopLinkStatus::Linked(link_path.clone())
        );
        assert_eq!(fs::read(&link_path).unwrap(), b"agent-desktop-v2-upgraded");

        // Pre-sidecar copy matching current staged binary backfills ownership for the next upgrade.
        fs::remove_file(bin_dir.join(CLI_LINK_SHA256_FILE)).unwrap();
        assert_eq!(
            sync_copied_cli_link(&home, &staged_main, &link_path).unwrap(),
            AgentDesktopLinkStatus::Linked(link_path.clone())
        );
        fs::write(&staged_main, b"agent-desktop-v3-after-backfill").unwrap();
        assert_eq!(
            sync_copied_cli_link(&home, &staged_main, &link_path).unwrap(),
            AgentDesktopLinkStatus::Linked(link_path.clone())
        );
        assert_eq!(
            fs::read(&link_path).unwrap(),
            b"agent-desktop-v3-after-backfill"
        );

        // User-replaced foreign binary at link_path must never be overwritten.
        fs::write(&link_path, b"user-custom-agent-desktop").unwrap();
        fs::write(&staged_main, b"agent-desktop-v4").unwrap();
        assert_eq!(
            sync_copied_cli_link(&home, &staged_main, &link_path).unwrap(),
            AgentDesktopLinkStatus::ForeignPreserved(link_path.clone())
        );
        assert_eq!(fs::read(&link_path).unwrap(), b"user-custom-agent-desktop");

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stage_pair_from_dir_backfills_pre_sidecar_digest_for_windows_upgrade() {
        let root = temp_home("pre-sidecar-upgrade");
        let home = root.join("home");
        let bin_dir = crate::user_dirs::share_dir(&home).join("bin");
        let local_bin = home.join(".local/bin");
        let src_v2 = root.join("src-v2");
        fs::create_dir_all(&bin_dir).unwrap();
        fs::create_dir_all(&local_bin).unwrap();
        fs::create_dir_all(&src_v2).unwrap();

        let win_asset = PINNED_ASSETS
            .iter()
            .find(|a| a.target == AgentDesktopTarget::WindowsX64)
            .unwrap();
        let staged_main = bin_dir.join(win_asset.main_binary);
        let link_path = local_bin.join(win_asset.main_binary);

        // Pre-PC-20 Windows install: v1 staged + copied to ~/.local/bin, no sidecar file yet.
        fs::write(&staged_main, b"agent-desktop-v1-legacy").unwrap();
        fs::write(&link_path, b"agent-desktop-v1-legacy").unwrap();
        assert!(!bin_dir.join(CLI_LINK_SHA256_FILE).exists());

        // Stage v2 over staged_main; backfill must record v1's SHA-256 before overwriting.
        let src_main = src_v2.join(win_asset.main_binary);
        fs::write(&src_main, b"agent-desktop-v2-new").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&src_main, fs::Permissions::from_mode(0o755)).unwrap();
        }
        stage_pair_from_dir(&src_v2, &bin_dir, win_asset, "2.0.0").unwrap();
        assert_eq!(fs::read(&staged_main).unwrap(), b"agent-desktop-v2-new");
        assert!(bin_dir.join(CLI_LINK_SHA256_FILE).is_file());

        // Now sync_copied_cli_link recognizes v1 in link_path via backfilled sidecar and upgrades it.
        assert_eq!(
            sync_copied_cli_link(&home, &staged_main, &link_path).unwrap(),
            AgentDesktopLinkStatus::Linked(link_path.clone())
        );
        assert_eq!(fs::read(&link_path).unwrap(), b"agent-desktop-v2-new");

        // Pre-sidecar foreign binary at link_path must still be preserved when staged upgrades.
        fs::remove_file(bin_dir.join(CLI_LINK_SHA256_FILE)).unwrap();
        fs::write(&link_path, b"foreign-user-binary").unwrap();
        fs::write(&src_main, b"agent-desktop-v3-new").unwrap();
        stage_pair_from_dir(&src_v2, &bin_dir, win_asset, "3.0.0").unwrap();
        assert_eq!(
            sync_copied_cli_link(&home, &staged_main, &link_path).unwrap(),
            AgentDesktopLinkStatus::ForeignPreserved(link_path.clone())
        );
        assert_eq!(fs::read(&link_path).unwrap(), b"foreign-user-binary");

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn append_fallback_dirs_preserves_order_and_appends_missing_without_duplicates() {
        let base = std::env::join_paths([
            Path::new("/usr/bin"),
            Path::new("/opt/homebrew/bin"),
            Path::new("/bin"),
        ])
        .unwrap();
        let merged = append_fallback_dirs(
            &base,
            &[
                Path::new("/opt/homebrew/bin"),
                Path::new("/usr/local/bin"),
                Path::new("/usr/local/bin"),
            ],
        );
        let dirs: Vec<PathBuf> = std::env::split_paths(&merged).collect();
        assert_eq!(
            dirs,
            vec![
                PathBuf::from("/usr/bin"),
                PathBuf::from("/opt/homebrew/bin"),
                PathBuf::from("/bin"),
                PathBuf::from("/usr/local/bin"),
            ]
        );

        let from_empty = append_fallback_dirs(
            OsStr::new(""),
            &[Path::new("/opt/homebrew/bin"), Path::new("/usr/local/bin")],
        );
        let empty_dirs: Vec<PathBuf> = std::env::split_paths(&from_empty).collect();
        assert_eq!(
            empty_dirs,
            vec![
                PathBuf::from("/opt/homebrew/bin"),
                PathBuf::from("/usr/local/bin"),
            ]
        );
    }

    #[test]
    #[cfg(unix)]
    fn foreign_binary_on_search_path_prevents_creating_local_bin_link() {
        use std::os::unix::fs::PermissionsExt as _;

        let root = temp_home("foreign-no-link");
        let home = root.join("home");
        let bin_dir = crate::user_dirs::share_dir(&home).join("bin");
        let foreign_dir = root.join("homebrew-bin");
        fs::create_dir_all(&bin_dir).unwrap();
        fs::create_dir_all(&foreign_dir).unwrap();

        let asset = current_agent_desktop_asset().unwrap();
        for name in std::iter::once(asset.main_binary).chain(asset.colocated_helper) {
            let path = bin_dir.join(name);
            fs::write(&path, b"#!/bin/sh\necho staged\n").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::write(
            bin_dir.join(VERSION_STAMP_FILE),
            format!("{AGENT_DESKTOP_VERSION}\n"),
        )
        .unwrap();

        let foreign_bin = foreign_dir.join(asset.main_binary);
        fs::write(&foreign_bin, b"#!/bin/sh\necho homebrew\n").unwrap();
        fs::set_permissions(&foreign_bin, fs::Permissions::from_mode(0o755)).unwrap();

        let link_path = home.join(".local/bin").join(asset.main_binary);
        assert!(!link_path.exists());

        let status = ensure_agent_desktop_cli_link(
            &home,
            &bin_dir.join(asset.main_binary),
            Some(foreign_dir.as_os_str()),
        )
        .unwrap();
        assert_eq!(
            status,
            AgentDesktopLinkStatus::ForeignPreserved(foreign_bin.clone())
        );
        assert!(
            fs::symlink_metadata(&link_path).is_err(),
            "~/.local/bin/agent-desktop must not be created when foreign CLI exists on PATH"
        );

        let staged_report =
            stage_agent_desktop_with_path(None, &home, Some(foreign_dir.as_os_str()))
                .unwrap()
                .unwrap();
        assert_eq!(staged_report.source, AgentDesktopSource::AlreadyStaged);
        assert_eq!(
            staged_report.link,
            AgentDesktopLinkStatus::ForeignPreserved(foreign_bin)
        );
        assert!(fs::symlink_metadata(&link_path).is_err());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn local_bin_symlink_to_foreign_binary_is_preserved_without_overwriting() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};

        let root = temp_home("foreign-symlink");
        let home = root.join("home");
        let bin_dir = crate::user_dirs::share_dir(&home).join("bin");
        let local_bin = home.join(".local/bin");
        let foreign_dir = root.join("custom-bin");
        fs::create_dir_all(&bin_dir).unwrap();
        fs::create_dir_all(&local_bin).unwrap();
        fs::create_dir_all(&foreign_dir).unwrap();

        let asset = current_agent_desktop_asset().unwrap();
        let staged_main = bin_dir.join(asset.main_binary);
        fs::write(&staged_main, b"#!/bin/sh\necho staged\n").unwrap();
        fs::set_permissions(&staged_main, fs::Permissions::from_mode(0o755)).unwrap();

        let foreign_bin = foreign_dir.join(asset.main_binary);
        fs::write(&foreign_bin, b"#!/bin/sh\necho foreign\n").unwrap();
        fs::set_permissions(&foreign_bin, fs::Permissions::from_mode(0o755)).unwrap();

        let link_path = local_bin.join(asset.main_binary);
        symlink(&foreign_bin, &link_path).unwrap();

        for search_path in [OsStr::new(""), local_bin.as_os_str()] {
            let status =
                ensure_agent_desktop_cli_link(&home, &staged_main, Some(search_path)).unwrap();
            assert_eq!(
                status,
                AgentDesktopLinkStatus::ForeignPreserved(link_path.clone())
            );
            assert_eq!(fs::read_link(&link_path).unwrap(), foreign_bin);
        }

        fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(all(test, windows))]
#[test]
fn windows_extract_archive_in_unicode_directory() {
    let root = std::env::temp_dir().join(format!("krill 한글 경로 tar {}", std::process::id()));
    let source = root.join("source");
    let bin = root.join("bin");
    fs::create_dir_all(&source).unwrap();
    fs::create_dir_all(&bin).unwrap();
    let asset = current_agent_desktop_asset().unwrap();
    fs::write(source.join(asset.main_binary), b"test executable").unwrap();
    let status = std::process::Command::new("tar")
        .current_dir(&root)
        .args(["-czf", "archive.tar.gz", "-C", "source", asset.main_binary])
        .status()
        .unwrap();
    assert!(status.success());
    let bytes = fs::read(root.join("archive.tar.gz")).unwrap();
    extract_and_stage_archive(&bytes, &bin, asset, asset.archive_name, asset.version).unwrap();
    assert_eq!(
        fs::read(bin.join(asset.main_binary)).unwrap(),
        b"test executable"
    );
    fs::remove_dir_all(root).unwrap();
}
