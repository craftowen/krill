use krill_proto::input::{Fate, Input, InputAck, InputId, InputResult};

use krill_proto::screen::{Op, Revision, Seq, encode_update};

use super::*;

mod navigation;
mod search_hit;
mod writer;

/// AS-27: 데몬이 없으면 디스크 콜드 읽기가 조용히 `None`이다(빈 화면 폴백 유지).
#[test]
fn load_cold_is_none_without_daemon() {
    let dir = std::env::temp_dir().join(format!("mk-pane-cold-{}", std::process::id()));
    let paths = krill_proto::daemon::Paths {
        socket: dir.join("krilld.sock"),
        holder: dir.join("krill-holder"),
        krilld: dir.join("krilld"),
    };
    assert!(load_cold(&paths, SessionId(1)).is_none());
}

fn row(text: &str) -> Vec<Cell> {
    text.chars()
        .map(|ch| Cell {
            ch,
            ..Cell::default()
        })
        .collect()
}

/// `out`에 쓴 프레임들을 꺼낸다.
fn sent(out: &mut Vec<u8>) -> Vec<(u8, Vec<u8>)> {
    let bytes = std::mem::take(out);
    let mut r = &bytes[..];
    std::iter::from_fn(|| ipc::read_frame(&mut r).unwrap()).collect()
}

fn feed(p: &mut Pane<Vec<u8>>, frame: &[u8]) -> Events {
    let (k, b) = ipc::read_frame(&mut &frame[..]).unwrap().unwrap();
    p.frame(k, &b).unwrap()
}

fn update(p: &mut Pane<Vec<u8>>, rev: u64, ops: Vec<Op>) -> Events {
    let frames = encode_update(Revision(rev), Seq(rev), ops).unwrap();
    frames.iter().map(|f| feed(p, f)).last().unwrap()
}

/// 3행 화면 스냅샷과 그 아래 줄 내용.
fn snapshot(lines: [&str; 3]) -> Vec<Op> {
    let mut ops = vec![Op::Reset { cols: 10, lines: 3 }];
    ops.extend((0u16..).zip(lines).map(|(line, t)| Op::Line {
        line,
        cells: row(t),
    }));
    ops
}

fn linked() -> Pane<Vec<u8>> {
    let mut p = Pane::default();
    assert!(
        p.link(SessionId(1), 9, Vec::new(), input::FEAT_INPUT, Now::get())
            .is_empty()
    );
    p
}

fn out(p: &mut Pane<Vec<u8>>) -> &mut Vec<u8> {
    p.out.as_mut().unwrap()
}

#[test]
fn updates_apply_bell_and_resync_once() {
    let mut p = linked();
    let ev = update(&mut p, 1, snapshot(["$", "", ""]));
    assert!(ev.redraw && !ev.bell);
    assert_eq!(p.shown().rows[0], row("$"));
    assert_eq!(p.known(SessionId(1)).unwrap().revision, Revision(1));
    assert_eq!(p.known(SessionId(2)), None);

    let ev = update(&mut p, 2, vec![Op::Bell, Op::Title("t".into())]);
    assert!(ev.bell && ev.redraw);
    assert_eq!(p.screen().title, "t");

    // 적용할 수 없는 델타 둘 → RESYNC는 한 번만.
    for rev in [3, 4] {
        let ev = update(&mut p, rev, vec![Op::Scroll(5)]);
        assert!(!ev.redraw);
    }
    let frames = sent(out(&mut p));
    assert_eq!(frames, vec![(kind::RESYNC, Vec::new())]);
    assert_eq!(p.known(SessionId(1)), None);
    // 스냅샷이 오면 다시 정상.
    assert!(update(&mut p, 5, snapshot(["a", "b", "c"])).redraw);
    assert!(update(&mut p, 6, vec![Op::Scroll(9)]).eq(&Events::default()));
    assert_eq!(sent(out(&mut p)).len(), 1);
}

#[test]
fn input_goes_through_journal_and_ack() {
    let mut p = Pane::default();
    // 붙기 전 입력은 보류했다가 붙으면 보낸다.
    assert_eq!(p.input(b"ls\r", Now::get()), None);
    let notices = p.link(SessionId(4), 1, Vec::new(), input::FEAT_INPUT, Now::get());
    assert!(notices.is_empty());
    let frames = sent(out(&mut p));
    let first = Input::decode(frames[0].0, &frames[0].1).unwrap();
    assert_eq!(first.bytes, b"ls\r");
    let ack = InputAck {
        id: first.id,
        result: InputResult::Applied,
    };
    let ev = feed(&mut p, &ack.encode().unwrap());
    assert_eq!(ev.notice, None);

    // ack 전에 끊기면 결과를 모른다고 알린다. 다른 세션에 붙으면 보류 입력은 버린다.
    p.input(b"rm x", Now::get());
    let n = p.unlink().unwrap();
    assert_eq!(n.fate, Fate::Uncertain);
    p.input(b"q", Now::get());
    let notices = p.link(SessionId(5), 1, Vec::new(), input::FEAT_INPUT, Now::get());
    assert_eq!(notices[0].fate, Fate::NewSession);
    assert!(sent(out(&mut p)).is_empty());

    // 세션이 끝나 쓰지 않은 입력.
    p.input(b"x", Now::get());
    let frames = sent(out(&mut p));
    let id = Input::decode(frames[0].0, &frames[0].1).unwrap().id;
    assert_eq!(id, InputId(3));
    let ack = InputAck {
        id,
        result: InputResult::Closed,
    };
    let ev = feed(&mut p, &ack.encode().unwrap());
    assert_eq!(ev.notice.unwrap().fate, Fate::SessionClosed);

    p.input(b"observer", Now::get());
    let denied = sent(out(&mut p));
    let id = Input::decode(denied[0].0, &denied[0].1).unwrap().id;
    let ev = feed(
        &mut p,
        &InputAck {
            id,
            result: InputResult::Denied,
        }
        .encode()
        .unwrap(),
    );
    let notice = ev.notice.unwrap();
    assert_eq!(notice.fate, Fate::Unsupported);
    assert_eq!(notice.bytes, b"observer");
}

#[test]
fn mouse_reports_are_not_held_during_account_switch_or_disconnect() {
    let now = Now::get();
    for failed in [false, true] {
        let mut p = linked();
        p.pause_account_input();
        if failed {
            p.resume_account_input(true, now);
        }
        for _ in 0..2_000 {
            assert!(p.report(b"\x1b[<35;19;42M").is_none());
        }
        assert!(sent(out(&mut p)).is_empty());
        assert_eq!(p.journal.held_bytes(), 0);
        p.input(b"held prompt\r", now);
        assert!(p.handoff_account(SessionId(2)).is_none());
        assert!(
            p.link(SessionId(2), 10, Vec::new(), input::FEAT_INPUT, now)
                .is_empty()
        );
        let frames = sent(out(&mut p));
        assert_eq!(frames.len(), 1);
        assert_eq!(
            Input::decode(frames[0].0, &frames[0].1).unwrap().bytes,
            b"held prompt\r"
        );
    }

    let mut p = linked();
    p.unlink();
    p.report(b"\x1b[<64;19;42M");
    assert!(
        p.link(SessionId(1), 9, Vec::new(), input::FEAT_INPUT, now)
            .is_empty()
    );
    assert!(sent(out(&mut p)).is_empty());
}

#[test]
fn live_mouse_reports_are_sent_without_lost_input_notices() {
    let mut p = linked();
    let report = b"\x1b[<35;19;42M";
    assert!(p.report(report).is_none());
    let frames = sent(out(&mut p));
    assert_eq!(frames.len(), 1);
    assert_eq!(
        Input::decode(frames[0].0, &frames[0].1).unwrap().bytes,
        report
    );
    assert!(p.unlink().is_none());
}

#[test]
fn account_handoff_holds_typing_for_the_selected_account_without_replaying_inflight_input() {
    let now = Now::get();
    let mut p = linked();
    p.input(b"already sent\r", now);
    sent(out(&mut p));
    p.pause_account_input();
    p.input(b"use new account\r", now);
    assert!(
        sent(out(&mut p)).is_empty(),
        "old credentials must not receive new prompts"
    );
    assert!(
        p.link(SessionId(1), 9, Vec::new(), input::FEAT_INPUT, now)
            .is_empty()
    );
    assert!(
        sent(out(&mut p)).is_empty(),
        "a reconnect must not release held prompts to the original account"
    );
    let uncertain = p.handoff_account(SessionId(2)).unwrap();
    assert_eq!(uncertain.fate, Fate::Uncertain);
    assert_eq!(uncertain.bytes, b"already sent\r");
    assert!(
        p.link(SessionId(2), 9, Vec::new(), input::FEAT_INPUT, now)
            .is_empty()
    );
    let frames = sent(out(&mut p));
    let bytes: Vec<_> = frames
        .iter()
        .filter(|(kind, _)| *kind == input::kind::INPUT)
        .flat_map(|(kind, body)| Input::decode(*kind, body).unwrap().bytes)
        .collect();
    assert_eq!(bytes, b"use new account\r");
    assert!(
        p.keep_account_input(),
        "hidden tabs retain their writer until input acknowledgement"
    );
    let last = frames
        .iter()
        .filter(|(kind, _)| *kind == input::kind::INPUT)
        .map(|(kind, body)| Input::decode(*kind, body).unwrap().id)
        .next_back()
        .unwrap();
    feed(
        &mut p,
        &InputAck {
            id: last,
            result: InputResult::Applied,
        }
        .encode()
        .unwrap(),
    );
    assert!(!p.keep_account_input());

    for failed in [false, true] {
        let mut p = linked();
        p.pause_account_input();
        p.input(b"held prompt\r", now);
        let notices = p.resume_account_input(failed, now);
        let frames = sent(out(&mut p));
        if failed {
            assert!(frames.is_empty());
            assert!(notices.is_empty());
            assert!(p.account_switching());
            assert_eq!(
                p.journal.held_bytes(),
                b"held prompt\r".len(),
                "retain complete input until retry rather than only a notice preview"
            );
            p.link(SessionId(1), 9, Vec::new(), input::FEAT_INPUT, now);
            assert!(
                sent(out(&mut p)).is_empty(),
                "failure stays paused on reconnect"
            );
            p.handoff_account(SessionId(2));
            p.link(SessionId(2), 10, Vec::new(), input::FEAT_INPUT, now);
            let frames = sent(out(&mut p));
            assert_eq!(
                Input::decode(frames[0].0, &frames[0].1).unwrap().bytes,
                b"held prompt\r"
            );
        } else {
            assert!(notices.is_empty());
            assert_eq!(
                Input::decode(frames[0].0, &frames[0].1).unwrap().bytes,
                b"held prompt\r"
            );
        }
    }
}

/// krilld 대신 히스토리 요청에 답한다: 핫 `hot`행(아래부터 "h0", "h1"…), 콜드 페이지는 `pages[i]`(위부터).
fn answer(p: &mut Pane<Vec<u8>>, hot: usize, pages: &[Vec<String>]) {
    for _ in 0..20 {
        let reqs = sent(out(p));
        if reqs.is_empty() {
            return;
        }
        for (k, b) in reqs {
            let r = HistoryRequest::decode(k, &b).unwrap();
            let all: Vec<Vec<Cell>> = match r.source {
                Source::Hot => (0..hot).rev().map(|i| row(&format!("h{i}"))).collect(),
                Source::Cold { page } => pages[page as usize].iter().map(|t| row(t)).collect(),
            };
            let end = all.len().saturating_sub(r.skip as usize);
            // 한 번에 최대 3행만 준다(프레임 맞춤으로 덜 오는 경우).
            let start = end.saturating_sub(usize::from(r.count).min(3));
            let reply = HistoryRows {
                req: r.req,
                total: u32::try_from(all.len()).unwrap(),
                pages: u32::try_from(pages.len()).unwrap(),
                skip: r.skip,
                rows: all[start..end].to_vec(),
            };
            feed(p, &reply.encode().unwrap());
        }
    }
    panic!("history requests did not settle");
}

fn texts(s: &Screen) -> Vec<String> {
    s.rows
        .iter()
        .map(|r| r.iter().map(|c| c.ch).collect())
        .collect()
}

#[test]
fn scroll_fetches_hot_then_cold_without_overlap() {
    let mut p = linked();
    update(&mut p, 1, snapshot(["s0", "s1", "s2"]));
    // 핫 4행(h3이 가장 오래됨). 최신 콜드 페이지는 핫 맨 위 두 줄과 겹친다.
    let pages = vec![
        vec!["c0".to_owned(), "c1".to_owned()],
        vec!["d0".into(), "d1".into(), "h3".into(), "h2".into()],
    ];
    assert!(!p.scroll(2)); // 아직 받은 행이 없다
    answer(&mut p, 4, &pages);
    assert_eq!(texts(&p.shown()), ["h1", "h0", "s0"]);
    assert!(!p.shown().cursor.visible);

    assert!(p.scroll(100));
    answer(&mut p, 4, &pages);
    // 다 받을 때까지 스크롤을 반복한다.
    for _ in 0..10 {
        p.scroll(100);
        answer(&mut p, 4, &pages);
    }
    // 맨 위: 콜드 0쪽 위, 그 아래 콜드 1쪽에서 겹침을 뺀 d0·d1, 그 아래 핫.
    assert_eq!(p.history.phase, Phase::Done);
    let all: Vec<String> = p
        .history
        .rows
        .iter()
        .rev()
        .map(|r| r.iter().map(|c| c.ch).collect())
        .collect();
    assert_eq!(all, ["c0", "c1", "d0", "d1", "h3", "h2", "h1", "h0"]);
    assert_eq!(texts(&p.shown()), ["c0", "c1", "d0"]);

    // 입력하면 바닥으로 돌아가고 받은 행을 버린다.
    p.input(b"x", Now::get());
    assert_eq!(texts(&p.shown()), ["s0", "s1", "s2"]);
    assert!(p.history.rows.is_empty());
    // 늦게 온 답은 버린다.
    let stale = HistoryRows {
        req: 1,
        total: 9,
        pages: 0,
        skip: 0,
        rows: vec![row("zz")],
    };
    feed(&mut p, &stale.encode().unwrap());
    assert!(p.history.rows.is_empty());
}

#[test]
fn scroll_down_after_async_history_overscroll_moves_visible_rows() {
    let mut p = linked();
    update(&mut p, 1, snapshot(["s0", "s1", "s2"]));
    // 응답 전에 실제 히스토리보다 훨씬 위로 스크롤한다.
    assert!(!p.scroll(10_000));
    answer(&mut p, 4, &[vec!["c0".into(), "c1".into()]]);
    assert_eq!(texts(&p.shown()), ["c0", "c1", "h3"]);

    // 첫 아래 방향 입력부터 화면이 한 행 이동해야 한다.
    assert!(p.scroll(-1));
    assert_eq!(texts(&p.shown()), ["c1", "h3", "h2"]);
    assert_eq!(p.scroll_offset(), 5);
    assert!(p.scroll(-5));
    assert_eq!(texts(&p.shown()), ["s0", "s1", "s2"]);
    assert_eq!(p.scroll_offset(), 0);
}

#[test]
fn overlap_rule() {
    let r = |t: &str| row(t);
    let hot = vec![r("h0"), r("h1"), r("h2")]; // 아래부터, h2가 맨 위
    // 아래부터: 겹친 h1·h2 뒤에 더 오래된 o0.
    assert_eq!(after_overlap(&[r("h1"), r("h2"), r("o0")], &hot), 2);
    // 겹침이 없으면 다 남긴다.
    assert_eq!(after_overlap(&[r("x"), r("y")], &hot), 0);
    assert_eq!(after_overlap(&[r("h2")], &[]), 0);
}

#[test]
fn bad_frames_disconnect() {
    let mut p = linked();
    assert!(p.frame(0x7f, &[]).is_err());
    assert!(p.frame(kind::UPDATE, &[0xff]).is_err());
    assert!(!p.is_closed());
    assert!(p.frame(kind::CLOSED, &[0]).unwrap().closed);
    assert!(p.is_closed());
    p.link(SessionId(2), 9, Vec::new(), input::FEAT_INPUT, Now::get());
    assert!(!p.is_closed());
}

/// MK-032: 콜드 화면은 읽기 전용이고, 받은 스크롤백 안에서 오르내려도(바닥에 와도) 행을 버리지 않는다.
#[test]
fn cold_view_is_read_only_and_keeps_scrollback() {
    let mut p: Pane<Vec<u8>> = Pane::default();
    let cold = Cold {
        screen: snapshot(["s0", "s1", "s2"]),
        history: vec![row("h0"), row("h1")],
    };
    p.show_cold(SessionId(4), cold).unwrap();
    assert!(p.is_cold() && !p.is_linked());
    assert_eq!(p.session(), Some(SessionId(4)));
    assert_eq!(texts(&p.shown()), ["s0", "s1", "s2"]);
    assert!(!p.shown().cursor.visible);
    assert_eq!(p.input(b"x", Now::get()), None);

    assert!(p.scroll(5));
    assert_eq!(texts(&p.shown()), ["h0", "h1", "s0"]);
    assert!(p.scroll(-5));
    assert_eq!(texts(&p.shown()), ["s0", "s1", "s2"]);
    assert!(p.scroll(1));
    assert_eq!(texts(&p.shown()), ["h1", "s0", "s1"]);

    let bad = Cold {
        screen: vec![Op::Scroll(1)],
        history: Vec::new(),
    };
    assert!(
        Pane::<Vec<u8>>::default()
            .show_cold(SessionId(4), bad)
            .is_err()
    );
}

#[test]
fn osc52_write_becomes_clipboard_event() {
    use krill_proto::clipboard::Clipboard;
    let mut p = linked();
    let f = Clipboard {
        text: "복사".to_owned(),
    }
    .encode()
    .unwrap();
    assert_eq!(feed(&mut p, &f).clipboard.as_deref(), Some("복사"));
}

/// OWE-873: 스크롤 위치·받아 둔 행 수 보고와 로컬 스크롤백 비우기.
#[test]
fn scroll_report_and_clear_scrollback() {
    let mut p = linked();
    assert_eq!((p.scroll_offset(), p.scrollback_len()), (0, 0));
    update(&mut p, 1, snapshot(["s0", "s1", "s2"]));
    let pages = vec![vec!["c0".to_owned(), "c1".to_owned()]];
    assert!(!p.scroll(2));
    answer(&mut p, 4, &pages);
    assert_eq!(p.scroll_offset(), 2);
    assert_eq!(p.scrollback_len(), 6);
    // 바닥으로 돌아가면 보고가 0이 되고 받아 둔 행을 버린다.
    assert!(p.scroll(-2));
    assert_eq!((p.scroll_offset(), p.scrollback_len()), (0, 0));

    // 다시 올린 뒤 지우기: 바닥으로 고정하고 받아 둔 행을 버린다.
    assert!(!p.scroll(1));
    answer(&mut p, 4, &pages);
    assert!(p.scroll_offset() > 0);
    p.clear_scrollback();
    assert_eq!((p.scroll_offset(), p.scrollback_len()), (0, 0));
    assert_eq!(texts(&p.shown()), ["s0", "s1", "s2"]);
    // 이미 바닥이면 화면을 건드리지 않는다.
    p.clear_scrollback();
    assert_eq!(texts(&p.shown()), ["s0", "s1", "s2"]);
}

/// OWE-873 / OWE-873b: 콜드 화면에서도 스크롤 위치를 보고하고, ⌘K 시 받아 둔 고정 행까지 비운다.
#[test]
fn cold_scroll_report_keeps_rows() {
    let mut p: Pane<Vec<u8>> = Pane::default();
    let cold = Cold {
        screen: snapshot(["s0", "s1", "s2"]),
        history: vec![row("h0"), row("h1")],
    };
    p.show_cold(SessionId(4), cold).unwrap();
    assert_eq!((p.scroll_offset(), p.scrollback_len()), (0, 2));
    assert!(p.scroll(1));
    assert_eq!((p.scroll_offset(), p.scrollback_len()), (1, 2));
    // ⌘K는 콜드 고정 행도 비우고 바닥으로 돌아간다.
    p.clear_scrollback();
    assert_eq!((p.scroll_offset(), p.scrollback_len()), (0, 0));
}

/// OWE-873b: `FEAT_CLEAR_SCROLLBACK`을 협상한 데몬에는 `Request::ClearScrollback`을 보내고,
/// 구버전 데몬에는 요청을 보내지 않고 로컬 히스토리(재개 `prior` 포함)만 비운다.
#[test]
fn clear_scrollback_sends_request_when_negotiated_and_falls_back_on_old_daemon() {
    // 1. 구버전 데몬(FEAT_CLEAR_SCROLLBACK 없음): 로컬 reset만 하고 제어 프레임을 보내지 않는다.
    let mut old_pane = Pane::<Vec<u8>>::default();
    old_pane
        .show_cold(
            SessionId(1),
            Cold {
                screen: snapshot(["cold-1", "", ""]),
                history: vec![row("cold-0")],
            },
        )
        .unwrap();
    old_pane.link(SessionId(2), 1, Vec::new(), input::FEAT_INPUT, Now::get());
    update(&mut old_pane, 1, snapshot(["s0", "s1", "s2"]));
    assert!(old_pane.scroll(1));
    assert_eq!(old_pane.shown().rows[0], row("cold-1"));
    out(&mut old_pane).clear();
    old_pane.clear_scrollback();
    assert_eq!(
        (old_pane.scroll_offset(), old_pane.scrollback_len()),
        (0, 0)
    );
    assert!(sent(out(&mut old_pane)).is_empty());

    // 2. 신버전 데몬(FEAT_CLEAR_SCROLLBACK 협상): Request::ClearScrollback을 보내고 ScrollbackCleared 답을 처리한다.
    let mut p = Pane::<Vec<u8>>::default();
    p.link(
        SessionId(7),
        1,
        Vec::new(),
        input::FEAT_INPUT | FEAT_CLEAR_SCROLLBACK,
        Now::get(),
    );
    update(&mut p, 1, snapshot(["s0", "s1", "s2"]));
    assert!(!p.scroll(2));
    answer(&mut p, 2, &[vec!["c0".to_owned(), "c1".to_owned()]]);
    assert_eq!(p.scroll_offset(), 2);
    assert_eq!(p.scrollback_len(), 4);

    p.clear_scrollback();
    assert_eq!((p.scroll_offset(), p.scrollback_len()), (0, 0));
    let frames = sent(out(&mut p));
    assert_eq!(frames.len(), 1);
    assert_eq!(
        Request::decode(frames[0].0, &frames[0].1).unwrap(),
        Request::ClearScrollback {
            session: SessionId(7)
        }
    );
    assert_eq!(
        feed(&mut p, &Reply::ScrollbackCleared.encode().unwrap()),
        Events::default()
    );

    // 지운 뒤 다시 위로 스크롤하면 데몬에 새로 묻고, 데몬이 빈 응답을 주면 지운 줄이 되살아나지 않는다.
    assert!(!p.scroll(2));
    answer(&mut p, 0, &[]);
    assert_eq!((p.scroll_offset(), p.scrollback_len()), (0, 0));
    assert_eq!(texts(&p.shown()), ["s0", "s1", "s2"]);
}

/// 보낸 역할 요청들(다른 프레임은 건너뛴다).
fn role_requests(bytes: &[u8]) -> Vec<roles::Request> {
    let mut r = bytes;
    let mut got = Vec::new();
    while let Some((k, b)) = ipc::read_frame(&mut r).unwrap() {
        if k == roles::kind::ROLE {
            got.push(roles::Request::decode(k, &b).unwrap());
        }
    }
    got
}

#[test]
fn fit_sends_resize_and_focus_once_per_size_and_on_relink() {
    use roles::Request::{Focus, Resize};
    let mut p = Pane::default();
    // 붙기 전에 잰 크기는 붙을 때 보낸다. 범위 밖은 데몬 한도로 자른다.
    assert!(p.fit(0, 5_000).is_none());
    assert_eq!(p.grid(), Some((1, MAX_LINES)));
    assert!(p.fit(120, 40).is_none());
    assert!(
        p.link(
            SessionId(1),
            1,
            Vec::new(),
            input::FEAT_INPUT | FEAT_ROLES,
            Now::get()
        )
        .is_empty()
    );
    let resize = Resize {
        cols: 120,
        rows: 40,
    };
    assert_eq!(role_requests(out(&mut p)), [resize, Focus]);
    // 같은 크기는 다시 보내지 않는다.
    out(&mut p).clear();
    assert!(p.fit(120, 40).is_none());
    assert!(out(&mut p).is_empty());
    // 보이는 동안 다른 클라이언트가 크기를 바꾸면 그대로 둔다. 칸이 다시 보이게 되면 한 번 되찾는다.
    update(
        &mut p,
        1,
        vec![Op::Reset {
            cols: 80,
            lines: 24,
        }],
    );
    assert!(p.fit(120, 40).is_none());
    assert!(out(&mut p).is_empty());
    p.show();
    assert!(p.fit(120, 40).is_none());
    assert_eq!(role_requests(out(&mut p)), [resize, Focus]);
    out(&mut p).clear();
    assert!(p.fit(120, 40).is_none());
    assert!(out(&mut p).is_empty());
    update(
        &mut p,
        2,
        vec![Op::Reset {
            cols: 120,
            lines: 40,
        }],
    );
    out(&mut p).clear();
    assert!(p.fit(120, 40).is_none());
    assert!(out(&mut p).is_empty());
    assert!(p.fit(90, 20).is_none());
    assert_eq!(
        role_requests(out(&mut p)),
        [Resize { cols: 90, rows: 20 }, Focus]
    );
    // 응답은 연결을 끊지 않는다.
    let ack = roles::Ack::Applied.encode().unwrap();
    let (k, b) = ipc::read_frame(&mut &ack[..]).unwrap().unwrap();
    assert_eq!(p.frame(k, &b).unwrap(), Events::default());
    // 다시 붙으면(새 연결) 같은 크기라도 다시 보낸다. FEAT_ROLES가 없으면 보내지 않는다.
    p.unlink();
    p.link(
        SessionId(1),
        1,
        Vec::new(),
        input::FEAT_INPUT | FEAT_ROLES,
        Now::get(),
    );
    assert_eq!(
        role_requests(out(&mut p)),
        [Resize { cols: 90, rows: 20 }, Focus]
    );
    p.link(SessionId(1), 1, Vec::new(), input::FEAT_INPUT, Now::get());
    assert!(p.fit(70, 10).is_none());
    assert!(role_requests(out(&mut p)).is_empty());
}

/// 두 기기의 앱이 한 세션을 서로 다른 크기로 보고 있으면, 다시 그릴 때마다 크기를 뺏어 오지 않는다. 뺏으면 PTY 크기가
/// 0.1초마다 번갈아 바뀌고 에이전트가 화면을 다시 그려 칸이 위아래로 흔들린다.
#[test]
fn two_panes_on_one_session_do_not_take_the_size_from_each_other_on_repaint() {
    let grids = [(153, 54), (191, 49)];
    let mut panes = grids.map(|(cols, rows)| {
        let mut p = Pane::default();
        assert!(p.fit(cols, rows).is_none());
        p.link(
            SessionId(1),
            1,
            Vec::new(),
            input::FEAT_INPUT | FEAT_ROLES,
            Now::get(),
        );
        p.show();
        p
    });
    let mut pty = None;
    let mut changes = 0;
    for rev in 1..=20 {
        for p in &mut panes {
            for request in role_requests(&std::mem::take(out(p))) {
                if let roles::Request::Resize { cols, rows } = request
                    && pty != Some((cols, rows))
                {
                    pty = Some((cols, rows));
                    changes += 1;
                }
            }
        }
        let (cols, lines) = pty.unwrap();
        for (p, (grid_cols, grid_rows)) in panes.iter_mut().zip(grids) {
            update(p, rev, vec![Op::Reset { cols, lines }]);
            assert!(p.fit(grid_cols, grid_rows).is_none());
        }
    }
    // 붙을 때 둘 다 보내고, 처음 보인 칸이 한 번 되찾는다.
    assert!(
        changes <= 3,
        "PTY size changed {changes} times in 20 repaints"
    );
}

/// OWE-579: 쓰기가 실패하면 연결을 닫는다(읽는 쪽이 EOF를 받아 셸이 다시 붙는다). 열어 두면 krilld는 붙은 줄 알고 입력은
/// 영영 보류된다.
#[test]
fn write_failure_closes_the_connection() {
    let (a, b) = UnixStream::pair().unwrap();
    a.shutdown(std::net::Shutdown::Write).unwrap();
    let mut reader = a.try_clone().unwrap();
    reader
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let mut p = Pane::default();
    p.link(
        SessionId(1),
        9,
        Writer::spawn(a).unwrap(),
        input::FEAT_INPUT | FEAT_ROLES,
        Now::get(),
    );
    p.input(b"x", Now::get());
    assert_eq!(std::io::Read::read(&mut reader, &mut [0; 1]).unwrap(), 0);
    drop(b);
}

/// OWE-579: 큰 붙여넣기는 부른 쪽(UI 스레드)을 막지 않는다. krilld가 늦게 읽어도 순서대로 다 간다.
#[test]
fn large_paste_does_not_block_the_caller() {
    let (ours, mut theirs) = UnixStream::pair().unwrap();
    // 소켓 버퍼를 붙여넣기보다 훨씬 작게 둔다. 소켓 쓰기를 기다리는 구현은 krilld가 읽기 전에는
    // 끝나지 않아 쓰기 시한(WRITE_TIMEOUT)에 걸려 끊기고 아래 단언에서 실패한다.
    rustix::net::sockopt::set_socket_send_buffer_size(&ours, 16 << 10).unwrap();
    rustix::net::sockopt::set_socket_recv_buffer_size(&theirs, 16 << 10).unwrap();
    let writer = Writer::spawn(ours).unwrap();
    let queued = Arc::clone(&writer.bytes);
    let mut p = Pane::default();
    p.link(
        SessionId(1),
        9,
        writer,
        input::FEAT_INPUT | FEAT_ROLES,
        Now::get(),
    );
    let paste: Vec<u8> = (0..1 << 20).map(|i: u32| i.to_le_bytes()[1]).collect();
    assert!(p.input(&paste, Now::get()).is_none());
    assert!(p.is_linked());
    // 걸린 시간(부하에 따라 달라진다) 대신 상태로 본다. krilld가 아직 읽지 않았으니 붙여넣기 대부분이
    // 쓰기 큐에 남은 채 돌아와야 한다.
    let held = queued.load(Ordering::Relaxed);
    assert!(held > paste.len() / 2, "{held} bytes queued");
    std::thread::sleep(Duration::from_millis(300)); // 느린 krilld
    let mut got = Vec::new();
    while got.len() < paste.len() {
        let (k, body) = ipc::read_frame(&mut theirs).unwrap().unwrap();
        got.extend(Input::decode(k, &body).unwrap().bytes);
    }
    assert_eq!(got, paste);
}

#[test]
fn writer_rejects_pressure_without_blocking_and_releases_abandoned_budget() {
    use std::io::Read as _;

    let (ours, mut theirs) = UnixStream::pair().unwrap();
    rustix::net::sockopt::set_socket_send_buffer_size(&ours, 16 << 10).unwrap();
    rustix::net::sockopt::set_socket_recv_buffer_size(&theirs, 16 << 10).unwrap();
    theirs
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut writer = Writer::spawn(ours).unwrap();
    let chunk = vec![b'x'; 64 << 10];
    let mut accepted = 0;
    let start = std::time::Instant::now();
    let mut rejected = false;
    for _ in 0..256 {
        match writer.write(&chunk) {
            Ok(n) => accepted += n,
            Err(error) => {
                assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
                rejected = true;
                break;
            }
        }
        assert!(writer.bytes.load(Ordering::Relaxed) <= WRITE_QUEUE_BYTES);
    }
    assert!(
        rejected,
        "a peer that never reads must encounter a bounded queue"
    );
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "queue admission must not wait for socket writes"
    );
    assert_eq!(
        writer.write(b"after failure").unwrap_err().kind(),
        io::ErrorKind::BrokenPipe
    );
    let drain = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        theirs.read_to_end(&mut bytes).unwrap();
        assert!(bytes.iter().all(|&b| b == b'x'));
        assert!(bytes.len() < accepted, "the abandoned backlog must stop");
    });
    drain.join().unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while writer.bytes.load(Ordering::Relaxed) != 0 && std::time::Instant::now() < deadline {
        std::thread::yield_now();
    }
    assert_eq!(writer.bytes.load(Ordering::Relaxed), 0);
}

#[test]
fn oversized_paste_is_rejected_before_any_frame_is_queued() {
    let (ours, mut theirs) = UnixStream::pair().unwrap();
    let mut pane = Pane::default();
    pane.link(
        SessionId(1),
        9,
        Writer::spawn(ours).unwrap(),
        input::FEAT_INPUT,
        Now::get(),
    );
    let paste = vec![b'x'; input::IN_FLIGHT_MAX + 1];
    let notice = pane.input(&paste, Now::get()).unwrap();
    assert_eq!(notice.fate, input::Fate::Full);
    assert_eq!(notice.bytes, paste);
    assert!(pane.input(b"ok", Now::get()).is_none());
    theirs
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let (kind, body) = ipc::read_frame(&mut theirs).unwrap().unwrap();
    let actual = Input::decode(kind, &body).unwrap();
    assert_eq!(actual.bytes, b"ok");
    assert_eq!(actual.id, input::InputId(1));
}

#[test]
fn writer_frame_limit_releases_rejected_budget_and_latches_failure() {
    let (send, recv) = mpsc::sync_channel(1);
    let (socket, _peer) = UnixStream::pair().unwrap();
    let bytes = Arc::new(AtomicUsize::new(0));
    let mut writer = Writer {
        send,
        bytes: Arc::clone(&bytes),
        socket: Arc::new(socket),
        failed: false,
    };
    writer.write_all(b"x").unwrap();
    assert_eq!(
        writer.write(b"rejected").unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    assert_eq!(bytes.load(Ordering::Relaxed), 1);
    drop(recv);
    assert_eq!(bytes.load(Ordering::Relaxed), 0);
    assert_eq!(
        writer.write(b"disconnected").unwrap_err().kind(),
        io::ErrorKind::BrokenPipe
    );
    assert_eq!(bytes.load(Ordering::Relaxed), 0);
}

/// OWE-583: CLOSED 뒤 마지막 화면을 남기고 입력 소켓을 닫는다.
#[test]
fn closed_session_keeps_screen_and_drops_input() {
    let mut p = linked();
    update(
        &mut p,
        1,
        vec![
            Op::Reset { cols: 4, lines: 1 },
            Op::Title("finished".into()),
        ],
    );
    let before = p.shown();
    assert!(p.frame(kind::CLOSED, &[0]).unwrap().closed);
    assert!(!p.is_linked(), "finished session must detach");
    assert_eq!(p.shown().title, before.title);
    assert!(p.input(b"ignored", Now::get()).is_none());
    assert_eq!(p.journal.held_bytes(), 0);
    assert!(!p.shown().cursor.visible);
}

#[test]
fn search_requests_and_highlights_with_feat_search_check() {
    use crate::terminal::Highlight;
    use krill_proto::search::{
        Cursor, Direction, Hit, SearchRequest, SearchResult, Snapshot, Source as SearchSource,
    };

    let mut p = linked();
    update(&mut p, 1, snapshot(["alpha", "beta hit", "gamma"]));

    // FEAT_SEARCH 미협상 데몬에는 SEARCH 요청을 보내지 않는다.
    p.set_searchable(false);
    assert!(!p.is_searchable());
    assert!(!p.search("hit", Direction::Next));
    assert!(sent(out(&mut p)).is_empty());

    // FEAT_SEARCH가 협상되면 첫 검색은 after: None으로 보낸다.
    p.set_searchable(true);
    assert!(p.is_searchable());
    assert!(p.search("hit", Direction::Next));
    let frames = sent(out(&mut p));
    assert_eq!(frames.len(), 1);
    let req1 = SearchRequest::decode(frames[0].0, &frames[0].1).unwrap();
    assert_eq!(req1.query, "hit");
    assert_eq!(req1.direction, Direction::Next);
    assert_eq!(req1.after, None);

    // 화면(Screen) 일치 응답: 해당 행·열을 하이라이트한다.
    let snap = Snapshot {
        revision: Revision(1),
        seq: Seq(1),
        oldest: Seq(0),
        pages: 0,
    };
    let res1 = SearchResult {
        req: req1.req,
        snapshot: snap,
        total: 2,
        hit: Some(Hit {
            index: 1,
            source: SearchSource::Screen,
            row: 1,
            total_rows: 3,
            column: 5,
            cols: 3,
            cells: row("beta hit"),
        }),
        wrapped: false,
        stale: false,
        incomplete: false,
        approximate: false,
    };
    assert!(feed(&mut p, &res1.encode().unwrap()).redraw);
    assert_eq!(
        p.highlight(),
        Some(Highlight {
            line: 1,
            column: 5,
            cols: 3,
        })
    );
    assert_eq!(p.search_result().unwrap().total, 2);

    // 같은 검색어로 이전(Previous) 탐색: 직전 결과의 Cursor(snapshot, index)를 after에 실어 보낸다.
    assert!(p.search("hit", Direction::Previous));
    let frames = sent(out(&mut p));
    let req2 = SearchRequest::decode(frames[0].0, &frames[0].1).unwrap();
    assert_eq!(req2.direction, Direction::Previous);
    assert_eq!(
        req2.after,
        Some(Cursor {
            snapshot: snap,
            index: 1,
        })
    );

    // 스크롤백(Hot) 일치 응답: 이웃 행을 가져오는 HISTORY 요청을 보내고, 답이 오면
    // 일치 행이 뷰포트 안에 오도록 스크롤 오프셋을 옮겨 앞뒤 문맥과 함께 보여준다(OWE-868).
    // 화면 3행: 위 1행·아래 1행 문맥, 깊이 3 = 4 - 0 - 1, skip = 3 - 1 = 2.
    let res2 = SearchResult {
        req: req2.req,
        snapshot: snap,
        total: 2,
        hit: Some(Hit {
            index: 0,
            source: SearchSource::Hot,
            row: 0,
            total_rows: 4,
            column: 0,
            cols: 3,
            cells: row("hit in hot"),
        }),
        wrapped: false,
        stale: false,
        incomplete: false,
        approximate: false,
    };
    assert!(feed(&mut p, &res2.encode().unwrap()).redraw);
    let frames = sent(out(&mut p));
    assert_eq!(frames.len(), 1);
    let hist_req = HistoryRequest::decode(frames[0].0, &frames[0].1).unwrap();
    assert_eq!(hist_req.source, Source::Hot);
    assert_eq!(hist_req.skip, 2);
    assert_eq!(hist_req.count, 3);
    // 아직 이웃 행이 오기 전에는 활성 하이라이트가 없다.
    assert_eq!(p.highlight(), None);
    let reply = HistoryRows {
        req: hist_req.req,
        total: 4,
        pages: 0,
        skip: 2,
        rows: vec![row("hit in hot"), row("newer")],
    }
    .encode()
    .unwrap();
    assert!(feed(&mut p, &reply).redraw);
    assert_eq!(
        p.shown().rows,
        vec![row("hit in hot"), row("newer"), row("alpha")]
    );
    assert_eq!(
        p.highlight(),
        Some(Highlight {
            line: 0,
            column: 0,
            cols: 3,
        })
    );
    // 화면 안의 모든 일치 범위를 모은다(현재 쿼리 "hit": 첫 행에만 있다).
    assert_eq!(
        p.highlights(),
        &[Highlight {
            line: 0,
            column: 0,
            cols: 3,
        }]
    );

    // 검색 닫기(clear_search): 하이라이트·일치 범위·고정 보기를 지우고 라이브 화면으로 돌아온다.
    p.clear_search();
    assert_eq!(p.highlight(), None);
    assert!(p.highlights().is_empty());
    assert_eq!(p.shown().rows[0], row("alpha"));
}

#[test]
fn delayed_search_result_cannot_override_a_new_query_or_reopen_closed_search() {
    use krill_proto::search::{Direction, Hit, SearchRequest, SearchResult, Snapshot, Source};
    let mut pane = linked();
    update(&mut pane, 1, snapshot(["old needle", "new target", "tail"]));
    pane.set_searchable(true);
    assert!(pane.search("needle", Direction::Next));
    let frames = sent(out(&mut pane));
    let old = SearchRequest::decode(frames[0].0, &frames[0].1).unwrap();
    assert!(pane.search("target", Direction::Next));
    let frames = sent(out(&mut pane));
    let current = SearchRequest::decode(frames[0].0, &frames[0].1).unwrap();
    let shown = Rc::clone(&pane.shown);
    let mut reply = SearchResult {
        req: old.req,
        snapshot: Snapshot::default(),
        total: 1,
        hit: Some(Hit {
            index: 0,
            source: Source::Screen,
            row: 0,
            total_rows: 3,
            column: 4,
            cols: 6,
            cells: row("old needle"),
        }),
        wrapped: false,
        stale: false,
        incomplete: false,
        approximate: false,
    };
    assert!(!feed(&mut pane, &reply.encode().unwrap()).redraw);
    assert_eq!(pane.search.pending, Some(current.req));
    assert!(pane.search_result().is_none());
    assert!(pane.highlight().is_none());
    assert!(Rc::ptr_eq(&shown, &pane.shown));

    reply.req = current.req;
    let hit = reply.hit.as_mut().unwrap();
    hit.row = 1;
    hit.cols = 6;
    hit.cells = row("new target");
    assert!(feed(&mut pane, &reply.encode().unwrap()).redraw);
    assert_eq!(pane.search_result().unwrap().req, current.req);
    assert_eq!(pane.highlight().unwrap().line, 1);
    pane.clear_search();
    assert!(pane.highlight().is_none());
    assert!(!feed(&mut pane, &reply.encode().unwrap()).redraw);
    assert!(pane.highlight().is_none());
    assert!(pane.search_result().is_none());
    assert_eq!(pane.shown.rows, shown.rows);
}

#[test]
fn search_cold_match_installs_fixed_view_with_context() {
    use crate::terminal::Highlight;
    use krill_proto::search::{
        Direction, Hit, SearchRequest, SearchResult, Snapshot, Source as SearchSource,
    };

    let mut p = linked();
    update(&mut p, 1, snapshot(["alpha", "beta hit", "gamma"]));
    p.set_searchable(true);
    assert!(p.search("hit", Direction::Next));
    let frames = sent(out(&mut p));
    let req = SearchRequest::decode(frames[0].0, &frames[0].1).unwrap();
    // 콜드 페이지 2의 5행 일치: 화면 3행이면 위 1·아래 1 문맥, skip = (10 - 5 - 1) - 1 = 3.
    let snap = Snapshot {
        revision: Revision(1),
        seq: Seq(1),
        oldest: Seq(0),
        pages: 3,
    };
    let res = SearchResult {
        req: req.req,
        snapshot: snap,
        total: 7,
        hit: Some(Hit {
            index: 0,
            source: SearchSource::Cold { page: 2 },
            row: 5,
            total_rows: 10,
            column: 1,
            cols: 2,
            cells: row("cold-hit"),
        }),
        wrapped: false,
        stale: false,
        incomplete: false,
        approximate: false,
    };
    assert!(feed(&mut p, &res.encode().unwrap()).redraw);
    let frames = sent(out(&mut p));
    assert_eq!(frames.len(), 1);
    let hist_req = HistoryRequest::decode(frames[0].0, &frames[0].1).unwrap();
    assert_eq!(hist_req.source, Source::Cold { page: 2 });
    assert_eq!(hist_req.skip, 3);
    assert_eq!(hist_req.count, 3);
    // 답 끝이 출처 끝에서 10 - 3 - 1 = 6행째라 일치(5행)는 끝에서 두 번째다.
    let reply = HistoryRows {
        req: hist_req.req,
        total: 10,
        pages: 3,
        skip: 3,
        rows: vec![row("cold-a"), row("cold-hit"), row("cold-b")],
    }
    .encode()
    .unwrap();
    assert!(feed(&mut p, &reply).redraw);
    assert_eq!(
        p.shown().rows,
        vec![row("cold-a"), row("cold-hit"), row("cold-b")]
    );
    assert_eq!(
        p.highlight(),
        Some(Highlight {
            line: 1,
            column: 1,
            cols: 2,
        })
    );
    // A failed next search must keep the currently displayed cold context.
    let shown = p.shown.rows.clone();
    let offset = p.scroll_offset();
    assert!(p.search("hit", Direction::Next));
    let frames = sent(out(&mut p));
    let next = SearchRequest::decode(frames[0].0, &frames[0].1).unwrap();
    let failed = SearchResult {
        req: next.req,
        hit: None,
        total: 0,
        incomplete: true,
        ..res.clone()
    };
    assert!(feed(&mut p, &failed.encode().unwrap()).redraw);
    assert_eq!(p.shown.rows, shown);
    assert_eq!(p.scroll_offset(), offset);
    assert!(p.search.scrolled);
    assert!(p.search_result().unwrap().incomplete);
    assert!(p.search.pending.is_none());
    assert!(p.out.is_some());
    update(&mut p, 2, snapshot(["alpha", "live-new", "gamma"]));
    assert_eq!(p.screen().rows[1], row("live-new"));
    assert_eq!(
        p.shown.rows, shown,
        "live output must not displace retained context"
    );
    // Retry remains available on the same connection.
    assert!(p.search("hit", Direction::Next));
    let frames = sent(out(&mut p));
    assert_eq!(frames.len(), 1);
    assert_eq!(
        SearchRequest::decode(frames[0].0, &frames[0].1)
            .unwrap()
            .after,
        next.after
    );
    // 손 스크롤은 고정 보기를 걷고 라이브로 돌아간다.
    assert!(p.scroll(1));
    assert_eq!(p.highlight(), None);
    assert_eq!(p.shown().rows[0], row("alpha"));
}

#[test]
fn search_highlights_all_visible_matches() {
    use crate::terminal::Highlight;
    use krill_proto::search::{
        Direction, Hit, SearchRequest, SearchResult, Snapshot, Source as SearchSource,
    };

    let mut p = linked();
    update(&mut p, 1, snapshot(["hit hit", "no", "hit"]));
    p.set_searchable(true);
    assert!(p.search("hit", Direction::Next));
    let frames = sent(out(&mut p));
    let req = SearchRequest::decode(frames[0].0, &frames[0].1).unwrap();
    let res = SearchResult {
        req: req.req,
        snapshot: Snapshot::default(),
        total: 3,
        hit: Some(Hit {
            index: 1,
            source: SearchSource::Screen,
            row: 2,
            total_rows: 3,
            column: 0,
            cols: 3,
            cells: row("hit"),
        }),
        wrapped: false,
        stale: false,
        incomplete: false,
        approximate: false,
    };
    assert!(feed(&mut p, &res.encode().unwrap()).redraw);
    // 활성 일치는 2행, 화면 안의 모든 일치는 0행 2곳 + 2행 1곳이다.
    assert_eq!(
        p.highlight(),
        Some(Highlight {
            line: 2,
            column: 0,
            cols: 3,
        })
    );
    assert_eq!(
        p.highlights(),
        &[
            Highlight {
                line: 0,
                column: 0,
                cols: 3,
            },
            Highlight {
                line: 0,
                column: 4,
                cols: 3,
            },
            Highlight {
                line: 2,
                column: 0,
                cols: 3,
            },
        ]
    );

    // Changing query or search options immediately clears stale highlights from the prior query,
    // even before the next search response arrives or when disconnected.
    assert!(p.search("other", Direction::Next));
    assert_eq!(p.highlight(), None);
    assert!(p.highlights().is_empty());
    assert!(p.search_result().is_none());

    // Simulate a screen hit for "other", then change query while unlinked.
    let req2 = {
        let frames = sent(out(&mut p));
        SearchRequest::decode(frames[0].0, &frames[0].1).unwrap()
    };
    update(
        &mut p,
        2,
        vec![Op::Line {
            line: 1,
            cells: row("other"),
        }],
    );
    let res2 = SearchResult {
        req: req2.req,
        snapshot: Snapshot {
            revision: Revision(2),
            seq: Seq(2),
            ..Snapshot::default()
        },
        total: 1,
        hit: Some(Hit {
            index: 0,
            source: SearchSource::Screen,
            row: 1,
            total_rows: 3,
            column: 0,
            cols: 5,
            cells: row("other"),
        }),
        wrapped: false,
        stale: false,
        incomplete: false,
        approximate: false,
    };
    assert!(feed(&mut p, &res2.encode().unwrap()).redraw);
    assert!(p.highlight().is_some());
    assert!(!p.highlights().is_empty());

    p.unlink();
    assert!(!p.search_with_options(
        "alpha",
        Direction::Next,
        krill_proto::search::Options::default(),
    ));
    assert_eq!(p.highlight(), None);
    assert!(p.highlights().is_empty());
}

#[test]
fn find_matches_maps_cells_like_daemon() {
    // 넓은 문자(다음 칸 SPACER)는 한 번에 2칸으로 잡고, 겹치지 않게 찾는다.
    let wide = Cell {
        ch: '한',
        flags: Flags::WIDE,
        ..Cell::default()
    };
    let spacer = Cell {
        ch: ' ',
        flags: Flags::SPACER,
        ..Cell::default()
    };
    assert_eq!(
        find_matches(&[wide.clone(), spacer.clone()], "한"),
        vec![(0, 2)]
    );
    assert!(find_matches(&[wide, spacer], " ").is_empty());
    assert_eq!(find_matches(&row("hit hit"), "hit"), vec![(0, 3), (4, 3)]);
    assert_eq!(find_matches(&row("aaa"), "aa"), vec![(0, 2)]);
    assert!(find_matches(&row("abc"), "").is_empty());
}

#[test]
fn context_latest_rows_ignore_viewport_and_preserve_scroll() {
    let mut p = linked();
    update(&mut p, 1, snapshot(["최신1", "최신2", ""]));
    assert_eq!(p.copy_context(1).unwrap().as_deref(), Some("최신2"));
    p.scroll(1);
    let scroll_req = HistoryRequest::decode(kind::HISTORY, &sent(out(&mut p))[0].1).unwrap();
    assert_eq!(p.copy_context(3).unwrap(), None);
    let req = HistoryRequest::decode(kind::HISTORY, &sent(out(&mut p))[0].1).unwrap();
    assert_ne!(req.req, scroll_req.req);
    let reply = |req, rows| {
        HistoryRows {
            req,
            rows,
            total: 2,
            pages: 0,
            skip: 0,
        }
        .encode()
        .unwrap()
    };
    // 스크롤 응답은 복사 작업을 완료시키지 않는다.
    let ev = feed(
        &mut p,
        &reply(scroll_req.req, vec![row("old1"), row("old2")]),
    );
    assert_eq!(ev.clipboard, None);
    let before = p.shown();
    let ev = feed(&mut p, &reply(req.req, vec![row("old2")]));
    assert_eq!(ev.clipboard.as_deref(), Some("old2\n최신1\n최신2"));
    assert_eq!(p.shown(), before);
    assert!(p.context.is_none());
}

#[test]
fn context_retries_short_history_and_cancels_on_disconnect() {
    let mut p = linked();
    update(&mut p, 1, snapshot(["now", "", ""]));
    assert_eq!(p.copy_context(4).unwrap(), None);
    let mut request = HistoryRequest::decode(kind::HISTORY, &sent(out(&mut p))[0].1).unwrap();
    let reply = |req, skip, total, rows| {
        HistoryRows {
            req,
            skip,
            total,
            rows,
            pages: 0,
        }
        .encode()
        .unwrap()
    };
    assert_eq!(
        feed(&mut p, &reply(request.req, 0, 3, vec![row("3")])).clipboard,
        None
    );
    request = HistoryRequest::decode(kind::HISTORY, &sent(out(&mut p))[0].1).unwrap();
    assert_eq!(request.skip, 1);
    let ev = feed(&mut p, &reply(request.req, 1, 3, vec![row("1"), row("2")]));
    assert_eq!(ev.clipboard.as_deref(), Some("1\n2\n3\nnow"));
    assert_eq!(p.copy_context(8).unwrap(), None);
    request = HistoryRequest::decode(kind::HISTORY, &sent(out(&mut p))[0].1).unwrap();
    p.unlink();
    assert_eq!(
        feed(&mut p, &reply(request.req, 0, 1, vec![row("late")])).clipboard,
        None
    );
}

#[test]
fn context_cold_fixed_wide_wrap_and_zero_count() {
    let mut p = Pane::<Vec<u8>>::default();
    p.view.screen = Screen {
        cols: 4,
        lines: 3,
        rows: vec![row("abcd"), row("한"), vec![]],
        ..Screen::default()
    };
    p.view.screen.rows[0][3].flags = krill_proto::screen::Flags::WRAPLINE;
    p.history = History::fixed(vec![row("old")]);
    p.state = State::Cold;
    assert_eq!(p.copy_context(4).unwrap().as_deref(), Some("old\nabcd한"));
    assert_eq!(p.copy_context(0).unwrap().as_deref(), Some("한"));
    assert!(p.out.is_none());
}

#[test]
fn context_fetches_cold_and_deduplicates_snapshot_without_hot_rows() {
    let mut p = linked();
    update(&mut p, 1, snapshot(["now", "", ""]));
    assert_eq!(p.copy_context(3).unwrap(), None);
    let request =
        |p: &mut Pane<Vec<u8>>| HistoryRequest::decode(kind::HISTORY, &sent(out(p))[0].1).unwrap();
    let req = request(&mut p);
    let hot = HistoryRows {
        req: req.req,
        skip: 0,
        total: 0,
        pages: 1,
        rows: vec![],
    };
    assert_eq!(feed(&mut p, &hot.encode().unwrap()).clipboard, None);
    let req = request(&mut p);
    assert_eq!(req.source, Source::Cold { page: 0 });
    let cold = HistoryRows {
        req: req.req,
        skip: 0,
        total: 3,
        pages: 1,
        rows: vec![row("old1"), row("old2"), row("now")],
    };
    assert_eq!(
        feed(&mut p, &cold.encode().unwrap()).clipboard.as_deref(),
        Some("old1\nold2\nnow")
    );
    assert!(p.context.is_none());
}

#[test]
fn context_repeated_copy_ignores_old_response_and_caps_lines() {
    let mut p = linked();
    update(&mut p, 1, snapshot(["now", "", ""]));
    assert_eq!(p.copy_context(2).unwrap(), None);
    let old = HistoryRequest::decode(kind::HISTORY, &sent(out(&mut p))[0].1).unwrap();
    assert_eq!(p.copy_context(3).unwrap(), None);
    let new = HistoryRequest::decode(kind::HISTORY, &sent(out(&mut p))[0].1).unwrap();
    assert_ne!(old.req, new.req);
    let reply = |req| {
        HistoryRows {
            req,
            skip: 0,
            total: 2,
            pages: 0,
            rows: vec![row("1"), row("2")],
        }
        .encode()
        .unwrap()
    };
    assert_eq!(feed(&mut p, &reply(old.req)).clipboard, None);
    assert_eq!(
        feed(&mut p, &reply(new.req)).clipboard.as_deref(),
        Some("1\n2\nnow")
    );
    assert_eq!(p.copy_context(u16::MAX).unwrap(), None);
    let req = HistoryRequest::decode(kind::HISTORY, &sent(out(&mut p))[0].1).unwrap();
    assert_eq!(req.count, crate::commands::MAX_CONTEXT_LINES - 1);
}

#[test]
fn stalled_input_clears_on_ack_and_never_replays() {
    let mut p = linked();
    let now = Now::get();
    p.input(b"command\r", now);
    let later = Now {
        awake: now.awake + input::PROBE,
        ..now
    };
    assert!(p.stalled(later));
    let frames = sent(out(&mut p));
    let (k, b) = &frames[0];
    let input = Input::decode(*k, b).unwrap();
    feed(
        &mut p,
        &InputAck {
            id: input.id,
            result: InputResult::Applied,
        }
        .encode()
        .unwrap(),
    );
    assert!(!p.stalled(later));
    assert!(sent(out(&mut p)).is_empty());
    p.input(b"uncertain\r", now);
    assert!(p.stalled(later));
    assert_eq!(p.unlink().unwrap().fate, Fate::Uncertain);
    assert!(!p.stalled(later));
    p.link(SessionId(1), 9, Vec::new(), input::FEAT_INPUT, later);
    assert!(sent(out(&mut p)).is_empty());
}

#[test]
fn missing_input_feature_notifies_without_sending_or_waiting_for_ack() {
    let mut p = Pane::default();
    p.link(SessionId(1), 9, Vec::new(), FEAT_SCREEN, Now::get());
    assert!(p.input(b"ls\r", Now::get()).is_some());
    assert!(sent(out(&mut p)).is_empty());
    assert!(!p.journal.stalled(Now {
        awake: std::time::Instant::now() + Duration::from_secs(10),
        ..Now::get()
    }));
    assert!(p.unlink().is_none());
}

#[test]
fn missing_input_feature_discards_held_input_with_notice() {
    let mut p = Pane::default();
    assert!(p.input(b"held", Now::get()).is_none());
    let notices = p.link(SessionId(1), 9, Vec::new(), FEAT_SCREEN, Now::get());
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].bytes, b"held");
    assert!(sent(out(&mut p)).is_empty());
    assert_eq!(p.journal.held_bytes(), 0);
    assert!(p.unlink().is_none());
    assert!(
        p.link(SessionId(1), 9, Vec::new(), input::FEAT_INPUT, Now::get())
            .is_empty()
    );
    assert!(sent(out(&mut p)).is_empty());
    p.input(b"fresh", Now::get());
    let frames = sent(out(&mut p));
    assert_eq!(
        Input::decode(frames[0].0, &frames[0].1).unwrap().bytes,
        b"fresh"
    );
}

#[test]
fn ensure_session_in_refuses_fork_without_feat_session_fork() {
    use std::os::unix::net::UnixListener;
    let dir = std::env::temp_dir().join(format!("mk-pane-fork-feat-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    let sock_path = dir.join("krilld.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();
    let server = std::thread::spawn(move || {
        let hello = ipc::ServerHello {
            proto_min: ipc::PROTO_MIN,
            proto_max: ipc::PROTO_MAX,
            features: FEAT_CONTROL,
            build: krill_proto::release_version().into(),
            instance_id: 1,
        };
        let (mut watch, _) = listener.accept().unwrap();
        watch.write_all(&hello.encode().unwrap()).unwrap();
        let (k, b) = ipc::read_frame(&mut watch).unwrap().unwrap();
        ipc::ClientHello::decode(k, &b).unwrap();
        drop(watch);

        let (mut s, _) = listener.accept().unwrap();
        s.write_all(&hello.encode().unwrap()).unwrap();
        let (k, b) = ipc::read_frame(&mut s).unwrap().unwrap();
        ipc::ClientHello::decode(k, &b).unwrap();
        // 구 데몬에는 문자열 id("fork:...")를 담은 Request::Create를 보내지 않고 닫아야 한다.
        ipc::read_frame(&mut s).unwrap()
    });
    let paths = krill_proto::daemon::Paths {
        socket: sock_path,
        holder: dir.join("krill-holder"),
        krilld: dir.join("krilld"),
    };
    let err = ensure_session_in(
        &paths,
        None,
        &Create {
            account: None,
            program: Program::Agent {
                id: "fork:claude:42".into(),
            },
            cwd: Vec::new(),
            cols: 80,
            rows: 24,
        },
    )
    .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Unsupported);
    assert!(err.to_string().contains("update the daemon"), "{err}");
    assert!(server.join().unwrap().is_none());
    std::fs::remove_dir_all(&dir).ok();
}

/// OWE-842 시나리오 B: 죽은 세션의 콜드 스크롤백 + 마지막 화면이 새 라이브 세션 연결 뒤에도
/// 스크롤백 위쪽에 보존되어 위로 스크롤하면 이전 세션 로그를 볼 수 있다.
#[test]
fn owe_842_cold_to_live_preserves_prior_scrollback_and_screen_above_new_session() {
    let mut p = Pane::<Vec<u8>>::default();
    p.show_cold(
        SessionId(10),
        Cold {
            screen: snapshot(["cold-scr1", "cold-scr2", ""]),
            history: vec![row("cold-hist1"), row("cold-hist2")],
        },
    )
    .unwrap();
    assert!(p.is_cold());

    // 새 라이브 세션(SessionId(11))으로 전환하면 직전 콜드 히스토리 2행 + 콜드 화면 비어있지 않은 2행 = 총 4행이 prior로 보존된다.
    p.link(SessionId(11), 1, Vec::new(), input::FEAT_INPUT, Now::get());
    assert!(!p.is_cold());
    update(&mut p, 1, snapshot(["live-1", "live-2", "live-3"]));
    assert_eq!(p.shown().rows[0], row("live-1"));

    // 위로 2행 스크롤하면 prior의 아랫부분(cold-scr1, cold-scr2)과 live-1이 보인다.
    assert!(p.scroll(2));
    let shown2 = p.shown();
    assert_eq!(
        shown2.rows,
        vec![row("cold-scr1"), row("cold-scr2"), row("live-1")]
    );

    // 위로 끝까지(총 4행) 스크롤하면 가장 오래된 콜드 스크롤백부터 보인다.
    assert!(p.scroll(10));
    let shown4 = p.shown();
    assert_eq!(
        shown4.rows,
        vec![row("cold-hist1"), row("cold-hist2"), row("cold-scr1")]
    );
}

#[test]
fn missing_recording_still_resumes_old_conversation_instead_of_creating_login_shell() {
    use std::os::unix::net::UnixListener;
    let dir = std::env::temp_dir().join(format!("reboot-no-recording-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    let paths = Paths {
        socket: dir.join("k.sock"),
        holder: dir.join("holder"),
        krilld: dir.join("daemon"),
    };
    let listener = UnixListener::bind(&paths.socket).unwrap();
    let create = Create {
        account: None,
        program: Program::Login,
        cwd: b"/new/cwd".to_vec(),
        cols: 80,
        rows: 24,
    };
    let expected = create.clone();
    let server = std::thread::spawn(move || {
        let hello = ipc::ServerHello {
            proto_min: 1,
            proto_max: 1,
            features: FEAT_CONTROL | FEAT_COLD | FEAT_RESUME,
            build: "test".into(),
            instance_id: 1,
        };
        let (mut watch, _) = listener.accept().unwrap();
        watch.write_all(&hello.encode().unwrap()).unwrap();
        ipc::read_frame(&mut watch).unwrap().unwrap();
        drop(watch);
        let (mut s, _) = listener.accept().unwrap();
        s.write_all(&hello.encode().unwrap()).unwrap();
        ipc::read_frame(&mut s).unwrap().unwrap();
        for (expected_request, reply) in [
            (Request::List, Reply::Sessions(Vec::new())),
            (
                Request::Cold {
                    session: SessionId(7),
                },
                Reply::Failed(krill_proto::control::Failure::NoSession),
            ),
            (
                Request::Resume {
                    session: SessionId(7),
                    create: expected,
                },
                Reply::Resumed {
                    session: SessionId(8),
                    pid: 300,
                },
            ),
        ] {
            let (k, b) = ipc::read_frame(&mut s).unwrap().unwrap();
            assert_eq!(Request::decode(k, &b).unwrap(), expected_request);
            s.write_all(&reply.encode().unwrap()).unwrap();
        }
    });
    assert!(matches!(
        ensure_session_in(&paths, Some(SessionId(7)), &create).unwrap(),
        Found::Live(SessionId(8), true)
    ));
    server.join().unwrap();
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn negotiated_resume_history_does_not_duplicate_temporary_prior() {
    let mut p = Pane::<Vec<u8>>::default();
    p.show_cold(
        SessionId(7),
        Cold {
            screen: snapshot(["old", "", ""]),
            history: vec![row("older")],
        },
    )
    .unwrap();
    p.link(
        SessionId(8),
        2,
        Vec::new(),
        input::FEAT_INPUT | krill_proto::control::FEAT_RESUME_HISTORY,
        Now::get(),
    );
    assert!(p.history.prior.is_empty());
    assert!(!p.history.fixed);
}

#[test]
fn compiled_search_cache_tracks_options_rows_and_invalid_regex() {
    let mut pane = Pane::<Vec<u8>>::default();
    pane.view.screen = Screen {
        cols: 8,
        lines: 1,
        rows: vec![row("Aa")],
        ..Screen::default()
    };
    pane.search.query = "a".into();
    pane.search.result = Some(krill_proto::search::SearchResult {
        req: 0,
        snapshot: krill_proto::search::Snapshot::default(),
        total: 2,
        hit: None,
        wrapped: false,
        stale: false,
        incomplete: false,
        approximate: false,
    });
    pane.refresh();
    assert_eq!(pane.highlights().len(), 2);
    pane.search.options.case_sensitive = true;
    pane.refresh();
    assert_eq!(pane.highlights().len(), 1);
    assert_eq!(pane.highlights()[0].column, 1);
    pane.view.screen.rows = vec![row("xx")];
    pane.refresh();
    assert!(pane.highlights().is_empty());
    pane.search.query = "[".into();
    pane.search.options.regex = true;
    pane.refresh();
    assert!(pane.highlights().is_empty());
    assert!(pane.search.pattern.as_ref().unwrap().2.is_none());
}

#[test]
fn history_requests_only_missing_viewport_rows() {
    let mut history = History {
        offset: 1,
        ..History::default()
    };
    let request = history.next_request(24).unwrap();
    assert_eq!(request.count, 25);
    assert_eq!(request.skip, 0);
    history.rows(HistoryRows {
        req: request.req,
        total: 1_000,
        pages: 0,
        skip: 0,
        rows: (0..25).map(|_| row("h")).collect(),
    });
    assert!(history.next_request(24).is_none());
}

#[test]
fn cold_history_publishes_a_viewport_before_reading_the_whole_page() {
    let mut history = History {
        phase: Phase::Cold {
            page: 3,
            got: 0,
            newest: true,
        },
        offset: 1,
        ..History::default()
    };
    let request = history.next_request(24).unwrap();
    history.rows(HistoryRows {
        req: request.req,
        total: 100_000,
        pages: 4,
        skip: 0,
        rows: (0..25).map(|i| row(&format!("row-{i}"))).collect(),
    });
    assert_eq!(history.rows.len(), 25);
    assert!(history.page.is_empty());
    assert!(history.next_request(24).is_none());
    history.offset = 26;
    let next = history.next_request(24).unwrap();
    assert_eq!(next.source, Source::Cold { page: 3 });
    assert_eq!(next.skip, 25);
    assert_eq!(next.count, 25);
}

#[test]
fn negotiated_history_missing_retains_rendered_screen_and_scroll_anchor() {
    use krill_proto::screen::{
        HistoryIdentity, HistoryViewRequest, HistoryViewRows, HistoryViewStatus,
    };
    let mut pane = Pane::default();
    pane.link(
        SessionId(1),
        9,
        Vec::new(),
        input::FEAT_INPUT | krill_proto::screen::FEAT_HISTORY_VIEW,
        Now::get(),
    );
    update(&mut pane, 1, snapshot(["live-a", "live-b", "live-c"]));
    sent(out(&mut pane));
    pane.scroll(3);
    let frames = sent(out(&mut pane));
    let (kind, body) = frames.last().unwrap();
    let request = HistoryViewRequest::decode(*kind, body).unwrap();
    assert_eq!(request.view, 0);
    let reply = HistoryViewRows {
        req: request.req,
        view: 7,
        session: SessionId(1),
        epoch: [0; 3],
        status: HistoryViewStatus::Ready,
        identity: Some(HistoryIdentity {
            session: SessionId(1),
            source: Source::Hot,
            start_seq: Seq(0),
            end_seq: Seq(1),
            digest: [0; 32],
        }),
        skip: 0,
        total: 100,
        complete: false,
        rows: vec![row("old-c"), row("old-b"), row("old-a")],
        screen: None,
    };
    assert!(feed(&mut pane, &reply.encode().unwrap()).redraw);
    let shown = Rc::clone(&pane.shown);
    assert_eq!(pane.scroll_offset(), 3);
    pane.scroll(3);
    let frames = sent(out(&mut pane));
    let (kind, body) = frames.last().unwrap();
    let request = HistoryViewRequest::decode(*kind, body).unwrap();
    let unavailable = HistoryViewRows {
        req: request.req,
        view: 7,
        session: SessionId(1),
        epoch: [0; 3],
        status: HistoryViewStatus::Missing,
        identity: None,
        skip: 3,
        total: 100,
        complete: false,
        rows: Vec::new(),
        screen: None,
    };
    let ev = feed(&mut pane, &unavailable.encode().unwrap());
    assert!(!ev.redraw);
    assert_eq!(
        ev.history_notice.as_deref(),
        Some(crate::i18n::catalog::link::HISTORY_MISSING.get())
    );
    assert_eq!(pane.scroll_offset(), 3);
    assert!(Rc::ptr_eq(&shown, &pane.shown));
    update(&mut pane, 2, snapshot(["new-a", "new-b", "new-c"]));
    assert_eq!(pane.scroll_offset(), 3);
    assert_eq!(
        pane.shown.rows, shown.rows,
        "live output cannot shift frozen history anchors"
    );
}

#[test]
fn feature_loss_keeps_expired_stable_view_without_invisible_legacy_fetch() {
    let mut pane = linked();
    pane.history.stable = Some(stable_history::Cache::new(SessionId(1)));
    pane.history.offset = usize::MAX;
    pane.link(SessionId(1), 10, Vec::new(), input::FEAT_INPUT, Now::get());
    sent(out(&mut pane));
    pane.fetch();
    assert!(sent(out(&mut pane)).is_empty());
    assert!(pane.history.rows.is_empty());
    assert!(pane.history.stable.is_some());
    pane.history.reset();
    pane.history.scroll(1);
    pane.fetch();
    let frames = sent(out(&mut pane));
    assert!(
        frames
            .iter()
            .any(|(kind, _)| *kind == krill_proto::screen::kind::HISTORY),
        "fresh explicit view still supports a legacy daemon"
    );
}

#[test]
fn stable_history_accumulates_inflight_scroll_and_recovers_from_empty_stopped_cache() {
    use krill_proto::screen::{
        HistoryIdentity, HistoryViewRequest, HistoryViewRows, HistoryViewStatus,
    };
    let mut pane = Pane::default();
    pane.link(
        SessionId(1),
        9,
        Vec::new(),
        input::FEAT_INPUT | krill_proto::screen::FEAT_HISTORY_VIEW,
        Now::get(),
    );
    update(&mut pane, 1, snapshot(["live-a", "live-b", "live-c"]));
    sent(out(&mut pane));

    // Rapid trackpad scroll ticks while the first remote HistoryViewRequest is in flight
    // must accumulate offset instead of resetting to visible (0) + lines on every event.
    pane.scroll(3);
    let frames = sent(out(&mut pane));
    let (kind, body) = frames.last().unwrap();
    let first_req = HistoryViewRequest::decode(*kind, body).unwrap();
    assert_eq!(first_req.view, 0);
    pane.scroll(5);
    pane.scroll(-1);
    assert_eq!(pane.history.offset, 7);

    // If the first response fails (Missing) before any history row was shown (visible == 0),
    // the pane resets back to live bottom and subsequent upward scroll opens a fresh view
    // instead of wedging permanently at shown == 0, stopped == true.
    let missing = HistoryViewRows {
        req: first_req.req,
        view: 1,
        session: SessionId(1),
        epoch: [0; 3],
        status: HistoryViewStatus::Missing,
        identity: None,
        skip: 0,
        total: 0,
        complete: false,
        rows: Vec::new(),
        screen: None,
    };
    let ev = feed(&mut pane, &missing.encode().unwrap());
    assert!(ev.history_notice.is_some());
    assert_eq!(pane.scroll_offset(), 0);
    assert!(pane.history.stable.is_none());

    // Scrolling up again must issue a brand new view == 0 request and render returned rows.
    pane.scroll(2);
    let frames = sent(out(&mut pane));
    let (kind, body) = frames.last().unwrap();
    let retry_req = HistoryViewRequest::decode(*kind, body).unwrap();
    assert_eq!(retry_req.view, 0);
    let ready = HistoryViewRows {
        req: retry_req.req,
        view: 2,
        session: SessionId(1),
        epoch: [0; 3],
        status: HistoryViewStatus::Ready,
        identity: Some(HistoryIdentity {
            session: SessionId(1),
            source: Source::Hot,
            start_seq: Seq(0),
            end_seq: Seq(1),
            digest: [0; 32],
        }),
        skip: 0,
        total: 10,
        complete: false,
        rows: vec![row("hist-2"), row("hist-1")],
        screen: None,
    };
    assert!(feed(&mut pane, &ready.encode().unwrap()).redraw);
    assert_eq!(pane.scroll_offset(), 2);
    assert_eq!(
        pane.shown().rows,
        vec![row("hist-1"), row("hist-2"), row("live-a")]
    );

    // Prefetch rows 3..6 along with 0..2, then jump wanted to 10 (wanted - lines = 7 > shown = 2):
    // Cache::show must still advance shown across the contiguous cached prefix (up to 6).
    pane.scroll(1);
    let frames = sent(out(&mut pane));
    let (kind, body) = frames.last().unwrap();
    let req2 = HistoryViewRequest::decode(*kind, body).unwrap();
    let prefetch = HistoryViewRows {
        req: req2.req,
        view: 2,
        session: SessionId(1),
        epoch: [0; 3],
        status: HistoryViewStatus::Ready,
        identity: Some(HistoryIdentity {
            session: SessionId(1),
            source: Source::Hot,
            start_seq: Seq(0),
            end_seq: Seq(1),
            digest: [0; 32],
        }),
        skip: 2,
        total: 20,
        complete: false,
        rows: vec![row("hist-3"), row("hist-4"), row("hist-5"), row("hist-6")],
        screen: None,
    };
    assert!(feed(&mut pane, &prefetch.encode().unwrap()).redraw);
    assert_eq!(pane.scroll_offset(), 3);
    pane.scroll(7);
    assert_eq!(pane.scroll_offset(), 6);
}

/// 가짜 krilld. 붙기마다 감시 연결(핸드셰이크 뒤 클라이언트가 닫음)과 제어 연결 한 쌍을 받고, 제어 연결은
/// `handlers`를 차례로 쓴다. 처리기는 받은 요청을 `seen`에 적는다.
type Handler = Box<dyn FnOnce(&mut UnixStream, &mut Vec<Request>) + Send>;

fn control_fixture(
    name: &str,
    features: u64,
    handlers: Vec<Handler>,
) -> (Paths, thread::JoinHandle<Vec<Request>>) {
    use std::os::unix::net::UnixListener;
    let dir = std::env::temp_dir().join(format!("mk-pane-{name}-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    let paths = Paths {
        socket: dir.join("k.sock"),
        holder: dir.join("holder"),
        krilld: dir.join("daemon"),
    };
    let listener = UnixListener::bind(&paths.socket).unwrap();
    let server = thread::spawn(move || {
        let hello = ipc::ServerHello {
            proto_min: ipc::PROTO_MIN,
            proto_max: ipc::PROTO_MAX,
            features,
            build: "test".into(),
            instance_id: 1,
        };
        let mut seen = Vec::new();
        for handle in handlers {
            let (mut watch, _) = listener.accept().unwrap();
            watch.write_all(&hello.encode().unwrap()).unwrap();
            ipc::read_frame(&mut watch).unwrap().unwrap();
            drop(watch);
            let (mut s, _) = listener.accept().unwrap();
            s.write_all(&hello.encode().unwrap()).unwrap();
            ipc::read_frame(&mut s).unwrap().unwrap();
            handle(&mut s, &mut seen);
        }
        seen
    });
    (paths, server)
}

fn next_request(s: &mut UnixStream, seen: &mut Vec<Request>) -> Option<Request> {
    let (k, b) = ipc::read_frame(s).unwrap()?;
    let request = Request::decode(k, &b).unwrap();
    seen.push(request.clone());
    Some(request)
}

fn login(cwd: &[u8]) -> Create {
    Create {
        account: None,
        program: Program::Login,
        cwd: cwd.to_vec(),
        cols: 80,
        rows: 24,
    }
}

/// Actorjin(Windows): Create·Resume 프레임을 보낸 뒤 연결이 끊기면(데몬 교체 등) krilld가 세션을 만들었는지 알 수
/// 없다. 그 실패만 [`is_unknown_outcome`]이고, 요청을 보내기 전 조회 실패는 다시 시도해도 되는 일반 오류다.
#[test]
fn only_failures_after_a_session_request_have_unknown_outcome() {
    let (paths, server) = control_fixture(
        "unknown-outcome",
        FEAT_CONTROL | FEAT_RESUME,
        vec![
            // 1. 새 세션: Create를 받고 답 없이 끊는다.
            Box::new(|s, seen| {
                assert!(matches!(next_request(s, seen), Some(Request::Create(_))));
            }),
            // 2. 아는 세션 조회: List를 받고 답 없이 끊는다(아직 아무것도 바꾸지 않았다).
            Box::new(|s, seen| {
                assert_eq!(next_request(s, seen), Some(Request::List));
            }),
            // 3. 다시 시작(Resume): 받고 답 없이 끊는다.
            Box::new(|s, seen| {
                assert!(matches!(
                    next_request(s, seen),
                    Some(Request::Resume { .. })
                ));
            }),
            // 4. 결과를 모르는 칸의 조회는 목록만 묻고 만들지 않는다.
            Box::new(|s, seen| {
                assert_eq!(next_request(s, seen), Some(Request::List));
                s.write_all(&Reply::Sessions(Vec::new()).encode().unwrap())
                    .unwrap();
                assert_eq!(next_request(s, seen), None, "lookup must not mutate");
            }),
        ],
    );
    let create = login(b"/w");
    let lost = ensure_session_in(&paths, None, &create).unwrap_err();
    assert!(is_unknown_outcome(&lost), "{lost:?}");
    assert_eq!(lost.kind(), io::ErrorKind::UnexpectedEof);
    assert_eq!(lost.to_string(), "unexpected end of file");

    let before = ensure_session_in(&paths, Some(SessionId(7)), &create).unwrap_err();
    assert!(!is_unknown_outcome(&before), "{before:?}");
    assert_eq!(before.kind(), io::ErrorKind::UnexpectedEof);

    let resume = resume_session_in(&paths, Some(SessionId(7)), &create).unwrap_err();
    assert!(is_unknown_outcome(&resume), "{resume:?}");

    assert!(find_session_in(&paths, SessionId(7)).unwrap().is_none());
    let seen = server.join().unwrap();
    assert_eq!(
        seen.iter()
            .filter(|r| matches!(r, Request::Create(_) | Request::Resume { .. }))
            .count(),
        2
    );
}

/// 데몬이 닫힘·이미 재개됨(`NoSession`)으로 확정한 Resume만 "끝난 세션"이다. 살아있는 세션의 `BadRequest`,
/// attach 거절(`NotFound`), 전송 오류는 아니다 — 이것을 잘못 거두면 살아있는 탭을 닫는다. 문구는 그대로다.
#[test]
fn only_daemon_no_session_reply_is_session_gone() {
    use krill_proto::control::Failure;
    let (paths, server) = control_fixture(
        "session-gone",
        FEAT_CONTROL | FEAT_RESUME,
        vec![
            Box::new(|s, seen| {
                assert!(matches!(
                    next_request(s, seen),
                    Some(Request::Resume { .. })
                ));
                s.write_all(&Reply::Failed(Failure::NoSession).encode().unwrap())
                    .unwrap();
            }),
            Box::new(|s, seen| {
                assert!(matches!(
                    next_request(s, seen),
                    Some(Request::Resume { .. })
                ));
                s.write_all(&Reply::Failed(Failure::BadRequest).encode().unwrap())
                    .unwrap();
            }),
        ],
    );
    let create = login(b"/w");
    let gone = resume_session_in(&paths, Some(SessionId(7)), &create).unwrap_err();
    assert!(is_session_gone(&gone), "{gone:?}");
    assert_eq!(gone.to_string(), "no such session");
    assert_eq!(gone.kind(), io::ErrorKind::InvalidInput);

    let live = resume_session_in(&paths, Some(SessionId(8)), &create).unwrap_err();
    assert!(!is_session_gone(&live), "{live:?}");
    assert!(!is_session_gone(&io::Error::new(
        io::ErrorKind::NotFound,
        "NoSession"
    )));
    assert!(!is_session_gone(&io::Error::from(
        io::ErrorKind::InvalidInput
    )));
    server.join().unwrap();
}

#[test]
fn attach_metadata_failure_preserves_identity_and_only_no_session_is_permanent() {
    use krill_proto::control::Failure;
    for failure in [
        Failure::NoHolder,
        Failure::SessionLimit,
        Failure::NoSession,
        Failure::Denied,
        Failure::UnknownAgent,
        Failure::BadRequest,
        Failure::Os(13),
    ] {
        let (paths, server) = control_fixture(
            "metadata-failure-identity",
            FEAT_CONTROL | FEAT_AGENTS,
            vec![Box::new(move |stream, seen| {
                assert_eq!(
                    next_request(stream, seen),
                    Some(Request::AgentLaunch {
                        session: SessionId(7)
                    })
                );
                stream
                    .write_all(&Reply::Failed(failure).encode().unwrap())
                    .unwrap();
            })],
        );
        let error = attach(&paths, SessionId(7), None).err().unwrap();
        assert_eq!(diagnostics::control_failure(&error), Some(failure));
        // Only NoSession is permanent; the others stay retryable. It is still not `gone`:
        // attach refusal alone never removes a pane, the Resume reply decides.
        let kind = if failure == Failure::NoSession {
            io::ErrorKind::NotFound
        } else {
            io::ErrorKind::Other
        };
        assert_eq!(error.kind(), kind, "{failure:?}");
        assert_eq!(error.to_string(), failure.to_string());
        assert_eq!(error.raw_os_error(), None);
        assert!(!is_session_gone(&error));
        assert!(!is_unknown_outcome(&error));
        server.join().unwrap();
    }
}
/// 쓰다 끊긴 생성 요청도 krilld가 프레임을 다 받았는지 알 수 없다. 조회 요청의 같은 실패는 다시 시도해도 된다.
#[test]
fn write_failure_of_a_session_request_has_unknown_outcome() {
    let (mut ours, theirs) = UnixStream::pair().unwrap();
    drop(theirs);
    let create = call(&mut ours, &Request::Create(login(b"/w"))).unwrap_err();
    assert!(is_unknown_outcome(&create), "{create:?}");
    let list = call(&mut ours, &Request::List).unwrap_err();
    assert!(!is_unknown_outcome(&list), "{list:?}");
    assert_eq!(create.kind(), list.kind());
}

#[test]
fn scroll_before_link_or_initial_update_fetches_once_screen_arrives() {
    use krill_proto::screen::{
        HistoryIdentity, HistoryViewRequest, HistoryViewRows, HistoryViewStatus,
    };

    // Case 1: User scrolls while connecting (before link) and again after link before first Update.
    let mut pane = Pane::default();
    pane.scroll(2);
    pane.link(
        SessionId(1),
        9,
        Vec::new(),
        input::FEAT_INPUT | krill_proto::screen::FEAT_HISTORY_VIEW,
        Now::get(),
    );
    pane.scroll(1);
    assert_eq!(pane.history.offset, 3);
    assert_eq!(pane.scroll_offset(), 0);
    assert!(sent(out(&mut pane)).is_empty());

    // Initial Update arrives with 3 lines: must render live screen and immediately send HistoryViewRequest.
    assert!(update(&mut pane, 1, snapshot(["live-a", "live-b", "live-c"])).redraw);
    assert_eq!(
        pane.shown().rows,
        vec![row("live-a"), row("live-b"), row("live-c")]
    );
    let frames = sent(out(&mut pane));
    let (kind, body) = frames.last().unwrap();
    let req = HistoryViewRequest::decode(*kind, body).unwrap();
    assert_eq!(req.view, 0);
    assert_eq!(req.skip, 0);

    let ready = HistoryViewRows {
        req: req.req,
        view: 3,
        session: SessionId(1),
        epoch: [0; 3],
        status: HistoryViewStatus::Ready,
        identity: Some(HistoryIdentity {
            session: SessionId(1),
            source: Source::Hot,
            start_seq: Seq(0),
            end_seq: Seq(1),
            digest: [0; 32],
        }),
        skip: 0,
        total: 10,
        complete: false,
        rows: vec![row("hist-3"), row("hist-2"), row("hist-1")],
        screen: None,
    };
    assert!(feed(&mut pane, &ready.encode().unwrap()).redraw);
    assert_eq!(pane.scroll_offset(), 3);
    assert_eq!(
        pane.shown().rows,
        vec![row("hist-1"), row("hist-2"), row("hist-3")]
    );

    // Case 2: scroll_top() after an initial empty history response resets the stopped cache
    // and fetches newly arrived scrollback rows.
    let mut pane2 = Pane::default();
    pane2.scroll_top();
    pane2.link(
        SessionId(2),
        9,
        Vec::new(),
        input::FEAT_INPUT | krill_proto::screen::FEAT_HISTORY_VIEW,
        Now::get(),
    );
    assert!(update(&mut pane2, 1, snapshot(["live-a", "live-b", "live-c"])).redraw);
    let frames = sent(out(&mut pane2));
    let (kind, body) = frames.last().unwrap();
    let top_req = HistoryViewRequest::decode(*kind, body).unwrap();
    assert_eq!(top_req.view, 0);
    let empty = HistoryViewRows {
        req: top_req.req,
        view: 4,
        session: SessionId(2),
        epoch: [0; 3],
        status: HistoryViewStatus::Ready,
        identity: None,
        skip: 0,
        total: 0,
        complete: true,
        rows: Vec::new(),
        screen: None,
    };
    feed(&mut pane2, &empty.encode().unwrap());
    assert_eq!(pane2.scroll_offset(), 0);

    pane2.scroll_top();
    let frames = sent(out(&mut pane2));
    let (kind, body) = frames.last().unwrap();
    let retry_req = HistoryViewRequest::decode(*kind, body).unwrap();
    assert_eq!(retry_req.view, 0);
    assert_ne!(retry_req.req, top_req.req);
}

#[test]
fn partial_scroll_freezes_bottom_viewport_with_atomic_and_n_minus_1_daemons() {
    use krill_proto::screen::{
        HistoryIdentity, HistoryScreen, HistoryViewRequest, HistoryViewRows, HistoryViewStatus,
    };
    let snapshot4 = |lines: [&str; 4]| {
        let mut ops = vec![Op::Reset { cols: 16, lines: 4 }];
        ops.extend((0u16..).zip(lines).map(|(line, t)| Op::Line {
            line,
            cells: row(t),
        }));
        ops
    };

    for send_atomic_screen in [true, false] {
        let mut pane = Pane::default();
        pane.link(
            SessionId(1),
            9,
            Vec::new(),
            input::FEAT_INPUT | krill_proto::screen::FEAT_HISTORY_VIEW,
            Now::get(),
        );
        update(&mut pane, 1, snapshot4(["s0", "s1", "s2", "s3"]));
        sent(out(&mut pane));

        pane.scroll(2);
        let frames = sent(out(&mut pane));
        let (k, b) = frames.last().unwrap();
        let req = HistoryViewRequest::decode(*k, b).unwrap();
        assert_eq!(req.view, 0);

        let reply = HistoryViewRows {
            req: req.req,
            view: 7,
            session: SessionId(1),
            epoch: [0; 3],
            status: HistoryViewStatus::Ready,
            identity: Some(HistoryIdentity {
                session: SessionId(1),
                source: Source::Hot,
                start_seq: Seq(0),
                end_seq: Seq(1),
                digest: [0; 32],
            }),
            skip: 0,
            total: 10,
            complete: false,
            rows: vec![row("h0"), row("h1")],
            screen: send_atomic_screen.then(|| HistoryScreen::from_screen(pane.screen())),
        };
        assert!(feed(&mut pane, &reply.encode().unwrap()).redraw);
        assert_eq!(pane.scroll_offset(), 2);
        assert_eq!(texts(&pane.shown()), ["h1", "h0", "s0", "s1"]);
        assert_eq!(pane.row(-2), Some(row("h1")));
        assert_eq!(pane.row(-1), Some(row("h0")));
        assert_eq!(pane.row(0), Some(row("s0")));
        assert_eq!(pane.row(1), Some(row("s1")));
        assert_eq!(pane.row(2), Some(row("s2")));
        assert_eq!(pane.row(3), Some(row("s3")));

        let frozen_rc = pane.shown();
        // Live scrolling output (Op::Scroll + new line) must not shift or swallow lines at row `off`.
        update(
            &mut pane,
            2,
            vec![
                Op::Scroll(1),
                Op::Line {
                    line: 3,
                    cells: row("s4"),
                },
            ],
        );
        assert_eq!(texts(&pane.shown()), ["h1", "h0", "s0", "s1"]);
        assert!(
            Rc::ptr_eq(&frozen_rc, &pane.shown()),
            "unchanged frozen screen must reuse shown Rc for RowPlanCache fast path"
        );
        assert_eq!(pane.row(0), Some(row("s0")));
        assert_eq!(pane.row(3), Some(row("s3")));

        // Full live screen replacement must also leave the frozen viewport and selection rows untouched.
        update(
            &mut pane,
            3,
            snapshot4(["live-0", "live-1", "live-2", "live-3"]),
        );
        assert_eq!(texts(&pane.shown()), ["h1", "h0", "s0", "s1"]);
        assert_eq!(pane.row(0), Some(row("s0")));
        assert_eq!(pane.row(1), Some(row("s1")));

        // Stepping down partially still reads from frozen screen.
        assert!(pane.scroll(-1));
        assert_eq!(pane.scroll_offset(), 1);
        assert_eq!(texts(&pane.shown()), ["h0", "s0", "s1", "s2"]);
        assert_eq!(pane.row(0), Some(row("s0")));

        // Returning to bottom resumes the live screen immediately.
        assert!(pane.scroll(-1));
        assert_eq!(pane.scroll_offset(), 0);
        assert_eq!(
            texts(&pane.shown()),
            ["live-0", "live-1", "live-2", "live-3"]
        );
        assert_eq!(pane.row(0), Some(row("live-0")));

        // Typing input while partially scrolled also snaps back to the live screen.
        sent(out(&mut pane));
        pane.scroll(1);
        let frames = sent(out(&mut pane));
        let (k, b) = frames.last().unwrap();
        let req2 = HistoryViewRequest::decode(*k, b).unwrap();
        let reply2 = HistoryViewRows {
            req: req2.req,
            view: 8,
            session: SessionId(1),
            epoch: [0; 3],
            status: HistoryViewStatus::Ready,
            identity: Some(HistoryIdentity {
                session: SessionId(1),
                source: Source::Hot,
                start_seq: Seq(0),
                end_seq: Seq(3),
                digest: [1; 32],
            }),
            skip: 0,
            total: 10,
            complete: false,
            rows: vec![row("h2")],
            screen: send_atomic_screen.then(|| HistoryScreen::from_screen(pane.screen())),
        };
        assert!(feed(&mut pane, &reply2.encode().unwrap()).redraw);
        update(
            &mut pane,
            4,
            snapshot4(["after-0", "after-1", "after-2", "after-3"]),
        );
        assert_eq!(texts(&pane.shown()), ["h2", "live-0", "live-1", "live-2"]);
        pane.input(b"x", Now::get());
        assert_eq!(pane.scroll_offset(), 0);
        assert_eq!(
            texts(&pane.shown()),
            ["after-0", "after-1", "after-2", "after-3"]
        );
    }
}

#[test]
fn partial_scroll_open_time_race_uses_atomic_daemon_screen_seamlessly() {
    use krill_proto::screen::{
        HistoryIdentity, HistoryScreen, HistoryViewRequest, HistoryViewRows, HistoryViewStatus,
    };
    let snapshot4 = |lines: [&str; 4]| {
        let mut ops = vec![Op::Reset { cols: 16, lines: 4 }];
        ops.extend((0u16..).zip(lines).map(|(line, t)| Op::Line {
            line,
            cells: row(t),
        }));
        ops
    };

    let mut pane = Pane::default();
    pane.link(
        SessionId(1),
        9,
        Vec::new(),
        input::FEAT_INPUT | krill_proto::screen::FEAT_HISTORY_VIEW,
        Now::get(),
    );
    update(
        &mut pane,
        1,
        snapshot4(["line-05", "line-06", "line-07", "line-08"]),
    );
    sent(out(&mut pane));

    // User scrolls up 2 lines while daemon is about to advance.
    pane.scroll(2);
    let frames = sent(out(&mut pane));
    let (k, b) = frames.last().unwrap();
    let req = HistoryViewRequest::decode(*k, b).unwrap();

    // Before HistoryViewRows arrives, live Updates advance self.view.screen to line-07..10.
    update(
        &mut pane,
        2,
        snapshot4(["line-07", "line-08", "line-09", "line-10"]),
    );
    assert_eq!(
        texts(&pane.shown()),
        ["line-07", "line-08", "line-09", "line-10"]
    );

    // Daemon's opening reply was snapshotted atomically at the earlier cutoff (hot[0]=line-04, screen[0]=line-05).
    let atomic = HistoryScreen {
        rows: vec![
            row("line-05"),
            row("line-06"),
            row("line-07"),
            row("line-08"),
        ],
        links: vec![Vec::new(); 4],
    };
    let reply = HistoryViewRows {
        req: req.req,
        view: 5,
        session: SessionId(1),
        epoch: [0; 3],
        status: HistoryViewStatus::Ready,
        identity: Some(HistoryIdentity {
            session: SessionId(1),
            source: Source::Hot,
            start_seq: Seq(0),
            end_seq: Seq(1),
            digest: [2; 32],
        }),
        skip: 0,
        total: 4,
        complete: true,
        rows: vec![row("line-04"), row("line-03")],
        screen: Some(atomic),
    };
    assert!(feed(&mut pane, &reply.encode().unwrap()).redraw);
    assert_eq!(
        texts(&pane.shown()),
        ["line-03", "line-04", "line-05", "line-06"],
        "atomic reply.screen must stitch cleanly to hot[0] with zero duplicate or skipped lines"
    );
    assert_eq!(pane.row(-1), Some(row("line-04")));
    assert_eq!(pane.row(0), Some(row("line-05")));

    // Returning to bottom resumes the already-advanced live screen.
    assert!(pane.scroll(isize::MIN));
    assert_eq!(pane.scroll_offset(), 0);
    assert_eq!(
        texts(&pane.shown()),
        ["line-07", "line-08", "line-09", "line-10"]
    );
}

#[test]
fn partial_scroll_freezes_legacy_prior_search_and_filters_narrowed_links() {
    use krill_proto::screen::Link;

    // 1. Legacy HistoryRequest / HistoryRows freezes bottom rows and filters links on narrow resize.
    let mut legacy = linked();
    let initial_ops = vec![
        Op::Reset { cols: 10, lines: 3 },
        Op::Line {
            line: 0,
            cells: row("abcd123456"),
        },
        Op::Links {
            line: 0,
            links: vec![
                Link {
                    column: 0,
                    cols: 4,
                    uri: "https://keep.test".into(),
                },
                Link {
                    column: 4,
                    cols: 6,
                    uri: "https://drop.test".into(),
                },
            ],
        },
        Op::Line {
            line: 1,
            cells: row("s1"),
        },
        Op::Line {
            line: 2,
            cells: row("s2"),
        },
    ];
    update(&mut legacy, 1, initial_ops);
    assert!(!legacy.scroll(1));
    answer(&mut legacy, 2, &[]);
    assert_eq!(texts(&legacy.shown()), ["h0", "abcd123456", "s1"]);
    assert_eq!(legacy.shown().links[1].len(), 2);

    // Live output arrives AND window narrows to cols = 5: bottom rows stay frozen and OOB link is filtered.
    update(
        &mut legacy,
        2,
        vec![
            Op::Reset { cols: 5, lines: 3 },
            Op::Line {
                line: 0,
                cells: row("new0"),
            },
            Op::Line {
                line: 1,
                cells: row("new1"),
            },
            Op::Line {
                line: 2,
                cells: row("new2"),
            },
        ],
    );
    assert_eq!(texts(&legacy.shown()), ["h0", "abcd123456", "s1"]);
    assert_eq!(legacy.shown().cols, 5);
    assert_eq!(legacy.shown().links[1].len(), 1);
    assert_eq!(legacy.shown().links[1][0].uri, "https://keep.test");
    assert_eq!(legacy.row(0), Some(row("abcd123456")));

    // Return to bottom resumes live screen.
    assert!(legacy.scroll(-1));
    assert_eq!(texts(&legacy.shown()), ["new0", "new1", "new2"]);

    // 2. Resumed cold `prior` rows freeze bottom viewport immediately on scroll.
    let mut resumed = Pane::<Vec<u8>>::default();
    resumed
        .show_cold(
            SessionId(1),
            Cold {
                screen: snapshot(["cold-1", "", ""]),
                history: vec![row("cold-0")],
            },
        )
        .unwrap();
    resumed.link(SessionId(2), 1, Vec::new(), input::FEAT_INPUT, Now::get());
    update(&mut resumed, 1, snapshot(["s0", "s1", "s2"]));
    assert!(resumed.scroll(1));
    assert_eq!(texts(&resumed.shown()), ["cold-1", "s0", "s1"]);
    update(&mut resumed, 2, snapshot(["live-0", "live-1", "live-2"]));
    assert_eq!(texts(&resumed.shown()), ["cold-1", "s0", "s1"]);
    assert_eq!(resumed.row(0), Some(row("s0")));
    assert!(resumed.scroll(-1));
    assert_eq!(texts(&resumed.shown()), ["live-0", "live-1", "live-2"]);

    // 3. Short-scrollback search view keeps bottom rows frozen across live updates.
    let mut searched = linked();
    update(&mut searched, 1, snapshot(["s0", "s1", "s2"]));
    searched.search.hist_req = Some(10);
    searched.search.hist_target = Some(SearchTarget {
        row: 0,
        column: 0,
        cols: 3,
    });
    let hit_reply = HistoryRows {
        req: 10,
        total: 1,
        pages: 0,
        skip: 0,
        rows: vec![row("hit")],
    };
    assert!(feed(&mut searched, &hit_reply.encode().unwrap()).redraw);
    assert_eq!(texts(&searched.shown()), ["hit", "s0", "s1"]);
    update(&mut searched, 2, snapshot(["next-0", "next-1", "next-2"]));
    assert_eq!(texts(&searched.shown()), ["hit", "s0", "s1"]);
    searched.clear_search();
    assert_eq!(texts(&searched.shown()), ["next-0", "next-1", "next-2"]);
}

/// A login shell may start an agent or switch providers without replacing its PTY.
/// Reattachment must refresh launch metadata before opening the screen stream.
#[test]
fn reattach_refreshes_agent_launch_after_shell_hook_and_rebind() {
    use krill_proto::screen::Attached;
    use std::os::unix::net::UnixListener;
    let dir = std::env::temp_dir().join(format!("pane-launch-refresh-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let socket = dir.join("screen.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let expected = vec![
        None,
        Some(AgentLaunch {
            profile: "claude".into(),
            permission: Permission::Manual,
        }),
        Some(AgentLaunch {
            profile: "codex".into(),
            permission: Permission::Yolo,
        }),
    ];
    let launches = expected.clone();
    let (release, keep_open) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        let handshake = || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            stream
                .write_all(
                    &ipc::ServerHello {
                        proto_min: ipc::PROTO_MIN,
                        proto_max: ipc::PROTO_MAX,
                        features: FEAT_SCREEN | FEAT_CONTROL | FEAT_AGENTS,
                        build: "test".into(),
                        instance_id: 7,
                    }
                    .encode()
                    .unwrap(),
                )
                .unwrap();
            let (kind, body) = read(&mut stream).unwrap();
            ipc::ClientHello::decode(kind, &body).unwrap();
            stream
        };
        for launch in launches {
            // Hooks may introduce or replace AgentLaunch without changing the PTY ID.
            let mut control = handshake();
            let (kind, body) = read(&mut control).unwrap();
            assert_eq!(
                Request::decode(kind, &body).unwrap(),
                Request::AgentLaunch {
                    session: SessionId(42)
                }
            );
            control
                .write_all(&Reply::AgentLaunch(launch).encode().unwrap())
                .unwrap();
            drop(control);
            let mut screen = handshake();
            let (kind, body) = read(&mut screen).unwrap();
            assert_eq!(
                Attach::decode(kind, &body).unwrap(),
                Attach {
                    session: SessionId(42),
                    stream: Stream::Screen { known: None }
                }
            );
            screen
                .write_all(
                    &Attached {
                        seq: Seq(0),
                        revision: Revision(0),
                    }
                    .encode()
                    .unwrap(),
                )
                .unwrap();
            // Keep the subscription alive through client socket setup (macOS setsockopt).
            keep_open.recv_timeout(Duration::from_secs(2)).unwrap();
        }
    });
    let target = HostTarget::remote("fixture", socket);
    for launch in expected {
        let linked = attach(&target, SessionId(42), None).unwrap();
        assert_eq!(linked.instance, 7);
        assert_eq!(linked.launch, launch);
        drop(linked);
        release.send(()).unwrap();
    }
    server.join().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn fresh_create_and_attach_with_launch_reuse_control_socket_without_extra_roundtrips() {
    use krill_proto::os::net::UnixListener;
    use krill_proto::screen::Attached;

    let dir = std::env::temp_dir().join(format!("mk-fast-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    let socket = dir.join("s.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let expected_agent = AgentLaunch {
        profile: "codex".into(),
        permission: Permission::Manual,
    };
    let server_agent = expected_agent.clone();
    let (release, keep_open) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        let handshake = || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            stream
                .write_all(
                    &ipc::ServerHello {
                        proto_min: ipc::PROTO_MIN,
                        proto_max: ipc::PROTO_MAX,
                        features: FEAT_SCREEN | FEAT_CONTROL | FEAT_AGENTS,
                        build: "test".into(),
                        instance_id: 11,
                    }
                    .encode()
                    .unwrap(),
                )
                .unwrap();
            let (kind, body) = read(&mut stream).unwrap();
            ipc::ClientHello::decode(kind, &body).unwrap();
            stream
        };

        // 1) Login shell: Create on socket #1 (zero AgentLaunch frames), Attach on socket #2.
        let mut control = handshake();
        let (kind, body) = read(&mut control).unwrap();
        assert!(matches!(
            Request::decode(kind, &body).unwrap(),
            Request::Create(Create {
                program: Program::Login,
                cols: 132,
                rows: 43,
                ..
            })
        ));
        control
            .write_all(
                &Reply::Created {
                    session: SessionId(77),
                    pid: 1001,
                }
                .encode()
                .unwrap(),
            )
            .unwrap();
        drop(control);

        let mut screen = handshake();
        let (kind, body) = read(&mut screen).unwrap();
        assert_eq!(
            Attach::decode(kind, &body).unwrap(),
            Attach {
                session: SessionId(77),
                stream: Stream::Screen { known: None }
            }
        );
        screen
            .write_all(
                &Attached {
                    seq: Seq(0),
                    revision: Revision(0),
                }
                .encode()
                .unwrap(),
            )
            .unwrap();
        keep_open.recv_timeout(Duration::from_secs(2)).unwrap();
        drop(screen);

        // 2) Agent session: Create + AgentLaunch share socket #3, Attach uses socket #4.
        let mut control = handshake();
        let (kind, body) = read(&mut control).unwrap();
        assert!(matches!(
            Request::decode(kind, &body).unwrap(),
            Request::Create(Create {
                program: Program::Agent { .. },
                cols: 132,
                rows: 43,
                ..
            })
        ));
        control
            .write_all(
                &Reply::Created {
                    session: SessionId(78),
                    pid: 1002,
                }
                .encode()
                .unwrap(),
            )
            .unwrap();
        let (kind, body) = read(&mut control).unwrap();
        assert_eq!(
            Request::decode(kind, &body).unwrap(),
            Request::AgentLaunch {
                session: SessionId(78)
            }
        );
        control
            .write_all(&Reply::AgentLaunch(Some(server_agent)).encode().unwrap())
            .unwrap();
        drop(control);

        let mut screen = handshake();
        let (kind, body) = read(&mut screen).unwrap();
        assert_eq!(
            Attach::decode(kind, &body).unwrap(),
            Attach {
                session: SessionId(78),
                stream: Stream::Screen { known: None }
            }
        );
        screen
            .write_all(
                &Attached {
                    seq: Seq(0),
                    revision: Revision(0),
                }
                .encode()
                .unwrap(),
            )
            .unwrap();
        keep_open.recv_timeout(Duration::from_secs(2)).unwrap();
    });

    let target = HostTarget::remote("fixture", socket);
    let login_create = Create {
        cwd: Vec::new(),
        cols: 132,
        rows: 43,
        program: Program::Login,
        account: None,
    };
    let (found, preloaded) = ensure_session_with_launch(&target, None, &login_create).unwrap();
    assert!(matches!(found, Found::Live(SessionId(77), true)));
    assert_eq!(preloaded, Some(PreloadedLaunch::new(None)));
    let linked = attach_with_launch(&target, SessionId(77), None, preloaded).unwrap();
    assert_eq!(linked.launch, None);
    drop(linked);
    release.send(()).unwrap();

    let agent_create = Create {
        cwd: Vec::new(),
        cols: 132,
        rows: 43,
        program: Program::Agent { id: "codex".into() },
        account: None,
    };
    let (found, preloaded) = ensure_session_with_launch(&target, None, &agent_create).unwrap();
    assert!(matches!(found, Found::Live(SessionId(78), true)));
    assert_eq!(
        preloaded,
        Some(PreloadedLaunch::new(Some(expected_agent.clone())))
    );
    let linked = attach_with_launch(&target, SessionId(78), None, preloaded).unwrap();
    assert_eq!(linked.launch, Some(expected_agent));
    drop(linked);
    release.send(()).unwrap();

    server.join().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn fresh_create_and_attach_with_launch_share_single_connection_when_supported() {
    use krill_proto::os::net::UnixListener;
    use krill_proto::screen::Attached;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let dir = std::env::temp_dir().join(format!("mk-single-conn-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    let socket = dir.join("s.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let accepted = Arc::new(AtomicUsize::new(0));
    let accepted_bg = Arc::clone(&accepted);
    let (release, keep_open) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        accepted_bg.fetch_add(1, Ordering::SeqCst);
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        stream
            .write_all(
                &ipc::ServerHello {
                    proto_min: ipc::PROTO_MIN,
                    proto_max: ipc::PROTO_MAX,
                    features: FEAT_SCREEN | FEAT_CONTROL | FEAT_AGENTS,
                    build: "test".into(),
                    instance_id: 21,
                }
                .encode()
                .unwrap(),
            )
            .unwrap();
        let (kind, body) = read(&mut stream).unwrap();
        ipc::ClientHello::decode(kind, &body).unwrap();

        let (kind, body) = read(&mut stream).unwrap();
        assert!(matches!(
            Request::decode(kind, &body).unwrap(),
            Request::Create(Create {
                program: Program::Login,
                ..
            })
        ));
        stream
            .write_all(
                &Reply::Created {
                    session: SessionId(91),
                    pid: 2001,
                }
                .encode()
                .unwrap(),
            )
            .unwrap();

        // Same stream transitions directly to ATTACH without a second accept/handshake.
        let (kind, body) = read(&mut stream).unwrap();
        assert_eq!(
            Attach::decode(kind, &body).unwrap(),
            Attach {
                session: SessionId(91),
                stream: Stream::Screen { known: None },
            }
        );
        stream
            .write_all(
                &Attached {
                    seq: Seq(0),
                    revision: Revision(0),
                }
                .encode()
                .unwrap(),
            )
            .unwrap();
        keep_open.recv_timeout(Duration::from_secs(2)).unwrap();
    });

    let target = HostTarget::remote("single-conn-fixture", socket);
    let login_create = Create {
        cwd: Vec::new(),
        cols: 80,
        rows: 24,
        program: Program::Login,
        account: None,
    };
    let (found, preloaded) = ensure_session_with_launch(&target, None, &login_create).unwrap();
    assert!(matches!(found, Found::Live(SessionId(91), true)));
    let linked = attach_with_launch(&target, SessionId(91), None, preloaded).unwrap();
    assert_eq!(linked.instance, 21);
    assert_eq!(
        accepted.load(Ordering::SeqCst),
        1,
        "Create + Attach must share 1 connection without a second handshake"
    );
    drop(linked);
    release.send(()).unwrap();
    server.join().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn closed_pane_with_stable_history_stops_fetches_and_supports_jump_to_bottom() {
    use krill_proto::screen::{
        Closed, HistoryIdentity, HistoryScreen, HistoryViewRequest, HistoryViewRows,
        HistoryViewStatus,
    };
    let snapshot4 = |lines: [&str; 4]| {
        let mut ops = vec![Op::Reset { cols: 16, lines: 4 }];
        ops.extend((0u16..).zip(lines).map(|(line, t)| Op::Line {
            line,
            cells: row(t),
        }));
        ops
    };

    let mut pane = Pane::default();
    pane.link(
        SessionId(1),
        9,
        Vec::new(),
        input::FEAT_INPUT | krill_proto::screen::FEAT_HISTORY_VIEW,
        Now::get(),
    );
    update(&mut pane, 1, snapshot4(["s0", "s1", "s2", "s3"]));
    sent(out(&mut pane));

    pane.scroll(2);
    let frames = sent(out(&mut pane));
    let req = HistoryViewRequest::decode(frames[0].0, &frames[0].1).unwrap();
    let reply = HistoryViewRows {
        req: req.req,
        view: 5,
        session: SessionId(1),
        epoch: [0; 3],
        status: HistoryViewStatus::Ready,
        identity: Some(HistoryIdentity {
            session: SessionId(1),
            source: Source::Hot,
            start_seq: Seq(0),
            end_seq: Seq(1),
            digest: [0; 32],
        }),
        skip: 0,
        total: 100,
        complete: false,
        rows: vec![row("h0"), row("h1")],
        screen: Some(HistoryScreen::from_screen(pane.screen())),
    };
    assert!(feed(&mut pane, &reply.encode().unwrap()).redraw);
    assert_eq!(pane.scroll_offset(), 2);

    // Start an in-flight upward scroll before the session closes.
    pane.scroll(50);
    assert_eq!(pane.history.offset, 52);
    assert_eq!(pane.scroll_offset(), 2);

    let closed_ev = feed(&mut pane, &Closed { seq: Seq(2) }.encode().unwrap());
    assert!(closed_ev.closed);
    assert_eq!(
        closed_ev.history_notice, None,
        "closing a session must freeze stable history silently"
    );
    assert!(pane.is_closed());
    assert_eq!(pane.scroll_offset(), 2);
    assert_eq!(pane.history.offset, 2);

    // Scrolling past cached rows or calling scroll_top on a closed pane must not accumulate phantom offset.
    assert!(!pane.scroll(50));
    pane.scroll_top();
    assert_eq!(pane.scroll_offset(), 2);
    assert_eq!(pane.history.offset, 2);

    // Stepping down works immediately without fighting phantom offset debt.
    assert!(pane.scroll(-1));
    assert_eq!(pane.scroll_offset(), 1);
    assert_eq!(texts(&pane.shown()), ["h0", "s0", "s1", "s2"]);

    // Jumping via scrollbar to an uncached offset keeps the current anchor instead of corrupting offset.
    assert!(!pane.scroll_to_offset(80, true));
    assert_eq!(pane.scroll_offset(), 1);
    assert_eq!(pane.history.offset, 1);

    // Jump to Bottom (`scroll_to_offset(0, false)`) must reset visible scroll offset and show final screen.
    assert!(pane.scroll_to_offset(0, false));
    assert_eq!(pane.scroll_offset(), 0);
    assert_eq!(texts(&pane.shown()), ["s0", "s1", "s2", "s3"]);
    assert!(
        !pane.finish_scroll_drag(),
        "already-bottom fixed pane must not report spurious drag cleanup"
    );

    // Cached rows remain scrollable on the closed pane, while uncached offsets stay bounded.
    assert!(pane.scroll(2));
    assert_eq!(pane.scroll_offset(), 2);
    assert_eq!(texts(&pane.shown()), ["h1", "h0", "s0", "s1"]);
    assert!(!pane.scroll(500));
    assert_eq!(pane.history.offset, 2);
}

#[test]
fn linking_same_session_after_cold_restores_live_scrollback_fetching() {
    use krill_proto::screen::HistoryViewRequest;

    for features in [
        input::FEAT_INPUT | krill_proto::screen::FEAT_HISTORY_VIEW,
        input::FEAT_INPUT,
    ] {
        let mut pane = Pane::<Vec<u8>>::default();
        pane.show_cold(
            SessionId(5),
            Cold {
                screen: snapshot(["cold-0", "cold-1", "cold-2"]),
                history: vec![row("cold-h0")],
            },
        )
        .unwrap();
        assert!(pane.is_cold());
        assert!(pane.history.fixed);

        // Reattaching to the same SessionId transitions Cold -> Live and must unlock scrollback fetching.
        pane.link(SessionId(5), 42, Vec::new(), features, Now::get());
        assert!(!pane.is_cold());
        assert!(!pane.history.fixed);
        update(&mut pane, 1, snapshot(["live-0", "live-1", "live-2"]));
        sent(out(&mut pane));

        pane.scroll(2);
        let frames = sent(out(&mut pane));
        assert_eq!(
            frames.len(),
            1,
            "live pane reattached from cold must fetch scrollback (features={features:#x})"
        );
        if features & krill_proto::screen::FEAT_HISTORY_VIEW != 0 {
            let req = HistoryViewRequest::decode(frames[0].0, &frames[0].1).unwrap();
            assert_eq!(req.view, 0);
        } else {
            let req = HistoryRequest::decode(frames[0].0, &frames[0].1).unwrap();
            assert_eq!(req.source, Source::Hot);
        }
    }
}

#[test]
fn copy_context_ignores_temporary_search_fixed_view_and_fetches_live_history() {
    use krill_proto::screen::Closed;

    let mut pane = linked();
    update(&mut pane, 1, snapshot(["live-1", "live-2", ""]));
    pane.search.hist_req = Some(10);
    pane.search.hist_target = Some(SearchTarget {
        row: 0,
        column: 0,
        cols: 4,
    });
    let search_reply = HistoryRows {
        req: 10,
        total: 1,
        pages: 0,
        skip: 0,
        rows: vec![row("ancient-hit")],
    };
    assert!(feed(&mut pane, &search_reply.encode().unwrap()).redraw);
    assert!(pane.history.fixed && pane.search.scrolled);
    let shown_before = pane.shown();
    sent(out(&mut pane));

    // Live copy_context must ask krilld for real recent history rather than stitching ancient search rows.
    assert_eq!(pane.copy_context(3).unwrap(), None);
    let frames = sent(out(&mut pane));
    assert_eq!(frames.len(), 1);
    let req = HistoryRequest::decode(frames[0].0, &frames[0].1).unwrap();
    assert_eq!(req.source, Source::Hot);

    let hot_reply = HistoryRows {
        req: req.req,
        skip: 0,
        total: 1,
        pages: 0,
        rows: vec![row("recent-0")],
    };
    let ev = feed(&mut pane, &hot_reply.encode().unwrap());
    assert_eq!(ev.clipboard.as_deref(), Some("recent-0\nlive-1\nlive-2"));
    assert_eq!(pane.shown(), shown_before);

    // If the session closes while still viewing a detached search window, never fabricate ancient rows as context.
    feed(&mut pane, &Closed { seq: Seq(2) }.encode().unwrap());
    assert_eq!(
        pane.copy_context(3).unwrap().as_deref(),
        Some("live-1\nlive-2")
    );
}

#[test]
fn search_hist_rows_does_not_highlight_wrong_row_when_target_exceeds_returned_slice() {
    let mut pane = linked();
    update(&mut pane, 1, snapshot(["s0", "s1", "s2"]));

    // Case 1: target.row (95) is newer than newest row in reply (49).
    pane.search.hist_req = Some(11);
    pane.search.hist_target = Some(SearchTarget {
        row: 95,
        column: 0,
        cols: 3,
    });
    let reply = HistoryRows {
        req: 11,
        total: 50,
        skip: 0,
        pages: 0,
        rows: vec![row("r48"), row("r49")],
    };
    assert!(feed(&mut pane, &reply.encode().unwrap()).redraw);
    assert_eq!(
        pane.highlight(),
        None,
        "out-of-range target.row must not saturate to highlight the newest row"
    );

    // Case 2: reply.total <= reply.skip.
    pane.search.hist_req = Some(12);
    pane.search.hist_target = Some(SearchTarget {
        row: 0,
        column: 0,
        cols: 2,
    });
    let empty_range = HistoryRows {
        req: 12,
        total: 5,
        skip: 5,
        pages: 0,
        rows: vec![row("r0")],
    };
    assert!(feed(&mut pane, &empty_range.encode().unwrap()).redraw);
    assert_eq!(pane.highlight(), None);
}

#[test]
fn clear_scrollback_and_unlink_cancel_pending_top_and_search_requests() {
    use krill_proto::search::{
        Direction, Hit, SearchRequest, SearchResult, Snapshot, Source as SearchSource,
    };

    // 1. clear_scrollback cancels in-flight top_request and search.pending.
    let mut pane = linked();
    update(&mut pane, 1, snapshot(["live-0", "live-1", "live-2"]));
    pane.scroll_top();
    let top_frames = sent(out(&mut pane));
    let top_req = HistoryRequest::decode(top_frames[0].0, &top_frames[0].1).unwrap();
    pane.clear_scrollback();
    sent(out(&mut pane));
    let late_top = HistoryRows {
        req: top_req.req,
        skip: 0,
        total: 10,
        pages: 0,
        rows: vec![row("old-top")],
    };
    assert!(!feed(&mut pane, &late_top.encode().unwrap()).redraw);
    assert_eq!(pane.scroll_offset(), 0);
    assert!(sent(out(&mut pane)).is_empty());

    pane.set_searchable(true);
    assert!(pane.search("live", Direction::Next));
    let search_frames = sent(out(&mut pane));
    let search_req = SearchRequest::decode(search_frames[0].0, &search_frames[0].1).unwrap();
    pane.clear_scrollback();
    sent(out(&mut pane));
    let late_search = SearchResult {
        req: search_req.req,
        snapshot: Snapshot::default(),
        total: 1,
        hit: Some(Hit {
            index: 0,
            source: SearchSource::Hot,
            row: 0,
            total_rows: 1,
            column: 0,
            cols: 4,
            cells: row("live"),
        }),
        wrapped: false,
        stale: false,
        incomplete: false,
        approximate: false,
    };
    assert!(!feed(&mut pane, &late_search.encode().unwrap()).redraw);
    assert!(sent(out(&mut pane)).is_empty());

    // 2. unlink cancels in-flight top_request.
    pane.scroll_top();
    let top_frames = sent(out(&mut pane));
    let top_req2 = HistoryRequest::decode(top_frames[0].0, &top_frames[0].1).unwrap();
    pane.unlink();
    assert!(pane.search.top_request.is_none());
    let late_top2 = HistoryRows {
        req: top_req2.req,
        skip: 0,
        total: 10,
        pages: 0,
        rows: vec![row("old-top-2")],
    };
    assert!(!feed(&mut pane, &late_top2.encode().unwrap()).redraw);
}

#[test]
fn stopped_stable_history_cache_unfreezes_when_resized_taller() {
    use krill_proto::screen::{
        HistoryIdentity, HistoryViewRequest, HistoryViewRows, HistoryViewStatus,
    };

    let mut pane = Pane::default();
    assert!(
        pane.link(
            SessionId(7),
            1,
            Vec::new(),
            input::FEAT_INPUT | krill_proto::screen::FEAT_HISTORY_VIEW,
            Now::get(),
        )
        .is_empty()
    );
    // Start with a 3-line viewport.
    update(&mut pane, 1, snapshot(["live-0", "live-1", "live-2"]));
    assert_eq!(pane.shown().lines, 3);
    sent(out(&mut pane));

    // First open the stable history view so total=30 is known, then jump deep to offset 20
    // where only rows 17..20 (3 rows) are cached for the 3-line viewport.
    pane.scroll(3);
    let frames = sent(out(&mut pane));
    let req0 = HistoryViewRequest::decode(frames[0].0, &frames[0].1).unwrap();
    let reply0 = HistoryViewRows {
        req: req0.req,
        view: 1,
        session: SessionId(7),
        epoch: [0; 3],
        status: HistoryViewStatus::Ready,
        identity: Some(HistoryIdentity {
            session: SessionId(7),
            source: Source::Hot,
            start_seq: Seq(0),
            end_seq: Seq(1),
            digest: [0; 32],
        }),
        skip: 0,
        total: 30,
        complete: false,
        rows: vec![row("hist-0"), row("hist-1"), row("hist-2")],
        screen: None,
    };
    assert!(feed(&mut pane, &reply0.encode().unwrap()).redraw);
    sent(out(&mut pane));

    pane.scroll(17);
    let frames = sent(out(&mut pane));
    let (kind, body) = frames.last().unwrap();
    let req = HistoryViewRequest::decode(*kind, body).unwrap();
    let reply = HistoryViewRows {
        req: req.req,
        view: 1,
        session: SessionId(7),
        epoch: [0; 3],
        status: HistoryViewStatus::Ready,
        identity: Some(HistoryIdentity {
            session: SessionId(7),
            source: Source::Hot,
            start_seq: Seq(0),
            end_seq: Seq(1),
            digest: [0; 32],
        }),
        skip: 17,
        total: 30,
        complete: false,
        rows: vec![row("hist-17"), row("hist-18"), row("hist-19")],
        screen: None,
    };
    assert!(feed(&mut pane, &reply.encode().unwrap()).redraw);
    assert_eq!(pane.scroll_offset(), 20);
    assert_eq!(pane.shown().lines, 3);
    assert_eq!(pane.shown().rows[0], row("hist-19"));

    // Stop the cache (simulating Invalidated/Capacity/Missing or closed pane).
    pane.history.stable.as_mut().unwrap().expire();
    assert!(pane.history.stable.as_ref().unwrap().is_stopped());

    // Resize viewport taller (3 -> 6 lines): rows 14..17 are missing and the stopped cache
    // cannot refetch them, so pane must NOT stay frozen at stale 3 lines.
    let mut ops = vec![Op::Reset { cols: 10, lines: 6 }];
    for line in 0..6u16 {
        ops.push(Op::Line {
            line,
            cells: row(&format!("new-{line}")),
        });
    }
    let ev = update(&mut pane, 2, ops);
    assert!(ev.redraw);
    assert_eq!(
        pane.shown().lines,
        6,
        "stopped stable_history cache must unfreeze and adopt taller viewport dimensions"
    );
    assert_eq!(pane.scroll_offset(), 3);
    assert_eq!(pane.shown().rows[0], row("hist-2"));
}

#[test]
fn read_normalizes_would_block_to_timed_out() {
    let (mut a, _b) = UnixStream::pair().unwrap();
    a.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
    let err = read(&mut a).unwrap_err();
    assert_eq!(
        err.kind(),
        io::ErrorKind::TimedOut,
        "socket read timeout must normalize WouldBlock to TimedOut, got {err:?}"
    );
}

#[test]
fn ensure_session_checks_list_before_hibernation_wake_for_live_sessions() {
    use krill_proto::control::{FEAT_HIBERNATION, Info, Program, Reply, Request};
    use std::os::unix::net::UnixListener;

    let dir = std::path::Path::new("/tmp").join(format!("mk-pl-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    let sock = dir.join("d.sock");
    let listener = UnixListener::bind(&sock).unwrap();

    let server = std::thread::spawn(move || {
        let hello = ipc::ServerHello {
            proto_min: ipc::PROTO_MIN,
            proto_max: ipc::PROTO_MAX,
            features: FEAT_CONTROL | FEAT_HIBERNATION | FEAT_RESUME,
            build: "test".into(),
            instance_id: 1,
        };
        let hello_bytes = hello.encode().unwrap();
        // 1st connection: daemon::connect's probe_watch handshake.
        let (mut probe, _) = listener.accept().unwrap();
        probe.write_all(&hello_bytes).unwrap();
        let (k, b) = ipc::read_frame(&mut probe).unwrap().unwrap();
        let _ = ipc::ClientHello::decode(k, &b).unwrap();
        drop(probe);

        // 2nd connection: actual control request stream.
        let (mut stream, _) = listener.accept().unwrap();
        stream.write_all(&hello_bytes).unwrap();
        let (k, b) = ipc::read_frame(&mut stream).unwrap().unwrap();
        let _ = ipc::ClientHello::decode(k, &b).unwrap();

        let (k, b) = ipc::read_frame(&mut stream).unwrap().unwrap();
        let req = Request::decode(k, &b).unwrap();
        assert_eq!(
            req,
            Request::List,
            "live session restore must query Request::List before Request::Hibernation"
        );
        let reply = Reply::Sessions(vec![Info {
            session: SessionId(42),
            pid: 123,
            status: None,
        }]);
        stream.write_all(&reply.encode().unwrap()).unwrap();
    });

    let paths = krill_proto::daemon::Paths {
        socket: sock,
        holder: dir.join("krill-holder"),
        krilld: dir.join("krilld"),
    };
    let create = Create {
        account: None,
        program: Program::Login,
        cwd: b"/tmp".to_vec(),
        cols: 80,
        rows: 24,
    };
    let (id, created) = ensure_live_session_in(&paths, Some(SessionId(42)), &create).unwrap();
    assert_eq!((id, created), (SessionId(42), false));
    server.join().unwrap();
    std::fs::remove_dir_all(&dir).ok();
}
