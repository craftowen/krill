//! 마스터 키(macOS 키체인, Linux는 상태 디렉터리의 0600 파일, Windows는 같은 자리의 DPAPI 봉인 파일)와 세그먼트별 인증 암호화.
//! 잠정 MK-024 포맷에 대한 암호 의존은 이 모듈에 둔다.

use std::fmt;
use std::io;
#[cfg(target_os = "macos")]
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use ring::{
    aead, hkdf,
    rand::{SecureRandom as _, SystemRandom},
};
#[cfg(all(target_os = "macos", test))]
use security_framework::os::macos::keychain::SecKeychain;
#[cfg(target_os = "macos")]
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

#[cfg(target_os = "macos")]
pub(super) const SERVICE: &str = "com.krill.segment-key.v3";
#[cfg(target_os = "macos")]
pub(super) const LEGACY_SERVICE: &str = "com.krill.segment-key.v2";
pub(super) const SALT_LEN: usize = 32;
/// 파일 기반 키 로드의 프로세스 내 직렬화.
static KEY_FILE_LOCK: Mutex<()> = Mutex::new(());
/// 파일 기반 키 이름(상태 디렉터리 바로 아래).
const KEY_FILE: &str = "segment.key";

pub(super) struct Key(Zeroizing<[u8; 32]>);

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Key([redacted])")
    }
}

impl Key {
    #[cfg(all(target_os = "macos", not(test)))]
    pub(super) fn load(
        root: &Path,
        existing: impl FnOnce() -> io::Result<bool>,
    ) -> io::Result<Arc<Self>> {
        if krill_log::is_test_process()
            || !crate::usage::accounts::agy_native::backend::is_real_home_for_state_path(root)
        {
            return Self::load_from_file(
                root,
                existing,
                |k| Ok(k.to_vec()),
                |b| Self::from_slice(&b),
            );
        }
        let account = crate::mobile::devices::hex(&Sha256::digest(
            root.canonicalize()?.as_os_str().as_bytes(),
        ));
        Self::load_with_keychain(&account, existing, |spec| {
            crate::keychain_key::load_or_create_default(spec)
        })
    }

    #[cfg(all(target_os = "macos", test))]
    pub(super) fn load(
        root: &Path,
        existing: impl FnOnce() -> io::Result<bool>,
    ) -> io::Result<Arc<Self>> {
        Self::load_from_file(root, existing, |k| Ok(k.to_vec()), |b| Self::from_slice(&b))
    }

    /// 헤드리스 Linux VM에는 키체인이 없다. 키를 상태 디렉터리의 0600 파일에 둔다(디스크 권한만큼만 보호된다).
    /// Windows는 같은 파일에 DPAPI(현재 사용자 범위)로 봉인한 blob을 둔다. 다른 사용자·다른 기기에서는 풀리지 않는다.
    /// 임시 파일을 다 쓴 뒤 `link`로 자리에 놓아, 경쟁하는 생성자가 반쯤 쓴 키를 읽거나 기존 키를 덮어쓰지 않는다.
    #[cfg(any(target_os = "linux", windows))]
    pub(super) fn load(
        root: &Path,
        existing: impl FnOnce() -> io::Result<bool>,
    ) -> io::Result<Arc<Self>> {
        Self::load_from_file(root, existing, seal, Self::unseal)
    }

    /// 파일 기반 키 로드/생성(프로세스 내 `KEY_FILE_LOCK` + 128비트 랜덤 임시 파일로 동시 경쟁 방지).
    pub(super) fn load_from_file(
        root: &Path,
        existing: impl FnOnce() -> io::Result<bool>,
        seal_fn: impl FnOnce(&[u8]) -> io::Result<Vec<u8>>,
        unseal_fn: impl FnOnce(Vec<u8>) -> io::Result<Self>,
    ) -> io::Result<Arc<Self>> {
        use krill_proto::os::fs::OpenOptionsExt as _;
        use std::io::Write as _;
        let _lock = KEY_FILE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let path = root.join(KEY_FILE);
        match std::fs::read(&path) {
            Ok(bytes) => return unseal_fn(bytes).map(Arc::new),
            Err(e) if e.kind() == io::ErrorKind::NotFound && !existing()? => {}
            Err(e) => return Err(unavailable(&e)),
        }
        let mut bytes = Zeroizing::new([0; 32]);
        let rng = SystemRandom::new();
        rng.fill(bytes.as_mut()).map_err(crypto_error)?;
        // 봉인부터 한다. DPAPI가 없는 로그온(SSH 키 인증 등)에서 실패해도 빈 임시 파일을 남기지 않는다.
        let sealed = seal_fn(bytes.as_ref())?;
        let mut suffix = [0u8; 16];
        rng.fill(&mut suffix).map_err(crypto_error)?;
        let tmp = root.join(format!(
            ".{KEY_FILE}.{}.{}",
            std::process::id(),
            crate::mobile::devices::hex(&suffix)
        ));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        if let Err(e) = file.write_all(&sealed).and_then(|()| file.sync_all()) {
            drop(file);
            std::fs::remove_file(&tmp).ok();
            return Err(e);
        }
        drop(file);
        let placed = std::fs::hard_link(&tmp, &path);
        std::fs::remove_file(&tmp).ok();
        match placed {
            Ok(()) => Ok(Arc::new(Self(bytes))),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                unseal_fn(std::fs::read(&path)?).map(Arc::new)
            }
            Err(e) => Err(e),
        }
    }

    /// 키 파일 내용을 키로 되돌린다. 풀지 못하면(다른 사용자의 DPAPI blob·변조) 키를 새로 만들지 않고 거부한다.
    #[cfg(any(target_os = "linux", windows))]
    fn unseal(bytes: Vec<u8>) -> io::Result<Self> {
        let bytes = Zeroizing::new(bytes);
        #[cfg(windows)]
        let bytes = crate::sys::unprotect(&bytes).map_err(|e| unavailable(&e))?;
        Self::from_slice(&bytes)
    }

    /// 명시한 키체인만 검색한다. 테스트는 임시 키체인으로 같은 경로를 검증한다.
    #[cfg(all(target_os = "macos", test))]
    pub(super) fn load_from(
        root: &Path,
        existing: impl FnOnce() -> io::Result<bool>,
        keychain: &SecKeychain,
        keychain_path: Option<&Path>,
    ) -> io::Result<Arc<Self>> {
        let account = crate::mobile::devices::hex(&Sha256::digest(
            root.canonicalize()?.as_os_str().as_bytes(),
        ));
        Self::load_with_keychain(&account, existing, |spec| {
            crate::keychain_key::load_or_create_in_keychain(spec, keychain, keychain_path)
        })
    }

    #[cfg(target_os = "macos")]
    fn load_with_keychain(
        account: &str,
        existing: impl FnOnce() -> io::Result<bool>,
        mut fetch: impl FnMut(
            crate::keychain_key::KeychainSpec<'_>,
        ) -> Result<Zeroizing<[u8; 32]>, crate::keychain_key::KeyLoadError>,
    ) -> io::Result<Arc<Self>> {
        // First attempt read-only lookup (checks upgrade-resilient v3, then auto-migrates readable v2).
        match fetch(crate::keychain_key::KeychainSpec {
            service: SERVICE,
            legacy_service: Some(LEGACY_SERVICE),
            account,
            allow_create: false,
            check_legacy: true,
        }) {
            Ok(bytes) => Ok(Arc::new(Self(bytes))),
            Err(err)
                if matches!(
                    err.kind,
                    crate::keychain_key::KeyLoadErrorKind::NotFound
                        | crate::keychain_key::KeyLoadErrorKind::LegacyAclLocked(_)
                ) =>
            {
                if existing()? {
                    return Err(err.into_io_error("segment key unavailable"));
                }
                // No encrypted v2 segments exist on disk yet: create a fresh upgrade-resilient v3 key.
                fetch(crate::keychain_key::KeychainSpec {
                    service: SERVICE,
                    legacy_service: None,
                    account,
                    allow_create: true,
                    check_legacy: false,
                })
                .map(|bytes| Arc::new(Self(bytes)))
                .map_err(|create_err| create_err.into_io_error("segment key unavailable"))
            }
            Err(err) => Err(err.into_io_error("segment key unavailable")),
        }
    }

    pub(super) fn from_slice(bytes: &[u8]) -> io::Result<Self> {
        let bytes = bytes.try_into().map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, "invalid segment key length")
        })?;
        Ok(Self(Zeroizing::new(bytes)))
    }

    fn derive(&self, salt: &[u8; SALT_LEN]) -> io::Result<aead::LessSafeKey> {
        // Part of the on-disk v2 format, independent of the product display name.
        let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, salt).extract(self.0.as_ref());
        let okm = prk
            .expand(&[b"krill segment v2"], &aead::AES_256_GCM)
            .map_err(crypto_error)?;
        Ok(aead::LessSafeKey::new(aead::UnboundKey::from(okm)))
    }
}

fn unavailable(e: &io::Error) -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!("segment key unavailable ({e})"),
    )
}

/// 키 파일에 쓸 바이트. Linux는 키 그대로, Windows는 DPAPI blob.
#[cfg(target_os = "linux")]
#[expect(clippy::unnecessary_wraps, reason = "Windows 판과 같은 시그니처")]
fn seal(key: &[u8]) -> io::Result<Vec<u8>> {
    Ok(key.to_vec())
}

#[cfg(windows)]
fn seal(key: &[u8]) -> io::Result<Vec<u8>> {
    crate::sys::protect(key)
}

/// 세그먼트 키. 암호화가 꺼진 기록기는 기동 때 `sessions/`를 전수로 열어 v2를 찾지 않고,
/// v2 세그먼트를 처음 읽을 때 기존 키만 찾는다(새로 만들지 않는다). 찾지 못한 결과도 기억해
/// 읽을 때마다 키체인을 다시 부르지 않는다.
#[derive(Debug)]
pub(super) struct Keyring {
    root: PathBuf,
    key: OnceLock<Option<Arc<Key>>>,
}

impl Keyring {
    pub(super) fn ready(key: Arc<Key>) -> Arc<Self> {
        Arc::new(Self {
            root: PathBuf::new(),
            key: OnceLock::from(Some(key)),
        })
    }

    pub(super) fn existing(root: &Path) -> Arc<Self> {
        Arc::new(Self {
            root: root.to_path_buf(),
            key: OnceLock::new(),
        })
    }

    pub(super) fn get(&self) -> io::Result<&Key> {
        self.key
            .get_or_init(|| {
                Key::load(&self.root, || Ok(true))
                    .inspect_err(|e| {
                        tracing::warn!(
                            kind = ?e.kind(),
                            "encrypted history found without a segment key"
                        );
                    })
                    .ok()
            })
            .as_deref()
            .ok_or_else(key_unavailable)
    }
}

pub(super) fn key_unavailable() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "segment key unavailable")
}

fn crypto_error(_: ring::error::Unspecified) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "segment authentication failed")
}

/// 세그먼트마다 무작위 256비트 salt로 별도 키를 유도한다. nonce는 청크 순번(0부터)이며 재개하지 않는다.
/// 헤더 전체와 salt가 AAD여서 세션·seq·크기 변조, 다른 파일의 청크 교체, 순서 변경을 거부한다.
pub(super) struct Stream {
    key: aead::LessSafeKey,
    aad: Vec<u8>,
    index: u64,
}

impl Stream {
    pub(super) fn create(key: &Key, header: &[u8]) -> io::Result<(Self, [u8; SALT_LEN])> {
        let mut salt = [0; SALT_LEN];
        SystemRandom::new().fill(&mut salt).map_err(crypto_error)?;
        Ok((Self::open(key, header, &salt)?, salt))
    }

    pub(super) fn open(key: &Key, header: &[u8], salt: &[u8; SALT_LEN]) -> io::Result<Self> {
        let mut aad = header.to_vec();
        aad.extend_from_slice(salt);
        Ok(Self {
            key: key.derive(salt)?,
            aad,
            index: 0,
        })
    }

    fn nonce(&mut self) -> io::Result<aead::Nonce> {
        let index = self.index;
        self.index = self
            .index
            .checked_add(1)
            .ok_or_else(|| io::Error::other("segment nonce exhausted"))?;
        let mut nonce = [0; aead::NONCE_LEN];
        if let Some(tail) = nonce.get_mut(4..) {
            tail.copy_from_slice(&index.to_be_bytes());
        }
        Ok(aead::Nonce::assume_unique_for_key(nonce))
    }

    pub(super) fn seal(&mut self, body: &mut Vec<u8>) -> io::Result<()> {
        let nonce = self.nonce()?;
        self.key
            .seal_in_place_append_tag(nonce, aead::Aad::from(&self.aad), body)
            .map_err(crypto_error)
    }

    pub(super) fn decrypt<'a>(&mut self, body: &'a mut [u8]) -> io::Result<&'a [u8]> {
        let nonce = self.nonce()?;
        self.key
            .open_in_place(nonce, aead::Aad::from(&self.aad), body)
            .map(|b| &*b)
            .map_err(crypto_error)
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn key_file_is_dpapi_sealed_reused_and_required_when_data_exists() {
        let root = std::env::temp_dir().join(format!("krilld-dpapi-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        std::fs::create_dir_all(&root).unwrap();
        assert!(
            Key::load(&root, || Ok(true)).is_err(),
            "데이터가 있는데 키가 없으면 새로 만들지 않는다"
        );
        if crate::sys::user_dpapi_unavailable() {
            // DPAPI가 없는 로그온(SSH 키 인증 등): 키 생성은 실패하고, 평문 키·빈 임시 파일을 남기지 않는다.
            assert!(Key::load(&root, || Ok(false)).is_err());
            assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
            eprintln!(
                "user DPAPI unavailable in this logon (SSH key auth?): sealed key path not exercised"
            );
            std::fs::remove_dir_all(root).unwrap();
            return;
        }
        let first = Key::load(&root, || Ok(false)).unwrap();
        let sealed = std::fs::read(root.join(KEY_FILE)).unwrap();
        assert!(sealed.len() > 32, "평문 32바이트가 아니라 DPAPI blob이다");
        assert!(!sealed.windows(32).any(|w| w == first.0.as_ref()));
        let second = Key::load(&root, || Ok(true)).unwrap();
        assert_eq!(first.0.as_ref(), second.0.as_ref());
        let mut bad = sealed;
        if let Some(b) = bad.get_mut(40) {
            *b ^= 1;
        }
        std::fs::write(root.join(KEY_FILE), bad).unwrap();
        let err = Key::load(&root, || Ok(true)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod concurrent_file_key_tests {
    use super::*;

    #[test]
    fn concurrent_file_key_initialization_returns_single_key() {
        let root = Arc::new(
            std::env::temp_dir().join(format!("krilld-file-key-race-{}", std::process::id())),
        );
        std::fs::remove_dir_all(root.as_ref()).ok();
        std::fs::create_dir_all(root.as_ref()).unwrap();

        let barrier = Arc::new(std::sync::Barrier::new(8));
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let root = Arc::clone(&root);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    Key::load_from_file(
                        &root,
                        || Ok(false),
                        |b| Ok(b.to_vec()),
                        |b| Key::from_slice(&b),
                    )
                    .unwrap()
                })
            })
            .collect();

        let keys: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        let disk = std::fs::read(root.join(KEY_FILE)).unwrap();
        assert_eq!(disk.len(), 32);
        for key in &keys {
            assert_eq!(key.0.as_ref(), disk.as_slice());
        }
        std::fs::remove_dir_all(root.as_ref()).ok();
    }
}
