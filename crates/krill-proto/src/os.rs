//! `std::os::unix`의 `fs`·`net`·`ffi` 대역(M11 Windows 포팅). 하위 크레이트는 import 경로만 바꾼다.
//!
//! - Unix: `std::os::unix` 재수출이라 동작이 바이트 단위로 같다.
//! - Windows: 쓰기 측 `mode`(`OpenOptionsExt`·`DirBuilderExt`)는 no-op이다. 비공개 권한은 `%LOCALAPPDATA%`
//!   ACL 상속에 맡긴다(추정, 명시 DACL은 후속 작업). `net`은 `AF_UNIX`(`uds_windows`), `ffi`는 OS 인코딩 바이트
//!   (`as_encoded_bytes`, 올바른 유니코드면 UTF-8과 같다).
//! - 넣지 않는 것: 읽기 측(실행 비트·소유자, `PermissionsExt`·`MetadataExt`), `Permissions::from_mode`(Windows는
//!   빈 `Permissions`를 만들 수 없다), `symlink`(파일·디렉터리 구분과 권한이 다르다). 호출처가 cfg로 분기한다.

/// Native user home. Windows providers use `USERPROFILE`, including when Git Bash sets a different `HOME`.
pub fn home_dir() -> Option<std::path::PathBuf> {
    #[cfg(windows)]
    let key = "USERPROFILE";
    #[cfg(not(windows))]
    let key = "HOME";
    std::env::var_os(key)
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
}

/// macOS: `launchctl managername`이 실행됐는데 거절되면 이 프로세스의 Mach bootstrap 포트가 죽은 것이다.
/// loginwindow가 다시 떠 `gui/<uid>`가 새로 생긴 뒤에도 옛 도메인에 남은 프로세스가 그렇다. 이런 프로세스와 그 자식은
/// `trustd` 같은 시스템 서비스에 닿지 못해 Go 바이너리가 `x509: OSStatus -26276`으로 TLS 검증에 실패하고
/// (2026-11-20, curl은 정상), 창도 못 연다. 실행 자체를 못 했거나 3초 안에 끝나지 않으면 판단하지 않는다(`false`).
#[cfg(target_os = "macos")]
pub fn bootstrap_dead() -> bool {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let Ok(mut child) = std::process::Command::new("/bin/launchctl")
        .arg("managername")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return !status.success(),
            Ok(None) if started.elapsed() < Duration::from_secs(3) => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                child.kill().ok();
                child.wait().ok();
                return false;
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub fn bootstrap_dead() -> bool {
    false
}

/// Background CLI work must not allocate a Windows console, including npm `.cmd` launchers.
pub fn background_command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    configure_background(&mut command);
    command
}

/// Keep a configured command's arguments/environment while hiding its Windows console.
pub fn configure_background(command: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    #[cfg(not(windows))]
    let _ = command;
}

/// Stop a timed-out child and reap it. On Windows a `.cmd` shim's `cmd.exe` is the child and
/// node is its grandchild, so the whole tree is ended first (`taskkill /T /F`, as the app's
/// install runner does). Unix keeps plain `kill`.
pub fn kill_tree(child: &mut std::process::Child) {
    #[cfg(windows)]
    if let Ok(mut task) = background_command("taskkill.exe")
        .args(["/PID", &child.id().to_string(), "/T", "/F"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        let deadline = std::time::Instant::now().checked_add(std::time::Duration::from_secs(3));
        while matches!(task.try_wait(), Ok(None))
            && deadline.is_some_and(|deadline| std::time::Instant::now() < deadline)
        {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        task.kill().ok();
        task.wait().ok();
    }
    child.kill().ok();
    child.wait().ok();
}

/// [`std::fs::canonicalize`] without the Win32 verbatim prefix (`\\?\C:\x` → `C:\x`), so it agrees with
/// shell-reported cwds and stays readable on other hosts' sidebars. Identity wrapper on Unix.
pub fn canonicalize(path: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    std::fs::canonicalize(path).map(|path| shell_path(&path))
}

/// Replaces `path` with `bytes` (0600) so a crash or power loss leaves either the old or the new
/// content, never a truncated file. Creates missing parent directories as 0700.
///
/// # Errors
/// Creating the parent, writing or syncing the temporary file, or the rename fails.
pub fn write_atomic_0600(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    write_atomic(path, bytes, 0o600)
}

/// [`write_atomic_0600`] with an explicit Unix mode, for user files whose permissions must survive.
///
/// # Errors
/// Same as [`write_atomic_0600`].
pub fn write_atomic(path: &std::path::Path, bytes: &[u8], mode: u32) -> std::io::Result<()> {
    use fs::{DirBuilderExt as _, OpenOptionsExt as _};
    use std::io::Write as _;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)?;
    let mut name = std::ffi::OsString::from(".");
    name.push(path.file_name().unwrap_or_default());
    name.push(format!(
        ".tmp.{}.{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let tmp = parent.join(name);
    let written = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&tmp)?;
        // `mode` above is masked by the umask; user files must keep their exact bits.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            file.set_permissions(std::fs::Permissions::from_mode(mode))?;
        }
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, path)
    })();
    if written.is_err() {
        std::fs::remove_file(&tmp).ok();
        return written;
    }
    // The rename itself is durable only once the directory entry is flushed. Windows cannot open
    // directories as files.
    #[cfg(unix)]
    std::fs::File::open(parent)?.sync_all()?;
    Ok(())
}

#[cfg(any(windows, test))]
fn is_windows_verbatim_only_name(text: &str) -> bool {
    let stem = text
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ');
    let upper = stem.to_ascii_uppercase();
    text.ends_with(['.', ' '])
        || text.contains(['/', '<', '>', ':', '"', '|', '?', '*'])
        || text.chars().any(char::is_control)
        || matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|prefix| {
            upper.strip_prefix(prefix).is_some_and(|n| {
                matches!(
                    n,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
        })
}

/// Use ordinary DOS/UNC paths for shell working directories and arguments. A Windows
/// verbatim prefix from canonicalization makes `cmd.exe` treat a local drive as UNC
/// and silently change to the Windows directory. Other device namespaces are preserved.
/// This only changes the representation and does not resolve or access the path.
pub fn shell_path(path: &std::path::Path) -> std::path::PathBuf {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt as _;
        let ordinary = crate::daemon::executable_path(path);
        // Preserve names that only the verbatim namespace can represent, and
        // long paths that would otherwise acquire the Win32 MAX_PATH limit.
        if ordinary.as_os_str().encode_wide().count() >= 260
            || path.components().any(|part| {
                let name = match part {
                    std::path::Component::Normal(name) => name,
                    std::path::Component::CurDir | std::path::Component::ParentDir => return true,
                    _ => return false,
                };
                is_windows_verbatim_only_name(&name.to_string_lossy())
            })
        {
            return path.to_owned();
        }
        ordinary
    }
    #[cfg(not(windows))]
    path.to_owned()
}

/// Append standard per-user Windows CLI install folders (`%USERPROFILE%\.local\bin`,
/// `%LOCALAPPDATA%\agy\bin`, `%APPDATA%\npm`, etc.) that exist on disk when Explorer's
/// inherited `PATH` omits them (e.g. CLIs installed via PowerShell `$PROFILE` or before relogin).
#[must_use]
pub fn augment_windows_path(path: Option<&std::ffi::OsStr>) -> Option<std::ffi::OsString> {
    let user_profile = std::env::var_os("USERPROFILE")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from);
    let local_app_data = std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| user_profile.as_ref().map(|h| h.join(r"AppData\Local")));
    let app_data = std::env::var_os("APPDATA")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| user_profile.as_ref().map(|h| h.join(r"AppData\Roaming")));
    augment_windows_path_with(
        path,
        user_profile.as_deref(),
        local_app_data.as_deref(),
        app_data.as_deref(),
    )
}

/// Testable implementation of [`augment_windows_path`] with explicit root directories.
#[must_use]
pub fn augment_windows_path_with(
    path: Option<&std::ffi::OsStr>,
    user_profile: Option<&std::path::Path>,
    local_app_data: Option<&std::path::Path>,
    app_data: Option<&std::path::Path>,
) -> Option<std::ffi::OsString> {
    let mut entries: Vec<std::path::PathBuf> = path
        .map(std::env::split_paths)
        .into_iter()
        .flatten()
        .filter(|p| !p.as_os_str().is_empty())
        .collect();
    let mut candidates = Vec::new();
    if let Some(home) = user_profile {
        candidates.extend([
            home.join(".local").join("bin"),
            home.join(".opencode").join("bin"),
            home.join(".cargo").join("bin"),
            home.join("scoop").join("shims"),
        ]);
    }
    if let Some(local) = local_app_data {
        candidates.extend([
            local.join("agy").join("bin"),
            local.join("Programs").join("Antigravity").join("bin"),
            local.join("Programs").join("cursor-agent"),
            local.join("cursor-agent"),
            local.join("Microsoft").join("WinGet").join("Links"),
        ]);
    }
    if let Some(roaming) = app_data {
        candidates.push(roaming.join("npm"));
    }
    let norm = |p: &std::path::Path| {
        p.to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_ascii_lowercase()
    };
    for cand in candidates {
        if !cand.is_dir() {
            continue;
        }
        let cand_norm = norm(&cand);
        if !entries.iter().any(|existing| norm(existing) == cand_norm) {
            entries.push(cand);
        }
    }
    if entries.is_empty() {
        return None;
    }
    std::env::join_paths(entries).ok().or_else(|| {
        path.filter(|p| !p.is_empty())
            .map(std::ffi::OsStr::to_owned)
    })
}

#[cfg(unix)]
pub use std::os::unix::{ffi, fs, net};

/// Creates an unnamed connected pair of `AF_UNIX` sockets without panicking.
///
/// - Unix: delegates directly to [`std::os::unix::net::UnixStream::pair`].
/// - Windows: avoids `uds_windows::UnixStream::pair()` (which unwraps `UnixListener::bind` and
///   ignores `KRILL_SOCKET_DIR`), binding a short unique socket under `KRILL_SOCKET_DIR` (when
///   valid and absolute) or `std::env::temp_dir()` and removing the socket file on return.
///
/// # Errors
/// Returns an `io::Error` if no usable socket directory fits within `SUN_PATH_MAX` or if
/// creating, binding, connecting, or accepting the local socket pair fails.
pub fn socket_pair() -> std::io::Result<(net::UnixStream, net::UnixStream)> {
    #[cfg(unix)]
    {
        std::os::unix::net::UnixStream::pair()
    }
    #[cfg(windows)]
    {
        windows_socket_pair()
    }
}

#[cfg(any(windows, test))]
fn windows_socket_pair_dirs(
    override_dir: Option<&std::ffi::OsStr>,
    temp_dir: &std::path::Path,
) -> Vec<std::path::PathBuf> {
    let mut dirs = Vec::with_capacity(2);
    if let Some(raw) = override_dir.filter(|v| !v.is_empty()) {
        let candidate = std::path::PathBuf::from(raw);
        if candidate.is_absolute() {
            dirs.push(candidate);
        }
    }
    if !temp_dir.as_os_str().is_empty() && !dirs.iter().any(|d| d == temp_dir) {
        dirs.push(temp_dir.to_path_buf());
    }
    dirs
}

#[cfg(any(windows, test))]
fn windows_socket_pair_path(
    dir: &std::path::Path,
    pid: u32,
    seq: u64,
) -> Option<std::path::PathBuf> {
    let path = dir.join(format!("kp-{pid}-{seq}.sock"));
    (path.as_os_str().as_encoded_bytes().len() < crate::daemon::SUN_PATH_MAX).then_some(path)
}

#[cfg(windows)]
fn windows_socket_pair() -> std::io::Result<(net::UnixStream, net::UnixStream)> {
    use std::io;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    struct SocketGuard(std::path::PathBuf);
    impl Drop for SocketGuard {
        fn drop(&mut self) {
            std::fs::remove_file(&self.0).ok();
        }
    }

    let override_dir = std::env::var_os("KRILL_SOCKET_DIR");
    let temp_dir = std::env::temp_dir();
    let dirs = windows_socket_pair_dirs(override_dir.as_deref(), &temp_dir);
    let pid = std::process::id();
    let mut last_err: Option<io::Error> = None;

    for dir in dirs {
        if let Err(err) = std::fs::create_dir_all(&dir) {
            last_err = Some(err);
            continue;
        }
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let Some(path) = windows_socket_pair_path(&dir, pid, seq) else {
            last_err = Some(io::Error::new(
                io::ErrorKind::InvalidInput,
                "socket pair directory path exceeds AF_UNIX SUN_PATH_MAX; set a shorter KRILL_SOCKET_DIR",
            ));
            continue;
        };
        std::fs::remove_file(&path).ok();
        let _guard = SocketGuard(path.clone());
        let listener = match net::UnixListener::bind(&path) {
            Ok(listener) => listener,
            Err(err) => {
                last_err = Some(err);
                continue;
            }
        };
        let client = net::UnixStream::connect(&path)?;
        let (server, _) = listener.accept()?;
        return Ok((server, client));
    }

    Err(last_err.unwrap_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "no usable directory for Windows AF_UNIX socket pair",
        )
    }))
}

/// 쓰기 측 권한 확장 트레이트(no-op).
#[cfg(windows)]
pub mod fs {
    /// [`std::os::unix::fs::OpenOptionsExt`] 대역.
    pub trait OpenOptionsExt {
        /// Windows에서는 무시한다.
        fn mode(&mut self, mode: u32) -> &mut Self;
    }

    impl OpenOptionsExt for std::fs::OpenOptions {
        fn mode(&mut self, _mode: u32) -> &mut Self {
            self
        }
    }

    /// [`std::os::unix::fs::DirBuilderExt`] 대역.
    pub trait DirBuilderExt {
        /// Windows에서는 무시한다.
        fn mode(&mut self, mode: u32) -> &mut Self;
    }

    impl DirBuilderExt for std::fs::DirBuilder {
        fn mode(&mut self, _mode: u32) -> &mut Self {
            self
        }
    }
}

/// Windows 10 1803+ `AF_UNIX` 소켓.
#[cfg(windows)]
pub mod net {
    pub use uds_windows::{SocketAddr, UnixListener, UnixStream};
}

/// 경로·문자열 바이트 변환.
#[cfg(windows)]
pub mod ffi {
    use std::ffi::{OsStr, OsString};

    /// [`std::os::unix::ffi::OsStrExt`] 대역.
    pub trait OsStrExt {
        /// OS 인코딩 바이트(WTF-8).
        fn as_bytes(&self) -> &[u8];
        /// UTF-8이 아니면 `U+FFFD` 한 글자(어떤 실제 경로와도 겹치지 않게).
        fn from_bytes(bytes: &[u8]) -> &Self;
    }

    // ponytail: 짝 없는 서로게이트(UTF-8 아님) 경로는 왕복하지 못한다. 필요하면 와이어에 WTF-8 검증을 넣고
    // `from_encoded_bytes_unchecked`(unsafe, FFI 모듈)로 옮긴다.
    impl OsStrExt for OsStr {
        fn as_bytes(&self) -> &[u8] {
            self.as_encoded_bytes()
        }

        fn from_bytes(bytes: &[u8]) -> &Self {
            OsStr::new(std::str::from_utf8(bytes).unwrap_or("\u{FFFD}"))
        }
    }

    /// [`std::os::unix::ffi::OsStringExt`] 대역.
    pub trait OsStringExt {
        /// OS 인코딩 바이트(WTF-8).
        fn into_vec(self) -> Vec<u8>;
        /// UTF-8이 아닌 부분은 `U+FFFD`로 바꾼다.
        fn from_vec(vec: Vec<u8>) -> Self;
    }

    impl OsStringExt for OsString {
        fn into_vec(self) -> Vec<u8> {
            self.into_encoded_bytes()
        }

        fn from_vec(vec: Vec<u8>) -> Self {
            match String::from_utf8(vec) {
                Ok(s) => s.into(),
                Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned().into(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_atomic_replaces_content_privately_and_leaves_no_temp() {
        let dir = std::env::temp_dir().join(format!("krill-write-atomic-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let path = dir.join("nested").join("state.json");
        write_atomic_0600(&path, b"old").unwrap();
        write_atomic_0600(&path, b"new").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let names: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, [std::ffi::OsString::from("state.json")]);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn write_atomic_failure_keeps_old_file_and_removes_temp() {
        let dir =
            std::env::temp_dir().join(format!("krill-write-atomic-fail-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let target = dir.join("target");
        std::fs::create_dir_all(target.join("occupied")).unwrap();
        assert!(write_atomic_0600(&target, b"new").is_err());
        assert!(target.join("occupied").is_dir());
        let names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, [std::ffi::OsString::from("target")]);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn augment_windows_path_appends_existing_cli_dirs_without_duplicating() {
        let root = std::env::temp_dir().join(format!("krill-win-path-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let home = root.join("user");
        let local = root.join("local");
        let roaming = root.join("roaming");
        let claude_bin = home.join(".local/bin");
        let agy_bin = local.join("agy/bin");
        let npm_bin = roaming.join("npm");
        let base_bin = root.join("system32");
        for dir in [&claude_bin, &agy_bin, &npm_bin, &base_bin] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let initial = std::env::join_paths([&base_bin, &claude_bin]).unwrap();
        let augmented =
            augment_windows_path_with(Some(&initial), Some(&home), Some(&local), Some(&roaming))
                .unwrap();
        let split: Vec<_> = std::env::split_paths(&augmented).collect();
        assert_eq!(split.first(), Some(&base_bin));
        assert_eq!(split.iter().filter(|p| *p == &claude_bin).count(), 1);
        assert!(split.contains(&agy_bin));
        assert!(split.contains(&npm_bin));
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn verbatim_only_name_trims_trailing_spaces_before_dos_device_check() {
        for reserved in [
            "CON",
            "con.txt",
            "CON .txt",
            "CON   .txt",
            "NUL .log",
            "PRN .md",
            "AUX .rs",
            "COM1 .dir",
            "lpt9  .bin",
            "com¹ .txt",
        ] {
            assert!(
                is_windows_verbatim_only_name(reserved),
                "expected DOS device name to keep verbatim prefix: {reserved:?}"
            );
        }
        for ordinary in ["console.txt", "normal .txt", "com10.txt", "my-repo"] {
            assert!(
                !is_windows_verbatim_only_name(ordinary),
                "ordinary name must not force verbatim prefix: {ordinary:?}"
            );
        }
    }

    #[test]
    fn socket_pair_exchanges_bytes_cleanly() {
        use std::io::{Read as _, Write as _};

        let (mut a, mut b) = socket_pair().unwrap();
        a.write_all(b"ping").unwrap();
        let mut buf = [0u8; 4];
        b.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"ping");

        b.write_all(b"pong").unwrap();
        a.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"pong");
    }

    #[test]
    fn windows_socket_pair_dir_selection_prefers_absolute_override_and_bounds_length() {
        #[cfg(windows)]
        let (temp_str, override_str, long_prefix) = (r"C:\tmp", r"C:\krill-sock", r"C:\");
        #[cfg(not(windows))]
        let (temp_str, override_str, long_prefix) = ("/tmp", "/var/krill-sock", "/");

        let temp = std::path::Path::new(temp_str);
        let override_abs = std::ffi::OsStr::new(override_str);
        let dirs = windows_socket_pair_dirs(Some(override_abs), temp);
        assert_eq!(
            dirs,
            vec![
                std::path::PathBuf::from(override_str),
                std::path::PathBuf::from(temp_str)
            ]
        );

        let relative = std::ffi::OsStr::new("relative/dir");
        assert_eq!(
            windows_socket_pair_dirs(Some(relative), temp),
            vec![std::path::PathBuf::from(temp_str)]
        );

        assert!(windows_socket_pair_path(temp, 42, 7).is_some());
        let too_long = std::path::PathBuf::from(format!("{long_prefix}{}", "a".repeat(100)));
        assert!(windows_socket_pair_path(&too_long, 42, 7).is_none());
    }
}
