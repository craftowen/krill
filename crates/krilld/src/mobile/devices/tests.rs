use super::*;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
#[test]
fn registry_atomic_permissions_reopen_and_revoke() {
    let dir = std::env::temp_dir().join(format!("mk-mobile-{}", hex(&random().unwrap())));
    let mut devices = Devices::open(Some(&dir)).unwrap();
    let ticket = devices.mint(100, false).unwrap();
    let (d, credential) = devices.pair(&ticket.token, "phone", 101).unwrap();
    assert!(devices.pair(&ticket.token, "again", 102).is_err());
    assert!(d.shared_secret_hash.is_empty());
    assert!(
        devices
            .list()
            .iter()
            .all(|d| d.shared_secret_hash.is_empty())
    );
    let path = dir.join("mobile-devices.json");
    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
    let mut reopened = Devices::open(Some(&dir)).unwrap();
    assert_eq!(
        reopened.device_secret(&d.device_id).unwrap().as_slice(),
        digest::digest(&digest::SHA256, &credential).as_ref()
    );
    reopened.seen(&d.device_id, 103).unwrap();
    assert_eq!(reopened.list().first().unwrap().last_seen_ms, 103);
    assert_eq!(reopened.revoke(Some(&d.device_id), false, 104).unwrap(), 1);
    assert!(reopened.device_secret(&d.device_id).is_err());
    assert_eq!(Devices::open(Some(&dir)).unwrap().active_count(), 0);
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(Devices::open(Some(&dir)).is_err());
    fs::remove_dir_all(dir).unwrap();
}
#[test]
fn expiry_rotation_one_time_and_rate_limit() {
    let mut d = Devices::open(None).unwrap();
    let t = d.mint(10, false).unwrap();
    assert_eq!(d.mint(11, false).unwrap(), t);
    let rotated = d.mint(11, true).unwrap();
    assert!(d.pairing_secret(&t.token, 12).is_err());
    assert!(
        d.pairing_secret(&rotated.token, 11 + TICKET_TTL_MS)
            .is_err()
    );
    for _ in 0..5 {
        d.attempt(20, None).unwrap();
    }
    d.mint(21, true).unwrap();
    assert!(d.attempt(21, None).is_err());
    assert!(d.attempt(60_020, None).is_ok());
    let t = d.mint(60_020, true).unwrap();
    d.pair(&t.token, "phone", 60_021).unwrap();
    assert!(d.ticket(60_022).is_none());
    assert!(d.pair(&t.token, "duplicate", 60_022).is_err());
}
#[test]
fn failed_save_does_not_enroll_or_consume_ticket() {
    let dir = std::env::temp_dir().join(format!("mk-mobile-{}", hex(&random().unwrap())));
    fs::write(&dir, b"not a directory").unwrap();
    let mut d = Devices::open(None).unwrap();
    d.path = Some(dir.join("mobile-devices.json"));
    let t = d.mint(1, true).unwrap();
    assert!(d.pair(&t.token, "phone", 2).is_err());
    assert_eq!(d.active_count(), 0);
    assert!(d.ticket(2).is_some());
    fs::remove_file(dir).unwrap();
}

#[test]
fn existing_user_owned_readable_state_directory_keeps_registry_private() {
    let dir = std::env::temp_dir().join(format!("mk-mobile-{}", hex(&random().unwrap())));
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    let mut d = Devices::open(Some(&dir)).unwrap();
    let t = d.mint(1, true).unwrap();
    d.pair(&t.token, "phone", 2).unwrap();
    assert_eq!(
        fs::metadata(dir.join("mobile-devices.json"))
            .unwrap()
            .mode()
            & 0o777,
        0o600
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn seen_within_flush_window_stays_in_memory_until_next_save() {
    let dir = std::env::temp_dir().join(format!("mk-mobile-{}", hex(&random().unwrap())));
    let path = dir.join("mobile-devices.json");
    let mut devices = Devices::open(Some(&dir)).unwrap();
    let t = devices.mint(1_000, true).unwrap();
    let (d, _) = devices.pair(&t.token, "phone", 1_000).unwrap();
    let paired = fs::read(&path).unwrap();
    // 저장 뒤 창 안의 재접속 두 번은 파일을 건드리지 않고 메모리 값만 바꾼다.
    devices.seen(&d.device_id, 2_000).unwrap();
    devices.seen(&d.device_id, 3_000).unwrap();
    assert_eq!(fs::read(&path).unwrap(), paired);
    assert_eq!(devices.list().first().unwrap().last_seen_ms, 3_000);
    // 창이 지나면 디스크에 남긴다.
    let late = 1_000 + SEEN_FLUSH_MS;
    devices.seen(&d.device_id, late).unwrap();
    let reopened = Devices::open(Some(&dir)).unwrap();
    assert_eq!(reopened.list().first().unwrap().last_seen_ms, late);
    // 회수는 창과 무관하게 즉시 영속한다.
    devices.seen(&d.device_id, late + 1).unwrap();
    assert_eq!(
        devices.revoke(Some(&d.device_id), false, late + 2).unwrap(),
        1
    );
    let reopened = Devices::open(Some(&dir)).unwrap();
    assert_eq!(reopened.active_count(), 0);
    assert_eq!(reopened.list().first().unwrap().last_seen_ms, late + 1);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn capacity_is_distinct_from_invalid_ticket_and_frees_after_revoke() {
    let mut devices = Devices::open(None).unwrap();
    let mut first = None;
    for _ in 0..MAX_DEVICES {
        let ticket = devices.mint(1, true).unwrap();
        let (device, _) = devices.pair(&ticket.token, "phone", 2).unwrap();
        first.get_or_insert(device.device_id);
    }
    let ticket = devices.mint(3, true).unwrap();
    assert_eq!(
        devices.pair(&ticket.token, "extra", 4).unwrap_err().kind(),
        io::ErrorKind::StorageFull
    );
    assert!(
        devices.ticket(4).is_some(),
        "capacity does not consume the QR"
    );
    devices.revoke(first.as_deref(), false, 5).unwrap();
    assert!(devices.pair(&ticket.token, "replacement", 6).is_ok());
}

#[test]
fn revoked_device_failures_do_not_impose_cooldown_on_fresh_qr_pairing() {
    let mut d = Devices::open(None).unwrap();
    let t = d.mint(100, true).unwrap();
    let (dev, _) = d.pair(&t.token, "old-phone", 101).unwrap();
    d.revoke(Some(&dev.device_id), false, 102).unwrap();
    for _ in 0..5 {
        d.attempt(110, Some(&dev.device_id)).unwrap();
    }
    // Revoked device enters its own isolated cooldown, NOT the fresh QR (`None`) bucket.
    assert!(d.check_cooldown(111, Some(&dev.device_id)).is_err());
    assert!(
        d.check_cooldown(111, None).is_ok(),
        "fresh QR pairing must not be blocked by revoked-device retries"
    );
}

#[test]
fn install_ticket_does_not_overwrite_open_desktop_qr_ticket() {
    let mut d = Devices::open(None).unwrap();
    let desktop = d.mint(100, true).unwrap();
    let install = d.mint_install(101, false).unwrap();
    assert_ne!(desktop.token, install.token);
    assert_eq!(
        d.pairing_secret(&desktop.token, 102).unwrap(),
        desktop.secret
    );
    assert_eq!(
        d.pairing_secret(&install.token, 102).unwrap(),
        install.secret
    );
    // Pairing via install ticket leaves the desktop QR ticket intact.
    d.pair(&install.token, "ios-pwa", 103).unwrap();
    assert!(d.pairing_secret(&install.token, 104).is_err());
    assert_eq!(
        d.pairing_secret(&desktop.token, 104).unwrap(),
        desktop.secret
    );
}

#[test]
fn revoking_last_device_individually_clears_qr_and_install_tickets() {
    let mut d = Devices::open(None).unwrap();
    let t1 = d.mint(100, true).unwrap();
    let (dev1, _) = d.pair(&t1.token, "phone-1", 101).unwrap();
    let t2 = d.mint(102, true).unwrap();
    let (dev2, _) = d.pair(&t2.token, "phone-2", 103).unwrap();

    let qr = d.mint(104, true).unwrap();
    let install = d.mint_install(105, true).unwrap();

    // Revoking one of two devices preserves both open tickets.
    assert_eq!(d.revoke(Some(&dev1.device_id), false, 106).unwrap(), 1);
    assert_eq!(d.active_count(), 1);
    assert_eq!(d.ticket(107).map(|t| t.token), Some(qr.token));
    assert_eq!(d.install_ticket(107).map(|t| t.token), Some(install.token));

    // Revoking the last remaining device individually must clear both tickets.
    assert_eq!(d.revoke(Some(&dev2.device_id), false, 108).unwrap(), 1);
    assert_eq!(d.active_count(), 0);
    assert!(d.ticket(109).is_none());
    assert!(d.install_ticket(109).is_none());
    assert!(d.pairing_secret(&qr.token, 109).is_err());
    assert!(d.pairing_secret(&install.token, 109).is_err());
}
