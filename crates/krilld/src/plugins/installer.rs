//! Hardened local-folder and Git plugin materialization (zero `git checkout`).
//!
//! Git installs run with `GIT_ALLOW_PROTOCOL=https:ssh`, `--no-checkout`, empty
//! `core.hooksPath`, and materialize blobs directly via `git ls-tree` + `git cat-file --batch`,
//! preventing smudge/clean filter execution, hooks, symlinks, submodules, and size bombs.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use krill_proto::os::fs::DirBuilderExt as _;
use krill_proto::plugins::consent::{PluginSource, PluginTrustLevel};
use krill_proto::plugins::hash::{
    MAX_TREE_BYTES, MAX_TREE_ENTRIES, PluginTreeDigest, compute_plugin_tree_hash,
};
use krill_proto::plugins::manifest::{
    MANIFEST_FILE_NAME, MAX_MANIFEST_BYTES, PluginManifest, derive_publisher_from_git_url,
    is_reserved_plugin_id, is_reserved_publisher, parse_and_validate_manifest, plugin_key,
    validate_relative_path,
};
use krill_proto::plugins::rpc::PluginInstallSource;

/// Materialized staging directory ready for inspection or atomic publication.
#[derive(Debug)]
pub struct StagedPlugin {
    pub staging_dir: PathBuf,
    pub key: String,
    pub publisher: String,
    pub manifest: PluginManifest,
    pub source: PluginSource,
    pub trust: PluginTrustLevel,
    pub digest: PluginTreeDigest,
}

impl StagedPlugin {
    /// Removes the temporary staging directory if it was not promoted via rename.
    pub fn cleanup(self) {
        fs::remove_dir_all(&self.staging_dir).ok();
    }
}

/// Stages a plugin from either a local folder or a Git URL into a fresh scratch directory
/// inside `staging_root`, validates `krill-plugin.json` and computes the deterministic tree hash.
pub fn stage_install_source(
    staging_root: &Path,
    source: &PluginInstallSource,
    host_version: &str,
) -> io::Result<StagedPlugin> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(staging_root)?;
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let staging_dir = staging_root.join(format!(".stage-{}-{nonce}", std::process::id()));
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&staging_dir)?;

    let res = match source {
        PluginInstallSource::LocalFolder { path } => {
            stage_local_folder(Path::new(path), &staging_dir, host_version)
        }
        PluginInstallSource::Git {
            url,
            ref_name,
            subpath,
        } => stage_git_source(
            staging_root,
            &staging_dir,
            url,
            ref_name.as_deref(),
            subpath.as_deref(),
            host_version,
        ),
    };
    if res.is_err() {
        fs::remove_dir_all(&staging_dir).ok();
    }
    res
}

fn stage_local_folder(
    src_root: &Path,
    staging_dir: &Path,
    host_version: &str,
) -> io::Result<StagedPlugin> {
    let canon = fs::canonicalize(src_root).map_err(|e| {
        io::Error::new(
            e.kind(),
            format!("local plugin folder unavailable: {}", e.kind()),
        )
    })?;
    // Hash and validate source tree first (blocks symlinks, caps, Windows device names).
    let src_digest = compute_plugin_tree_hash(&canon, false)?;
    for rel in src_digest.file_hashes.keys() {
        let mut src_file = canon.clone();
        let mut dst_file = staging_dir.to_path_buf();
        for seg in rel.split('/') {
            src_file.push(seg);
            dst_file.push(seg);
        }
        if let Some(parent) = dst_file.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(&src_file, &dst_file)?;
    }

    let digest = compute_plugin_tree_hash(staging_dir, false)?;
    let manifest = read_and_validate_staged_manifest(staging_dir, host_version)?;
    let publisher = "local".to_owned();
    enforce_unverified_identity(&publisher, &manifest.id)?;
    let key = plugin_key(&publisher, &manifest.id);

    Ok(StagedPlugin {
        staging_dir: staging_dir.to_path_buf(),
        key,
        publisher,
        manifest,
        source: PluginSource::LocalFolder {
            path: canon.to_string_lossy().into_owned(),
        },
        trust: PluginTrustLevel::Local,
        digest,
    })
}

fn stage_git_source(
    staging_root: &Path,
    staging_dir: &Path,
    url: &str,
    ref_name: Option<&str>,
    subpath: Option<&str>,
    host_version: &str,
) -> io::Result<StagedPlugin> {
    validate_git_url(url)?;
    if let Some(sub) = subpath {
        validate_relative_path("subpath", sub)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.to_string()))?;
    }
    if let Some(r) = ref_name {
        validate_git_ref(r)?;
    }

    let publisher = derive_publisher_from_git_url(url).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "could not derive publisher slug from Git URL",
        )
    })?;

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let work_tmp = staging_root.join(format!(".git-tmp-{}-{nonce}", std::process::id()));
    let empty_hooks = work_tmp.join("empty-hooks");
    let bare_repo = work_tmp.join("repo.git");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&empty_hooks)?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&bare_repo)?;

    let fetch_result = (|| -> io::Result<String> {
        run_hardened_git(
            &bare_repo,
            &empty_hooks,
            &["init", "--bare", "--object-format=sha1", "."],
        )?;
        let mut fetch_args: Vec<&str> = vec!["fetch", "--depth=1", "--no-tags", url];
        if let Some(r) = ref_name {
            fetch_args.push(r);
        } else {
            fetch_args.push("HEAD");
        }
        run_hardened_git(&bare_repo, &empty_hooks, &fetch_args)?;
        let commit_out = run_hardened_git_stdout(
            &bare_repo,
            &empty_hooks,
            &["rev-parse", "--verify", "FETCH_HEAD^{commit}"],
        )?;
        let commit = commit_out.trim().to_owned();
        if commit.len() != 40 || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "git repository did not resolve to a 40-char SHA-1 commit",
            ));
        }
        materialize_git_tree(&bare_repo, &empty_hooks, &commit, subpath, staging_dir)?;
        Ok(commit)
    })();

    fs::remove_dir_all(&work_tmp).ok();
    let commit = fetch_result?;

    let digest = compute_plugin_tree_hash(staging_dir, false)?;
    let manifest = read_and_validate_staged_manifest(staging_dir, host_version)?;
    enforce_unverified_identity(&publisher, &manifest.id)?;
    let key = plugin_key(&publisher, &manifest.id);

    Ok(StagedPlugin {
        staging_dir: staging_dir.to_path_buf(),
        key,
        publisher,
        manifest,
        source: PluginSource::Git {
            url: url.trim().to_owned(),
            ref_name: ref_name.map(str::to_owned),
            commit,
            subpath: subpath.map(str::to_owned),
        },
        trust: PluginTrustLevel::UnverifiedGit,
        digest,
    })
}

fn read_and_validate_staged_manifest(
    root: &Path,
    host_version: &str,
) -> io::Result<PluginManifest> {
    let manifest_bytes = krill_proto::plugins::hash::read_contained_file(
        root,
        MANIFEST_FILE_NAME,
        MAX_MANIFEST_BYTES,
    )?;
    parse_and_validate_manifest(&manifest_bytes, Some(host_version))
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))
}

fn enforce_unverified_identity(publisher: &str, id: &str) -> io::Result<()> {
    if is_reserved_publisher(publisher) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("publisher '{publisher}' is reserved for official Krill plugins"),
        ));
    }
    if is_reserved_plugin_id(id) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("plugin id '{id}' uses reserved prefix 'krill-'"),
        ));
    }
    Ok(())
}

/// Validates Git URL syntax and protocol allowlist (HTTPS or SSH only; no option injection).
pub fn validate_git_url(url: &str) -> io::Result<()> {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.len() > 512 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Git URL must be 1..=512 bytes",
        ));
    }
    if trimmed.starts_with('-')
        || trimmed.contains("..")
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Git URL contains forbidden syntax or characters",
        ));
    }
    if let Some(after_https) = trimmed.strip_prefix("https://") {
        let host = after_https.split('/').next().unwrap_or("");
        if host.is_empty() || host.contains('@') || host.starts_with('-') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "HTTPS Git URL must not contain credentials or invalid host",
            ));
        }
        return Ok(());
    }
    if let Some(after_ssh) = trimmed.strip_prefix("ssh://") {
        let host = after_ssh.split('/').next().unwrap_or("");
        if host.is_empty() || host.starts_with('-') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid SSH Git URL host",
            ));
        }
        return Ok(());
    }
    // Allow SCP-style `git@host:owner/repo.git`.
    if let Some((user_host, path)) = trimmed.split_once(':')
        && user_host.contains('@')
        && !user_host.contains('/')
        && !user_host.starts_with('-')
        && !path.is_empty()
        && !path.starts_with('/')
    {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        "only https:// and ssh Git URLs are permitted",
    ))
}

fn validate_git_ref(ref_name: &str) -> io::Result<()> {
    let trimmed = ref_name.trim();
    if trimmed.is_empty()
        || trimmed.len() > 256
        || trimmed.starts_with('-')
        || trimmed.contains("..")
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid Git ref name",
        ));
    }
    Ok(())
}

fn hardened_git_cmd(repo_dir: &Path, empty_hooks: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(repo_dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ALLOW_PROTOCOL", "https:ssh")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .arg("-c")
        .arg("protocol.allow=never")
        .arg("-c")
        .arg("protocol.https.allow=always")
        .arg("-c")
        .arg("protocol.ssh.allow=always")
        .arg("-c")
        .arg("protocol.file.allow=never")
        .arg("-c")
        .arg("protocol.ext.allow=never")
        .arg("-c")
        .arg("protocol.git.allow=never")
        .arg("-c")
        .arg("protocol.http.allow=never")
        .arg("-c")
        .arg(format!("core.hooksPath={}", empty_hooks.display()))
        .arg("-c")
        .arg("submodule.recurse=false")
        .arg("-c")
        .arg("fetch.recurseSubmodules=false")
        .arg("-c")
        .arg("gc.auto=0")
        .arg("-c")
        .arg("maintenance.auto=false")
        .arg("-c")
        .arg("fetch.unpackLimit=0");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

fn run_hardened_git(repo_dir: &Path, empty_hooks: &Path, args: &[&str]) -> io::Result<()> {
    let out = hardened_git_cmd(repo_dir, empty_hooks)
        .args(args)
        .output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let first_line = stderr.lines().next().unwrap_or("git command failed");
        return Err(io::Error::other(format!("git failed: {first_line}")));
    }
    Ok(())
}

fn run_hardened_git_stdout(
    repo_dir: &Path,
    empty_hooks: &Path,
    args: &[&str],
) -> io::Result<String> {
    let out = hardened_git_cmd(repo_dir, empty_hooks)
        .args(args)
        .output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let first_line = stderr.lines().next().unwrap_or("git command failed");
        return Err(io::Error::other(format!("git failed: {first_line}")));
    }
    String::from_utf8(out.stdout)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 git output"))
}

/// Extracts blobs from `<commit>[:<subpath>]` without invoking `git checkout`.
fn materialize_git_tree(
    repo_dir: &Path,
    empty_hooks: &Path,
    commit: &str,
    subpath: Option<&str>,
    dest_dir: &Path,
) -> io::Result<()> {
    let spec = match subpath {
        Some(sub) => format!("{commit}:{sub}"),
        None => commit.to_owned(),
    };
    let out = hardened_git_cmd(repo_dir, empty_hooks)
        .args(["ls-tree", "-r", "-l", "-z", &spec])
        .output()?;
    if !out.status.success() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "target path not found in Git commit",
        ));
    }

    let mut entries: Vec<(String, String, u64)> = Vec::new();
    let mut lower_seen: BTreeSet<String> = BTreeSet::new();
    let mut total_bytes: u64 = 0;

    for record in out.stdout.split(|&b| b == 0) {
        if record.is_empty() {
            continue;
        }
        let rec_str = std::str::from_utf8(record)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 git tree entry"))?;
        let (meta, rel_path) = rec_str.split_once('\t').ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "malformed git ls-tree record")
        })?;
        let mut parts = meta.split_whitespace();
        let mode = parts.next().unwrap_or("");
        let kind = parts.next().unwrap_or("");
        let oid = parts.next().unwrap_or("");
        let size_str = parts.next().unwrap_or("");
        if mode == "120000" || kind == "commit" || kind != "blob" {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("forbidden git entry ({mode} {kind}) at '{rel_path}'"),
            ));
        }
        let size: u64 = size_str
            .parse()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid blob size"))?;
        validate_relative_path("git-entry", rel_path)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
        if !lower_seen.insert(rel_path.to_ascii_lowercase()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("case-insensitive path collision on '{rel_path}'"),
            ));
        }
        if entries.len() >= MAX_TREE_ENTRIES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("plugin exceeds {MAX_TREE_ENTRIES} file limit"),
            ));
        }
        total_bytes = total_bytes
            .checked_add(size)
            .filter(|&n| n <= MAX_TREE_BYTES)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("plugin exceeds {MAX_TREE_BYTES} byte limit"),
                )
            })?;
        entries.push((oid.to_owned(), rel_path.to_owned(), size));
    }

    if entries.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Git tree contains no files",
        ));
    }

    let mut child = hardened_git_cmd(repo_dir, empty_hooks)
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("missing git cat-file stdin"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("missing git cat-file stdout"))?;

    let oids: Vec<String> = entries.iter().map(|(oid, _, _)| oid.clone()).collect();
    let writer = std::thread::Builder::new()
        .name("krill-plugin-git-cat".to_owned())
        .stack_size(128 * 1024)
        .spawn(move || -> io::Result<()> {
            for oid in oids {
                writeln!(stdin, "{oid}")?;
            }
            stdin.flush()?;
            Ok(())
        })?;

    let mut reader = BufReader::new(stdout);
    let mut header = String::new();
    for (oid, rel, expected_size) in &entries {
        header.clear();
        let n = reader.read_line(&mut header)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "unexpected EOF from git cat-file",
            ));
        }
        let mut hdr_parts = header.split_whitespace();
        let got_oid = hdr_parts.next().unwrap_or("");
        let got_kind = hdr_parts.next().unwrap_or("");
        let got_size: u64 = hdr_parts
            .next()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad cat-file header"))?;
        if got_oid != oid || got_kind != "blob" || got_size != *expected_size {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "git cat-file object mismatch",
            ));
        }

        let mut dst = dest_dir.to_path_buf();
        for seg in rel.split('/') {
            dst.push(seg);
        }
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out_file = File::create_new(&dst)?;
        let mut limited = reader.by_ref().take(got_size);
        let copied = io::copy(&mut limited, &mut out_file)?;
        if copied != got_size {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated blob from git cat-file",
            ));
        }
        let mut lf = [0u8; 1];
        reader.read_exact(&mut lf)?;
    }

    writer.join().ok();
    let status = child.wait()?;
    if !status.success() {
        return Err(io::Error::other("git cat-file exited with error"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_url_validation_blocks_dangerous_schemes_and_flags() {
        assert!(validate_git_url("https://github.com/acme/krill-ocean.git").is_ok());
        assert!(validate_git_url("git@github.com:acme/krill-ocean.git").is_ok());
        assert!(validate_git_url("ssh://git@github.com/acme/krill-ocean.git").is_ok());
        assert!(validate_git_url("file:///etc/passwd").is_err());
        assert!(validate_git_url("http://example.com/repo.git").is_err());
        assert!(validate_git_url("https://user:pass@github.com/acme/repo.git").is_err());
        assert!(validate_git_url("-oProxyCommand=id").is_err());
        assert!(validate_git_url("https://github.com/acme/../other.git").is_err());
    }
}
