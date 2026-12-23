//! RFC 8292 VAPID (`ES256`) + RFC 8291 (`aes128gcm`) background Web Push for Krill Mobile PWA.
//!
//! Strictly lazy: opens zero files, generates zero keys, and spawns zero background threads
//! until a mobile device calls a `push.*` RPC or persisted subscriptions exist on disk.
//! Outbound delivery reuses [`crate::bots::http_client`] over pure `std` threads (zero `tokio`,
//! zero `unsafe`) with [`SsrfPolicy::StrictExternal`] in production.

use crate::bots::http_client::{
    self, HttpMethod, HttpRequest, RequestCancelSlot, SsrfPolicy, base64url_encode,
};
use crate::mobile::devices::{read_private, write_private};
use crate::session::lock;
use ring::aead::{AES_128_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use ring::agreement::{self, ECDH_P256, EphemeralPrivateKey, UnparsedPublicKey};
use ring::hkdf::{self, HKDF_SHA256};
use ring::rand::{SecureRandom as _, SystemRandom};
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::io;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use zeroize::Zeroizing;

/// Maximum paired device Web Push subscriptions stored per daemon.
pub const MAX_SUBSCRIPTIONS: usize = 32;
/// Maximum subscription endpoint URL length accepted.
const MAX_ENDPOINT_LEN: usize = 2048;
/// Maximum UTF-8 byte length of the JSON notification payload before RFC 8291 encryption.
pub const MAX_PAYLOAD_BYTES: usize = 3072;
/// Consecutive delivery failures before auto-pruning an unreachable subscription.
const MAX_CONSECUTIVE_FAILURES: u32 = 10;
/// Suppress identical `(tag, body)` bursts within this window (except `test`).
const DEDUPE_WINDOW: Duration = Duration::from_secs(5);
/// Maximum cached dedupe keys kept in memory on the worker thread.
const MAX_DEDUPE_ENTRIES: usize = 256;
/// Bounded event queue depth so daemon hot paths never block.
const CHANNEL_CAPACITY: usize = 64;
/// Outbound HTTP timeout per push endpoint request.
const PUSH_HTTP_TIMEOUT: Duration = Duration::from_secs(10);
/// Maximum HTTP response body accepted from a push service.
const PUSH_MAX_RESPONSE_BYTES: usize = 16 * 1024;
/// VAPID JWT expiration horizon (12 hours; APNs/FCM allow up to 24h).
const VAPID_EXP_SECS: u64 = 12 * 3600;
/// RFC 8292 `sub` claim.
const VAPID_SUBJECT: &str = "mailto:noreply@krill.app";
/// RFC 8188 record size (`rs`) for single-record `aes128gcm` Web Push payloads.
const AES128GCM_RS: u32 = 4096;
/// Uncompressed SEC1 NIST P-256 public key length (`0x04 || X[32] || Y[32]`).
const P256_UNCOMPRESSED_LEN: usize = 65;
/// RFC 8291 subscriber `auth` secret length (128 bits).
const AUTH_SECRET_LEN: usize = 16;
/// Relative storage paths under `<state_dir>/mobile/`.
const MOBILE_SUBDIR: &str = "mobile";
const VAPID_KEY_FILE: &str = "vapid.key";
const SUBSCRIPTIONS_FILE: &str = "web-push.json";
const WORKER_STACK_BYTES: usize = 512 * 1024;

thread_local! {
    static CURRENT_MOBILE_DEVICE: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// RAII guard binding the authenticated mobile `device_id` to the current IPC worker thread.
pub(crate) struct CurrentDeviceGuard {
    previous: Option<String>,
}

impl fmt::Debug for CurrentDeviceGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CurrentDeviceGuard").finish_non_exhaustive()
    }
}

impl Drop for CurrentDeviceGuard {
    fn drop(&mut self) {
        CURRENT_MOBILE_DEVICE.with(|slot| {
            *slot.borrow_mut() = self.previous.take();
        });
    }
}

/// Binds `device_id` to the current thread until the returned guard is dropped.
pub(crate) fn install_current_device(device_id: String) -> CurrentDeviceGuard {
    let previous = CURRENT_MOBILE_DEVICE.with(|slot| slot.borrow_mut().replace(device_id));
    CurrentDeviceGuard { previous }
}

/// Returns the authenticated mobile `device_id` bound to the current IPC worker thread, if any.
pub(crate) fn current_device_id() -> Option<String> {
    CURRENT_MOBILE_DEVICE.with(|slot| slot.borrow().clone())
}

#[cfg(test)]
pub(crate) fn with_current_device<T>(device_id: &str, f: impl FnOnce() -> T) -> T {
    let _guard = install_current_device(device_id.to_owned());
    f()
}

const fn default_true() -> bool {
    true
}

/// Per-device notification category toggles. All default to `true`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "frozen WebPushPrefs JSON wire contract with six independent category toggles"
)]
pub struct WebPushPrefs {
    #[serde(default = "default_true")]
    pub bot_reply: bool,
    #[serde(default = "default_true")]
    pub bot_needs: bool,
    #[serde(default = "default_true")]
    pub bot_permission: bool,
    #[serde(default = "default_true")]
    pub bot_access: bool,
    #[serde(default = "default_true")]
    pub session_waiting: bool,
    #[serde(default = "default_true")]
    pub session_done: bool,
}

impl Default for WebPushPrefs {
    fn default() -> Self {
        Self {
            bot_reply: true,
            bot_needs: true,
            bot_permission: true,
            bot_access: true,
            session_waiting: true,
            session_done: true,
        }
    }
}

/// Subscriber encryption keys sent in `push.subscribe`.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebPushKeys {
    pub p256dh: String,
    pub auth: String,
}

impl fmt::Debug for WebPushKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebPushKeys")
            .field("p256dh", &"<redacted>")
            .field("auth", &"<redacted>")
            .finish()
    }
}

/// Notification categories matching the frozen `sw.js` / `settings.js` contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PushCategory {
    BotReply,
    BotNeeds,
    BotPermission,
    BotAccess,
    SessionWaiting,
    SessionDone,
    Test,
}

impl PushCategory {
    #[must_use]
    pub const fn allows(self, prefs: WebPushPrefs) -> bool {
        match self {
            Self::BotReply => prefs.bot_reply,
            Self::BotNeeds => prefs.bot_needs,
            Self::BotPermission => prefs.bot_permission,
            Self::BotAccess => prefs.bot_access,
            Self::SessionWaiting => prefs.session_waiting,
            Self::SessionDone => prefs.session_done,
            Self::Test => true,
        }
    }

    #[must_use]
    pub const fn urgency(self) -> &'static str {
        match self {
            Self::BotNeeds | Self::BotPermission | Self::SessionWaiting | Self::Test => "high",
            Self::BotReply | Self::BotAccess | Self::SessionDone => "normal",
        }
    }
}

/// JSON payload encrypted via RFC 8291 `aes128gcm` and decrypted by the PWA Service Worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushNotification {
    pub title: String,
    pub body: String,
    pub tag: String,
    pub hash: String,
    pub category: PushCategory,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_uid: Option<String>,
    pub ts: u64,
}

/// Response for `push.config`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PushConfigReply {
    pub ok: bool,
    pub supported: bool,
    pub vapid_public_key: String,
    pub subscribed: bool,
    pub endpoint_host: Option<String>,
    pub prefs: WebPushPrefs,
    pub subscription_count: usize,
}

/// Response for `push.subscribe`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PushSubscribeReply {
    pub ok: bool,
    pub subscribed: bool,
    pub endpoint_host: String,
    pub prefs: WebPushPrefs,
}

/// Response for `push.unsubscribe`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PushUnsubscribeReply {
    pub ok: bool,
    pub subscribed: bool,
}

/// Response for `push.update_prefs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PushUpdatePrefsReply {
    pub ok: bool,
    pub prefs: WebPushPrefs,
}

/// Response for `push.test`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PushTestReply {
    pub ok: bool,
    pub delivered: usize,
    pub failed: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_code: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Persisted subscription entry. `Debug` intentionally redacts `endpoint` path/tokens, `p256dh`,
/// and `auth` so secrets never leak into logs or panic traces.
#[derive(Clone, Serialize, Deserialize)]
pub struct StoredSubscription {
    pub device_id: String,
    pub endpoint: String,
    pub endpoint_host: String,
    pub p256dh: String,
    pub auth: String,
    #[serde(default)]
    pub prefs: WebPushPrefs,
    #[serde(default)]
    pub created_at_ms: u64,
    #[serde(default)]
    pub updated_at_ms: u64,
    #[serde(default)]
    pub consecutive_failures: u32,
}

impl fmt::Debug for StoredSubscription {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredSubscription")
            .field("device_id", &self.device_id)
            .field("endpoint_host", &self.endpoint_host)
            .field("p256dh", &"<redacted>")
            .field("auth", &"<redacted>")
            .field("prefs", &self.prefs)
            .field("consecutive_failures", &self.consecutive_failures)
            .finish_non_exhaustive()
    }
}

#[derive(Default, Serialize, Deserialize)]
struct PersistedPushFile {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    subscriptions: Vec<StoredSubscription>,
}

const fn default_version() -> u32 {
    1
}

/// Loaded VAPID P-256 signing identity. Raw PKCS#8 bytes are zeroized on drop.
struct VapidIdentity {
    pkcs8_der: Zeroizing<Vec<u8>>,
    public_key_b64url: String,
}

impl fmt::Debug for VapidIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VapidIdentity")
            .field("public_key_b64url", &self.public_key_b64url)
            .finish_non_exhaustive()
    }
}

impl VapidIdentity {
    fn from_pkcs8(pkcs8: Zeroizing<Vec<u8>>) -> io::Result<Self> {
        let rng = SystemRandom::new();
        let kp = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &pkcs8, &rng)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid VAPID PKCS#8 key"))?;
        let pub_bytes = kp.public_key().as_ref();
        if pub_bytes.len() != P256_UNCOMPRESSED_LEN || pub_bytes.first() != Some(&0x04) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unexpected VAPID public key format",
            ));
        }
        let public_key_b64url = base64url_encode(pub_bytes);
        Ok(Self {
            pkcs8_der: pkcs8,
            public_key_b64url,
        })
    }

    fn generate() -> io::Result<Self> {
        let rng = SystemRandom::new();
        let doc = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
            .map_err(|_| io::Error::other("VAPID key generation failed"))?;
        Self::from_pkcs8(Zeroizing::new(doc.as_ref().to_vec()))
    }

    fn keypair(&self) -> io::Result<EcdsaKeyPair> {
        let rng = SystemRandom::new();
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &self.pkcs8_der, &rng)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid VAPID key"))
    }

    fn sign_authorization(&self, endpoint: &str, now_secs: u64) -> io::Result<String> {
        let aud = origin_from_endpoint(endpoint)?;
        let exp = now_secs.saturating_add(VAPID_EXP_SECS);
        let header_json = r#"{"typ":"JWT","alg":"ES256"}"#;
        let claims_json = serde_json::to_string(&serde_json::json!({
            "aud": aud,
            "exp": exp,
            "sub": VAPID_SUBJECT,
        }))
        .map_err(io::Error::other)?;
        let header_b64 = base64url_encode(header_json.as_bytes());
        let claims_b64 = base64url_encode(claims_json.as_bytes());
        let signing_input = format!("{header_b64}.{claims_b64}");
        let kp = self.keypair()?;
        let rng = SystemRandom::new();
        let sig = kp
            .sign(&rng, signing_input.as_bytes())
            .map_err(|_| io::Error::other("VAPID JWT signing failed"))?;
        let sig_b64 = base64url_encode(sig.as_ref());
        Ok(format!(
            "vapid t={signing_input}.{sig_b64}, k={}",
            self.public_key_b64url
        ))
    }
}

struct PushState {
    loaded: bool,
    vapid: Option<VapidIdentity>,
    subscriptions: Vec<StoredSubscription>,
}

enum WorkItem {
    Notify(PushNotification),
}

struct WorkerHandle {
    tx: SyncSender<WorkItem>,
    join: Option<JoinHandle<()>>,
}

struct Inner {
    state_dir: Option<PathBuf>,
    state: Mutex<PushState>,
    has_any: AtomicBool,
    allow_loopback_http: bool,
    cancel: Arc<AtomicBool>,
    active_socket: RequestCancelSlot,
}

/// Strictly-lazy daemon Web Push manager shared by `Registry`, `Gateway`, and `pwa_rpc`.
pub struct WebPushService {
    inner: Arc<Inner>,
    worker: Mutex<Option<WorkerHandle>>,
}

impl fmt::Debug for WebPushService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebPushService")
            .field("has_subscriptions", &self.has_subscriptions())
            .field("allow_loopback_http", &self.inner.allow_loopback_http)
            .finish_non_exhaustive()
    }
}

impl Drop for WebPushService {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl WebPushService {
    /// Creates a strictly-lazy [`WebPushService`]. Opens zero files and spawns zero threads.
    #[must_use]
    pub fn new(state_dir: Option<&Path>) -> Self {
        Self::new_with_policy(state_dir, false)
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn new_for_test(state_dir: Option<&Path>, allow_loopback_http: bool) -> Self {
        Self::new_with_policy(state_dir, allow_loopback_http)
    }

    fn new_with_policy(state_dir: Option<&Path>, allow_loopback_http: bool) -> Self {
        let dir_owned = state_dir.map(Path::to_path_buf);
        let has_file = dir_owned
            .as_deref()
            .is_some_and(Self::has_persisted_subscriptions);
        Self {
            inner: Arc::new(Inner {
                state_dir: dir_owned,
                state: Mutex::new(PushState {
                    loaded: !has_file,
                    vapid: None,
                    subscriptions: Vec::new(),
                }),
                has_any: AtomicBool::new(has_file),
                allow_loopback_http,
                cancel: Arc::new(AtomicBool::new(false)),
                active_socket: Arc::new(Mutex::new(None)),
            }),
            worker: Mutex::new(None),
        }
    }

    /// Cheap filesystem check used at daemon boot to decide whether persisted subscriptions exist.
    #[must_use]
    pub fn has_persisted_subscriptions(state_dir: &Path) -> bool {
        subscriptions_path(state_dir).is_file()
    }

    /// Fast atomic check: `false` guarantees zero active subscriptions and zero work needed.
    #[must_use]
    pub fn has_subscriptions(&self) -> bool {
        self.inner.has_any.load(Ordering::Acquire)
    }

    /// Returns whether the background delivery worker thread has been spawned.
    #[cfg(test)]
    pub(crate) fn worker_running(&self) -> bool {
        lock(&self.worker).is_some()
    }

    /// Flushes/cancels any in-flight push HTTP request and joins the background worker cleanly.
    pub fn shutdown(&self) {
        self.inner.cancel.store(true, Ordering::Release);
        http_client::cancel_active_request(&self.inner.active_socket);
        let handle = lock(&self.worker).take();
        if let Some(mut handle) = handle {
            drop(handle.tx);
            if let Some(join) = handle.join.take() {
                join.join().ok();
            }
        }
    }

    /// Handles `push.config` scoped to `device_id`. Lazily creates/loads the VAPID keypair.
    pub fn config(&self, device_id: Option<&str>) -> io::Result<PushConfigReply> {
        let mut st = lock(&self.inner.state);
        self.inner.ensure_loaded(&mut st)?;
        let vapid_public_key = self.inner.ensure_vapid(&mut st)?.public_key_b64url.clone();
        let sub = device_id.and_then(|id| st.subscriptions.iter().find(|s| s.device_id == id));
        let reply = PushConfigReply {
            ok: true,
            supported: true,
            vapid_public_key,
            subscribed: sub.is_some(),
            endpoint_host: sub.map(|s| s.endpoint_host.clone()),
            prefs: sub.map_or_else(WebPushPrefs::default, |s| s.prefs),
            subscription_count: st.subscriptions.len(),
        };
        drop(st);
        Ok(reply)
    }

    /// Handles `push.subscribe` scoped to the authenticated `device_id`.
    pub fn subscribe(
        &self,
        device_id: &str,
        endpoint: &str,
        keys: &WebPushKeys,
        prefs: Option<WebPushPrefs>,
    ) -> io::Result<PushSubscribeReply> {
        validate_device_id(device_id)?;
        let validated = validate_endpoint(endpoint, self.inner.allow_loopback_http)?;
        let p256dh_bytes = validate_p256dh(&keys.p256dh)?;
        let auth_bytes = validate_auth_secret(&keys.auth)?;
        let normalized_p256dh = base64url_encode(&p256dh_bytes);
        let normalized_auth = base64url_encode(&auth_bytes);
        let now = now_ms();

        let (endpoint_host, effective_prefs) = {
            let mut st = lock(&self.inner.state);
            self.inner.ensure_loaded(&mut st)?;
            let _ = self.inner.ensure_vapid(&mut st)?;

            let existing_idx = st
                .subscriptions
                .iter()
                .position(|s| s.device_id == device_id);
            let existing_prefs = existing_idx
                .and_then(|idx| st.subscriptions.get(idx))
                .map(|s| s.prefs);
            let existing_created = existing_idx
                .and_then(|idx| st.subscriptions.get(idx))
                .map(|s| s.created_at_ms);

            // Deduplicate if another stale entry held the exact same endpoint.
            st.subscriptions
                .retain(|s| s.device_id == device_id || s.endpoint != validated.endpoint);

            let effective_prefs = prefs.or(existing_prefs).unwrap_or_default();
            let entry = StoredSubscription {
                device_id: device_id.to_owned(),
                endpoint: validated.endpoint,
                endpoint_host: validated.endpoint_host.clone(),
                p256dh: normalized_p256dh,
                auth: normalized_auth,
                prefs: effective_prefs,
                created_at_ms: existing_created.unwrap_or(now),
                updated_at_ms: now,
                consecutive_failures: 0,
            };

            if let Some(slot) = st
                .subscriptions
                .iter_mut()
                .find(|s| s.device_id == device_id)
            {
                *slot = entry;
            } else {
                if st.subscriptions.len() >= MAX_SUBSCRIPTIONS {
                    return Err(io::Error::new(
                        io::ErrorKind::StorageFull,
                        "Web Push subscription limit reached",
                    ));
                }
                st.subscriptions.push(entry);
            }

            self.inner.persist_subscriptions(&st.subscriptions)?;
            self.inner
                .has_any
                .store(!st.subscriptions.is_empty(), Ordering::Release);
            (validated.endpoint_host, effective_prefs)
        };

        self.ensure_worker_started();
        Ok(PushSubscribeReply {
            ok: true,
            subscribed: true,
            endpoint_host,
            prefs: effective_prefs,
        })
    }

    /// Handles `push.unsubscribe` scoped to the authenticated `device_id`.
    pub fn unsubscribe(
        &self,
        device_id: &str,
        endpoint: Option<&str>,
    ) -> io::Result<PushUnsubscribeReply> {
        validate_device_id(device_id)?;
        let mut st = lock(&self.inner.state);
        self.inner.ensure_loaded(&mut st)?;
        let filter_ep = endpoint.map(str::trim).filter(|s| !s.is_empty());
        let before = st.subscriptions.len();
        st.subscriptions.retain(|s| {
            if s.device_id != device_id {
                return true;
            }
            if let Some(ep) = filter_ep {
                s.endpoint != ep
            } else {
                false
            }
        });
        if st.subscriptions.len() != before {
            self.inner.persist_subscriptions(&st.subscriptions)?;
            self.inner
                .has_any
                .store(!st.subscriptions.is_empty(), Ordering::Release);
        }
        let still_subscribed = st.subscriptions.iter().any(|s| s.device_id == device_id);
        drop(st);
        Ok(PushUnsubscribeReply {
            ok: true,
            subscribed: still_subscribed,
        })
    }

    /// Handles `push.update_prefs` scoped to the authenticated `device_id`.
    pub fn update_prefs(
        &self,
        device_id: &str,
        prefs: WebPushPrefs,
    ) -> io::Result<PushUpdatePrefsReply> {
        validate_device_id(device_id)?;
        let mut st = lock(&self.inner.state);
        self.inner.ensure_loaded(&mut st)?;
        if let Some(sub) = st
            .subscriptions
            .iter_mut()
            .find(|s| s.device_id == device_id)
        {
            sub.prefs = prefs;
            sub.updated_at_ms = now_ms();
            self.inner.persist_subscriptions(&st.subscriptions)?;
        }
        drop(st);
        Ok(PushUpdatePrefsReply { ok: true, prefs })
    }

    /// Handles `push.test`: synchronously attempts delivery to the calling device's subscription.
    pub fn send_test(&self, device_id: &str) -> io::Result<PushTestReply> {
        validate_device_id(device_id)?;
        let (sub, vapid_pkcs8) = {
            let mut st = lock(&self.inner.state);
            self.inner.ensure_loaded(&mut st)?;
            let Some(sub) = st
                .subscriptions
                .iter()
                .find(|s| s.device_id == device_id)
                .cloned()
            else {
                return Ok(PushTestReply {
                    ok: false,
                    delivered: 0,
                    failed: 0,
                    status_code: None,
                    error: Some("This device is not subscribed to Web Push.".to_owned()),
                });
            };
            let vapid = self.inner.ensure_vapid(&mut st)?;
            (sub, vapid.pkcs8_der.clone())
        };
        let vapid = VapidIdentity::from_pkcs8(vapid_pkcs8)?;
        let notification = PushNotification {
            title: "Krill".to_owned(),
            body: "Background push notifications are active.".to_owned(),
            tag: "krill-test".to_owned(),
            hash: "#/settings".to_owned(),
            category: PushCategory::Test,
            bot_id: None,
            session_id: None,
            item_uid: None,
            ts: now_ms(),
        };
        let payload = encode_bounded_payload(&notification)?;
        let outcome = self
            .inner
            .deliver_to_subscription(&vapid, &sub, &notification, &payload);
        self.inner.apply_delivery_outcome(&sub.endpoint, &outcome);
        Ok(match outcome {
            DeliveryOutcome::Delivered { status } => PushTestReply {
                ok: true,
                delivered: 1,
                failed: 0,
                status_code: Some(status),
                error: None,
            },
            DeliveryOutcome::Pruned { status } => PushTestReply {
                ok: false,
                delivered: 0,
                failed: 1,
                status_code: Some(status),
                error: Some(format!(
                    "Push subscription expired (HTTP {status}). Please re-enable notifications."
                )),
            },
            DeliveryOutcome::HttpError { status } => PushTestReply {
                ok: false,
                delivered: 0,
                failed: 1,
                status_code: Some(status),
                error: Some(format!("Push service returned HTTP {status}.")),
            },
            DeliveryOutcome::TransportError(msg) => PushTestReply {
                ok: false,
                delivered: 0,
                failed: 1,
                status_code: None,
                error: Some(msg),
            },
        })
    }

    /// Removes push subscriptions when a paired mobile device is revoked (or `all == true`).
    pub fn revoke_device(&self, device_id: Option<&str>, all: bool) {
        if !all && device_id.is_none() {
            return;
        }
        if !self.has_subscriptions() {
            let loaded = lock(&self.inner.state).loaded;
            if loaded {
                return;
            }
        }
        let mut st = lock(&self.inner.state);
        if self.inner.ensure_loaded(&mut st).is_err() {
            return;
        }
        let before = st.subscriptions.len();
        if all {
            st.subscriptions.clear();
        } else if let Some(id) = device_id {
            st.subscriptions.retain(|s| s.device_id != id);
        }
        if st.subscriptions.len() != before {
            self.inner.persist_subscriptions(&st.subscriptions).ok();
            self.inner
                .has_any
                .store(!st.subscriptions.is_empty(), Ordering::Release);
        }
    }

    /// Enqueues a notification for asynchronous background delivery.
    ///
    /// Strictly non-blocking: returns immediately if no subscriptions exist or the bounded queue
    /// is full, so daemon locks and hot paths are never stalled.
    pub fn notify(&self, notification: PushNotification) {
        if !self.has_subscriptions() || self.inner.cancel.load(Ordering::Acquire) {
            return;
        }
        let Some(tx) = self.ensure_worker_started() else {
            return;
        };
        if let Err(TrySendError::Full(_)) = tx.try_send(WorkItem::Notify(notification)) {
            tracing::debug!("web push queue full; dropping notification");
        }
    }

    fn ensure_worker_started(&self) -> Option<SyncSender<WorkItem>> {
        if self.inner.cancel.load(Ordering::Acquire) {
            return None;
        }
        let mut guard = lock(&self.worker);
        if let Some(ref handle) = *guard {
            return Some(handle.tx.clone());
        }
        let (tx, rx) = mpsc::sync_channel::<WorkItem>(CHANNEL_CAPACITY);
        let inner = Arc::clone(&self.inner);
        let join = thread::Builder::new()
            .name("mobile-web-push".into())
            .stack_size(WORKER_STACK_BYTES)
            .spawn(move || {
                crate::alloc::mobile_thread().ok();
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run_delivery_worker(&inner, &rx);
                }))
                .is_err()
                {
                    tracing::error!("mobile-web-push worker panicked");
                }
            })
            .ok()?;
        let sender = tx.clone();
        *guard = Some(WorkerHandle {
            tx,
            join: Some(join),
        });
        Some(sender)
    }
}

/// Prunes persisted Web Push subscriptions directly on disk when [`crate::mobile::devices::Devices::revoke`]
/// runs without a live [`WebPushService`] handle. No-op when `mobile/web-push.json` does not exist.
pub(crate) fn prune_persisted_subscriptions(state_dir: &Path, device_id: Option<&str>, all: bool) {
    if !all && device_id.is_none() {
        return;
    }
    let path = subscriptions_path(state_dir);
    let Ok(Some(bytes)) = read_private(&path) else {
        return;
    };
    let Ok(mut file) = serde_json::from_slice::<PersistedPushFile>(&bytes) else {
        return;
    };
    let before = file.subscriptions.len();
    if all {
        file.subscriptions.clear();
    } else if let Some(id) = device_id {
        file.subscriptions.retain(|s| s.device_id != id);
    }
    if file.subscriptions.len() != before
        && let Ok(encoded) = serde_json::to_vec(&file)
    {
        write_private_no_symlink(&path, &encoded).ok();
    }
}

enum DeliveryOutcome {
    Delivered { status: u16 },
    Pruned { status: u16 },
    HttpError { status: u16 },
    TransportError(String),
}

impl Inner {
    fn ensure_loaded(&self, st: &mut PushState) -> io::Result<()> {
        if st.loaded {
            return Ok(());
        }
        st.loaded = true;
        let Some(ref dir) = self.state_dir else {
            self.has_any.store(false, Ordering::Release);
            return Ok(());
        };
        let path = subscriptions_path(dir);
        let Some(bytes) = read_private(&path)? else {
            self.has_any.store(false, Ordering::Release);
            return Ok(());
        };
        let parsed: PersistedPushFile = serde_json::from_slice(&bytes)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        let mut valid = Vec::new();
        for sub in parsed.subscriptions {
            if valid.len() >= MAX_SUBSCRIPTIONS {
                break;
            }
            if validate_device_id(&sub.device_id).is_ok()
                && validate_endpoint(&sub.endpoint, self.allow_loopback_http).is_ok()
                && validate_p256dh(&sub.p256dh).is_ok()
                && validate_auth_secret(&sub.auth).is_ok()
            {
                valid.push(sub);
            }
        }
        self.has_any.store(!valid.is_empty(), Ordering::Release);
        st.subscriptions = valid;
        Ok(())
    }

    fn ensure_vapid<'a>(&self, st: &'a mut PushState) -> io::Result<&'a VapidIdentity> {
        if st.vapid.is_none() {
            let loaded = if let Some(ref dir) = self.state_dir {
                let path = vapid_key_path(dir);
                if let Some(raw) = read_private(&path)? {
                    Some(VapidIdentity::from_pkcs8(Zeroizing::new(raw))?)
                } else {
                    let generated = VapidIdentity::generate()?;
                    write_private_no_symlink(&path, &generated.pkcs8_der)?;
                    Some(generated)
                }
            } else {
                Some(VapidIdentity::generate()?)
            };
            st.vapid = loaded;
        }
        st.vapid
            .as_ref()
            .ok_or_else(|| io::Error::other("VAPID identity unavailable"))
    }

    fn persist_subscriptions(&self, subs: &[StoredSubscription]) -> io::Result<()> {
        let Some(ref dir) = self.state_dir else {
            return Ok(());
        };
        let path = subscriptions_path(dir);
        let payload = PersistedPushFile {
            version: 1,
            subscriptions: subs.to_vec(),
        };
        let bytes = serde_json::to_vec(&payload).map_err(io::Error::other)?;
        write_private_no_symlink(&path, &bytes)
    }

    fn deliver_to_subscription(
        &self,
        vapid: &VapidIdentity,
        sub: &StoredSubscription,
        notification: &PushNotification,
        payload: &[u8],
    ) -> DeliveryOutcome {
        if let Err(err) = validate_endpoint(&sub.endpoint, self.allow_loopback_http) {
            return DeliveryOutcome::TransportError(sanitize_delivery_error(&err));
        }
        let Ok(ua_public) = decode_b64url_exact::<P256_UNCOMPRESSED_LEN>(&sub.p256dh) else {
            return DeliveryOutcome::TransportError("Invalid subscriber key.".to_owned());
        };
        let Ok(auth_secret) = decode_b64url_exact::<AUTH_SECRET_LEN>(&sub.auth) else {
            return DeliveryOutcome::TransportError("Invalid auth secret.".to_owned());
        };
        let Ok(encrypted) = encrypt_aes128gcm(payload, &ua_public, &auth_secret) else {
            return DeliveryOutcome::TransportError("Web Push encryption failed.".to_owned());
        };
        let Ok(auth_header) = vapid.sign_authorization(&sub.endpoint, now_secs()) else {
            return DeliveryOutcome::TransportError("VAPID signing failed.".to_owned());
        };
        let ssrf_policy = if self.allow_loopback_http {
            SsrfPolicy::AllowLoopback
        } else {
            SsrfPolicy::StrictExternal
        };
        let mut req = HttpRequest::new(HttpMethod::Post, sub.endpoint.clone())
            .with_header("Content-Type", "application/octet-stream")
            .with_header("Content-Encoding", "aes128gcm")
            .with_header("TTL", "86400")
            .with_header("Urgency", notification.category.urgency())
            .with_header("Authorization", auth_header)
            .with_body(encrypted)
            .with_timeout(PUSH_HTTP_TIMEOUT)
            .with_max_response_bytes(PUSH_MAX_RESPONSE_BYTES)
            .with_ssrf_policy(ssrf_policy);
        if let Some(topic) = topic_from_tag(&notification.tag) {
            req = req.with_header("Topic", topic);
        }
        match http_client::send_interruptible(&req, Some(&self.cancel), Some(&self.active_socket)) {
            Ok(resp) => {
                if resp.is_success() {
                    DeliveryOutcome::Delivered {
                        status: resp.status,
                    }
                } else if resp.status == 404 || resp.status == 410 {
                    DeliveryOutcome::Pruned {
                        status: resp.status,
                    }
                } else {
                    DeliveryOutcome::HttpError {
                        status: resp.status,
                    }
                }
            }
            Err(err) => DeliveryOutcome::TransportError(sanitize_delivery_error(&err)),
        }
    }

    fn apply_delivery_outcome(&self, endpoint: &str, outcome: &DeliveryOutcome) {
        if self.cancel.load(Ordering::Acquire) {
            return;
        }
        let mut st = lock(&self.state);
        let mut dirty = false;
        match outcome {
            DeliveryOutcome::Delivered { .. } => {
                if let Some(sub) = st.subscriptions.iter_mut().find(|s| s.endpoint == endpoint)
                    && sub.consecutive_failures > 0
                {
                    sub.consecutive_failures = 0;
                    dirty = true;
                }
            }
            DeliveryOutcome::Pruned { status } => {
                let before = st.subscriptions.len();
                let host = st
                    .subscriptions
                    .iter()
                    .find(|s| s.endpoint == endpoint)
                    .map(|s| s.endpoint_host.clone());
                st.subscriptions.retain(|s| s.endpoint != endpoint);
                if st.subscriptions.len() != before {
                    dirty = true;
                    tracing::info!(
                        endpoint_host = host.as_deref().unwrap_or("unknown"),
                        status,
                        "pruned dead web push subscription"
                    );
                }
            }
            DeliveryOutcome::HttpError { .. } | DeliveryOutcome::TransportError(_) => {
                let mut prune = false;
                let mut host = None;
                if let Some(sub) = st.subscriptions.iter_mut().find(|s| s.endpoint == endpoint) {
                    sub.consecutive_failures = sub.consecutive_failures.saturating_add(1);
                    dirty = true;
                    if sub.consecutive_failures >= MAX_CONSECUTIVE_FAILURES {
                        prune = true;
                        host = Some(sub.endpoint_host.clone());
                    }
                }
                if prune {
                    st.subscriptions.retain(|s| s.endpoint != endpoint);
                    tracing::info!(
                        endpoint_host = host.as_deref().unwrap_or("unknown"),
                        "pruned web push subscription after repeated delivery failures"
                    );
                }
            }
        }
        if dirty {
            self.persist_subscriptions(&st.subscriptions).ok();
            self.has_any
                .store(!st.subscriptions.is_empty(), Ordering::Release);
        }
    }
}

fn run_delivery_worker(inner: &Inner, rx: &mpsc::Receiver<WorkItem>) {
    let mut dedupe: HashMap<(String, String), Instant> = HashMap::new();
    while let Ok(item) = rx.recv() {
        if inner.cancel.load(Ordering::Acquire) {
            break;
        }
        let WorkItem::Notify(notification) = item;
        if notification.category != PushCategory::Test {
            let now = Instant::now();
            if dedupe.len() >= MAX_DEDUPE_ENTRIES {
                dedupe.retain(|_, at| now.saturating_duration_since(*at) < DEDUPE_WINDOW);
                if dedupe.len() >= MAX_DEDUPE_ENTRIES {
                    dedupe.clear();
                }
            }
            let key = (notification.tag.clone(), notification.body.clone());
            if dedupe
                .get(&key)
                .is_some_and(|at| now.saturating_duration_since(*at) < DEDUPE_WINDOW)
            {
                continue;
            }
            dedupe.insert(key, now);
        }

        let (targets, vapid_pkcs8) = {
            let mut st = lock(&inner.state);
            if inner.ensure_loaded(&mut st).is_err() {
                continue;
            }
            let targets: Vec<StoredSubscription> = st
                .subscriptions
                .iter()
                .filter(|sub| notification.category.allows(sub.prefs))
                .cloned()
                .collect();
            if targets.is_empty() {
                continue;
            }
            let Ok(vapid) = inner.ensure_vapid(&mut st) else {
                continue;
            };
            (targets, vapid.pkcs8_der.clone())
        };

        let Ok(vapid) = VapidIdentity::from_pkcs8(vapid_pkcs8) else {
            continue;
        };
        let Ok(payload) = encode_bounded_payload(&notification) else {
            continue;
        };
        for sub in targets {
            if inner.cancel.load(Ordering::Acquire) {
                break;
            }
            let outcome = inner.deliver_to_subscription(&vapid, &sub, &notification, &payload);
            inner.apply_delivery_outcome(&sub.endpoint, &outcome);
        }
    }
}

/// Formats a single-line, UTF-8-safe preview clamped to `max_chars` Unicode scalar values.
#[must_use]
pub fn preview_text(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut prev_space = true;
    let mut count = 0usize;
    let mut truncated = false;
    for ch in raw.chars() {
        if ch.is_control() && !matches!(ch, '\n' | '\r' | '\t') {
            continue;
        }
        let normalized = if ch.is_whitespace() { ' ' } else { ch };
        if normalized == ' ' {
            if prev_space {
                continue;
            }
            prev_space = true;
        } else {
            prev_space = false;
        }
        if count >= max_chars {
            truncated = true;
            break;
        }
        out.push(normalized);
        count += 1;
    }
    let trimmed = out.trim_end().to_owned();
    if truncated && !trimmed.is_empty() {
        format!("{trimmed}…")
    } else {
        trimmed
    }
}

/// Encodes a [`PushNotification`] into UTF-8 JSON guaranteed to be `<= MAX_PAYLOAD_BYTES`.
pub(crate) fn encode_bounded_payload(notification: &PushNotification) -> io::Result<Vec<u8>> {
    let mut candidate = notification.clone();
    let bytes = serde_json::to_vec(&candidate).map_err(io::Error::other)?;
    if bytes.len() <= MAX_PAYLOAD_BYTES {
        return Ok(bytes);
    }
    for cap in [512usize, 256, 120, 64, 32, 0] {
        candidate.body = truncate_utf8_chars(&candidate.body, cap);
        let bytes = serde_json::to_vec(&candidate).map_err(io::Error::other)?;
        if bytes.len() <= MAX_PAYLOAD_BYTES {
            return Ok(bytes);
        }
    }
    candidate.title = truncate_utf8_chars(&candidate.title, 64);
    candidate.tag = truncate_utf8_chars(&candidate.tag, 64);
    candidate.hash = truncate_utf8_chars(&candidate.hash, 128);
    let bytes = serde_json::to_vec(&candidate).map_err(io::Error::other)?;
    if bytes.len() <= MAX_PAYLOAD_BYTES {
        Ok(bytes)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "push payload exceeds 3072-byte limit",
        ))
    }
}

fn truncate_utf8_chars(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    for (count, (idx, _)) in s.char_indices().enumerate() {
        if count == max_chars {
            let prefix = s.get(..idx).unwrap_or_default().trim_end();
            return format!("{prefix}…");
        }
    }
    s.to_owned()
}

/// Derives an RFC 8030 compliant `Topic` header value (`1..=32` URL-safe base64 chars).
fn topic_from_tag(tag: &str) -> Option<String> {
    if tag.is_empty() {
        return None;
    }
    if tag.len() <= 32
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Some(tag.to_owned());
    }
    let digest = Sha256::digest(tag.as_bytes());
    let prefix = digest.as_slice().get(..18)?;
    Some(base64url_encode(prefix))
}

struct ValidatedEndpoint {
    endpoint: String,
    endpoint_host: String,
}

fn validate_device_id(device_id: &str) -> io::Result<()> {
    if device_id.is_empty()
        || device_id.len() > 128
        || device_id != device_id.trim()
        || device_id
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid mobile device identifier.",
        ));
    }
    Ok(())
}

fn validate_endpoint(raw: &str, allow_loopback_http: bool) -> io::Result<ValidatedEndpoint> {
    if raw.is_empty() || raw.len() > MAX_ENDPOINT_LEN || raw != raw.trim() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid Web Push endpoint URL.",
        ));
    }
    let parsed = http_client::parse_url(raw).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid Web Push endpoint URL.",
        )
    })?;
    if parsed.host.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Web Push endpoint host is empty.",
        ));
    }
    let ip_opt = parsed.host.parse::<IpAddr>().ok();
    if !parsed.https {
        let is_allowed_test_loopback =
            allow_loopback_http && ip_opt.is_some_and(|ip| ip.is_loopback());
        if !is_allowed_test_loopback {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Web Push endpoint must use https://.",
            ));
        }
    }

    let policy = if allow_loopback_http {
        SsrfPolicy::AllowLoopback
    } else {
        SsrfPolicy::StrictExternal
    };
    if let Some(ip) = ip_opt {
        http_client::validate_ip_against_ssrf(ip, policy).map_err(|_| {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Web Push endpoint rejected by SSRF policy.",
            )
        })?;
    } else {
        let host_lower = parsed.host.to_ascii_lowercase();
        let trimmed_host = host_lower.trim_end_matches('.');
        let last_label = trimmed_host.rsplit('.').next().unwrap_or_default();
        let is_local_name = trimmed_host == "localhost"
            || matches!(last_label, "localhost" | "local" | "internal")
            || trimmed_host == "metadata.google.internal";
        if is_local_name {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Web Push endpoint rejected by SSRF policy.",
            ));
        }
        // Reject ambiguous numeric/octal/hex IPv4 forms such as `127.1`, `2130706433`, `0x7f000001`.
        let suspicious_numeric_host = !last_label.is_empty()
            && (last_label.bytes().all(|b| b.is_ascii_digit())
                || last_label.starts_with("0x")
                    && last_label.get(2..).is_some_and(|hex| {
                        !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit())
                    }));
        if suspicious_numeric_host && parsed.host.parse::<Ipv4Addr>().is_err() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Web Push endpoint rejected by SSRF policy.",
            ));
        }
    }

    Ok(ValidatedEndpoint {
        endpoint: raw.to_owned(),
        endpoint_host: parsed.host_header,
    })
}

fn origin_from_endpoint(endpoint: &str) -> io::Result<String> {
    let parsed = http_client::parse_url(endpoint)?;
    let scheme = if parsed.https { "https" } else { "http" };
    let default_port = if parsed.https { 443 } else { 80 };
    let host_part = if parsed.host.contains(':') {
        format!("[{}]", parsed.host)
    } else {
        parsed.host
    };
    if parsed.port == default_port {
        Ok(format!("{scheme}://{host_part}"))
    } else {
        Ok(format!("{scheme}://{host_part}:{}", parsed.port))
    }
}

fn validate_p256dh(raw: &str) -> io::Result<[u8; P256_UNCOMPRESSED_LEN]> {
    let bytes = decode_b64url_exact::<P256_UNCOMPRESSED_LEN>(raw).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid Web Push p256dh public key.",
        )
    })?;
    if bytes.first() != Some(&0x04) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid Web Push p256dh public key.",
        ));
    }
    // Cryptographically prove the 65-byte SEC1 point lies on NIST P-256 via ring ECDH validation.
    let rng = SystemRandom::new();
    let probe = EphemeralPrivateKey::generate(&ECDH_P256, &rng)
        .map_err(|_| io::Error::other("ECDH key validation failed"))?;
    let peer = UnparsedPublicKey::new(&ECDH_P256, &bytes);
    agreement::agree_ephemeral(probe, &peer, |_| ()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid Web Push p256dh public key.",
        )
    })?;
    Ok(bytes)
}

fn validate_auth_secret(raw: &str) -> io::Result<[u8; AUTH_SECRET_LEN]> {
    decode_b64url_exact::<AUTH_SECRET_LEN>(raw)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "Invalid Web Push auth secret."))
}

/// Decodes an unpadded (or optionally `=`-padded) RFC 4648 base64url string into bytes.
pub(crate) fn base64url_decode(input: &str) -> io::Result<Vec<u8>> {
    let trimmed = input.trim_end_matches('=');
    if trimmed.is_empty() || trimmed.len() % 4 == 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid base64url length",
        ));
    }
    let mut out = Vec::with_capacity((trimmed.len() / 4) * 3 + 2);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;
    for b in trimmed.bytes() {
        let val: u32 = match b {
            b'A'..=b'Z' => u32::from(b - b'A'),
            b'a'..=b'z' => u32::from(b - b'a') + 26,
            b'0'..=b'9' => u32::from(b - b'0') + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid base64url character",
                ));
            }
        };
        buf = (buf << 6) | val;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            let byte = u8::try_from((buf >> bits) & 0xff).unwrap_or(0);
            out.push(byte);
        }
    }
    // Reject non-zero trailing canonical bits.
    if bits > 0 && (buf & ((1u32 << bits) - 1)) != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "non-canonical base64url trailing bits",
        ));
    }
    Ok(out)
}

fn decode_b64url_exact<const N: usize>(input: &str) -> io::Result<[u8; N]> {
    let decoded = base64url_decode(input)?;
    let arr: [u8; N] = decoded.try_into().map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "unexpected decoded base64url length",
        )
    })?;
    Ok(arr)
}

/// HKDF output length adapter for [`ring::hkdf`].
struct HkdfLen(usize);

impl hkdf::KeyType for HkdfLen {
    fn len(&self) -> usize {
        self.0
    }
}

struct DerivedEncryptionKeys {
    #[cfg(test)]
    ikm: Zeroizing<[u8; 32]>,
    cek: Zeroizing<[u8; 16]>,
    nonce: Zeroizing<[u8; 12]>,
}

/// Derives RFC 8291 (`aes128gcm`) `IKM`, `CEK`, and `NONCE` from ECDH shared secret and parameters.
fn derive_rfc8291_keys(
    ecdh_secret: &[u8],
    auth_secret: &[u8; AUTH_SECRET_LEN],
    ua_public: &[u8; P256_UNCOMPRESSED_LEN],
    as_public: &[u8; P256_UNCOMPRESSED_LEN],
    salt: &[u8; 16],
) -> io::Result<DerivedEncryptionKeys> {
    // PRK_key = HKDF-Extract(auth_secret, ecdh_secret)
    let prk_key = hkdf::Salt::new(HKDF_SHA256, auth_secret).extract(ecdh_secret);
    // key_info = "WebPush: info\0" || ua_public || as_public
    let mut key_info = Vec::with_capacity(14 + P256_UNCOMPRESSED_LEN * 2);
    key_info.extend_from_slice(b"WebPush: info\0");
    key_info.extend_from_slice(ua_public);
    key_info.extend_from_slice(as_public);
    let mut ikm = Zeroizing::new([0u8; 32]);
    prk_key
        .expand(&[key_info.as_slice()], HkdfLen(32))
        .map_err(|_| io::Error::other("HKDF IKM expand failed"))?
        .fill(&mut *ikm)
        .map_err(|_| io::Error::other("HKDF IKM fill failed"))?;

    // PRK = HKDF-Extract(salt, IKM)
    let prk = hkdf::Salt::new(HKDF_SHA256, salt).extract(ikm.as_slice());

    // CEK = HKDF-Expand(PRK, "Content-Encoding: aes128gcm\0", 16)
    let mut cek = Zeroizing::new([0u8; 16]);
    prk.expand(&[b"Content-Encoding: aes128gcm\0"], HkdfLen(16))
        .map_err(|_| io::Error::other("HKDF CEK expand failed"))?
        .fill(&mut *cek)
        .map_err(|_| io::Error::other("HKDF CEK fill failed"))?;

    // NONCE = HKDF-Expand(PRK, "Content-Encoding: nonce\0", 12)
    let mut nonce = Zeroizing::new([0u8; 12]);
    prk.expand(&[b"Content-Encoding: nonce\0"], HkdfLen(12))
        .map_err(|_| io::Error::other("HKDF NONCE expand failed"))?
        .fill(&mut *nonce)
        .map_err(|_| io::Error::other("HKDF NONCE fill failed"))?;

    Ok(DerivedEncryptionKeys {
        #[cfg(test)]
        ikm,
        cek,
        nonce,
    })
}

/// Deterministic core of RFC 8291 `aes128gcm` encryption given explicit ECDH output and salt.
fn encrypt_aes128gcm_deterministic(
    plaintext: &[u8],
    ecdh_secret: &[u8],
    auth_secret: &[u8; AUTH_SECRET_LEN],
    ua_public: &[u8; P256_UNCOMPRESSED_LEN],
    as_public: &[u8; P256_UNCOMPRESSED_LEN],
    salt: &[u8; 16],
) -> io::Result<(Vec<u8>, DerivedEncryptionKeys)> {
    let keys = derive_rfc8291_keys(ecdh_secret, auth_secret, ua_public, as_public, salt)?;
    let unbound = UnboundKey::new(&AES_128_GCM, keys.cek.as_slice())
        .map_err(|_| io::Error::other("AES-128-GCM key setup failed"))?;
    let aead_key = LessSafeKey::new(unbound);
    let nonce = Nonce::assume_unique_for_key(*keys.nonce);

    // Record plaintext = plaintext || 0x02 (RFC 8188 final-record padding delimiter).
    let mut record = Vec::with_capacity(plaintext.len().saturating_add(17));
    record.extend_from_slice(plaintext);
    record.push(0x02);
    aead_key
        .seal_in_place_append_tag(nonce, Aad::empty(), &mut record)
        .map_err(|_| io::Error::other("AES-128-GCM encryption failed"))?;

    // RFC 8188 header: salt[16] || rs(4096 BE)[4] || idlen(65)[1] || as_public[65] || ciphertext+tag.
    let mut body = Vec::with_capacity(16 + 4 + 1 + P256_UNCOMPRESSED_LEN + record.len());
    body.extend_from_slice(salt);
    body.extend_from_slice(&AES128GCM_RS.to_be_bytes());
    body.push(u8::try_from(P256_UNCOMPRESSED_LEN).unwrap_or(65));
    body.extend_from_slice(as_public);
    body.extend_from_slice(&record);
    Ok((body, keys))
}

/// Encrypts `plaintext` for a subscriber using RFC 8291 `aes128gcm` with fresh salt and ephemeral
/// NIST P-256 ECDH keypair.
pub(crate) fn encrypt_aes128gcm(
    plaintext: &[u8],
    ua_public: &[u8; P256_UNCOMPRESSED_LEN],
    auth_secret: &[u8; AUTH_SECRET_LEN],
) -> io::Result<Vec<u8>> {
    let rng = SystemRandom::new();
    let mut salt = [0u8; 16];
    rng.fill(&mut salt)
        .map_err(|_| io::Error::other("salt RNG failed"))?;
    let as_private = EphemeralPrivateKey::generate(&ECDH_P256, &rng)
        .map_err(|_| io::Error::other("ephemeral P-256 generation failed"))?;
    let as_pub_raw = as_private
        .compute_public_key()
        .map_err(|_| io::Error::other("ephemeral P-256 public key failed"))?;
    let as_public: [u8; P256_UNCOMPRESSED_LEN] = as_pub_raw
        .as_ref()
        .try_into()
        .map_err(|_| io::Error::other("unexpected ephemeral public key length"))?;

    let peer = UnparsedPublicKey::new(&ECDH_P256, ua_public);
    let encrypted = agreement::agree_ephemeral(as_private, &peer, |shared| {
        let shared_zero = Zeroizing::new(shared.to_vec());
        encrypt_aes128gcm_deterministic(
            plaintext,
            &shared_zero,
            auth_secret,
            ua_public,
            &as_public,
            &salt,
        )
        .map(|(body, _)| body)
    })
    .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "ECDH agreement failed"))??;
    Ok(encrypted)
}

fn vapid_key_path(state_dir: &Path) -> PathBuf {
    state_dir.join(MOBILE_SUBDIR).join(VAPID_KEY_FILE)
}

fn subscriptions_path(state_dir: &Path) -> PathBuf {
    state_dir.join(MOBILE_SUBDIR).join(SUBSCRIPTIONS_FILE)
}

fn write_private_no_symlink(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Ok(meta) = fs::symlink_metadata(path)
        && meta.file_type().is_symlink()
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "refusing to write through symlink",
        ));
    }
    write_private(path, bytes)
}

fn sanitize_delivery_error(err: &io::Error) -> String {
    match err.kind() {
        io::ErrorKind::TimedOut => "Push service timed out.".to_owned(),
        io::ErrorKind::PermissionDenied => "Web Push endpoint rejected by SSRF policy.".to_owned(),
        io::ErrorKind::InvalidInput => "Invalid Web Push endpoint or key.".to_owned(),
        io::ErrorKind::Interrupted => "Push delivery cancelled.".to_owned(),
        _ => "Could not reach push service.".to_owned(),
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::sync::atomic::AtomicUsize;

    #[derive(Debug, Clone)]
    pub(crate) struct CapturedPushHttp {
        pub(crate) path: String,
        pub(crate) headers: HashMap<String, String>,
        pub(crate) body: Vec<u8>,
    }

    pub(crate) fn generate_test_subscriber_keys()
    -> (EphemeralPrivateKey, [u8; 65], [u8; 16], WebPushKeys) {
        let rng = SystemRandom::new();
        let ua_priv = EphemeralPrivateKey::generate(&ECDH_P256, &rng).unwrap();
        let ua_pub_bytes: [u8; 65] = ua_priv
            .compute_public_key()
            .unwrap()
            .as_ref()
            .try_into()
            .unwrap();
        let mut auth = [0u8; 16];
        rng.fill(&mut auth).unwrap();
        let keys = WebPushKeys {
            p256dh: base64url_encode(&ua_pub_bytes),
            auth: base64url_encode(&auth),
        };
        (ua_priv, ua_pub_bytes, auth, keys)
    }

    /// Decrypts an RFC 8291 `aes128gcm` HTTP body using the subscriber's private key & auth secret.
    pub(crate) fn decrypt_aes128gcm_for_test(
        body: &[u8],
        ua_private: EphemeralPrivateKey,
        ua_public: &[u8; 65],
        auth_secret: &[u8; 16],
    ) -> Vec<u8> {
        assert!(body.len() > 86 + 16, "body too short: {}", body.len());
        let salt: [u8; 16] = body[0..16].try_into().unwrap();
        let rs = u32::from_be_bytes(body[16..20].try_into().unwrap());
        assert_eq!(rs, 4096);
        let idlen = body[20];
        assert_eq!(idlen, 65);
        let as_public: [u8; 65] = body[21..86].try_into().unwrap();
        let mut ciphertext = body[86..].to_vec();

        let peer = UnparsedPublicKey::new(&ECDH_P256, &as_public);
        let keys = agreement::agree_ephemeral(ua_private, &peer, |shared| {
            derive_rfc8291_keys(shared, auth_secret, ua_public, &as_public, &salt).unwrap()
        })
        .unwrap();

        let unbound = UnboundKey::new(&AES_128_GCM, keys.cek.as_slice()).unwrap();
        let aead_key = LessSafeKey::new(unbound);
        let nonce = Nonce::assume_unique_for_key(*keys.nonce);
        let plain = aead_key
            .open_in_place(nonce, Aad::empty(), &mut ciphertext)
            .unwrap();
        let mut end = plain.len();
        while end > 0 && plain[end - 1] == 0 {
            end -= 1;
        }
        assert!(end > 0 && plain[end - 1] == 0x02, "missing 0x02 delimiter");
        plain[..end - 1].to_vec()
    }

    pub(crate) fn spawn_mock_push_server(
        statuses: Vec<u16>,
    ) -> (String, Arc<Mutex<Vec<CapturedPushHttp>>>, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let captured_clone = Arc::clone(&captured);
        let expected = statuses.len();
        let join = thread::spawn(move || {
            let count = AtomicUsize::new(0);
            for status in statuses {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    let n = stream.read(&mut buf).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    if header_end.is_none()
                        && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let head_str = String::from_utf8_lossy(&raw[..pos]);
                        for line in head_str.lines().skip(1) {
                            if let Some((k, v)) = line.split_once(':')
                                && k.trim().eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if let Some(he) = header_end
                        && raw.len() >= he + content_len
                    {
                        break;
                    }
                }
                let he = header_end.unwrap_or(raw.len());
                let head_str = String::from_utf8_lossy(&raw[..he]);
                let mut lines = head_str.lines();
                let req_line = lines.next().unwrap_or_default();
                let path = req_line.split_whitespace().nth(1).unwrap_or("/").to_owned();
                let mut headers = HashMap::new();
                for line in lines {
                    if let Some((k, v)) = line.split_once(':') {
                        headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
                    }
                }
                let body = raw[he..raw.len().min(he + content_len)].to_vec();
                captured_clone.lock().unwrap().push(CapturedPushHttp {
                    path,
                    headers,
                    body,
                });

                let reason = match status {
                    201 => "Created",
                    404 => "Not Found",
                    410 => "Gone",
                    500 => "Internal Server Error",
                    _ => "OK",
                };
                let resp = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                stream.write_all(resp.as_bytes()).ok();
                stream.flush().ok();
                if count.fetch_add(1, Ordering::SeqCst) + 1 >= expected {
                    break;
                }
            }
        });
        (format!("http://127.0.0.1:{port}"), captured, join)
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{
        decrypt_aes128gcm_for_test, generate_test_subscriber_keys, spawn_mock_push_server,
    };
    use super::*;
    use ring::signature::{ECDSA_P256_SHA256_FIXED, UnparsedPublicKey as SigPublicKey};

    fn temp_state_dir(tag: &str) -> PathBuf {
        let mut nonce = [0u8; 8];
        SystemRandom::new().fill(&mut nonce).unwrap();
        let hex = crate::mobile::devices::hex(&nonce);
        let dir = std::env::temp_dir().join(format!("krill-web-push-{tag}-{hex}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn rfc8291_appendix_a_exact_vector() {
        // Official RFC 8291 Appendix A test vector.
        let plaintext = b"When I grow up, I want to be a watermelon";
        let auth_secret = decode_b64url_exact::<16>("BTBZMqHH6r4Tts7J_aSIgg").unwrap();
        let ua_public = decode_b64url_exact::<65>(
            "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4",
        )
        .unwrap();
        let as_public = decode_b64url_exact::<65>(
            "BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8",
        )
        .unwrap();
        let salt = decode_b64url_exact::<16>("DGv6ra1nlYgDCS1FRnbzlw").unwrap();
        let ecdh_secret =
            decode_b64url_exact::<32>("kyrL1jIIOHEzg3sM2ZWRHDRB62YACZhhSlknJ672kSs").unwrap();

        let (body, derived) = encrypt_aes128gcm_deterministic(
            plaintext,
            &ecdh_secret,
            &auth_secret,
            &ua_public,
            &as_public,
            &salt,
        )
        .unwrap();

        assert_eq!(
            base64url_encode(derived.ikm.as_slice()),
            "S4lYMb_L0FxCeq0WhDx813KgSYqU26kOyzWUdsXYyrg"
        );
        assert_eq!(
            base64url_encode(derived.cek.as_slice()),
            "oIhVW04MRdy2XN9CiKLxTg"
        );
        assert_eq!(
            base64url_encode(derived.nonce.as_slice()),
            "4h_95klXJ5E_qnoN"
        );
        assert_eq!(body.len(), 144);
        assert_eq!(
            base64url_encode(&body),
            "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A_yl95bQpu6cVPTpK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBWLVWGNWQexSgSxsj_Qulcy4a-fN"
        );
    }

    #[test]
    fn rfc8292_vapid_es256_signature_verifies() {
        let dir = temp_state_dir("vapid");
        let svc = WebPushService::new(Some(&dir));
        // Strictly lazy before any push.* call: no key file, no worker thread.
        assert!(!vapid_key_path(&dir).exists());
        assert!(!svc.worker_running());

        let cfg = svc.config(Some("dev-1")).unwrap();
        assert!(cfg.ok && cfg.supported && !cfg.subscribed);
        assert_eq!(cfg.subscription_count, 0);
        assert!(vapid_key_path(&dir).exists());
        // Still zero worker threads when 0 subscriptions exist.
        assert!(!svc.worker_running());

        // Reloading from disk must preserve the exact same VAPID public key.
        let svc2 = WebPushService::new(Some(&dir));
        let cfg2 = svc2.config(Some("dev-1")).unwrap();
        assert_eq!(cfg.vapid_public_key, cfg2.vapid_public_key);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(vapid_key_path(&dir))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Sign a VAPID Authorization header and cryptographically verify ES256 JWT.
        let vapid =
            VapidIdentity::from_pkcs8(Zeroizing::new(fs::read(vapid_key_path(&dir)).unwrap()))
                .unwrap();
        let header = vapid
            .sign_authorization("https://web.push.apple.com/Qabc123", 1_700_000_000)
            .unwrap();
        let rest = header.strip_prefix("vapid t=").unwrap();
        let (jwt, k_pub) = rest.split_once(", k=").unwrap();
        assert_eq!(k_pub, cfg.vapid_public_key);

        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);
        let hdr_json: serde_json::Value =
            serde_json::from_slice(&base64url_decode(parts[0]).unwrap()).unwrap();
        assert_eq!(hdr_json["typ"], "JWT");
        assert_eq!(hdr_json["alg"], "ES256");
        let claims_json: serde_json::Value =
            serde_json::from_slice(&base64url_decode(parts[1]).unwrap()).unwrap();
        assert_eq!(claims_json["aud"], "https://web.push.apple.com");
        assert_eq!(claims_json["exp"], 1_700_000_000 + VAPID_EXP_SECS);
        assert_eq!(claims_json["sub"], "mailto:noreply@krill.app");

        let pub_bytes = base64url_decode(k_pub).unwrap();
        assert_eq!(pub_bytes.len(), 65);
        assert_eq!(pub_bytes[0], 0x04);
        let sig_bytes = base64url_decode(parts[2]).unwrap();
        assert_eq!(sig_bytes.len(), 64);
        let signing_input = format!("{}.{}", parts[0], parts[1]);
        SigPublicKey::new(&ECDSA_P256_SHA256_FIXED, &pub_bytes)
            .verify(signing_input.as_bytes(), &sig_bytes)
            .expect("VAPID ES256 signature must verify");

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn endpoint_ssrf_and_key_validation_rejects_bad_inputs() {
        let dir = temp_state_dir("validate");
        let svc = WebPushService::new(Some(&dir));
        let (_priv, _pub, _auth, good_keys) = generate_test_subscriber_keys();

        for bad_endpoint in [
            "",
            "http://web.push.apple.com/secret",
            "http://127.0.0.1:8080/push",
            "https://127.0.0.1/push",
            "https://[::1]/push",
            "https://localhost/push",
            "https://foo.localhost/push",
            "https://10.0.0.5/push",
            "https://192.168.1.10/push",
            "https://169.254.169.254/latest/meta-data",
            "https://[::ffff:127.0.0.1]/push",
            "https://2130706433/push",
            "https://0x7f000001/push",
            "https://127.1/push",
            "ftp://web.push.apple.com/push",
        ] {
            let err = svc
                .subscribe("dev-1", bad_endpoint, &good_keys, None)
                .unwrap_err();
            assert!(
                matches!(
                    err.kind(),
                    io::ErrorKind::InvalidInput | io::ErrorKind::PermissionDenied
                ),
                "endpoint {bad_endpoint:?} gave unexpected error: {err:?}"
            );
        }

        // Bad p256dh (wrong length, wrong prefix, off-curve zeros).
        let bad_p256dh_cases = [
            base64url_encode(&[0x04; 64]),
            base64url_encode(&[0x02; 65]),
            base64url_encode(&{
                let mut z = [0u8; 65];
                z[0] = 0x04;
                z
            }),
            "not-valid-base64!!!".to_owned(),
        ];
        for bad_key in bad_p256dh_cases {
            let keys = WebPushKeys {
                p256dh: bad_key,
                auth: good_keys.auth.clone(),
            };
            assert!(
                svc.subscribe("dev-1", "https://web.push.apple.com/p1", &keys, None)
                    .is_err()
            );
        }

        // Bad auth secret (wrong length).
        let short_auth = WebPushKeys {
            p256dh: good_keys.p256dh.clone(),
            auth: base64url_encode(&[1u8; 15]),
        };
        assert!(
            svc.subscribe("dev-1", "https://web.push.apple.com/p1", &short_auth, None)
                .is_err()
        );

        // Valid HTTPS subscription succeeds, persists 0600, and redacts Debug output.
        let ok = svc
            .subscribe(
                "dev-1",
                "https://web.push.apple.com/secret-token-xyz",
                &good_keys,
                None,
            )
            .unwrap();
        assert!(ok.ok && ok.subscribed);
        assert_eq!(ok.endpoint_host, "web.push.apple.com");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(subscriptions_path(&dir))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        let st = lock(&svc.inner.state);
        let debug_str = format!("{:?}", st.subscriptions[0]);
        assert!(debug_str.contains("web.push.apple.com"));
        assert!(!debug_str.contains("secret-token-xyz"));
        assert!(!debug_str.contains(&good_keys.auth));
        assert!(!debug_str.contains(&good_keys.p256dh));
        drop(st);

        // Cap at 32 subscriptions.
        for i in 2..=MAX_SUBSCRIPTIONS {
            let (_p, _pu, _a, k) = generate_test_subscriber_keys();
            svc.subscribe(
                &format!("dev-{i}"),
                &format!("https://fcm.googleapis.com/fcm/send/tok-{i}"),
                &k,
                None,
            )
            .unwrap();
        }
        let (_p, _pu, _a, k33) = generate_test_subscriber_keys();
        let cap_err = svc
            .subscribe(
                "dev-33",
                "https://fcm.googleapis.com/fcm/send/tok-33",
                &k33,
                None,
            )
            .unwrap_err();
        assert_eq!(cap_err.kind(), io::ErrorKind::StorageFull);

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn mock_push_server_delivery_decryption_and_410_autoprune() {
        let dir = temp_state_dir("delivery");
        let (base_url, captured, server) = spawn_mock_push_server(vec![201, 410]);
        let svc = WebPushService::new_for_test(Some(&dir), true);

        let (ua_priv, ua_pub, auth_secret, sub_keys) = generate_test_subscriber_keys();
        let endpoint = format!("{base_url}/push/sub-1");
        let cfg = svc.config(Some("dev-1")).unwrap();
        svc.subscribe("dev-1", &endpoint, &sub_keys, None).unwrap();
        assert!(svc.has_subscriptions());

        // 1. Synchronous push.test delivers 201 and decrypts cleanly with subscriber keypair.
        let test_res = svc.send_test("dev-1").unwrap();
        assert!(test_res.ok);
        assert_eq!(test_res.delivered, 1);
        assert_eq!(test_res.failed, 0);
        assert_eq!(test_res.status_code, Some(201));

        // 2. Async notification hits 410 Gone and auto-prunes the dead subscription.
        svc.notify(PushNotification {
            title: "Ops Bot".to_owned(),
            body: "Deploy approval needed".to_owned(),
            tag: "bot-needs:item-1".to_owned(),
            hash: "#/bots/ops/item/item-1".to_owned(),
            category: PushCategory::BotNeeds,
            bot_id: Some("ops".to_owned()),
            session_id: None,
            item_uid: Some("item-1".to_owned()),
            ts: 123_456,
        });

        server.join().unwrap();
        // Wait briefly for worker to apply the 410 auto-prune.
        let deadline = Instant::now() + Duration::from_secs(3);
        while svc.has_subscriptions() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !svc.has_subscriptions(),
            "410 Gone must auto-prune dead subscription"
        );
        let after_cfg = svc.config(Some("dev-1")).unwrap();
        assert!(!after_cfg.subscribed);
        assert_eq!(after_cfg.subscription_count, 0);

        let reqs = captured.lock().unwrap().clone();
        assert_eq!(reqs.len(), 2);

        // Verify first HTTP request headers, VAPID ES256 signature, and RFC 8291 decryption!
        let r0 = &reqs[0];
        assert_eq!(r0.path, "/push/sub-1");
        assert_eq!(
            r0.headers.get("content-encoding").map(String::as_str),
            Some("aes128gcm")
        );
        assert_eq!(
            r0.headers.get("content-type").map(String::as_str),
            Some("application/octet-stream")
        );
        assert_eq!(r0.headers.get("ttl").map(String::as_str), Some("86400"));
        assert_eq!(r0.headers.get("urgency").map(String::as_str), Some("high"));
        assert_eq!(
            r0.headers.get("topic").map(String::as_str),
            Some("krill-test")
        );
        let auth_hdr = r0.headers.get("authorization").unwrap();
        let (jwt, k_pub) = auth_hdr
            .strip_prefix("vapid t=")
            .unwrap()
            .split_once(", k=")
            .unwrap();
        assert_eq!(k_pub, cfg.vapid_public_key);
        let jwt_parts: Vec<&str> = jwt.split('.').collect();
        let pub_bytes = base64url_decode(k_pub).unwrap();
        let sig_bytes = base64url_decode(jwt_parts[2]).unwrap();
        SigPublicKey::new(&ECDSA_P256_SHA256_FIXED, &pub_bytes)
            .verify(
                format!("{}.{}", jwt_parts[0], jwt_parts[1]).as_bytes(),
                &sig_bytes,
            )
            .unwrap();

        let decrypted = decrypt_aes128gcm_for_test(&r0.body, ua_priv, &ua_pub, &auth_secret);
        let parsed: PushNotification = serde_json::from_slice(&decrypted).unwrap();
        assert_eq!(parsed.title, "Krill");
        assert_eq!(parsed.category, PushCategory::Test);
        assert_eq!(parsed.hash, "#/settings");

        // Second request carried high urgency for bot_needs + sanitized RFC 8030 topic.
        let r1 = &reqs[1];
        assert_eq!(r1.headers.get("urgency").map(String::as_str), Some("high"));
        let topic1 = r1.headers.get("topic").unwrap();
        assert!(topic1.len() <= 32);
        assert!(
            topic1
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );

        svc.shutdown();
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn device_revocation_prunes_subscriptions_and_payload_stays_bounded() {
        let dir = temp_state_dir("revoke");
        let svc = WebPushService::new(Some(&dir));
        let (_p1, _pu1, _a1, k1) = generate_test_subscriber_keys();
        let (_p2, _pu2, _a2, k2) = generate_test_subscriber_keys();
        svc.subscribe("dev-a", "https://web.push.apple.com/a", &k1, None)
            .unwrap();
        svc.subscribe("dev-b", "https://web.push.apple.com/b", &k2, None)
            .unwrap();

        svc.revoke_device(Some("dev-a"), false);
        assert!(!svc.config(Some("dev-a")).unwrap().subscribed);
        assert!(svc.config(Some("dev-b")).unwrap().subscribed);

        // Disk-level revocation (as invoked by Devices::revoke) removes remaining device too.
        prune_persisted_subscriptions(&dir, None, true);
        let reloaded = WebPushService::new(Some(&dir));
        assert_eq!(
            reloaded.config(Some("dev-b")).unwrap().subscription_count,
            0
        );

        // Oversized payload is safely truncated under 3072 UTF-8 bytes.
        let huge = PushNotification {
            title: "Bot".to_owned(),
            body: "한글".repeat(2000),
            tag: "bot-reply:1".to_owned(),
            hash: "#/bots/b1/chat/1".to_owned(),
            category: PushCategory::BotReply,
            bot_id: Some("b1".to_owned()),
            session_id: Some(1),
            item_uid: None,
            ts: 1,
        };
        let encoded = encode_bounded_payload(&huge).unwrap();
        assert!(encoded.len() <= MAX_PAYLOAD_BYTES);
        let roundtrip: PushNotification = serde_json::from_slice(&encoded).unwrap();
        assert!(!roundtrip.body.is_empty());

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn dedupe_skips_identical_burst_within_5s_and_prefs_filter_categories() {
        let dir = temp_state_dir("dedupe-prefs");
        let (base_url, captured, server) = spawn_mock_push_server(vec![201, 201]);
        let svc = WebPushService::new_for_test(Some(&dir), true);
        let (_priv, _pub, _auth, keys) = generate_test_subscriber_keys();
        let prefs = WebPushPrefs {
            bot_reply: false,
            ..WebPushPrefs::default()
        };
        svc.subscribe("dev-1", &format!("{base_url}/push/d"), &keys, Some(prefs))
            .unwrap();

        // Disabled category (`bot_reply: false`) is filtered out and never hits server.
        svc.notify(PushNotification {
            title: "Bot".to_owned(),
            body: "Muted reply".to_owned(),
            tag: "bot-reply:1".to_owned(),
            hash: "#/bots/b1/chat/1".to_owned(),
            category: PushCategory::BotReply,
            bot_id: Some("b1".to_owned()),
            session_id: Some(1),
            item_uid: None,
            ts: 1,
        });

        // Two identical `(tag, body)` events within 5s collapse to 1 HTTP request.
        let dup = PushNotification {
            title: "Bot".to_owned(),
            body: "Approve deploy?".to_owned(),
            tag: "bot-needs:i1".to_owned(),
            hash: "#/bots/b1/item/i1".to_owned(),
            category: PushCategory::BotNeeds,
            bot_id: Some("b1".to_owned()),
            session_id: None,
            item_uid: Some("i1".to_owned()),
            ts: 2,
        };
        svc.notify(dup.clone());
        svc.notify(dup);

        // Distinct body on the same tag goes through as the 2nd request.
        svc.notify(PushNotification {
            title: "Bot".to_owned(),
            body: "Updated question".to_owned(),
            tag: "bot-needs:i1".to_owned(),
            hash: "#/bots/b1/item/i1".to_owned(),
            category: PushCategory::BotNeeds,
            bot_id: Some("b1".to_owned()),
            session_id: None,
            item_uid: Some("i1".to_owned()),
            ts: 3,
        });

        server.join().unwrap();
        assert_eq!(captured.lock().unwrap().len(), 2);
        svc.shutdown();
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn ten_consecutive_failures_auto_prune_subscription() {
        let dir = temp_state_dir("failures");
        let (base_url, captured, server) =
            spawn_mock_push_server(vec![500; MAX_CONSECUTIVE_FAILURES as usize]);
        let svc = WebPushService::new_for_test(Some(&dir), true);
        let (_priv, _pub, _auth, keys) = generate_test_subscriber_keys();
        svc.subscribe("dev-fail", &format!("{base_url}/push/f"), &keys, None)
            .unwrap();

        for i in 0..MAX_CONSECUTIVE_FAILURES {
            let res = svc.send_test("dev-fail").unwrap();
            assert!(!res.ok, "attempt {i} should fail");
            assert_eq!(res.status_code, Some(500));
            assert_eq!(res.failed, 1);
        }
        server.join().unwrap();
        assert_eq!(
            captured.lock().unwrap().len(),
            MAX_CONSECUTIVE_FAILURES as usize
        );
        assert!(
            !svc.has_subscriptions(),
            "10 consecutive failures must auto-prune subscription"
        );
        assert!(!svc.config(Some("dev-fail")).unwrap().subscribed);
        svc.shutdown();
        fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn symlink_guarded_vapid_and_subscriptions_storage() {
        use std::os::unix::fs::symlink;
        let dir = temp_state_dir("symlink");
        let mobile_dir = dir.join(MOBILE_SUBDIR);
        fs::create_dir_all(&mobile_dir).unwrap();
        let target = dir.join("decoy.txt");
        fs::write(&target, b"decoy").unwrap();
        symlink(&target, vapid_key_path(&dir)).unwrap();

        let svc = WebPushService::new(Some(&dir));
        let err = svc.config(Some("dev-1")).unwrap_err();
        assert!(
            err.raw_os_error() == Some(libc::ELOOP)
                || err.kind() == io::ErrorKind::PermissionDenied,
            "unexpected symlink error: {err:?}"
        );
        let write_err = write_private_no_symlink(&vapid_key_path(&dir), b"x").unwrap_err();
        assert_eq!(write_err.kind(), io::ErrorKind::PermissionDenied);

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn unsubscribe_with_none_or_empty_endpoint_removes_only_calling_device() {
        let dir = temp_state_dir("unsub-none");
        let svc = WebPushService::new_for_test(Some(&dir), true);
        let (_priv1, _pub1, _auth1, keys1) = generate_test_subscriber_keys();
        let (_priv2, _pub2, _auth2, keys2) = generate_test_subscriber_keys();

        svc.subscribe("dev-a", "https://push.example.test/a-old", &keys1, None)
            .unwrap();
        svc.subscribe("dev-b", "https://push.example.test/b", &keys2, None)
            .unwrap();
        assert!(svc.config(Some("dev-a")).unwrap().subscribed);
        assert!(svc.config(Some("dev-b")).unwrap().subscribed);

        // Mismatched explicit endpoint leaves subscription intact.
        let mismatch = svc
            .unsubscribe("dev-a", Some("https://push.example.test/a-rotated"))
            .unwrap();
        assert!(mismatch.subscribed);

        // Passing `None` removes the calling device's subscription regardless of stored endpoint,
        // without touching other devices.
        let cleared = svc.unsubscribe("dev-a", None).unwrap();
        assert!(cleared.ok);
        assert!(!cleared.subscribed);
        assert!(!svc.config(Some("dev-a")).unwrap().subscribed);
        assert!(svc.config(Some("dev-b")).unwrap().subscribed);

        // Passing empty/whitespace endpoint behaves identically to `None`.
        let cleared_b = svc.unsubscribe("dev-b", Some("   ")).unwrap();
        assert!(cleared_b.ok);
        assert!(!cleared_b.subscribed);
        assert!(!svc.has_subscriptions());

        svc.shutdown();
        fs::remove_dir_all(&dir).ok();
    }
}
