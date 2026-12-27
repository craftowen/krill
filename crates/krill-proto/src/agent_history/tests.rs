use super::*;
use crate::control::{Reply, Request};
use crate::screen::Msg;

#[test]
fn history_payload_fixtures_and_control_roundtrips() {
    let cases = [
        (Action::Scan, vec![0]),
        (
            Action::Resume(Entry {
                agent: Agent::Codex,
                id: "id".into(),
                cwd: "/w".into(),
                modified: 7,
            }),
            vec![1, 1, 2, b'i', b'd', 2, b'/', b'w', 7],
        ),
    ];
    for (action, fixture) in cases {
        assert_eq!(postcard::to_allocvec(&action).unwrap(), fixture);
        assert_eq!(postcard::from_bytes::<Action>(&fixture).unwrap(), action);
        let req = Request::AgentHistory(action);
        let bytes = req.encode().unwrap();
        let (kind, body) = crate::ipc::read_frame(&mut &bytes[..]).unwrap().unwrap();
        assert_eq!(Request::decode(kind, &body).unwrap(), req);
        // 바깥 enum 변형 번호와 무관한 고정 payload.
        assert_eq!(body.get(1..).unwrap(), fixture);
    }
    let snapshot = Snapshot {
        entries: vec![],
        truncated: false,
        skipped: true,
    };
    for (response, fixture) in [
        (Response::Scanned(snapshot), vec![0, 0, 0, 1]),
        (
            Response::Resumed {
                session: crate::SessionId(7),
            },
            vec![1, 7],
        ),
    ] {
        assert_eq!(postcard::to_allocvec(&response).unwrap(), fixture);
        assert_eq!(
            postcard::from_bytes::<Response>(&fixture).unwrap(),
            response
        );
        let reply = Reply::AgentHistory(response);
        let bytes = reply.encode().unwrap();
        let (kind, body) = crate::ipc::read_frame(&mut &bytes[..]).unwrap().unwrap();
        assert_eq!(Reply::decode(kind, &body).unwrap(), reply);
        assert_eq!(body.get(1..).unwrap(), fixture);
    }
}

#[test]
fn history_decode_rejects_oversized_metadata_before_allocating() {
    let entry = Entry {
        agent: Agent::Claude,
        id: "x".repeat(MAX_TEXT + 1),
        cwd: "/w".into(),
        modified: 0,
    };
    assert!(postcard::from_bytes::<Entry>(&postcard::to_allocvec(&entry).unwrap()).is_err());
    let entry = Entry {
        id: "id".into(),
        ..entry
    };
    let data = Snapshot {
        entries: vec![entry; MAX_ENTRIES + 1],
        truncated: true,
        skipped: false,
    };
    assert!(postcard::from_bytes::<Snapshot>(&postcard::to_allocvec(&data).unwrap()).is_err());

    let oversized_query = SearchQuery {
        query: "q".repeat(MAX_TEXT + 1),
        ..SearchQuery::default()
    };
    assert!(
        postcard::from_bytes::<SearchQuery>(&postcard::to_allocvec(&oversized_query).unwrap())
            .is_err()
    );
    let oversized_paths = SearchQuery {
        paths: vec!["/w".into(); MAX_FILTER_ITEMS + 1],
        ..SearchQuery::default()
    };
    assert!(
        postcard::from_bytes::<SearchQuery>(&postcard::to_allocvec(&oversized_paths).unwrap())
            .is_err()
    );
}

#[test]
fn vault_search_and_resume_roundtrip_and_agent_parsing() {
    for (input, expected, cmd) in [
        ("claude", VaultAgent::Claude, "claude --resume s1"),
        ("CODEX", VaultAgent::Codex, "codex resume s1"),
        ("agy", VaultAgent::Agy, "agy --conversation s1"),
        ("antigravity", VaultAgent::Agy, "agy --conversation s1"),
        ("opencode", VaultAgent::OpenCode, "opencode --session s1"),
        ("pi", VaultAgent::Pi, "pi --session s1"),
        ("PI", VaultAgent::Pi, "pi --session s1"),
    ] {
        let parsed = VaultAgent::parse(input).unwrap();
        assert_eq!(parsed, expected);
        assert_eq!(parsed.resume_command("s1"), cmd);
    }
    assert!(VaultAgent::parse("unknown").is_none());

    let query = Action::Search(SearchQuery {
        query: "panic".into(),
        agents: vec![VaultAgent::Claude, VaultAgent::Agy],
        paths: vec!["/tmp/work".into()],
        limit: 20,
    });
    let req = Request::AgentHistory(query);
    let bytes = req.encode().unwrap();
    let (kind, body) = crate::ipc::read_frame(&mut &bytes[..]).unwrap().unwrap();
    assert_eq!(Request::decode(kind, &body).unwrap(), req);

    let hit = VaultHit {
        agent: VaultAgent::OpenCode,
        id: "ses_123".into(),
        cwd: "/tmp/work".into(),
        modified: 42,
        title: "Fix panic".into(),
        summary: "Resolved issue".into(),
        snippet: "no panic in krill-holder".into(),
        role: "assistant".into(),
        score: 120,
    };
    let resume = Action::ResumeVault(hit.target());
    let req = Request::AgentHistory(resume);
    let bytes = req.encode().unwrap();
    let (kind, body) = crate::ipc::read_frame(&mut &bytes[..]).unwrap().unwrap();
    assert_eq!(Request::decode(kind, &body).unwrap(), req);

    let searched = Response::Searched(SearchSnapshot {
        hits: vec![hit],
        truncated: false,
        skipped: false,
    });
    let reply = Reply::AgentHistory(searched);
    let bytes = reply.encode().unwrap();
    let (kind, body) = crate::ipc::read_frame(&mut &bytes[..]).unwrap().unwrap();
    assert_eq!(Reply::decode(kind, &body).unwrap(), reply);

    let poll_req = Request::AgentHistory(Action::ChatPoll {
        session: crate::SessionId(42),
        offset: 1024,
    });
    let bytes = poll_req.encode().unwrap();
    let (kind, body) = crate::ipc::read_frame(&mut &bytes[..]).unwrap().unwrap();
    assert_eq!(Request::decode(kind, &body).unwrap(), poll_req);

    let poll_resp = Reply::AgentHistory(Response::ChatPolled(ChatPollSnapshot {
        agent: "claude".into(),
        session_id: "sid-42".into(),
        transcript_path: "/tmp/sid-42.jsonl".into(),
        next_offset: 2048,
        reset: false,
        bound: true,
        items: vec![ChatItem {
            kind: ChatItemKind::Question,
            text: "Choose mode".into(),
            title: "Mode".into(),
            tool_name: "AskUserQuestion".into(),
            tool_id: "toolu_1".into(),
            file_path: String::new(),
            is_error: false,
            multi_select: false,
            options: vec![ChatQuestionOption {
                label: "Fast".into(),
                description: "Low latency".into(),
            }],
            at: String::new(),
            translated_text: None,
        }],
        context_usage: Some(ContextUsageSnapshot {
            input_tokens: 1_200,
            cache_creation_input_tokens: 4_800,
            cache_read_input_tokens: 78_000,
            output_tokens: 450,
            context_window_tokens: 200_000,
            model: "claude-sonnet-4-5".into(),
            captured_at_ms: 1_760_000_000_000,
        }),
    }));
    let bytes = poll_resp.encode().unwrap();
    let (kind, body) = crate::ipc::read_frame(&mut &bytes[..]).unwrap().unwrap();
    assert_eq!(Reply::decode(kind, &body).unwrap(), poll_resp);

    // Legacy postcard payload without trailing `context_usage` still decodes cleanly.
    let legacy_resp = Reply::AgentHistory(Response::ChatPolled(ChatPollSnapshot {
        agent: "claude".into(),
        session_id: "sid-legacy".into(),
        transcript_path: "/tmp/sid-legacy.jsonl".into(),
        next_offset: 128,
        reset: false,
        bound: true,
        items: vec![],
        context_usage: None,
    }));
    let legacy_bytes = legacy_resp.encode().unwrap();
    let (legacy_kind, legacy_body) = crate::ipc::read_frame(&mut &legacy_bytes[..])
        .unwrap()
        .unwrap();
    let truncated_legacy = &legacy_body[..legacy_body.len() - 1];
    assert_eq!(
        Reply::decode(legacy_kind, truncated_legacy).unwrap(),
        legacy_resp
    );

    // Fork / Rewind control requests and replies roundtrip cleanly.
    for req in [
        Request::ForkChatSession {
            session: crate::SessionId(9),
            turn_index: 2,
            message_id: Some("msg-uuid-2".into()),
        },
        Request::RewindChatSession {
            session: crate::SessionId(9),
            turn_index: 1,
            message_id: None,
        },
    ] {
        let encoded = req.encode().unwrap();
        let (k, b) = crate::ipc::read_frame(&mut &encoded[..]).unwrap().unwrap();
        assert_eq!(Request::decode(k, &b).unwrap(), req);
    }
    for rep in [
        Reply::ChatSessionForked {
            session: crate::SessionId(10),
            forked_conversation_id: "11111111-2222-4333-8444-555555555555".into(),
        },
        Reply::ChatSessionRewound {
            session: crate::SessionId(9),
            retained_turns: 2,
        },
    ] {
        let encoded = rep.encode().unwrap();
        let (k, b) = crate::ipc::read_frame(&mut &encoded[..]).unwrap().unwrap();
        assert_eq!(Reply::decode(k, &b).unwrap(), rep);
    }

    // ContextUsageSnapshot Orca formula verification.
    let usage = ContextUsageSnapshot {
        input_tokens: 1_200,
        cache_creation_input_tokens: 4_800,
        cache_read_input_tokens: 78_000,
        output_tokens: 9_999,
        context_window_tokens: 200_000,
        model: "claude-sonnet-4-5".into(),
        captured_at_ms: 1_760_000_000_000,
    };
    assert_eq!(usage.used_tokens(), 84_000);
    assert_eq!(usage.percent(), Some(42));
    assert!(usage.has_usage());
    assert_eq!(
        ContextUsageSnapshot {
            context_window_tokens: 0,
            ..usage
        }
        .percent(),
        None
    );

    // 모바일 전용 시각은 postcard 와이어에 실리지 않는다(버전이 다른 앱·데몬 호환).
    let item = ChatItem {
        kind: ChatItemKind::User,
        text: "hi".into(),
        ..ChatItem::default()
    };
    let timed = ChatItem {
        at: "2026-10-24T03:48:10.000Z".into(),
        ..item.clone()
    };
    assert_eq!(
        postcard::to_allocvec(&timed).unwrap(),
        postcard::to_allocvec(&item).unwrap()
    );
}

#[test]
fn chat_item_translated_text_wire_and_json_compat() {
    let untranslated = ChatItem {
        kind: ChatItemKind::Reasoning,
        text: "Inspecting layout".into(),
        ..ChatItem::default()
    };
    let translated = ChatItem {
        kind: ChatItemKind::Reasoning,
        text: "Inspecting layout".into(),
        translated_text: Some("레이아웃을 살펴보는 중".into()),
        ..ChatItem::default()
    };

    // JSON omits `translated_text` when None and preserves it when Some; legacy JSON without key decodes to None.
    let json_none = serde_json::to_string(&untranslated).unwrap();
    assert!(!json_none.contains("translated_text"), "{json_none}");
    assert_eq!(
        serde_json::from_str::<ChatItem>(&json_none).unwrap(),
        untranslated
    );
    let json_some = serde_json::to_string(&translated).unwrap();
    assert!(json_some.contains("translated_text"), "{json_some}");
    assert_eq!(
        serde_json::from_str::<ChatItem>(&json_some).unwrap(),
        translated
    );
    let legacy_json = r#"{"kind":"reasoning","text":"Checking logs"}"#;
    let parsed_legacy: ChatItem = serde_json::from_str(legacy_json).unwrap();
    assert_eq!(parsed_legacy.translated_text, None);

    // Oversized translated_text is rejected on JSON decode.
    let oversized_json = serde_json::json!({
        "kind": "reasoning",
        "text": "ok",
        "translated_text": "a".repeat(MAX_TRANSLATED_CHAT_TEXT + 1),
    })
    .to_string();
    assert!(serde_json::from_str::<ChatItem>(&oversized_json).is_err());

    // Postcard Reply::AgentHistory(Response::ChatPolled(_)) carries translations in optional trailer
    // while keeping frozen 9-field item layout for N-1 compatibility.
    let snap = ChatPollSnapshot {
        agent: "claude".into(),
        session_id: "sid-translate".into(),
        transcript_path: "/tmp/sid-translate.jsonl".into(),
        next_offset: 512,
        reset: false,
        bound: true,
        items: vec![
            ChatItem {
                kind: ChatItemKind::User,
                text: "hello".into(),
                ..ChatItem::default()
            },
            translated.clone(),
            untranslated.clone(),
        ],
        context_usage: None,
    };
    let reply = Reply::AgentHistory(Response::ChatPolled(snap.clone()));
    let encoded = reply.encode().unwrap();
    let (kind, body) = crate::ipc::read_frame(&mut encoded.as_slice())
        .unwrap()
        .unwrap();
    assert_eq!(Reply::decode(kind, &body).unwrap(), reply);

    // N-1 decoder (`postcard::from_bytes`, ignoring trailing bytes) decodes base items cleanly.
    let legacy_decoded: Reply = postcard::from_bytes(&body).unwrap();
    let Reply::AgentHistory(Response::ChatPolled(legacy_snap)) = legacy_decoded else {
        panic!("expected ChatPolled");
    };
    assert_eq!(legacy_snap.items.len(), 3);
    assert_eq!(legacy_snap.items[1].text, "Inspecting layout");
    assert_eq!(legacy_snap.items[1].translated_text, None);

    // Snapshot with all-None translated_text emits no trailer (bit-identical to frozen v0.5.28 layout).
    let no_trans_reply = Reply::AgentHistory(Response::ChatPolled(ChatPollSnapshot {
        items: vec![untranslated],
        ..snap
    }));
    let no_trans_encoded = no_trans_reply.encode().unwrap();
    let (nk, nb) = crate::ipc::read_frame(&mut no_trans_encoded.as_slice())
        .unwrap()
        .unwrap();
    assert_eq!(nb, postcard::to_stdvec(&no_trans_reply).unwrap());
    assert_eq!(Reply::decode(nk, &nb).unwrap(), no_trans_reply);
}

proptest::proptest! {
    #[test]
    fn arbitrary_history_payloads_never_panic(bytes in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..4096)) {
        postcard::from_bytes::<Action>(&bytes).ok();
        postcard::from_bytes::<Response>(&bytes).ok();
    }
}
