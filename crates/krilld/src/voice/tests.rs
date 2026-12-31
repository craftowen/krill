use super::*;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread;

#[derive(Debug, Clone)]
struct RecordedRequest {
    path: String,
    headers: HashMap<String, String>,
    body: String,
}

struct MockPipito {
    port: u16,
    token: String,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockPipito {
    fn start(
        token: &str,
        handler: impl Fn(&RecordedRequest) -> (u16, String) + Send + Sync + 'static,
    ) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let reqs_bg = Arc::clone(&requests);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let expected_auth = format!("Bearer {token}");
        let handler = Arc::new(handler);

        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        // macOS/BSD inherits O_NONBLOCK from listener; switch to blocking before reading.
                        stream.set_nonblocking(false).ok();
                        stream.set_read_timeout(Some(Duration::from_secs(2))).ok();
                        stream.set_write_timeout(Some(Duration::from_secs(2))).ok();
                        let mut raw = Vec::new();
                        let mut buf = [0u8; 4096];
                        let mut content_len = None;
                        let mut header_end = None;
                        loop {
                            match stream.read(&mut buf) {
                                Ok(0) | Err(_) => break,
                                Ok(n) => {
                                    raw.extend_from_slice(&buf[..n]);
                                    if header_end.is_none()
                                        && let Some(pos) =
                                            raw.windows(4).position(|w| w == b"\r\n\r\n")
                                    {
                                        header_end = Some(pos + 4);
                                        let hstr = String::from_utf8_lossy(&raw[..pos]);
                                        for line in hstr.lines().skip(1) {
                                            if let Some((k, v)) = line.split_once(':')
                                                && k.trim().eq_ignore_ascii_case("content-length")
                                            {
                                                content_len = v.trim().parse::<usize>().ok();
                                            }
                                        }
                                    }
                                    if let Some(hend) = header_end {
                                        let want = content_len.unwrap_or(0);
                                        if raw.len().saturating_sub(hend) >= want {
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                        let Some(hend) = header_end else {
                            continue;
                        };
                        let head_str = String::from_utf8_lossy(&raw[..hend - 4]).to_string();
                        let mut lines = head_str.split("\r\n");
                        let first = lines.next().unwrap_or("");
                        let mut parts = first.split_whitespace();
                        let _method = parts.next().unwrap_or("");
                        let path = parts.next().unwrap_or("").to_owned();
                        let mut headers = HashMap::new();
                        for line in lines {
                            if let Some((k, v)) = line.split_once(':') {
                                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
                            }
                        }
                        let body = String::from_utf8_lossy(&raw[hend..]).to_string();
                        let rec = RecordedRequest {
                            path,
                            headers: headers.clone(),
                            body,
                        };
                        reqs_bg.lock().unwrap().push(rec.clone());
                        let (status, resp_body) =
                            if headers.get("authorization").map(String::as_str)
                                == Some(expected_auth.as_str())
                            {
                                handler(&rec)
                            } else {
                                (401, r#"{"ok":false,"error":"unauthorized"}"#.to_owned())
                            };
                        let resp = format!(
                            "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                            resp_body.len()
                        );
                        stream.write_all(resp.as_bytes()).ok();
                        stream.flush().ok();
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            port,
            token: token.to_owned(),
            requests,
            stop,
            handle: Some(handle),
        }
    }

    fn write_bridge_file(&self, path: &Path) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let json = serde_json::json!({
            "version": 1,
            "pid": std::process::id(),
            "port": self.port,
            "token": self.token,
            "started_at_ms": 1_763_900_000_000_u64,
        });
        fs::write(path, json.to_string()).unwrap();
    }
}

impl Drop for MockPipito {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            h.join().ok();
        }
    }
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "krill-voice-test-{name}-{}-{}",
        std::process::id(),
        now_unix_ms()
    ));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn bridge_health_states_ready_loading_not_running_and_not_installed() {
    let dir = temp_dir("states");
    let bridge_path = dir.join("bridge.json");

    // 1. NotInstalled (override file does not exist)
    let svc = VoiceService::with_bridge_override(Some(&dir), Some(bridge_path.clone()));
    let st = svc.status();
    assert_eq!(st.status, VoiceConnectionStatus::NotInstalled);
    assert!(!st.available);

    // 2. NotRunning (bridge.json exists but port closed)
    fs::write(
        &bridge_path,
        r#"{"version":1,"pid":99999,"port":1,"token":"deadbeef","started_at_ms":1}"#,
    )
    .unwrap();
    let st = svc.status();
    assert_eq!(st.status, VoiceConnectionStatus::NotRunning);
    assert!(!st.available);

    // 3. Loading (engine_ready: false)
    let mock_loading = MockPipito::start("tok-loading", |req| {
        assert_eq!(req.path, "/local/health");
        assert!(!req.headers.contains_key("origin"));
        (
            200,
            r#"{"ok":true,"version":1,"app_version":"1.4.0","engine_ready":false,"engine_error":null,"refine_available":true}"#
                .to_owned(),
        )
    });
    mock_loading.write_bridge_file(&bridge_path);
    let st = svc.status();
    assert_eq!(st.status, VoiceConnectionStatus::Loading);
    assert!(!st.available);
    assert_eq!(st.app_version.as_deref(), Some("1.4.0"));
    drop(mock_loading);

    // 4. Ready (engine_ready: true)
    let mock_ready = MockPipito::start("tok-ready", |req| {
        assert!(!req.headers.contains_key("origin"));
        (
            200,
            r#"{"ok":true,"version":1,"app_version":"1.5.0","engine_ready":true,"engine_error":null,"refine_available":true}"#
                .to_owned(),
        )
    });
    mock_ready.write_bridge_file(&bridge_path);
    let st = svc.status();
    assert_eq!(st.status, VoiceConnectionStatus::Ready);
    assert!(st.available);
    assert!(st.engine_ready);
    assert!(st.refine_available);
    assert!(st.refine_enabled);

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn bridge_transcribe_single_and_chunked_with_context_vocab_and_refine_toggle() {
    let dir = temp_dir("transcribe");
    let bridge_path = dir.join("bridge.json");
    let mock = MockPipito::start("secret-token-64", |req| match req.path.as_str() {
        "/local/warm" => (200, r#"{"ok":true}"#.to_owned()),
        "/local/transcribe" => {
            assert!(!req.headers.contains_key("origin"));
            let body: serde_json::Value = serde_json::from_str(&req.body).unwrap();
            let refine = body["refine"].as_bool().unwrap();
            let app = body["app"].as_str().unwrap();
            assert_eq!(app, "Krill");
            (
                200,
                serde_json::json!({
                    "ok": true,
                    "silence": false,
                    "raw": "raw text",
                    "text": if refine { "Refined text." } else { "raw text" },
                    "refined": refine,
                    "refine_error": null,
                    "asr_ms": 180,
                    "refine_ms": if refine { 90 } else { 0 },
                })
                .to_string(),
            )
        }
        "/local/learn" => (
            200,
            r#"{"ok":true,"learned":[["크릴","Krill"]]}"#.to_owned(),
        ),
        _ => (404, r#"{"ok":false}"#.to_owned()),
    });
    mock.write_bridge_file(&bridge_path);

    let svc = VoiceService::with_bridge_override(Some(&dir), Some(bridge_path));
    svc.config_set(VoiceConfigPatch {
        add_pinned: Some("Pipito".to_owned()),
        ignore_word: Some("ignoredTerm".to_owned()),
        ..VoiceConfigPatch::default()
    })
    .unwrap();
    svc.observe_prompt(
        VoiceTargetKind::Session,
        "42",
        "Check pwa_rpc.rs and ignoredTerm for E2EE framing",
        None,
    );

    // Single-frame transcribe with refine ON
    let reply = svc
        .transcribe(TranscribeInput {
            audio_wav: b"RIFF0000WAVE".to_vec(),
            audio_wav_b64: None,
            target_kind: Some(VoiceTargetKind::Session),
            target_id: Some("42"),
            refine_override: None,
            target_lang: Some("ja_JP"),
            upload_id: None,
            chunk_index: 0,
            total_chunks: 1,
        })
        .unwrap();
    match reply {
        VoiceReply::Transcribed(res) => {
            assert!(res.refined);
            assert_eq!(res.text, "Refined text.");
            assert_eq!(res.asr_ms, 180);
        }
        other => panic!("unexpected reply: {other:?}"),
    }

    // Verify request body had surrounding, app_category="code", target_lang="ja-JP", Pipito, pwa_rpc.rs, and NOT ignoredTerm
    {
        let reqs = mock.requests.lock().unwrap();
        let tr = reqs.iter().find(|r| r.path == "/local/transcribe").unwrap();
        let body: serde_json::Value = serde_json::from_str(&tr.body).unwrap();
        assert_eq!(body["app_category"], "code");
        assert_eq!(body["target_lang"], "ja-JP");
        assert!(body["surrounding"].as_str().unwrap().contains("pwa_rpc.rs"));
        let vocab: Vec<String> = body["vocab"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect();
        assert!(vocab.iter().any(|w| w == "Pipito"));
        assert!(vocab.iter().any(|w| w == "pwa_rpc.rs"));
        assert!(!vocab.iter().any(|w| w.eq_ignore_ascii_case("ignoredTerm")));
    }

    // Multi-chunk transcribe with refine OFF override, stored target_lang fallback, and bot_chat category="chat"
    assert_eq!(
        svc.set_target_lang(Some("ko")).unwrap().as_deref(),
        Some("ko")
    );
    let first = svc
        .transcribe(TranscribeInput {
            audio_wav: b"RIFF11".to_vec(),
            audio_wav_b64: None,
            target_kind: Some(VoiceTargetKind::BotChat),
            target_id: Some("bot1:chat1"),
            refine_override: Some(false),
            target_lang: None,
            upload_id: Some("upload-99"),
            chunk_index: 0,
            total_chunks: 2,
        })
        .unwrap();
    assert_eq!(
        first,
        VoiceReply::ChunkAccepted {
            upload_id: "upload-99".to_owned(),
            received: 1,
            total: 2,
        }
    );
    let second = svc
        .transcribe(TranscribeInput {
            audio_wav: b"22WAVE".to_vec(),
            audio_wav_b64: None,
            target_kind: Some(VoiceTargetKind::BotChat),
            target_id: Some("bot1:chat1"),
            refine_override: Some(false),
            target_lang: None,
            upload_id: Some("upload-99"),
            chunk_index: 1,
            total_chunks: 2,
        })
        .unwrap();
    match second {
        VoiceReply::Transcribed(res) => {
            assert!(!res.refined);
            assert_eq!(res.text, "raw text");
        }
        other => panic!("unexpected reply: {other:?}"),
    }
    {
        let reqs = mock.requests.lock().unwrap();
        let last_tr = reqs
            .iter()
            .rev()
            .find(|r| r.path == "/local/transcribe")
            .unwrap();
        let body: serde_json::Value = serde_json::from_str(&last_tr.body).unwrap();
        assert_eq!(body["app_category"], "chat");
        assert_eq!(body["refine"], false);
        assert_eq!(body["target_lang"], "ko");
        assert_eq!(
            bridge::base64_decode(body["audio_wav_b64"].as_str().unwrap()).unwrap(),
            b"RIFF1122WAVE"
        );
    }

    // Feedback boosts auto_vocab immediately and fires /local/learn asynchronously
    let fb = svc.feedback("크릴 데몬 확인", "krilld 확인", None, None);
    assert!(fb.boosted.iter().any(|w| w == "krilld"));
    let cfg = svc.config_get();
    assert!(
        cfg.auto_vocab
            .iter()
            .any(|e| e.word == "krilld" && e.count >= 3)
    );

    // Wait briefly for async /local/learn request
    for _ in 0..40 {
        if mock
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.path == "/local/learn")
        {
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }
    assert!(
        mock.requests
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.path == "/local/learn")
    );

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn bridge_rejects_bad_auth_token() {
    let dir = temp_dir("auth");
    let bridge_path = dir.join("bridge.json");
    let mock = MockPipito::start("expected-token", |_| (200, r#"{"ok":true}"#.to_owned()));
    // Write WRONG token into bridge.json
    fs::write(
        &bridge_path,
        serde_json::json!({
            "version": 1,
            "pid": std::process::id(),
            "port": mock.port,
            "token": "wrong-token",
            "started_at_ms": 1,
        })
        .to_string(),
    )
    .unwrap();
    let svc = VoiceService::with_bridge_override(Some(&dir), Some(bridge_path));
    let err = svc
        .transcribe(TranscribeInput {
            audio_wav: b"RIFFWAVE".to_vec(),
            audio_wav_b64: None,
            target_kind: None,
            target_id: None,
            refine_override: None,
            target_lang: None,
            upload_id: None,
            chunk_index: 0,
            total_chunks: 1,
        })
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn vocab_extractor_filters_noise_and_keeps_high_signal_tokens() {
    let text = "Check https://example.com/foo and 9f8a7b6c5d4e3f2a 123456 in crates/krilld/src/mobile/pwa_rpc.rs for E2EE Tailscale camelCaseToken snake_case_id 피피토에서";
    let tokens = vocab::extract_vocab_tokens(text);
    assert!(tokens.iter().any(|t| t == "pwa_rpc.rs"));
    assert!(tokens.iter().any(|t| t == "E2EE"));
    assert!(tokens.iter().any(|t| t == "Tailscale"));
    assert!(tokens.iter().any(|t| t == "camelCaseToken"));
    assert!(tokens.iter().any(|t| t == "snake_case_id"));
    assert!(tokens.iter().any(|t| t == "피피토"));
    assert!(!tokens.iter().any(|t| t.contains("https://")));
    assert!(!tokens.iter().any(|t| t == "9f8a7b6c5d4e3f2a"));
    assert!(!tokens.iter().any(|t| t == "123456"));
}

#[test]
fn vocab_extractor_and_corrections_support_international_unicode_scripts() {
    // Japanese (Kanji/Katakana/Hiragana with fullwidth punctuation)
    let ja = vocab::extract_vocab_tokens("「リファクタリング」、マイクロサービス、東京 設計書.md");
    assert!(ja.iter().any(|t| t == "リファクタリング"), "{ja:?}");
    assert!(ja.iter().any(|t| t == "マイクロサービス"), "{ja:?}");
    assert!(ja.iter().any(|t| t == "東京"), "{ja:?}");
    assert!(ja.iter().any(|t| t == "設計書.md"), "{ja:?}");

    // Chinese (Simplified)
    let zh = vocab::extract_vocab_tokens("修复登录，更新微服务配置。");
    assert!(zh.iter().any(|t| t == "修复登录"), "{zh:?}");
    assert!(zh.iter().any(|t| t == "更新微服务配置"), "{zh:?}");

    // Cyrillic (Kazakh & Russian)
    let cyr = vocab::extract_vocab_tokens("Алматы Қазақстан қолданушы Москва микросервис");
    for expected in ["Алматы", "Қазақстан", "қолданушы", "Москва", "микросервис"]
    {
        assert!(
            cyr.iter().any(|t| t == expected),
            "missing {expected} in {cyr:?}"
        );
    }

    // Accented Latin (NFC & NFD), Greek, Arabic
    let intl =
        vocab::extract_vocab_tokens("café über résumé naïve Zürich e\u{0301}clair Αθήνα البرمجة");
    for expected in [
        "café",
        "über",
        "résumé",
        "naïve",
        "Zürich",
        "e\u{0301}clair",
        "Αθήνα",
        "البرمجة",
    ] {
        assert!(
            intl.iter().any(|t| t == expected),
            "missing {expected} in {intl:?}"
        );
    }

    // Pure emoji and single CJK characters are ignored
    let noise = vocab::extract_vocab_tokens("😀🎉 の 的 à");
    assert!(noise.is_empty(), "expected empty noise tokens: {noise:?}");

    // Correction learning works across international scripts
    let ja_corr = vocab::extract_corrections("りふぁくた の 確認", "リファクタリング 確認");
    assert!(
        ja_corr.iter().any(|t| t == "リファクタリング"),
        "{ja_corr:?}"
    );

    let kz_corr = vocab::extract_corrections("алмата қаласы", "Алматы қаласы");
    assert!(kz_corr.iter().any(|t| t == "Алматы"), "{kz_corr:?}");

    let latin_corr = vocab::extract_corrections("visit cafe and uber", "visit café and über");
    assert!(latin_corr.iter().any(|t| t == "café"), "{latin_corr:?}");
    assert!(latin_corr.iter().any(|t| t == "über"), "{latin_corr:?}");

    // target_lang normalization & persistence roundtrip
    let dir = temp_dir("target-lang");
    assert_eq!(vocab::normalize_target_lang("auto"), None);
    assert_eq!(vocab::normalize_target_lang("system"), None);
    assert_eq!(
        vocab::normalize_target_lang("zh_CN").as_deref(),
        Some("zh-CN")
    );
    assert_eq!(
        vocab::normalize_target_lang("kk-KZ").as_deref(),
        Some("kk-KZ")
    );
    assert_eq!(vocab::normalize_target_lang("bad lang!"), None);
    {
        let mut store = VocabStore::load(Some(&dir));
        assert_eq!(store.target_lang(), None);
        store.set_target_lang(Some("ja_JP")).unwrap();
        assert_eq!(store.target_lang(), Some("ja-JP"));
    }
    let reloaded = VocabStore::load(Some(&dir));
    assert_eq!(reloaded.target_lang(), Some("ja-JP"));
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn context_cache_strips_ansi_code_fences_json_and_caps_utf16() {
    let cache = context::ContextCache::new();
    let dirty = "\x1b[32mHello\x1b[0m\n```rust\nfn huge_fn() {}\n```\n{\"tool\":\"raw_json\"}\nFix pwa_rpc.rs now";
    cache.push_turn(VoiceTargetKind::Session, "9", "user", dirty, None);
    let snap = cache.snapshot(Some(VoiceTargetKind::Session), Some("9"));
    assert_eq!(snap.app_category, "code");
    assert!(!snap.surrounding.contains("\x1b["));
    assert!(!snap.surrounding.contains("raw_json"));
    assert!(snap.surrounding.contains("[code]"));
    assert!(snap.surrounding.contains("pwa_rpc.rs"));
    assert!(snap.surrounding.encode_utf16().count() <= context::MAX_SURROUNDING_UTF16);
    assert!(snap.session_vocab.iter().any(|w| w == "pwa_rpc.rs"));

    // Huge turn still strictly <= 550 UTF-16 units
    let huge = "가나다라마바사😀".repeat(200);
    cache.push_turn(VoiceTargetKind::GroupChat, "g1", "user", &huge, None);
    cache.push_turn(VoiceTargetKind::GroupChat, "g1", "assistant", &huge, None);
    cache.push_turn(VoiceTargetKind::GroupChat, "g1", "user", &huge, None);
    let snap2 = cache.snapshot(Some(VoiceTargetKind::GroupChat), Some("g1"));
    assert_eq!(snap2.app_category, "chat");
    assert!(snap2.surrounding.encode_utf16().count() <= context::MAX_SURROUNDING_UTF16);
}

#[test]
fn base64_roundtrip() {
    for sample in [
        b"".as_slice(),
        b"f",
        b"fo",
        b"foo",
        b"foobar",
        b"\x00\xff\x10\x80",
    ] {
        let enc = bridge::base64_encode(sample);
        let dec = bridge::base64_decode(&enc).unwrap();
        assert_eq!(dec, sample);
    }
}

#[test]
fn voice_git_vocab_reads_head_and_status_and_skips_auto_refresh_without_pipito() {
    let dir = temp_dir("git-vocab");
    let repo = dir.join("repo");
    fs::create_dir_all(&repo).unwrap();
    let run_git = |args: &[&str]| {
        let status = krill_proto::os::background_command("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .current_dir(&repo)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    run_git(&["init", "-q", "-b", "feat/voice-no-window"]);
    fs::write(repo.join("tracked.rs"), "fn main() {}\n").unwrap();
    run_git(&["add", "tracked.rs"]);
    run_git(&["commit", "-q", "-m", "init"]);
    fs::write(repo.join("tracked.rs"), "fn main() { println!(\"hi\"); }\n").unwrap();
    fs::write(repo.join("untracked_helper.rs"), "pub fn x() {}\n").unwrap();

    // collect_git_vocab은 .git/HEAD 직접 읽기 + background_command("git") status로 브랜치와 변경 파일을 추출한다.
    let vocab = context::collect_git_vocab(&repo);
    assert!(
        vocab.iter().any(|w| w == "feat/voice-no-window"),
        "expected branch in {vocab:?}"
    );
    assert!(
        vocab.iter().any(|w| w == "voice-no-window"),
        "expected branch segment in {vocab:?}"
    );
    assert!(
        vocab.iter().any(|w| w == "tracked.rs"),
        "expected modified file in {vocab:?}"
    );
    assert!(
        vocab.iter().any(|w| w == "untracked_helper.rs"),
        "expected untracked file in {vocab:?}"
    );

    // Pipito bridge.json이 없을 때 observe_turns/observe_prompt는 불필요한 백그라운드 git 갱신을 예약하지 않는다.
    let missing_bridge = dir.join("missing-bridge.json");
    let svc = VoiceService::with_bridge_override(Some(&dir), Some(missing_bridge));
    assert!(!svc.bridge.is_installed());
    svc.observe_turns(
        VoiceTargetKind::Session,
        "77",
        &[("user".to_owned(), "hello".to_owned())],
        Some(repo.clone()),
    );
    svc.observe_prompt(
        VoiceTargetKind::Session,
        "77",
        "check git status",
        Some(repo.clone()),
    );
    thread::sleep(Duration::from_millis(120));
    let snap = svc
        .context
        .snapshot(Some(VoiceTargetKind::Session), Some("77"));
    assert!(
        !snap
            .session_vocab
            .iter()
            .any(|w| w == "feat/voice-no-window"),
        "must not run background git refresh when Pipito is not installed: {:?}",
        snap.session_vocab
    );

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn voice_git_refresh_invalidates_on_turn_cwd_change_discards_stale_and_recovers_from_panic() {
    use std::sync::mpsc;

    let cache = Arc::new(ContextCache::new());
    let repo_a = PathBuf::from("/tmp/voice-repo-a");
    let repo_b = PathBuf::from("/tmp/voice-repo-b");
    let repo_c = PathBuf::from("/tmp/voice-repo-c");

    // 1. Seed initial git vocab for repo_a.
    let (done_a_tx, done_a_rx) = mpsc::channel();
    cache.schedule_git_refresh_with(
        VoiceTargetKind::Session,
        "s-1",
        Some(repo_a.clone()),
        move |dir| {
            let token = format!("tok-{}", dir.file_name().unwrap().to_string_lossy());
            done_a_tx.send(()).ok();
            vec![token]
        },
    );
    done_a_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("initial scan should complete");
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let snap = cache.snapshot(Some(VoiceTargetKind::Session), Some("s-1"));
        if snap.session_vocab.iter().any(|v| v == "tok-voice-repo-a") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for repo_a vocab"
        );
        thread::sleep(Duration::from_millis(5));
    }

    // 2. push_turn changing cwd to repo_b (as observe_prompt does) must invalidate
    //    git_refreshed_at and clear stale repo_a vocab so the subsequent schedule_git_refresh
    //    actually scans repo_b instead of skipping for 60s.
    cache.push_turn(
        VoiceTargetKind::Session,
        "s-1",
        "user",
        "switch repo",
        Some(repo_b.clone()),
    );
    let snap_after_push = cache.snapshot(Some(VoiceTargetKind::Session), Some("s-1"));
    assert!(
        !snap_after_push
            .session_vocab
            .iter()
            .any(|v| v == "tok-voice-repo-a"),
        "stale git vocab from repo_a must be cleared when cwd changes"
    );

    let (started_b_tx, started_b_rx) = mpsc::channel();
    let (release_b_tx, release_b_rx) = mpsc::channel();
    let release_b_rx = std::sync::Mutex::new(release_b_rx);
    let repo_b_check = repo_b.clone();
    cache.schedule_git_refresh_with(
        VoiceTargetKind::Session,
        "s-1",
        Some(repo_b.clone()),
        move |dir| {
            if dir == repo_b_check {
                started_b_tx.send(()).ok();
                release_b_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(2))
                    .ok();
            }
            vec![format!(
                "tok-{}",
                dir.file_name().unwrap().to_string_lossy()
            )]
        },
    );
    started_b_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("repo_b scan must start after push_turn cwd change");

    // 3. While repo_b scan is in flight, cwd changes to repo_c via replace_turns.
    //    The late repo_b completion must NOT poison cache with tok-voice-repo-b;
    //    instead the worker must discard it and scan repo_c.
    cache.replace_turns(
        VoiceTargetKind::Session,
        "s-1",
        &[("user".to_owned(), "moved to c".to_owned())],
        Some(repo_c.clone()),
    );
    release_b_tx.send(()).ok();

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let snap = cache.snapshot(Some(VoiceTargetKind::Session), Some("s-1"));
        if snap.session_vocab.iter().any(|v| v == "tok-voice-repo-c") {
            assert!(
                !snap.session_vocab.iter().any(|v| v == "tok-voice-repo-b"),
                "stale repo_b vocab must not overwrite repo_c: {:?}",
                snap.session_vocab
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for repo_c vocab"
        );
        thread::sleep(Duration::from_millis(5));
    }

    // 4. If a background scan panics, git_refreshing must be reset via Drop guard
    //    so subsequent refreshes are never permanently wedged.
    let (panic_started_tx, panic_started_rx) = mpsc::channel();
    let repo_d = PathBuf::from("/tmp/voice-repo-d");
    cache.schedule_git_refresh_with(
        VoiceTargetKind::Session,
        "s-1",
        Some(repo_d.clone()),
        move |_| {
            panic_started_tx.send(()).ok();
            panic!("simulated git collector failure");
        },
    );
    panic_started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("panicking scan should run");

    let (recovered_tx, recovered_rx) = mpsc::channel();
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut triggered = false;
    while Instant::now() < deadline {
        let tx = recovered_tx.clone();
        cache.schedule_git_refresh_with(
            VoiceTargetKind::Session,
            "s-1",
            Some(repo_d.clone()),
            move |_| {
                tx.send(()).ok();
                vec!["tok-recovered".to_owned()]
            },
        );
        if recovered_rx.recv_timeout(Duration::from_millis(20)).is_ok() {
            triggered = true;
            break;
        }
    }
    assert!(
        triggered,
        "git_refreshing must recover after collector panic"
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let snap = cache.snapshot(Some(VoiceTargetKind::Session), Some("s-1"));
        if snap.session_vocab.iter().any(|v| v == "tok-recovered") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for recovered vocab"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn merged_vocab_caps_at_40_filters_noise_and_keeps_static_prefix_before_session() {
    let dir = temp_dir("vocab-order");
    let mut store = VocabStore::load(Some(&dir));
    store
        .apply_patch(VoiceConfigPatch {
            add_pinned: Some("KrillApp".to_owned()),
            ..VoiceConfigPatch::default()
        })
        .unwrap();
    let now = now_unix_ms();
    let noisy: Vec<String> = (0..60)
        .map(|i| format!("DomainTerm{i:02}"))
        .chain(
            ["Read", "Task", "again", "작업", "보내라"]
                .into_iter()
                .map(str::to_owned),
        )
        .collect();
    store.record_tokens(&noisy, 5, now);

    let session_vocab = vec!["current_branch.rs".to_owned(), "hot_symbol".to_owned()];
    let merged = store.merged_vocab(&session_vocab, now);
    assert_eq!(merged.len(), vocab::MAX_SENT_VOCAB);
    assert_eq!(merged.first().map(String::as_str), Some("KrillApp"));
    assert!(
        merged
            .iter()
            .rev()
            .take(2)
            .any(|w| w == "current_branch.rs"),
        "session_vocab should sit at the tail to keep static prefix cacheable: {merged:?}"
    );
    for noise in ["Read", "Task", "again", "작업", "보내라"] {
        assert!(
            !merged.iter().any(|w| w.eq_ignore_ascii_case(noise)),
            "noise token {noise} must be filtered"
        );
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn bridge_streaming_start_feed_finish_and_cancel_roundtrip() {
    let dir = temp_dir("stream-roundtrip");
    let bridge_path = dir.join("bridge.json");
    let mock = MockPipito::start("stream-tok", |req| match req.path.as_str() {
        "/local/stream/start" => {
            let body: serde_json::Value = serde_json::from_str(&req.body).unwrap();
            assert_eq!(body["sample_rate"], 16_000);
            assert_eq!(body["app_category"], "code");
            (
                200,
                r#"{"ok":true,"stream_id":"s-mock-1","live":true}"#.to_owned(),
            )
        }
        "/local/stream/feed" => {
            assert_eq!(
                req.headers.get("x-stream-id").map(String::as_str),
                Some("s-mock-1")
            );
            assert_eq!(
                req.headers.get("content-type").map(String::as_str),
                Some("application/octet-stream")
            );
            (200, r#"{"ok":true}"#.to_owned())
        }
        "/local/stream/finish" => {
            assert_eq!(
                req.headers.get("x-stream-id").map(String::as_str),
                Some("s-mock-1")
            );
            (
                200,
                serde_json::json!({
                    "ok": true,
                    "silence": false,
                    "raw": "스트리밍 테스트",
                    "text": "스트리밍 테스트.",
                    "refined": true,
                    "refine_error": null,
                    "asr_ms": 62,
                    "refine_ms": 140
                })
                .to_string(),
            )
        }
        "/local/stream/cancel" => (200, r#"{"ok":true}"#.to_owned()),
        _ => (404, r#"{"ok":false}"#.to_owned()),
    });
    mock.write_bridge_file(&bridge_path);

    let svc = VoiceService::with_bridge_override(Some(&dir), Some(bridge_path));
    let (sid, live) = svc
        .stream_start(StreamStartInput {
            target_kind: Some(VoiceTargetKind::Session),
            target_id: Some("12"),
            target_cwd: None,
            refine_override: Some(true),
            target_lang: None,
            sample_rate: 16_000,
        })
        .unwrap();
    assert_eq!(sid, "s-mock-1");
    assert!(live);

    svc.stream_feed(&sid, &[1, 2, 3, 4]).unwrap();
    let res = svc.stream_finish(&sid, &[5, 6]).unwrap();
    assert_eq!(res.text, "스트리밍 테스트.");
    assert_eq!(res.asr_ms, 62);

    svc.stream_cancel("s-mock-1").unwrap();
    for _ in 0..40 {
        if mock
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.path == "/local/stream/cancel")
        {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        mock.requests
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.path == "/local/stream/cancel")
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn stream_id_and_bridge_token_reject_crlf_header_injection() {
    let dir = temp_dir("stream-crlf-injection");
    let bridge_path = dir.join("bridge.json");
    let mock = MockPipito::start("valid-tok", |_| (200, r#"{"ok":true}"#.to_owned()));
    mock.write_bridge_file(&bridge_path);

    let svc = VoiceService::with_bridge_override(Some(&dir), Some(bridge_path.clone()));
    let too_long = "a".repeat(129);
    let bad_ids = [
        "",
        "s1\r\nOrigin: evil",
        "s1\nInjected: 1",
        "s1\rInjected: 1",
        "s1 with space",
        "s1/slash",
        too_long.as_str(),
    ];
    for bad in bad_ids {
        assert_eq!(
            svc.stream_feed(bad, &[1, 2]).unwrap_err().kind(),
            io::ErrorKind::InvalidInput,
            "stream_feed must reject invalid stream_id: {bad:?}"
        );
        assert_eq!(
            svc.stream_finish(bad, &[3, 4]).unwrap_err().kind(),
            io::ErrorKind::InvalidInput,
            "stream_finish must reject invalid stream_id: {bad:?}"
        );
        assert_eq!(
            svc.stream_cancel(bad).unwrap_err().kind(),
            io::ErrorKind::InvalidInput,
            "stream_cancel must reject invalid stream_id: {bad:?}"
        );
        assert_eq!(
            svc.bridge.stream_feed(bad, &[1, 2]).unwrap_err().kind(),
            io::ErrorKind::InvalidInput,
            "bridge.stream_feed must reject invalid stream_id: {bad:?}"
        );
        assert_eq!(
            svc.bridge.stream_finish(bad, &[3, 4]).unwrap_err().kind(),
            io::ErrorKind::InvalidInput,
            "bridge.stream_finish must reject invalid stream_id: {bad:?}"
        );
        assert_eq!(
            svc.bridge.stream_cancel(bad).unwrap_err().kind(),
            io::ErrorKind::InvalidInput,
            "bridge.stream_cancel must reject invalid stream_id: {bad:?}"
        );
    }

    // Give any hypothetical background thread a brief moment and confirm ZERO requests reached Pipito.
    thread::sleep(Duration::from_millis(50));
    assert!(
        mock.requests.lock().unwrap().is_empty(),
        "invalid stream_ids must never send HTTP requests to Pipito"
    );

    // Bridge token containing CR/LF or control chars in bridge.json must be rejected cleanly.
    fs::write(
        &bridge_path,
        serde_json::json!({
            "version": 1,
            "pid": std::process::id(),
            "port": mock.port,
            "token": "tok\r\nOrigin: https://evil.example",
            "started_at_ms": 1,
        })
        .to_string(),
    )
    .unwrap();
    let err = svc.stream_feed("safe_id-1.0", &[1, 2]).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert!(
        mock.requests.lock().unwrap().is_empty(),
        "malformed bridge.token must never send HTTP requests to Pipito"
    );

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn cached_is_ready_fast_paths_missing_and_dead_pid_tracks_live_transitions_and_never_blocks() {
    let dir = temp_dir("cached-readiness");
    let bridge_path = dir.join("bridge.json");
    let svc = VoiceService::with_bridge_override(Some(&dir), Some(bridge_path.clone()));

    // 1. Missing bridge.json fast-paths immediately to false.
    let started = Instant::now();
    assert!(!svc.cached_is_ready());
    assert!(
        started.elapsed() < Duration::from_millis(50),
        "missing bridge.json must not block: {:?}",
        started.elapsed()
    );

    // 2. Stale bridge.json with dead PID fast-paths immediately to false without TCP connect.
    fs::write(
        &bridge_path,
        r#"{"version":1,"pid":999999,"port":1,"token":"stale-tok","started_at_ms":1}"#,
    )
    .unwrap();
    let started = Instant::now();
    assert!(!svc.cached_is_ready());
    assert!(
        started.elapsed() < Duration::from_millis(50),
        "dead PID bridge.json must not block: {:?}",
        started.elapsed()
    );

    // 3. Hanging local TCP server must NEVER block cached_is_ready() on an 800ms timeout.
    let hanging = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let hanging_port = hanging.local_addr().unwrap().port();
    fs::write(
        &bridge_path,
        serde_json::json!({
            "version": 1,
            "pid": std::process::id(),
            "port": hanging_port,
            "token": "hang-tok",
            "started_at_ms": 10,
        })
        .to_string(),
    )
    .unwrap();
    let started = Instant::now();
    assert!(!svc.cached_is_ready());
    assert!(
        started.elapsed() < Duration::from_millis(100),
        "cold cached_is_ready() must return without blocking on TCP: {:?}",
        started.elapsed()
    );
    drop(hanging);

    // Wait briefly for the background probe to finish before pointing at MockPipito.
    let wait_probe = Instant::now() + Duration::from_secs(2);
    while Instant::now() < wait_probe {
        let in_flight = svc.readiness.lock().unwrap().in_flight;
        if !in_flight {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    // 4. MockPipito in Loading state (engine_ready: false) keeps cached_is_ready() false.
    let mock_loading = MockPipito::start("tok-load", |_| {
        (
            200,
            r#"{"ok":true,"version":1,"app_version":"1.5.0","engine_ready":false,"engine_error":null,"refine_available":true}"#
                .to_owned(),
        )
    });
    mock_loading.write_bridge_file(&bridge_path);
    let st = svc.status();
    assert_eq!(st.status, VoiceConnectionStatus::Loading);
    assert!(!st.available);
    assert!(!svc.cached_is_ready());
    drop(mock_loading);

    // 5. MockPipito in Ready state transitions cached_is_ready() from false -> true asynchronously.
    let mock_ready = MockPipito::start("tok-ready-cache", |_| {
        (
            200,
            r#"{"ok":true,"version":1,"app_version":"1.5.0","engine_ready":true,"engine_error":null,"refine_available":true}"#
                .to_owned(),
        )
    });
    mock_ready.write_bridge_file(&bridge_path);
    // Cold call for the new fingerprint starts async probe and returns false without blocking.
    assert!(!svc.cached_is_ready());
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if svc.cached_is_ready() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        svc.cached_is_ready(),
        "cached_is_ready() must flip to true once background probe sees Ready"
    );

    // 6. Deleting bridge.json immediately drops cached_is_ready() to false without waiting for TTL.
    fs::remove_file(&bridge_path).unwrap();
    assert!(!svc.cached_is_ready());

    // 7. status() warms cache directly; dropping mock + ConnectionRefused on transcribe invalidates it.
    mock_ready.write_bridge_file(&bridge_path);
    let st = svc.status();
    assert_eq!(st.status, VoiceConnectionStatus::Ready);
    assert!(st.available);
    assert!(svc.cached_is_ready());

    drop(mock_ready);
    let err = svc
        .transcribe(TranscribeInput {
            audio_wav: b"RIFF0000WAVE".to_vec(),
            audio_wav_b64: None,
            target_kind: None,
            target_id: None,
            refine_override: None,
            target_lang: None,
            upload_id: None,
            chunk_index: 0,
            total_chunks: 1,
        })
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::NotConnected);
    assert_eq!(err.to_string(), "Pipito is not running");
    assert!(
        !svc.cached_is_ready(),
        "ConnectionRefused during transcribe must invalidate readiness cache immediately"
    );

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn map_connect_error_maps_refused_and_timeout_to_not_running_only() {
    let refused = super::bridge::map_connect_error(io::Error::new(
        io::ErrorKind::ConnectionRefused,
        "connection refused",
    ));
    assert_eq!(refused.kind(), io::ErrorKind::NotConnected);
    assert_eq!(refused.to_string(), "Pipito is not running");

    let timed_out = super::bridge::map_connect_error(io::Error::new(
        io::ErrorKind::TimedOut,
        "connect timed out",
    ));
    assert_eq!(timed_out.kind(), io::ErrorKind::NotConnected);
    assert_eq!(timed_out.to_string(), "Pipito is not running");

    let other = super::bridge::map_connect_error(io::Error::new(
        io::ErrorKind::PermissionDenied,
        "access denied",
    ));
    assert_eq!(other.kind(), io::ErrorKind::PermissionDenied);
}

#[test]
fn bridge_discovery_cache_hit_and_invalidation_retry() {
    let dir = temp_dir("discovery-cache");
    let bridge_path = dir.join("bridge.json");

    let mock1 = MockPipito::start("tok-1", |req| match req.path.as_str() {
        "/local/stream/start" => (
            200,
            r#"{"ok":true,"stream_id":"s-cache-1","live":true}"#.to_owned(),
        ),
        "/local/stream/feed" => (200, r#"{"ok":true}"#.to_owned()),
        _ => (404, r#"{"ok":false}"#.to_owned()),
    });
    mock1.write_bridge_file(&bridge_path);

    let bridge = BridgeClient::new(Some(bridge_path.clone()));
    let resp = bridge
        .stream_start(&StreamStartPayload {
            sample_rate: 16_000,
            refine: false,
            mode: "refine",
            target_lang: None,
            vocab: &[],
            surrounding: "",
            app: "Krill",
            app_category: "code",
        })
        .unwrap();
    assert_eq!(resp.stream_id, "s-cache-1");

    // Delete bridge.json: within 5s TTL, stream_feed still succeeds from in-memory cache (0 disk reads).
    fs::remove_file(&bridge_path).unwrap();
    bridge.stream_feed("s-cache-1", &[1, 2, 3, 4]).unwrap();
    assert!(
        mock1
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.path == "/local/stream/feed"),
        "cached discovery must hit mock1 without reading disk"
    );

    // Drop mock1 and write mock2 -> ConnectionRefused invalidates cache, reloads mock2, retries once.
    drop(mock1);
    let mock2 = MockPipito::start("tok-2", |req| match req.path.as_str() {
        "/local/stream/feed" => (200, r#"{"ok":true}"#.to_owned()),
        _ => (404, r#"{"ok":false}"#.to_owned()),
    });
    mock2.write_bridge_file(&bridge_path);
    bridge.stream_feed("s-cache-1", &[5, 6]).unwrap();
    assert_eq!(
        mock2
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.path == "/local/stream/feed")
            .count(),
        1,
        "after NotConnected, bridge must reload mock2 and retry stream_feed once"
    );

    // Seed stale token on live mock3 port -> 401 invalidates cache, reloads valid token, retries once.
    let mock3 = MockPipito::start("tok-3-valid", |req| match req.path.as_str() {
        "/local/stream/feed" => (200, r#"{"ok":true}"#.to_owned()),
        _ => (404, r#"{"ok":false}"#.to_owned()),
    });
    fs::write(
        &bridge_path,
        serde_json::json!({
            "version": 1,
            "pid": std::process::id(),
            "port": mock3.port,
            "token": "tok-3-stale",
            "started_at_ms": 1,
        })
        .to_string(),
    )
    .unwrap();
    // Warm cache with stale token via live_discovery().
    assert!(bridge.live_discovery().is_some());
    // Replace bridge.json with the valid token while stale token sits in memory cache.
    mock3.write_bridge_file(&bridge_path);
    bridge.stream_feed("s-cache-1", &[7, 8]).unwrap();
    assert_eq!(
        mock3
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.path == "/local/stream/feed")
            .count(),
        2,
        "401 with cached stale token must invalidate cache, reload token, and retry once"
    );

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn stream_pipe_async_ordered_feed_tail_merge_error_cancel_and_cap() {
    let dir = temp_dir("stream-pipe");
    let bridge_path = dir.join("bridge.json");
    let received_feed = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let received_finish = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let feed_delay_once = Arc::new(AtomicBool::new(true));
    let fail_feed = Arc::new(AtomicBool::new(false));
    let rf = Arc::clone(&received_feed);
    let rfin = Arc::clone(&received_finish);
    let fd = Arc::clone(&feed_delay_once);
    let ff = Arc::clone(&fail_feed);

    let mock = MockPipito::start("pipe-tok", move |req| match req.path.as_str() {
        "/local/stream/start" => (
            200,
            r#"{"ok":true,"stream_id":"s-pipe-1","live":true}"#.to_owned(),
        ),
        "/local/stream/feed" => {
            if ff.load(Ordering::Acquire) {
                return (404, r#"{"ok":false,"error":"expired"}"#.to_owned());
            }
            if fd.swap(false, Ordering::AcqRel) {
                thread::sleep(Duration::from_millis(120));
            }
            rf.lock().unwrap().push(req.body.as_bytes().to_vec());
            (200, r#"{"ok":true}"#.to_owned())
        }
        "/local/stream/finish" => {
            rfin.lock().unwrap().push(req.body.as_bytes().to_vec());
            (
                200,
                r#"{"ok":true,"silence":false,"raw":"ok","text":"ok","refined":false,"asr_ms":10,"refine_ms":0}"#
                    .to_owned(),
            )
        }
        "/local/stream/cancel" => (200, r#"{"ok":true}"#.to_owned()),
        _ => (404, r#"{"ok":false}"#.to_owned()),
    });
    mock.write_bridge_file(&bridge_path);

    let svc = VoiceService::with_bridge_override(Some(&dir), Some(bridge_path));
    let (sid, _) = svc
        .stream_start(StreamStartInput {
            target_kind: Some(VoiceTargetKind::Session),
            target_id: Some("1"),
            target_cwd: None,
            refine_override: Some(false),
            target_lang: None,
            sample_rate: 16_000,
        })
        .unwrap();

    // Feed 1 starts async (slow 120ms); Feeds 2 & 3 enqueue and return immediately without blocking.
    let started = Instant::now();
    svc.stream_feed(&sid, b"AA").unwrap();
    svc.stream_feed(&sid, b"BB").unwrap();
    svc.stream_feed(&sid, b"CC").unwrap();
    assert!(
        started.elapsed() < Duration::from_millis(50),
        "async stream_feed must return immediately, took {:?}",
        started.elapsed()
    );
    // Finish waits only for in-flight Feed 1 and merges queued Feeds 2 & 3 with tail in FIFO order.
    let res = svc.stream_finish(&sid, b"DD").unwrap();
    assert_eq!(res.text, "ok");

    let mut reconstructed = Vec::new();
    for part in received_feed.lock().unwrap().iter() {
        reconstructed.extend_from_slice(part);
    }
    let fin = received_finish.lock().unwrap();
    assert_eq!(fin.len(), 1, "exactly one stream_finish request expected");
    reconstructed.extend_from_slice(&fin[0]);
    assert_eq!(
        reconstructed, b"AABBCCDD",
        "async feed + merged tail must preserve exact FIFO bytes"
    );

    // Background feed error propagates to stream_finish without invoking /local/stream/finish.
    fail_feed.store(true, Ordering::Release);
    let (sid_err, _) = svc
        .stream_start(StreamStartInput {
            target_kind: Some(VoiceTargetKind::Session),
            target_id: Some("1"),
            target_cwd: None,
            refine_override: Some(false),
            target_lang: None,
            sample_rate: 16_000,
        })
        .unwrap();
    svc.stream_feed(&sid_err, b"XX").unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Err(err) = svc.stream_feed(&sid_err, b"YY") {
            assert_eq!(err.kind(), io::ErrorKind::NotFound);
            break;
        }
        assert!(Instant::now() < deadline, "feed error must propagate");
        thread::sleep(Duration::from_millis(10));
    }
    let fin_before = fin.len();
    drop(fin);
    let finish_err = svc.stream_finish(&sid_err, b"ZZ").unwrap_err();
    assert_eq!(finish_err.kind(), io::ErrorKind::NotFound);
    assert_eq!(
        received_finish.lock().unwrap().len(),
        fin_before,
        "stream_finish must not call bridge after feed failure"
    );

    // Cancel drops queued data immediately and removes pipe.
    let (sid_cancel, _) = svc
        .stream_start(StreamStartInput {
            target_kind: Some(VoiceTargetKind::Session),
            target_id: Some("1"),
            target_cwd: None,
            refine_override: Some(false),
            target_lang: None,
            sample_rate: 16_000,
        })
        .unwrap();
    svc.stream_cancel(&sid_cancel).unwrap();
    assert!(!svc.streams.lock().unwrap().contains_key(&sid_cancel));

    // Pending byte cap (2 MiB) returns WouldBlock cleanly.
    let pipe = StreamPipe::new();
    let big = vec![1u8; MAX_STREAM_PENDING_BYTES];
    pipe.enqueue(&big).unwrap();
    let err = pipe.enqueue(&[2u8]).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::WouldBlock);

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn voice_service_drop_cancels_active_stream_worker_immediately() {
    let dir = temp_dir("drop-cancels-worker");
    let bridge_path = dir.join("bridge.json");
    let mock = MockPipito::start("drop-tok", |req| match req.path.as_str() {
        "/local/stream/start" => (
            200,
            r#"{"ok":true,"stream_id":"s-drop-1","live":true}"#.to_owned(),
        ),
        _ => (404, r#"{"ok":false}"#.to_owned()),
    });
    mock.write_bridge_file(&bridge_path);

    let svc = VoiceService::with_bridge_override(Some(&dir), Some(bridge_path));
    let (sid, _) = svc
        .stream_start(StreamStartInput {
            target_kind: Some(VoiceTargetKind::Session),
            target_id: Some("1"),
            target_cwd: None,
            refine_override: Some(false),
            target_lang: None,
            sample_rate: 16_000,
        })
        .unwrap();

    let pipe = Arc::clone(svc.streams.lock().unwrap().get(&sid).unwrap());
    // Worker holds one Arc, svc.streams holds one Arc, and this test holds one Arc.
    assert!(Arc::strong_count(&pipe) >= 3);

    let started = Instant::now();
    drop(svc);
    let deadline = Instant::now() + Duration::from_millis(500);
    while Arc::strong_count(&pipe) > 1 {
        assert!(
            Instant::now() < deadline,
            "krill-voice-feed worker did not exit promptly on VoiceService drop (elapsed {:?}, strong_count={})",
            started.elapsed(),
            Arc::strong_count(&pipe)
        );
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        pipe.state.lock().unwrap().cancelled,
        "dropped VoiceService must mark active StreamPipe cancelled"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn dead_pid_invalidates_discovery_cache_in_health_transcribe_and_stream_start() {
    let dir = temp_dir("dead-pid-cache-invalidate");
    let bridge_path = dir.join("bridge.json");
    let bridge = BridgeClient::new(Some(bridge_path.clone()));

    let write_dead = || {
        fs::write(
            &bridge_path,
            serde_json::json!({
                "version": 1,
                "pid": 999_999_u32,
                "port": 1,
                "token": "dead-tok",
                "started_at_ms": 1,
            })
            .to_string(),
        )
        .unwrap();
    };
    let seed_live = || {
        fs::write(
            &bridge_path,
            serde_json::json!({
                "version": 1,
                "pid": std::process::id(),
                "port": 1,
                "token": "live-tok",
                "started_at_ms": 2,
            })
            .to_string(),
        )
        .unwrap();
        assert!(bridge.live_discovery().is_some());
        assert!(bridge.has_cached_discovery());
    };

    // 1. health()
    seed_live();
    write_dead();
    let probe = bridge.health();
    assert_eq!(probe.status, VoiceConnectionStatus::NotRunning);
    assert!(
        !bridge.has_cached_discovery(),
        "health() must invalidate discovery cache on dead PID"
    );

    // 2. transcribe()
    seed_live();
    write_dead();
    let err = bridge
        .transcribe(&TranscribePayload {
            audio_wav_b64: "UklGRg==",
            refine: false,
            mode: "refine",
            target_lang: None,
            vocab: &[],
            surrounding: "",
            app: "Krill",
            app_category: "code",
        })
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::NotConnected);
    assert!(
        !bridge.has_cached_discovery(),
        "transcribe() must invalidate discovery cache on dead PID"
    );

    // 3. stream_start()
    seed_live();
    write_dead();
    let err = bridge
        .stream_start(&StreamStartPayload {
            sample_rate: 16_000,
            refine: false,
            mode: "refine",
            target_lang: None,
            vocab: &[],
            surrounding: "",
            app: "Krill",
            app_category: "code",
        })
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::NotConnected);
    assert!(
        !bridge.has_cached_discovery(),
        "stream_start() must invalidate discovery cache on dead PID"
    );

    fs::remove_dir_all(&dir).ok();
}
