//! CLI·모바일·다른 호스트가 기본 계정을 바꾼 것을 스냅샷 차이로 알아채고, 실행 중 세션 정책에 맞춰
//! 알리거나 옮긴다. 이 앱의 요청([`krill_app_core::accounts::InAppSwitches`])과 데몬 자동전환은 제외한다.

use super::*;
use krill_app_core::hosts::HostId;
use krill_app_core::settings::RunningSessionSwitchPolicy;
use krill_proto::usage::{AccountsSnapshot, ProviderKind, SessionSwitchGroup, SessionSwitchPlan};

#[cfg(all(test, unix))]
mod tests;

/// 인앱 전환 표식 수명. 이보다 늦게 도착한 스냅샷은 외부 전환으로 본다.
const IN_APP_TTL: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ExternalSwitchReview {
    pub host: HostId,
    pub provider: ProviderKind,
    pub previous_account_id: String,
    pub next_account_id: String,
    pub next_account_label: String,
    pub plan: Option<SessionSwitchPlan>,
    pub auto_moved_count: usize,
    pub cant_move_count: usize,
    pub policy: RunningSessionSwitchPolicy,
}

impl ExternalSwitchReview {
    /// 새 계정으로 옮길 수 있는 세션.
    pub fn movable(&self) -> Vec<krill_proto::SessionId> {
        self.plan
            .iter()
            .flat_map(|p| &p.candidates)
            .filter(|c| {
                matches!(
                    c.group,
                    SessionSwitchGroup::OnPreviousAccount | SessionSwitchGroup::Elsewhere
                )
            })
            .map(|c| c.session)
            .collect()
    }

    /// 버튼이 있는 카드인가. 아니면 저절로 사라지는 안내다.
    pub fn actionable(&self) -> bool {
        match self.policy {
            RunningSessionSwitchPolicy::Keep => false,
            RunningSessionSwitchPolicy::Restart => self.cant_move_count > 0,
            RunningSessionSwitchPolicy::Ask => {
                !self.movable().is_empty() || self.cant_move_count > 0
            }
        }
    }

    /// 리뷰 모달(또는 일괄 전환)을 여는 버튼 라벨. 열 대상이 없으면 `None`.
    pub fn review_label(&self) -> Option<&'static str> {
        use krill_app_core::i18n::catalog::external_switch as text;
        let has_candidates = self.plan.as_ref().is_some_and(|p| !p.candidates.is_empty());
        match self.policy {
            RunningSessionSwitchPolicy::Ask if has_candidates || !self.movable().is_empty() => {
                Some(text::SWITCH_SESSIONS.get())
            }
            RunningSessionSwitchPolicy::Restart if self.cant_move_count > 0 && has_candidates => {
                Some(text::REVIEW_UNMOVED.get())
            }
            _ => None,
        }
    }

    pub fn title(&self) -> String {
        use krill_app_core::i18n::catalog::external_switch as text;
        let args = [
            ("provider", self.provider.display_name()),
            ("account", self.next_account_label.as_str()),
        ];
        match self.policy {
            RunningSessionSwitchPolicy::Keep => text::SWITCHED_KEEP.format(&args),
            RunningSessionSwitchPolicy::Restart if self.cant_move_count > 0 => {
                text::SWITCHED_CANT_MOVE.format(&[
                    ("account", self.next_account_label.as_str()),
                    ("n", &self.cant_move_count.to_string()),
                ])
            }
            RunningSessionSwitchPolicy::Restart if self.auto_moved_count > 0 => {
                text::SWITCHED_MOVED.format(&[
                    ("provider", self.provider.display_name()),
                    ("account", self.next_account_label.as_str()),
                    ("n", &self.auto_moved_count.to_string()),
                ])
            }
            _ => text::SWITCHED.format(&args),
        }
    }

    /// Ask 카드의 미이동 세션 요약.
    pub fn summary(&self) -> Option<String> {
        (self.policy == RunningSessionSwitchPolicy::Ask && self.actionable()).then(|| {
            krill_app_core::i18n::catalog::external_switch::SUMMARY.format(&[
                ("movable", &self.movable().len().to_string()),
                ("cant", &self.cant_move_count.to_string()),
            ])
        })
    }
}

#[derive(Default)]
pub(super) struct ExternalSwitchTracker {
    last_active: BTreeMap<(HostId, ProviderKind), String>,
    last_auto_switch_seq: BTreeMap<HostId, u64>,
    inspect_generations: BTreeMap<(HostId, ProviderKind), u64>,
    pub pending_review: Option<ExternalSwitchReview>,
}

impl ExternalSwitchTracker {
    pub(super) fn bump_inspect_generation(&mut self, host: &HostId, provider: ProviderKind) -> u64 {
        let entry = self
            .inspect_generations
            .entry((host.clone(), provider))
            .or_insert(0);
        *entry = entry.wrapping_add(1);
        *entry
    }

    pub(super) fn generation_for(&self, host: &HostId, provider: ProviderKind) -> u64 {
        self.inspect_generations
            .get(&(host.clone(), provider))
            .copied()
            .unwrap_or(0)
    }

    pub(super) fn is_current_inspect(
        &self,
        host: &HostId,
        provider: ProviderKind,
        generation: u64,
        next_account_id: &str,
    ) -> bool {
        self.generation_for(host, provider) == generation
            && self
                .last_active
                .get(&(host.clone(), provider))
                .is_none_or(|active| active == next_account_id)
    }

    /// 스냅샷의 활성 계정을 지난 관찰과 비교해 외부 전환만 돌려준다. 호스트·프로바이더의 첫 관찰은
    /// 기준만 잡는다. 같은 전환의 인앱 표식은 소비한다.
    pub fn detect(
        &mut self,
        host: &HostId,
        snap: &AccountsSnapshot,
        in_app: &mut Vec<(HostId, ProviderKind, String, Instant)>,
        now: Instant,
    ) -> Vec<ExternalSwitchReview> {
        in_app.retain(|(.., at)| now.saturating_duration_since(*at) < IN_APP_TTL);
        let last_seq = self.last_auto_switch_seq.get(host).copied();
        if let Some(max) = snap.advanced.history.iter().map(|r| r.sequence).max() {
            self.last_auto_switch_seq.insert(host.clone(), max);
        }
        let mut events = Vec::new();
        for provider in ProviderKind::ALL {
            let key = (host.clone(), provider);
            let Some(active) = snap
                .accounts
                .iter()
                .find(|a| a.provider == provider && a.active)
            else {
                if self.last_active.remove(&key).is_some() {
                    self.bump_inspect_generation(host, provider);
                }
                continue;
            };
            let Some(previous) = self.last_active.insert(key, active.id.clone()) else {
                continue;
            };
            if previous == active.id {
                continue;
            }
            // Any active-account transition supersedes earlier in-flight inspections for `(host, provider)`.
            self.bump_inspect_generation(host, provider);
            let matches = |(h, p, id, _): &(HostId, ProviderKind, String, Instant)| {
                h == host && *p == provider && *id == active.id
            };
            if let Some(i) = in_app.iter().position(matches) {
                in_app.remove(i);
                continue;
            }
            let automatic = snap
                .switched
                .iter()
                .any(|e| e.provider == provider && e.to_id == active.id)
                || snap.advanced.history.iter().any(|r| {
                    last_seq.is_none_or(|seq| r.sequence > seq)
                        && r.event.provider == provider
                        && r.event.to_id == active.id
                });
            if automatic {
                continue;
            }
            events.push(ExternalSwitchReview {
                host: host.clone(),
                provider,
                previous_account_id: previous,
                next_account_id: active.id.clone(),
                next_account_label: active.label.clone(),
                plan: None,
                auto_moved_count: 0,
                cant_move_count: 0,
                policy: RunningSessionSwitchPolicy::default(),
            });
        }
        events
    }
}

impl Shell {
    /// [`Self::apply_accounts_snapshot_for_host`]가 저장하기 전에 부른다.
    pub(super) fn observe_external_switches(
        &mut self,
        host: &HostId,
        snap: &AccountsSnapshot,
        cx: &mut Context<Self>,
    ) {
        let in_app = &mut cx
            .default_global::<krill_app_core::accounts::InAppSwitches>()
            .0;
        let events = self
            .external_switch
            .detect(host, snap, in_app, Instant::now());
        for review in events {
            self.inspect_external_switch(review, cx);
        }
    }

    fn inspect_external_switch(
        &mut self,
        mut review: ExternalSwitchReview,
        cx: &mut Context<Self>,
    ) {
        let generation = self
            .external_switch
            .bump_inspect_generation(&review.host, review.provider);
        review.policy = krill_app_core::settings::running_session_switch_policy(cx);
        let Some(target) = self.target_for_host(&review.host) else {
            self.settle_external_switch(review, cx);
            return;
        };
        let (host, provider, previous, next) = (
            review.host.clone(),
            review.provider,
            review.previous_account_id.clone(),
            review.next_account_id.clone(),
        );
        cx.spawn(async move |this, cx| {
            let plan = cx
                .background_executor()
                .spawn(async move {
                    krill_app_core::accounts::inspect_session_switches(
                        &target,
                        provider,
                        Some(previous),
                        next,
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                if !this.external_switch.is_current_inspect(
                    &host,
                    provider,
                    generation,
                    &review.next_account_id,
                ) {
                    return;
                }
                // 구 데몬·조회 실패도 기본 안내는 띄운다.
                review.plan = plan.ok();
                this.settle_external_switch(review, cx);
            })
            .ok();
        })
        .detach();
    }

    fn settle_external_switch(&mut self, mut review: ExternalSwitchReview, cx: &mut Context<Self>) {
        review.cant_move_count = review
            .plan
            .iter()
            .flat_map(|p| &p.candidates)
            .filter(|c| matches!(c.group, SessionSwitchGroup::CantMove(_)))
            .count();
        if review.policy == RunningSessionSwitchPolicy::Restart {
            let movable = review.movable();
            review.auto_moved_count = movable.len();
            self.switch_external_sessions(&review, movable, cx);
        }
        self.external_switch.pending_review = Some(review);
        cx.notify();
    }

    /// 외부 전환 카드의 [세션 전환]. 옮길 수 있는 세션을 한 번에 새 계정으로 인계한다.
    pub(super) fn open_external_switch_review(&mut self, cx: &mut Context<Self>) {
        let Some(review) = self.external_switch.pending_review.take() else {
            return;
        };
        match review.plan {
            Some(plan) if !plan.candidates.is_empty() => {
                self.open_session_switch_modal(review.host, plan, true, cx);
            }
            _ => {
                let movable = review.movable();
                self.switch_external_sessions(&review, movable, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn dismiss_external_switch(
        &mut self,
        review: &ExternalSwitchReview,
        cx: &mut Context<Self>,
    ) {
        if self.external_switch.pending_review.as_ref() == Some(review) {
            self.external_switch
                .bump_inspect_generation(&review.host, review.provider);
            self.external_switch.pending_review = None;
            cx.notify();
        }
    }

    fn switch_external_sessions(
        &mut self,
        review: &ExternalSwitchReview,
        sessions: Vec<krill_proto::SessionId>,
        cx: &mut Context<Self>,
    ) {
        if sessions.is_empty() {
            return;
        }
        let Some(target) = self.target_for_host(&review.host) else {
            return;
        };
        let (host, provider, account) = (
            review.host.clone(),
            review.provider,
            review.next_account_id.clone(),
        );
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    krill_app_core::accounts::switch_selected_sessions(
                        &target, provider, account, sessions, false,
                    )
                })
                .await;
            this.update(cx, |this, cx| match res {
                Ok(snap) => this.apply_accounts_snapshot_for_host(host, snap, cx),
                Err(e) => {
                    this.notice = Some(e);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod generation_tests {
    use super::*;
    use krill_proto::usage::{AccountInfo, Snapshot};

    fn snap_for(active: &str) -> AccountsSnapshot {
        let acct = |id: &str| AccountInfo {
            id: id.into(),
            provider: ProviderKind::Claude,
            label: id.to_uppercase(),
            email: None,
            profile_dir: format!("/tmp/{id}"),
            active: id == active,
            host_default: false,
            stale: false,
            usage: Snapshot::default(),
        };
        AccountsSnapshot {
            accounts: vec![acct("a"), acct("b"), acct("c")],
            ..AccountsSnapshot::default()
        }
    }

    #[test]
    fn tracker_generation_invalidates_stale_and_in_app_switches() {
        let mut tracker = ExternalSwitchTracker::default();
        let host = HostId::Remote("studio".into());
        let other_host = HostId::Local;
        let now = Instant::now();
        let mut in_app = Vec::new();

        assert!(
            tracker
                .detect(&host, &snap_for("a"), &mut in_app, now)
                .is_empty()
        );
        let ev1 = tracker.detect(&host, &snap_for("b"), &mut in_app, now);
        assert_eq!(ev1.len(), 1);
        let gen1 = tracker.bump_inspect_generation(&host, ProviderKind::Claude);
        assert!(tracker.is_current_inspect(&host, ProviderKind::Claude, gen1, "b"));

        // Different host/provider tracks its own independent generation.
        let other_gen = tracker.bump_inspect_generation(&other_host, ProviderKind::Claude);
        assert!(tracker.is_current_inspect(&other_host, ProviderKind::Claude, other_gen, "a"));

        // Newer switch invalidates gen1.
        let ev2 = tracker.detect(&host, &snap_for("c"), &mut in_app, now);
        assert_eq!(ev2.len(), 1);
        let gen2 = tracker.bump_inspect_generation(&host, ProviderKind::Claude);
        assert!(!tracker.is_current_inspect(&host, ProviderKind::Claude, gen1, "b"));
        assert!(tracker.is_current_inspect(&host, ProviderKind::Claude, gen2, "c"));

        // In-app switch also invalidates gen2 even though it emits no external review.
        in_app.push((host.clone(), ProviderKind::Claude, "a".into(), now));
        assert!(
            tracker
                .detect(&host, &snap_for("a"), &mut in_app, now)
                .is_empty()
        );
        assert!(!tracker.is_current_inspect(&host, ProviderKind::Claude, gen2, "c"));
    }

    #[cfg(unix)]
    #[gpui::test]
    fn overlapping_external_switch_ignores_stale_inspection_result(cx: &mut gpui::TestAppContext) {
        use crate::shell::tests::{open, state_path};
        use krill_proto::SessionId;
        use krill_proto::ipc::{ClientHello, ServerHello};
        use krill_proto::screen::Msg as _;
        use krill_proto::usage::{
            FEAT_ACCOUNT_SWITCH_CONTROL, FEAT_PROVIDER_DETAILS, FEAT_USAGE, SessionSwitchCandidate,
            UsageReply, UsageRequest,
        };
        use std::io::Write as _;
        use std::sync::Mutex;

        let root =
            std::env::temp_dir().join(format!("ext-switch-gen-guard-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        std::fs::create_dir_all(&root).unwrap();
        let socket = root.join("d.sock");
        let listener = krill_proto::os::net::UnixListener::bind(&socket).unwrap();
        let requests = Arc::new(Mutex::new(Vec::<UsageRequest>::new()));
        let seen = Arc::clone(&requests);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let _handled = (|| -> Option<()> {
                    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
                    let hello = ServerHello {
                        proto_min: ipc::PROTO_MIN,
                        proto_max: ipc::PROTO_MAX,
                        features: FEAT_USAGE | FEAT_PROVIDER_DETAILS | FEAT_ACCOUNT_SWITCH_CONTROL,
                        build: "synthetic".into(),
                        instance_id: 9_302,
                    };
                    stream.write_all(&hello.encode().ok()?).ok()?;
                    let (kind, body) = ipc::read_frame(&mut stream).ok()??;
                    let client = ClientHello::decode(kind, &body).ok()?;
                    let negotiated = ipc::negotiate(&hello, &client)?;
                    let (kind, body) = ipc::read_frame(&mut stream).ok()??;
                    let req = UsageRequest::decode(kind, &body).ok()?;
                    let reply = match &req {
                        UsageRequest::InspectSessionSwitches {
                            provider,
                            previous_account_id,
                            target_account_id,
                        } => UsageReply::SessionSwitchPlan(SessionSwitchPlan {
                            provider: *provider,
                            previous_account_id: previous_account_id.clone(),
                            target_account_id: target_account_id.clone(),
                            candidates: vec![SessionSwitchCandidate {
                                session: SessionId(1),
                                cwd: "/tmp".into(),
                                agent: "claude".into(),
                                current_account_id: previous_account_id.clone().unwrap_or_default(),
                                current_account_label: "PREV".into(),
                                busy: false,
                                group: SessionSwitchGroup::OnPreviousAccount,
                            }],
                        }),
                        _ => UsageReply::Accounts(AccountsSnapshot::default()),
                    };
                    seen.lock().ok()?.push(req);
                    stream
                        .write_all(&reply.for_features(negotiated.features).encode().ok()?)
                        .ok()
                })()
                .is_some();
            }
        });

        cx.update(|cx| cx.set_reduce_motion(true));
        let (view, cx) = open(cx, state_path("ext-switch-gen-guard"));
        cx.update(|_, cx| {
            krill_app_core::settings::set_running_session_switch_policy(
                RunningSessionSwitchPolicy::Restart,
                cx,
            );
        });
        let host = HostId::Remote("studio".into());
        view.update(cx, |s, cx| {
            s.host_targets.insert(
                host.clone(),
                krill_app_core::hosts::HostTarget::remote("studio", socket),
            );
            // Rapid overlapping external switches a -> b -> c before the first inspection completes.
            s.apply_accounts_snapshot_for_host(host.clone(), snap_for("a"), cx);
            s.apply_accounts_snapshot_for_host(host.clone(), snap_for("b"), cx);
            s.apply_accounts_snapshot_for_host(host.clone(), snap_for("c"), cx);
        });
        for _ in 0..8 {
            cx.executor().advance_clock(Duration::from_millis(100));
            cx.run_until_parked();
        }

        let recorded = requests.lock().unwrap().clone();
        assert!(
            !recorded.iter().any(|r| matches!(
                r,
                UsageRequest::SwitchSelectedSessions { account_id, .. } if account_id == "b"
            )),
            "stale a->b inspection must not auto-switch sessions to superseded account b: {recorded:?}"
        );
        assert!(
            recorded.iter().any(|r| matches!(
                r,
                UsageRequest::SwitchSelectedSessions { account_id, .. } if account_id == "c"
            )),
            "latest b->c inspection should settle and switch sessions to c: {recorded:?}"
        );
        view.read_with(cx, |s, _| {
            let review = s.external_switch.pending_review.as_ref().unwrap();
            assert_eq!(review.next_account_id, "c");
        });

        std::fs::remove_dir_all(&root).ok();
    }
}
