//! 비보안 HTTP를 가정한 독립 JS 구현과 실제 데몬 간 모바일 워크플로 E2E.
// Windows는 모바일 게이트웨이가 아직 없다(sys::ipv4_interfaces 미구현).

#[test]
fn non_secure_pwa_crypto_and_workflows() {
    let result = std::process::Command::new("node")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/mobile_pwa.cjs"))
        .arg(env!("CARGO_BIN_EXE_krilld"))
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}

/// 실제 `Qr::encode`가 생성한 행렬을 데스크톱 GPUI와 동일한 흰 배경/검정 모듈/4모듈 조용한 영역/정수 픽셀로
/// RGBA 비트맵에 그린 뒤 실제 QR 디코더(`jsQR`)로 100% 원문 HTTPS 페어링 URL 복원을 검증한다.
#[test]
fn rendered_mobile_qr_bitmaps_decode_back_to_https_pairing_urls() {
    use krill_proto::mobile::qr::{QUIET_ZONE, Qr};

    let cases = [
        // Compact Tunnel URL (179 bytes -> V8 49x49)
        format!(
            "https://krill-mobile.pages.dev/m/70d20a8c6424b838/#p={}&key={}&r={}",
            "0123456789abcdef0123456789abcdef0123456789a",
            "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopq",
            "0123456789abcdef0123456789abcdef"
        ),
        // Tailscale Serve URL (217 bytes -> V9 53x53)
        format!(
            "https://krill-mobile.pages.dev/m/70d20a8c6424b838/#p={}&key={}&r={}&d=macstudio.tail187d9d.ts.net:18449",
            "0123456789abcdef0123456789abcdef0123456789a",
            "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopq",
            "0123456789abcdef0123456789abcdef"
        ),
        // Long hostname Tailscale URL (269 bytes -> V10 57x57)
        format!(
            "https://krill-mobile.pages.dev/m/70d20a8c6424b838/#p={}&key={}&r={}&d={}.tail187d9d.ts.net:18449",
            "0123456789abcdef0123456789abcdef0123456789a",
            "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopq",
            "0123456789abcdef0123456789abcdef",
            "a".repeat(63)
        ),
    ];

    let mut payload = Vec::new();
    for url in &cases {
        let qr = Qr::encode(url).expect("encode QR");
        assert!(url.starts_with("https://"), "must be an https URL");
        let size = qr.size();
        let total = qr.total_modules();
        assert_eq!(total, size + QUIET_ZONE * 2);
        // Verify exact desktop GPUI module pixel sizes across 1x (4px) and 2x Retina (7px).
        for module_px in [4_usize, 7_usize] {
            let dim = total * module_px;
            let mut rows = Vec::with_capacity(size);
            for y in 0..size {
                let mut row = String::with_capacity(size);
                for x in 0..size {
                    row.push(if qr.dark(x, y) { '1' } else { '0' });
                }
                rows.push(row);
            }
            payload.push(serde_json::json!({
                "expected": url,
                "size": size,
                "quiet": QUIET_ZONE,
                "modulePx": module_px,
                "dim": dim,
                "rows": rows,
            }));
        }
    }

    let script = r"
const fs = require('node:fs');
const assert = require('node:assert/strict');
const jsQR = require(process.argv[1]);
const cases = JSON.parse(fs.readFileSync(0, 'utf8'));
for (const c of cases) {
  const { expected, size, quiet, modulePx, dim, rows } = c;
  // Pure white (#ffffff) background + pure black (#000000) dark modules, matching GPUI QR_LIGHT/QR_DARK.
  const rgba = new Uint8ClampedArray(dim * dim * 4);
  rgba.fill(255);
  for (let y = 0; y < size; y++) {
    const line = rows[y];
    for (let x = 0; x < size; x++) {
      if (line[x] !== '1') continue;
      const py0 = (y + quiet) * modulePx;
      const px0 = (x + quiet) * modulePx;
      for (let dy = 0; dy < modulePx; dy++) {
        for (let dx = 0; dx < modulePx; dx++) {
          const idx = ((py0 + dy) * dim + (px0 + dx)) * 4;
          rgba[idx] = 0;
          rgba[idx + 1] = 0;
          rgba[idx + 2] = 0;
          rgba[idx + 3] = 255;
        }
      }
    }
  }
  const decoded = jsQR(rgba, dim, dim, { inversionAttempts: 'dontInvert' });
  assert.ok(decoded, `jsQR failed to decode ${size}x${size} @ ${modulePx}px/module (${expected.length}B)`);
  assert.equal(decoded.data, expected, `decoded URL mismatch for ${size}x${size}`);
}
console.log(`Decoded ${cases.length} rendered QR matrices cleanly with jsQR`);
";

    let mut child = std::process::Command::new("node")
        .args([
            "-e",
            script,
            concat!(env!("CARGO_MANIFEST_DIR"), "/src/mobile/assets/qr.js"),
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write as _;
        let stdin = child.stdin.as_mut().unwrap();
        stdin
            .write_all(serde_json::to_string(&payload).unwrap().as_bytes())
            .unwrap();
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// 실제 holder·daemon의 Workflow JSON bridge로 생성·명시 종료·실패를 확인한다.
#[test]
fn workflow_terminal_lifecycle_and_snapshot_metadata() -> Result<(), Box<dyn std::error::Error>> {
    use krill_proto::control::{Create, Program, Reply, Request};
    use krill_proto::daemon::client_hello;
    use krill_proto::ipc::{self, ClientRole, ServerHello};
    use krill_proto::mobile::{MobileReply, MobileRequest};
    use krill_proto::screen::Msg;
    use serde_json::{Value, json};
    use std::io::Write;
    use std::os::unix::net::UnixStream;
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    struct Fixture {
        holder: std::process::Child,
        daemon_pid: Option<rustix::process::Pid>,
        dir: std::path::PathBuf,
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            self.holder.kill().ok();
            self.holder.wait().ok();
            if let Some(pid) = self.daemon_pid {
                rustix::process::kill_process(pid, rustix::process::Signal::KILL).ok();
            }
            std::fs::remove_dir_all(&self.dir).ok();
        }
    }

    let daemon_bin = Path::new(env!("CARGO_BIN_EXE_krilld"));
    let dir = std::env::temp_dir().join(format!("mk-mobile-rpc-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let socket = dir.join("run/krilld.sock");
    let holder = Command::new(daemon_bin.with_file_name("krill-holder"))
        .arg(daemon_bin)
        .arg(&socket)
        .env("KRILL_STATE_DIR", &dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let mut fixture = Fixture {
        holder,
        daemon_pid: None,
        dir: dir.clone(),
    };
    (|| -> Result<(), Box<dyn std::error::Error>> {
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut connection = loop {
            if let Ok(connection) = UnixStream::connect(&socket) {
                break connection;
            }
            assert!(Instant::now() < deadline, "daemon did not start");
            std::thread::sleep(Duration::from_millis(20));
        };
        connection.set_read_timeout(Some(Duration::from_secs(20)))?;
        let (kind, body) = ipc::read_frame(&mut connection)?.ok_or("missing hello")?;
        let hello = ServerHello::decode(kind, &body)?;
        fixture.daemon_pid = rustix::process::Pid::from_raw(i32::try_from(hello.instance_id)?);
        connection.write_all(&client_hello(ClientRole::Cli, "mobile-rpc-test").encode()?)?;
        let mut control = |request: Request| -> Result<Reply, Box<dyn std::error::Error>> {
            connection.write_all(&request.encode()?)?;
            let (kind, body) = ipc::read_frame(&mut connection)?.ok_or("missing reply")?;
            Ok(Reply::decode(kind, &body)?)
        };
        let Reply::Created {
            session: source, ..
        } = control(Request::Create(Create {
            program: Program::Custom {
                program: b"/bin/sh".to_vec(),
                args: vec![
                    b"-c".to_vec(),
                    "printf '\\033]0;모바일 세션 제목\\007'; exec sleep 60"
                        .as_bytes()
                        .to_vec(),
                ],
            },
            cwd: dir.as_os_str().as_encoded_bytes().to_vec(),
            cols: 80,
            rows: 24,
            account: None,
        }))?
        else {
            return Err("source creation failed".into());
        };
        krill_proto::git::record_session_auto_title(&dir, source, "fallback-task-title")?;
        let mut connection = UnixStream::connect(&socket)?;
        connection.set_read_timeout(Some(Duration::from_secs(20)))?;
        ipc::read_frame(&mut connection)?.ok_or("missing workflow hello")?;
        connection.write_all(&client_hello(ClientRole::Cli, "mobile-workflow-test").encode()?)?;
        let mut rpc = |request: Value| -> Result<Value, Box<dyn std::error::Error>> {
            connection.write_all(&MobileRequest::Workflow(request.to_string()).encode()?)?;
            let (kind, body) = ipc::read_frame(&mut connection)?.ok_or("missing workflow reply")?;
            let MobileReply::Workflow(response) = MobileReply::decode(kind, &body)? else {
                return Err("wrong workflow reply".into());
            };
            Ok(serde_json::from_str(&response)?)
        };
        let snapshot = loop {
            let snapshot = rpc(json!({"action":"snapshot"}))?;
            if snapshot["data"]["sessions"]
                .as_array()
                .is_some_and(|cards| {
                    cards.iter().any(|card| {
                        card["id"] == source.0
                            && card["cwd"].as_str().is_some_and(|cwd| !cwd.is_empty())
                            && card["title"] == "모바일 세션 제목"
                    })
                })
            {
                break snapshot;
            }
            assert!(Instant::now() < deadline, "source cwd unavailable");
            std::thread::sleep(Duration::from_millis(50));
        };
        let card = &snapshot["data"]["sessions"][0];
        assert!(snapshot["data"]["repositories"].is_array());
        assert_eq!(snapshot["data"]["truncated"], false);
        for capability in ["snapshot_groups", "session_create", "session_close"] {
            assert_eq!(snapshot["data"]["capabilities"][capability], true);
        }
        assert!(snapshot["data"]["host"]["display_name"].is_string());
        assert_eq!(snapshot["data"]["host"]["platform"], std::env::consts::OS);
        assert_eq!(card["state"], "Unknown");
        assert_eq!(card["state_source"], Value::Null);
        assert_eq!(card["state_confidence"], "Low");
        assert_eq!(card["state_since_unix_ns"], "0");
        assert_eq!(card["title"], "모바일 세션 제목");
        assert!(card.get("foreground").is_some());
        assert!(card["worktree_key"].is_string());
        // 저장소 밖 cwd는 git을 부르지 않고 요약을 비운다.
        assert_eq!(card["repo_key"], Value::Null);
        for field in ["branch", "added", "deleted"] {
            assert_eq!(card[field], Value::Null, "{field}");
        }
        assert!(card.get("state_source").is_some());
        assert!(card.get("state_confidence").is_some());
        let source_cwd = card["cwd"].clone();
        // 등록 목록은 세션 유무와 독립적이며 데스크톱에서 바꾼 이름을 매 폴링에 반영한다.
        let empty = dir.join("empty-workspace");
        std::fs::create_dir_all(&empty)?;
        std::fs::write(
            dir.join("projects.toml"),
            format!(
                "[[projects]]\nid = \"empty\"\npath = {:?}\ndisplay_name = \"이관된 이름\"\npinned = true\n",
                empty.to_string_lossy()
            ),
        )?;
        let mut prefs = std::collections::BTreeMap::new();
        prefs.insert(
            std::fs::canonicalize(&empty)?,
            (false, "PC에서 바꾼 이름".to_owned()),
        );
        let mut sidebar = vec![1];
        sidebar.extend(postcard::to_allocvec(&prefs)?);
        std::fs::write(dir.join("sidebar.bin"), sidebar)?;
        let snapshot = rpc(json!({"action":"snapshot"}))?;
        let workspace = snapshot["data"]["workspaces"]
            .as_array()
            .ok_or("missing workspaces")?
            .iter()
            .find(|w| w["label"] == "PC에서 바꾼 이름")
            .ok_or("empty workspace omitted")?;
        assert_eq!(workspace["pinned"], false);
        let key = workspace["key"].as_str().ok_or("missing workspace key")?;
        assert_eq!(rpc(json!({"action":"create_terminal"}))?["ok"], false);
        assert_eq!(
            rpc(json!({"action":"create_terminal","workspace":"not-registered"}))?["ok"],
            false
        );
        assert_eq!(
            rpc(json!({"action":"create_terminal","workspace":key,"cwd_session":source.0}))?["ok"],
            false
        );
        assert_eq!(
            rpc(json!({"action":"create_terminal","workspace":key,"cwd":"/"}))?["ok"],
            false
        );
        let created_empty = rpc(json!({"action":"create_terminal","workspace":key}))?;
        assert_eq!(created_empty["ok"], true, "{created_empty}");
        let empty_session = created_empty["data"]["session"]
            .as_u64()
            .ok_or("missing empty workspace session")?;
        loop {
            let snapshot = rpc(json!({"action":"snapshot"}))?;
            if snapshot["data"]["sessions"]
                .as_array()
                .is_some_and(|cards| {
                    cards
                        .iter()
                        .any(|c| c["id"] == empty_session && c["worktree_key"] == key)
                })
            {
                break;
            }
            assert!(Instant::now() < deadline, "workspace session cwd differs");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(
            rpc(json!({"action":"close_terminal","session":empty_session}))?["ok"],
            true
        );

        let created = rpc(json!({"action":"create_terminal","cwd_session":source.0}))?;
        assert_eq!(created["ok"], true, "{created}");
        let session = created["data"]["session"]
            .as_u64()
            .ok_or("missing new session")?;
        assert_ne!(session, source.0);
        krill_proto::git::record_session_auto_title(
            &dir,
            krill_proto::SessionId(session),
            "new-shell-task",
        )?;
        let snapshot = loop {
            let snapshot = rpc(json!({"action":"snapshot"}))?;
            if snapshot["data"]["sessions"]
                .as_array()
                .is_some_and(|cards| {
                    cards.iter().any(|card| {
                        card["id"] == session
                            && card["cwd"] == source_cwd
                            && card["title"] == "new-shell-task"
                    })
                })
            {
                break snapshot;
            }
            assert!(Instant::now() < deadline, "new login shell cwd differs");
            std::thread::sleep(Duration::from_millis(50));
        };
        std::fs::create_dir_all("/tmp/mk-mobile")?;
        std::fs::write(
            "/tmp/mk-mobile/snapshot-sample.json",
            serde_json::to_vec_pretty(&snapshot["data"])?,
        )?;
        assert_eq!(
            rpc(json!({"action":"create_terminal","cwd_session":u64::MAX}))?["ok"],
            false
        );
        assert_eq!(
            rpc(json!({"action":"create_terminal","cwd_session":source.0,"cwd":"/"}))?["ok"],
            false
        );
        let closed = rpc(json!({"action":"close_terminal","session":session}))?;
        assert_eq!(closed, json!({"ok":true,"data":{"closed":true}}));
        assert_eq!(
            rpc(json!({"action":"close_terminal","session":u64::MAX}))?["ok"],
            false
        );
        loop {
            let snapshot = rpc(json!({"action":"snapshot"}))?;
            let cards = snapshot["data"]["sessions"]
                .as_array()
                .ok_or("missing sessions")?;
            assert!(
                cards
                    .iter()
                    .any(|card| card["id"] == source.0 && card["exited"] == false)
            );
            if cards.iter().all(|card| card["id"] != session) {
                break;
            }
            assert!(Instant::now() < deadline, "closed session remains listed");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(
            rpc(json!({"action":"close_terminal","session":session}))?["ok"],
            false
        );
        assert_eq!(
            rpc(json!({"action":"close_terminal","session":source.0}))?["ok"],
            true
        );
        Ok(())
    })()
}

#[test]
fn session_screen_regressions() {
    let result = std::process::Command::new("node")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/mobile_session.cjs"
        ))
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn terminal_adapter_regressions() {
    let result = std::process::Command::new("node")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/mobile_terminal.cjs"
        ))
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}

/// 모바일 화면·채팅·전송 실패 경로를 표준 Cargo 검사에도 포함한다.
#[test]
fn mobile_frontend_regressions() {
    for name in [
        "mobile_screens.cjs",
        "mobile_chat.cjs",
        "mobile_transport.cjs",
        "mobile_feed.cjs",
        "mobile_updates.cjs",
    ] {
        let result = std::process::Command::new("node")
            .arg(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests")
                    .join(name),
            )
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{name}: {}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }
}

/// The E2E deadline ends node with `process.exit` while headless Chrome is still waiting on a page.
/// Chrome must not outlive it.
#[test]
fn headless_chrome_does_not_outlive_the_e2e_deadline() {
    let tmp = std::env::temp_dir().join(format!("kpwa-orphan-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let script = r"
        const server=require('node:http').createServer(()=>{});
        server.listen(0,'127.0.0.1',()=>{
          setTimeout(()=>process.exit(3),5000);
          require(process.argv[1]).main({base:`http://127.0.0.1:${server.address().port}`,fragment:''});
        });";
    let status = std::process::Command::new("node")
        .args(["-e", script])
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/mobile_install.cjs"
        ))
        .env("TMPDIR", &tmp)
        .status()
        .unwrap();
    let pattern = tmp.join("krill-chrome-");
    let alive = || {
        std::process::Command::new("pgrep")
            .arg("-f")
            .arg(&pattern)
            .status()
            .unwrap()
            .success()
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while alive() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let orphaned = alive();
    std::process::Command::new("pkill")
        .args(["-KILL", "-f"])
        .arg(&pattern)
        .status()
        .ok();
    std::fs::remove_dir_all(&tmp).ok();
    assert_eq!(
        status.code(),
        Some(3),
        "the page wait must outlast the deadline"
    );
    assert!(!orphaned, "headless Chrome outlived the E2E process");
}
