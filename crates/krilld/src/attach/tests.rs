use krill_proto::screen::{Color, Cursor, Flags, Link};

use super::*;

#[test]
fn capture_clock_limits_empty_attempts_but_preserves_idle_and_resync_fast_paths() {
    let now = Instant::now();
    let period = Duration::from_millis(8);
    let mut clock = CaptureClock::default();
    assert_eq!(clock.delay(now, period, false), Duration::ZERO);
    clock.mark(now); // capture 결과가 비어도 시도한 시간은 기록한다.
    assert_eq!(
        clock.delay(now + Duration::from_millis(3), period, false),
        Duration::from_millis(5)
    );
    clock.mark(now + period);
    assert_eq!(clock.delay(now + period, period, false), period);
    assert_eq!(clock.delay(now + period, period, true), Duration::ZERO);
    assert_eq!(
        clock.delay(now + Duration::from_millis(30), period, false),
        Duration::ZERO
    );
}

fn row(text: &str) -> Vec<Cell> {
    text.chars()
        .map(|ch| Cell {
            ch,
            ..Cell::default()
        })
        .collect()
}

fn screen(lines: &[&str]) -> Screen {
    let mut s = Screen::blank(20, u16::try_from(lines.len()).unwrap());
    s.rows = lines.iter().map(|l| row(l)).collect();
    s
}

/// `diff`를 클라이언트 쪽 `apply`로 적용하면 정확히 `next`가 된다. 연산 목록도 돌려준다.
fn roundtrip(prev: &Screen, next: &Screen) -> Vec<Op> {
    let ops = diff(prev, next);
    let mut got = prev.clone();
    got.apply(ops.clone()).unwrap();
    assert_eq!(&got, next);
    ops
}

#[test]
fn scroll_up_sends_shift_and_new_line_only() {
    let prev = screen(&["a", "b", "c", "d"]);
    let next = screen(&["b", "c", "d", "e"]);
    let ops = roundtrip(&prev, &next);
    assert_eq!(
        ops,
        vec![
            Op::Scroll(1),
            Op::Line {
                line: 3,
                cells: row("e")
            }
        ]
    );
}

#[test]
fn scroll_down_and_partial_changes() {
    let prev = screen(&["a", "b", "c", "d"]);
    let next = screen(&["x", "", "a", "B"]);
    let ops = roundtrip(&prev, &next);
    assert_eq!(ops[0], Op::Scroll(-2));
}

#[test]
fn no_shift_when_it_does_not_help() {
    let prev = screen(&["a", "", "", ""]);
    let next = screen(&["a", "b", "", ""]);
    let ops = roundtrip(&prev, &next);
    assert_eq!(
        ops,
        vec![Op::Line {
            line: 1,
            cells: row("b")
        }]
    );
    assert!(roundtrip(&next, &next).is_empty());
}

#[test]
fn size_change_and_cursor_and_attributes() {
    let prev = screen(&["a", "b"]);
    let mut next = Screen::blank(30, 3);
    next.rows[1] = vec![Cell {
        ch: '한',
        zerowidth: vec![],
        fg: Color::Indexed(1),
        bg: Color::Default,
        underline: Color::Indexed(2),
        flags: Flags::WIDE | Flags::UNDERLINE,
    }];
    next.cursor = Cursor {
        line: 2,
        column: 5,
        visible: false,
    };
    let ops = roundtrip(&prev, &next);
    assert_eq!(ops[0], Op::Reset { cols: 30, lines: 3 });
    let mut moved = next.clone();
    moved.cursor.column = 6;
    assert_eq!(roundtrip(&next, &moved), vec![Op::Cursor(moved.cursor)]);
}

/// 결정적 의사 난수 화면 쌍에서 diff → apply가 항상 같은 화면을 만든다.
#[test]
fn random_screens_roundtrip() {
    let mut x: u64 = 0x6d6b_0023;
    let mut next_u = |m: usize| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        usize::try_from(x % 1_000_003).unwrap() % m
    };
    let words = ["", "a", "bb", "한글", "ccc", "d"];
    for _ in 0..2_000 {
        let lines = 1 + next_u(8);
        let pick = |n: usize| words[n % words.len()];
        let a: Vec<&str> = (0..lines).map(|_| pick(next_u(6))).collect();
        let mut b: Vec<&str> = if next_u(2) == 0 {
            let k = next_u(lines);
            a[k..]
                .iter()
                .copied()
                .chain(std::iter::repeat_n("", k))
                .collect()
        } else {
            a.clone()
        };
        for _ in 0..next_u(3) {
            let i = next_u(lines);
            b[i] = pick(next_u(6));
        }
        roundtrip(&screen(&a), &screen(&b));
    }
}

fn link(column: u16, cols: u16, uri: &str) -> Link {
    Link {
        column,
        cols,
        uri: uri.into(),
    }
}

/// OWE-490: 제목·커서 모양·링크는 diff → apply로 똑같이 옮겨지고, 행 이동은 링크도 옮긴다.
#[test]
fn meta_ops_roundtrip() {
    let mut prev = screen(&["a", "b", "c", "d"]);
    prev.links[1] = vec![link(0, 1, "https://b/")];
    let mut next = screen(&["b", "c", "d", "e"]);
    next.links[0] = vec![link(0, 1, "https://b/")];
    next.title = "제목".into();
    next.cursor_style = CursorStyle {
        shape: krill_proto::screen::CursorShape::Underline,
        blink: false,
    };
    let ops = roundtrip(&prev, &next);
    assert_eq!(ops[0], Op::Title("제목".into()));
    assert!(ops.contains(&Op::Scroll(1)));
    assert!(
        !ops.iter().any(|o| matches!(o, Op::Links { .. })),
        "{ops:?}"
    );

    // 글자는 같고 링크만 바뀐 행은 Links만, 바뀐 행은 Line 뒤에 Links.
    let mut relinked = next.clone();
    relinked.links[0] = vec![link(0, 1, "https://c/")];
    relinked.rows[3] = row("E");
    relinked.links[3] = vec![link(0, 1, "https://e/")];
    let ops = roundtrip(&next, &relinked);
    assert_eq!(
        ops,
        vec![
            Op::Links {
                line: 0,
                links: vec![link(0, 1, "https://c/")]
            },
            Op::Line {
                line: 3,
                cells: row("E")
            },
            Op::Links {
                line: 3,
                links: vec![link(0, 1, "https://e/")]
            },
        ]
    );

    // 벨은 여러 번 울려도 한 번.
    let mut rang = relinked.clone();
    rang.bells += 3;
    assert_eq!(diff(&relinked, &rang), vec![Op::Bell]);
}

/// 스냅샷은 부가 정보를 기본값이 아닌 것만 싣고 벨은 싣지 않는다.
#[test]
fn snapshot_meta_and_filter() {
    let mut s = screen(&["a", ""]);
    s.title = "t".into();
    s.bells = 5;
    s.links[0] = vec![link(0, 1, "u")];
    let ops = snapshot(&s);
    assert!(ops.contains(&Op::Title("t".into())));
    assert!(!ops.contains(&Op::Bell));
    assert!(!ops.iter().any(|o| matches!(o, Op::CursorStyle(_))));
    let mut got = Screen::default();
    got.apply(ops.clone()).unwrap();
    assert_eq!(got.title, "t");
    assert_eq!(got.link_at(0, 0), Some("u"));
    // 구 클라이언트용으로 거르면 v1 연산만 남는다.
    assert!(ops.iter().filter(|o| !o.is_meta()).count() < ops.len());
}

/// OWE-586: 감시 연결 ping에 nonce를 되돌린 pong으로 답한다. 모르는 kind는 기존대로 거부한다.
#[test]
fn watch_answers_ping_with_pong() {
    use krill_proto::os::net::UnixStream;

    let (mut client, server) = UnixStream::pair().unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let worker = thread::spawn(move || watch(server, Some(std::process::id())));
    client
        .write_all(&krill_proto::daemon::ping(41).unwrap())
        .unwrap();
    let (kind, body) = krill_proto::ipc::read_frame(&mut client).unwrap().unwrap();
    assert_eq!(kind, krill_proto::daemon::PONG);
    assert_eq!(krill_proto::daemon::pong_nonce(kind, &body).unwrap(), 41);
    client
        .write_all(&krill_proto::ipc::encode_frame(0x7f, &[]).unwrap())
        .unwrap();
    let (kind, _) = krill_proto::ipc::read_frame(&mut client).unwrap().unwrap();
    assert_eq!(kind, krill_proto::screen::kind::REFUSED);
    drop(client);
    worker.join().unwrap().unwrap();
}

/// 앱 하트비트 ping이 예상 간격보다 [`APP_PING_LATE`](5초) 이상 늦을 때만 지연으로 본다. 첫 ping은 비교 대상이 없다.
#[test]
fn app_ping_late_only_beyond_interval_plus_threshold() {
    let t0 = Instant::now();
    let interval = krill_proto::daemon::INTERVAL;
    assert_eq!(ping_late(None, t0), None);
    assert_eq!(ping_late(Some(t0), t0 + interval), None);
    let just_under = interval + Duration::from_millis(4_999);
    assert_eq!(ping_late(Some(t0), t0 + just_under), None);
    assert_eq!(
        ping_late(Some(t0), t0 + interval + Duration::from_millis(5_500)),
        Some(Duration::from_millis(5_500))
    );

    // Isolated 5-15s App Nap jitter logs as Jitter; consecutive late pings or >=15s escalate to Stall.
    let mut tracker = AppPingTracker::default();
    assert_eq!(tracker.observe(t0), None);
    let t1 = t0 + interval + Duration::from_secs(6);
    assert_eq!(
        tracker.observe(t1),
        Some(PingLateLevel::Jitter {
            late: Duration::from_secs(6),
            streak: 1,
        })
    );
    // An on-time ping resets the streak.
    let t2 = t1 + interval;
    assert_eq!(tracker.observe(t2), None);
    let t3 = t2 + interval + Duration::from_secs(6);
    assert_eq!(
        tracker.observe(t3),
        Some(PingLateLevel::Jitter {
            late: Duration::from_secs(6),
            streak: 1,
        })
    );
    // Second consecutive late ping escalates to Stall warning.
    let t4 = t3 + interval + Duration::from_secs(6);
    assert_eq!(
        tracker.observe(t4),
        Some(PingLateLevel::Stall {
            late: Duration::from_secs(6),
            streak: 2,
        })
    );
    // On-time reset followed by a severe (>=15s) single-ping stall warns immediately.
    let t5 = t4 + interval;
    assert_eq!(tracker.observe(t5), None);
    let t6 = t5 + interval + Duration::from_secs(16);
    assert_eq!(
        tracker.observe(t6),
        Some(PingLateLevel::Stall {
            late: Duration::from_secs(16),
            streak: 1,
        })
    );
}

#[test]
fn bounded_scroll_candidates_reconstruct_tall_and_repeated_grids_exactly() {
    let texts: Vec<_> = (0..300).map(|row| format!("row-{row}")).collect();
    let borrowed: Vec<_> = texts.iter().map(String::as_str).collect();
    let previous = screen(&borrowed);
    for shift in [1, 19, 121, 299] {
        let mut next = previous.clone();
        next.rows.rotate_left(shift);
        for cells in next.rows.iter_mut().rev().take(shift) {
            *cells = row("new");
        }
        roundtrip(&previous, &next);
    }
    let repeated = screen(&["same", "same", "same", "other", "same", "same"]);
    roundtrip(
        &repeated,
        &screen(&["same", "other", "same", "same", "same", "new"]),
    );
}

#[test]
fn mobile_urgent_echo_sends_immediately_after_clock_mark_and_skips_empty_diff_mark() {
    use krill_proto::os::net::UnixStream;

    let (mut client, server) = UnixStream::pair().unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let conn = Conn {
        out: Mutex::new(server),
        resync: AtomicBool::new(false),
        echo: AtomicBool::new(false),
        gone: AtomicBool::new(false),
    };
    let t0 = Instant::now();
    let mut clock = CaptureClock::default();

    // 빈 diff 배치는 clock.mark를 찍지 않아야 직후 에코가 33ms 밀리지 않는다.
    let empty_at = t0 + Duration::from_millis(1);
    assert!(
        !sync_client(
            &conn,
            &mut clock,
            Revision(1),
            (Seq(1), false),
            Vec::new(),
            empty_at
        )
        .unwrap()
    );
    assert_eq!(clock.next_delay(empty_at, MOBILE_FRAME_MIN), Duration::ZERO);

    // 직전 프레임 전송으로 clock.mark가 찍힌 직후(1ms 뒤) 일반 출력은 32ms 대기한다.
    clock.mark(t0);
    let t1 = t0 + Duration::from_millis(1);
    assert_eq!(
        frame_delay(&conn, &clock, t1, MOBILE_FRAME_MIN, false),
        Duration::from_millis(32)
    );

    // 모바일 입력(0x13)이 Applied되어 echo = true가 되면 next_delay 대기 없이 0ms로 나간다.
    conn.echo.store(true, Ordering::Release);
    assert_eq!(
        frame_delay(&conn, &clock, t1, MOBILE_FRAME_MIN, false),
        Duration::ZERO
    );

    // 아직 화면 변경이 없는 빈 PTY 출력 배치에서는 프레임이 안 나가고 echo와 시계가 유지된다.
    assert!(
        !sync_client(
            &conn,
            &mut clock,
            Revision(2),
            (Seq(2), false),
            Vec::new(),
            t1
        )
        .unwrap()
    );
    assert!(conn.echo.load(Ordering::Acquire));
    assert_eq!(clock.last, Some(t0));

    // 실제 에코 diff 프레임이 나가면 0ms로 전송되고 echo가 false로 리셋되며 clock.mark가 갱신된다.
    let prev = screen(&["$ "]);
    let next = screen(&["$ a"]);
    let ops = diff(&prev, &next);
    assert!(sync_client(&conn, &mut clock, Revision(3), (Seq(3), false), ops, t1).unwrap());
    assert!(!conn.echo.load(Ordering::Acquire));
    assert_eq!(clock.last, Some(t1));

    let (kind, body) = krill_proto::ipc::read_frame(&mut client).unwrap().unwrap();
    assert_eq!(kind, krill_proto::screen::kind::UPDATE);
    let update = krill_proto::screen::Update::decode(kind, &body).unwrap();
    assert_eq!(update.revision, Revision(3));
    let mut got = prev;
    got.apply(update.ops).unwrap();
    assert_eq!(got, next);

    // 에코 직후 셸이 이어 쓴 프롬프트는 33ms가 아니라 FRAME_MIN(8ms) 뒤에 나간다.
    let t2 = t1 + Duration::from_millis(1);
    assert_eq!(
        frame_delay(&conn, &clock, t2, MOBILE_FRAME_MIN, false),
        Duration::from_millis(7)
    );
    // 그 다음 일반 출력 프레임부터는 다시 모바일 간격을 지킨다.
    let ops = diff(&next, &screen(&["$ a", "$ "]));
    assert!(sync_client(&conn, &mut clock, Revision(4), (Seq(4), false), ops, t2).unwrap());
    assert_eq!(
        frame_delay(&conn, &clock, t2, MOBILE_FRAME_MIN, false),
        MOBILE_FRAME_MIN
    );
}

#[test]
fn explicit_default_cursor_emits_delta_and_survives_snapshot_and_reset() {
    use krill_proto::screen::{Msg as _, Update, View, encode_update_with_cursor};
    let initial = screen(&["a"]);
    let mut explicit = initial.clone();
    explicit.cursor_explicit = true;
    assert_eq!(initial.cursor_style, explicit.cursor_style);
    assert!(diff(&initial, &explicit).contains(&Op::CursorStyle(CursorStyle::default())));
    for (previous, next, reconnect) in [
        (&initial, &explicit, false),
        (&explicit, &initial, false),
        (&initial, &explicit, true),
    ] {
        let ops = if reconnect {
            snapshot(next)
        } else {
            diff(previous, next)
        };
        let mut view = View {
            screen: previous.clone(),
            ..View::default()
        };
        for frame in
            encode_update_with_cursor(Revision(1), Seq(1), ops, Some(next.cursor_explicit)).unwrap()
        {
            let (kind, body) = krill_proto::ipc::read_frame(&mut frame.as_slice())
                .unwrap()
                .unwrap();
            view.apply(Update::decode(kind, &body).unwrap()).unwrap();
        }
        assert_eq!(view.screen, *next);
    }
}
