//! 번들 2단계 원자 교체·단계별 저널·별도 relauncher·health 확인·롤백·시작 대화상자(MK-063).

use std::fs::{self, DirBuilder};
use std::io::{self, Write as _};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, ExitCode, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use gpui::{App, AppContext as _, PromptLevel, Window};
use krill_proto::os::fs::{DirBuilderExt as _, OpenOptionsExt as _};
#[cfg(unix)]
use rustix::process::{Pid, test_kill_process};
use serde::{Deserialize, Serialize};

use super::{
    APP_EXE, CodeVerifier, CodesignVerifier, Config, Error, READY_ENV, RELAUNCH_ARG, UPDATE_DIR,
    append_ext, bundle_short_version, journal_path, prev_path, ready_path, rename, staging_lock,
    staging_path, trash_path, write_private_file,
};

const RELAUNCHER_BIN: &str = "relauncher";
const POLL_INTERVAL: Duration = Duration::from_millis(20);
const WAIT_PID_TIMEOUT: Duration = Duration::from_secs(15);

#[cfg(test)]
thread_local! {
    /// 테스트 전용 고장 주입: 백업(`.prev`)이 끝나 `MovingStagingToTarget`을 기록한 직후, 교체를 시작하기
    /// 전에 한 번 호출된다. 교체 도중 `.prev`가 외부에서 사라지는 상황을 실제 [`swap_with`] 흐름 안에서
    /// 재현한다(APP-F03). 스레드 로컬이라 병렬 테스트끼리 섞이지 않는다.
    pub(super) static AFTER_BACKUP: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

pub(super) use crate::i18n::catalog::updater_relaunch as text;

/// 롤백 사유 영문을 사용자용 문구로 바꾼다(OWE-883). 모르는 사유는 그대로 둔다.
#[must_use]
pub fn localize_reason(reason: &str) -> String {
    if reason == "interrupted during bundle replacement" {
        return text::REASON_INTERRUPTED.get().to_owned();
    }
    if let Some(status) = reason.strip_prefix("new app exited before ready (") {
        let status = status.strip_suffix(')').unwrap_or(status);
        return text::REASON_EXITED_EARLY.format(&[("status", status)]);
    }
    if let Some(ms) = reason.strip_prefix("new app did not report ready within ") {
        let ms = ms.strip_suffix("ms").unwrap_or(ms);
        return text::REASON_NO_READY_SIGNAL.format(&[("ms", ms)]);
    }
    let io_detail = reason.strip_prefix("updater I/O error: ");
    if reason == "old app did not exit; replacement aborted"
        || io_detail == Some("old app did not exit; replacement aborted")
    {
        return text::REASON_OLD_APP_LINGERING.get().to_owned();
    }
    if let Some(detail) = io_detail {
        return text::UPDATE_ERR_IO.format(&[("detail", detail)]);
    }
    if let Some(detail) = reason.strip_prefix("updater config error: ") {
        return text::UPDATE_ERR_CONFIG.format(&[("detail", detail)]);
    }
    if let Some(detail) = reason.strip_prefix("codesign verification failed: ") {
        return text::UPDATE_ERR_CODESIGN.format(&[("detail", detail)]);
    }
    if let Some(detail) = reason.strip_prefix("invalid app bundle structure: ") {
        return text::UPDATE_ERR_BUNDLE.format(&[("detail", detail)]);
    }
    if reason == "ed25519 signature verification failed" {
        return text::UPDATE_ERR_SIGNATURE.get().to_owned();
    }
    reason.to_owned()
}

/// 교체·재실행 단계별 저널(ARCHITECTURE §7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Journal {
    pub bundle: PathBuf,
    pub from_version: String,
    pub to_version: String,
    pub health_timeout_ms: u64,
    pub stage: Stage,
}

/// 저널 단계.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum Stage {
    /// 1단계 이동 전: 현재 `<번들>` → `<번들>.prev`.
    MovingToPrev,
    /// 2단계 이동 전: `<번들>.staging` → `<번들>`.
    MovingStagingToTarget,
    /// 교체 완료, 새 앱 기동 신호(`ready`) 대기 중.
    VerifyingLaunch,
    /// 새 앱이 기동 신호를 보냄(업데이트 확정).
    Healthy,
    /// `<번들>.prev`로 자동 또는 수동 롤백 완료(다음 실행에 안내 대화상자 표시).
    RolledBack { reason: String },
    /// 사용자가 롤백 안내를 확인함.
    Acknowledged,
}

impl Journal {
    pub fn load(state_dir: &Path) -> Result<Option<Self>, Error> {
        let path = journal_path(state_dir);
        match fs::read_to_string(path) {
            Ok(s) => serde_json::from_str(&s)
                .map(Some)
                .map_err(|e| Error::Json(e.to_string())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(Error::Io(e)),
        }
    }

    pub fn save(&self, state_dir: &Path) -> Result<(), Error> {
        let dir = state_dir.join(UPDATE_DIR);
        DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
        let path = journal_path(state_dir);
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| Error::Json(e.to_string()))?;
        let (tmp, mut file) = create_unique_journal_tmp(&path)?;
        let written = (|| -> io::Result<()> {
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);
            rename_journal_file(&tmp, &path)
        })();
        if let Err(error) = written {
            fs::remove_file(&tmp).ok();
            return Err(Error::Io(error));
        }
        #[cfg(unix)]
        if let Ok(parent) = fs::File::open(&dir) {
            parent.sync_all().ok();
        }
        Ok(())
    }
}

static JOURNAL_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn create_unique_journal_tmp(path: &Path) -> io::Result<(PathBuf, fs::File)> {
    for _ in 0..32 {
        let seq = JOURNAL_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = append_ext(path, &format!("tmp.{}.{seq}", std::process::id()));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
        {
            Ok(file) => return Ok((tmp, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate unique journal temp file",
    ))
}

fn rename_journal_file(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        const RETRY_DELAYS: [Duration; 6] = [
            Duration::from_millis(10),
            Duration::from_millis(20),
            Duration::from_millis(40),
            Duration::from_millis(80),
            Duration::from_millis(150),
            Duration::from_millis(250),
        ];
        for delay in RETRY_DELAYS {
            match fs::rename(from, to) {
                Ok(()) => return Ok(()),
                Err(error)
                    if error.kind() == io::ErrorKind::PermissionDenied
                        || matches!(error.raw_os_error(), Some(5 | 32 | 33)) =>
                {
                    thread::sleep(delay);
                }
                Err(error) => return Err(error),
            }
        }
        fs::rename(from, to)
    }
    #[cfg(not(windows))]
    fs::rename(from, to)
}

/// 번들 교체 방식.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    /// macOS: `.app` 디렉터리 inode를 보존하고 일반 파일만 새 vnode로 바꾸는 제자리 동기화.
    InPlace,
    /// Windows: 실행 중 exe를 덮어쓸 수 없어 파일 단위로 `.prev`에 옮기고 새 파일을 놓는다([`rename`]).
    Rename,
}

pub(super) const MODE: Mode = if cfg!(windows) {
    Mode::Rename
} else {
    Mode::InPlace
};

/// `<app_bundle>.staging`을 검증한 뒤 `.prev` 백업을 만들고 새 버전으로 교체한다.
/// macOS는 제자리 동기화(`staging -> 현재`)로 `.app` 디렉터리 inode는 보존하고 일반 파일은 새 vnode로
/// 원자 교체(Apple Silicon XNU `cs_blob` `SIGKILL` 방지)한다. Windows는 파일 단위 이름 바꾸기([`Mode::Rename`]).
pub fn swap_bundles(
    app_bundle: &Path,
    state_dir: &Path,
    from_version: &str,
    to_version: &str,
    health_timeout: Duration,
    verifier: &dyn CodeVerifier,
) -> Result<Journal, Error> {
    swap_with(
        MODE,
        app_bundle,
        state_dir,
        from_version,
        to_version,
        health_timeout,
        verifier,
    )
}

pub(super) fn swap_with(
    mode: Mode,
    app_bundle: &Path,
    state_dir: &Path,
    from_version: &str,
    to_version: &str,
    health_timeout: Duration,
    verifier: &dyn CodeVerifier,
) -> Result<Journal, Error> {
    let _staging_lock = staging_lock(app_bundle)?;
    let staging = staging_path(app_bundle);
    let prev = prev_path(app_bundle);
    let trash = trash_path(app_bundle);
    if bundle_short_version(&staging).as_deref() != Some(to_version) {
        return Err(Error::Config(text::CARD_PAYLOAD_CHANGED.get().to_owned()));
    }
    verifier.verify(&staging)?;

    let staged_entries = match mode {
        Mode::InPlace => {
            if prev.exists() {
                fs::remove_dir_all(&prev)?;
            }
            Vec::new()
        }
        Mode::Rename => {
            let entries = rename::list_staged_entries(&staging)?;
            rename::purge(&trash);
            rename::clear(&prev, &trash)?;
            entries
        }
    };
    let timeout_ms = u64::try_from(health_timeout.as_millis()).unwrap_or(u64::MAX);
    let mut journal = Journal {
        bundle: app_bundle.to_path_buf(),
        from_version: from_version.to_owned(),
        to_version: to_version.to_owned(),
        health_timeout_ms: timeout_ms,
        stage: Stage::MovingToPrev,
    };
    journal.save(state_dir)?;

    let replaced = (|| -> Result<(), Error> {
        if !app_bundle.exists() || !staging.exists() {
            return Err(Error::Io(io::Error::new(
                io::ErrorKind::NotFound,
                "source or staging bundle missing",
            )));
        }
        match mode {
            Mode::InPlace => sync_bundle_in_place(app_bundle, &prev)?,
            Mode::Rename => {
                rename::save_staged_entries(&staged_entries_path(app_bundle), &staged_entries)?;
                rename::move_managed(app_bundle, &staged_entries, &prev, &trash)?;
            }
        }
        journal.stage = Stage::MovingStagingToTarget;
        journal.save(state_dir)?;
        #[cfg(test)]
        if let Some(hook) = AFTER_BACKUP.with(|hook| hook.borrow_mut().take()) {
            hook();
        }
        match mode {
            Mode::InPlace => sync_bundle_in_place(&staging, app_bundle)?,
            Mode::Rename => rename::move_tree(&staging, app_bundle, &trash)?,
        }
        // 교체는 끝났다. 남은 스테이징을 못 지웠다고 완료된 업데이트를 되돌리지 않는다(다음 스테이징이 치운다).
        fs::remove_dir_all(&staging).ok();
        fs::remove_file(verified_marker(app_bundle)).ok();
        journal.stage = Stage::VerifyingLaunch;
        journal.save(state_dir)
    })();
    if let Err(error) = replaced {
        // 원래 번들이 실제로 온전한 뒤에만 RolledBack을 기록한다(APP-F03).
        // - 백업 단계(`MovingToPrev`) 실패: 번들은 손대지 않았다. 불완전할 수 있는 `.prev`를 버리거나
        //   (Rename) 옮긴 파일을 되돌린다. `.prev`가 아직 없어도 번들은 그대로다.
        // - 교체 단계 실패: 완결된 `.prev`로 되돌린다. 그 `.prev`가 없으면 신·구 파일이 섞였을 수 있는
        //   번들을 복원했다고 기록하지 않는다 — 저널은 `MovingStagingToTarget`으로, 스테이징은 그대로 남겨
        //   다음 시작([`recover_with`])이 [`Error::NoBackup`]으로 알리게 하고 오류를 그대로 돌려준다.
        // 디스크 저널을 다시 읽지 않고 이 프로세스가 아는 단계로 백업 상태를 판정한다.
        let backup = Backup::of(&journal.stage);
        if prev.exists() {
            if app_bundle.exists() {
                rollback_from(mode, app_bundle, state_dir, &error.to_string(), backup)?;
            } else {
                fs::rename(&prev, app_bundle)?;
            }
        } else if backup == Backup::Complete {
            return Err(error);
        }
        if backup == Backup::Partial {
            fs::remove_file(staged_entries_path(app_bundle)).ok();
        }
        journal.stage = Stage::RolledBack {
            reason: error.to_string(),
        };
        journal.save(state_dir)?;
        return Err(error);
    }

    Ok(journal)
}

fn sync_bundle_in_place(src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    copy_dir_in_place(src, dst)?;
    prune_extraneous_entries(src, dst)
}

fn copy_dir_in_place(src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        let s = entry.path();
        let t = dst.join(entry.file_name());
        if ft.is_dir() {
            copy_dir_in_place(&s, &t)?;
        } else if ft.is_symlink() {
            if t.symlink_metadata().is_ok() {
                fs::remove_file(&t)?;
            }
            let target = fs::read_link(&s)?;
            #[cfg(unix)]
            std::os::unix::fs::symlink(target, &t)?;
            #[cfg(not(unix))]
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("bundle symlink {}", target.display()),
            ));
        } else {
            let file_name = entry.file_name();
            let tmp = dst.join(format!(
                ".{}.tmp.{}",
                file_name.to_string_lossy(),
                std::process::id()
            ));
            fs::copy(&s, &tmp)?;
            if let Err(e) = fs::set_permissions(&tmp, entry.metadata()?.permissions()) {
                fs::remove_file(&tmp).ok();
                return Err(e);
            }
            if let Err(e) = fs::rename(&tmp, &t) {
                fs::remove_file(&tmp).ok();
                return Err(e);
            }
        }
    }
    Ok(())
}

fn prune_extraneous_entries(src: &Path, dst: &Path) -> io::Result<()> {
    for entry in fs::read_dir(dst)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        let s = src.join(entry.file_name());
        let t = entry.path();
        if !s.exists() && s.symlink_metadata().is_err() {
            if ft.is_dir() {
                fs::remove_dir_all(&t)?;
            } else {
                fs::remove_file(&t)?;
            }
        } else if ft.is_dir() && s.is_dir() {
            prune_extraneous_entries(&s, &t)?;
        }
    }
    Ok(())
}

/// 교체 도중 크래시로 멈춘 저널(`MovingToPrev`·`MovingStagingToTarget`)을 복구한다.
///
/// - 번들이 없고 백업이 있으면 복원하고 `RolledBack`을 기록한다(진짜 롤백).
/// - 번들이 있고 스테이징이 없으면 교체가 끝난 것이다. 성공한 교체를
///   `RolledBack`으로 오표기하지 않고(AS-09) 검증 단계로 이어간다.
/// - 백업 단계(`MovingToPrev`)에서 죽었으면 번들은 그대로다. 불완전할 수 있는 `.prev`를 지우고
///   거짓 롤백 대화상자를 남기지 않고 저널을 버린다.
/// - 교체 단계(`MovingStagingToTarget`)에서 스테이징이 남아 있으면 파일 일부만 바뀌었을 수 있다.
///   완결된 `.prev`로 되돌리고 `RolledBack`을 기록한다(혼합 번들을 정상 설치로 오판하지 않는다).
///   `.prev`가 없으면 복원할 수 없으므로 저널·스테이징을 그대로 두고 [`Error::NoBackup`]을 돌려준다
///   (복원했다고 기록하지 않는다).
///
/// Windows([`Mode::Rename`])는 설치 폴더가 사라지지 않으므로 단계로 판정한다. 옮기기 전(`MovingToPrev`)에
/// 멈췄으면 `.prev`의 파일을 되돌리고 저널을 버린다. 새 파일을 놓다가(`MovingStagingToTarget`) 멈췄으면
/// 이미 검증된 남은 스테이징을 마저 옮겨 검증 단계로 이어간다.
pub fn recover_journal(state_dir: &Path) -> Result<Option<Journal>, Error> {
    recover_with(MODE, state_dir)
}

pub(super) fn recover_with(mode: Mode, state_dir: &Path) -> Result<Option<Journal>, Error> {
    let Some(journal) = Journal::load(state_dir)? else {
        return Ok(None);
    };
    if matches!(
        journal.stage,
        Stage::MovingToPrev | Stage::MovingStagingToTarget
    ) {
        let _lock = staging_lock(&journal.bundle)?;
        let Some(mut journal) = Journal::load(state_dir)? else {
            return Ok(None);
        };
        if !matches!(
            journal.stage,
            Stage::MovingToPrev | Stage::MovingStagingToTarget
        ) {
            return Ok(Some(journal));
        }
        let staging = staging_path(&journal.bundle);
        let prev = prev_path(&journal.bundle);
        if mode == Mode::Rename {
            let trash = trash_path(&journal.bundle);
            if journal.stage == Stage::MovingToPrev {
                if prev.exists() {
                    rename::move_tree(&prev, &journal.bundle, &trash)?;
                    fs::remove_dir_all(&prev).ok();
                }
                fs::remove_file(staged_entries_path(&journal.bundle)).ok();
                fs::remove_file(journal_path(state_dir)).ok();
                return Ok(None);
            }
            if staging.exists() {
                rename::move_tree(&staging, &journal.bundle, &trash)?;
                fs::remove_dir_all(&staging)?;
                fs::remove_file(verified_marker(&journal.bundle)).ok();
            }
            journal.stage = Stage::VerifyingLaunch;
            journal.save(state_dir)?;
            return Ok(Some(journal));
        }
        if !journal.bundle.exists() && prev.exists() {
            fs::rename(&prev, &journal.bundle)?;
            journal.stage = Stage::RolledBack {
                reason: "interrupted during bundle replacement".to_owned(),
            };
            journal.save(state_dir)?;
            return Ok(Some(journal));
        }
        if journal.stage == Stage::MovingToPrev {
            // 백업을 만들다 죽었다: 번들은 아직 손대지 않았고 `.prev`는 불완전할 수 있다.
            // 불완전한 백업이 나중에 복원 원천으로 쓰이지 않도록 지우고 저널을 버린다.
            if prev.exists() {
                fs::remove_dir_all(&prev)?;
            }
            fs::remove_file(journal_path(state_dir)).ok();
            return Ok(None);
        }
        // `MovingStagingToTarget`: `.prev`는 완결된 백업이다(백업이 끝난 뒤에만 이 단계를 저장한다).
        if journal.bundle.exists() && !staging.exists() {
            journal.stage = Stage::VerifyingLaunch;
            journal.save(state_dir)?;
            return Ok(Some(journal));
        }
        if journal.bundle.exists() && prev.exists() {
            // 파일 단위 교체 도중 죽어 신·구 파일이 섞였을 수 있다. 완결된 백업으로 되돌린다.
            rollback_from(
                mode,
                &journal.bundle,
                state_dir,
                "interrupted during bundle replacement",
                Backup::of(&journal.stage),
            )?;
            return Journal::load(state_dir);
        }
        // 백업이 없어 복원할 수 없다. 저널·스테이징을 그대로 두고(다음 시작·업데이트 재시도에서 다시 본다)
        // 복원했다고 기록하지 않는다.
        return Err(Error::NoBackup(prev));
    }
    Ok(Some(journal))
}

/// `<app_bundle>.prev` 백업으로 `<app_bundle>`을 롤백하고 저널을 `Stage::RolledBack`으로 갱신한다.
///
/// 저널이 없으면 [`Error::NoJournal`]로 거부하고 번들·`.prev`를 건드리지 않는다. `.prev`가 완결된
/// 백업이라는 유일한 증거가 저널 단계이기 때문이다(APP-F02). 저널 없이 손으로 되돌리려면
/// `.prev`가 완결됐는지 직접 확인한 뒤 번들을 교체해야 한다.
pub fn rollback(app_bundle: &Path, state_dir: &Path, reason: &str) -> Result<(), Error> {
    rollback_with(MODE, app_bundle, state_dir, reason)
}

/// 호출자가 아는 `.prev` 백업 상태. 백업 단계(`MovingToPrev`)에서 멈췄으면 `.prev`는 불완전할 수
/// 있고 번들은 아직 손대지 않았다. 모르는 상태를 완결된 백업으로 가정하지 않는다.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Backup {
    Complete,
    Partial,
}

impl Backup {
    fn of(stage: &Stage) -> Self {
        if *stage == Stage::MovingToPrev {
            Self::Partial
        } else {
            Self::Complete
        }
    }
}

pub(super) fn rollback_with(
    mode: Mode,
    app_bundle: &Path,
    state_dir: &Path,
    reason: &str,
) -> Result<(), Error> {
    let _lock = staging_lock(app_bundle)?;
    // `.prev`가 완결된 백업이라는 증거는 저널 단계뿐이다(`MovingStagingToTarget` 이후 단계는 백업이 끝난
    // 뒤에만 저장된다). 저널이 없거나 읽을 수 없으면 백업 상태를 추정하지 않고 번들·`.prev`를 건드리지
    // 않는다. 없음을 완결로 보면 중단된 백업의 불완전한 `.prev`가 아직 복사되지 않은 원본을 지운다(APP-F02).
    let journal = Journal::load(state_dir)?.ok_or(Error::NoJournal)?;
    rollback_from(
        mode,
        app_bundle,
        state_dir,
        reason,
        Backup::of(&journal.stage),
    )
}

fn rollback_from(
    mode: Mode,
    app_bundle: &Path,
    state_dir: &Path,
    reason: &str,
    backup: Backup,
) -> Result<(), Error> {
    let prev = prev_path(app_bundle);
    if !prev.exists() {
        return Err(Error::NoBackup(prev));
    }
    let partial = backup == Backup::Partial;
    if mode == Mode::Rename {
        // 설치 폴더에 남은 것은 아직 안 옮긴 구 파일이라 지우지 않는다.
        // 그 뒤 단계면 설치 폴더의 Krill 관리 파일만 치우고(사용자·백업 파일은 보존) 구 파일을 되돌린다.
        let trash = trash_path(app_bundle);
        let staged_entries = staged_entries_path(app_bundle);
        if !partial {
            rename::clear_managed(app_bundle, &prev, &staged_entries, &trash)?;
        }
        rename::move_tree(&prev, app_bundle, &trash)?;
        fs::remove_dir_all(&prev).ok();
        fs::remove_file(staged_entries).ok();
    } else if partial && app_bundle.exists() {
        // 불완전한 `.prev`를 번들에 동기화하면 아직 백업되지 않은 원본 파일이 prune으로 지워진다.
        // 번들은 그대로 두고 백업만 버린다.
        fs::remove_dir_all(&prev)?;
    } else if app_bundle.exists() {
        sync_bundle_in_place(&prev, app_bundle)?;
        fs::remove_dir_all(&prev)?;
    } else {
        fs::rename(&prev, app_bundle)?;
    }

    if let Ok(Some(mut journal)) = Journal::load(state_dir) {
        journal.stage = Stage::RolledBack {
            reason: reason.to_owned(),
        };
        journal.save(state_dir)?;
    }
    Ok(())
}

/// relauncher 실행 결과.
#[derive(Debug)]
pub enum RelaunchOutcome {
    /// 새 버전이 기동 확인 신호(`ready`)를 보내 업데이트가 완료됨.
    Updated { child: Child },
    /// 새 버전이 종료·타임아웃되어 이전 버전(`.prev`)으로 롤백 후 이전 버전을 재기동함.
    RolledBack { reason: String, restored: Child },
}

/// 별도 relauncher가 수행하는 전체 교체·재실행·health 확인·롤백 절차.
///
/// 1. `wait_pid`가 주어지면 구 앱 프로세스가 끝날 때까지 기다린다.
/// 2. [`swap_bundles`]로 `<번들>` → `<번들>.prev`, `<번들>.staging` → `<번들>` 원자 교체.
/// 3. 새 `<번들>/Contents/MacOS/krill-app`을 띄우고 `health_timeout` 안에 [`ready_path`]가 생기는지 감시한다.
/// 4. 새 앱이 먼저 종료되거나 타임아웃되면 새 앱을 정리하고 [`rollback`]으로 `<번들>.prev`를 복원한 뒤 다시 띄운다.
pub fn relaunch_and_verify(
    app_bundle: &Path,
    state_dir: &Path,
    from_version: &str,
    to_version: &str,
    wait_pid: Option<u32>,
    health_timeout: Duration,
    verifier: &dyn CodeVerifier,
) -> Result<RelaunchOutcome, Error> {
    if let Some(pid) = wait_pid {
        wait_process_exit(pid, WAIT_PID_TIMEOUT)?;
    }
    if let Err(error) = swap_bundles(
        app_bundle,
        state_dir,
        from_version,
        to_version,
        health_timeout,
        verifier,
    ) {
        if let Some(journal) = Journal::load(state_dir)?
            && journal.from_version == from_version
            && journal.to_version == to_version
            && matches!(journal.stage, Stage::RolledBack { .. })
        {
            let restored = spawn_bundle_app(app_bundle, state_dir, None)?;
            return Ok(RelaunchOutcome::RolledBack {
                reason: error.to_string(),
                restored,
            });
        }
        return Err(error);
    }

    let ready = ready_path(state_dir, to_version);
    fs::remove_file(&ready).ok();
    let mut child = match spawn_bundle_app(app_bundle, state_dir, Some(&ready)) {
        Ok(child) => child,
        Err(error) => {
            // 구 앱은 이미 끝났다. 새 앱을 띄우지 못한 채 끝나면 아무 앱도 없이 새 번들만 남는다.
            let reason = format!("new app exited before ready ({error})");
            rollback_complete_locked(app_bundle, state_dir, &reason)?;
            let restored = spawn_bundle_app(app_bundle, state_dir, None)?;
            return Ok(RelaunchOutcome::RolledBack { reason, restored });
        }
    };
    let deadline = Instant::now()
        .checked_add(health_timeout)
        .unwrap_or_else(Instant::now);

    let fail_reason = loop {
        if ready.is_file() {
            if let Ok(Some(mut j)) = Journal::load(state_dir) {
                j.stage = Stage::Healthy;
                j.save(state_dir)?;
            }
            fs::remove_file(&ready).ok();
            return Ok(RelaunchOutcome::Updated { child });
        }
        if let Some(status) = child.try_wait()? {
            break format!("new app exited before ready ({status})");
        }
        if Instant::now() >= deadline {
            break format!(
                "new app did not report ready within {}ms",
                health_timeout.as_millis()
            );
        }
        thread::sleep(POLL_INTERVAL);
    };

    child.kill().ok();
    child.wait().ok();
    // `swap_bundles`가 성공했으므로 `.prev`는 완결된 백업이다. 저널 읽기에 기대지 않는다.
    rollback_complete_locked(app_bundle, state_dir, &fail_reason)?;
    let restored = spawn_bundle_app(app_bundle, state_dir, None)?;
    Ok(RelaunchOutcome::RolledBack {
        reason: fail_reason,
        restored,
    })
}

fn rollback_complete_locked(
    app_bundle: &Path,
    state_dir: &Path,
    reason: &str,
) -> Result<(), Error> {
    let _lock = staging_lock(app_bundle)?;
    rollback_from(MODE, app_bundle, state_dir, reason, Backup::Complete)
}

fn spawn_bundle_app(
    app_bundle: &Path,
    state_dir: &Path,
    ready_file: Option<&Path>,
) -> io::Result<Child> {
    let mut cmd = crate::platform::background_command(app_bundle.join(APP_EXE));
    set_relaunch_state(
        &mut cmd,
        state_dir,
        krill_proto::daemon::default_state_dir().as_deref(),
        krill_proto::daemon::state_dir_override().is_some(),
    );
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(ready) = ready_file {
        cmd.env(READY_ENV, ready);
    }
    cmd.spawn()
}

/// Keep explicit isolation, but do not turn a normal install into an isolated
/// one merely because it was restarted by the updater.
fn set_relaunch_state(
    command: &mut std::process::Command,
    state: &Path,
    default: Option<&Path>,
    explicitly_overridden: bool,
) {
    if explicitly_overridden
        || default.is_none_or(|default| !krill_proto::path::equivalent(state, default))
    {
        command.env("KRILL_STATE_DIR", state);
    }
}

#[cfg(unix)]
fn wait_process_exit(raw_pid: u32, timeout: Duration) -> io::Result<()> {
    let pid = i32::try_from(raw_pid)
        .ok()
        .and_then(Pid::from_raw)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid old app pid"))?;
    let deadline = Instant::now()
        .checked_add(timeout)
        .unwrap_or_else(Instant::now);
    loop {
        match test_kill_process(pid) {
            Err(rustix::io::Errno::SRCH) => return Ok(()),
            Err(e) => return Err(e.into()),
            Ok(()) => {}
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "old app did not exit; replacement aborted",
            ));
        }
        thread::sleep(POLL_INTERVAL);
    }
}

/// Wait on a process handle: tool failures cannot masquerade as process exit.
#[cfg(windows)]
fn wait_process_exit(raw_pid: u32, timeout: Duration) -> io::Result<()> {
    crate::platform::wait_process_exit(raw_pid, timeout)
}

#[cfg(not(any(unix, windows)))]
fn wait_process_exit(_raw_pid: u32, _timeout: Duration) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

/// 현재 실행 파일을 `<state_dir>/update/relauncher`로 복사한 뒤 별도 프로세스로 띄운다.
pub fn spawn_detached_relauncher(
    relauncher_source_exe: &Path,
    app_bundle: &Path,
    state_dir: &Path,
    from_version: &str,
    to_version: &str,
    wait_pid: Option<u32>,
    health_timeout: Duration,
) -> Result<Child, Error> {
    let dir = state_dir.join(UPDATE_DIR);
    DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    let bin = dir.join(format!("{RELAUNCHER_BIN}{}", std::env::consts::EXE_SUFFIX));
    fs::remove_file(&bin).ok();
    fs::copy(relauncher_source_exe, &bin)?;
    #[cfg(unix)]
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o700))?;

    let mut cmd = crate::platform::background_command(&bin);
    // Windows: 앱 콘솔·프로세스 그룹과 분리한다(앱이 끝나도 relauncher는 남아야 한다, OWE-829).
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    // `krill update`가 relauncher를 기다리는 동안 터미널 Ctrl-C가 교체·새 앱까지 죽이지 않게 한다.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    cmd.arg(RELAUNCH_ARG)
        .arg(app_bundle)
        .arg(state_dir)
        .arg(from_version)
        .arg(to_version)
        .arg(health_timeout.as_millis().to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(pid) = wait_pid {
        cmd.arg(pid.to_string());
    }
    Ok(cmd.spawn()?)
}

/// `krill-app --relaunch-update <bundle> <state_dir> <from> <to> <timeout_ms> [wait_pid]` CLI 진입점.
pub fn maybe_run_relauncher_cli() -> Option<ExitCode> {
    let mut args = std::env::args_os().skip(1);
    if args.next().is_none_or(|a| a != RELAUNCH_ARG) {
        return None;
    }
    // The old app has already quit, so this log is the only place a failure reason can surface.
    krill_log::init(krill_log::Component::App).ok();
    let code = match run_relauncher_args(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!(%e, "relauncher failed");
            ExitCode::FAILURE
        }
    };
    Some(code)
}

pub(super) fn run_relauncher_args(
    mut args: impl Iterator<Item = std::ffi::OsString>,
) -> Result<(), Error> {
    let bundle = PathBuf::from(
        args.next()
            .ok_or_else(|| Error::Config("missing bundle arg".to_owned()))?,
    );
    let state_dir = PathBuf::from(
        args.next()
            .ok_or_else(|| Error::Config("missing state_dir arg".to_owned()))?,
    );
    let from = args
        .next()
        .and_then(|s| s.into_string().ok())
        .ok_or_else(|| Error::Config("missing from_version arg".to_owned()))?;
    let to = args
        .next()
        .and_then(|s| s.into_string().ok())
        .ok_or_else(|| Error::Config("missing to_version arg".to_owned()))?;
    let timeout_ms: u64 = args
        .next()
        .and_then(|s| s.into_string().ok())
        .and_then(|s| s.parse().ok())
        .unwrap_or(30_000);
    let wait_pid: Option<u32> = args
        .next()
        .and_then(|s| s.into_string().ok())
        .and_then(|s| s.parse().ok());

    let before = Journal::load(&state_dir).ok().flatten();
    let result = Config::load_for_bundle(&state_dir, Some(&bundle)).and_then(|cfg| {
        cfg.public_key_bytes()?;
        relaunch_and_verify(
            &bundle,
            &state_dir,
            &from,
            &to,
            wait_pid,
            Duration::from_millis(timeout_ms),
            &CodesignVerifier::from_config(&cfg),
        )
    });
    if let Err(error) = &result {
        let failed = Journal {
            bundle: bundle.clone(),
            from_version: from,
            to_version: to,
            health_timeout_ms: timeout_ms,
            stage: Stage::RolledBack {
                reason: error.to_string(),
            },
        };
        recover_failed_relaunch(&state_dir, &failed, before.as_ref(), wait_pid);
    }
    #[cfg(unix)]
    {
        fs::remove_file(state_dir.join(UPDATE_DIR).join(RELAUNCHER_BIN)).ok();
    }
    result.map(|_| ())
}

/// The update button quits the app before this helper runs, so a failure here
/// must never leave the user with no app and no explanation. When the swap never
/// started, the bundle is untouched: record the failure as a rollback so the next
/// launch explains it and stops re-offering this version, then reopen the old app
/// unless it is still alive.
fn recover_failed_relaunch(
    state_dir: &Path,
    failed: &Journal,
    before: Option<&Journal>,
    old_pid: Option<u32>,
) {
    if Journal::load(state_dir).ok().flatten().as_ref() == before {
        failed.save(state_dir).ok();
    }
    let old_app_alive = old_pid.is_some_and(|pid| wait_process_exit(pid, Duration::ZERO).is_err());
    if !old_app_alive && let Err(error) = spawn_bundle_app(&failed.bundle, state_dir, None) {
        tracing::error!(%error, "could not reopen the app after a failed update");
    }
}

/// 앱이 창과 데몬 연결을 준비한 직후 호출해 relauncher에 정상 기동 신호(`ready`)를 보낸다.
pub fn mark_ready(state_dir: &Path, current_version: &str) {
    // ready를 쓰기 전에 본다: 이 실행이 확정한 업데이트는 아직 Healthy가 아니다(relauncher도 ready를 보고서야 바꾼다).
    let confirmed = Journal::load(state_dir)
        .ok()
        .flatten()
        .filter(|j| j.stage == Stage::Healthy);
    if let Some(path) = std::env::var_os(READY_ENV) {
        write_private_file(&PathBuf::from(path), b"ok\n").ok();
    }
    write_private_file(&ready_path(state_dir, current_version), b"ok\n").ok();
    let bundle_ver = std::env::current_exe()
        .ok()
        .and_then(|exe| super::current_app_bundle_in(None, &exe))
        .and_then(|b| super::bundle_short_version(&b));
    if let Some(ref bv) = bundle_ver
        && bv != current_version
    {
        write_private_file(&ready_path(state_dir, bv), b"ok\n").ok();
    }
    if let Ok(Some(mut journal)) = Journal::load(state_dir)
        && journal.stage == Stage::VerifyingLaunch
        && (journal.to_version == current_version
            || bundle_ver.as_deref() == Some(journal.to_version.as_str()))
    {
        journal.stage = Stage::Healthy;
        journal.save(state_dir).ok();
    }
    if let Some(journal) = confirmed {
        discard_confirmed_backup(MODE, state_dir, &journal);
    }
    prune_stale_update_artifacts(state_dir, current_version, bundle_ver.as_deref());
}

/// Removes stale `ready-*` markers from older versions and deletes the copied `relauncher` binary
/// once no update is in progress (journal is absent, `Healthy`, `RolledBack`, or `Acknowledged`,
/// and `READY_ENV` is not set).
fn prune_stale_update_artifacts(
    state_dir: &Path,
    current_version: &str,
    bundle_version: Option<&str>,
) {
    let dir = state_dir.join(UPDATE_DIR);
    let current_name = format!("ready-{current_version}");
    let bundle_name = bundle_version.map(|v| format!("ready-{v}"));
    let env_ready_path = std::env::var_os(READY_ENV).map(PathBuf::from);
    if let Ok(entries) = fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = entry.file_name().to_str().map(ToOwned::to_owned) else {
                continue;
            };
            if !name.starts_with("ready-") {
                continue;
            }
            if name == current_name
                || bundle_name.as_deref() == Some(name.as_str())
                || env_ready_path.as_deref() == Some(path.as_path())
            {
                continue;
            }
            fs::remove_file(&path).ok();
        }
    }
    let update_in_progress = env_ready_path.is_some()
        || Journal::load(state_dir).ok().flatten().is_some_and(|j| {
            !matches!(
                j.stage,
                Stage::Healthy | Stage::RolledBack { .. } | Stage::Acknowledged
            )
        });
    if !update_in_progress {
        let relauncher = dir.join(format!("{RELAUNCHER_BIN}{}", std::env::consts::EXE_SUFFIX));
        fs::remove_file(&relauncher).ok();
    }
}

fn verified_marker(app_bundle: &Path) -> PathBuf {
    append_ext(app_bundle, "staging.verified")
}

fn staged_entries_path(app_bundle: &Path) -> PathBuf {
    append_ext(app_bundle, "prev.entries")
}

/// 앞선 실행에서 확정(Healthy)된 업데이트의 `.prev` 백업과 소비된 스테이징의 검증 표식을 치운다.
/// Healthy 뒤로 `.prev`는 롤백 원천이 아니다. 확정한 그 실행에서는 구 krilld·krill-link가 `.prev`의 이미지로
/// 아직 돌 수 있어 다음 실행까지 둔다. 못 지운 것(Windows 실행 중 파일)은 `.trash`로 옮기거나 다음 실행에 다시 본다.
pub(super) fn discard_confirmed_backup(mode: Mode, state_dir: &Path, confirmed: &Journal) {
    let bundle = &confirmed.bundle;
    let prev = prev_path(bundle);
    let prev_entries = staged_entries_path(bundle);
    let marker = verified_marker(bundle);
    let staging = staging_path(bundle);
    if !prev.exists() && !prev_entries.exists() && (staging.exists() || !marker.exists()) {
        return;
    }
    let Ok(_lock) = staging_lock(bundle) else {
        return;
    };
    // 잠금을 기다리는 사이 새 교체가 시작됐으면 `.prev`는 그 교체의 백업이다.
    if Journal::load(state_dir).ok().flatten().as_ref() != Some(confirmed) {
        return;
    }
    if !staging.exists() {
        fs::remove_file(&marker).ok();
    }
    fs::remove_file(&prev_entries).ok();
    let result = match mode {
        Mode::InPlace => fs::remove_dir_all(&prev),
        Mode::Rename => {
            let trash = trash_path(bundle);
            rename::purge(&trash);
            rename::clear(&prev, &trash).and_then(|()| fs::remove_dir(&prev))
        }
    };
    if let Err(error) = result
        && error.kind() != io::ErrorKind::NotFound
    {
        tracing::warn!(%error, "confirmed update backup cleanup deferred");
    }
}

/// 시작 시 중간 크래시 저널을 복구하고 롤백 대화상자를 띄운다. ready는 첫 Attached 뒤에 보낸다.
pub fn on_startup(state_dir: PathBuf, window: &mut Window, cx: &mut App) {
    load_rollback(state_dir, true, window, cx);
}

/// Load the journal without waiting on disk on the event loop.
pub fn offer_rollback(state_dir: PathBuf, window: &mut Window, cx: &mut App) {
    load_rollback(state_dir, false, window, cx);
}

fn load_rollback(state_dir: PathBuf, recover: bool, window: &Window, cx: &mut App) {
    let handle = window.window_handle();
    let work_dir = state_dir.clone();
    let work = cx.background_spawn(async move {
        if recover && let Err(error) = recover_journal(&work_dir) {
            tracing::warn!(%error, "update journal recovery failed");
        }
        Journal::load(&work_dir).ok().flatten()
    });
    cx.spawn(async move |cx| {
        let Some(journal) = work.await else {
            return;
        };
        let Stage::RolledBack { reason } = &journal.stage else {
            return;
        };
        let answer = handle.update(cx, |_, window, cx| {
            let detail = text::ROLLBACK_DONE_DETAIL
                .get()
                .replace("{to}", &journal.to_version)
                .replace("{from}", &journal.from_version)
                .replace("{reason}", &localize_reason(reason));
            window.prompt(
                PromptLevel::Warning,
                text::ROLLBACK_DONE_TITLE.get(),
                Some(&detail),
                &[text::OK_BUTTON.get()],
                cx,
            )
        });
        let Ok(answer) = answer else {
            return;
        };
        if answer.await.is_err() {
            return;
        }
        cx.background_executor()
            .spawn(async move {
                // A newer update journal must not be acknowledged by an old dialog.
                if let Ok(Some(mut current)) = Journal::load(&state_dir)
                    && current == journal
                {
                    current.stage = Stage::Acknowledged;
                    current.save(&state_dir).ok();
                }
            })
            .await;
    })
    .detach();
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn update_relaunch_preserves_explicit_state_without_isolating_default_install() {
        let state = Path::new(r"C:\Users\Owen\AppData\Local\Krill");
        let default = Path::new("c:/users/owen/appdata/local/krill");
        for (path, default, explicit, sets_override) in [
            (state, Some(default), false, false),
            (state, Some(default), true, true),
            (Path::new("/isolated-state"), Some(default), false, true),
            (state, None, false, true),
        ] {
            let mut command = Command::new("fixture-not-executed");
            set_relaunch_state(&mut command, path, default, explicit);
            let override_value = command
                .get_envs()
                .find(|(key, _)| *key == "KRILL_STATE_DIR");
            assert_eq!(override_value.is_some(), sets_override);
            if let Some((_, value)) = override_value {
                assert_eq!(value, Some(path.as_os_str()));
            }
        }
    }

    #[test]
    fn regression_config_parse_error_aborts_relauncher() {
        let dir = std::env::temp_dir().join(format!("mk-relaunch-config-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(super::super::CONFIG_FILE),
            "designated_requirement = [",
        )
        .unwrap();
        let args = [
            dir.join("missing.app").into_os_string(),
            dir.clone().into_os_string(),
            "0.1.0".into(),
            "0.2.0".into(),
            "10".into(),
        ];
        let result = run_relauncher_args(args.into_iter());
        fs::remove_dir_all(dir).unwrap();
        assert!(matches!(result, Err(Error::Config(_))), "{result:?}");
    }

    #[test]
    fn regression_swap_and_rollback_preserve_bundle_and_exe_inodes() {
        use std::os::unix::fs::MetadataExt as _;
        #[derive(Debug)]
        struct Accept;
        impl CodeVerifier for Accept {
            fn verify(&self, _: &Path) -> Result<(), Error> {
                Ok(())
            }
        }

        fn compile_signed_macho(out: &Path, exit_code: u8) {
            use std::io::Write as _;
            let mut child = Command::new("/usr/bin/clang")
                .args(["-x", "c", "-", "-o"])
                .arg(out)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(format!("int main(void) {{ return {exit_code}; }}\n").as_bytes())
                .unwrap();
            let res = child.wait_with_output().unwrap();
            assert!(
                res.status.success(),
                "{}",
                String::from_utf8_lossy(&res.stderr)
            );
            let cs = Command::new("/usr/bin/codesign")
                .args(["--force", "--sign", "-"])
                .arg(out)
                .status()
                .unwrap();
            assert!(cs.success());
        }

        let dir = std::env::temp_dir().join(format!("mk-relaunch-inode-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        let app = dir.join("Krill.app");
        let staging = staging_path(&app);
        let state = dir.join("state");
        fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
        fs::create_dir_all(staging.join("Contents/MacOS")).unwrap();
        fs::write(staging.join(super::super::BUNDLE_INFO), r#"<?xml version="1.0"?><plist version="1.0"><dict><key>CFBundleShortVersionString</key><string>0.2.0</string></dict></plist>"#).unwrap();
        let app_exe = app.join("Contents/MacOS/krill-app");
        let staging_exe = staging.join("Contents/MacOS/krill-app");
        compile_signed_macho(&app_exe, 11);
        compile_signed_macho(&staging_exe, 22);

        // Execute old Mach-O before swap to populate XNU UBC cs_blob cache
        assert_eq!(Command::new(&app_exe).status().unwrap().code(), Some(11));

        let bundle_ino = fs::metadata(&app).unwrap().ino();
        let macos_ino = fs::metadata(app.join("Contents/MacOS")).unwrap().ino();
        let exe_ino_before = fs::metadata(&app_exe).unwrap().ino();

        swap_bundles(
            &app,
            &state,
            "0.1.0",
            "0.2.0",
            Duration::from_secs(1),
            &Accept,
        )
        .unwrap();
        assert_eq!(fs::metadata(&app).unwrap().ino(), bundle_ino);
        assert_eq!(
            fs::metadata(app.join("Contents/MacOS")).unwrap().ino(),
            macos_ino
        );
        let exe_ino_after_swap = fs::metadata(&app_exe).unwrap().ino();
        assert_ne!(exe_ino_after_swap, exe_ino_before);
        // Must execute cleanly without Apple Silicon XNU cs_blob SIGKILL (-9)
        assert_eq!(Command::new(&app_exe).status().unwrap().code(), Some(22));

        rollback(&app, &state, "test rollback").unwrap();
        assert_eq!(fs::metadata(&app).unwrap().ino(), bundle_ino);
        assert_eq!(
            fs::metadata(app.join("Contents/MacOS")).unwrap().ino(),
            macos_ino
        );
        let exe_ino_after_rollback = fs::metadata(&app_exe).unwrap().ino();
        assert_ne!(exe_ino_after_rollback, exe_ino_after_swap);
        assert_eq!(Command::new(&app_exe).status().unwrap().code(), Some(11));

        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn relaunch_and_verify_acquires_staging_lock_before_rollback() {
        #[derive(Debug)]
        struct Accept;
        impl CodeVerifier for Accept {
            fn verify(&self, _: &Path) -> Result<(), Error> {
                Ok(())
            }
        }

        let dir =
            std::env::temp_dir().join(format!("mk-relaunch-rollback-lock-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        let app = dir.join("Krill.app");
        let staging = staging_path(&app);
        let state = dir.join("state");
        let started = dir.join("started");
        let release = dir.join("release");
        fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
        fs::create_dir_all(staging.join("Contents/MacOS")).unwrap();
        fs::write(
            staging.join(super::super::BUNDLE_INFO),
            r#"<?xml version="1.0"?><plist version="1.0"><dict><key>CFBundleShortVersionString</key><string>0.2.0</string></dict></plist>"#,
        )
        .unwrap();

        let old_exe = app.join(APP_EXE);
        fs::write(&old_exe, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&old_exe, fs::Permissions::from_mode(0o755)).unwrap();

        let new_exe = staging.join(APP_EXE);
        fs::write(
            &new_exe,
            format!(
                "#!/bin/sh\n: > '{}'\ni=0\nwhile [ ! -f '{}' ] && [ $i -lt 200 ]; do sleep 0.02; i=$((i+1)); done\nexit 1\n",
                started.display(),
                release.display(),
            ),
        )
        .unwrap();
        fs::set_permissions(&new_exe, fs::Permissions::from_mode(0o755)).unwrap();

        let app_bg = app.clone();
        let state_bg = state.clone();
        let worker = thread::spawn(move || {
            relaunch_and_verify(
                &app_bg,
                &state_bg,
                "0.1.0",
                "0.2.0",
                None,
                Duration::from_secs(5),
                &Accept,
            )
        });

        let wait_deadline = Instant::now() + Duration::from_secs(5);
        while !started.exists() && Instant::now() < wait_deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(started.exists(), "new app must have started after swap");

        // Hold staging_lock while the new app exits non-zero; rollback must wait for it.
        let lock = staging_lock(&app).unwrap();
        fs::write(&release, b"go").unwrap();
        thread::sleep(Duration::from_millis(120));
        assert!(
            prev_path(&app).exists(),
            "rollback must not proceed while staging_lock is held"
        );
        assert_eq!(
            Journal::load(&state).unwrap().unwrap().stage,
            Stage::VerifyingLaunch
        );
        drop(lock);

        let outcome = worker.join().unwrap().unwrap();
        match outcome {
            RelaunchOutcome::RolledBack { mut restored, .. } => {
                restored.kill().ok();
                restored.wait().ok();
            }
            RelaunchOutcome::Updated { mut child } => {
                child.kill().ok();
                child.wait().ok();
                panic!("expected rollback");
            }
        }
        assert!(!prev_path(&app).exists());
        assert!(matches!(
            Journal::load(&state).unwrap().unwrap().stage,
            Stage::RolledBack { .. }
        ));
        fs::remove_dir_all(dir).ok();
    }
}

#[cfg(test)]
mod backup_cleanup_tests {
    use super::*;

    /// 업데이트를 확정한 실행은 `.prev`를 남기고, 그다음 실행이 `.prev`와 소비된 스테이징의 표식을 치운다.
    /// Windows에서는 못 지우는 파일이 있으면 미뤘다가 다음 실행에 마저 지운다.
    #[test]
    fn next_run_after_healthy_discards_prev_and_stale_marker() {
        let root = std::env::temp_dir().join(format!("krill-prev-cleanup-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let bundle = root.join("Krill");
        let state = root.join("state");
        let prev = prev_path(&bundle);
        fs::create_dir_all(prev.join("sub")).unwrap();
        fs::create_dir_all(&bundle).unwrap();
        fs::write(prev.join("sub").join("krilld.exe"), b"old").unwrap();
        fs::write(prev.join("krill-link.exe"), b"old").unwrap();
        fs::write(verified_marker(&bundle), b"[]").unwrap();
        fs::write(staged_entries_path(&bundle), b"[\"krill-app.exe\"]").unwrap();
        Journal {
            bundle: bundle.clone(),
            from_version: "0.1.0".to_owned(),
            to_version: "0.2.0".to_owned(),
            health_timeout_ms: 1,
            stage: Stage::VerifyingLaunch,
        }
        .save(&state)
        .unwrap();

        mark_ready(&state, "0.2.0");
        assert_eq!(
            Journal::load(&state).unwrap().unwrap().stage,
            Stage::Healthy
        );
        assert!(
            prev.join("krill-link.exe").exists(),
            "confirming run keeps .prev"
        );

        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;
            // FILE_SHARE_READ만: 지우기·이름 바꾸기를 막는 사용 중 파일.
            let busy = fs::OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(prev.join("krill-link.exe"))
                .unwrap();
            mark_ready(&state, "0.2.0");
            assert!(prev.join("krill-link.exe").exists());
            drop(busy);
        }

        mark_ready(&state, "0.2.0");
        assert!(!prev.exists());
        assert!(!verified_marker(&bundle).exists());
        assert!(!staged_entries_path(&bundle).exists());
        assert!(bundle.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn recover_waits_for_staging_lock_and_reloads_journal_after_concurrent_swap() {
        let root = std::env::temp_dir().join(format!("krill-recover-lock-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let bundle = root.join("Krill.app");
        let state = root.join("state");
        let prev = prev_path(&bundle);
        fs::create_dir_all(&bundle).unwrap();
        fs::create_dir_all(&prev).unwrap();
        fs::write(bundle.join("version"), b"0.2.0").unwrap();
        fs::write(prev.join("version"), b"0.1.0").unwrap();
        Journal {
            bundle: bundle.clone(),
            from_version: "0.1.0".to_owned(),
            to_version: "0.2.0".to_owned(),
            health_timeout_ms: 5_000,
            stage: Stage::MovingToPrev,
        }
        .save(&state)
        .unwrap();

        let lock = staging_lock(&bundle).unwrap();
        let state_bg = state.clone();
        let (entered, ready) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            entered.send(()).unwrap();
            recover_with(MODE, &state_bg)
        });
        ready.recv().unwrap();
        std::thread::sleep(Duration::from_millis(25));

        // Simulate the in-flight swap completing while holding `staging_lock`.
        Journal {
            bundle: bundle.clone(),
            from_version: "0.1.0".to_owned(),
            to_version: "0.2.0".to_owned(),
            health_timeout_ms: 5_000,
            stage: Stage::VerifyingLaunch,
        }
        .save(&state)
        .unwrap();
        drop(lock);

        let recovered = waiter.join().unwrap().unwrap().unwrap();
        assert_eq!(recovered.stage, Stage::VerifyingLaunch);
        assert!(
            prev.join("version").exists(),
            ".prev backup must remain intact"
        );
        assert_eq!(fs::read(bundle.join("version")).unwrap(), b"0.2.0");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn concurrent_journal_saves_use_unique_temp_files_without_racing() {
        let root = std::env::temp_dir().join(format!("krill-journal-race-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let state = root.join("state");
        let bundle = root.join("Krill.app");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let mut handles = Vec::new();
        for idx in 0..8_u64 {
            let barrier = std::sync::Arc::clone(&barrier);
            let state = state.clone();
            let bundle = bundle.clone();
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                for iter in 0..30_u64 {
                    let journal = Journal {
                        bundle: bundle.clone(),
                        from_version: "0.1.0".to_owned(),
                        to_version: format!("0.2.{idx}"),
                        health_timeout_ms: 1_000 + iter,
                        stage: if iter.is_multiple_of(2) {
                            Stage::VerifyingLaunch
                        } else {
                            Stage::Healthy
                        },
                    };
                    journal.save(&state).unwrap();
                }
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        let loaded = Journal::load(&state).unwrap().unwrap();
        assert_eq!(loaded.from_version, "0.1.0");
        let leftovers: Vec<_> = fs::read_dir(state.join(UPDATE_DIR))
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mark_ready_prunes_stale_ready_markers_and_relauncher_only_when_idle() {
        let root = std::env::temp_dir().join(format!("krill-ready-prune-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let state = root.join("state");
        let update_dir = state.join(UPDATE_DIR);
        fs::create_dir_all(&update_dir).unwrap();

        let old_ready_1 = update_dir.join("ready-0.4.30");
        let old_ready_2 = update_dir.join("ready-0.4.31");
        let current_ready = update_dir.join("ready-0.4.32");
        let relauncher =
            update_dir.join(format!("{RELAUNCHER_BIN}{}", std::env::consts::EXE_SUFFIX));
        fs::write(&old_ready_1, b"ok\n").unwrap();
        fs::write(&old_ready_2, b"ok\n").unwrap();
        fs::write(&relauncher, b"fake-relauncher-binary").unwrap();

        // While an update is still VerifyingLaunch, relauncher must be preserved even as stale
        // ready-* markers from older versions are cleaned up.
        Journal {
            bundle: root.join("Krill.app"),
            from_version: "0.4.31".into(),
            to_version: "0.4.32".into(),
            health_timeout_ms: 5_000,
            stage: Stage::VerifyingLaunch,
        }
        .save(&state)
        .unwrap();
        prune_stale_update_artifacts(&state, "0.4.32", None);
        assert!(!old_ready_1.exists(), "old ready-* markers must be deleted");
        assert!(!old_ready_2.exists(), "old ready-* markers must be deleted");
        assert!(
            relauncher.exists(),
            "relauncher must stay intact while update is in progress"
        );

        // Once healthy, mark_ready writes current ready marker and deletes the stale relauncher.
        Journal {
            bundle: root.join("Krill.app"),
            from_version: "0.4.31".into(),
            to_version: "0.4.32".into(),
            health_timeout_ms: 5_000,
            stage: Stage::Healthy,
        }
        .save(&state)
        .unwrap();
        fs::write(&old_ready_1, b"ok\n").unwrap();
        mark_ready(&state, "0.4.32");
        assert!(current_ready.exists(), "current version ready marker kept");
        assert!(!old_ready_1.exists(), "stale ready marker deleted");
        assert!(
            !relauncher.exists(),
            "stale relauncher binary must be deleted once healthy"
        );

        // Stage::Acknowledged (after user dismisses the rollback dialog) must also delete relauncher.
        fs::write(&relauncher, b"fake-relauncher-after-rollback-ack").unwrap();
        Journal {
            bundle: root.join("Krill.app"),
            from_version: "0.4.31".into(),
            to_version: "0.4.32".into(),
            health_timeout_ms: 5_000,
            stage: Stage::Acknowledged,
        }
        .save(&state)
        .unwrap();
        prune_stale_update_artifacts(&state, "0.4.31", None);
        assert!(
            !relauncher.exists(),
            "stale relauncher binary must be deleted when journal stage is Acknowledged"
        );

        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn run_relauncher_args_removes_copied_unix_relauncher_before_returning() {
        let root = std::env::temp_dir().join(format!(
            "krill-relauncher-self-clean-{}",
            std::process::id()
        ));
        fs::remove_dir_all(&root).ok();
        let state = root.join("state");
        let update_dir = state.join(UPDATE_DIR);
        fs::create_dir_all(&update_dir).unwrap();
        let relauncher = update_dir.join(RELAUNCHER_BIN);
        fs::write(&relauncher, b"copied-103mb-relauncher").unwrap();

        let bundle = root.join("Krill.app");
        let self_pid = std::process::id().to_string();
        let args = [
            bundle.as_os_str().to_os_string(),
            state.as_os_str().to_os_string(),
            std::ffi::OsString::from("0.4.32"),
            std::ffi::OsString::from("0.4.33"),
            std::ffi::OsString::from("500"),
            std::ffi::OsString::from(self_pid),
        ];
        // No public key configured -> fails before bundle swap while current pid is alive,
        // and still cleans up `state/update/relauncher` on exit.
        let res = run_relauncher_args(args.into_iter());
        assert!(res.is_err());
        assert!(
            !relauncher.exists(),
            "run_relauncher_args must remove copied Unix relauncher binary before returning"
        );

        fs::remove_dir_all(root).unwrap();
    }
}
