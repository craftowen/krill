#![cfg(unix)]

use super::*;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::sync::mpsc;
use std::thread;

struct FakeSsh {
    dir: PathBuf,
}

impl FakeSsh {
    fn new(tag: &str, pause_home: bool) -> Self {
        let dir = std::env::temp_dir().join(format!("m131-{tag}-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let script = dir.join("ssh");
        let pause = if pause_home {
            "touch \"$base/entered\"\nwhile [ ! -f \"$base/release\" ]; do sleep 0.02; done"
        } else {
            ""
        };
        fs::write(
            &script,
            format!(
                r#"#!/bin/sh
base=$(dirname "$0")
printf '%s\n' "$@" >> "$base/argv"
for arg in "$@"; do
  case "$arg" in /bin/sh\ -c\ *HOME*)
    {pause}
    printf '/Users/remote'
    exit 0;;
  esac
done
exit 17
"#
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
        Self { dir }
    }

    fn manager(&self) -> HostManager {
        HostManager::with_ssh_program(self.dir.clone(), self.dir.join("ssh").into_os_string())
    }

    fn argv(&self) -> String {
        fs::read_to_string(self.dir.join("argv")).unwrap()
    }
}

impl Drop for FakeSsh {
    fn drop(&mut self) {
        fs::write(self.dir.join("release"), "").ok();
        // 실패 시에도 대기 중인 가짜 SSH를 풀고 다음 테스트의 임시 경로와 겹치지 않게 한다.
    }
}

fn spec(socket: Option<&str>) -> RemoteHostSpec {
    RemoteHostSpec {
        id: "studio".into(),
        label: "Studio".into(),
        address: "owen@studio.local".into(),
        port: Some(2222),
        identity_file: Some("/tmp/key with spaces".into()),
        remote_socket: socket.map(str::to_owned),
    }
}

#[test]
fn injected_ssh_handles_home_query_and_tunnel_with_same_options() {
    let fake = FakeSsh::new("home", false);
    let manager = fake.manager();
    manager.sync_specs(&[spec(None)]);
    assert!(manager.ensure_tunnel_socket("studio").is_err());
    let log = fake.argv();
    assert_eq!(
        log.lines().filter(|s| *s == "owen@studio.local").count(),
        2,
        "{log}"
    );
    assert_eq!(
        log.matches("-p\n2222\n-i\n/tmp/key with spaces\n").count(),
        2
    );
    assert!(log.contains(&format!("{}\n", crate::ssh::remote_query())));
    assert!(
        log.contains(":/Users/remote/Library/Application Support/dev.krill.app/run/krilld.sock\n")
    );
    assert_eq!(manager.status("studio"), HostStatus::Disconnected);
}

#[test]
fn explicit_socket_skips_home_query() {
    let fake = FakeSsh::new("explicit", false);
    let manager = fake.manager();
    manager.sync_specs(&[spec(Some("/tmp/remote socket"))]);
    assert!(manager.ensure_tunnel_socket("studio").is_err());
    let log = fake.argv();
    assert_eq!(
        log.lines().filter(|s| *s == "owen@studio.local").count(),
        1,
        "{log}"
    );
    assert!(log.contains(":/tmp/remote socket\n"));
    assert!(!log.contains("$HOME"));
}

#[test]
fn stalled_home_query_does_not_block_ui_state_or_other_hosts() {
    let fake = FakeSsh::new("stalled", true);
    let manager = fake.manager();
    manager.sync_specs(&[spec(None)]);
    let worker_manager = manager.clone();
    let worker = thread::spawn(move || worker_manager.ensure_tunnel_socket("studio"));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !fake.dir.join("entered").exists() {
        assert!(Instant::now() < deadline, "HOME query did not start");
        thread::sleep(Duration::from_millis(10));
    }

    let ui_manager = manager.clone();
    let (tx, rx) = mpsc::channel();
    let ui = thread::spawn(move || {
        assert_eq!(ui_manager.status("studio"), HostStatus::Connecting);
        assert_eq!(ui_manager.statuses().len(), 1);
        assert_eq!(ui_manager.specs().len(), 1);
        assert!(
            ui_manager
                .target_for(&HostId::Remote("studio".into()), None)
                .is_some()
        );
        let mut changed = spec(Some("/tmp/new.sock"));
        let mut other = changed.clone();
        other.id = "other".into();
        changed.port = Some(2223);
        ui_manager.sync_specs(&[changed, other]);
        assert_eq!(ui_manager.status("other"), HostStatus::Connecting);
        tx.send(()).unwrap();
    });
    let responsive = rx.recv_timeout(Duration::from_secs(2));
    fs::write(fake.dir.join("release"), "").unwrap();
    ui.join().unwrap();
    let err = worker.join().unwrap().unwrap_err();
    responsive.expect("UI state must remain accessible while HOME query is stalled");
    assert_eq!(err.kind(), io::ErrorKind::ConnectionRefused);
    assert_eq!(manager.tunnel_starts("studio"), 0);
    assert_eq!(manager.specs()[0].port, Some(2223));
}

/// 터널은 사는데 원격 krilld에 닿지 못하면(ssh가 채널을 바로 닫음 → Hello EOF) 터널을 내려, 다음 시도에서
/// 원격 경로를 다시 찾고 데몬을 깨운다. "다시 연결"은 살아 있는 터널도 내린다.
#[test]
fn eof_through_live_tunnel_and_reconnect_now_rebuild_the_tunnel() {
    let dir = std::env::temp_dir().join(format!("m131-eof-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    let script = dir.join("ssh");
    // 가짜 ssh: `-L <local>:<remote>`의 local에서 받자마자 닫는다(원격 소켓이 없는 ssh 포워딩과 같은 관측).
    fs::write(
        &script,
        r#"#!/bin/sh
prev=""
for a in "$@"; do
  if [ "$prev" = "-L" ]; then fwd="$a"; fi
  prev="$a"
done
exec /usr/bin/perl -MIO::Socket::UNIX -e '$s = IO::Socket::UNIX->new(Local => $ARGV[0], Listen => 5) or exit 3; while ($c = $s->accept) { close $c }' "${fwd%%:*}"
"#,
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let manager = HostManager::with_ssh_program(dir.clone(), script.into_os_string());
    manager.sync_specs(&[spec(Some("/tmp/remote.sock"))]);
    let target = manager
        .target_for(&HostId::Remote("studio".into()), None)
        .unwrap();
    let hello = krill_proto::daemon::client_hello(krill_proto::ipc::ClientRole::App, "m131-eof");

    assert!(target.connect(&hello).is_err());
    assert_eq!(manager.tunnel_starts("studio"), 1);
    assert_eq!(manager.status("studio"), HostStatus::Disconnected);
    assert_eq!(
        manager.tunnel_pid("studio"),
        None,
        "EOF must drop the live tunnel"
    );

    thread::sleep(HostManager::backoff_delay(1) + Duration::from_millis(50));
    assert!(target.connect(&hello).is_err());
    assert_eq!(manager.tunnel_starts("studio"), 2, "next attempt rebuilds");

    // 터널을 살린 채로 "다시 연결": 백오프를 풀고 터널을 새로 만든다.
    manager.reconnect_now("studio");
    manager.ensure_tunnel_socket("studio").unwrap();
    assert!(manager.tunnel_pid("studio").is_some());
    manager.reconnect_now("studio");
    assert_eq!(manager.tunnel_pid("studio"), None);
    manager.ensure_tunnel_socket("studio").unwrap();
    assert_eq!(manager.tunnel_starts("studio"), 4);
    drop(manager);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn duplicate_host_id_alias_shares_the_canonical_slot() {
    let manager = HostManager::new();
    manager.sync_specs(&[spec(None)]);
    assert!(
        manager
            .target_for(&HostId::Remote("studio-alias".into()), None)
            .is_none()
    );
    manager.set_aliases(BTreeMap::from([("studio-alias".into(), "studio".into())]));
    assert!(
        manager
            .target_for(&HostId::Remote("studio-alias".into()), None)
            .is_some()
    );
    manager.kill_tunnel("studio-alias");
    assert_eq!(manager.status("studio"), HostStatus::Disconnected);
    assert_eq!(manager.statuses().len(), 1);
}

#[test]
fn manual_disconnect_blocks_retries_until_explicit_reconnect() {
    let fake = FakeSsh::new("manual-disconnect", false);
    let manager = fake.manager();
    let host = spec(Some("/tmp/remote.sock"));
    manager.sync_specs(std::slice::from_ref(&host));
    manager.disconnect_now("studio");
    manager.sync_specs(std::slice::from_ref(&host));
    let error = manager.ensure_tunnel_socket("studio").unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::ConnectionRefused);
    assert_eq!(manager.status("studio"), HostStatus::Disconnected);
    assert_eq!(manager.tunnel_starts("studio"), 0);
    assert!(
        !fake.dir.join("argv").exists(),
        "disconnect must not invoke ssh"
    );
    manager.reconnect_now("studio");
    assert_eq!(manager.status("studio"), HostStatus::Connecting);
    assert!(manager.ensure_tunnel_socket("studio").is_err());
    assert!(
        fake.dir.join("argv").exists(),
        "reconnect allows a new tunnel attempt"
    );
}

/// 창마다 관리자가 따로 있어도 꺼진 기기 재시도 ssh는 프로세스에서 한 번만 돈다. '다시 연결'은 그 판정을 바로 푼다.
#[test]
fn offline_verdict_is_shared_across_managers_until_reconnect() {
    let fake = FakeSsh::new("offline-shared", false);
    let attempts = || {
        fake.argv()
            .lines()
            .filter(|s| *s == "owen@studio.local")
            .count()
    };
    let host = spec(Some("/tmp/remote.sock"));
    let first = fake.manager();
    let second = fake.manager();
    first.sync_specs(std::slice::from_ref(&host));
    second.sync_specs(std::slice::from_ref(&host));

    first.slot("studio").unwrap().lock().unwrap().failures = OFFLINE_AFTER_FAILURES;
    assert!(first.ensure_tunnel_socket("studio").is_err());
    assert_eq!(attempts(), 1);

    // 새 창은 첫 시도를 한다: 그사이 기기가 켜졌을 수 있다.
    assert!(second.ensure_tunnel_socket("studio").is_err());
    assert_eq!(
        attempts(),
        2,
        "a fresh window tries once before trusting the verdict"
    );
    second.slot("studio").unwrap().lock().unwrap().next_retry_at = None;
    let err = second.ensure_tunnel_socket("studio").unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
    assert_eq!(
        attempts(),
        2,
        "after its own failure the window follows the shared verdict"
    );
    assert_eq!(second.status("studio"), HostStatus::Disconnected);
    assert!(second.ensure_tunnel_socket("studio").is_err());
    assert_eq!(attempts(), 2);

    second.reconnect_now("studio");
    assert!(second.ensure_tunnel_socket("studio").is_err());
    assert_eq!(attempts(), 3, "explicit reconnect retries right away");
}

#[test]
fn ssh_target_registration_cannot_follow_a_replaced_or_removed_host_spec() {
    let manager = HostManager::new();
    let mut first_spec = spec(Some("/tmp/first-daemon.sock"));
    let host = HostId::Remote(first_spec.id.clone());
    manager.sync_specs(&[first_spec.clone()]);
    let first = manager.target_for(&host, None).unwrap();
    assert!(first.is_current());
    assert_eq!(first, manager.target_for(&host, None).unwrap());
    first_spec.label = "Renamed only".into();
    manager.sync_specs(&[first_spec.clone()]);
    assert!(first.is_current());
    assert_eq!(first, manager.target_for(&host, None).unwrap());
    first_spec.port = Some(2223);
    manager.sync_specs(&[first_spec.clone()]);
    assert!(
        !first.is_current(),
        "old connector must be invalid before UI accepts a new target map"
    );
    let replacement = manager.target_for(&host, None).unwrap();
    assert!(replacement.is_current());
    assert_ne!(first, replacement);
    let hello = krill_proto::daemon::client_hello(
        krill_proto::ipc::ClientRole::App,
        "stale-target-fixture",
    );
    assert!(
        matches!(first.connect(&hello), Err(krill_proto::daemon::Error::Io(error)) if error.kind() == io::ErrorKind::Interrupted)
    );
    manager.sync_specs(&[]);
    assert!(!replacement.is_current());
    manager.sync_specs(&[first_spec]);
    let recreated = manager.target_for(&host, None).unwrap();
    assert!(recreated.is_current());
    assert_ne!(replacement, recreated);
    assert!(
        !replacement.is_current(),
        "same host ID must not revive a removed registration"
    );
}

#[test]
fn ssh_target_stays_equal_across_tunnel_start_drop_and_restart() {
    let dir = std::env::temp_dir().join(format!("krill-target-eq-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    let script = dir.join("ssh");
    fs::write(
        &script,
        r#"#!/bin/sh
prev=""
for a in "$@"; do
  if [ "$prev" = "-L" ]; then fwd="$a"; fi
  prev="$a"
done
exec /usr/bin/perl -MIO::Socket::UNIX -e '$s = IO::Socket::UNIX->new(Local => $ARGV[0], Listen => 5) or exit 3; while ($c = $s->accept) { close $c }' "${fwd%%:*}"
"#,
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();

    let manager = HostManager::with_ssh_program(dir.clone(), script.into_os_string());
    let mut host_spec = spec(Some("/tmp/remote.sock"));
    let host = HostId::Remote(host_spec.id.clone());
    manager.sync_specs(&[host_spec.clone()]);

    let before_tunnel = manager.target_for(&host, None).unwrap();
    let initial_epoch = before_tunnel.transport_epoch();
    let first_sock = manager.ensure_tunnel_socket("studio").unwrap();
    let during_first_tunnel = manager.target_for(&host, None).unwrap();
    assert_eq!(
        before_tunnel, during_first_tunnel,
        "starting a tunnel must not change HostTarget identity"
    );
    assert_ne!(
        before_tunnel.socket(),
        first_sock.as_path(),
        "ephemeral tunnel socket stays independent of HostTarget::socket"
    );

    manager.disconnect_now("studio");
    let after_drop = manager.target_for(&host, None).unwrap();
    let after_drop_epoch = after_drop.transport_epoch();
    assert_eq!(
        before_tunnel, after_drop,
        "tunnel disconnect must not toggle HostTarget identity"
    );
    assert!(
        after_drop_epoch > initial_epoch,
        "disconnecting a tunnel must advance transport_epoch for snapshot cache invalidation"
    );

    manager.reconnect_now("studio");
    let second_sock = manager.ensure_tunnel_socket("studio").unwrap();
    assert_ne!(first_sock, second_sock);
    let during_second_tunnel = manager.target_for(&host, None).unwrap();
    assert_eq!(
        before_tunnel, during_second_tunnel,
        "tunnel restart must keep the same HostTarget identity"
    );
    assert!(
        during_second_tunnel.transport_epoch() > after_drop_epoch,
        "reconnecting a tunnel must advance transport_epoch"
    );

    host_spec.port = Some(2224);
    manager.sync_specs(&[host_spec]);
    let replaced = manager.target_for(&host, None).unwrap();
    assert_ne!(
        before_tunnel, replaced,
        "changing SSH transport config must still replace HostTarget"
    );

    drop(manager);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn concurrent_connects_on_cloned_target_never_steal_attempt_tokens() {
    let dir = std::env::temp_dir().join(format!("krill-token-race-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();

    let hello_bytes = krill_proto::ipc::ServerHello {
        proto_min: 1,
        proto_max: 1,
        features: 0,
        build: "test".into(),
        instance_id: 2,
    }
    .encode()
    .unwrap();
    fs::write(dir.join("hello.bin"), &hello_bytes).unwrap();

    let script = dir.join("ssh");
    fs::write(
        &script,
        r#"#!/bin/sh
base=$(dirname "$0")
prev=""
for a in "$@"; do
  if [ "$prev" = "-L" ]; then fwd="$a"; fi
  prev="$a"
done
sock="${fwd%%:*}"
if [ ! -f "$base/second" ]; then
  : > "$base/second"
  /usr/bin/perl -MIO::Socket::UNIX -e '
    my ($sock, $base) = @ARGV;
    my $s = IO::Socket::UNIX->new(Local => $sock, Listen => 5) or exit 3;
    if (my $c = $s->accept) {
      open my $fh, ">", "$base/accepted1" or die;
      close $fh;
      while (!-f "$base/release1") { select(undef, undef, undef, 0.01); }
      close $c;
    }
  ' "$sock" "$base" </dev/null >/dev/null 2>&1 &
  while [ ! -f "$base/release1" ]; do sleep 0.02; done
  exit 0
fi
exec /usr/bin/perl -MIO::Socket::UNIX -e '
  my ($sock, $base) = @ARGV;
  my $s = IO::Socket::UNIX->new(Local => $sock, Listen => 5) or exit 3;
  while (my $c = $s->accept) {
    open my $fh, ">", "$base/accepted2" or die;
    close $fh;
    while (!-f "$base/release2") { select(undef, undef, undef, 0.01); }
    open my $in, "<", "$base/hello.bin" or die;
    binmode $in;
    local $/;
    my $hello = <$in>;
    close $in;
    print $c $hello;
    $c->flush;
    while (-e $sock) { select(undef, undef, undef, 0.05); }
    close $c;
  }
' "$sock" "$base"
"#,
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();

    let manager = HostManager::with_ssh_program(dir.clone(), script.into_os_string());
    let host_spec = spec(Some("/tmp/remote.sock"));
    let host = HostId::Remote(host_spec.id.clone());
    manager.sync_specs(&[host_spec]);

    let target_a = manager.target_for(&host, None).unwrap();
    let target_b = target_a.clone();
    let client_hello =
        krill_proto::daemon::client_hello(krill_proto::ipc::ClientRole::App, "token-race");

    let hello_a = client_hello.clone();
    let thread_a = thread::spawn(move || target_a.connect(&hello_a));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !dir.join("accepted1").exists() {
        assert!(Instant::now() < deadline, "first attempt did not connect");
        thread::sleep(Duration::from_millis(10));
    }

    // Start a newer tunnel generation on Thread B while Thread A is still stalled inside connect().
    manager.reconnect_now("studio");
    let hello_b = client_hello;
    let thread_b = thread::spawn(move || target_b.connect(&hello_b));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !dir.join("accepted2").exists() {
        assert!(Instant::now() < deadline, "second attempt did not connect");
        thread::sleep(Duration::from_millis(10));
    }
    let pid2 = manager.tunnel_pid("studio").unwrap();

    // Thread A fails first; it must report only its own stale gen1 token without killing gen2.
    fs::write(dir.join("release1"), "").unwrap();
    assert!(thread_a.join().unwrap().is_err());

    fs::write(dir.join("release2"), "").unwrap();
    let stream_b = thread_b.join().unwrap();
    assert!(
        stream_b.is_ok(),
        "stale Thread A failure must not kill Thread B's newer tunnel: {stream_b:?}"
    );
    drop(stream_b);

    assert_eq!(manager.status("studio"), HostStatus::Connected);
    assert_eq!(manager.tunnel_pid("studio"), Some(pid2));

    drop(manager);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn stale_host_target_record_outcome_cannot_drop_replacement_tunnel() {
    let dir =
        std::env::temp_dir().join(format!("krill-r3p05-stale-outcome-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();

    let script = dir.join("ssh");
    fs::write(
        &script,
        r#"#!/bin/sh
prev=""
for a in "$@"; do
  if [ "$prev" = "-L" ]; then fwd="$a"; fi
  prev="$a"
done
exec /usr/bin/perl -MIO::Socket::UNIX -e '$s = IO::Socket::UNIX->new(Local => $ARGV[0], Listen => 5) or exit 3; sleep 60' "${fwd%%:*}"
"#,
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();

    let manager = HostManager::with_ssh_program(dir.clone(), script.into_os_string());
    let mut host_spec = spec(Some("/tmp/remote.sock"));
    let host = HostId::Remote(host_spec.id.clone());
    manager.sync_specs(&[host_spec.clone()]);

    let old_target = manager.target_for(&host, None).unwrap();
    let _sock1 = manager.ensure_tunnel_socket("studio").unwrap();
    old_target.record_outcome(true, None);
    assert_eq!(manager.status("studio"), HostStatus::Connected);

    // 1. Transport config change creates a new registration and replacement tunnel.
    host_spec.port = Some(2223);
    manager.sync_specs(&[host_spec.clone()]);
    let new_target = manager.target_for(&host, None).unwrap();
    let _sock2 = manager.ensure_tunnel_socket("studio").unwrap();
    new_target.record_outcome(true, None);
    let pid2 = manager.tunnel_pid("studio").unwrap();
    assert_eq!(manager.status("studio"), HostStatus::Connected);

    let broken = io::Error::new(io::ErrorKind::BrokenPipe, "old tunnel closed");
    old_target.record_outcome(false, Some(&broken));
    assert_eq!(
        manager.tunnel_pid("studio"),
        Some(pid2),
        "stale HostTarget::record_outcome must not tear down replacement tunnel"
    );
    assert_eq!(manager.status("studio"), HostStatus::Connected);

    // 2. Remove & re-add host creates a brand-new slot; old replacement target must not touch it.
    manager.sync_specs(&[]);
    manager.sync_specs(&[host_spec]);
    let recreated_target = manager.target_for(&host, None).unwrap();
    let _sock3 = manager.ensure_tunnel_socket("studio").unwrap();
    recreated_target.record_outcome(true, None);
    let pid3 = manager.tunnel_pid("studio").unwrap();

    let eof = io::Error::new(io::ErrorKind::UnexpectedEof, "removed slot EOF");
    new_target.record_outcome(false, Some(&eof));
    assert_eq!(
        manager.tunnel_pid("studio"),
        Some(pid3),
        "removed HostTarget::record_outcome must not tear down re-added host tunnel"
    );
    assert_eq!(manager.status("studio"), HostStatus::Connected);

    drop(manager);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn sync_specs_transport_change_keeps_manually_disconnected_host_disconnected() {
    let fake = FakeSsh::new("r3p08-suspended-edit", false);
    let manager = fake.manager();
    let mut host_spec = spec(Some("/tmp/remote.sock"));
    let host = HostId::Remote(host_spec.id.clone());
    manager.sync_specs(&[host_spec.clone()]);

    manager.disconnect_now("studio");
    assert_eq!(manager.status("studio"), HostStatus::Disconnected);

    host_spec.port = Some(2299);
    manager.sync_specs(&[host_spec]);
    assert_eq!(
        manager.status("studio"),
        HostStatus::Disconnected,
        "transport edit on a suspended host must not strand status in Connecting"
    );
    assert_eq!(
        manager.statuses().first().map(|(_, status)| *status),
        Some(HostStatus::Disconnected)
    );
    let target = manager.target_for(&host, None).unwrap();
    assert!(!target.is_current());

    manager.reconnect_now("studio");
    assert_eq!(manager.status("studio"), HostStatus::Connecting);
    assert!(target.is_current());
}

fn write_stalled_first_healthy_second_ssh(dir: &std::path::Path) -> PathBuf {
    let hello_bytes = krill_proto::ipc::ServerHello {
        proto_min: 1,
        proto_max: 1,
        features: 0,
        build: "test".into(),
        instance_id: 2,
    }
    .encode()
    .unwrap();
    fs::write(dir.join("hello.bin"), &hello_bytes).unwrap();

    let script = dir.join("ssh");
    fs::write(
        &script,
        r#"#!/bin/sh
base=$(dirname "$0")
prev=""
for a in "$@"; do
  if [ "$prev" = "-L" ]; then fwd="$a"; fi
  prev="$a"
done
sock="${fwd%%:*}"
if [ ! -f "$base/second" ]; then
  : > "$base/second"
  /usr/bin/perl -MIO::Socket::UNIX -e '
    my ($sock, $base) = @ARGV;
    my $s = IO::Socket::UNIX->new(Local => $sock, Listen => 5) or exit 3;
    if (my $c = $s->accept) {
      open my $fh, ">", "$base/accepted1" or die;
      close $fh;
      my $t0 = time;
      while (!-f "$base/release1" && -d "$base" && time - $t0 < 15) { select(undef, undef, undef, 0.01); }
      close $c;
    }
  ' "$sock" "$base" </dev/null >/dev/null 2>&1 &
  perl_pid=$!
  i=0
  while [ "$i" -lt 750 ] && [ -d "$base" ] && [ ! -f "$base/kill_child1" ] && [ ! -f "$base/release1" ]; do
    sleep 0.02
    i=$((i + 1))
  done
  if [ "$i" -ge 750 ] || [ ! -d "$base" ]; then
    kill "$perl_pid" 2>/dev/null || true
  fi
  exit 0
fi
exec /usr/bin/perl -MIO::Socket::UNIX -e '
  my ($sock, $base) = @ARGV;
  my $s = IO::Socket::UNIX->new(Local => $sock, Listen => 5) or exit 3;
  while (my $c = $s->accept) {
    open my $in, "<", "$base/hello.bin" or die;
    binmode $in;
    local $/;
    my $hello = <$in>;
    close $in;
    print $c $hello;
    $c->flush;
    my $t0 = time;
    while (-e $sock && time - $t0 < 15) { select(undef, undef, undef, 0.05); }
    close $c;
  }
' "$sock" "$base"
"#,
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    script
}

struct CleanupGuard(PathBuf);
impl Drop for CleanupGuard {
    fn drop(&mut self) {
        fs::write(self.0.join("kill_child1"), "").ok();
        fs::write(self.0.join("release1"), "").ok();
        fs::remove_dir_all(&self.0).ok();
    }
}

#[test]
fn delayed_dial_tunnel_failure_after_ipc_drop_cannot_kill_replacement_tunnel() {
    let dir = std::env::temp_dir().join(format!("krill-r4p01-ipc-drop-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    let _cleanup = CleanupGuard(dir.clone());
    let script = write_stalled_first_healthy_second_ssh(&dir);

    let manager = HostManager::with_ssh_program(dir.clone(), script.into_os_string());
    let host_spec = spec(Some("/tmp/remote.sock"));
    let host = HostId::Remote(host_spec.id.clone());
    manager.sync_specs(&[host_spec]);

    let target_a = manager.target_for(&host, None).unwrap();
    let target_b = target_a.clone();
    let target_c = target_a.clone();
    let client_hello =
        krill_proto::daemon::client_hello(krill_proto::ipc::ClientRole::App, "r4p01-ipc-drop");

    let hello_a = client_hello.clone();
    let thread_a = thread::spawn(move || target_a.connect(&hello_a));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !dir.join("accepted1").exists() {
        assert!(Instant::now() < deadline, "tunnel 1 did not accept");
        thread::sleep(Duration::from_millis(10));
    }

    let epoch1 = target_b.transport_epoch();
    let pid1 = manager.tunnel_pid("studio").unwrap();

    // Another caller observes repeated IPC timeouts on Tunnel #1 and drops it without calling reconnect_now.
    let timed_out = io::Error::new(io::ErrorKind::TimedOut, "tunnel 1 wedged");
    for _ in 0..TIMEOUTS_BEFORE_TUNNEL_DROP {
        target_b.record_outcome_for_epoch(epoch1, false, Some(&timed_out));
    }
    assert_eq!(manager.tunnel_pid("studio"), None);
    assert_eq!(manager.status("studio"), HostStatus::Disconnected);
    assert!(target_b.transport_epoch() > epoch1);

    // Wait for backoff to expire, then establish healthy Tunnel #2.
    thread::sleep(HostManager::backoff_delay(1) + Duration::from_millis(50));
    let (_conn2, epoch2) = target_c.connect_with_epoch(&client_hello).unwrap();
    let pid2 = manager.tunnel_pid("studio").unwrap();
    assert_ne!(pid1, pid2);
    assert!(epoch2 > epoch1);
    assert_eq!(manager.status("studio"), HostStatus::Connected);

    // Delayed dial_tunnel failure from Tunnel #1 must not tear down Tunnel #2.
    fs::write(dir.join("release1"), "").unwrap();
    assert!(thread_a.join().unwrap().is_err());

    assert_eq!(manager.status("studio"), HostStatus::Connected);
    assert_eq!(
        manager.tunnel_pid("studio"),
        Some(pid2),
        "stale Tunnel #1 dial failure after IPC-drop must not kill Tunnel #2"
    );

    drop(manager);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn delayed_dial_tunnel_failure_after_dead_child_reap_cannot_kill_replacement_tunnel() {
    enum ReapMode {
        Status,
        Statuses,
        EnsureSocket,
    }

    for (tag, mode) in [
        ("status", ReapMode::Status),
        ("statuses", ReapMode::Statuses),
        ("ensure", ReapMode::EnsureSocket),
    ] {
        let dir =
            std::env::temp_dir().join(format!("krill-r4p01-reap-{tag}-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let _cleanup = CleanupGuard(dir.clone());
        let script = write_stalled_first_healthy_second_ssh(&dir);

        let manager = HostManager::with_ssh_program(dir.clone(), script.into_os_string());
        let host_spec = spec(Some("/tmp/remote.sock"));
        let host = HostId::Remote(host_spec.id.clone());
        manager.sync_specs(&[host_spec]);

        let target_a = manager.target_for(&host, None).unwrap();
        let target_b = target_a.clone();
        let client_hello =
            krill_proto::daemon::client_hello(krill_proto::ipc::ClientRole::App, "r4p01-reap");

        let hello_a = client_hello.clone();
        let thread_a = thread::spawn(move || target_a.connect(&hello_a));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !dir.join("accepted1").exists() {
            assert!(Instant::now() < deadline, "{tag}: tunnel 1 did not accept");
            thread::sleep(Duration::from_millis(10));
        }

        let epoch1 = target_b.transport_epoch();
        let pid1 = manager.tunnel_pid("studio").unwrap();

        // Let Tunnel #1's ssh child exit while Thread A is still blocked in dial_tunnel.
        fs::write(dir.join("kill_child1"), "").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        match mode {
            ReapMode::Status => {
                while manager.status("studio") != HostStatus::Disconnected {
                    assert!(
                        Instant::now() < deadline,
                        "{tag}: status() did not reap dead child"
                    );
                    thread::sleep(Duration::from_millis(10));
                }
                assert!(
                    target_b.transport_epoch() > epoch1,
                    "status() dead-child reap must advance transport_epoch"
                );
            }
            ReapMode::Statuses => {
                while manager.statuses().first().map(|(_, s)| *s) != Some(HostStatus::Disconnected)
                {
                    assert!(
                        Instant::now() < deadline,
                        "{tag}: statuses() did not reap dead child"
                    );
                    thread::sleep(Duration::from_millis(10));
                }
                assert!(
                    target_b.transport_epoch() > epoch1,
                    "statuses() dead-child reap must advance transport_epoch"
                );
            }
            ReapMode::EnsureSocket => {
                // Wait until Tunnel #1's child has exited without calling status()/statuses().
                while manager.tunnel_pid("studio").is_some() {
                    assert!(
                        Instant::now() < deadline,
                        "{tag}: tunnel 1 child did not exit"
                    );
                    thread::sleep(Duration::from_millis(10));
                }
                assert_eq!(
                    target_b.transport_epoch(),
                    epoch1,
                    "tunnel_pid() alone does not reap; ensure_tunnel_socket_for_attempt will"
                );
            }
        }

        let (_conn2, epoch2) = target_b.connect_with_epoch(&client_hello).unwrap();
        let pid2 = manager.tunnel_pid("studio").unwrap();
        assert_ne!(pid1, pid2);
        assert!(
            epoch2 > epoch1,
            "{tag}: replacement tunnel must have an advanced transport_epoch"
        );
        assert_eq!(manager.status("studio"), HostStatus::Connected);

        fs::write(dir.join("release1"), "").unwrap();
        assert!(thread_a.join().unwrap().is_err());

        assert_eq!(manager.status("studio"), HostStatus::Connected);
        assert_eq!(
            manager.tunnel_pid("studio"),
            Some(pid2),
            "{tag}: stale Tunnel #1 dial failure after dead-child reap must not kill Tunnel #2"
        );

        drop(manager);
        fs::remove_dir_all(&dir).ok();
    }
}

#[test]
fn stale_epoch_record_outcome_cannot_drop_tunnel_after_reconnect_or_kill() {
    let dir = std::env::temp_dir().join(format!("krill-r4p02-epoch-fence-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();

    let hello_bytes = krill_proto::ipc::ServerHello {
        proto_min: 1,
        proto_max: 1,
        features: 0,
        build: "test".into(),
        instance_id: 2,
    }
    .encode()
    .unwrap();
    fs::write(dir.join("hello.bin"), &hello_bytes).unwrap();

    let script = dir.join("ssh");
    fs::write(
        &script,
        r#"#!/bin/sh
base=$(dirname "$0")
prev=""
for a in "$@"; do
  if [ "$prev" = "-L" ]; then fwd="$a"; fi
  prev="$a"
done
sock="${fwd%%:*}"
exec /usr/bin/perl -MIO::Socket::UNIX -e '
  my ($sock, $base) = @ARGV;
  my $s = IO::Socket::UNIX->new(Local => $sock, Listen => 5) or exit 3;
  while (my $c = $s->accept) {
    open my $in, "<", "$base/hello.bin" or die;
    binmode $in;
    local $/;
    my $hello = <$in>;
    close $in;
    print $c $hello;
    $c->flush;
    my $t0 = time;
    while (-e $sock && time - $t0 < 15) { select(undef, undef, undef, 0.05); }
    close $c;
  }
' "$sock" "$base"
"#,
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();

    let manager = HostManager::with_ssh_program(dir.clone(), script.into_os_string());
    let host_spec = spec(Some("/tmp/remote.sock"));
    let host = HostId::Remote(host_spec.id.clone());
    manager.sync_specs(&[host_spec]);

    let target = manager.target_for(&host, None).unwrap();
    let hello =
        krill_proto::daemon::client_hello(krill_proto::ipc::ClientRole::App, "r4p02-epoch-fence");

    // 1. Connect over Tunnel #1 (epoch1).
    let (conn1, epoch1) = target.connect_with_epoch(&hello).unwrap();
    let pid1 = manager.tunnel_pid("studio").unwrap();
    assert_eq!(manager.status("studio"), HostStatus::Connected);
    drop(conn1);

    // 2. reconnect_now() tears down Tunnel #1 and keeps the same registration while advancing epoch.
    manager.reconnect_now("studio");
    let (conn2, epoch2) = target.connect_with_epoch(&hello).unwrap();
    let pid2 = manager.tunnel_pid("studio").unwrap();
    assert!(epoch2 > epoch1);
    assert_ne!(pid1, pid2);
    assert_eq!(manager.status("studio"), HostStatus::Connected);
    drop(conn2);

    // Stale Tunnel #1 outcome must not destroy Tunnel #2.
    let broken = io::Error::new(io::ErrorKind::BrokenPipe, "tunnel 1 broken pipe");
    target.record_outcome_for_epoch(epoch1, false, Some(&broken));
    assert_eq!(
        manager.tunnel_pid("studio"),
        Some(pid2),
        "stale epoch outcome after reconnect_now() must not kill Tunnel #2"
    );
    assert_eq!(manager.status("studio"), HostStatus::Connected);

    // 3. kill_tunnel() tears down Tunnel #2 and advances epoch; Tunnel #3 comes up after backoff.
    manager.kill_tunnel("studio");
    thread::sleep(HostManager::backoff_delay(1) + Duration::from_millis(50));
    let (conn3, epoch3) = target.connect_with_epoch(&hello).unwrap();
    let pid3 = manager.tunnel_pid("studio").unwrap();
    assert!(epoch3 > epoch2);
    assert_ne!(pid2, pid3);
    assert_eq!(manager.status("studio"), HostStatus::Connected);
    drop(conn3);

    // Stale Tunnel #2 outcome must not destroy Tunnel #3.
    let eof = io::Error::new(io::ErrorKind::UnexpectedEof, "tunnel 2 eof");
    target.record_outcome_for_epoch(epoch2, false, Some(&eof));
    assert_eq!(
        manager.tunnel_pid("studio"),
        Some(pid3),
        "stale epoch outcome after kill_tunnel() must not kill Tunnel #3"
    );
    assert_eq!(manager.status("studio"), HostStatus::Connected);

    // A matching current-epoch failure still legitimately tears down Tunnel #3.
    target.record_outcome_for_epoch(epoch3, false, Some(&eof));
    assert_eq!(manager.tunnel_pid("studio"), None);
    assert_eq!(manager.status("studio"), HostStatus::Disconnected);

    drop(manager);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn auth_failure_uses_slow_backoff_schedule_and_allows_immediate_manual_reconnect() {
    assert_eq!(HostManager::auth_backoff_delay(1), Duration::from_secs(120));
    assert_eq!(HostManager::auth_backoff_delay(2), Duration::from_secs(300));
    assert_eq!(HostManager::auth_backoff_delay(3), Duration::from_secs(600));
    assert_eq!(HostManager::auth_backoff_delay(9), Duration::from_secs(600));

    let dir = std::env::temp_dir().join(format!("krill-auth-backoff-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    let script = dir.join("ssh");
    fs::write(
        &script,
        r#"#!/bin/sh
base=$(dirname "$0")
printf 'attempt\n' >> "$base/attempts"
echo 'owen@studio.local: Permission denied (publickey).' >&2
exit 255
"#,
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();

    let agent_fp = Arc::new(AtomicU64::new(100));
    let probe_fp = Arc::clone(&agent_fp);
    let manager =
        HostManager::with_ssh_and_agent_probe(dir.clone(), script.into_os_string(), move || {
            Some(probe_fp.load(Ordering::Acquire))
        });
    let host = spec(Some("/tmp/remote.sock"));
    manager.sync_specs(std::slice::from_ref(&host));

    let attempts = || {
        fs::read_to_string(dir.join("attempts"))
            .unwrap_or_default()
            .lines()
            .count()
    };

    // First auth failure -> AuthFailed status + 2m backoff
    let err = manager.ensure_tunnel_socket("studio").unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(manager.status("studio"), HostStatus::AuthFailed);
    let remaining = manager.next_retry_in("studio").expect("2m backoff active");
    assert!(
        remaining >= Duration::from_secs(110) && remaining <= Duration::from_secs(120),
        "expected ~2m backoff, got {remaining:?}"
    );
    assert_eq!(attempts(), 1);

    // Subsequent automatic retries while backed off must NOT invoke ssh (fail2ban protection)
    let blocked = manager.ensure_tunnel_socket("studio").unwrap_err();
    assert_eq!(blocked.kind(), io::ErrorKind::WouldBlock);
    assert_eq!(manager.status("studio"), HostStatus::AuthFailed);
    assert_eq!(attempts(), 1);

    // Recording WouldBlock IPC outcome must preserve AuthFailed status
    manager.record_ipc_outcome("studio", false, Some(&blocked));
    assert_eq!(manager.status("studio"), HostStatus::AuthFailed);

    // Simulate expiry of 1st backoff -> 2nd auth failure steps up to 5m backoff
    manager
        .slot("studio")
        .unwrap()
        .lock()
        .unwrap()
        .next_retry_at = Instant::now().checked_sub(Duration::from_secs(1));
    AUTH_BACKOFF
        .lock()
        .unwrap()
        .remove(&manager.offline_key(&host));
    assert!(manager.ensure_tunnel_socket("studio").is_err());
    assert_eq!(attempts(), 2);
    let remaining2 = manager.next_retry_in("studio").expect("5m backoff active");
    assert!(
        remaining2 >= Duration::from_secs(290) && remaining2 <= Duration::from_secs(300),
        "expected ~5m backoff, got {remaining2:?}"
    );

    // Simulate expiry of 2nd backoff -> 3rd auth failure caps at 10m backoff
    manager
        .slot("studio")
        .unwrap()
        .lock()
        .unwrap()
        .next_retry_at = Instant::now().checked_sub(Duration::from_secs(1));
    AUTH_BACKOFF
        .lock()
        .unwrap()
        .remove(&manager.offline_key(&host));
    assert!(manager.ensure_tunnel_socket("studio").is_err());
    assert_eq!(attempts(), 3);
    let remaining3 = manager.next_retry_in("studio").expect("10m backoff active");
    assert!(
        remaining3 >= Duration::from_secs(590) && remaining3 <= Duration::from_secs(600),
        "expected ~10m backoff, got {remaining3:?}"
    );

    // Unlocking ssh-agent (fingerprint changes) immediately breaks the backoff and retries!
    agent_fp.store(200, Ordering::Release);
    assert!(manager.ensure_tunnel_socket("studio").is_err());
    assert_eq!(
        attempts(),
        4,
        "ssh-agent unlock must trigger immediate retry"
    );

    // Manual reconnect immediately clears backoff and retries even without agent change
    manager.reconnect_now("studio");
    assert_eq!(manager.status("studio"), HostStatus::Connecting);
    assert!(manager.next_retry_in("studio").is_none());
    assert!(manager.ensure_tunnel_socket("studio").is_err());
    assert_eq!(attempts(), 5, "manual reconnect must retry immediately");

    drop(manager);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn linux_linger_disabled_is_captured_during_tunnel_connect() {
    let dir = std::env::temp_dir().join(format!("krill-linger-connect-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    let script = dir.join("ssh");
    fs::write(
        &script,
        r#"#!/bin/sh
prev=""
for a in "$@"; do
  case "$a" in /bin/sh\ -c\ *HOME*)
    printf '/home/ubuntu\n.local/share/dev.krill.app\nkrill-user=ubuntu\nkrill-linger=no\n'
    exit 0;;
  esac
  if [ "$prev" = "-L" ]; then fwd="$a"; fi
  prev="$a"
done
: > "${fwd%%:*}"
cat >/dev/null
"#,
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();

    let manager = HostManager::with_ssh_program(dir.clone(), script.into_os_string());
    manager.sync_specs(&[spec(None)]);
    let _sock = manager.ensure_tunnel_socket("studio").unwrap();
    assert_eq!(
        manager.linger_status("studio"),
        LingerStatus::Disabled {
            user: "ubuntu".into()
        }
    );
    let warnings = manager.linger_warnings();
    assert_eq!(warnings.len(), 1);
    assert_eq!(
        warnings[0].1.fix_command().as_deref(),
        Some("sudo loginctl enable-linger ubuntu")
    );
    let info = manager
        .connection_info("studio")
        .expect("linger warning surfaced in connection_info");
    assert!(
        info.detail
            .as_deref()
            .is_some_and(|d| d.contains("sudo loginctl enable-linger ubuntu"))
    );

    drop(manager);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn is_current_and_other_host_reads_never_block_while_slot_lock_is_held() {
    let manager = HostManager::new();
    let host_a = RemoteHostSpec {
        id: "host-a".into(),
        label: "Host A".into(),
        address: "owen@host-a.local".into(),
        port: None,
        identity_file: None,
        remote_socket: Some("/tmp/host-a.sock".into()),
    };
    let host_b = RemoteHostSpec {
        id: "host-b".into(),
        label: "Host B".into(),
        address: "owen@host-b.local".into(),
        port: None,
        identity_file: None,
        remote_socket: Some("/tmp/host-b.sock".into()),
    };
    manager.sync_specs(&[host_a, host_b]);
    let target_a = manager
        .target_for(&HostId::Remote("host-a".into()), None)
        .unwrap();
    let slot_a = manager.slot("host-a").unwrap();

    // Hold host-a's slot lock AND start a background `statuses()` call (which waits on host-a)
    // to prove `statuses()` does not hold `self.slots.lock()` across individual slot locks,
    // and that UI-thread `is_current()` + reads of `host-b` never block.
    let guard = slot_a.lock().unwrap();
    let statuses_manager = manager.clone();
    let statuses_thread = std::thread::spawn(move || statuses_manager.statuses());
    std::thread::sleep(Duration::from_millis(30));

    let manager_bg = manager.clone();
    let target_a_bg = target_a.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let a_current = target_a_bg.is_current();
        let b_status = manager_bg.status("host-b");
        let b_target = manager_bg.target_for(&HostId::Remote("host-b".into()), None);
        tx.send((a_current, b_status, b_target.is_some())).ok();
    });
    let (a_current, b_status, b_has_target) = rx
        .recv_timeout(Duration::from_millis(500))
        .expect("is_current() and unrelated host reads must not block on another slot lock");
    assert!(a_current);
    assert_eq!(b_status, HostStatus::Connecting);
    assert!(b_has_target);
    worker.join().unwrap();
    drop(guard);
    assert_eq!(statuses_thread.join().unwrap().len(), 2);

    manager.disconnect_now("host-a");
    assert!(!target_a.is_current());
    manager.reconnect_now("host-a");
    assert!(target_a.is_current());
    manager.sync_specs(&[]);
    assert!(!target_a.is_current());
}

#[test]
fn connection_refused_through_live_tunnel_immediately_drops_and_rebuilds_tunnel() {
    for unlink_socket in [false, true] {
        let tag = if unlink_socket { "unlinked" } else { "refused" };
        let dir = PathBuf::from(format!("/tmp/krill-connref-{tag}-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let script = dir.join("ssh");
        // Fake ssh binds the forwarding socket so `Tunnel::start` sees it exist, then drops
        // the listener while keeping the ssh process alive. For `unlink_socket == true`, the
        // test unlinks the forwarding socket after `Tunnel::start` completes so `dial_tunnel`
        // observes `NotFound` -> normalized `ConnectionRefused` deterministically.
        fs::write(
            &script,
            r#"#!/bin/sh
prev=""
for a in "$@"; do
  if [ "$prev" = "-L" ]; then fwd="$a"; fi
  prev="$a"
done
exec /usr/bin/perl -MIO::Socket::UNIX -e 'my $s = IO::Socket::UNIX->new(Local => $ARGV[0], Listen => 5) or exit 3; close $s; sleep 60;' "${fwd%%:*}"
"#,
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();

        let manager = HostManager::with_ssh_program(dir.clone(), script.into_os_string());
        let mut host = spec(Some("/tmp/remote.sock"));
        host.address = format!("owen@connrefused-{tag}-{}.local", std::process::id());
        manager.sync_specs(&[host]);
        let target = manager
            .target_for(&HostId::Remote("studio".into()), None)
            .unwrap();
        let hello =
            krill_proto::daemon::client_hello(krill_proto::ipc::ClientRole::App, "connrefused");

        if unlink_socket {
            let sock = manager.ensure_tunnel_socket("studio").unwrap();
            assert!(manager.tunnel_pid("studio").is_some(), "{tag}");
            fs::remove_file(&sock).unwrap();
        }

        let err = target.connect(&hello).unwrap_err();
        assert!(
            matches!(err, krill_proto::daemon::Error::Io(ref e) if e.kind() == io::ErrorKind::ConnectionRefused),
            "{tag}: unexpected error: {err:?}"
        );
        assert_eq!(manager.tunnel_starts("studio"), 1, "{tag}");
        assert_eq!(
            manager.tunnel_pid("studio"),
            None,
            "{tag}: ConnectionRefused on live tunnel must immediately drop the broken tunnel"
        );
        assert_eq!(manager.status("studio"), HostStatus::Disconnected, "{tag}");

        thread::sleep(HostManager::backoff_delay(1) + Duration::from_millis(50));
        assert!(target.connect(&hello).is_err());
        assert_eq!(
            manager.tunnel_starts("studio"),
            2,
            "{tag}: next retry must rebuild the tunnel instead of pinning the dead socket"
        );
        assert_eq!(manager.tunnel_pid("studio"), None, "{tag}");

        drop(manager);
        fs::remove_dir_all(&dir).ok();
    }
}

#[test]
fn sync_specs_removal_during_inflight_connect_reaps_tunnel_and_preserves_global_backoffs() {
    let dir = PathBuf::from(format!("/tmp/krill-rm-race-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();

    // Part 1: In-flight connect succeeds AFTER sync_specs removes the host ->
    // the spawned ssh process must be killed/reaped (never stored in the removed slot)
    // and must NOT clear another window's global OFFLINE verdict for the same destination.
    let script_ok = dir.join("ssh-ok");
    fs::write(
        &script_ok,
        r#"#!/bin/sh
base=$(dirname "$0")
prev=""
for a in "$@"; do
  if [ "$prev" = "-L" ]; then fwd="$a"; fi
  prev="$a"
done
printf '1\n' >> "$base/starts"
printf '%s\n' "$$" > "$base/child.pid"
touch "$base/entered"
while [ ! -f "$base/release" ]; do sleep 0.01; done
exec /usr/bin/perl -MIO::Socket::UNIX -e 'my $s = IO::Socket::UNIX->new(Local => $ARGV[0], Listen => 5) or exit 3; sleep 60;' "${fwd%%:*}"
"#,
    )
    .unwrap();
    fs::set_permissions(&script_ok, fs::Permissions::from_mode(0o700)).unwrap();

    let dest_ok = format!("owen@remove-ok-{}.local", std::process::id());
    let mut host_ok = spec(Some("/tmp/remote.sock"));
    host_ok.address = dest_ok;

    let manager_ok = HostManager::with_ssh_program(dir.clone(), script_ok.into_os_string());
    manager_ok.sync_specs(std::slice::from_ref(&host_ok));
    let removed_slot = manager_ok.slot("studio").unwrap();
    let offline_key = manager_ok.offline_key(&host_ok);
    OFFLINE.lock().unwrap().insert(
        offline_key.clone(),
        (
            Instant::now() + Duration::from_secs(60),
            "other window offline".into(),
        ),
    );

    let worker_mgr = manager_ok.clone();
    let worker = thread::spawn(move || worker_mgr.ensure_tunnel_socket("studio"));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !dir.join("entered").exists() {
        assert!(Instant::now() < deadline, "fake ssh never started");
        thread::sleep(Duration::from_millis(10));
    }

    // Queue a second caller behind `connection_gate` BEFORE `sync_specs(&[])` removes the host,
    // so it already holds the `slot` Arc and waits on `gate.lock()`.
    let queued_mgr = manager_ok.clone();
    let queued_worker = thread::spawn(move || queued_mgr.ensure_tunnel_socket("studio"));
    thread::sleep(Duration::from_millis(50));

    manager_ok.sync_specs(&[]);
    fs::write(dir.join("release"), "").unwrap();

    let err = worker.join().unwrap().unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::ConnectionRefused);
    let queued_err = queued_worker.join().unwrap().unwrap_err();
    assert_eq!(queued_err.kind(), io::ErrorKind::ConnectionRefused);
    assert_eq!(
        fs::read_to_string(dir.join("starts"))
            .unwrap()
            .lines()
            .count(),
        1,
        "queued caller on removed slot must bail before spawning ssh a second time"
    );
    assert!(
        removed_slot.lock().unwrap().tunnel.is_none(),
        "removed slot must not retain a live tunnel started before removal"
    );
    assert!(
        OFFLINE.lock().unwrap().contains_key(&offline_key),
        "removed host's stale connect must not clear global OFFLINE for other windows"
    );
    OFFLINE.lock().unwrap().remove(&offline_key);

    // Also verify a stale `record_ipc_outcome_in_slot` with `OutcomeFence::None` on a removed slot
    // cannot write into global `OFFLINE`.
    removed_slot.lock().unwrap().failures = OFFLINE_AFTER_FAILURES;
    let eof = io::Error::new(io::ErrorKind::UnexpectedEof, "late eof");
    manager_ok.record_ipc_outcome_in_slot(
        &removed_slot,
        None,
        OutcomeFence::None,
        false,
        Some(&eof),
    );
    assert!(
        !OFFLINE.lock().unwrap().contains_key(&offline_key),
        "removed slot must not populate global OFFLINE via OutcomeFence::None"
    );

    // Verify the spawned ssh child was actually killed/reaped rather than leaked.
    let pid_text = fs::read_to_string(dir.join("child.pid")).unwrap();
    let child_pid: u32 = pid_text.trim().parse().unwrap();
    let reap_deadline = Instant::now() + Duration::from_secs(3);
    while std::process::Command::new("/bin/kill")
        .args(["-0", &child_pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
    {
        assert!(
            Instant::now() < reap_deadline,
            "removed host's in-flight ssh child {child_pid} leaked alive"
        );
        thread::sleep(Duration::from_millis(20));
    }

    // Part 2: In-flight connect fails with auth error AFTER sync_specs removes the host ->
    // must NOT poison global AUTH_BACKOFF for another window using the same destination.
    let script_auth = dir.join("ssh-auth");
    fs::write(
        &script_auth,
        r#"#!/bin/sh
base=$(dirname "$0")
touch "$base/entered-auth"
while [ ! -f "$base/release-auth" ]; do sleep 0.01; done
echo 'owen@remove-auth: Permission denied (publickey).' >&2
exit 255
"#,
    )
    .unwrap();
    fs::set_permissions(&script_auth, fs::Permissions::from_mode(0o700)).unwrap();

    let dest_auth = format!("owen@remove-auth-{}.local", std::process::id());
    let mut host_auth = spec(Some("/tmp/remote.sock"));
    host_auth.address = dest_auth;

    let manager_auth = HostManager::with_ssh_program(dir.clone(), script_auth.into_os_string());
    manager_auth.sync_specs(std::slice::from_ref(&host_auth));
    let auth_key = manager_auth.offline_key(&host_auth);
    AUTH_BACKOFF.lock().unwrap().remove(&auth_key);

    let worker_auth_mgr = manager_auth.clone();
    let worker_auth = thread::spawn(move || worker_auth_mgr.ensure_tunnel_socket("studio"));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !dir.join("entered-auth").exists() {
        assert!(Instant::now() < deadline, "auth fake ssh never started");
        thread::sleep(Duration::from_millis(10));
    }

    manager_auth.sync_specs(&[]);
    fs::write(dir.join("release-auth"), "").unwrap();

    let err = worker_auth.join().unwrap().unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::ConnectionRefused);
    assert!(
        !AUTH_BACKOFF.lock().unwrap().contains_key(&auth_key),
        "removed host's stale auth failure must not poison global AUTH_BACKOFF"
    );

    drop(manager_ok);
    drop(manager_auth);
    fs::remove_dir_all(&dir).ok();
}

#[cfg(unix)]
#[test]
fn offline_probe_uses_short_connect_timeout_and_success_clears_cross_window_offline() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = std::env::temp_dir().join(format!("krill-offline-probe-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    let args_log = dir.join("args.log");
    let script = dir.join("ssh");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit 255\n",
            args_log.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();

    let host = RemoteHostSpec {
        id: "offline-probe".into(),
        label: "Offline".into(),
        address: "owen@offline-probe.local".into(),
        port: None,
        identity_file: None,
        remote_socket: None,
    };
    let mgr = HostManager::with_ssh_program(dir.clone(), script.into_os_string());
    mgr.sync_specs(std::slice::from_ref(&host));
    let key = mgr.offline_key(&host);
    OFFLINE.lock().unwrap().remove(&key);

    // Normal initial connect uses ConnectTimeout=5.
    assert!(mgr.ensure_tunnel_socket("offline-probe").is_err());
    let first_args = fs::read_to_string(&args_log).unwrap();
    assert!(
        first_args.contains("ConnectTimeout=5"),
        "normal connect should keep 5s timeout: {first_args}"
    );

    // Once host reaches offline threshold, next probe uses shorter ConnectTimeout=3.
    fs::write(&args_log, "").unwrap();
    {
        let slot = mgr.slot("offline-probe").unwrap();
        let mut s = slot.lock().unwrap();
        s.failures = OFFLINE_AFTER_FAILURES;
        s.next_retry_at = None;
    }
    OFFLINE.lock().unwrap().remove(&key);
    assert!(mgr.ensure_tunnel_socket("offline-probe").is_err());
    let offline_args = fs::read_to_string(&args_log).unwrap();
    assert!(
        offline_args.contains("ConnectTimeout=3"),
        "offline probe should use shorter ConnectTimeout=3: {offline_args}"
    );
    assert!(OFFLINE.lock().unwrap().contains_key(&key));

    // Successful IPC clears cross-window OFFLINE immediately.
    mgr.record_ipc_outcome("offline-probe", true, None);
    assert!(
        !OFFLINE.lock().unwrap().contains_key(&key),
        "recovery must clear cross-window OFFLINE immediately"
    );

    drop(mgr);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn endpoint_ready_timeout_preserves_bridge_15s_for_normal_connect_and_uses_4s_for_offline_probe() {
    let sock = ssh::RemoteEndpoint::Socket(PathBuf::from("/tmp/krill.sock"));
    let bridge = ssh::RemoteEndpoint::Bridge;

    assert_eq!(endpoint_ready_timeout(&sock, false), NORMAL_READY_TIMEOUT);
    assert_eq!(endpoint_ready_timeout(&sock, true), OFFLINE_READY_TIMEOUT);
    assert_eq!(endpoint_ready_timeout(&bridge, true), OFFLINE_READY_TIMEOUT);
    #[cfg(unix)]
    assert_eq!(
        endpoint_ready_timeout(&bridge, false),
        ssh::bridge::READY_TIMEOUT
    );
    #[cfg(unix)]
    assert_eq!(ssh::bridge::READY_TIMEOUT, Duration::from_secs(15));
    assert_eq!(OFFLINE_READY_TIMEOUT, Duration::from_secs(4));
}

#[test]
fn clear_backoff_resets_offline_and_retry_state_without_rotating_epoch() {
    let host = RemoteHostSpec {
        id: "clear-bo".into(),
        label: "Clear".into(),
        address: "owen@clear-bo.local".into(),
        port: None,
        identity_file: None,
        remote_socket: None,
    };
    let mgr = HostManager::new();
    mgr.sync_specs(std::slice::from_ref(&host));
    let key = mgr.offline_key(&host);
    OFFLINE.lock().unwrap().insert(
        key.clone(),
        (Instant::now() + Duration::from_secs(60), "down".into()),
    );
    let epoch_before = {
        let slot = mgr.slot("clear-bo").unwrap();
        let mut s = slot.lock().unwrap();
        s.failures = OFFLINE_AFTER_FAILURES;
        s.next_retry_at = Some(Instant::now() + Duration::from_secs(60));
        s.status = HostStatus::Disconnected;
        s.transport_epoch.load(Ordering::Acquire)
    };
    let target = mgr
        .target_for(&HostId::Remote("clear-bo".into()), None)
        .unwrap();
    target.reset_backoff();
    assert!(!OFFLINE.lock().unwrap().contains_key(&key));
    {
        let slot = mgr.slot("clear-bo").unwrap();
        let s = slot.lock().unwrap();
        assert_eq!(s.failures, 0);
        assert!(s.next_retry_at.is_none());
        assert_eq!(s.status, HostStatus::Connecting);
        assert_eq!(s.transport_epoch.load(Ordering::Acquire), epoch_before);
    }
}
