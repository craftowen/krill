//! 0600 원자 저장 기기 레지스트리와 5분 일회용 페어링 티켓. 호출자는 한 잠금으로 직렬화한다.
use super::e2ee::{invalid, random};
use krill_proto::mobile::{PairedMobileDevice, PairingTicket};
use krill_proto::os::fs::{DirBuilderExt, OpenOptionsExt};
use ring::{digest, hmac};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

pub const TICKET_TTL_MS: u64 = 300_000;
const MAX_DEVICES: usize = 32;
#[derive(Debug)]
pub(super) enum AuthRejection {
    Capacity,
    Cooldown,
}
impl std::fmt::Display for AuthRejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Capacity => "mobile device limit reached; revoke an unused device",
            Self::Cooldown => "mobile authentication cooldown",
        })
    }
}
impl std::error::Error for AuthRejection {}
const MAX_FILE: u64 = 1 << 20;
/// 재접속 인증마다 fsync하지 않는다. `last_seen_ms`는 이 간격으로만(또는 다른 변경과 함께) 디스크에 남긴다.
const SEEN_FLUSH_MS: u64 = 600_000;

#[derive(Debug)]
pub struct Devices {
    path: Option<PathBuf>,
    entries: Vec<PairedMobileDevice>,
    ticket: Option<PairingTicket>,
    /// 홈 화면 PWA 넘김용 별도 일회용 티켓(열려 있는 데스크톱 QR 티켓을 덮어쓰지 않는다).
    install_ticket: Option<PairingTicket>,
    /// 인증 실패 예산. 기기별(회수된 기기 포함, 상한 64개)과 새 QR 페어링(`None`)을 분리한다.
    budgets: HashMap<Option<String>, Budget>,
    /// 마지막으로 성공한 저장 시각(ms). 0이면 이 프로세스에서 아직 저장하지 않았다.
    saved_at: u64,
}
impl Devices {
    pub fn open(dir: Option<&Path>) -> io::Result<Self> {
        if let Some(d) = dir
            && let Ok(entries) = fs::read_dir(d)
        {
            for entry in entries.flatten() {
                if let Some(name) = entry.file_name().to_str()
                    && name.starts_with(".mobile-")
                    && std::path::Path::new(name)
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("tmp"))
                {
                    fs::remove_file(entry.path()).ok();
                }
            }
        }
        let path = dir.map(|d| d.join("mobile-devices.json"));
        let devices = match path.as_deref().map(read_private).transpose()?.flatten() {
            Some(bytes) => {
                let devices: Vec<PairedMobileDevice> =
                    serde_json::from_slice(&bytes).map_err(io::Error::other)?;
                if devices.len() > MAX_DEVICES {
                    return Err(invalid());
                }
                for device in &devices {
                    decode_hex::<32>(&device.shared_secret_hash)?;
                }
                devices
            }
            None => Vec::new(),
        };
        Ok(Self {
            path,
            entries: devices,
            ticket: None,
            install_ticket: None,
            budgets: HashMap::new(),
            saved_at: 0,
        })
    }
    /// 상태 응답에 재접속 검증자를 포함하지 않는다.
    pub fn list(&self) -> Vec<PairedMobileDevice> {
        self.entries
            .iter()
            .map(|d| {
                let mut d = d.clone();
                d.shared_secret_hash.clear();
                d
            })
            .collect()
    }
    pub fn active_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|d| d.revoked_at_ms.is_none())
            .count()
    }
    pub fn ticket(&self, now: u64) -> Option<&PairingTicket> {
        self.ticket.as_ref().filter(|t| now < t.expires_at_ms)
    }
    pub fn install_ticket(&self, now: u64) -> Option<&PairingTicket> {
        self.install_ticket
            .as_ref()
            .filter(|t| now < t.expires_at_ms)
    }
    pub fn clear_ticket(&mut self) {
        self.ticket = None;
    }
    pub fn clear_all_tickets(&mut self) {
        self.ticket = None;
        self.install_ticket = None;
    }
    pub fn mint(&mut self, now: u64, rotate: bool) -> io::Result<PairingTicket> {
        if !rotate && let Some(t) = self.ticket(now) {
            return Ok(t.clone());
        }
        let ticket = PairingTicket {
            token: random()?,
            secret: random()?,
            expires_at_ms: now.saturating_add(TICKET_TTL_MS),
        };
        self.ticket = Some(ticket.clone());
        Ok(ticket)
    }
    /// 홈 화면 PWA 설치 넘김 전용 티켓 발급: 기존 데스크톱 QR 티켓을 건드리지 않는다.
    pub fn mint_install(&mut self, now: u64, force_rotate: bool) -> io::Result<PairingTicket> {
        if !force_rotate
            && let Some(t) = self
                .install_ticket(now)
                .filter(|t| t.expires_at_ms.saturating_sub(now) >= 30_000)
        {
            return Ok(t.clone());
        }
        let ticket = PairingTicket {
            token: random()?,
            secret: random()?,
            expires_at_ms: now.saturating_add(TICKET_TTL_MS),
        };
        self.install_ticket = Some(ticket.clone());
        Ok(ticket)
    }
    /// 실패 예산은 ticket 회전으로 초기화하지 않는다. 주소가 아니라 주장한 인증 주체별로 세어 주소 우회를 막고,
    /// 한 기기(회수된 폰 포함)의 실패가 다른 기기의 재접속을 막지 않게 한다.
    pub fn attempt(&mut self, now: u64, device_id: Option<&str>) -> io::Result<()> {
        self.check_cooldown(now, device_id)?;
        let budget = self.budget(device_id);
        budget.failures = budget.failures.saturating_add(1);
        if budget.failures >= 5 {
            budget.retry_at = now.saturating_add(60_000);
        }
        Ok(())
    }
    /// 연결 성공·전송 중단은 실패 예산을 소모하지 않는다.
    pub fn check_cooldown(&mut self, now: u64, device_id: Option<&str>) -> io::Result<()> {
        let budget = self.budget(device_id);
        if now < budget.retry_at {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                AuthRejection::Cooldown,
            ));
        }
        if budget.retry_at != 0 {
            *budget = Budget::default();
        }
        Ok(())
    }
    fn budget(&mut self, device_id: Option<&str>) -> &mut Budget {
        // 등록된 기기(활성 + 회수된 기기)는 기기별 예산을 써서 회수된 폰의 재접속이 새 QR(`None`)을 막지 않게 한다.
        // 알 수 없는 임의 device_id는 보안 계약대로 `None` 미인증 예산을 공유한다.
        let key = device_id
            .filter(|id| self.entries.iter().any(|d| d.device_id == *id))
            .map(str::to_owned);
        self.budgets.entry(key).or_default()
    }
    pub fn pairing_secret(&self, token: &[u8; 32], now: u64) -> io::Result<[u8; 32]> {
        if let Some(ticket) = self.ticket(now)
            && equal(&ticket.token, token)
        {
            return Ok(ticket.secret);
        }
        if let Some(ticket) = self.install_ticket(now)
            && equal(&ticket.token, token)
        {
            return Ok(ticket.secret);
        }
        Err(invalid())
    }
    pub fn device_secret(&self, id: &str) -> io::Result<[u8; 32]> {
        let d = self
            .entries
            .iter()
            .find(|d| d.device_id == id && d.revoked_at_ms.is_none())
            .ok_or_else(invalid)?;
        decode_hex(&d.shared_secret_hash)
    }
    /// AEAD proof를 확인한 뒤에만 호출한다. 디스크 저장 성공 후 티켓을 소멸시킨다.
    pub fn pair(
        &mut self,
        token: &[u8; 32],
        label: &str,
        now: u64,
    ) -> io::Result<(PairedMobileDevice, [u8; 32])> {
        self.pairing_secret(token, now)?;
        if self.active_count() >= MAX_DEVICES {
            return Err(io::Error::new(
                io::ErrorKind::StorageFull,
                AuthRejection::Capacity,
            ));
        }
        if label.len() > 128 {
            return Err(invalid());
        }
        let credential = random()?;
        let hash = digest::digest(&digest::SHA256, &credential);
        let device = PairedMobileDevice {
            device_id: hex(&random()?),
            label: label.to_owned(),
            key_fingerprint: hex(hash.as_ref().get(..8).ok_or_else(invalid)?),
            shared_secret_hash: hex(hash.as_ref()),
            created_at_ms: now,
            last_seen_ms: now,
            revoked_at_ms: None,
        };
        let mut next = self.entries.clone();
        next.retain(|d| d.revoked_at_ms.is_none());
        next.push(device.clone());
        let consumed_primary = self.ticket(now).is_some_and(|t| equal(&t.token, token));
        self.save(&next)?;
        self.saved_at = now;
        self.entries = next;
        if consumed_primary {
            self.ticket = None;
        } else {
            self.install_ticket = None;
        }
        self.budgets.remove(&None);
        let mut public = device;
        public.shared_secret_hash.clear();
        Ok((public, credential))
    }
    /// 메모리의 `last_seen_ms`만 바꾸고, 마지막 저장 뒤 `SEEN_FLUSH_MS`가 지났을 때만 디스크에 쓴다.
    /// 저장 실패는 인증을 막지 않는다(메모리 값은 다음 저장 때 함께 남는다).
    pub fn seen(&mut self, id: &str, now: u64) -> io::Result<()> {
        let d = self
            .entries
            .iter_mut()
            .find(|d| d.device_id == id && d.revoked_at_ms.is_none())
            .ok_or_else(invalid)?;
        d.last_seen_ms = now;
        if now.saturating_sub(self.saved_at) >= SEEN_FLUSH_MS {
            match self.save(&self.entries) {
                Ok(()) => self.saved_at = now,
                Err(error) => tracing::warn!(kind=?error.kind(), "mobile last_seen save failed"),
            }
        }
        self.budgets.remove(&Some(id.to_owned()));
        Ok(())
    }
    pub fn revoke(&mut self, id: Option<&str>, all: bool, now: u64) -> io::Result<usize> {
        if !all && id.is_none() {
            return Err(invalid());
        }
        let mut next = self.entries.clone();
        let mut count = 0;
        for d in &mut next {
            if d.revoked_at_ms.is_none() && (all || Some(d.device_id.as_str()) == id) {
                d.revoked_at_ms = Some(now);
                count += 1;
            }
        }
        self.save(&next)?;
        self.saved_at = now;
        self.entries = next;
        let active = &self.entries;
        self.budgets.retain(|key, _| {
            key.as_ref().is_none_or(|id| {
                active
                    .iter()
                    .any(|d| &d.device_id == id && d.revoked_at_ms.is_none())
            })
        });
        // 전체 회수 또는 마지막 활성 기기 회수 시 대기 QR과 홈 화면 넘김 티켓도 폐기해야 즉시 노출이 끝난다.
        if all || self.active_count() == 0 {
            self.clear_all_tickets();
        }
        if let Some(dir) = self.path.as_deref().and_then(Path::parent) {
            super::push::prune_persisted_subscriptions(dir, id, all);
        }
        Ok(count)
    }
    fn save(&self, devices: &[PairedMobileDevice]) -> io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        write_private(
            path,
            &serde_json::to_vec(devices).map_err(io::Error::other)?,
        )
    }
}
#[derive(Debug, Default)]
struct Budget {
    failures: u8,
    retry_at: u64,
}
/// 본인 소유·0600·심볼릭 링크 아님을 확인하고 읽는다. 없으면 `None`.
pub(super) fn read_private(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let file = match crate::os::open_no_follow(OpenOptions::new().read(true), path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > MAX_FILE || !crate::os::private_to_me(&meta, 0o077) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE.saturating_add(1))
        .read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}
/// 0600 임시 파일 → fsync → rename → 디렉터리 fsync.
pub(super) fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path.parent().ok_or_else(invalid)?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let meta = fs::symlink_metadata(dir)?;
    if !meta.is_dir() || !crate::os::private_to_me(&meta, 0o022) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let tmp = dir.join(format!(".mobile-{}.tmp", hex(&random()?)));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        #[cfg(unix)]
        file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&tmp, path)?;
        // Windows는 디렉터리를 File::open으로 열지 못한다(os error 5, OWE-835 실측).
        #[cfg(unix)]
        fs::File::open(dir)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        fs::remove_file(tmp).ok();
    }
    result
}
fn equal(a: &[u8], b: &[u8]) -> bool {
    let key = hmac::Key::new(hmac::HMAC_SHA256, a);
    let other = hmac::Key::new(hmac::HMAC_SHA256, b);
    hmac::verify(
        &key,
        b"mk-mobile-auth",
        hmac::sign(&other, b"mk-mobile-auth").as_ref(),
    )
    .is_ok()
}
pub fn hex(bytes: &[u8]) -> String {
    {
        use std::fmt::Write as _;
        bytes.iter().fold(String::new(), |mut out, b| {
            write!(out, "{b:02x}").ok();
            out
        })
    }
}
pub fn decode_hex<const N: usize>(value: &str) -> io::Result<[u8; N]> {
    if value.len() != N.saturating_mul(2) {
        return Err(invalid());
    }
    let mut out = [0; N];
    for (slot, pair) in out.iter_mut().zip(value.as_bytes().as_chunks::<2>().0) {
        let text = std::str::from_utf8(pair).map_err(|_| invalid())?;
        *slot = u8::from_str_radix(text, 16).map_err(|_| invalid())?;
    }
    Ok(out)
}

#[cfg(test)]
#[cfg(unix)]
mod tests;

#[cfg(test)]
#[cfg(unix)]
mod orphan_tmp_tests {
    use super::*;

    #[test]
    fn open_sweeps_stale_mobile_tmp_files() {
        let random_bytes = random().unwrap_or([0; 32]);
        let dir = std::env::temp_dir().join(format!("mk-mobile-tmp-{}", hex(&random_bytes)));
        assert!(fs::create_dir_all(&dir).is_ok());
        let stale = dir.join(".mobile-0123456789abcdef.tmp");
        let keep = dir.join("other.tmp");
        assert!(fs::write(&stale, b"partial").is_ok());
        assert!(fs::write(&keep, b"keep").is_ok());
        assert!(Devices::open(Some(&dir)).is_ok());
        assert!(!stale.exists());
        assert!(keep.exists());
        fs::remove_dir_all(dir).ok();
    }
}
