// UI interaction patterns referenced from Orca native-chat (MIT).
// Copyright (c) 2026 Lovecast Inc.
//! OWE-946 / MK-243: 데스크톱 `[Chat | Term]` 하이브리드 뷰 확장.
//!
//! 활성 세션의 PTY 연결(`Live`)을 끊지 않은 채 `Request::AgentHistory(Action::ChatPoll)`로
//! 정규화된 `ChatItem` 카드 스트림·인터랙티브 질문 카드·권한 승인 카드·하단 Live Activity Strip을
//! 렌더링하고 1-클릭으로 `[Chat | Term]` 양방향 전환을 제공한다.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use gpui::{
    AnyElement, AppContext as _, Context, InteractiveElement as _, IntoElement as _,
    ParentElement as _, SharedString, Styled as _, Subscription, Task, Window, div,
};
use gpui_component::Disableable as _;
use gpui_component::Sizable as _;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{InputEvent, Textarea, TextareaState};
use krill_app_core::i18n::catalog::chat as ctext;
use krill_app_core::ui;
use krill_proto::SessionId;
use krill_proto::agent_history::{
    Action, ChatItem, ChatItemKind, ChatPollSnapshot, ContextUsageSnapshot, Response,
};
use krill_proto::control::{Reply, Request};
use krill_proto::screen::Cell;

use super::{PaneId, Shell};

#[cfg(test)]
pub(super) type LaunchReadyHook =
    Arc<dyn Fn(SessionId) -> Result<(), super::handoff::FailKind> + Send + Sync>;

/// 채팅 상태의 키. 세션 ID는 데몬마다 따로 세므로 로컬과 원격 세션 번호가 겹친다.
pub(super) type ChatKey = (krill_app_core::hosts::HostId, SessionId);
pub(super) type BotKey = (krill_app_core::hosts::HostId, krill_proto::bots::BotId);

#[cfg(test)]
pub(super) fn local_key(session: SessionId) -> ChatKey {
    (krill_app_core::hosts::HostId::Local, session)
}

mod actions;
mod artifact_cards;
mod body;
mod bot_rows;
mod bot_work;
#[cfg(test)]
mod bot_work_tests;
mod catalog;
mod code_view;
mod composer;
mod decision_card;
#[cfg(test)]
mod direct_home_tests;
mod feed_marks;
mod images;
mod inline_visual;
mod keywords;
mod presentation;
mod prompt;
#[cfg(test)]
mod prompt_tests;
mod rate_limit;
pub(crate) mod selection_quote;
mod side_chat;
mod suggestions;
#[cfg(test)]
mod tests;
mod turn_diff;
#[cfg(test)]
mod ui_tests;
mod view;
pub(super) mod work_run;
mod worker_dock;
use actions::{RequestIdentity, Submission};
#[cfg(test)]
mod action_tests;
#[cfg(test)]
mod empty_provider_tests;
#[cfg(test)]
mod poll_tests;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ComposerModelItem {
    pub id: String,
    pub label: String,
    pub efforts: Vec<String>,
    pub default_effort: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "Tracks independent provider capability, loading, and rate-limit flags on ComposerMeta."
)]
pub(crate) struct ComposerMeta {
    pub model: Option<String>,
    pub model_label: Option<String>,
    pub current_model_id: Option<String>,
    pub effort: Option<String>,
    pub context_percent: Option<u8>,
    pub models: Vec<ComposerModelItem>,
    pub efforts: Vec<String>,
    pub supported: bool,
    pub effort_supported: bool,
    /// True while the daemon (or a pending provider switch) is still discovering models.
    pub models_loading: bool,
    /// Last model-list discovery error when `models` is empty and no longer loading.
    pub models_error: Option<String>,
    /// Populated ONLY when `supported == false` (never for normal-state helper prose).
    pub unavailable_reason: Option<String>,
    /// Populated ONLY when a `set_model` or `set_effort` call fails or returns `applied == false`.
    pub apply_error: Option<String>,
    /// True when the agent rejected an in-place model change and requires a session restart.
    pub restart_required: bool,
    /// The model ID requested when `restart_required` is true.
    pub requested_model: Option<String>,
    pub pending: bool,
    pub model_queued: bool,
    pub rate_limited: bool,
    pub live_prompt: Option<krill_proto::screen::prompt::PromptKind>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ComposerPopoverMode {
    ModelAndEffort,
    EffortOnly,
    Provider,
    BotAgent,
}

pub(crate) struct ModelPickerState {
    pub mode: ComposerPopoverMode,
    pub query: String,
    pub search_input: Option<gpui::Entity<gpui_component::input::InputState>>,
    pub _search_sub: Option<Subscription>,
    pub selected_idx: usize,
    pub list_scroll: gpui::ScrollHandle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ComposerApplyOp {
    Model,
    Effort,
}

#[derive(Default)]
pub(crate) struct ComposerRollbackSnapshot {
    pub model: Option<String>,
    pub model_label: Option<String>,
    pub current_model_id: Option<String>,
    pub effort: Option<String>,
    pub model_queued: bool,
}

#[derive(Default)]
pub(crate) struct ComposerApplyState {
    pub generation: u64,
    pub in_flight: Option<ComposerApplyOp>,
    pub optimistic_model: Option<String>,
    pub optimistic_label: Option<String>,
    pub optimistic_effort: Option<String>,
    pub rollback: Option<ComposerRollbackSnapshot>,
    pub queued_model: Option<String>,
    pub queued_effort: Option<String>,
    pub task: Option<Task<()>>,
}

pub(crate) const STOP_COOLDOWN: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StopCooldown {
    pub turn_since: u64,
    pub until: std::time::Instant,
}

/// Empirical P0-1 cancel key sequence: delegates directly to `krill_proto::agent::interrupt_sequence`
/// so desktop and daemon always share the single source of truth (no stale per-agent overrides).
pub(crate) fn chat_interrupt_sequence(agent: &str) -> &'static [u8] {
    krill_proto::agent::interrupt_sequence(agent)
}

pub(super) const MAX_DRAFT_ATTACHMENTS: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DraftAttachment {
    pub path: std::path::PathBuf,
    pub preview_path: Option<std::path::PathBuf>,
    pub display_name: String,
    pub byte_len: u64,
    pub is_image: bool,
}

impl DraftAttachment {
    pub(super) fn preview_path(&self) -> &std::path::Path {
        self.preview_path.as_deref().unwrap_or(&self.path)
    }

    /// Validates that `path` exists as a readable regular file and constructs a `DraftAttachment`.
    /// Returns `Err(display_name)` when the file cannot be read or is missing (CHAT-42).
    pub(super) fn from_path_checked(path: std::path::PathBuf) -> Result<Self, String> {
        use krill_proto::os::ffi::OsStrExt as _;
        let raw_bytes = path.as_os_str().as_bytes();
        let display_name = path
            .file_name()
            .map_or_else(
                || path.to_string_lossy().into_owned(),
                |name| name.to_string_lossy().into_owned(),
            )
            .chars()
            .filter(|ch| !ch.is_control())
            .collect::<String>();
        if raw_bytes.is_empty()
            || raw_bytes.iter().any(|&b| b < 0x20 || b == 0x7f)
            || display_name.is_empty()
        {
            return Err(display_name);
        }
        let meta = std::fs::metadata(&path).map_err(|_| display_name.clone())?;
        if meta.is_dir() {
            return Err(display_name);
        }
        let is_image = krill_term::paste::is_image_path(raw_bytes);
        Ok(Self {
            path,
            preview_path: None,
            display_name,
            byte_len: meta.len(),
            is_image,
        })
    }

    pub(super) fn from_path(path: std::path::PathBuf) -> Option<Self> {
        use krill_proto::os::ffi::OsStrExt as _;
        let raw_bytes = path.as_os_str().as_bytes();
        if raw_bytes.is_empty() || raw_bytes.iter().any(|&b| b < 0x20 || b == 0x7f) {
            return None;
        }
        let byte_len = match std::fs::metadata(&path) {
            Ok(meta) => {
                if meta.is_dir() {
                    return None;
                }
                meta.len()
            }
            Err(_) => 0,
        };
        let display_name = path
            .file_name()
            .map_or_else(
                || path.to_string_lossy().into_owned(),
                |name| name.to_string_lossy().into_owned(),
            )
            .chars()
            .filter(|ch| !ch.is_control())
            .collect::<String>();
        if display_name.is_empty() {
            return None;
        }
        let is_image = krill_term::paste::is_image_path(raw_bytes);
        Some(Self {
            path,
            preview_path: None,
            display_name,
            byte_len,
            is_image,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PendingStatus {
    Sending,
    /// Delivered & confirmed by daemon (`SendBotChatPrompt` `Ok`/`SessionStarted`), awaiting
    /// transcript echo — rendered as a normal optimistic user bubble without `"Queued"`.
    Submitted,
    Queued,
    ReviewRequired,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PendingChatPrompt {
    pub id: u64,
    pub origin_item: usize,
    pub submitted_payload: String,
    pub display_text: String,
    pub attachments: Vec<DraftAttachment>,
    pub status: PendingStatus,
    /// Epoch ms when the user submitted this prompt, used to anchor bot `ItemNote` rows when the
    /// incremental `ChatPoll` arrives without `ChatItem.at` before `SessionPromptHistory` syncs.
    pub submitted_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct QueuedChatPrompt {
    pub id: u64,
    pub display_text: String,
    pub submitted_payload: String,
    pub attachments: Vec<DraftAttachment>,
}

/// Grace window holding `turn_fold.live == true` across transient `Working -> Done` blips
/// so the last turn does not jump open/shut and flash spinners (`P0-2`).
pub(super) const FOLD_LIVE_HYSTERESIS: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum FoldLiveGrace {
    #[default]
    Idle,
    Holding {
        until: std::time::Instant,
    },
    Expired,
}

#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "SessionChatLog holds independent orthogonal lifecycle flags (bound, seeded, replace_on_next_poll, rate_limit_account_switched)"
)]
pub(crate) struct SessionChatLog {
    pub agent: String,
    pub offset: u64,
    pub bound: bool,
    pub base_index: usize,
    pub items: Vec<Arc<ChatItem>>,
    pub revision: u64,
    /// Bumped only when an in-place visual toggle changes existing rows' rendered height
    /// without changing row identity/count. Pure tail appends, prepends, and live ticks never
    /// bump this, preventing full-list `ListState::remeasure()` invalidations.
    pub(super) layout_revision: u64,
    /// Raw item indices whose rendered height changed in place (e.g. wrap/expand toggles).
    /// Re-measured individually via `ListState::remeasure_items` so unaffected rows keep
    /// their cached heights and scroll anchors stay rock-solid.
    pub(super) dirty_layout_rows: BTreeSet<usize>,
    pub meta: ComposerMeta,
    expanded_runs: BTreeSet<usize>,
    expanded_steps: BTreeSet<usize>,
    expanded_user_messages: BTreeSet<usize>,
    expanded_notices: BTreeSet<usize>,
    detailed_view: bool,
    expanded_replies: BTreeSet<usize>,
    more_actions: Option<usize>,
    wrapped_code: BTreeSet<(usize, usize)>,
    expanded_turn_diffs: BTreeSet<usize>,
    visual_source_mode: BTreeSet<(usize, usize)>,
    timing: work_run::WorkRunTimingState,
    /// Last displayed active `turn_elapsed_secs` notified to UI so 250ms ticks only repaint
    /// when the displayed second counter actually advances (`P0-2`).
    last_notified_elapsed_secs: Option<u64>,
    cached_feed: Option<Arc<work_run::DisplayFeed>>,
    pub answered: BTreeSet<String>,
    binding: (String, String),
    host: Option<krill_app_core::hosts::HostId>,
    epoch: u64,
    /// Incremented only on cross-binding resets (`/clear`, session switch, `replace_on_next_poll`).
    /// Preserved across same-binding resets so `ChatList::sync` keeps scrolled-up reader anchors.
    binding_epoch: u64,
    /// The first read for this log came from the end of the transcript.
    seeded: bool,
    /// Byte boundary of the oldest loaded row, while older rows remain on disk.
    earlier: Option<u64>,
    /// Set when `append_and_trim` drops head items, so `items[0]` no longer starts at turn 0.
    head_trimmed: bool,
    submissions: BTreeMap<String, Submission>,
    pub multi_selected: BTreeMap<String, BTreeSet<usize>>,
    consumed_user_indices: BTreeSet<usize>,
    pub queued_prompts: VecDeque<QueuedChatPrompt>,
    pub unread_from: Option<usize>,
    /// A bot chat's item changes and its newest owner turns (newest first).
    item_notes: (Vec<Arc<work_run::ItemNote>>, Vec<work_run::TurnStamp>),
    /// In a bot's chat, its items by number: replies are marked with the ones they are about.
    item_names: Option<Arc<feed_marks::ItemNames>>,
    /// Arrival timestamps (epoch ms) observed for live incremental `User` items whose wire payload
    /// omitted `item.at`, preventing bot `ItemNote` rows from jumping when a new prompt lands.
    observed_user_at_ms: BTreeMap<usize, u64>,
    /// Simple view groups settled activity under the prompt that started it.
    turn_fold: Option<work_run::TurnFold>,
    /// Hysteresis state holding `turn_fold.live == true` briefly across transient `Working -> Done` blips.
    fold_live_grace: FoldLiveGrace,
    /// Carried over across an in-place account switch: keep existing rows visible until the
    /// replacement session returns its first bound/non-empty transcript, then replace cleanly.
    pub(super) replace_on_next_poll: bool,
    /// Account ID active when `meta.rate_limited` first fired, for `#47079` switch detection.
    pub(super) rate_limited_account: Option<String>,
    /// True once the user switched accounts from the rate-limit banner (`#47079`).
    pub(super) rate_limit_account_switched: bool,
    /// Real-time context window usage captured from the latest transcript turn.
    pub context_usage: Option<ContextUsageSnapshot>,
    /// Epoch milliseconds when the latest turn finished, used for the prompt cache countdown pill.
    pub last_turn_completed_at_ms: Option<u64>,
    /// Since when a [direct Home](Shell::is_direct_bot_home) was seen with no turn running.
    pub direct_idle_since_ms: Option<u64>,
}

impl SessionChatLog {
    fn request_before(&self, abs_idx: usize) -> Option<&str> {
        let before = self.items.get(..abs_idx.checked_sub(self.base_index)?)?;
        let item = before
            .iter()
            .rev()
            .find(|item| item.kind == ChatItemKind::User)?;
        let prompt = krill_proto::bots::strip_bot_prompt_wrappers(&item.text).unwrap_or(&item.text);
        (!work_run::is_context_cleared_marker(prompt)
            && work_run::parse_inbound_notice(prompt).is_none()
            && !bot_rows::is_orchestration_mail_prompt(prompt))
        .then_some(prompt)
    }

    fn display_feed(&mut self) -> Arc<work_run::DisplayFeed> {
        Arc::clone(self.cached_feed.get_or_insert_with(|| {
            if self.items.is_empty() && self.item_notes.0.is_empty() {
                work_run::DisplayFeed::empty()
            } else {
                let feed = work_run::DisplayFeed::project_with_turn_stamps(
                    self.base_index,
                    &self.items,
                    self.unread_from,
                    &self.item_notes.0,
                    &self.item_notes.1,
                    &self.observed_user_at_ms,
                    self.turn_fold.as_ref(),
                );
                Arc::new(match &self.item_names {
                    Some(names) => feed.marked(names),
                    None => feed,
                })
            }
        }))
    }

    /// Makes this a bot's chat, whose replies are marked with the items in `names`.
    fn set_item_names(&mut self, names: Arc<feed_marks::ItemNames>) {
        if self.item_names.as_ref() != Some(&names) {
            self.item_names = Some(names);
            self.cached_feed = None;
            self.revision = self.revision.wrapping_add(1);
        }
    }

    /// Shows a bot's item changes between the turns of its chat (Orca's item note rows).
    pub(super) fn set_item_notes(
        &mut self,
        notes: Vec<Arc<work_run::ItemNote>>,
        turns: Vec<work_run::TurnStamp>,
    ) -> bool {
        if self.item_notes.0 != notes || self.item_notes.1 != turns {
            self.item_notes = (notes, turns);
            self.cached_feed = None;
            self.revision = self.revision.wrapping_add(1);
            true
        } else {
            false
        }
    }

    /// Configures turn bars and settled-turn folding (`Some((live, fold_settled))`) or disables.
    #[cfg(test)]
    pub(super) fn set_turn_fold(&mut self, config: Option<(bool, bool)>) -> bool {
        self.fold_live_grace = FoldLiveGrace::Idle;
        self.apply_turn_fold(config)
    }

    fn apply_turn_fold(&mut self, config: Option<(bool, bool)>) -> bool {
        let next = config.map(|(live, fold_settled)| work_run::TurnFold {
            live,
            fold_settled,
            expanded: self
                .turn_fold
                .as_ref()
                .map(|f| f.expanded.clone())
                .unwrap_or_default(),
        });
        if self.turn_fold == next {
            false
        } else {
            self.turn_fold = next;
            self.cached_feed = None;
            self.revision = self.revision.wrapping_add(1);
            true
        }
    }

    /// Configures turn folding with a brief hysteresis grace when dropping `live` from `true` to
    /// `false`, returning `(changed, wake_after)` so transient `Working <-> Done` blips do not
    /// collapse and reopen the last turn (`P0-2`).
    pub(super) fn set_turn_fold_with_hysteresis(
        &mut self,
        desired_live: bool,
        fold_settled: bool,
        allow_hysteresis: bool,
        now: std::time::Instant,
    ) -> (bool, Option<Duration>) {
        if desired_live {
            self.fold_live_grace = FoldLiveGrace::Idle;
            return (self.apply_turn_fold(Some((true, fold_settled))), None);
        }
        let was_live = self.turn_fold.as_ref().is_some_and(|f| f.live);
        if was_live && allow_hysteresis {
            match self.fold_live_grace {
                FoldLiveGrace::Idle => {
                    self.fold_live_grace = FoldLiveGrace::Holding {
                        until: now + FOLD_LIVE_HYSTERESIS,
                    };
                    let changed = self.apply_turn_fold(Some((true, fold_settled)));
                    return (changed, Some(FOLD_LIVE_HYSTERESIS));
                }
                FoldLiveGrace::Holding { until } if now < until => {
                    let changed = self.apply_turn_fold(Some((true, fold_settled)));
                    return (changed, Some(until.saturating_duration_since(now)));
                }
                FoldLiveGrace::Holding { .. } | FoldLiveGrace::Expired => {
                    self.fold_live_grace = FoldLiveGrace::Idle;
                }
            }
        } else {
            self.fold_live_grace = FoldLiveGrace::Idle;
        }
        (self.apply_turn_fold(Some((false, fold_settled))), None)
    }

    pub(super) fn expire_fold_live_grace(&mut self) {
        if matches!(self.fold_live_grace, FoldLiveGrace::Holding { .. }) {
            self.fold_live_grace = FoldLiveGrace::Expired;
        }
    }

    /// Opens or closes the work folded behind the turn the prompt at `user_abs_idx` started.
    pub(super) fn toggle_turn(&mut self, user_abs_idx: usize) -> bool {
        if let Some(fold) = self.turn_fold.as_mut() {
            if !fold.expanded.remove(&user_abs_idx) {
                fold.expanded.insert(user_abs_idx);
            }
            self.cached_feed = None;
            self.revision = self.revision.wrapping_add(1);
            true
        } else {
            false
        }
    }

    pub(super) fn sync_timing(
        &mut self,
        agent_state: krill_proto::control::AgentState,
        now: std::time::Instant,
    ) {
        let feed = self.display_feed();
        self.timing.sync(&feed, agent_state, now);
    }

    pub(super) fn turn_elapsed_secs(&self, now: std::time::Instant) -> Option<u64> {
        self.timing.turn_elapsed_secs(now)
    }

    pub(super) fn run_elapsed_secs(
        &self,
        run_start: usize,
        now: std::time::Instant,
    ) -> Option<u64> {
        self.timing.elapsed_secs(run_start, now)
    }

    fn is_run_expanded(&self, span: work_run::RawSpan) -> bool {
        self.expanded_runs.range(span.range()).next().is_some()
    }

    pub(super) fn bump_layout_revision(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.layout_revision = self.layout_revision.wrapping_add(1);
        self.dirty_layout_rows.clear();
    }

    pub(super) fn mark_row_layout_dirty(&mut self, abs_idx: usize) {
        self.revision = self.revision.wrapping_add(1);
        self.dirty_layout_rows.insert(abs_idx);
    }

    fn toggle_run(&mut self, span: work_run::RawSpan) {
        let range = span.range();
        let before = self.expanded_runs.len();
        self.expanded_runs.retain(|idx| !range.contains(idx));
        if self.expanded_runs.len() == before {
            self.expanded_runs.insert(span.start());
        }
        // Diff-splice in `ChatList::sync` handles the expanded/collapsed run slice directly
        // without invalidating cached heights across the whole transcript.
        self.revision = self.revision.wrapping_add(1);
        self.cached_feed = None;
    }

    fn is_step_expanded(&self, abs_idx: usize) -> bool {
        self.expanded_steps.contains(&abs_idx)
    }

    fn toggle_step(&mut self, abs_idx: usize) {
        if !self.expanded_steps.remove(&abs_idx) {
            self.expanded_steps.insert(abs_idx);
        }
        self.mark_row_layout_dirty(abs_idx);
    }

    pub(super) fn is_user_message_expanded(&self, abs_idx: usize) -> bool {
        self.expanded_user_messages.contains(&abs_idx)
    }

    pub(super) fn toggle_user_message(&mut self, abs_idx: usize) {
        if !self.expanded_user_messages.remove(&abs_idx) {
            self.expanded_user_messages.insert(abs_idx);
        }
        self.mark_row_layout_dirty(abs_idx);
    }

    pub(super) fn is_notice_expanded(&self, abs_idx: usize) -> bool {
        self.expanded_notices.contains(&abs_idx)
    }

    pub(super) fn toggle_notice(&mut self, abs_idx: usize) {
        if !self.expanded_notices.remove(&abs_idx) {
            self.expanded_notices.insert(abs_idx);
        }
        self.mark_row_layout_dirty(abs_idx);
    }

    pub(super) fn is_code_wrapped(&self, abs_idx: usize, code_idx: usize) -> bool {
        self.wrapped_code.contains(&(abs_idx, code_idx))
    }

    pub(super) fn toggle_code_wrap(&mut self, abs_idx: usize, code_idx: usize) {
        let key = (abs_idx, code_idx);
        if !self.wrapped_code.remove(&key) {
            self.wrapped_code.insert(key);
        }
        self.mark_row_layout_dirty(abs_idx);
    }

    pub(super) fn is_turn_diff_expanded(&self, abs_idx: usize) -> bool {
        self.expanded_turn_diffs.contains(&abs_idx)
    }

    pub(super) fn toggle_turn_diff(&mut self, abs_idx: usize) {
        if !self.expanded_turn_diffs.remove(&abs_idx) {
            self.expanded_turn_diffs.insert(abs_idx);
        }
        self.mark_row_layout_dirty(abs_idx);
    }

    pub(super) fn is_visual_source_mode(&self, abs_idx: usize, code_idx: usize) -> bool {
        self.visual_source_mode.contains(&(abs_idx, code_idx))
    }

    pub(super) fn toggle_visual_source_mode(&mut self, abs_idx: usize, code_idx: usize) {
        let key = (abs_idx, code_idx);
        if !self.visual_source_mode.remove(&key) {
            self.visual_source_mode.insert(key);
        }
        self.mark_row_layout_dirty(abs_idx);
    }

    /// Another agent took the chat over: the models and the model name are not its own.
    fn switch_agent(&mut self, agent: String) {
        self.agent = agent;
        self.meta.models.clear();
        self.meta.model_label = None;
        self.meta.models_loading = true;
        self.meta.models_error = None;
    }

    pub(super) fn reset_transcript(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.binding_epoch = self.binding_epoch.wrapping_add(1);
        self.replace_on_next_poll = false;
        self.items.clear();
        self.base_index = 0;
        self.seeded = false;
        self.earlier = None;
        self.head_trimmed = false;
        self.meta = ComposerMeta::default();
        self.answered.clear();
        self.expanded_runs.clear();
        self.expanded_steps.clear();
        self.expanded_user_messages.clear();
        self.expanded_notices.clear();
        self.expanded_replies.clear();
        self.dirty_layout_rows.clear();
        self.more_actions = None;
        self.turn_fold = None;
        self.fold_live_grace = FoldLiveGrace::Idle;
        self.wrapped_code.clear();
        self.expanded_turn_diffs.clear();
        self.visual_source_mode.clear();
        self.timing.clear();
        self.last_notified_elapsed_secs = None;
        self.cached_feed = None;
        self.multi_selected.clear();
        self.submissions.clear();
        self.consumed_user_indices.clear();
        self.observed_user_at_ms.clear();
        self.queued_prompts.clear();
        self.unread_from = None;
        self.context_usage = None;
        self.last_turn_completed_at_ms = None;
    }

    /// Snapshot stamp invalidated whenever transcript items, indexing, or visual toggles change.
    pub(super) fn content_stamp(&self) -> ChatContentStamp {
        (self.epoch, self.revision, self.base_index, self.items.len())
    }

    /// Returns `true` when `self.items` starts at turn 0 of the conversation (neither paginated
    /// nor head-trimmed), so counting `User` items yields exact 0-based turn indices.
    pub(super) fn has_turn_zero(&self) -> bool {
        if self.earlier.is_some() || self.head_trimmed {
            return false;
        }
        if self.seeded {
            self.base_index <= CHAT_BASE_ORIGIN
        } else {
            self.base_index == 0
        }
    }

    /// Returns the 0-based conversation turn index containing `abs_idx` (counting `User` items).
    /// Returns `None` when the log does not start at turn 0 (paginated or head-trimmed) or when
    /// no preceding `User` item exists at or before `abs_idx`.
    pub(super) fn turn_index_for_abs_idx(&self, abs_idx: usize) -> Option<u32> {
        if !self.has_turn_zero() {
            return None;
        }
        let rel = abs_idx.checked_sub(self.base_index)?;
        if rel >= self.items.len() {
            return None;
        }
        let mut turn: Option<u32> = None;
        for (idx, item) in self.items.iter().enumerate() {
            if item.kind == ChatItemKind::User {
                turn = Some(match turn {
                    None => 0,
                    Some(t) => t.saturating_add(1),
                });
            }
            if idx == rel {
                return turn;
            }
        }
        None
    }

    /// Shifts every absolute-index-keyed collection by `+delta` when `base_index` moves up to
    /// `CHAT_BASE_ORIGIN` (`CHAT-9`).
    pub(super) fn rebase_by(&mut self, delta: usize) {
        if delta == 0 {
            return;
        }
        self.consumed_user_indices = std::mem::take(&mut self.consumed_user_indices)
            .into_iter()
            .map(|idx| idx.saturating_add(delta))
            .collect();
        self.observed_user_at_ms = std::mem::take(&mut self.observed_user_at_ms)
            .into_iter()
            .map(|(idx, ts)| (idx.saturating_add(delta), ts))
            .collect();
        self.answered = std::mem::take(&mut self.answered)
            .into_iter()
            .map(|k| rebase_tool_key(&k, delta))
            .collect();
        self.submissions = std::mem::take(&mut self.submissions)
            .into_iter()
            .map(|(k, v)| (rebase_tool_key(&k, delta), v))
            .collect();
        self.multi_selected = std::mem::take(&mut self.multi_selected)
            .into_iter()
            .map(|(k, v)| (rebase_tool_key(&k, delta), v))
            .collect();
        self.expanded_runs = std::mem::take(&mut self.expanded_runs)
            .into_iter()
            .map(|idx| idx.saturating_add(delta))
            .collect();
        self.expanded_steps = std::mem::take(&mut self.expanded_steps)
            .into_iter()
            .map(|idx| idx.saturating_add(delta))
            .collect();
        self.expanded_user_messages = std::mem::take(&mut self.expanded_user_messages)
            .into_iter()
            .map(|idx| idx.saturating_add(delta))
            .collect();
        self.expanded_notices = std::mem::take(&mut self.expanded_notices)
            .into_iter()
            .map(|idx| idx.saturating_add(delta))
            .collect();
        self.expanded_replies = std::mem::take(&mut self.expanded_replies)
            .into_iter()
            .map(|idx| idx.saturating_add(delta))
            .collect();
        self.dirty_layout_rows = std::mem::take(&mut self.dirty_layout_rows)
            .into_iter()
            .map(|idx| idx.saturating_add(delta))
            .collect();
        self.more_actions = self.more_actions.map(|idx| idx.saturating_add(delta));
        self.wrapped_code = std::mem::take(&mut self.wrapped_code)
            .into_iter()
            .map(|(idx, code)| (idx.saturating_add(delta), code))
            .collect();
        self.expanded_turn_diffs = std::mem::take(&mut self.expanded_turn_diffs)
            .into_iter()
            .map(|idx| idx.saturating_add(delta))
            .collect();
        self.visual_source_mode = std::mem::take(&mut self.visual_source_mode)
            .into_iter()
            .map(|(idx, code)| (idx.saturating_add(delta), code))
            .collect();
        if let Some(unread) = self.unread_from.as_mut() {
            *unread = unread.saturating_add(delta);
        }
        if let Some(fold) = self.turn_fold.as_mut() {
            fold.expanded = std::mem::take(&mut fold.expanded)
                .into_iter()
                .map(|idx| idx.saturating_add(delta))
                .collect();
        }
        self.timing.rebase(delta);
    }

    pub(super) fn prepend_earlier(&mut self, older: Vec<ChatItem>, next_earlier: Option<u64>) {
        let count = older.len();
        self.items.splice(0..0, older.into_iter().map(Arc::new));
        self.base_index = self.base_index.saturating_sub(count);
        self.earlier = next_earlier;
        self.cached_feed = None;
        self.revision = self.revision.wrapping_add(1);
    }

    pub(super) fn append_and_trim(&mut self, incoming: Vec<ChatItem>, max_kept: usize) {
        if incoming.is_empty() {
            return;
        }
        self.items.extend(incoming.into_iter().map(Arc::new));
        self.cached_feed = None;
        if self.items.len() > max_kept {
            let excess = self.items.len() - max_kept;
            let old_base = self.base_index;
            let base = old_base.saturating_add(excess);
            let old_run_abs_start = work_run::straddling_run_rel_start(&self.items, excess)
                .map(|run_rel| old_base.saturating_add(run_rel));
            if let Some(old_start) = old_run_abs_start
                && self.expanded_runs.range(old_start..base).next().is_some()
            {
                self.expanded_runs.insert(base);
            }
            self.items.drain(0..excess);
            self.base_index = base;
            self.earlier = None;
            self.head_trimmed = true;
            let retained: BTreeSet<_> = self
                .items
                .iter()
                .enumerate()
                .map(|(index, item)| format!("{}:{}", item.tool_id, base + index))
                .collect();
            self.expanded_runs.retain(|index| *index >= base);
            self.expanded_steps.retain(|index| *index >= base);
            self.expanded_user_messages.retain(|index| *index >= base);
            self.expanded_notices.retain(|index| *index >= base);
            self.expanded_replies.retain(|index| *index >= base);
            self.more_actions = self.more_actions.filter(|idx| *idx >= base);
            if let Some(fold) = &mut self.turn_fold {
                fold.expanded.retain(|index| *index >= base);
            }
            self.wrapped_code.retain(|(index, _)| *index >= base);
            self.expanded_turn_diffs.retain(|index| *index >= base);
            self.visual_source_mode.retain(|(index, _)| *index >= base);
            self.consumed_user_indices.retain(|index| *index >= base);
            self.observed_user_at_ms.retain(|index, _| *index >= base);
            self.timing.migrate_head_drain(old_run_abs_start, base);
            self.answered.retain(|key| retained.contains(key));
            self.multi_selected.retain(|key, _| retained.contains(key));
            self.submissions.retain(|key, _| retained.contains(key));
        }
    }
}

pub(super) fn is_user_prompt_foldable(text: &str) -> bool {
    text.chars().count() > 600 || text.lines().count() > 8
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RowAnchorKind {
    Item,
    QuestionBatch,
    WorkRun,
    TimeDivider,
    UnreadDivider,
    ContextCleared,
    HarnessSwitch,
    ContextRollover,
    BotCard,
    Notice,
    ItemNote,
    TurnBar,
}

fn row_anchor_kind(row: &work_run::DisplayRow) -> RowAnchorKind {
    match row {
        work_run::DisplayRow::Item { .. } => RowAnchorKind::Item,
        work_run::DisplayRow::QuestionBatch { .. } => RowAnchorKind::QuestionBatch,
        work_run::DisplayRow::WorkRun(_) => RowAnchorKind::WorkRun,
        work_run::DisplayRow::TimeDivider { .. } => RowAnchorKind::TimeDivider,
        work_run::DisplayRow::UnreadDivider { .. } => RowAnchorKind::UnreadDivider,
        work_run::DisplayRow::ContextCleared { .. } => RowAnchorKind::ContextCleared,
        work_run::DisplayRow::HarnessSwitch { .. } => RowAnchorKind::HarnessSwitch,
        work_run::DisplayRow::ContextRollover { .. } => RowAnchorKind::ContextRollover,
        work_run::DisplayRow::BotCard { .. } => RowAnchorKind::BotCard,
        work_run::DisplayRow::Notice { .. } => RowAnchorKind::Notice,
        work_run::DisplayRow::ItemNote { .. } => RowAnchorKind::ItemNote,
        work_run::DisplayRow::TurnBar { .. } => RowAnchorKind::TurnBar,
    }
}

fn row_content_fingerprint(row: &work_run::DisplayRow) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    std::mem::discriminant(row).hash(&mut hasher);
    match row {
        work_run::DisplayRow::Item { item, .. } => {
            std::mem::discriminant(&item.kind).hash(&mut hasher);
            item.tool_id.hash(&mut hasher);
            item.tool_name.hash(&mut hasher);
            item.text.hash(&mut hasher);
            item.translated_text.hash(&mut hasher);
            item.at.hash(&mut hasher);
        }
        work_run::DisplayRow::QuestionBatch { items } => {
            items.len().hash(&mut hasher);
            for (_, item) in items {
                item.tool_id.hash(&mut hasher);
                item.text.hash(&mut hasher);
            }
        }
        work_run::DisplayRow::WorkRun(run) => {
            run.steps.len().hash(&mut hasher);
            run.latest_detail.hash(&mut hasher);
            run.translated_fingerprint.hash(&mut hasher);
            run.changed_files.hash(&mut hasher);
            run.diff_added.hash(&mut hasher);
            run.diff_deleted.hash(&mut hasher);
        }
        work_run::DisplayRow::TimeDivider { at_ms, .. } => {
            at_ms.hash(&mut hasher);
        }
        work_run::DisplayRow::UnreadDivider { .. }
        | work_run::DisplayRow::ContextCleared { .. } => {}
        work_run::DisplayRow::HarnessSwitch { label, .. } => {
            label.hash(&mut hasher);
        }
        work_run::DisplayRow::ContextRollover { label, summary, .. } => {
            label.hash(&mut hasher);
            summary.hash(&mut hasher);
        }
        work_run::DisplayRow::BotCard { card, .. } => {
            card.search_text().hash(&mut hasher);
        }
        work_run::DisplayRow::Notice { notice, .. } => {
            std::mem::discriminant(&notice.kind).hash(&mut hasher);
            notice.from.hash(&mut hasher);
            notice.detail.hash(&mut hasher);
        }
        work_run::DisplayRow::ItemNote { note, .. } => {
            note.at_ms.hash(&mut hasher);
            note.item_uid.hash(&mut hasher);
            note.title.hash(&mut hasher);
            note.detail.hash(&mut hasher);
        }
        work_run::DisplayRow::TurnBar {
            worked_secs,
            folds,
            expanded,
            ..
        } => {
            worked_secs.hash(&mut hasher);
            folds.hash(&mut hasher);
            expanded.hash(&mut hasher);
        }
    }
    hasher.finish()
}

fn rows_same_layout(a: &work_run::DisplayRow, b: &work_run::DisplayRow) -> bool {
    match (a, b) {
        (
            work_run::DisplayRow::Item {
                abs_idx: a_idx,
                item: a_item,
            },
            work_run::DisplayRow::Item {
                abs_idx: b_idx,
                item: b_item,
            },
        ) => {
            a_idx == b_idx
                && (Arc::ptr_eq(a_item, b_item)
                    || (a_item.kind == b_item.kind
                        && a_item.tool_id == b_item.tool_id
                        && a_item.text.len() == b_item.text.len()
                        && a_item.text == b_item.text
                        && a_item.translated_text == b_item.translated_text))
        }
        (
            work_run::DisplayRow::QuestionBatch { items: a_items },
            work_run::DisplayRow::QuestionBatch { items: b_items },
        ) => {
            a_items.len() == b_items.len()
                && a_items
                    .iter()
                    .zip(b_items.iter())
                    .all(|((ai, ait), (bi, bit))| {
                        ai == bi && (Arc::ptr_eq(ait, bit) || ait.text == bit.text)
                    })
        }
        (work_run::DisplayRow::WorkRun(a_run), work_run::DisplayRow::WorkRun(b_run)) => {
            a_run.span == b_run.span
                && a_run.steps.len() == b_run.steps.len()
                && a_run.latest_detail == b_run.latest_detail
                && a_run.translated_fingerprint == b_run.translated_fingerprint
                && a_run.changed_files == b_run.changed_files
                && a_run.diff_added == b_run.diff_added
                && a_run.diff_deleted == b_run.diff_deleted
        }
        (
            work_run::DisplayRow::TimeDivider {
                abs_idx: a_idx,
                at_ms: a_at,
            },
            work_run::DisplayRow::TimeDivider {
                abs_idx: b_idx,
                at_ms: b_at,
            },
        ) => a_idx == b_idx && a_at == b_at,
        (
            work_run::DisplayRow::UnreadDivider {
                first_abs_idx: a_idx,
            },
            work_run::DisplayRow::UnreadDivider {
                first_abs_idx: b_idx,
            },
        )
        | (
            work_run::DisplayRow::ContextCleared { abs_idx: a_idx },
            work_run::DisplayRow::ContextCleared { abs_idx: b_idx },
        ) => a_idx == b_idx,
        (
            work_run::DisplayRow::HarnessSwitch {
                abs_idx: a_idx,
                label: a_label,
            },
            work_run::DisplayRow::HarnessSwitch {
                abs_idx: b_idx,
                label: b_label,
            },
        ) => a_idx == b_idx && a_label == b_label,
        (
            work_run::DisplayRow::ContextRollover {
                abs_idx: a_idx,
                label: a_label,
                summary: a_summary,
            },
            work_run::DisplayRow::ContextRollover {
                abs_idx: b_idx,
                label: b_label,
                summary: b_summary,
            },
        ) => a_idx == b_idx && a_label == b_label && a_summary == b_summary,
        (
            work_run::DisplayRow::BotCard {
                abs_idx: a_idx,
                card: a_card,
            },
            work_run::DisplayRow::BotCard {
                abs_idx: b_idx,
                card: b_card,
            },
        ) => a_idx == b_idx && (Arc::ptr_eq(a_card, b_card) || a_card == b_card),
        (
            work_run::DisplayRow::Notice {
                abs_idx: a_idx,
                notice: a_notice,
            },
            work_run::DisplayRow::Notice {
                abs_idx: b_idx,
                notice: b_notice,
            },
        ) => a_idx == b_idx && (Arc::ptr_eq(a_notice, b_notice) || a_notice == b_notice),
        (
            work_run::DisplayRow::ItemNote {
                anchor_abs_idx: a_idx,
                note: a_note,
            },
            work_run::DisplayRow::ItemNote {
                anchor_abs_idx: b_idx,
                note: b_note,
            },
        ) => a_idx == b_idx && (Arc::ptr_eq(a_note, b_note) || a_note == b_note),
        (
            work_run::DisplayRow::TurnBar {
                user_abs_idx: a_idx,
                worked_secs: a_secs,
                folds: a_folds,
                expanded: a_exp,
                ..
            },
            work_run::DisplayRow::TurnBar {
                user_abs_idx: b_idx,
                worked_secs: b_secs,
                folds: b_folds,
                expanded: b_exp,
                ..
            },
        ) => a_idx == b_idx && a_secs == b_secs && a_folds == b_folds && a_exp == b_exp,
        _ => false,
    }
}

struct PivotAnchor {
    span: work_run::RawSpan,
    kind: RowAnchorKind,
    same_kind_ordinal: usize,
    screen_y: gpui::Pixels,
}

struct ReaderAnchor {
    span: work_run::RawSpan,
    kind: RowAnchorKind,
    same_kind_ordinal: usize,
    old_ix: usize,
    offset_in_item: gpui::Pixels,
    fingerprint: u64,
    pivots: Vec<PivotAnchor>,
}

fn snapshot_reader_anchor_with_pivots(
    prev: &[work_run::DisplayRow],
    top: gpui::ListOffset,
    list_state: &gpui::ListState,
) -> Option<ReaderAnchor> {
    let row = prev.get(top.item_ix)?;
    let span = row.span();
    let kind = row_anchor_kind(row);
    let same_kind_ordinal = prev
        .get(..top.item_ix)
        .unwrap_or(&[])
        .iter()
        .filter(|r| r.span() == span && row_anchor_kind(r) == kind)
        .count();
    let viewport = list_state.viewport_bounds();
    let mut pivots = Vec::new();
    if viewport.size.height > gpui::px(0.) {
        for (ix, candidate) in prev.iter().enumerate().skip(top.item_ix + 1) {
            let Some(bounds) = list_state.bounds_for_item(ix) else {
                break;
            };
            if bounds.top() >= viewport.bottom() {
                break;
            }
            let p_span = candidate.span();
            let p_kind = row_anchor_kind(candidate);
            let p_ord = prev
                .get(..ix)
                .unwrap_or(&[])
                .iter()
                .filter(|r| r.span() == p_span && row_anchor_kind(r) == p_kind)
                .count();
            pivots.push(PivotAnchor {
                span: p_span,
                kind: p_kind,
                same_kind_ordinal: p_ord,
                screen_y: bounds.top() - viewport.top(),
            });
            if pivots.len() >= 16 {
                break;
            }
        }
    }
    Some(ReaderAnchor {
        span,
        kind,
        same_kind_ordinal,
        old_ix: top.item_ix,
        offset_in_item: top.offset_in_item,
        fingerprint: row_content_fingerprint(row),
        pivots,
    })
}

fn find_exact_row_anchor(
    next: &[work_run::DisplayRow],
    span: work_run::RawSpan,
    kind: RowAnchorKind,
    same_kind_ordinal: usize,
) -> Option<usize> {
    let mut exact_seen = 0usize;
    let mut last_exact: Option<usize> = None;
    for (ix, row) in next.iter().enumerate() {
        if row.span() == span && row_anchor_kind(row) == kind {
            if exact_seen == same_kind_ordinal {
                return Some(ix);
            }
            exact_seen += 1;
            last_exact = Some(ix);
        }
    }
    last_exact
}

/// Resolves a previously captured reader anchor against `next`.
/// Returns `(new_ix, preserve_pixel_offset)`.
fn resolve_reader_anchor(
    next: &[work_run::DisplayRow],
    anchor: &ReaderAnchor,
    allow_content_fallback: bool,
) -> Option<(usize, bool)> {
    if next.is_empty() {
        return None;
    }
    if let Some(ix) =
        find_exact_row_anchor(next, anchor.span, anchor.kind, anchor.same_kind_ordinal)
    {
        return Some((ix, true));
    }

    if let Some(ix) = next.iter().position(|row| {
        row_anchor_kind(row) == anchor.kind
            && row.span().start() < anchor.span.end()
            && anchor.span.start() < row.span().end()
    }) {
        // Only reuse the raw pixel offset when the row's start boundary did not
        // expand upward (e.g., straddling fold absorbing earlier rows above it).
        let keep_offset = next[ix].span().start() == anchor.span.start();
        return Some((ix, keep_offset));
    }

    if allow_content_fallback {
        let mut best: Option<(usize, usize)> = None;
        for (ix, row) in next.iter().enumerate() {
            if row_anchor_kind(row) == anchor.kind
                && row_content_fingerprint(row) == anchor.fingerprint
            {
                let dist = ix.abs_diff(anchor.old_ix);
                if best.is_none_or(|(_, best_dist)| dist < best_dist) {
                    best = Some((ix, dist));
                }
            }
        }
        if let Some((ix, _)) = best {
            return Some((ix, true));
        }
    }

    if let Some(ix) = next
        .iter()
        .position(|row| row.span().end() > anchor.span.start())
    {
        return Some((ix, false));
    }

    Some((next.len() - 1, false))
}

const CHAT_LIST_OVERDRAW: gpui::Pixels = gpui::px(960.);
const MINIMAP_MAX_PIPS: usize = 16;

pub(super) fn sampled_minimap_turns(
    user_turns: &[(usize, usize, gpui::SharedString)],
) -> Vec<(usize, usize, gpui::SharedString)> {
    if user_turns.len() <= MINIMAP_MAX_PIPS {
        user_turns.to_vec()
    } else {
        (0..MINIMAP_MAX_PIPS)
            .filter_map(|i| {
                let idx = (i * (user_turns.len() - 1)) / (MINIMAP_MAX_PIPS - 1);
                user_turns.get(idx).cloned()
            })
            .collect()
    }
}

pub(super) fn active_minimap_turn_for_scroll(
    user_turns: &[(usize, usize, gpui::SharedString)],
    scroll_top_row: usize,
) -> Option<usize> {
    if user_turns.len() < 4 {
        return None;
    }
    if user_turns.len() <= MINIMAP_MAX_PIPS {
        return user_turns
            .iter()
            .rfind(|(_, row_ix, _)| *row_ix <= scroll_top_row)
            .or_else(|| user_turns.first())
            .map(|(n, _, _)| *n);
    }
    let last = user_turns.len() - 1;
    let mut active: Option<usize> = None;
    for i in 0..MINIMAP_MAX_PIPS {
        let idx = (i * last) / (MINIMAP_MAX_PIPS - 1);
        if let Some((turn_num, row_ix, _)) = user_turns.get(idx) {
            if i == 0 || *row_ix <= scroll_top_row {
                active = Some(*turn_num);
            } else {
                break;
            }
        }
    }
    active
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ChatScrollVisual {
    following_tail: bool,
    near_top: bool,
    active_minimap_turn: Option<usize>,
}

struct ChatScrollObserver {
    feed: Arc<work_run::DisplayFeed>,
    base_index: usize,
    last_visual: ChatScrollVisual,
    #[cfg(test)]
    scroll_events: usize,
    #[cfg(test)]
    notifies: usize,
}

fn compute_chat_scroll_visual(
    feed: &work_run::DisplayFeed,
    base_index: usize,
    top_row: usize,
    following_tail: bool,
) -> ChatScrollVisual {
    let near_top = match feed.get(top_row) {
        Some(row) => row.span().start().saturating_sub(base_index) < CHAT_PRELOAD_ITEMS / 2,
        None => feed.is_empty(),
    };
    let active_minimap_turn = active_minimap_turn_for_scroll(feed.user_turns(), top_row);
    ChatScrollVisual {
        following_tail,
        near_top,
        active_minimap_turn,
    }
}

/// Hands a live turn's one spinner to the line docked above the composer while the turn's header
/// is scrolled out of the feed. A list that follows its tail reports no row bounds, so the header
/// notes where it painted and the feed compares that with its viewport after each layout.
#[derive(Default)]
struct LiveHeaderProbe {
    painted: std::cell::Cell<Option<gpui::Bounds<gpui::Pixels>>>,
    off_screen: std::cell::Cell<bool>,
}

struct ChatList {
    host: krill_app_core::hosts::HostId,
    feed: Arc<work_run::DisplayFeed>,
    pending_len: usize,
    pending_rev: u64,
    layout_revision: u64,
    epoch: u64,
    binding_epoch: u64,
    state: gpui::ListState,
    scroll_obs: std::rc::Rc<std::cell::RefCell<ChatScrollObserver>>,
    live_header: std::rc::Rc<LiveHeaderProbe>,
}

impl ChatList {
    #[expect(
        clippy::too_many_arguments,
        reason = "ChatList::new mirrors every tracked sync stamp directly from the log"
    )]
    fn new(
        host: krill_app_core::hosts::HostId,
        session: SessionId,
        feed: &Arc<work_run::DisplayFeed>,
        pending_len: usize,
        pending_rev: u64,
        layout_revision: u64,
        epoch: u64,
        binding_epoch: u64,
        owner: gpui::WeakEntity<Shell>,
    ) -> Self {
        let base_index = feed.rows().first().map_or(0, |r| r.span().start());
        let state = gpui::ListState::new(
            feed.len() + pending_len,
            gpui::ListAlignment::Bottom,
            CHAT_LIST_OVERDRAW,
        );
        state.set_follow_mode(gpui::FollowMode::Tail);
        let initial_visual = compute_chat_scroll_visual(
            feed,
            base_index,
            state.logical_scroll_top().item_ix,
            state.is_following_tail(),
        );
        let scroll_obs = std::rc::Rc::new(std::cell::RefCell::new(ChatScrollObserver {
            feed: Arc::clone(feed),
            base_index,
            last_visual: initial_visual,
            #[cfg(test)]
            scroll_events: 0,
            #[cfg(test)]
            notifies: 0,
        }));
        let scroll_obs_for_handler = std::rc::Rc::clone(&scroll_obs);
        let scroll_key = (host.clone(), session);
        // Only notify Shell when scroll crosses a visual/chrome transition boundary
        // (following_tail, near_top preload trigger, or active minimap turn), eliminating
        // 60-120Hz full-window re-render storms during trackpad scrolling.
        state.set_scroll_handler(move |ev, _, cx| {
            let (changed, entered_near_top) = {
                let mut obs = scroll_obs_for_handler.borrow_mut();
                #[cfg(test)]
                {
                    obs.scroll_events = obs.scroll_events.saturating_add(1);
                }
                let prev = obs.last_visual;
                let next = compute_chat_scroll_visual(
                    &obs.feed,
                    obs.base_index,
                    ev.visible_range.start,
                    ev.is_following_tail,
                );
                if next == prev {
                    (false, false)
                } else {
                    obs.last_visual = next;
                    #[cfg(test)]
                    {
                        obs.notifies = obs.notifies.saturating_add(1);
                    }
                    (true, next.near_top && !prev.near_top)
                }
            };
            if changed {
                let retry_key = scroll_key.clone();
                owner
                    .update(cx, |this, cx| {
                        if entered_near_top {
                            this.reset_earlier_chat_retries(&retry_key);
                        }
                        cx.notify();
                    })
                    .ok();
            }
        });
        Self {
            host,
            feed: Arc::clone(feed),
            pending_len,
            pending_rev,
            layout_revision,
            epoch,
            binding_epoch,
            state,
            scroll_obs,
            live_header: std::rc::Rc::default(),
        }
    }

    #[cfg(all(test, unix))]
    fn test_scroll_obs(
        feed: &Arc<work_run::DisplayFeed>,
    ) -> std::rc::Rc<std::cell::RefCell<ChatScrollObserver>> {
        let base_index = feed.rows().first().map_or(0, |r| r.span().start());
        std::rc::Rc::new(std::cell::RefCell::new(ChatScrollObserver {
            feed: Arc::clone(feed),
            base_index,
            last_visual: ChatScrollVisual::default(),
            scroll_events: 0,
            notifies: 0,
        }))
    }

    fn set_base_index(&self, base_index: usize) {
        let mut obs = self.scroll_obs.borrow_mut();
        obs.base_index = base_index;
        obs.last_visual = compute_chat_scroll_visual(
            &obs.feed,
            base_index,
            self.state.logical_scroll_top().item_ix,
            self.state.is_following_tail(),
        );
    }

    fn update_scroll_observer(&self, feed: &Arc<work_run::DisplayFeed>) {
        let mut obs = self.scroll_obs.borrow_mut();
        obs.feed = Arc::clone(feed);
        obs.last_visual = compute_chat_scroll_visual(
            feed,
            obs.base_index,
            self.state.logical_scroll_top().item_ix,
            self.state.is_following_tail(),
        );
    }

    fn remeasure_dirty_rows(&self, feed: &Arc<work_run::DisplayFeed>, dirty_abs: &BTreeSet<usize>) {
        if dirty_abs.is_empty() {
            return;
        }
        for (ix, row) in feed.rows().iter().enumerate() {
            let range = row.span().range();
            if dirty_abs.range(range).next().is_some() {
                self.state.remeasure_items(ix..ix + 1);
            }
        }
    }

    fn near_top(&self, base_index: usize, raw_threshold: usize) -> bool {
        let top_row = self.state.logical_scroll_top().item_ix;
        match self.feed.get(top_row) {
            Some(row) => row.span().start().saturating_sub(base_index) < raw_threshold,
            None => self.feed.is_empty(),
        }
    }

    // Straddling runs have end > cutoff, so partition_point leaves them in place to remeasure.
    fn sync(
        &mut self,
        feed: &Arc<work_run::DisplayFeed>,
        pending_len: usize,
        pending_rev: u64,
        layout_revision: u64,
        epoch: u64,
        binding_epoch: u64,
    ) -> gpui::ListState {
        if epoch == self.epoch && Arc::ptr_eq(&self.feed, feed) {
            let old_total = self.feed.len() + self.pending_len;
            let new_total = feed.len() + pending_len;
            if new_total > old_total {
                self.state
                    .splice(old_total..old_total, new_total - old_total);
            } else if new_total < old_total {
                self.state.splice(new_total..old_total, 0);
            }
            if layout_revision != self.layout_revision {
                self.state.remeasure();
                self.layout_revision = layout_revision;
                self.pending_rev = pending_rev;
            } else if pending_rev != self.pending_rev {
                // Only tail pending/live/streaming rows changed; never invalidate rows `0..feed.len()`.
                if new_total > feed.len() {
                    self.state.remeasure_items(feed.len()..new_total);
                }
                self.pending_rev = pending_rev;
            }
            self.pending_len = pending_len;
            self.binding_epoch = binding_epoch;
            self.update_scroll_observer(feed);
            return self.state.clone();
        }
        let prev = self.feed.rows();
        let next = feed.rows();
        let same_layout = |(a, b): &(&work_run::DisplayRow, &work_run::DisplayRow)| {
            rows_same_layout(a, b) && self.feed.row_marks(a) == feed.row_marks(b)
        };
        let was_following = self.state.is_following_tail();
        let old_top = self.state.logical_scroll_top();
        let reader_anchor = (!was_following)
            .then(|| snapshot_reader_anchor_with_pivots(prev, old_top, &self.state))
            .flatten();

        match (prev.first().zip(prev.last()), next.first().zip(next.last())) {
            (Some((prev_first, prev_last)), Some((next_first, next_last)))
                if epoch == self.epoch
                    && next_first.span().start() < prev_last.span().end()
                    && prev_first.span().start() < next_last.span().end() =>
            {
                let old_base = prev_first.span().start();
                let new_base = next_first.span().start();
                if old_base == new_base {
                    // Diff only the changed middle/tail slice inside `0..prev.len()`, preserving
                    // cached heights of unaffected rows and tail pending rows.
                    let prefix = prev.iter().zip(next.iter()).take_while(same_layout).count();
                    let max_suffix = (prev.len() - prefix).min(next.len() - prefix);
                    let suffix = prev
                        .iter()
                        .rev()
                        .zip(next.iter().rev())
                        .take(max_suffix)
                        .take_while(same_layout)
                        .count();
                    let old_mid_end = prev.len() - suffix;
                    let new_mid_len = next.len() - prefix - suffix;
                    if prefix != old_mid_end || new_mid_len != 0 {
                        self.state.splice(prefix..old_mid_end, new_mid_len);
                    }
                } else {
                    let max_suffix = prev.len().min(next.len());
                    let suffix = prev
                        .iter()
                        .rev()
                        .zip(next.iter().rev())
                        .take(max_suffix)
                        .take_while(same_layout)
                        .count();
                    if suffix > 0 {
                        // Pure head prepend/drain (including straddling turn fold): splice only
                        // the changed head so all trailing rows keep their cached heights.
                        let old_head_end = prev.len() - suffix;
                        let new_head_len = next.len() - suffix;
                        if old_head_end != 0 || new_head_len != 0 {
                            self.state.splice(0..old_head_end, new_head_len);
                        }
                    } else {
                        let removed = if new_base > old_base {
                            prev.partition_point(|r| r.span().end() <= new_base)
                        } else {
                            0
                        };
                        let added = if new_base < old_base {
                            next.partition_point(|r| r.span().end() <= old_base)
                        } else {
                            0
                        };
                        if removed != 0 {
                            self.state.splice(0..removed, 0);
                        }
                        if added != 0 {
                            self.state.splice(0..0, added);
                        }
                        let kept = prev.len() - removed + added;
                        if next.len() > kept {
                            self.state.splice(kept..kept, next.len() - kept);
                        } else if next.len() < kept {
                            self.state.splice(next.len()..kept, 0);
                        }
                    }
                }

                let old_tail_end = next.len() + self.pending_len;
                let new_tail_end = next.len() + pending_len;
                if new_tail_end > old_tail_end {
                    self.state
                        .splice(old_tail_end..old_tail_end, new_tail_end - old_tail_end);
                } else if new_tail_end < old_tail_end {
                    self.state.splice(new_tail_end..old_tail_end, 0);
                }

                if let Some(anchor) = reader_anchor {
                    if let Some(new_ix) = find_exact_row_anchor(
                        next,
                        anchor.span,
                        anchor.kind,
                        anchor.same_kind_ordinal,
                    ) {
                        let current = self.state.logical_scroll_top();
                        if current.item_ix != new_ix
                            || current.offset_in_item != anchor.offset_in_item
                        {
                            self.state.scroll_to_preserving_delta(gpui::ListOffset {
                                item_ix: new_ix,
                                offset_in_item: anchor.offset_in_item,
                            });
                        }
                    } else if let Some((pivot_ix, screen_y)) = anchor.pivots.iter().find_map(|p| {
                        find_exact_row_anchor(next, p.span, p.kind, p.same_kind_ordinal)
                            .map(|ix| (ix, p.screen_y))
                    }) {
                        self.state
                            .scroll_to_item_at_screen_offset_preserving_delta(pivot_ix, screen_y);
                    } else if let Some((new_ix, keep_offset)) =
                        resolve_reader_anchor(next, &anchor, false)
                    {
                        let desired_offset = if keep_offset {
                            anchor.offset_in_item
                        } else {
                            gpui::px(0.)
                        };
                        let current = self.state.logical_scroll_top();
                        if current.item_ix != new_ix || current.offset_in_item != desired_offset {
                            self.state.scroll_to_preserving_delta(gpui::ListOffset {
                                item_ix: new_ix,
                                offset_in_item: desired_offset,
                            });
                        }
                    }
                }

                if layout_revision != self.layout_revision {
                    self.state.remeasure();
                } else if pending_rev != self.pending_rev && pending_len != 0 {
                    self.state.remeasure_items(next.len()..new_tail_end);
                }
            }
            _ => {
                self.state.reset(next.len() + pending_len);
                if !was_following && binding_epoch == self.binding_epoch {
                    if let Some(anchor) = reader_anchor
                        && let Some((new_ix, keep_offset)) =
                            resolve_reader_anchor(next, &anchor, true)
                    {
                        let desired_offset = if keep_offset {
                            anchor.offset_in_item
                        } else {
                            gpui::px(0.)
                        };
                        self.state.scroll_to(gpui::ListOffset {
                            item_ix: new_ix,
                            offset_in_item: desired_offset,
                        });
                    } else if !next.is_empty() {
                        self.state.scroll_to(gpui::ListOffset {
                            item_ix: old_top.item_ix.min(next.len() - 1),
                            offset_in_item: gpui::px(0.),
                        });
                    } else {
                        self.state.pause_following_tail();
                    }
                } else {
                    self.state.set_follow_mode(gpui::FollowMode::Tail);
                }
            }
        }
        self.feed = Arc::clone(feed);
        self.pending_len = pending_len;
        self.pending_rev = pending_rev;
        self.layout_revision = layout_revision;
        self.epoch = epoch;
        self.binding_epoch = binding_epoch;
        self.update_scroll_observer(feed);
        self.state.clone()
    }
}

pub(super) enum ChatFocus {
    Composer(ChatKey),
    Terminal(ChatKey),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CopiedCodeTarget {
    pub abs_idx: usize,
    pub block_idx: usize,
}

pub(super) struct ChatFindState {
    pub query: String,
    pub input: gpui::Entity<gpui_component::input::InputState>,
    _sub: Subscription,
    pub matches: Vec<usize>,
    pub active: usize,
    #[cfg(test)]
    pub(super) recompute_count: usize,
}

pub(super) type ChatContentStamp = (u64, u64, usize, usize);
type TurnDiffCacheEntry = (
    ChatContentStamp,
    HashMap<usize, Option<Arc<turn_diff::TurnDiffSummary>>>,
);
type SuggestionsCacheEntry = (
    ChatContentStamp,
    krill_app_core::i18n::Language,
    HashMap<usize, Arc<[suggestions::PromptSuggestion]>>,
);
type InlineVisualCacheValue = (String, usize, u64, Option<Arc<inline_visual::InlineVisual>>);
type InlineVisualCacheEntry = (
    ChatContentStamp,
    HashMap<(usize, usize), InlineVisualCacheValue>,
);

#[derive(Default)]
pub(crate) struct ChatState {
    /// Each bot's item changes, as chat lines, and when they were read (Orca's item note rows).
    pub(super) bot_notes: BTreeMap<BotKey, (std::time::Instant, Vec<BotNote>)>,
    pub(super) bot_notes_tasks: BTreeMap<BotKey, Task<()>>,
    /// What each bot's items ask and do now, read together with `bot_notes`.
    pub(super) bot_work: BTreeMap<BotKey, bot_work::BotWork>,
    /// Delegations originated by each bot, keyed by `(host, from_bot_id)`.
    delegations: BTreeMap<BotKey, bot_work::DelegationListCache>,
    delegations_tasks: BTreeMap<BotKey, Task<()>>,
    /// Individual delegation fetches keyed by `(host, delegation_id)` when absent from the list
    /// or refreshed individually (tracks Ok/NotFound/Err timestamps for backoff).
    delegation_by_id:
        BTreeMap<(krill_app_core::hosts::HostId, String), bot_work::DelegationEntryCache>,
    delegation_by_id_tasks: BTreeMap<(krill_app_core::hosts::HostId, String), Task<()>>,
    /// Bounded timer that triggers a redraw while non-terminal delegation cards are visible.
    delegation_poll_timer: Option<Task<()>>,
    /// Answers picked on decision cards, by the question they belong to.
    pub(super) decision_drafts: BTreeMap<(BotKey, String), decision_card::DecisionDraft>,
    /// Sizes of the files shown as cards.
    pub(super) artifact_files: artifact_cards::ArtifactFiles,
    /// Redraws a bot's chat every minute while its cards say how long ago something happened.
    pub(super) work_clock: Option<Task<()>>,
    /// Task rows whose message is being moved, or was, by item and the time it was said.
    pub(super) task_moves: BTreeMap<(String, String), bot_work::TaskMove>,
    /// Each bot's SOUL.md first paragraph, the persona line its empty chat says (Orca).
    pub(super) bot_souls: BTreeMap<BotKey, String>,
    /// Offer IDs currently creating a bot, to prevent duplicate creation on double click.
    pub(super) creating_offers: BTreeSet<String>,
    /// Last known bot metadata for open bot chats so host switches don't strip open chat chrome.
    pub(super) cached_bots: BTreeMap<ChatKey, krill_bots_ui::bots::SidebarBot>,
    /// Memory receipts the reader opened, scoped per `(ChatKey, at_ms)` (`CHAT-19`).
    pub(super) open_memory_notes: BTreeSet<(ChatKey, u64)>,
    /// Images whose chip was put in each composer's text (Orca's inline image reference).
    pub(super) image_tokens: std::collections::HashMap<ChatKey, BTreeSet<std::path::PathBuf>>,
    /// When a bot's remote host was first seen down (Orca's outage card counts from there).
    pub(super) outage_since: BTreeMap<String, std::time::Instant>,
    poll_timer: Option<Task<()>>,
    poll_failed: BTreeSet<ChatKey>,
    poll_failure_reasons: BTreeMap<ChatKey, String>,
    lists: BTreeMap<(PaneId, SessionId), ChatList>,
    pub(super) focus_pending: Option<ChatFocus>,
    pub logs: BTreeMap<ChatKey, SessionChatLog>,
    pub inputs: BTreeMap<ChatKey, (gpui::Entity<TextareaState>, Subscription)>,
    pub last_poll: Option<std::time::Instant>,
    pub poll_tasks: BTreeMap<ChatKey, Task<()>>,
    poll_generations: BTreeMap<ChatKey, u64>,
    next_poll_generation: u64,
    /// Per-chat `/clear` cutoff timestamps (epoch ms) filtering pre-clear bot activity notes.
    pub(super) cleared_cutoffs: BTreeMap<ChatKey, ClearCutoff>,
    pub copied_item: Option<(ChatKey, usize, std::time::Instant)>,
    copied_item_timer: Option<Task<()>>,
    pub(super) copied_code: Option<(ChatKey, CopiedCodeTarget)>,
    copied_code_timer: Option<Task<()>>,
    /// Brief "Copied" feedback for scheduled-run `Copy instructions` (`CHAT-21`).
    pub(super) copied_scheduled: Option<(ChatKey, usize)>,
    copied_scheduled_timer: Option<Task<()>>,
    pub quick_menu: BTreeSet<ChatKey>,
    pub composer_popover: BTreeMap<ChatKey, ModelPickerState>,
    composer_models_in_flight: BTreeMap<ChatKey, String>,
    composer_models_retry_tasks: BTreeMap<ChatKey, Task<()>>,
    composer_models_retry_attempts: BTreeMap<ChatKey, u8>,
    composer_models_bot_fallback_in_flight: BTreeSet<ChatKey>,
    composer_models_bot_fallback_tried: BTreeSet<ChatKey>,
    pub(super) finds: BTreeMap<ChatKey, ChatFindState>,
    composer_poll_tasks: BTreeMap<ChatKey, Task<()>>,
    composer_poll_generations: BTreeMap<ChatKey, u64>,
    next_composer_poll_gen: u64,
    pub(super) composer_applies: BTreeMap<ChatKey, ComposerApplyState>,
    earlier_tasks: BTreeMap<ChatKey, Task<()>>,
    earlier_retry_after: BTreeMap<ChatKey, Task<()>>,
    /// Consecutive `load_earlier_chat` failure count keyed by `(before_offset, count)` (`P0-1`).
    earlier_failures: BTreeMap<ChatKey, (u64, u32)>,
    /// One-shot timers expiring `SessionChatLog::fold_live_grace` (`P0-2`).
    pub(super) fold_live_grace_timers: BTreeMap<ChatKey, Task<()>>,
    last_composer_poll: BTreeMap<ChatKey, std::time::Instant>,
    #[cfg(test)]
    pub next_poll_io: Option<tokio::sync::oneshot::Receiver<()>>,
    #[cfg(test)]
    pub poll_call: Option<krill_app_core::agent_history::Call>,
    #[cfg(test)]
    pub workflow_call: Option<krill_app_core::agent_history::WorkflowCall>,
    request_tasks: BTreeMap<ChatKey, Task<()>>,
    fork_rewind_tasks: HashMap<ChatKey, Task<()>>,
    pub(super) prompt_cache_timers: HashMap<ChatKey, Task<()>>,
    turn_diff_cache: HashMap<ChatKey, TurnDiffCacheEntry>,
    suggestions_cache: HashMap<ChatKey, SuggestionsCacheEntry>,
    inline_visual_cache: HashMap<ChatKey, InlineVisualCacheEntry>,
    prompt_failed: BTreeSet<ChatKey>,
    /// Detailed error text for failed prompt delivery (e.g. `BotRpcResponse::SessionRefused` /
    /// `Error` from `SendBotChatPrompt`, `DAEMON-2` / `CHAT-3`).
    pub(super) prompt_error_messages: BTreeMap<ChatKey, String>,
    /// Last dismissed `BotSessionSummary.last_error` text per chat so a new distinct error
    /// re-surfaces cleanly (`DAEMON-2`).
    pub(super) dismissed_bot_session_errors: BTreeMap<ChatKey, String>,
    pub(super) prompt_tasks: BTreeMap<ChatKey, Task<()>>,
    prompt_review: BTreeSet<ChatKey>,
    multiline_blocked: BTreeSet<ChatKey>,
    pub(super) stop_cooldown: BTreeMap<ChatKey, StopCooldown>,
    stop_cooldown_timers: BTreeMap<ChatKey, Task<()>>,
    pub(super) question_other_inputs:
        BTreeMap<(ChatKey, String), gpui::Entity<gpui_component::input::InputState>>,
    question_other_subs: BTreeMap<(ChatKey, String), Subscription>,
    #[cfg(test)]
    send_input: Option<Box<dyn FnMut(Vec<u8>) -> bool>>,
    #[cfg(test)]
    prompt_delivery: Option<krill_proto::input::Delivery>,
    #[cfg(test)]
    prompt_confirmed: Option<bool>,
    pub pending_prompts: std::collections::HashMap<ChatKey, Vec<PendingChatPrompt>>,
    pub draft_attachments: std::collections::HashMap<ChatKey, Vec<DraftAttachment>>,
    pub(super) images: images::ChatImages,
    pub pending_revision: u64,
    next_pending_id: u64,
    pending_epochs: std::collections::HashMap<(ChatKey, u64), u64>,
    rebased_pending_prompts: std::collections::HashSet<(ChatKey, u64)>,
    /// Same-host daemon transcript timestamp baseline at submit time for clock-skew-safe
    /// reconciliation (`G3`).
    pending_origin_at_ms: std::collections::HashMap<(ChatKey, u64), u64>,
    /// Tracks whether the session was already `Working` at the time this pending prompt was sent.
    pending_origin_was_working: std::collections::HashSet<(ChatKey, u64)>,
    /// Tracks queued follow-up bubbles currently calling `CancelQueuedBotPrompt`.
    cancelling_pending_prompts: std::collections::HashSet<(ChatKey, u64)>,
    /// Tracks queued follow-up bubbles currently calling `PromoteQueuedBotPrompt`.
    promoting_pending_prompts: std::collections::HashSet<(ChatKey, u64)>,
    /// Tracks whether `AgentState::Working` was observed on a poll after this prompt was sent.
    pending_saw_working: std::collections::HashSet<(ChatKey, u64)>,
    turn_tasks: BTreeMap<(ChatKey, u64), Task<()>>,
    pub copied_pending: Option<(ChatKey, u64, std::time::Instant)>,
    copied_pending_timer: Option<Task<()>>,
    pub autocomplete: BTreeMap<ChatKey, catalog::AutocompleteState>,
    autocomplete_missed_at: BTreeMap<ChatKey, std::time::Instant>,
    attach_tasks: BTreeMap<(ChatKey, u64), Task<()>>,
    next_attach_id: u64,
    sent_history: BTreeMap<ChatKey, Vec<String>>,
    history_cursor: BTreeMap<ChatKey, usize>,
    history_saved_draft: BTreeMap<ChatKey, String>,
    auto_continue: HashMap<ChatKey, rate_limit::AutoContinue>,
    auto_continue_declined: HashMap<ChatKey, rate_limit::Declined>,
    rate_limit_ledger: rate_limit::RateLimitLedgerState,
    /// Last measured width per chat pane so `BotHomeBanner` hides at `<= 264px` (Orca CSS cutoff).
    pub(super) pane_widths: HashMap<PaneId, gpui::Pixels>,
    /// Open permission-mode dropdown above the composer shield button.
    pub(super) permission_picker: BTreeSet<ChatKey>,
    /// Open Antigravity auth popover above the footer chip.
    pub(super) agy_auth_picker: BTreeSet<ChatKey>,
    /// Cached local `agy --version` output (`None` until probed or if `agy` is unavailable).
    pub(super) agy_version: Option<String>,
    pub(super) agy_version_probe_started: bool,
    /// Combined worker dock above composer: expanded state and acknowledged failed dispatch IDs.
    pub(super) worker_dock_expanded: BTreeSet<ChatKey>,
    pub(super) worker_dock_cleared: BTreeSet<(krill_app_core::hosts::HostId, String)>,
    worker_dock_owner_stopped: BTreeSet<(krill_app_core::hosts::HostId, String)>,
    /// Temporary orchestration worker sessions pinned open via `#43521` `Keep open`.
    pub(super) worker_keep_open: BTreeSet<ChatKey>,
    worker_banner_kept: BTreeSet<(krill_app_core::hosts::HostId, String)>,
    worker_banner_timer: Option<Task<()>>,
    /// Leading `/btw ` or `/side ` side-chat pill state (`#42129`).
    side_chat_mode: BTreeMap<ChatKey, side_chat::SideChatPrefix>,
    /// Tracks keys where the user typed non-empty text under `side_chat_mode` so clearing the
    /// draft back to empty auto-dismisses the side-chat pill (`A-03`).
    side_chat_had_text: BTreeSet<ChatKey>,
    /// Dismissible quote-reply banner target shown above the composer (`↩ <snippet>`).
    pub(super) reply_targets: BTreeMap<ChatKey, selection_quote::ActiveReplyTarget>,
    editing_queued: BTreeSet<ChatKey>,
    editing_queued_pos: BTreeMap<ChatKey, usize>,
    editing_queued_saved_draft: BTreeMap<ChatKey, (String, Vec<DraftAttachment>)>,
    /// Keyboard-focused queued message row (`#47346`).
    queued_focused: BTreeMap<ChatKey, u64>,
    /// Active floating `Add to chat` text selection quote state (`#47157`).
    selection_quote: Option<selection_quote::ActiveSelectionQuote>,
    selection_quote_dismissed: Option<String>,
    /// Multi-question batch navigation & preserved step answers (`#46963`, `#47959`, `#42789`).
    pub(super) question_batch_step: BTreeMap<(ChatKey, usize), usize>,
    pub(super) question_batch_answers: BTreeMap<(ChatKey, usize), BTreeMap<usize, Vec<usize>>>,
    /// Permission card default-answer focus handles & auto-focus tracking (`#47164`, `#47222`).
    pub(super) approval_focus: BTreeMap<(ChatKey, String), gpui::FocusHandle>,
    pub(super) approval_auto_focused: BTreeSet<(ChatKey, String)>,
    /// Optional resume toast banner (`#47859`) with `theme_accent` Resume button.
    pub(super) resume_toast: Option<(ChatKey, String)>,
    /// Immediate `/resume <query>` search popover state (`#47815`).
    pub(super) resume_search: BTreeMap<ChatKey, String>,
    /// Local resolution state for Orca bot offer/setup cards (`NativeChatCardFrame`),
    /// scoped per `(ChatKey, abs_idx)` so static/default card IDs never collide across chats.
    pub(super) resolved_bot_cards: BTreeMap<(ChatKey, usize), BotCardResolution>,
    /// User-chosen provider ID for an agentless chat pane (empty string = explicitly unselected).
    pub(super) selected_providers: BTreeMap<ChatKey, String>,
    /// In-flight first-prompt delivery waiting for a provider launched from an empty chat pane.
    pub(super) launch_prompt_tasks: BTreeMap<PaneId, Task<()>>,
    /// Unsent composer draft carried across an in-place empty-shell -> provider replacement.
    pub(super) carried_drafts: BTreeMap<PaneId, (String, Vec<DraftAttachment>)>,
    /// Live `GetBotChatState` snapshots for structured / at-rest bot chat sessions (`v0.5.20`).
    pub(super) bot_chat_states: BTreeMap<ChatKey, krill_proto::bots::BotChatStateSnapshot>,
    bot_state_tasks: BTreeMap<ChatKey, Task<()>>,
    bot_state_generations: BTreeMap<ChatKey, u64>,
    next_bot_state_gen: u64,
    /// Hosts whose daemon rejected v0.5.20 structured RPCs (N-1 graceful fallback).
    pub(super) bot_state_unsupported: BTreeSet<krill_app_core::hosts::HostId>,
    bot_agent_switch_tasks: BTreeMap<ChatKey, Task<()>>,
    pub(super) bot_agent_switch_pending: BTreeSet<ChatKey>,
    bot_takeover_tasks: BTreeMap<ChatKey, Task<()>>,
    /// Active busy-turn confirmation for `TakeoverBotTerminal { force: false }`.
    pub(super) bot_takeover_busy: BTreeMap<ChatKey, (PaneId, krill_proto::bots::BotId)>,
    pub(super) bot_structured_prompt_tasks: BTreeMap<ChatKey, Task<()>>,
    /// In-flight `request_id` being answered via `RespondBotStructuredPrompt`.
    pub(super) bot_structured_prompt_pending: BTreeMap<ChatKey, String>,
    /// Multi-select option indices toggled on an inline `BotPendingPromptRequest`.
    pub(super) bot_structured_prompt_selected: BTreeMap<(ChatKey, String), BTreeSet<usize>>,
    /// Free-form / custom-answer text inputs for inline structured `BotPendingPromptRequest` cards.
    pub(super) bot_structured_prompt_inputs:
        BTreeMap<(ChatKey, String), gpui::Entity<gpui_component::input::InputState>>,
    bot_structured_prompt_input_subs: BTreeMap<(ChatKey, String), gpui::Subscription>,
    /// Per-bot `(updated_at_ms, agent_id, permission)` fingerprint to detect Bot Settings updates.
    bot_config_fingerprints: BTreeMap<BotKey, (u64, String, krill_proto::agent::Permission)>,
    /// Cached `(raw_non_empty, trimmed_non_empty)` composer state so `InputEvent::Change` only
    /// notifies `Shell` on visual chrome transitions instead of every typed character.
    composer_non_empty: BTreeMap<ChatKey, (bool, bool)>,
    /// Per-pane cache for `render_auth_required_banner` terminal screen scan keyed by `Weak<Screen>`.
    pub(super) auth_prompt_screen_cache:
        std::cell::RefCell<HashMap<PaneId, (std::rc::Weak<krill_term::grid::Screen>, bool)>>,
    /// Per-item and live-stream thinking-translation overrides (`"{pane_key}:item:{abs_idx}"` and
    /// `"{pane_key}:live"`, Item #59). Presence means "show original text instead of translation".
    pub(super) show_original_thinking: HashSet<String>,
    /// Chats whose live streaming thinking preview (`chat-streaming-reasoning`) is currently
    /// expanded (Item #75). Absence means collapsed (default).
    pub(super) streaming_reasoning_expanded: BTreeSet<ChatKey>,
    #[cfg(test)]
    pub(super) rendered_streaming_reasoning: BTreeMap<ChatKey, String>,
    #[cfg(test)]
    pub(super) launch_ready_hook: Option<LaunchReadyHook>,
    #[cfg(test)]
    pub now_override: Option<u64>,
    #[cfg(test)]
    pub opened_system_paths: Vec<std::path::PathBuf>,
    #[cfg(test)]
    pub revealed_paths: Vec<std::path::PathBuf>,
}

impl ChatState {
    pub(super) fn thinking_pane_key(key: &ChatKey) -> String {
        let host = match &key.0 {
            krill_app_core::hosts::HostId::Local => "local",
            krill_app_core::hosts::HostId::Remote(id) => id.as_str(),
        };
        format!("{host}:{}", key.1.0)
    }

    pub(super) fn thinking_item_key(key: &ChatKey, abs_idx: usize) -> String {
        format!("{}:item:{abs_idx}", Self::thinking_pane_key(key))
    }

    pub(super) fn thinking_live_key(key: &ChatKey) -> String {
        format!("{}:live", Self::thinking_pane_key(key))
    }

    pub(super) fn is_showing_original_thinking_item(&self, key: &ChatKey, abs_idx: usize) -> bool {
        self.show_original_thinking
            .contains(&Self::thinking_item_key(key, abs_idx))
    }

    pub(super) fn toggle_original_thinking_item(&mut self, key: &ChatKey, abs_idx: usize) {
        let entry = Self::thinking_item_key(key, abs_idx);
        if !self.show_original_thinking.remove(&entry) {
            self.show_original_thinking.insert(entry);
        }
        if let Some(log) = self.logs.get_mut(key) {
            log.bump_layout_revision();
        }
    }

    pub(super) fn is_showing_original_thinking_live(&self, key: &ChatKey) -> bool {
        self.show_original_thinking
            .contains(&Self::thinking_live_key(key))
    }

    pub(super) fn toggle_original_thinking_live(&mut self, key: &ChatKey) {
        let entry = Self::thinking_live_key(key);
        if !self.show_original_thinking.remove(&entry) {
            self.show_original_thinking.insert(entry);
        }
    }

    pub(super) fn clear_original_thinking_live(&mut self, key: &ChatKey) {
        self.show_original_thinking
            .remove(&Self::thinking_live_key(key));
    }

    pub(super) fn is_streaming_reasoning_expanded(&self, key: &ChatKey) -> bool {
        self.streaming_reasoning_expanded.contains(key)
    }

    pub(super) fn toggle_streaming_reasoning_expanded(&mut self, key: &ChatKey) {
        if !self.streaming_reasoning_expanded.remove(key) {
            self.streaming_reasoning_expanded.insert(key.clone());
        }
    }

    pub(super) fn clear_streaming_reasoning_expanded(&mut self, key: &ChatKey) {
        self.streaming_reasoning_expanded.remove(key);
    }

    pub(super) fn clear_original_thinking_for_key(&mut self, key: &ChatKey) {
        Self::clear_original_thinking_set(&mut self.show_original_thinking, key);
    }

    pub(super) fn clear_original_thinking_set(set: &mut HashSet<String>, key: &ChatKey) {
        let prefix = format!("{}:", Self::thinking_pane_key(key));
        set.retain(|entry| !entry.starts_with(&prefix));
    }

    pub(super) fn rebase_original_thinking_set(
        set: &mut HashSet<String>,
        key: &ChatKey,
        delta: usize,
    ) {
        if delta == 0 {
            return;
        }
        let item_prefix = format!("{}:item:", Self::thinking_pane_key(key));
        let updated: Vec<String> = set
            .drain()
            .map(|entry| {
                if let Some(rest) = entry.strip_prefix(&item_prefix)
                    && let Ok(idx) = rest.parse::<usize>()
                {
                    format!("{item_prefix}{}", idx.saturating_add(delta))
                } else {
                    entry
                }
            })
            .collect();
        set.extend(updated);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BotCardResolution {
    Dismissed,
    Removed,
    Copied,
}

/// Per-chat `/clear` cutoff timestamp (epoch ms) used to filter pre-clear bot activity rows
/// (item notes, memory receipts, offer cards) and prompt history turns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ClearCutoff {
    /// Immediate local cutoff set on `/clear` before the daemon confirms (or kept if RPC fails
    /// or talks to an older daemon without `cleared_at_ms`).
    pub(super) optimistic: Option<u64>,
    /// Authoritative server-side `cleared_at_ms` reported by `chat_clear` or `chat_poll`.
    pub(super) confirmed: Option<u64>,
}

impl ClearCutoff {
    pub(super) fn effective(&self) -> Option<u64> {
        match (self.optimistic, self.confirmed) {
            (Some(opt), Some(conf)) => Some(opt.max(conf)),
            (Some(opt), None) => Some(opt),
            (None, Some(conf)) => Some(conf),
            (None, None) => None,
        }
    }

    pub(super) fn set_optimistic(&mut self, cutoff_ms: u64) -> bool {
        let before = self.effective();
        self.optimistic = Some(
            self.optimistic
                .map_or(cutoff_ms, |prev| prev.max(cutoff_ms)),
        );
        self.effective() != before
    }

    pub(super) fn confirm_clear_reply(&mut self, server_ms: u64) -> bool {
        let before = self.effective();
        self.optimistic = None;
        self.confirmed = Some(self.confirmed.map_or(server_ms, |prev| prev.max(server_ms)));
        self.effective() != before
    }

    pub(super) fn observe_poll_cleared_at(&mut self, server_ms: u64) -> bool {
        let before = self.effective();
        let prev_confirmed = self.confirmed;
        if prev_confirmed.is_none_or(|prev| server_ms > prev) {
            self.confirmed = Some(server_ms);
            if prev_confirmed.is_some_and(|prev| server_ms > prev)
                || self.optimistic.is_some_and(|opt| server_ms >= opt)
            {
                self.optimistic = None;
            }
        }
        self.effective() != before
    }
}

impl ChatState {
    pub(super) fn review_pending_prompt(&mut self, key: &ChatKey) {
        if self.prompt_tasks.contains_key(key) {
            self.prompt_review.insert(key.clone());
        } else if let Some(entries) = self.pending_prompts.get_mut(key) {
            let mut changed = false;
            for entry in entries.iter_mut() {
                if entry.status == PendingStatus::Sending {
                    entry.status = PendingStatus::ReviewRequired;
                    self.turn_tasks.remove(&(key.clone(), entry.id));
                    changed = true;
                }
            }
            if changed {
                self.pending_revision = self.pending_revision.wrapping_add(1);
            }
        }
    }
}

/// Short local machine hostname matching Orca's `usePublishedMachineName` (e.g. `macmini`).
pub(super) fn local_machine_hostname() -> Option<String> {
    static HOST: OnceLock<Option<String>> = OnceLock::new();
    HOST.get_or_init(|| {
        let raw = sysinfo::System::host_name()
            .or_else(|| {
                let mut cmd = krill_proto::os::background_command("hostname");
                #[cfg(not(windows))]
                cmd.arg("-s");
                cmd.stdin(std::process::Stdio::null())
                    .output()
                    .ok()
                    .filter(|o| o.status.success())
                    .and_then(|o| String::from_utf8(o.stdout).ok())
            })
            .or_else(|| std::env::var("COMPUTERNAME").ok())
            .or_else(|| std::env::var("HOSTNAME").ok())?;
        let trimmed = raw
            .trim()
            .trim_end_matches(".local")
            .split('.')
            .next()
            .unwrap_or_default()
            .trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    })
    .clone()
}

/// Extracts a clean semver token from `agy --version` stdout (e.g. `"1.5.16"` or `"agy 1.5.16"`).
pub(super) fn parse_cli_version(raw: &str) -> Option<String> {
    for token in raw.split_whitespace() {
        let clean = token
            .trim_start_matches('v')
            .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '.' && c != '-');
        if clean.chars().next().is_some_and(|c| c.is_ascii_digit()) && clean.contains('.') {
            return Some(clean.to_owned());
        }
    }
    None
}

fn normalized(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Normalizes unbracketed flattened multiline separators (`" | "` from
/// `flatten_unbracketed_submit_lines`) into single spaces so multiline prompts match even when
/// delivered without bracketed paste (`P0-1`).
fn normalized_unbracketed(text: &str) -> String {
    let norm = normalized(text);
    if !norm.contains(" | ") {
        return norm;
    }
    norm.replace(" | ", " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_valid_token_string(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-:/@[]".contains(&b))
}

/// Absolute row indices stay stable when older rows are prepended, so a log starts high.
const CHAT_BASE_ORIGIN: usize = 1 << 31;
// ponytail: fixed row cap to hold the app memory budget; page rows out if deep history is wanted.
const MAX_CHAT_KEPT: usize = 1_000;
const CHAT_PRELOAD_ITEMS: usize = 256;

struct ChatPage {
    snapshot: ChatPollSnapshot,
    start: u64,
    has_earlier: bool,
    cleared_at_ms: Option<u64>,
}

fn chat_tail_request(session: SessionId, before: Option<u64>) -> String {
    serde_json::json!({
        "action": "chat_poll",
        "session": session.0,
        "offset": 0,
        "latest": true,
        "end_offset": before,
    })
    .to_string()
}

/// 세션 대화 기록의 마지막 쪽(블로킹, 백그라운드에서 부른다).
pub(super) fn fetch_chat_tail(
    call: &krill_app_core::agent_history::WorkflowCall,
    session: SessionId,
) -> Option<ChatPollSnapshot> {
    Some(parse_chat_page(&call(&chat_tail_request(session, None)).ok()?)?.snapshot)
}

fn chat_incremental_poll_request(session: SessionId, offset: u64) -> String {
    serde_json::json!({
        "action": "chat_poll",
        "session": session.0,
        "offset": offset,
    })
    .to_string()
}

fn chat_clear_request(session: SessionId) -> String {
    serde_json::json!({
        "action": "chat_clear",
        "session": session.0,
    })
    .to_string()
}

fn deser_opt_at<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    struct AtVisitor;
    impl<'de> serde::de::Visitor<'de> for AtVisitor {
        type Value = String;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("optional timestamp string")
        }
        fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<String, E> {
            let trimmed = v.trim();
            if trimmed.len() > krill_proto::agent_history::MAX_TEXT {
                return Ok(String::new());
            }
            Ok(trimmed.to_owned())
        }
        fn visit_none<E: serde::de::Error>(self) -> Result<String, E> {
            Ok(String::new())
        }
        fn visit_unit<E: serde::de::Error>(self) -> Result<String, E> {
            Ok(String::new())
        }
        fn visit_some<D2: serde::Deserializer<'de>>(self, d: D2) -> Result<String, D2::Error> {
            d.deserialize_any(self)
        }
        fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<String, E> {
            Ok(String::new())
        }
        fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<String, E> {
            Ok(String::new())
        }
        fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<String, E> {
            Ok(String::new())
        }
        fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<String, E> {
            Ok(String::new())
        }
    }
    d.deserialize_any(AtVisitor)
}

/// Maximum consecutive automatic retries for `load_earlier_chat` on the same byte boundary (`P0-1`).
const MAX_EARLIER_RETRIES: u32 = 3;
/// Initial exponential backoff delay (seconds) after the first `load_earlier_chat` failure (`P0-1`).
const EARLIER_RETRY_BASE_SECS: u64 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WireChatItemKind {
    Known(ChatItemKind),
    BotDecisionAnswer,
    Unknown,
}

fn deserialize_wire_chat_item_kind<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<WireChatItemKind, D::Error> {
    struct KindVisitor;
    impl serde::de::Visitor<'_> for KindVisitor {
        type Value = WireChatItemKind;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("chat item kind string")
        }
        fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
            Ok(match v {
                "user" => WireChatItemKind::Known(ChatItemKind::User),
                "assistant" => WireChatItemKind::Known(ChatItemKind::Assistant),
                "reasoning" => WireChatItemKind::Known(ChatItemKind::Reasoning),
                "tool_call" => WireChatItemKind::Known(ChatItemKind::ToolCall),
                "tool_result" => WireChatItemKind::Known(ChatItemKind::ToolResult),
                "question" => WireChatItemKind::Known(ChatItemKind::Question),
                "permission" => WireChatItemKind::Known(ChatItemKind::Permission),
                "bot_decision_answer" => WireChatItemKind::BotDecisionAnswer,
                _ => WireChatItemKind::Unknown,
            })
        }
    }
    d.deserialize_str(KindVisitor)
}

fn deser_opt_item_num<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    struct ItemNumVisitor;
    impl<'de> serde::de::Visitor<'de> for ItemNumVisitor {
        type Value = Option<String>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("optional item_num string or integer")
        }
        fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
            let trimmed = v.trim();
            Ok(
                (!trimmed.is_empty() && trimmed.len() <= krill_proto::agent_history::MAX_TEXT)
                    .then(|| trimmed.to_owned()),
            )
        }
        fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Self::Value, E> {
            Ok(Some(v.to_string()))
        }
        fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Self::Value, E> {
            Ok((v >= 0).then(|| v.to_string()))
        }
        fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_some<D2: serde::Deserializer<'de>>(self, d: D2) -> Result<Self::Value, D2::Error> {
            d.deserialize_any(self)
        }
    }
    d.deserialize_any(ItemNumVisitor)
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.get(..end).unwrap_or_default().to_owned()
}

fn format_bot_decision_answer_text(
    item_num: Option<&str>,
    title: &str,
    text: &str,
    decision: Option<&str>,
) -> String {
    let primary = text.trim();
    let body = if primary.is_empty() {
        decision.map_or("", str::trim)
    } else {
        primary
    };
    let title = title.trim();
    let header = match (
        item_num.map(str::trim).filter(|s| !s.is_empty()),
        !title.is_empty(),
    ) {
        (Some(num), true) => format!("#{num} {title}"),
        (Some(num), false) => format!("#{num}"),
        (None, true) => title.to_owned(),
        (None, false) => String::new(),
    };
    let combined = match (!header.is_empty(), !body.is_empty()) {
        (true, true) if body.contains('\n') => format!("{header}\n{body}"),
        (true, true) => format!("{header}: {body}"),
        (true, false) => header,
        (false, _) => body.to_owned(),
    };
    truncate_utf8_bytes(&combined, krill_proto::agent_history::MAX_CHAT_TEXT)
}

#[derive(serde::Deserialize)]
struct WireChatItem {
    #[serde(deserialize_with = "deserialize_wire_chat_item_kind")]
    kind: WireChatItemKind,
    #[serde(default)]
    text: String,
    #[serde(default)]
    title: String,
    #[serde(default, deserialize_with = "deser_opt_item_num")]
    item_num: Option<String>,
    #[serde(default)]
    decision: Option<String>,
    #[serde(default)]
    tool_name: String,
    #[serde(default)]
    tool_id: String,
    #[serde(default)]
    file_path: String,
    #[serde(default)]
    is_error: bool,
    #[serde(default)]
    multi_select: bool,
    #[serde(default)]
    options: Vec<krill_proto::agent_history::ChatQuestionOption>,
    #[serde(default, deserialize_with = "deser_opt_at")]
    at: String,
    #[serde(default)]
    translated_text: Option<String>,
}

impl WireChatItem {
    fn into_chat_item(self) -> Option<ChatItem> {
        use krill_proto::agent_history::{
            MAX_CHAT_TEXT, MAX_QUESTION_OPTIONS, MAX_TEXT, MAX_TRANSLATED_CHAT_TEXT,
        };
        if self.text.len() > MAX_CHAT_TEXT
            || self
                .decision
                .as_ref()
                .is_some_and(|d| d.len() > MAX_CHAT_TEXT)
            || self.title.len() > MAX_TEXT
            || self.tool_name.len() > MAX_TEXT
            || self.tool_id.len() > MAX_TEXT
            || self.file_path.len() > MAX_TEXT
            || self.options.len() > MAX_QUESTION_OPTIONS
            || self
                .translated_text
                .as_ref()
                .is_some_and(|t| t.len() > MAX_TRANSLATED_CHAT_TEXT)
        {
            return None;
        }
        let (kind, text) = match self.kind {
            WireChatItemKind::Known(kind) => (kind, self.text),
            WireChatItemKind::BotDecisionAnswer => (
                ChatItemKind::User,
                format_bot_decision_answer_text(
                    self.item_num.as_deref(),
                    &self.title,
                    &self.text,
                    self.decision.as_deref(),
                ),
            ),
            WireChatItemKind::Unknown => (
                ChatItemKind::User,
                if self.text.is_empty() && !self.title.is_empty() {
                    self.title.clone()
                } else {
                    self.text
                },
            ),
        };
        Some(ChatItem {
            kind,
            text,
            title: self.title,
            tool_name: self.tool_name,
            tool_id: self.tool_id,
            file_path: self.file_path,
            is_error: self.is_error,
            multi_select: self.multi_select,
            options: self.options,
            at: self.at,
            translated_text: self.translated_text,
        })
    }
}

#[derive(serde::Deserialize)]
struct WireChatSnapshotData {
    #[serde(default)]
    agent: String,
    #[serde(default)]
    session_id: String,
    #[serde(default)]
    transcript_path: String,
    next_offset: u64,
    #[serde(default)]
    reset: bool,
    #[serde(default)]
    bound: bool,
    items: Option<Vec<WireChatItem>>,
    page_start: Option<u64>,
    has_earlier: Option<bool>,
    #[serde(default)]
    cleared_at_ms: Option<u64>,
    #[serde(default)]
    context_usage: Option<ContextUsageSnapshot>,
}

struct ParsedChatSnapshot {
    snapshot: ChatPollSnapshot,
    page_start: Option<u64>,
    has_earlier: Option<bool>,
    cleared_at_ms: Option<u64>,
}

impl WireChatSnapshotData {
    fn into_snapshot(self, require_items: bool) -> Option<ParsedChatSnapshot> {
        use krill_proto::agent_history::MAX_TEXT;
        if self.agent.len() > MAX_TEXT
            || self.session_id.len() > MAX_TEXT
            || self.transcript_path.len() > MAX_TEXT
        {
            return None;
        }
        let raw_items = match self.items {
            Some(v) => v,
            None if require_items => return None,
            None => Vec::new(),
        };
        if raw_items.len() > krill_proto::ipc::MAX_FRAME {
            return None;
        }
        let mut items = Vec::with_capacity(raw_items.len());
        for raw in raw_items {
            items.push(raw.into_chat_item()?);
        }
        Some(ParsedChatSnapshot {
            snapshot: ChatPollSnapshot {
                agent: self.agent,
                session_id: self.session_id,
                transcript_path: self.transcript_path,
                next_offset: self.next_offset,
                reset: self.reset,
                bound: self.bound,
                items,
                context_usage: self.context_usage,
            },
            page_start: self.page_start,
            has_earlier: self.has_earlier,
            cleared_at_ms: self.cleared_at_ms,
        })
    }
}

#[derive(serde::Deserialize)]
struct WireChatEnvelope {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    error: Option<String>,
    data: Option<WireChatSnapshotData>,
}

#[derive(Debug)]
enum WireParseError {
    /// Genuine legacy daemon that lacks workflow `chat_poll` or tail paging fields.
    UnsupportedByDaemon(String),
    /// Modern daemon returned `ok: false` with a runtime RPC error.
    RpcError(String),
    /// JSON deserialization or schema validation failed — must never trigger offset-0 replay.
    ParseError(String),
}

impl WireParseError {
    fn summary(&self, mode: &'static str) -> String {
        match self {
            Self::UnsupportedByDaemon(detail) => format!("{mode}_unsupported: {detail}"),
            Self::RpcError(detail) => format!("{mode}_rpc_error: {detail}"),
            Self::ParseError(detail) => format!("{mode}_parse_failed: {detail}"),
        }
    }
}

fn bounded_error_text(raw: &str) -> String {
    raw.chars().take(120).collect()
}

fn is_legacy_unsupported_rpc_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("unknown action")
        || lower.contains("unsupported")
        || lower.contains("not implemented")
}

fn parse_chat_envelope(raw: &str) -> Result<WireChatSnapshotData, WireParseError> {
    match serde_json::from_str::<WireChatEnvelope>(raw) {
        Ok(env) => {
            if !env.ok {
                let err = env.error.as_deref().unwrap_or("unknown");
                let bounded = bounded_error_text(err);
                return Err(if is_legacy_unsupported_rpc_error(err) {
                    WireParseError::UnsupportedByDaemon(bounded)
                } else {
                    WireParseError::RpcError(bounded)
                });
            }
            env.data.ok_or_else(|| {
                WireParseError::ParseError(format!("missing_data(len={})", raw.len()))
            })
        }
        Err(err) => {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(raw)
                && value.get("ok").and_then(serde_json::Value::as_bool) == Some(false)
            {
                let msg = value
                    .get("error")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("unknown");
                let bounded = bounded_error_text(msg);
                return Err(if is_legacy_unsupported_rpc_error(msg) {
                    WireParseError::UnsupportedByDaemon(bounded)
                } else {
                    WireParseError::RpcError(bounded)
                });
            }
            Err(WireParseError::ParseError(format!(
                "invalid_json(len={}, line={}, col={}): {}",
                raw.len(),
                err.line(),
                err.column(),
                bounded_error_text(&err.to_string())
            )))
        }
    }
}

fn parse_chat_snapshot_detailed(
    raw: &str,
) -> Result<(ChatPollSnapshot, Option<u64>), WireParseError> {
    let data = parse_chat_envelope(raw)?;
    let parsed = data.into_snapshot(true).ok_or_else(|| {
        WireParseError::ParseError(format!("snapshot_validation_failed(len={})", raw.len()))
    })?;
    Ok((parsed.snapshot, parsed.cleared_at_ms))
}

fn parse_chat_page_detailed(raw: &str) -> Result<ChatPage, WireParseError> {
    let data = parse_chat_envelope(raw)?;
    let parsed = data.into_snapshot(false).ok_or_else(|| {
        WireParseError::ParseError(format!("page_validation_failed(len={})", raw.len()))
    })?;
    let (Some(start), Some(has_earlier)) = (parsed.page_start, parsed.has_earlier) else {
        return Err(WireParseError::UnsupportedByDaemon(
            "missing_tail_paging_fields".to_owned(),
        ));
    };
    Ok(ChatPage {
        start,
        has_earlier,
        snapshot: parsed.snapshot,
        cleared_at_ms: parsed.cleared_at_ms,
    })
}

#[derive(serde::Deserialize)]
struct WireChatClearData {
    #[serde(default)]
    cleared_at_ms: Option<u64>,
}

#[derive(serde::Deserialize)]
struct WireChatClearEnvelope {
    #[serde(default)]
    ok: bool,
    data: Option<WireChatClearData>,
}

fn parse_chat_clear_at_ms(raw: &str) -> Option<u64> {
    let env: WireChatClearEnvelope = serde_json::from_str(raw).ok()?;
    if !env.ok {
        return None;
    }
    env.data?.cleared_at_ms
}

/// Parses an incremental JSON `chat_poll` response in a single typed pass (including per-item `at`).
#[cfg(all(test, unix))]
fn parse_chat_snapshot(raw: &str) -> Option<(ChatPollSnapshot, Option<u64>)> {
    parse_chat_snapshot_detailed(raw).ok()
}

/// `None` also covers an older daemon, which has no tail page and is read from the start instead.
fn parse_chat_page(raw: &str) -> Option<ChatPage> {
    parse_chat_page_detailed(raw).ok()
}

/// Summarizes why a `ChatPoll` IPC exchange failed without including chat content or paths.
fn summarize_poll_failure(reply: Option<&std::io::Result<Reply>>) -> String {
    match reply {
        None => "no_reply".to_owned(),
        Some(Err(err)) => {
            let msg = err.to_string();
            let bounded: String = msg.chars().take(120).collect();
            format!("io({:?}): {bounded}", err.kind())
        }
        Some(Ok(Reply::Failed(failure))) => format!("daemon_failed({failure:?})"),
        Some(Ok(Reply::AgentHistory(other))) => {
            let kind = match other {
                Response::Scanned(_) => "Scanned",
                Response::Resumed { .. } => "Resumed",
                Response::Searched(_) => "Searched",
                Response::ChatPolled(_) => "ChatPolled",
            };
            format!("unexpected_history_reply({kind})")
        }
        Some(Ok(_)) => "unexpected_control_reply".to_owned(),
    }
}

fn rebase_tool_key(key: &str, delta: usize) -> String {
    if let Some((prefix, idx_str)) = key.rsplit_once(':')
        && let Ok(idx) = idx_str.parse::<usize>()
    {
        return format!("{prefix}:{}", idx.saturating_add(delta));
    }
    key.to_owned()
}

fn ratio_percent(used: u64, limit: u64) -> Option<u8> {
    if limit == 0 {
        return None;
    }
    let pct = ((u128::from(used) * 100 + u128::from(limit) / 2) / u128::from(limit)).min(100);
    u8::try_from(pct).ok()
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to 0.0..=100.0"
)]
fn float_percent(percent: f64) -> Option<u8> {
    (percent.is_finite() && (0.0..=100.0).contains(&percent))
        .then(|| percent.round().clamp(0.0, 100.0) as u8)
}

pub(crate) fn parse_transcript_record(record: &serde_json::Value, meta: &mut ComposerMeta) {
    let payload = record.get("payload").unwrap_or(record);
    let message = record.get("message").unwrap_or(record);

    if record.get("type").and_then(serde_json::Value::as_str) == Some("turn_context") {
        if let Some(model) = payload
            .get("model")
            .and_then(serde_json::Value::as_str)
            .filter(|v| is_valid_token_string(v))
        {
            meta.model = Some(model.to_owned());
        }
        for field in ["effort", "reasoning_effort"] {
            if let Some(effort) = payload
                .get(field)
                .and_then(serde_json::Value::as_str)
                .filter(|v| is_valid_token_string(v))
            {
                meta.effort = Some(effort.to_owned());
            }
        }
    }

    if record.get("type").and_then(serde_json::Value::as_str) == Some("model_change")
        && let Some(model) = record
            .get("modelId")
            .and_then(serde_json::Value::as_str)
            .filter(|v| is_valid_token_string(v))
    {
        meta.model = Some(model.to_owned());
    }
    if record.get("type").and_then(serde_json::Value::as_str) == Some("thinking_level_change")
        && let Some(effort) = record
            .get("thinkingLevel")
            .and_then(serde_json::Value::as_str)
            .filter(|v| is_valid_token_string(v))
    {
        meta.effort = Some(effort.to_owned());
    }

    if let Some(model) = message
        .get("model")
        .and_then(serde_json::Value::as_str)
        .filter(|v| is_valid_token_string(v) && !v.starts_with('<'))
    {
        meta.model = Some(model.to_owned());
    }
    if let Some(effort) = message
        .get("thinkingLevel")
        .and_then(serde_json::Value::as_str)
        .filter(|v| is_valid_token_string(v))
    {
        meta.effort = Some(effort.to_owned());
    }

    if let Some(info) = payload.get("info") {
        let used = info
            .pointer("/last_token_usage/total_tokens")
            .and_then(serde_json::Value::as_u64);
        let limit = info
            .get("model_context_window")
            .and_then(serde_json::Value::as_u64);
        if let (Some(used), Some(limit)) = (used, limit)
            && let Some(pct) = ratio_percent(used, limit)
        {
            meta.context_percent = Some(pct);
        }
    }
}

const TRANSCRIPT_META_TTL: Duration = Duration::from_secs(300);
const TRANSCRIPT_META_CACHE_CAP: usize = 64;

type TranscriptFileStamp = Option<(Option<SystemTime>, u64)>;

#[derive(Clone)]
struct CachedTranscriptMeta {
    stamp: TranscriptFileStamp,
    at: Instant,
    meta: ComposerMeta,
}

type TranscriptMetaCache = Mutex<HashMap<String, CachedTranscriptMeta>>;

fn transcript_meta_cache() -> &'static TranscriptMetaCache {
    static CACHE: OnceLock<TranscriptMetaCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn observe_transcript_meta_cached(transcript_path: &str) -> ComposerMeta {
    if transcript_path.is_empty() {
        return ComposerMeta::default();
    }
    let Ok(mut file) = std::fs::File::open(transcript_path) else {
        return ComposerMeta::default();
    };
    let Ok(metadata) = file.metadata() else {
        return ComposerMeta::default();
    };
    let len = metadata.len();
    let stamp = Some((metadata.modified().ok(), len));
    if let Ok(guard) = transcript_meta_cache().lock()
        && let Some(cached) = guard.get(transcript_path)
        && cached.at.elapsed() < TRANSCRIPT_META_TTL
        && cached.stamp == stamp
    {
        return cached.meta.clone();
    }

    let mut meta = ComposerMeta::default();
    let tail_bytes = 64 * 1024;
    let start = len.saturating_sub(tail_bytes);
    if std::io::Seek::seek(&mut file, std::io::SeekFrom::Start(start)).is_ok() {
        let mut buf = Vec::new();
        if std::io::Read::read_to_end(&mut std::io::Read::take(file, tail_bytes), &mut buf).is_ok()
        {
            let text = String::from_utf8_lossy(&buf);
            for line in text.lines().skip(usize::from(start > 0)) {
                if let Ok(record) = serde_json::from_str::<serde_json::Value>(line) {
                    parse_transcript_record(&record, &mut meta);
                }
            }
        }
    }
    if let Ok(mut guard) = transcript_meta_cache().lock() {
        if guard.len() >= TRANSCRIPT_META_CACHE_CAP {
            guard.retain(|_, v| v.at.elapsed() < TRANSCRIPT_META_TTL);
            if guard.len() >= TRANSCRIPT_META_CACHE_CAP
                && let Some(oldest) = guard
                    .iter()
                    .min_by_key(|(_, v)| v.at)
                    .map(|(k, _)| k.clone())
            {
                guard.remove(&oldest);
            }
        }
        guard.insert(
            transcript_path.to_owned(),
            CachedTranscriptMeta {
                stamp,
                at: Instant::now(),
                meta: meta.clone(),
            },
        );
    }
    meta
}

pub(crate) fn observe_composer_meta(
    state_dir: Option<&std::path::Path>,
    session_id: &str,
    transcript_path: &str,
) -> ComposerMeta {
    let mut meta = observe_transcript_meta_cached(transcript_path);

    if let Some(state_dir) = state_dir {
        // The statusline record is the agent's own report, so it beats the transcript. Session ids
        // are unique, and the profile scope directory belongs to whichever account ran the session.
        let context_dir = state_dir.join("session-context");
        for entry in std::fs::read_dir(context_dir)
            .into_iter()
            .flatten()
            .flatten()
        {
            let Some(json) =
                std::fs::read_to_string(entry.path().join(format!("{session_id}.json")))
                    .ok()
                    .and_then(|content| serde_json::from_str::<serde_json::Value>(&content).ok())
            else {
                continue;
            };
            if let Some(model) = json.get("model").and_then(serde_json::Value::as_str) {
                meta.model = Some(model.to_owned());
            }
            if let Some(effort) = json.get("effort").and_then(serde_json::Value::as_str) {
                meta.effort = Some(effort.to_owned());
            }
            if let Some(percent) = json
                .get("percent")
                .and_then(serde_json::Value::as_f64)
                .and_then(float_percent)
            {
                meta.context_percent = Some(percent);
            }
        }
    }
    meta
}

/// Reads composer meta off the UI thread when the poll may have changed it. `settled` is the
/// binding whose meta is already known; `None` means it must be read.
fn poll_composer_meta(
    snap: &ChatPollSnapshot,
    local: bool,
    settled: Option<&(String, String)>,
) -> Option<ComposerMeta> {
    let fresh = snap.reset
        || !snap.items.is_empty()
        || settled.is_none_or(|(id, path)| *id != snap.session_id || *path != snap.transcript_path);
    (local && snap.bound && fresh).then(|| {
        observe_composer_meta(
            krill_proto::daemon::state_dir().as_deref(),
            &snap.session_id,
            &snap.transcript_path,
        )
    })
}

pub(crate) fn parse_composer_items(items: &[serde_json::Value]) -> Vec<ComposerModelItem> {
    items
        .iter()
        .filter_map(|item| {
            let id = item
                .get("id")
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.is_empty())?;
            let label = if id == "default" {
                ctext::MODEL_DEFAULT.get().to_owned()
            } else {
                item.get("label")
                    .or_else(|| item.get("name"))
                    .and_then(serde_json::Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(id)
                    .to_owned()
            };
            let efforts = item
                .get("efforts")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_owned)
                .collect();
            let default_effort = item
                .get("default_effort")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            Some(ComposerModelItem {
                id: id.to_owned(),
                label,
                efforts,
                default_effort,
            })
        })
        .collect()
}

pub(crate) fn apply_composer_status_json(raw: &str, meta: &mut ComposerMeta) -> Option<String> {
    let root: serde_json::Value = serde_json::from_str(raw).ok()?;
    if root.get("ok").and_then(serde_json::Value::as_bool) != Some(true) {
        return None;
    }
    let data = root.get("data")?;
    let agent = data
        .get("agent")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if let Some(models) = data.get("models").and_then(serde_json::Value::as_array) {
        let parsed = parse_composer_items(models);
        if !parsed.is_empty() {
            meta.models = parsed;
        }
    }
    if let Some(model) = data
        .get("model")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
    {
        meta.model = Some(model.to_owned());
        // CHAT-13: keep `current_model_id` synchronized when the terminal switches models directly.
        let exact = composer::has_exact_model_match(Some(model), &meta.models);
        if meta
            .current_model_id
            .as_deref()
            .is_some_and(|cur| !composer::model_choice_is_selected(Some(model), cur, exact))
        {
            meta.current_model_id = meta
                .models
                .iter()
                .find(|item| composer::model_choice_is_selected(Some(model), &item.id, exact))
                .map(|item| item.id.clone());
        }
    }
    if let Some(label) = data
        .get("model_label")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
    {
        meta.model_label = Some(label.to_owned());
    }
    match data.get("effort") {
        Some(serde_json::Value::String(effort)) if !effort.is_empty() => {
            meta.effort = Some(effort.to_owned());
        }
        Some(serde_json::Value::Null) => {
            meta.effort = None;
        }
        _ => {}
    }
    if let Some(pct) = data
        .pointer("/context/percent")
        .and_then(serde_json::Value::as_f64)
        .and_then(float_percent)
    {
        meta.context_percent = Some(pct);
    }
    if let Some(supported) = data.get("supported").and_then(serde_json::Value::as_bool) {
        meta.supported = supported;
        if supported {
            meta.unavailable_reason = None;
        }
    }
    if !meta.supported
        && let Some(reason) = data
            .get("reason")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
    {
        meta.unavailable_reason = Some(reason.to_owned());
    }
    if let Some(effort_supported) = data
        .get("effort_supported")
        .and_then(serde_json::Value::as_bool)
    {
        meta.effort_supported = effort_supported;
        if !effort_supported {
            meta.efforts.clear();
        }
    }
    if let Some(efforts) = data.get("efforts").and_then(serde_json::Value::as_array) {
        let parsed: Vec<String> = efforts
            .iter()
            .filter_map(serde_json::Value::as_str)
            .map(str::to_owned)
            .collect();
        if !parsed.is_empty() {
            meta.efforts = parsed;
        } else if !meta.effort_supported {
            meta.efforts.clear();
        }
    }
    if let Some(rate_limited) = data
        .get("rate_limited")
        .and_then(serde_json::Value::as_bool)
    {
        meta.rate_limited = rate_limited;
    }
    meta.model_queued = data
        .get("model_queued")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    if let Some(live_prompt) = data.get("live_prompt") {
        meta.live_prompt = if live_prompt.is_null() {
            None
        } else {
            serde_json::from_value(live_prompt.clone()).ok()
        };
    }
    agent
}

pub(crate) fn apply_composer_models_json(raw: &str, meta: &mut ComposerMeta) {
    let Ok(root) = serde_json::from_str::<serde_json::Value>(raw) else {
        return;
    };
    if root.get("ok").and_then(serde_json::Value::as_bool) != Some(true) {
        return;
    }
    let Some(data) = root.get("data") else {
        return;
    };
    if let Some(supported) = data.get("supported").and_then(serde_json::Value::as_bool) {
        meta.supported = supported;
    }
    if let Some(current) = data
        .get("current")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
    {
        meta.current_model_id = Some(current.to_owned());
    }
    if let Some(items) = data.get("items").and_then(serde_json::Value::as_array) {
        let parsed = parse_composer_items(items);
        if parsed.is_empty() {
            let reason_text = data
                .get("reason")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let loading = data
                .get("loading")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or_else(|| {
                    reason_text.is_some_and(|r| r.to_ascii_lowercase().contains("still loading"))
                });
            meta.models_loading = loading;
            meta.models_error = (!loading).then(|| reason_text.map(str::to_owned)).flatten();
        } else {
            meta.models = parsed;
            meta.models_loading = false;
            meta.models_error = None;
        }
    }
    meta.model_queued = data
        .get("model_queued")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    if meta.supported {
        meta.unavailable_reason = None;
    } else {
        meta.unavailable_reason = data
            .get("reason")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
    }
}

pub(crate) fn apply_composer_set_json(raw: &str, meta: &mut ComposerMeta) -> bool {
    let Ok(root) = serde_json::from_str::<serde_json::Value>(raw) else {
        return false;
    };
    if root.get("ok").and_then(serde_json::Value::as_bool) != Some(true) {
        meta.apply_error = root
            .get("error")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        meta.restart_required = false;
        meta.requested_model = None;
        return false;
    }
    let Some(data) = root.get("data") else {
        return false;
    };
    let applied = data
        .get("applied")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    if applied {
        let mut model_changed = false;
        let mut new_model = None;
        if let Some(model) = data
            .get("model")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
        {
            model_changed = true;
            new_model = Some(model.to_owned());
            meta.model = Some(model.to_owned());
            meta.current_model_id = Some(model.to_owned());
        }
        if let Some(label) = data
            .get("label")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
        {
            meta.model_label = Some(label.to_owned());
        } else if model_changed {
            // CHAT-14: replace or clear stale `model_label` when `set_model` omits `"label"`.
            meta.model_label = new_model.as_deref().and_then(|m| {
                let exact = composer::has_exact_model_match(Some(m), &meta.models);
                meta.models
                    .iter()
                    .find(|item| composer::model_choice_is_selected(Some(m), &item.id, exact))
                    .map(|item| item.label.clone())
            });
        }
        match data.get("effort") {
            Some(serde_json::Value::String(effort)) if !effort.is_empty() => {
                meta.effort = Some(effort.to_owned());
            }
            Some(serde_json::Value::Null) => {
                meta.effort = None;
            }
            _ => {}
        }
        meta.model_queued = data
            .get("queued")
            .or_else(|| data.get("model_queued"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        meta.apply_error = None;
        meta.restart_required = false;
        meta.requested_model = None;
        true
    } else {
        meta.apply_error = data
            .get("reason")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        meta.restart_required = data
            .get("restart_required")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        meta.requested_model = data
            .get("requested_model")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        false
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct QuestionOptionRow {
    cursor: bool,
    checked: Option<bool>,
}

fn strip_option_number(text: &str) -> Option<&str> {
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    let suffix = text.get(digits..)?;
    [". ", ") ", ": "]
        .iter()
        .find_map(|prefix| suffix.strip_prefix(prefix))
        .map(str::trim_start)
}

fn strip_option_checkbox(text: &str) -> Option<(&str, bool)> {
    [
        ("[✓]", true),
        ("[x]", true),
        ("☑", true),
        ("[ ]", false),
        ("☐", false),
    ]
    .into_iter()
    .find_map(|(prefix, checked)| {
        text.strip_prefix(prefix)
            .map(|rest| (rest.trim_start(), checked))
    })
}

fn option_label_matches(text: &str, label: &str) -> bool {
    text.strip_prefix(label).is_some_and(|suffix| {
        suffix.is_empty()
            || [" — ", " – ", " - ", ": "]
                .iter()
                .any(|sep| suffix.starts_with(sep))
            || (suffix.starts_with(" (") && suffix.ends_with(')'))
    })
}

/// Match whole labels after known TUI decorations, with optional delimited
/// descriptions. A row must identify one option, and an option at most one row.
/// Keep both numbered and literal interpretations so ambiguous labels fail shut.
fn question_option_rows(
    rows: &[Vec<Cell>],
    labels: &[String],
) -> Option<Vec<Option<QuestionOptionRow>>> {
    let labels: Vec<_> = labels.iter().map(|label| normalized(label)).collect();
    let unique: BTreeSet<_> = labels.iter().collect();
    if labels.is_empty() || labels.iter().any(String::is_empty) || unique.len() != labels.len() {
        return None;
    }
    let mut matched = vec![None; labels.len()];
    for row in rows {
        let line = normalized(&row.iter().map(|cell| cell.ch).collect::<String>());
        let body = line.strip_prefix(['❯', '>', '›', '●', '*', '→']);
        let cursor = body.is_some();
        let body = body.unwrap_or(&line).trim_start();
        let mut variants = vec![(body, None)];
        if let Some(numbered) = strip_option_number(body) {
            variants.push((numbered, None));
        }
        for index in 0..variants.len() {
            if let Some((text, checked)) = strip_option_checkbox(variants[index].0) {
                variants.push((text, Some(checked)));
                if let Some(numbered) = strip_option_number(text) {
                    variants.push((numbered, Some(checked)));
                }
            }
        }
        let mut candidate = None;
        for (index, label) in labels.iter().enumerate() {
            for &(text, checked) in &variants {
                if option_label_matches(text, label) {
                    let found = (index, QuestionOptionRow { cursor, checked });
                    if candidate.is_some_and(|previous| previous != found) {
                        return None;
                    }
                    candidate = Some(found);
                }
            }
        }
        if let Some((index, row)) = candidate {
            if matched[index].is_some() {
                return None;
            }
            matched[index] = Some(row);
        }
    }
    Some(matched)
}

/// Return the unique option with a visible TUI cursor; ambiguous prompts require Term.
pub(crate) fn detect_question_cursor_index(
    rows: &[Vec<Cell>],
    options: &[String],
) -> Option<usize> {
    let matched = question_option_rows(rows, options)?;
    let mut cursors = matched
        .iter()
        .enumerate()
        .filter_map(|(index, row)| row.is_some_and(|row| row.cursor).then_some(index));
    let cursor = cursors.next()?;
    cursors.next().is_none().then_some(cursor)
}

fn step_cursor(steps: &mut Vec<Vec<u8>>, cursor: &mut usize, target: usize) {
    while *cursor < target {
        steps.push(b"\x1b[B".to_vec());
        *cursor += 1;
    }
    while *cursor > target {
        steps.push(b"\x1b[A".to_vec());
        *cursor -= 1;
    }
}

impl Shell {
    pub(super) fn is_session_chat_view(&self, session: SessionId, cx: &gpui::App) -> bool {
        let pane = self
            .layout
            .focused()
            .filter(|pane| self.layout.session(*pane) == Some(session));
        pane.is_some_and(|pane| self.is_pane_chat_view(pane, cx))
    }

    pub(super) fn is_pane_chat_view(&self, pane: PaneId, cx: &gpui::App) -> bool {
        let Some(session) = self.layout.session(pane) else {
            return false;
        };
        if let Some(chat) = self.layout.chat_view(pane) {
            return chat;
        }
        // Orca #47363: workers spawned from a bot chat (and their sub-workers) default to Chat view
        // unless explicitly switched to Terminal (`Some(false)`).
        if self.is_bot_chat_worker_session(self.layout.host(pane), session, cx) {
            return true;
        }
        krill_app_core::settings::default_view_mode(cx)
            == krill_app_core::settings::DefaultViewMode::Chat
    }

    pub(super) fn is_active_chat_view_in(&self, cx: &gpui::App) -> bool {
        self.active_session_id()
            .is_some_and(|id| self.is_session_chat_view(id, cx))
    }

    /// 현재 포커스된 칸의 세션이 명시적 Chat 뷰 모드인지 반환한다(테스트/내부 호환용).
    #[cfg(test)]
    pub(super) fn is_active_chat_view(&self) -> bool {
        self.layout
            .focused()
            .and_then(|pane| self.layout.chat_view(pane))
            .unwrap_or(false)
    }

    pub(super) fn effective_chat_clear_cutoff(&self, key: &ChatKey) -> Option<u64> {
        self.chat
            .cleared_cutoffs
            .get(key)
            .and_then(ClearCutoff::effective)
    }

    fn observe_chat_poll_cleared_at(&mut self, key: &ChatKey, server_ms: u64) -> bool {
        let changed = self
            .chat
            .cleared_cutoffs
            .entry(key.clone())
            .or_default()
            .observe_poll_cleared_at(server_ms);
        if changed && let Some(cutoff) = self.effective_chat_clear_cutoff(key) {
            self.prune_hidden_open_memory_notes(key, cutoff);
        }
        changed
    }

    fn prune_hidden_open_memory_notes(&mut self, key: &ChatKey, cutoff_ms: u64) {
        if let Some(log) = self.chat.logs.get(key) {
            for note in &log.item_notes.0 {
                if note.at_ms <= cutoff_ms && matches!(note.action, work_run::NoteAction::Memory(_))
                {
                    self.chat
                        .open_memory_notes
                        .remove(&(key.clone(), note.at_ms));
                }
            }
        }
    }

    fn max_visible_bot_note_at_ms(&self, key: &ChatKey) -> u64 {
        let log_max = self.chat.logs.get(key).map_or(0, |log| {
            let note_max = log.item_notes.0.iter().map(|n| n.at_ms).max().unwrap_or(0);
            let turn_max = log.item_notes.1.iter().map(|t| t.at_ms).max().unwrap_or(0);
            note_max.max(turn_max)
        });
        let cached_max = self
            .chat_bot(key)
            .and_then(|bot| {
                let home = super::bot_section::is_bot_home_session_record(bot, key.1);
                let bot_key: BotKey = (key.0.clone(), bot.id.clone());
                self.chat.bot_notes.get(&bot_key).and_then(|(_, notes)| {
                    notes
                        .iter()
                        .filter(|n| home || n.session == Some(key.1))
                        .map(|n| n.note.at_ms)
                        .max()
                })
            })
            .unwrap_or(0);
        log_max.max(cached_max)
    }

    /// Keeps a bot chat's item lines current: the Home Chat shows every change since it began,
    /// another chat the changes it made. The bot's items are read again every few seconds.
    pub(super) fn sync_bot_item_notes(&mut self, key: &ChatKey, cx: &mut Context<Self>) {
        if let Some(live_bot) = self
            .sidebar_bots
            .iter()
            .find(|b| b.host == key.0 && b.sessions.iter().any(|s| s.session_id == key.1))
            .cloned()
        {
            self.chat.cached_bots.insert(key.clone(), live_bot);
        }
        let Some(bot) = self.chat_bot(key).cloned() else {
            return;
        };
        let bot_id = bot.id.clone();
        let bot_key: BotKey = (key.0.clone(), bot_id.clone());
        let home = super::bot_section::is_bot_home_session_record(&bot, key.1);
        let created_at_ms = bot
            .sessions
            .iter()
            .find(|s| s.session_id == key.1)
            .map_or(0, |s| s.created_at_ms);
        let cleared_after = self.effective_chat_clear_cutoff(key);
        let since = created_at_ms.max(cleared_after.map_or(0, |ms| ms.saturating_add(1)));
        let stale = self
            .chat
            .bot_notes
            .get(&bot_key)
            .is_none_or(|(at, _)| at.elapsed() >= BOT_ITEMS_REFRESH);
        if stale
            && !self.chat.bot_notes_tasks.contains_key(&bot_key)
            && let Some(rpc) = self.bot_rpc_on(&key.0)
        {
            let id = bot_id;
            #[cfg(test)]
            let target: Option<krill_app_core::hosts::HostTarget> = None;
            #[cfg(not(test))]
            let target = self.target_for_host(&key.0).or_else(|| {
                key.0
                    .is_local()
                    .then(|| krill_app_core::hosts::HostTarget::local_dev().ok())
                    .flatten()
            });
            let task_bot_key = bot_key.clone();
            let task = cx.spawn(async move |this, cx| {
                use krill_proto::bots::{BotRpcRequest, BotRpcResponse};
                let bot = id;
                let (items, soul, memory, offers) = cx
                    .background_executor()
                    .spawn(async move {
                        let reqs = [
                            BotRpcRequest::ListItems {
                                bot_id: Some(bot.clone()),
                                include_closed: true,
                            },
                            BotRpcRequest::GetSoul {
                                bot_id: bot.clone(),
                            },
                            BotRpcRequest::GetMemoryHistory {
                                bot_id: bot.clone(),
                                limit: Some(50),
                            },
                            BotRpcRequest::ListBotOffers { bot_id: bot },
                        ];
                        match krill_bots_ui::bots::rpc::call_checked_batch_on(
                            target.as_ref(),
                            &rpc,
                            &reqs,
                            None,
                        ) {
                            Ok(mut slots) if slots.len() == 4 => {
                                let offers = slots.pop().unwrap_or_else(|| Err(String::new()));
                                let memory = slots.pop().unwrap_or_else(|| Err(String::new()));
                                let soul = slots.pop().unwrap_or_else(|| Err(String::new()));
                                let items = slots.pop().unwrap_or_else(|| Err(String::new()));
                                (items, soul, memory, offers)
                            }
                            Ok(_) => (
                                Err(String::new()),
                                Err(String::new()),
                                Err(String::new()),
                                Err(String::new()),
                            ),
                            Err(err) => (
                                Err(err.clone()),
                                Err(err.clone()),
                                Err(err.clone()),
                                Err(err),
                            ),
                        }
                    })
                    .await;
                this.update(cx, |this, cx| {
                    this.chat.bot_notes_tasks.remove(&task_bot_key);
                    let mut changed = false;
                    if let Ok(BotRpcResponse::Text(soul)) = soul {
                        let next_soul = krill_proto::bots::soul_description(&soul);
                        if this.chat.bot_souls.get(&task_bot_key) != next_soul.as_ref() {
                            changed = true;
                            match next_soul {
                                Some(line) => {
                                    this.chat.bot_souls.insert(task_bot_key.clone(), line);
                                }
                                None => {
                                    this.chat.bot_souls.remove(&task_bot_key);
                                }
                            }
                        }
                    }
                    let previous = this.chat.bot_notes.remove(&task_bot_key).map(|(_, n)| n);
                    let notes = match (items, memory) {
                        (Ok(BotRpcResponse::Items(items)), memory) => {
                            changed |= this.read_bot_work(&task_bot_key, &items);
                            let mut notes = bot_notes(&items);
                            bot_work::show_work_cards(&mut notes, &items, this.chat_now_epoch_ms());
                            if let Ok(BotRpcResponse::MemoryHistory(entries)) = memory {
                                notes.extend(memory_notes(&entries));
                            }
                            if let Ok(BotRpcResponse::BotOffers(offers)) = offers {
                                notes.extend(offer_notes(offers));
                            }
                            notes.sort_by_key(|n| n.note.at_ms);
                            notes
                        }
                        _ => previous.clone().unwrap_or_default(),
                    };
                    if previous.as_ref() != Some(&notes) {
                        changed = true;
                    }
                    this.chat
                        .bot_notes
                        .insert(task_bot_key, (std::time::Instant::now(), notes));
                    if changed {
                        cx.notify();
                    }
                })
                .ok();
            });
            self.chat.bot_notes_tasks.insert(bot_key.clone(), task);
        }
        let notes: Vec<Arc<work_run::ItemNote>> = self
            .chat
            .bot_notes
            .get(&bot_key)
            .map(|(_, notes)| {
                notes
                    .iter()
                    .filter(|n| n.note.at_ms >= since && (home || n.session == Some(key.1)))
                    .map(|n| Arc::clone(&n.note))
                    .collect()
            })
            .unwrap_or_default();
        let turns: Vec<work_run::TurnStamp> = self
            .sidebar
            .read(cx)
            .session_prompt_history_on(&key.0, key.1)
            .map(|h| {
                h.turns
                    .iter()
                    .map(|t| work_run::TurnStamp {
                        at_ms: t.unix_ns / 1_000_000,
                        text: t.text.clone(),
                    })
                    .filter(|t| t.at_ms >= since)
                    .collect()
            })
            .unwrap_or_default();
        let names = self
            .chat
            .bot_work
            .get(&bot_key)
            .map(|work| Arc::clone(&work.names))
            .unwrap_or_default();
        let notes_changed = self.chat.logs.get_mut(key).is_some_and(|log| {
            log.set_item_names(names);
            log.set_item_notes(notes, turns)
        });
        if notes_changed {
            self.recompute_chat_find(key);
        }
    }

    pub(super) fn set_cached_bot_paused(
        &mut self,
        host: &krill_app_core::hosts::HostId,
        bot_id: &krill_proto::bots::BotId,
        paused: bool,
    ) {
        for ((h, _), bot) in &mut self.chat.cached_bots {
            if h == host && &bot.id == bot_id {
                bot.paused = paused;
            }
        }
    }

    /// The bot whose chat this is (Orca's bot chat: persona, permission chip, its folder).
    pub(super) fn chat_bot(&self, key: &ChatKey) -> Option<&krill_bots_ui::bots::SidebarBot> {
        self.sidebar_bots
            .iter()
            .find(|b| b.host == key.0 && b.sessions.iter().any(|s| s.session_id == key.1))
            .or_else(|| self.chat.cached_bots.get(key))
    }

    /// Returns the bot ID bound to `(host, session)` if this chat belongs to a bot (`DAEMON-2`).
    pub(super) fn bound_bot_id_for_chat(
        &self,
        key: &ChatKey,
        cx: &gpui::App,
    ) -> Option<krill_proto::bots::BotId> {
        self.chat_bot(key).map(|b| b.id.clone()).or_else(|| {
            self.sidebar
                .read(cx)
                .bot_session_meta_on(&key.0, key.1)
                .map(|m| m.bot_id.clone())
        })
    }

    /// Returns the latest `BotSessionSummary` for `(host, session)` if known.
    pub(super) fn chat_bot_session_summary(
        &self,
        key: &ChatKey,
    ) -> Option<&krill_proto::bots::BotSessionSummary> {
        self.chat_bot(key)
            .and_then(|b| b.sessions.iter().find(|s| s.session_id == key.1))
    }

    /// Latest structured `BotChatStateSnapshot` for `(host, session)` if synchronized (`v0.5.20`).
    pub(super) fn bot_chat_state(
        &self,
        key: &ChatKey,
    ) -> Option<&krill_proto::bots::BotChatStateSnapshot> {
        self.chat.bot_chat_states.get(key)
    }

    pub(super) fn effective_bot_lifecycle(
        &self,
        key: &ChatKey,
    ) -> Option<krill_proto::bots::BotSessionLifecycle> {
        self.bot_chat_state(key)
            .map(|s| s.lifecycle)
            .or_else(|| self.chat_bot_session_summary(key).map(|s| s.lifecycle))
    }

    pub(super) fn is_bot_session_at_rest(&self, key: &ChatKey) -> bool {
        if self.effective_bot_lifecycle(key) == Some(krill_proto::bots::BotSessionLifecycle::AtRest)
        {
            return true;
        }
        self.chat_bot_session_summary(key).is_some_and(|s| {
            krill_bots_ui::bots::is_at_rest_bot_session(s, self.bot_chat_state(key))
        })
    }

    pub(super) fn is_bot_session_structured(&self, key: &ChatKey) -> bool {
        krill_bots_ui::bots::is_structured_bot_session(
            self.chat_bot_session_summary(key),
            self.bot_chat_state(key),
        )
    }

    pub(super) fn is_bot_session_ready(&self, key: &ChatKey) -> bool {
        if let Some(st) = self.bot_chat_state(key) {
            return st.lifecycle != krill_proto::bots::BotSessionLifecycle::Closed;
        }
        self.chat_bot_session_summary(key)
            .is_some_and(|s| krill_bots_ui::bots::is_ready_bot_session(s, None))
    }

    /// A structured bot's Home. krilld itself places each message sent there: into the running
    /// turn, into a work of its own or on its queue. So the app never holds one back for a turn.
    pub(super) fn is_direct_bot_home(&self, key: &ChatKey) -> bool {
        use krill_proto::bots::{BotEngineMode, BotSessionLifecycle};
        self.chat_bot_session_summary(key).is_some_and(|session| {
            let (engine, lifecycle) = self
                .bot_chat_state(key)
                .map_or((session.engine_mode, session.lifecycle), |state| {
                    (state.engine_mode, state.lifecycle)
                });
            engine == BotEngineMode::Structured
                && matches!(
                    lifecycle,
                    BotSessionLifecycle::AtRest | BotSessionLifecycle::Live
                )
                && krill_bots_ui::bots::rpc::is_home_chat_session(session)
        }) && self.bot_rpc_on(&key.0).is_some()
    }

    /// Whether this message was sent to a [direct Home](Self::is_direct_bot_home) beside a turn
    /// that runs or starts before it: its bubble stays below that turn instead of opening one.
    pub(super) fn waits_below_turn(&self, key: &ChatKey, pending_id: u64) -> bool {
        self.chat
            .pending_origin_was_working
            .contains(&(key.clone(), pending_id))
            && self.is_direct_bot_home(key)
    }

    /// Whether this sent message starts the next turn, which its transcript does not show yet.
    pub(super) fn opens_turn(&self, key: &ChatKey, pending: &PendingChatPrompt) -> bool {
        matches!(
            pending.status,
            PendingStatus::Sending | PendingStatus::Submitted
        ) && !self.waits_below_turn(key, pending.id)
    }

    /// Whether a bot is still taking in a prompt, which can wait for its CLI to wake up.
    pub(super) fn bot_prompt_in_flight(&self, key: &ChatKey) -> bool {
        self.chat.prompt_tasks.contains_key(key)
            || self
                .chat
                .pending_prompts
                .get(key)
                .is_some_and(|entries| entries.iter().any(|p| p.status == PendingStatus::Sending))
                && self.is_direct_bot_home(key)
    }

    /// Returns `true` when `pane` is a bot pane that is not in explicit `PtyTakeover`,
    /// so `Shell::sync()` defaults to Structured-first and never attempts a PTY `Attach`.
    pub(super) fn should_skip_pty_attach_for_pane(&self, pane: PaneId, cx: &gpui::App) -> bool {
        let Some(session) = self.layout.session(pane) else {
            return false;
        };
        let key = (self.layout.host(pane).clone(), session);
        let is_bot_pane = self.layout.is_bot_pane(pane)
            || self.bot_for_pane(pane).is_some()
            || self.is_bot_home_pane(pane)
            || self.chat_bot(&key).is_some()
            || self.is_bot_bound_session(&key.0, key.1, cx);
        if !is_bot_pane {
            return false;
        }
        if self.effective_bot_lifecycle(&key)
            == Some(krill_proto::bots::BotSessionLifecycle::PtyTakeover)
        {
            return false;
        }
        true
    }

    /// Returns `true` when `(host, session)` is a bot chat on a structured-capable daemon.
    pub(super) fn bot_supports_structured_controls(&self, key: &ChatKey, cx: &gpui::App) -> bool {
        self.bound_bot_id_for_chat(key, cx).is_some()
            && !self.chat.bot_state_unsupported.contains(&key.0)
            && (self.is_bot_session_structured(key)
                || self.is_bot_session_at_rest(key)
                || self.bot_chat_state(key).is_some())
    }

    /// Returns the staged switch target for `(host, session)` from either `BotChatState` or
    /// `BotSessionSummary.staged_agent_id`.
    pub(super) fn active_bot_staged_switch(
        &self,
        key: &ChatKey,
    ) -> Option<krill_proto::bots::StagedBotSwitch> {
        if let Some(staged) = self
            .bot_chat_state(key)
            .and_then(|st| st.staged_switch.as_ref())
        {
            return Some(staged.clone());
        }
        let agent_id = self
            .chat_bot_session_summary(key)
            .and_then(|s| s.staged_agent_id.as_deref())
            .map(str::trim)
            .filter(|id| !id.is_empty())?;
        Some(krill_proto::bots::StagedBotSwitch {
            agent_id: agent_id.to_owned(),
            model: None,
            effort: None,
            permission_mode: None,
            model_label: None,
        })
    }

    /// Effective agent state for Chat UI rendering, polling, and Stop/Interrupt controls.
    /// Combines live structured `BotChatState` with sidebar PTY state and never reports `Exited`
    /// while a bot session is `AtRest` or `Structured`.
    pub(super) fn effective_chat_agent_state(
        &self,
        key: &ChatKey,
        cx: &gpui::App,
    ) -> krill_proto::control::AgentState {
        if let Some(st) = self.bot_chat_state(key) {
            if st.pending_prompt.is_some() {
                return krill_proto::control::AgentState::Waiting;
            }
            if st.working {
                return krill_proto::control::AgentState::Working;
            }
            if st.lifecycle == krill_proto::bots::BotSessionLifecycle::Closed {
                return krill_proto::control::AgentState::Exited;
            }
            if st.lifecycle == krill_proto::bots::BotSessionLifecycle::AtRest
                || st.engine_mode == krill_proto::bots::BotEngineMode::Structured
            {
                return krill_proto::control::AgentState::Done;
            }
        }
        let raw = self.session_agent_state(&key.0, key.1, cx);
        if raw == krill_proto::control::AgentState::Exited
            && (self.is_bot_session_at_rest(key) || self.is_bot_session_structured(key))
        {
            return krill_proto::control::AgentState::Done;
        }
        if raw == krill_proto::control::AgentState::Unknown
            && self
                .chat_bot_session_summary(key)
                .is_some_and(|s| s.working)
        {
            return krill_proto::control::AgentState::Working;
        }
        raw
    }

    /// Refreshes open bot chat composers & structured state immediately after `UpdateBot` in Bot Settings.
    pub(super) fn sync_open_bot_chat_composers(&mut self, cx: &mut Context<Self>) {
        let mut changed_bots: BTreeSet<BotKey> = BTreeSet::new();
        let mut agent_changed_bots: BTreeMap<BotKey, String> = BTreeMap::new();
        for bot in &self.sidebar_bots {
            let bot_key = (bot.host.clone(), bot.id.clone());
            let fp = (bot.updated_at_ms, bot.agent_id.clone(), bot.permission);
            let prev = self
                .chat
                .bot_config_fingerprints
                .insert(bot_key.clone(), fp.clone());
            if let Some(old) = prev
                && old != fp
            {
                changed_bots.insert(bot_key.clone());
                if krill_proto::agent::canonical_id(&old.1)
                    != krill_proto::agent::canonical_id(&fp.1)
                {
                    agent_changed_bots
                        .insert(bot_key, krill_proto::agent::canonical_id(&old.1).to_owned());
                }
            }
        }
        if changed_bots.is_empty() {
            return;
        }
        for (host, bot_id) in agent_changed_bots.keys() {
            self.detach_live_bot_panes_for_provider_switch(host, bot_id, cx);
        }
        let visible_keys: Vec<ChatKey> = self
            .visible_chat_panes(cx)
            .into_iter()
            .map(|(pane, sid)| (self.layout.host(pane).clone(), sid))
            .collect();
        for key in visible_keys {
            let Some(bot_id) = self.bound_bot_id_for_chat(&key, cx) else {
                continue;
            };
            let bot_key = (key.0.clone(), bot_id.clone());
            if !changed_bots.contains(&bot_key) {
                continue;
            }
            if let Some(prev_bot_agent) = agent_changed_bots.get(&bot_key)
                && let Some(bot) = self
                    .sidebar_bots
                    .iter()
                    .find(|b| b.host == key.0 && b.id == bot_id)
            {
                let next_agent = krill_proto::agent::canonical_id(&bot.agent_id).to_owned();
                let session_active_agent = self
                    .bot_chat_state(&key)
                    .map(|st| krill_proto::agent::canonical_id(st.active_agent_id.trim()))
                    .filter(|id| !id.is_empty())
                    .or_else(|| {
                        self.chat_bot_session_summary(&key)
                            .and_then(|s| s.active_agent_id.as_deref())
                            .map(|id| krill_proto::agent::canonical_id(id.trim()))
                            .filter(|id| !id.is_empty())
                    });
                let has_session_override = session_active_agent
                    .is_some_and(|sa| sa != prev_bot_agent.as_str() && sa != next_agent.as_str());
                if !has_session_override
                    && let Some(log) = self.chat.logs.get_mut(&key)
                    && !next_agent.is_empty()
                    && krill_proto::agent::canonical_id(&log.agent) != next_agent
                {
                    log.switch_agent(next_agent);
                }
            }
            self.refresh_bot_chat_state(&key, cx);
            self.refresh_chat_composer(&key, true, cx);
        }
    }

    fn is_chat_session_exited(&self, key: &ChatKey, cx: &gpui::App) -> bool {
        if self.effective_bot_lifecycle(key) == Some(krill_proto::bots::BotSessionLifecycle::Closed)
        {
            return true;
        }
        if self.is_bot_session_at_rest(key) || self.is_bot_session_structured(key) {
            return false;
        }
        self.session_agent_state(&key.0, key.1, cx) == krill_proto::control::AgentState::Exited
            || self.chat_bot_session_summary(key).is_some_and(|s| {
                !krill_bots_ui::bots::is_ready_bot_session(s, self.bot_chat_state(key))
            })
    }

    /// Returns why prompt submission is currently blocked without dropping the user's draft
    /// (`CHAT-3` startup/linking guard, `CHAT-8` paused/exited guard, and `S-02` auto-resume).
    pub(super) fn chat_submit_blocked_reason(
        &self,
        key: &ChatKey,
        cx: &gpui::App,
    ) -> Option<ChatSubmitBlock> {
        let has_bot_rpc =
            self.bound_bot_id_for_chat(key, cx).is_some() && self.bot_rpc_on(&key.0).is_some();
        if let Some(bot) = self.chat_bot(key) {
            if bot.paused {
                return Some(ChatSubmitBlock::PausedBot);
            }
            if self
                .bot_ui
                .opening
                .contains(&(key.0.clone(), bot.id.clone()))
            {
                return Some(ChatSubmitBlock::Starting);
            }
            // S-02: Non-paused bot chats with `has_bot_rpc` auto-resume dormant/exited sessions
            // through `SendBotChatPrompt` (`FLOW-4`), so only block when Bot RPC is unavailable.
            if !has_bot_rpc
                && bot
                    .sessions
                    .iter()
                    .find(|s| s.session_id == key.1)
                    .is_some_and(|s| {
                        !krill_bots_ui::bots::is_ready_bot_session(s, self.bot_chat_state(key))
                    })
            {
                return Some(ChatSubmitBlock::ExitedSession);
            }
        }
        if !has_bot_rpc
            && !self.is_bot_session_ready(key)
            && self.session_agent_state(&key.0, key.1, cx)
                == krill_proto::control::AgentState::Exited
        {
            return Some(ChatSubmitBlock::ExitedSession);
        }
        if let Some(pane) = self.chat_pane(key)
            && let Some(live) = self.live.get(&pane)
            && live.pane.account_switching()
        {
            return Some(if live.pane.account_switch_failed() {
                ChatSubmitBlock::AccountSwitchFailed
            } else {
                ChatSubmitBlock::AccountSwitching
            });
        }
        if self.is_chat_without_agent(key, cx) {
            if self.resolved_selected_chat_provider(key, cx).is_none() {
                return Some(ChatSubmitBlock::NoAgent);
            }
            // A provider is selected to replace this empty shell on first submit; submission
            // spawns a new agent session instead of typing into the bare shell PTY.
            return None;
        }
        // When routing via daemon Bot RPC (`SendBotChatPrompt`), `krilld` awaits `preamble_gate`
        // server-side even before the desktop PTY viewer finishes attaching. Otherwise, guard a
        // freshly attaching unlinked pane so Enter never clears & drops the draft (`CHAT-3`).
        if !has_bot_rpc && self.is_pty_chat_pane_unlinked(key) {
            return Some(ChatSubmitBlock::Starting);
        }
        None
    }

    fn is_pty_chat_pane_unlinked(&self, key: &ChatKey) -> bool {
        #[cfg(test)]
        if self.chat.send_input.is_some() {
            return false;
        }
        self.chat_pane(key)
            .and_then(|pane| self.live.get(&pane))
            .is_some_and(|live| {
                !live.pane.is_linked()
                    && !live.pane.is_closed()
                    && !live.pane.is_cold()
                    && !live.suspended
                    && live.error.is_none()
            })
    }

    pub(super) fn chat_host_label(
        &self,
        host: &krill_app_core::hosts::HostId,
        cx: &gpui::App,
    ) -> SharedString {
        match host {
            krill_app_core::hosts::HostId::Local => {
                if let Some(name) = local_machine_hostname() {
                    name.into()
                } else {
                    krill_app_core::i18n::catalog::bots::HOST_LOCAL
                        .mac_or(krill_app_core::i18n::catalog::other_os::HOST_LOCAL)
                        .get()
                        .into()
                }
            }
            krill_app_core::hosts::HostId::Remote(id) => self.remote_host_name(id, cx).into(),
        }
    }

    /// Probes the local `agy --version` once asynchronously so the composer footer chip can
    /// display `내 agy · v1.5.x` (`NativeChatAntigravityAuthChip`) without blocking the UI thread.
    pub(super) fn ensure_agy_version(&mut self, cx: &mut Context<Self>) {
        if self.chat.agy_version_probe_started {
            return;
        }
        self.chat.agy_version_probe_started = true;
        #[cfg(test)]
        if self.chat.agy_version.is_some() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let version = cx
                .background_executor()
                .spawn(async move {
                    let output = krill_proto::os::background_command("agy")
                        .arg("--version")
                        .stdin(std::process::Stdio::null())
                        .output()
                        .ok()?;
                    if !output.status.success() {
                        return None;
                    }
                    parse_cli_version(&String::from_utf8_lossy(&output.stdout))
                })
                .await;
            if let Some(version) = version {
                this.update(cx, |this, cx| {
                    this.chat.agy_version = Some(version);
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    /// Updates a bot's permission mode optimistically on `host` and persists it via `UpdateBot`.
    pub(super) fn set_bot_permission(
        &mut self,
        host: krill_app_core::hosts::HostId,
        bot_id: krill_proto::bots::BotId,
        permission: krill_proto::agent::Permission,
        cx: &mut Context<Self>,
    ) {
        if let Some(b) = self
            .sidebar_bots
            .iter_mut()
            .find(|b| b.host == host && b.id == bot_id)
        {
            b.permission = permission;
        }
        if let Some(entry) = self.bot_ui.hosts.get_mut(&host)
            && let Some(b) = entry.snapshot.bots.iter_mut().find(|b| b.id == bot_id)
        {
            b.permission = permission;
        }
        for (k, cached) in &mut self.chat.cached_bots {
            if k.0 == host && cached.id == bot_id {
                cached.permission = permission;
            }
        }
        for (k, st) in &mut self.chat.bot_chat_states {
            if k.0 == host && st.bot_id == bot_id {
                st.permission_mode = permission;
            }
        }
        cx.notify();
        let Some(rpc) = self.bot_rpc_on(&host) else {
            return;
        };
        let host_owned = host;
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    krill_bots_ui::bots::rpc::call_checked(
                        &rpc,
                        &krill_proto::bots::BotRpcRequest::UpdateBot(Box::new(
                            krill_proto::bots::UpdateBotParams {
                                bot_id,
                                name: None,
                                description: None,
                                emoji: krill_proto::bots::FieldPatch::Unchanged,
                                avatar: krill_proto::bots::FieldPatch::Unchanged,
                                agent_id: None,
                                model: krill_proto::bots::FieldPatch::Unchanged,
                                effort: krill_proto::bots::FieldPatch::Unchanged,
                                permission_mode: Some(permission),
                                workspace: krill_proto::bots::FieldPatch::Unchanged,
                                paused: None,
                                first_run_completed: None,
                                notifications: None,
                                schedules: None,
                                look_around: None,
                                memory_tidy: None,
                                mcp_tools: None,
                                can_orchestrate_bots: None,
                            },
                        )),
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                if let Err(err) = res {
                    this.notice = Some(err);
                    cx.notify();
                }
                this.refresh_bots_for_host(&host_owned, true, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Removes an MCP tool named in a `ToolAdded` chat card via `GetBot` + `UpdateBot`,
    /// marking the card removed only after the daemon confirms the update.
    pub(super) fn remove_bot_tool_from_card(
        &mut self,
        key: ChatKey,
        abs_idx: usize,
        bot_id: krill_proto::bots::BotId,
        tool_name: &str,
        cx: &mut Context<Self>,
    ) {
        let host = key.0.clone();
        let Some(rpc) = self.bot_rpc_on(&host) else {
            return;
        };
        let target_name = tool_name.trim().to_owned();
        if target_name.is_empty() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let res =
                cx.background_executor()
                    .spawn(async move {
                        let bot = match krill_bots_ui::bots::rpc::call_checked(
                            &rpc,
                            &krill_proto::bots::BotRpcRequest::GetBot {
                                bot_id: bot_id.clone(),
                            },
                        )? {
                            krill_proto::bots::BotRpcResponse::Bot(b) => *b,
                            other => {
                                return Err(
                                    krill_app_core::i18n::catalog::bots::ERR_UNEXPECTED_RESPONSE
                                        .format(&[("detail", &format!("GetBot: {other:?}"))]),
                                );
                            }
                        };
                        let mut next_tools = bot.mcp_tools;
                        let before = next_tools.len();
                        next_tools.retain(|t| {
                            !(t.id.eq_ignore_ascii_case(&target_name)
                                || t.name.eq_ignore_ascii_case(&target_name))
                        });
                        if next_tools.len() == before {
                            return Err(ctext::TOOL_NOT_CONFIGURED
                                .format(&[("name", target_name.as_str())]));
                        }
                        krill_bots_ui::bots::rpc::call_checked(
                            &rpc,
                            &krill_proto::bots::BotRpcRequest::UpdateBot(Box::new(
                                krill_proto::bots::UpdateBotParams {
                                    bot_id,
                                    name: None,
                                    description: None,
                                    emoji: krill_proto::bots::FieldPatch::Unchanged,
                                    avatar: krill_proto::bots::FieldPatch::Unchanged,
                                    agent_id: None,
                                    model: krill_proto::bots::FieldPatch::Unchanged,
                                    effort: krill_proto::bots::FieldPatch::Unchanged,
                                    permission_mode: None,
                                    workspace: krill_proto::bots::FieldPatch::Unchanged,
                                    paused: None,
                                    first_run_completed: None,
                                    notifications: None,
                                    schedules: None,
                                    look_around: None,
                                    memory_tidy: None,
                                    mcp_tools: Some(next_tools),
                                    can_orchestrate_bots: None,
                                },
                            )),
                        )
                    })
                    .await;
            this.update(cx, |this, cx| {
                match res {
                    Ok(krill_proto::bots::BotRpcResponse::Bot(_)) => {
                        this.chat
                            .resolved_bot_cards
                            .insert((key, abs_idx), BotCardResolution::Removed);
                        this.refresh_bots_for_host(&host, true, cx);
                    }
                    Ok(other) => {
                        this.notice = Some(
                            krill_app_core::i18n::catalog::bots::ERR_UNEXPECTED_RESPONSE
                                .format(&[("detail", &format!("UpdateBot: {other:?}"))]),
                        );
                    }
                    Err(err) => {
                        this.notice = Some(err);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn focus_queued_chat_prompt(
        &mut self,
        key: &ChatKey,
        queued_id: u64,
        cx: &mut Context<Self>,
    ) {
        if self.chat.queued_focused.insert(key.clone(), queued_id) != Some(queued_id) {
            cx.notify();
        }
    }

    /// Loads an editable queued message back into the composer for editing (`#47346`).
    /// Preserves any existing unsent composer draft, tracks original queue position, and
    /// restores inline image tokens (CHAT-27).
    pub(super) fn edit_queued_chat_prompt(
        &mut self,
        key: &ChatKey,
        queued_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((pos, queued)) = self.chat.logs.get_mut(key).and_then(|log| {
            let pos = log.queued_prompts.iter().position(|q| q.id == queued_id)?;
            if log
                .queued_prompts
                .get(pos)
                .is_none_or(|q| q.display_text.trim().is_empty())
            {
                return None;
            }
            log.queued_prompts.remove(pos).map(|q| (pos, q))
        }) else {
            return;
        };
        if self.chat.queued_focused.get(key) == Some(&queued_id) {
            self.chat.queued_focused.remove(key);
        }
        // Preserve any unsent draft + attachments currently in the composer before loading the edit.
        let existing_draft = self
            .chat
            .inputs
            .get(key)
            .map(|(inp, _)| {
                let state = inp.read(cx);
                strip_image_token_spans(state.value().as_ref(), state.tokens())
            })
            .unwrap_or_default();
        let existing_atts = self
            .chat
            .draft_attachments
            .get(key)
            .cloned()
            .unwrap_or_default();
        if (!existing_draft.trim().is_empty() || !existing_atts.is_empty())
            && !self.chat.editing_queued.contains(key)
        {
            self.chat
                .editing_queued_saved_draft
                .insert(key.clone(), (existing_draft, existing_atts));
        }
        self.chat.side_chat_mode.remove(key);
        self.chat.reply_targets.remove(key);
        self.chat.editing_queued.insert(key.clone());
        self.chat.editing_queued_pos.insert(key.clone(), pos);
        if queued.attachments.is_empty() {
            self.chat.draft_attachments.remove(key);
        } else {
            self.chat
                .draft_attachments
                .insert(key.clone(), queued.attachments);
        }
        self.chat.image_tokens.remove(key);
        // A queued reply comes back as its banner and the words typed, not as quote markup.
        let text = match selection_quote::ActiveReplyTarget::split(&queued.display_text) {
            Some((reply, words)) => {
                let words = words.to_owned();
                self.chat.reply_targets.insert(key.clone(), reply);
                words
            }
            None => queued.display_text,
        };
        let input = self.ensure_chat_input(key.clone(), window, cx);
        input.update(cx, |state, cx| {
            state.set_value(text, window, cx);
            state.focus(window, cx);
        });
        self.sync_chat_image_tokens(key, &input, window, cx);
        self.chat.history_cursor.remove(key);
        self.chat.history_saved_draft.remove(key);
        self.chat.pending_revision = self.chat.pending_revision.wrapping_add(1);
        cx.notify();
    }

    /// Steers (or immediately sends) a queued prompt out of the queue (`#47346`).
    pub(super) fn steer_queued_chat_prompt(
        &mut self,
        key: &ChatKey,
        queued_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.chat.prompt_tasks.contains_key(key)
            || self.chat.prompt_review.contains(key)
            || self.chat_composer_apply_in_flight(key)
        {
            return;
        }
        if self.chat_submit_blocked_reason(key, cx).is_some() || self.is_chat_without_agent(key, cx)
        {
            return;
        }
        let Some(pane) = self.chat_pane(key) else {
            return;
        };
        if self.paste_queue.has_pending_for(pane) {
            return;
        }
        let Some((pos, raw_payload, no_attachments)) = self.chat.logs.get(key).and_then(|log| {
            log.queued_prompts
                .iter()
                .position(|q| q.id == queued_id)
                .map(|pos| {
                    let item = &log.queued_prompts[pos];
                    (
                        pos,
                        item.submitted_payload.clone(),
                        item.attachments.is_empty(),
                    )
                })
        }) else {
            return;
        };
        let agent = self.chat_agent_id(key, cx);
        // S-06: Reject queued `/btw` / `/side` on bot chats; treat as `local_slash` on regular chats.
        let is_side_chat = side_chat::parse_leading_side_chat_command(&raw_payload).is_some();
        if is_side_chat && self.chat_bot(key).is_some() {
            if let Some(log) = self.chat.logs.get_mut(key) {
                log.queued_prompts.remove(pos);
            }
            if self.chat.queued_focused.get(key) == Some(&queued_id) {
                self.chat.queued_focused.remove(key);
            }
            self.notice = Some(ctext::SIDE_CHAT_UNSUPPORTED_NOTICE.get().to_owned());
            self.chat.pending_revision = self.chat.pending_revision.wrapping_add(1);
            cx.notify();
            return;
        }
        let has_bot_rpc =
            self.bound_bot_id_for_chat(key, cx).is_some() && self.bot_rpc_on(&key.0).is_some();
        if no_attachments && catalog::is_clear_slash_command_for_agent(&agent, &raw_payload) {
            if !has_bot_rpc && self.is_pty_chat_pane_unlinked(key) {
                return;
            }
            if let Some(log) = self.chat.logs.get_mut(key) {
                log.queued_prompts.remove(pos);
            }
            if self.chat.queued_focused.get(key) == Some(&queued_id) {
                self.chat.queued_focused.remove(key);
            }
            self.execute_chat_clear(key, pane, Some(window), cx);
            return;
        }
        let normalized_payload = if no_attachments {
            catalog::normalize_local_slash_payload(&agent, &raw_payload)
        } else {
            raw_payload
        };
        let session = key.1;
        let modes = self
            .live
            .get(&pane)
            .map_or_else(Default::default, |live| live.pane.modes());
        let (origin_epoch, origin_item, opens_terminal, base_local_slash) =
            self.pending_prompt_meta(key, &normalized_payload, no_attachments, cx);
        let local_slash = base_local_slash || is_side_chat;
        let bytes = if self.will_use_bot_chat_prompt_rpc(key, opens_terminal, local_slash, cx) {
            normalized_payload.as_bytes().to_vec()
        } else {
            if self.is_pty_chat_pane_unlinked(key) {
                return;
            }
            let krill_app_core::security::PastePlan::Immediate(bytes) =
                self.plan_terminal_paste(pane, normalized_payload.as_bytes(), modes, cx)
            else {
                self.chat.multiline_blocked.insert(key.clone());
                cx.notify();
                return;
            };
            bytes
        };
        let Some(queued) = self
            .chat
            .logs
            .get_mut(key)
            .and_then(|log| log.queued_prompts.remove(pos))
        else {
            return;
        };
        if self.chat.queued_focused.get(key) == Some(&queued_id) {
            self.chat.queued_focused.remove(key);
        }
        self.chat.multiline_blocked.remove(key);
        self.chat.pending_revision = self.chat.pending_revision.wrapping_add(1);
        self.cancel_auto_continue(key, cx);
        let submitted_at_ms = self.chat_now_epoch_ms();
        self.chat
            .pending_prompts
            .entry(key.clone())
            .or_default()
            .push(PendingChatPrompt {
                id: queued.id,
                origin_item,
                submitted_payload: normalized_payload.clone(),
                display_text: queued.display_text,
                attachments: queued.attachments,
                status: PendingStatus::Sending,
                submitted_at_ms,
            });
        self.chat
            .pending_epochs
            .insert((key.clone(), queued.id), origin_epoch);
        self.record_pending_origin_meta(key, queued.id, true);
        if let Some(list) = self.chat.lists.get_mut(&(pane, session)) {
            list.state.set_follow_mode(gpui::FollowMode::Tail);
        }
        self.dispatch_pending_chat_prompt(
            PendingDispatch {
                key: key.clone(),
                pane,
                session,
                pending_id: queued.id,
                submitted_payload: normalized_payload,
                bytes,
                modes,
                opens_terminal,
                local_slash,
                steer: true,
            },
            Some(window),
            cx,
        );
    }

    /// Re-sends the user prompt that preceded the assistant response at `abs_idx`.
    pub(super) fn retry_assistant_turn(
        &mut self,
        key: &ChatKey,
        abs_idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.chat_submit_blocked_reason(key, cx).is_some() || self.is_chat_without_agent(key, cx)
        {
            return;
        }
        if let Some((input, _)) = self.chat.inputs.get(key) {
            let input = input.clone();
            if Self::chat_input_is_composing(&input, window, cx) {
                return;
            }
        }
        // A task's answer goes with the message that task was given, and only it does.
        let task_of = |item: &ChatItem| work_run::is_task_row(item).then(|| item.tool_id.clone());
        let retried = self.chat.logs.get(key).and_then(|log| {
            let rel = abs_idx.checked_sub(log.base_index)?;
            let task = log.items.get(rel).and_then(|reply| task_of(reply));
            log.items[..rel.min(log.items.len())]
                .iter()
                .rev()
                .find_map(|item| {
                    if item.kind != ChatItemKind::User
                        || task_of(item) != task
                        || work_run::parse_inbound_notice(&item.text).is_some()
                        || bot_rows::is_orchestration_mail_prompt(&item.text)
                        || work_run::is_context_cleared_marker(&item.text)
                    {
                        return None;
                    }
                    let unwrapped = krill_proto::bots::strip_bot_prompt_wrappers(&item.text)
                        .unwrap_or(&item.text);
                    let (_, stripped) = bot_rows::parse_prompt_sender_tag(unwrapped);
                    let cleaned = krill_term::select::clean_text(stripped);
                    let file_paths: Vec<std::path::PathBuf> = item
                        .file_path
                        .lines()
                        .map(str::trim)
                        .filter(|p| !p.is_empty())
                        .map(std::path::PathBuf::from)
                        .collect();
                    if cleaned.trim().is_empty() && file_paths.is_empty() {
                        return None;
                    }
                    Some((cleaned, file_paths))
                })
        });
        let Some((prompt_text, file_paths)) = retried else {
            return;
        };
        let mut restored_atts = Vec::new();
        for path in file_paths {
            let resolved = if key.0.is_local() {
                path
            } else {
                self.chat
                    .images
                    .resolve_remote_preview(&path)
                    .map(std::path::Path::to_path_buf)
                    .unwrap_or(path)
            };
            if let Ok(att) = DraftAttachment::from_path_checked(resolved) {
                restored_atts.push(att);
            }
        }
        if prompt_text.trim().is_empty() && restored_atts.is_empty() {
            return;
        }
        // CHAT-11: Clear transient composer modes and staged attachments before re-sending so
        // unrelated files, `/btw` prefix, or queued-edit state cannot leak into the retried turn.
        self.chat.side_chat_mode.remove(key);
        self.chat.reply_targets.remove(key);
        self.chat.editing_queued.remove(key);
        self.chat.editing_queued_pos.remove(key);
        self.chat.editing_queued_saved_draft.remove(key);
        self.chat.draft_attachments.remove(key);
        self.chat.image_tokens.remove(key);
        if !restored_atts.is_empty() {
            self.chat
                .draft_attachments
                .insert(key.clone(), restored_atts);
        }
        let input = self.ensure_chat_input(key.clone(), window, cx);
        input.update(cx, |state, cx| {
            state.set_placeholder(ctext::PROMPT_PLACEHOLDER.get(), window, cx);
            state.set_value(prompt_text, window, cx);
        });
        if self.chat.draft_attachments.contains_key(key) {
            self.sync_chat_image_tokens(key, &input, window, cx);
        }
        self.submit_chat_prompt(key, window, cx);
    }

    /// Collects all locally readable images across every message in this chat transcript (`#47457`)
    /// so the lightbox's ←/→ arrows step seamlessly across messages.
    pub(super) fn collect_chat_gallery_images(
        &self,
        key: &ChatKey,
        is_remote: bool,
    ) -> (Vec<std::path::PathBuf>, Vec<usize>) {
        let mut paths = Vec::new();
        let mut numbers = Vec::new();
        if let Some(log) = self.chat.logs.get(key) {
            for entry in images::collect_chat_lightbox_images(
                log.base_index,
                &log.items,
                is_remote,
                |path| {
                    self.chat
                        .images
                        .resolve_remote_preview(path)
                        .map(std::path::Path::to_path_buf)
                },
            ) {
                paths.push(entry.path);
                numbers.push(entry.number);
            }
        }
        if let Some(pending) = self.chat.pending_prompts.get(key) {
            for entry in pending {
                let mut n = 0usize;
                for att in &entry.attachments {
                    if att.is_image {
                        n += 1;
                        paths.push(att.preview_path().to_path_buf());
                        numbers.push(n);
                    }
                }
                if n == 0 {
                    let (extracted, _) = extract_leading_local_image_paths(&entry.display_text);
                    for path in extracted {
                        let resolved = if is_remote {
                            self.chat
                                .images
                                .resolve_remote_preview(&path)
                                .map(std::path::Path::to_path_buf)
                        } else {
                            Some(path)
                        };
                        if let Some(path) = resolved {
                            n += 1;
                            paths.push(path);
                            numbers.push(n);
                        }
                    }
                }
            }
        }
        (paths, numbers)
    }

    /// Focuses an existing orchestration worker session or opens it in a tab from the worker dock.
    pub(super) fn open_worker_session_from_dock(
        &mut self,
        host: krill_app_core::hosts::HostId,
        session_id: SessionId,
        cx: &mut Context<Self>,
    ) {
        self.open_session_on(host, session_id, cx);
    }

    pub(super) fn chat_key(&self, pane: PaneId) -> Option<ChatKey> {
        Some((self.layout.host(pane).clone(), self.layout.session(pane)?))
    }

    /// 이 호스트·세션을 보여 주는 칸. 포커스 칸을 먼저 본다.
    fn chat_pane(&self, key: &ChatKey) -> Option<PaneId> {
        let shows = |pane: &PaneId| self.chat_key(*pane).as_ref() == Some(key);
        self.layout
            .focused()
            .filter(shows)
            .or_else(|| self.layout.visible().into_iter().find(shows))
    }

    /// Returns the single primary pane allowed to mount shared per-`ChatKey` GPUI input/scroll
    /// entities (`TextareaState`, `FindState.input`, `question_other_inputs`, and composer picker
    /// popovers) during a render pass.
    ///
    /// When two or more split panes in the active tab render the same `(HostId, SessionId)`, only
    /// the focused pane (or, when focus is on another pane, the first visible chat pane for `key`)
    /// mounts the live entities, preventing dual-mount `last_bounds` ping-pong (`geometry_changed`
    /// -> `cx.notify()` 60/120Hz infinite loop) and mouse/IME coordinate corruption.
    pub(super) fn primary_chat_pane_for_key(
        &self,
        key: &ChatKey,
        cx: &gpui::App,
    ) -> Option<PaneId> {
        let is_rendered_chat = |p: PaneId| {
            self.layout.file(p).is_none()
                && self.chat_key(p).as_ref() == Some(key)
                && self.is_pane_chat_view(p, cx)
                && !self.split_launchers.contains_key(&p)
                && !self.is_group_pane(p)
        };
        if let Some(zoomed) = self.layout.zoomed_pane() {
            return is_rendered_chat(zoomed).then_some(zoomed);
        }
        let visible = self.layout.visible();
        if let Some(focused) = self.layout.focused()
            && visible.contains(&focused)
            && is_rendered_chat(focused)
        {
            return Some(focused);
        }
        visible.into_iter().find(|&p| is_rendered_chat(p))
    }

    pub(super) fn is_primary_chat_pane_for_key(
        &self,
        pane: PaneId,
        key: &ChatKey,
        cx: &gpui::App,
    ) -> bool {
        self.primary_chat_pane_for_key(key, cx)
            .is_none_or(|primary| primary == pane)
    }

    pub(super) fn focus_chat_pane_for_input(&mut self, pane: PaneId, cx: &mut Context<Self>) {
        if self.layout.focused() != Some(pane) {
            self.change(false, cx, |l| l.focus(pane));
            self.files.refocus = false;
        }
    }

    pub(super) fn active_session_id(&self) -> Option<SessionId> {
        let pane = self.layout.focused()?;
        if self.layout.file(pane).is_some() {
            return None;
        }
        self.layout.session(pane)
    }

    // Term and background tabs keep their lists. Only a closed pane or a
    // reassigned terminal invalidates its cached reader anchor/follow intent.
    pub(super) fn prune_chat_lists(&mut self) {
        if self.chat.lists.is_empty() {
            return;
        }
        let layout = &self.layout;
        self.chat.lists.retain(|(pane, session), list| {
            layout.pane_exists(*pane)
                && layout.file(*pane).is_none()
                && layout.session(*pane) == Some(*session)
                && layout.host(*pane) == &list.host
        });
    }

    /// After a layout change, drops per-session chat state no pane shows any more.
    /// Migrates chat transcript, composer draft, scroll list, and bot metadata in place when a
    /// session hands off to `to` during an account switch. Existing messages remain visible until
    /// `to` reports its bound transcript, preventing any blank-screen flash or lost draft.
    pub(super) fn rebind_chat_session(
        &mut self,
        host: &krill_app_core::hosts::HostId,
        from: SessionId,
        to: SessionId,
        panes: &[PaneId],
    ) {
        let old_key = (host.clone(), from);
        let new_key = (host.clone(), to);
        let chat = &mut self.chat;

        // Cancel stale in-flight I/O tied to the retired session.
        chat.poll_tasks.remove(&old_key);
        chat.poll_generations.remove(&old_key);
        chat.poll_failed.remove(&old_key);
        chat.poll_failure_reasons.remove(&old_key);
        chat.composer_poll_tasks.remove(&old_key);
        chat.composer_poll_generations.remove(&old_key);
        chat.composer_applies.remove(&old_key);
        chat.composer_models_in_flight.remove(&old_key);
        chat.composer_models_retry_tasks.remove(&old_key);
        chat.composer_models_retry_attempts.remove(&old_key);
        chat.composer_models_bot_fallback_in_flight.remove(&old_key);
        chat.composer_models_bot_fallback_tried.remove(&old_key);
        chat.last_composer_poll.remove(&old_key);
        chat.earlier_tasks.remove(&old_key);
        chat.earlier_retry_after.remove(&old_key);
        chat.earlier_failures.remove(&old_key);
        chat.fold_live_grace_timers.remove(&old_key);
        chat.request_tasks.remove(&old_key);
        chat.prompt_tasks.remove(&old_key);
        chat.turn_tasks.retain(|(k, _), _| k != &old_key);
        chat.attach_tasks.retain(|(k, _), _| k != &old_key);
        chat.autocomplete.remove(&old_key);
        chat.autocomplete_missed_at.remove(&old_key);
        chat.fork_rewind_tasks.remove(&old_key);
        chat.prompt_cache_timers.remove(&old_key);
        chat.turn_diff_cache.remove(&old_key);
        chat.suggestions_cache.remove(&old_key);
        chat.inline_visual_cache.remove(&old_key);
        chat.stop_cooldown.remove(&old_key);
        chat.stop_cooldown_timers.remove(&old_key);
        chat.auto_continue.remove(&old_key);
        chat.selected_providers.remove(&old_key);

        let carried_epoch = chat.logs.get(&old_key).map_or(0, |l| l.epoch);
        if let Some(mut log) = chat.logs.remove(&old_key) {
            log.offset = 0;
            log.seeded = false;
            log.earlier = None;
            log.meta = ComposerMeta::default();
            log.rate_limited_account = None;
            log.rate_limit_account_switched = false;
            log.replace_on_next_poll = !log.items.is_empty();
            chat.logs.entry(new_key.clone()).or_insert(log);
        }
        for &pane in panes {
            if let Some(list) = chat.lists.remove(&(pane, from)) {
                chat.lists.entry((pane, to)).or_insert(list);
            }
        }
        if let Some(input) = chat.inputs.remove(&old_key) {
            chat.inputs.entry(new_key.clone()).or_insert(input);
        }
        if let Some(bot) = chat.cached_bots.remove(&old_key) {
            chat.cached_bots.entry(new_key.clone()).or_insert(bot);
        }
        if let Some(cutoff) = chat.cleared_cutoffs.remove(&old_key) {
            chat.cleared_cutoffs
                .entry(new_key.clone())
                .or_insert(cutoff);
        }
        if let Some(find) = chat.finds.remove(&old_key) {
            chat.finds.entry(new_key.clone()).or_insert(find);
        }
        if let Some(attachments) = chat.draft_attachments.remove(&old_key) {
            chat.draft_attachments
                .entry(new_key.clone())
                .or_insert(attachments);
        }
        if let Some(tokens) = chat.image_tokens.remove(&old_key) {
            chat.image_tokens.entry(new_key.clone()).or_insert(tokens);
        }
        if let Some(history) = chat.sent_history.remove(&old_key) {
            chat.sent_history.entry(new_key.clone()).or_insert(history);
        }
        if let Some(cursor) = chat.history_cursor.remove(&old_key) {
            chat.history_cursor.entry(new_key.clone()).or_insert(cursor);
        }
        if let Some(draft) = chat.history_saved_draft.remove(&old_key) {
            chat.history_saved_draft
                .entry(new_key.clone())
                .or_insert(draft);
        }
        if let Some(declined) = chat.auto_continue_declined.remove(&old_key) {
            chat.auto_continue_declined
                .entry(new_key.clone())
                .or_insert(declined);
        }
        if let Some(mut pending) = chat.pending_prompts.remove(&old_key) {
            let target_epoch = chat.logs.get(&new_key).map_or(carried_epoch, |l| l.epoch);
            for entry in &mut pending {
                // The old session's `prompt_tasks` was cancelled on rebind; avoid stranding
                // entries in `Sending` and keep their epoch + rebased markers aligned with
                // `new_key` so transcript polling on the replacement session reconciles them.
                if entry.status == PendingStatus::Sending {
                    entry.status = PendingStatus::Queued;
                }
                entry.origin_item = 0;
                chat.pending_epochs.remove(&(old_key.clone(), entry.id));
                chat.rebased_pending_prompts
                    .remove(&(old_key.clone(), entry.id));
                if chat
                    .cancelling_pending_prompts
                    .remove(&(old_key.clone(), entry.id))
                {
                    chat.cancelling_pending_prompts
                        .insert((new_key.clone(), entry.id));
                }
                if chat
                    .promoting_pending_prompts
                    .remove(&(old_key.clone(), entry.id))
                {
                    chat.promoting_pending_prompts
                        .insert((new_key.clone(), entry.id));
                }
                chat.pending_epochs
                    .insert((new_key.clone(), entry.id), target_epoch);
                chat.rebased_pending_prompts
                    .insert((new_key.clone(), entry.id));
            }
            chat.pending_prompts
                .entry(new_key.clone())
                .or_default()
                .extend(pending);
        }
        if chat.prompt_review.remove(&old_key) {
            chat.prompt_review.insert(new_key.clone());
        }
        if chat.prompt_failed.remove(&old_key) {
            chat.prompt_failed.insert(new_key.clone());
        }
        if let Some(err) = chat.prompt_error_messages.remove(&old_key) {
            chat.prompt_error_messages
                .entry(new_key.clone())
                .or_insert(err);
        }
        if let Some(err) = chat.dismissed_bot_session_errors.remove(&old_key) {
            chat.dismissed_bot_session_errors
                .entry(new_key.clone())
                .or_insert(err);
        }
        let moved_memory_notes: Vec<u64> = chat
            .open_memory_notes
            .iter()
            .filter_map(|(k, at_ms)| (k == &old_key).then_some(*at_ms))
            .collect();
        for at_ms in moved_memory_notes {
            chat.open_memory_notes.remove(&(old_key.clone(), at_ms));
            chat.open_memory_notes.insert((new_key.clone(), at_ms));
        }
        if chat.multiline_blocked.remove(&old_key) {
            chat.multiline_blocked.insert(new_key.clone());
        }
        if chat.quick_menu.remove(&old_key) {
            chat.quick_menu.insert(new_key.clone());
        }
        if let Some(popover) = chat.composer_popover.remove(&old_key) {
            chat.composer_popover
                .entry(new_key.clone())
                .or_insert(popover);
        }
        if chat.permission_picker.remove(&old_key) {
            chat.permission_picker.insert(new_key.clone());
        }
        if chat.agy_auth_picker.remove(&old_key) {
            chat.agy_auth_picker.insert(new_key.clone());
        }
        if chat.worker_dock_expanded.remove(&old_key) {
            chat.worker_dock_expanded.insert(new_key.clone());
        }
        if chat.streaming_reasoning_expanded.remove(&old_key) {
            chat.streaming_reasoning_expanded.insert(new_key.clone());
        }
        if chat.worker_keep_open.remove(&old_key) {
            chat.worker_keep_open.insert(new_key.clone());
        }
        if let Some(prefix) = chat.side_chat_mode.remove(&old_key) {
            chat.side_chat_mode.entry(new_key.clone()).or_insert(prefix);
        }
        if let Some(reply) = chat.reply_targets.remove(&old_key) {
            chat.reply_targets.entry(new_key.clone()).or_insert(reply);
        }
        if chat.side_chat_had_text.remove(&old_key) {
            chat.side_chat_had_text.insert(new_key.clone());
        }
        if chat.editing_queued.remove(&old_key) {
            chat.editing_queued.insert(new_key.clone());
        }
        if let Some(pos) = chat.editing_queued_pos.remove(&old_key) {
            chat.editing_queued_pos
                .entry(new_key.clone())
                .or_insert(pos);
        }
        if let Some(saved) = chat.editing_queued_saved_draft.remove(&old_key) {
            chat.editing_queued_saved_draft
                .entry(new_key.clone())
                .or_insert(saved);
        }
        if let Some(focused_id) = chat.queued_focused.remove(&old_key) {
            chat.queued_focused
                .entry(new_key.clone())
                .or_insert(focused_id);
        }
        if let Some(sq) = &mut chat.selection_quote
            && sq.key == old_key
        {
            sq.key = new_key.clone();
        }
        if let Some(query) = chat.resume_search.remove(&old_key) {
            chat.resume_search.entry(new_key.clone()).or_insert(query);
        }
        if let Some((k, _)) = &mut chat.resume_toast
            && *k == old_key
        {
            *k = new_key.clone();
        }
        let moved_epochs: Vec<_> = chat
            .pending_epochs
            .keys()
            .filter(|(k, _)| k == &old_key)
            .cloned()
            .collect();
        for old_entry in moved_epochs {
            if let Some(epoch) = chat.pending_epochs.remove(&old_entry) {
                chat.pending_epochs
                    .entry((new_key.clone(), old_entry.1))
                    .or_insert(epoch);
            }
            if chat.rebased_pending_prompts.remove(&old_entry) {
                chat.rebased_pending_prompts
                    .insert((new_key.clone(), old_entry.1));
            }
            if let Some(origin_at) = chat.pending_origin_at_ms.remove(&old_entry) {
                chat.pending_origin_at_ms
                    .entry((new_key.clone(), old_entry.1))
                    .or_insert(origin_at);
            }
            if chat.pending_origin_was_working.remove(&old_entry) {
                chat.pending_origin_was_working
                    .insert((new_key.clone(), old_entry.1));
            }
            if chat.cancelling_pending_prompts.remove(&old_entry) {
                chat.cancelling_pending_prompts
                    .insert((new_key.clone(), old_entry.1));
            }
            if chat.promoting_pending_prompts.remove(&old_entry) {
                chat.promoting_pending_prompts
                    .insert((new_key.clone(), old_entry.1));
            }
            if chat.pending_saw_working.remove(&old_entry) {
                chat.pending_saw_working
                    .insert((new_key.clone(), old_entry.1));
            }
        }
        // Clean up any cancelling_pending_prompts entries left on old_key (e.g. without a
        // matching pending_epochs entry); migrate only if pending_id moved to new_key.
        let orphan_cancelling: Vec<_> = chat
            .cancelling_pending_prompts
            .iter()
            .filter(|(k, _)| k == &old_key)
            .cloned()
            .collect();
        for old_entry in orphan_cancelling {
            chat.cancelling_pending_prompts.remove(&old_entry);
            if chat
                .pending_prompts
                .get(&new_key)
                .is_some_and(|entries| entries.iter().any(|p| p.id == old_entry.1))
            {
                chat.cancelling_pending_prompts
                    .insert((new_key.clone(), old_entry.1));
            }
        }
        // Same cleanup/migration for promoting_pending_prompts.
        let orphan_promoting: Vec<_> = chat
            .promoting_pending_prompts
            .iter()
            .filter(|(k, _)| k == &old_key)
            .cloned()
            .collect();
        for old_entry in orphan_promoting {
            chat.promoting_pending_prompts.remove(&old_entry);
            if chat
                .pending_prompts
                .get(&new_key)
                .is_some_and(|entries| entries.iter().any(|p| p.id == old_entry.1))
            {
                chat.promoting_pending_prompts
                    .insert((new_key.clone(), old_entry.1));
            }
        }
        let moved_others: Vec<_> = chat
            .question_other_inputs
            .keys()
            .filter(|(k, _)| k == &old_key)
            .cloned()
            .collect();
        for old_entry in moved_others {
            if let Some(input) = chat.question_other_inputs.remove(&old_entry) {
                chat.question_other_inputs
                    .entry((new_key.clone(), old_entry.1.clone()))
                    .or_insert(input);
            }
            if let Some(sub) = chat.question_other_subs.remove(&old_entry) {
                chat.question_other_subs
                    .entry((new_key.clone(), old_entry.1))
                    .or_insert(sub);
            }
        }
        chat.bot_structured_prompt_inputs
            .retain(|(k, _), _| k != &old_key);
        chat.bot_structured_prompt_input_subs
            .retain(|(k, _), _| k != &old_key);
        let moved_batch_steps: Vec<_> = chat
            .question_batch_step
            .keys()
            .filter(|(k, _)| k == &old_key)
            .cloned()
            .collect();
        for old_entry in moved_batch_steps {
            if let Some(step) = chat.question_batch_step.remove(&old_entry) {
                chat.question_batch_step
                    .entry((new_key.clone(), old_entry.1))
                    .or_insert(step);
            }
        }
        let moved_batch_answers: Vec<_> = chat
            .question_batch_answers
            .keys()
            .filter(|(k, _)| k == &old_key)
            .cloned()
            .collect();
        for old_entry in moved_batch_answers {
            if let Some(ans) = chat.question_batch_answers.remove(&old_entry) {
                chat.question_batch_answers
                    .entry((new_key.clone(), old_entry.1))
                    .or_insert(ans);
            }
        }
        let moved_approval_focus: Vec<_> = chat
            .approval_focus
            .keys()
            .filter(|(k, _)| k == &old_key)
            .cloned()
            .collect();
        for old_entry in moved_approval_focus {
            if let Some(handle) = chat.approval_focus.remove(&old_entry) {
                chat.approval_focus
                    .entry((new_key.clone(), old_entry.1))
                    .or_insert(handle);
            }
        }
        let moved_approval_auto: Vec<_> = chat
            .approval_auto_focused
            .iter()
            .filter(|(k, _)| k == &old_key)
            .cloned()
            .collect();
        for old_entry in moved_approval_auto {
            if chat.approval_auto_focused.remove(&old_entry) {
                chat.approval_auto_focused
                    .insert((new_key.clone(), old_entry.1));
            }
        }
        let moved_cards: Vec<_> = chat
            .resolved_bot_cards
            .keys()
            .filter(|(k, _)| k == &old_key)
            .cloned()
            .collect();
        for old_entry in moved_cards {
            if let Some(res) = chat.resolved_bot_cards.remove(&old_entry) {
                chat.resolved_bot_cards
                    .entry((new_key.clone(), old_entry.1))
                    .or_insert(res);
            }
        }
        match &mut chat.focus_pending {
            Some(ChatFocus::Composer(k) | ChatFocus::Terminal(k)) if *k == old_key => {
                *k = new_key.clone();
            }
            _ => {}
        }
        chat.last_poll = None;
        let old_voice = super::voice::VoiceComposerTarget::Chat(old_key);
        let new_voice = super::voice::VoiceComposerTarget::Chat(new_key);
        self.voice.rebind_target(&old_voice, &new_voice);
    }

    /// An in-flight prompt send is left to finish.
    pub(super) fn prune_chat_sessions(&mut self) {
        let layout = &self.layout;
        let live_panes: BTreeSet<PaneId> = (0..layout.tabs().len())
            .flat_map(|index| layout.tab_panes(index))
            .collect();
        let shown: BTreeSet<ChatKey> = live_panes
            .iter()
            .filter_map(|&pane| self.chat_key(pane))
            .collect();
        let orch = &self.orch_snapshot;
        let remote_orch = &self.remote_orch_snapshots;
        let has_dispatch = |(host, id): &(krill_app_core::hosts::HostId, String)| {
            if host.is_local() {
                orch.dispatches.iter().any(|d| &d.id == id)
            } else {
                remote_orch
                    .get(host)
                    .is_some_and(|store| store.dispatches.iter().any(|d| &d.id == id))
            }
        };
        let archived_key = self
            .bot_ui
            .panel
            .archived_chat_view
            .as_ref()
            .map(|(h, _, sid)| (h.clone(), *sid));
        // A message krilld still holds keeps its bubble for when its Home is opened again.
        let waiting: BTreeSet<ChatKey> = self
            .chat
            .pending_prompts
            .keys()
            .filter(|key| !shown.contains(key) && self.is_direct_bot_home(key))
            .cloned()
            .collect();
        let chat = &mut self.chat;
        let keep = |key: &ChatKey| shown.contains(key);
        let keep_log = |key: &ChatKey| shown.contains(key) || archived_key.as_ref() == Some(key);
        for key in waiting.iter().filter(|key| !keep_log(key)) {
            // The transcript is read anew then.
            for entry in chat.pending_prompts.get_mut(key).into_iter().flatten() {
                entry.origin_item = 0;
                chat.pending_epochs.insert((key.clone(), entry.id), 0);
                chat.rebased_pending_prompts.insert((key.clone(), entry.id));
            }
        }
        chat.pane_widths.retain(|pane, _| live_panes.contains(pane));
        chat.auth_prompt_screen_cache
            .borrow_mut()
            .retain(|pane, _| live_panes.contains(pane));
        chat.composer_non_empty.retain(|key, _| keep(key));
        chat.launch_prompt_tasks
            .retain(|pane, _| live_panes.contains(pane));
        chat.carried_drafts
            .retain(|pane, _| live_panes.contains(pane));
        chat.bot_chat_states.retain(|key, _| keep(key));
        chat.bot_state_tasks.retain(|key, _| keep(key));
        chat.bot_state_generations.retain(|key, _| keep(key));
        chat.bot_agent_switch_tasks.retain(|key, _| keep(key));
        chat.bot_agent_switch_pending.retain(keep);
        chat.bot_takeover_tasks.retain(|key, _| keep(key));
        chat.bot_takeover_busy.retain(|key, _| keep(key));
        chat.bot_structured_prompt_tasks.retain(|key, _| keep(key));
        chat.bot_structured_prompt_pending
            .retain(|key, _| keep(key));
        chat.bot_structured_prompt_selected
            .retain(|(key, _), _| keep(key));
        chat.bot_structured_prompt_inputs
            .retain(|(key, _), _| keep(key));
        chat.bot_structured_prompt_input_subs
            .retain(|(key, _), _| keep(key));
        chat.selected_providers.retain(|key, _| keep(key));
        chat.poll_failed.retain(keep);
        chat.poll_failure_reasons.retain(|key, _| keep(key));
        chat.poll_tasks.retain(|key, _| keep(key));
        chat.poll_generations.retain(|key, _| keep(key));
        chat.cleared_cutoffs.retain(|key, _| keep(key));
        chat.cached_bots.retain(|key, _| keep(key));
        chat.logs.retain(|key, _| keep_log(key));
        chat.inputs.retain(|key, _| keep(key));
        chat.quick_menu.retain(keep);
        chat.composer_popover.retain(|key, _| keep(key));
        chat.permission_picker.retain(keep);
        chat.agy_auth_picker.retain(keep);
        chat.worker_dock_expanded.retain(keep);
        chat.worker_dock_cleared.retain(has_dispatch);
        let live_prefixes: Vec<String> = shown
            .iter()
            .map(|key| format!("{}:", ChatState::thinking_pane_key(key)))
            .collect();
        chat.show_original_thinking
            .retain(|entry| live_prefixes.iter().any(|prefix| entry.starts_with(prefix)));
        chat.streaming_reasoning_expanded.retain(keep);
        chat.worker_dock_owner_stopped.retain(has_dispatch);
        chat.worker_keep_open.retain(keep);
        chat.worker_banner_kept.retain(has_dispatch);
        chat.side_chat_mode.retain(|key, _| keep(key));
        chat.side_chat_had_text.retain(keep);
        chat.reply_targets.retain(|key, _| keep(key));
        chat.editing_queued.retain(keep);
        chat.editing_queued_pos.retain(|key, _| keep(key));
        chat.editing_queued_saved_draft.retain(|key, _| keep(key));
        chat.queued_focused.retain(|key, _| keep(key));
        if chat
            .selection_quote
            .as_ref()
            .is_some_and(|sq| !keep(&sq.key))
        {
            chat.selection_quote = None;
            chat.selection_quote_dismissed = None;
        }
        chat.question_batch_step.retain(|(key, _), _| keep(key));
        chat.question_batch_answers.retain(|(key, _), _| keep(key));
        chat.approval_focus.retain(|(key, _), _| keep(key));
        chat.approval_auto_focused.retain(|(key, _)| keep(key));
        if chat
            .resume_toast
            .as_ref()
            .is_some_and(|(key, _)| !keep(key))
        {
            chat.resume_toast = None;
        }
        chat.resume_search.retain(|key, _| keep(key));
        chat.resolved_bot_cards.retain(|(key, _), _| keep(key));
        chat.composer_models_in_flight.retain(|key, _| keep(key));
        chat.composer_models_retry_tasks.retain(|key, _| keep(key));
        chat.composer_models_retry_attempts
            .retain(|key, _| keep(key));
        chat.composer_models_bot_fallback_in_flight.retain(keep);
        chat.composer_models_bot_fallback_tried.retain(keep);
        chat.finds.retain(|key, _| keep(key));
        chat.composer_poll_tasks.retain(|key, _| keep(key));
        chat.composer_poll_generations.retain(|key, _| keep(key));
        chat.composer_applies.retain(|key, _| keep(key));
        chat.earlier_tasks.retain(|key, _| keep(key));
        chat.earlier_retry_after.retain(|key, _| keep(key));
        chat.earlier_failures.retain(|key, _| keep(key));
        chat.fold_live_grace_timers.retain(|key, _| keep(key));
        chat.last_composer_poll.retain(|key, _| keep(key));
        chat.request_tasks.retain(|key, _| keep(key));
        chat.fork_rewind_tasks.retain(|key, _| keep(key));
        chat.prompt_cache_timers.retain(|key, _| keep(key));
        chat.turn_diff_cache.retain(|key, _| keep(key));
        chat.suggestions_cache.retain(|key, _| keep(key));
        chat.inline_visual_cache.retain(|key, _| keep(key));
        chat.prompt_failed.retain(keep);
        chat.prompt_error_messages.retain(|key, _| keep(key));
        chat.dismissed_bot_session_errors.retain(|key, _| keep(key));
        chat.open_memory_notes.retain(|(key, _)| keep(key));
        chat.multiline_blocked.retain(keep);
        chat.stop_cooldown.retain(|key, _| keep(key));
        chat.stop_cooldown_timers.retain(|key, _| keep(key));
        chat.sent_history.retain(|key, _| keep(key));
        chat.history_cursor.retain(|key, _| keep(key));
        chat.history_saved_draft.retain(|key, _| keep(key));
        chat.image_tokens.retain(|key, _| keep(key));
        chat.question_other_inputs.retain(|(key, _), _| keep(key));
        chat.question_other_subs.retain(|(key, _), _| keep(key));
        chat.auto_continue.retain(|key, _| keep(key));
        chat.auto_continue_declined.retain(|key, _| keep(key));
        chat.rate_limit_ledger
            .last_cancel_at
            .retain(|key, _| keep(key));
        let sending = &chat.prompt_tasks;
        let turn_tasks = &chat.turn_tasks;
        let keep_flight = |key: &ChatKey| {
            keep(key)
                || waiting.contains(key)
                || sending.contains_key(key)
                || turn_tasks.keys().any(|(k, _)| k == key)
        };
        chat.prompt_review.retain(keep_flight);
        chat.draft_attachments.retain(|key, _| keep(key));
        chat.autocomplete.retain(|key, _| keep(key));
        chat.autocomplete_missed_at.retain(|key, _| keep(key));
        chat.attach_tasks.retain(|(key, _), _| keep(key));
        chat.pending_prompts.retain(|key, _| keep_flight(key));
        chat.pending_epochs.retain(|(key, _), _| keep_flight(key));
        chat.rebased_pending_prompts
            .retain(|(key, _)| keep_flight(key));
        chat.pending_origin_at_ms
            .retain(|(key, _), _| keep_flight(key));
        chat.pending_origin_was_working
            .retain(|(key, _)| keep_flight(key));
        chat.cancelling_pending_prompts
            .retain(|(key, _)| keep_flight(key));
        chat.promoting_pending_prompts
            .retain(|(key, _)| keep_flight(key));
        chat.pending_saw_working.retain(|(key, _)| keep_flight(key));
        if chat
            .copied_item
            .as_ref()
            .is_some_and(|(key, ..)| !keep(key))
        {
            chat.copied_item = None;
            chat.copied_item_timer = None;
        }
        if chat.copied_code.as_ref().is_some_and(|(key, _)| !keep(key)) {
            chat.copied_code = None;
            chat.copied_code_timer = None;
        }
        if chat
            .copied_scheduled
            .as_ref()
            .is_some_and(|(key, _)| !keep(key))
        {
            chat.copied_scheduled = None;
            chat.copied_scheduled_timer = None;
        }
        if chat
            .copied_pending
            .as_ref()
            .is_some_and(|(key, ..)| !keep(key))
        {
            chat.copied_pending = None;
            chat.copied_pending_timer = None;
        }
    }

    pub(super) fn session_agent_state(
        &self,
        host: &krill_app_core::hosts::HostId,
        session: SessionId,
        cx: &gpui::App,
    ) -> krill_proto::control::AgentState {
        self.sidebar
            .read(cx)
            .session_on(host, session)
            .map_or(krill_proto::control::AgentState::Unknown, |s| {
                s.status.state
            })
    }

    pub(super) fn mark_chat_item_copied(
        &mut self,
        key: ChatKey,
        abs_idx: usize,
        cx: &mut Context<Self>,
    ) {
        let stamped = std::time::Instant::now();
        self.chat.copied_item = Some((key.clone(), abs_idx, stamped));
        self.chat.copied_item_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1500))
                .await;
            this.update(cx, |this, cx| {
                if this
                    .chat
                    .copied_item
                    .as_ref()
                    .is_some_and(|(k, idx, at)| *k == key && *idx == abs_idx && *at == stamped)
                {
                    this.chat.copied_item = None;
                    this.chat.copied_item_timer = None;
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    pub(super) fn copy_chat_code_block(
        &mut self,
        key: ChatKey,
        abs_idx: usize,
        block_idx: usize,
        code: &str,
        cx: &mut Context<Self>,
    ) {
        let target = CopiedCodeTarget { abs_idx, block_idx };
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(code.to_owned()));
        self.chat.copied_code = Some((key.clone(), target));
        self.chat.copied_code_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1500))
                .await;
            this.update(cx, |this, cx| {
                if this
                    .chat
                    .copied_code
                    .as_ref()
                    .is_some_and(|(k, t)| *k == key && *t == target)
                {
                    this.chat.copied_code = None;
                    this.chat.copied_code_timer = None;
                    cx.notify();
                }
            })
            .ok();
        }));
        cx.notify();
    }

    pub(super) fn copy_chat_scheduled_instructions(
        &mut self,
        key: ChatKey,
        abs_idx: usize,
        instructions: &str,
        cx: &mut Context<Self>,
    ) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(instructions.to_owned()));
        self.chat.copied_scheduled = Some((key.clone(), abs_idx));
        self.chat.copied_scheduled_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1500))
                .await;
            this.update(cx, |this, cx| {
                if this
                    .chat
                    .copied_scheduled
                    .as_ref()
                    .is_some_and(|(k, idx)| *k == key && *idx == abs_idx)
                {
                    this.chat.copied_scheduled = None;
                    this.chat.copied_scheduled_timer = None;
                    cx.notify();
                }
            })
            .ok();
        }));
        cx.notify();
    }

    pub(super) fn set_pane_chat_view(&mut self, pane: PaneId, chat: bool, cx: &mut Context<Self>) {
        let Some(session) = self.layout.session(pane) else {
            return;
        };
        if chat {
            self.pane_views.remove(&pane);
            if self.pane_rename.as_ref().is_some_and(|r| r.pane == pane) {
                self.pane_rename = None;
                self.files.refocus = true;
            }
        }
        self.layout.set_chat_view(pane, chat);
        // CHAT-7: Entering or re-entering Chat view on the focused pane focuses the composer
        // (instead of leaving focus on hidden terminal `self.focus`) and triggers an immediate poll.
        let key = (self.layout.host(pane).clone(), session);
        if chat {
            if self.should_skip_pty_attach_for_pane(pane, cx) {
                self.live.remove(&pane);
            }
            if self.layout.focused() == Some(pane) {
                self.chat.focus_pending = Some(ChatFocus::Composer(key.clone()));
            }
            self.poll_session_chat(pane, session, cx);
            if self.bound_bot_id_for_chat(&key, cx).is_some() {
                self.refresh_bot_chat_state(&key, cx);
            }
        } else {
            self.chat.bot_takeover_busy.remove(&key);
            // Switching from Chat View to Terminal View attaches the GPUI PTY pane when it was
            // skipped at rest / under structured mode.
            self.sync(cx);
        }
        self.save();
        cx.notify();
    }

    /// Returns `Some((key, bot_id))` when toggling `pane` from Chat View to Terminal View must
    /// invoke `TakeoverBotTerminal` before attaching a GPUI terminal pane (`v0.5.20`).
    pub(super) fn needs_bot_terminal_takeover(
        &self,
        pane: PaneId,
        cx: &gpui::App,
    ) -> Option<(ChatKey, krill_proto::bots::BotId)> {
        if !self.is_pane_chat_view(pane, cx) {
            return None;
        }
        let session = self.layout.session(pane)?;
        let key = (self.layout.host(pane).clone(), session);
        if self.chat.bot_state_unsupported.contains(&key.0) {
            return None;
        }
        let bot_id = self.bound_bot_id_for_chat(&key, cx)?;
        self.bot_rpc_on(&key.0)?;
        let lifecycle = self.effective_bot_lifecycle(&key);
        if matches!(
            lifecycle,
            Some(
                krill_proto::bots::BotSessionLifecycle::PtyTakeover
                    | krill_proto::bots::BotSessionLifecycle::Closed
            )
        ) {
            return None;
        }
        (self.is_bot_session_at_rest(&key) || self.is_bot_session_structured(&key))
            .then_some((key, bot_id))
    }

    pub(super) fn dismiss_bot_takeover_busy(&mut self, key: &ChatKey, cx: &mut Context<Self>) {
        if self.chat.bot_takeover_busy.remove(key).is_some() {
            cx.notify();
        }
    }

    /// Invokes `TakeoverBotTerminal { bot_id, session_id, force }` and, upon success, switches
    /// `pane` to Terminal View and attaches GPUI directly to the exact same `SessionId`.
    pub(super) fn takeover_bot_terminal_for_pane(
        &mut self,
        pane: PaneId,
        key: ChatKey,
        bot_id: krill_proto::bots::BotId,
        force: bool,
        window: Option<gpui::AnyWindowHandle>,
        cx: &mut Context<Self>,
    ) {
        let Some(rpc) = self.bot_rpc_on(&key.0) else {
            self.notice = Some(
                krill_app_core::i18n::catalog::bots::DAEMON_UNAVAILABLE
                    .get()
                    .to_owned(),
            );
            cx.notify();
            return;
        };
        if force {
            self.chat.bot_takeover_busy.remove(&key);
        }
        let session = key.1;
        let host = key.0.clone();
        let req_bot = bot_id.clone();
        let task_key = key.clone();
        let task = cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    krill_bots_ui::bots::takeover_bot_terminal(&rpc, req_bot, session, force)
                })
                .await;
            prompt::update_with_optional_window(&this, window, cx, |this, window, cx| {
                this.chat.bot_takeover_tasks.remove(&task_key);
                match res {
                    Ok(outcome) => {
                        this.chat.bot_takeover_busy.remove(&task_key);
                        let new_pid = match &outcome {
                            krill_bots_ui::bots::TakeoverTerminalOutcome::Started {
                                pid, ..
                            } => Some(*pid),
                            _ => None,
                        };
                        if let krill_bots_ui::bots::TakeoverTerminalOutcome::State(snap) = outcome {
                            this.apply_bot_chat_state(&task_key, *snap, cx);
                        } else if let Some(st) = this.chat.bot_chat_states.get_mut(&task_key) {
                            st.engine_mode = krill_proto::bots::BotEngineMode::Pty;
                            st.lifecycle = krill_proto::bots::BotSessionLifecycle::PtyTakeover;
                            st.working = false;
                            st.streaming_text.clear();
                            st.streaming_reasoning.clear();
                            st.streaming_reasoning_translated = None;
                        }
                        this.chat.clear_original_thinking_live(&task_key);
                        this.chat.clear_streaming_reasoning_expanded(&task_key);
                        for bot in &mut this.sidebar_bots {
                            if bot.host == host && bot.id == bot_id {
                                for sess in &mut bot.sessions {
                                    if sess.session_id == session {
                                        sess.engine_mode = krill_proto::bots::BotEngineMode::Pty;
                                        sess.lifecycle =
                                            krill_proto::bots::BotSessionLifecycle::PtyTakeover;
                                        sess.live = true;
                                        if let Some(pid) = new_pid.filter(|&p| p > 0) {
                                            sess.pid = pid;
                                        }
                                    }
                                }
                            }
                        }
                        if this.layout.pane_exists(pane)
                            && this.layout.session(pane) == Some(session)
                            && this.layout.host(pane) == &host
                        {
                            this.live.remove(&pane);
                            this.set_pane_chat_view(pane, false, cx);
                            if let Some(window) = window {
                                this.chat.focus_pending = None;
                                window.focus(&this.focus, cx);
                            } else {
                                this.chat.focus_pending =
                                    Some(ChatFocus::Terminal(task_key.clone()));
                            }
                        }
                        this.refresh_bots_for_host(&host, true, cx);
                        cx.notify();
                    }
                    Err(err) if krill_bots_ui::bots::is_unsupported_structured_error(&err) => {
                        this.chat.bot_state_unsupported.insert(host.clone());
                        this.chat.bot_takeover_busy.remove(&task_key);
                        if this.layout.pane_exists(pane)
                            && this.layout.session(pane) == Some(session)
                            && this.layout.host(pane) == &host
                        {
                            this.live.remove(&pane);
                            this.set_pane_chat_view(pane, false, cx);
                            if let Some(window) = window {
                                this.chat.focus_pending = None;
                                window.focus(&this.focus, cx);
                            } else {
                                this.chat.focus_pending =
                                    Some(ChatFocus::Terminal(task_key.clone()));
                            }
                        }
                        cx.notify();
                    }
                    Err(err) if !force && krill_bots_ui::bots::is_takeover_busy_error(&err) => {
                        this.chat
                            .bot_takeover_busy
                            .insert(task_key.clone(), (pane, bot_id));
                        cx.notify();
                    }
                    Err(err) => {
                        this.notice = Some(err);
                        cx.notify();
                    }
                }
            });
        });
        self.chat.bot_takeover_tasks.insert(key, task);
        cx.notify();
    }

    pub(super) fn switch_pane_to_terminal(
        &mut self,
        pane: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((key, bot_id)) = self.needs_bot_terminal_takeover(pane, cx) {
            self.takeover_bot_terminal_for_pane(
                pane,
                key,
                bot_id,
                false,
                Some(window.window_handle()),
                cx,
            );
            return;
        }
        self.set_pane_chat_view(pane, false, cx);
        self.chat.focus_pending = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub(super) fn switch_pane_to_terminal_opt(
        &mut self,
        pane: PaneId,
        key: &ChatKey,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if let Some((takeover_key, bot_id)) = self.needs_bot_terminal_takeover(pane, cx) {
            self.takeover_bot_terminal_for_pane(
                pane,
                takeover_key,
                bot_id,
                false,
                window.as_deref().map(Window::window_handle).or(self.window),
                cx,
            );
            return;
        }
        if let Some(window) = window {
            self.switch_pane_to_terminal(pane, window, cx);
        } else {
            self.set_pane_chat_view(pane, false, cx);
            self.chat.focus_pending = Some(ChatFocus::Terminal(key.clone()));
            cx.notify();
        }
    }

    /// `[Chat | Term]` 모드를 토글한다(OWE-946 / MK-243).
    pub(super) fn toggle_chat_view(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.active_session_id() else {
            return;
        };
        let chat = !self.is_session_chat_view(session, cx);
        let Some(pane) = self.layout.focused() else {
            return;
        };
        if !chat && let Some((key, bot_id)) = self.needs_bot_terminal_takeover(pane, cx) {
            self.takeover_bot_terminal_for_pane(pane, key, bot_id, false, self.window, cx);
            return;
        }
        self.set_pane_chat_view(pane, chat, cx);
        let key = (self.layout.host(pane).clone(), session);
        self.chat.focus_pending = Some(if chat {
            ChatFocus::Composer(key)
        } else {
            ChatFocus::Terminal(key)
        });
        if chat {
            self.chat.last_poll = None;
            self.poll_visible_chats(cx);
        }
        cx.notify();
    }

    pub(super) fn toggle_chat_view_with_focus(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_chat_view(cx);
        if let Some(key) = self
            .active_session_id()
            .filter(|id| self.is_session_chat_view(*id, cx))
            .and_then(|_| self.layout.focused())
            .and_then(|pane| self.chat_key(pane))
        {
            let input = self.ensure_chat_input(key, window, cx);
            input.update(cx, |input, cx| input.focus(window, cx));
        } else {
            window.focus(&self.focus, cx);
        }
    }

    fn visible_chat_panes(&self, cx: &gpui::App) -> Vec<(PaneId, SessionId)> {
        let mut seen: BTreeSet<ChatKey> = BTreeSet::new();
        let mut out = Vec::new();
        let focused = self.layout.focused();
        for pane in focused.into_iter().chain(
            self.layout
                .visible()
                .into_iter()
                .filter(|p| Some(*p) != focused),
        ) {
            if !self.layout.pane_exists(pane)
                || self.layout.file(pane).is_some()
                || !self.is_pane_chat_view(pane, cx)
            {
                continue;
            }
            let Some(session) = self.layout.session(pane) else {
                continue;
            };
            let key = (self.layout.host(pane).clone(), session);
            if seen.insert(key) {
                out.push((pane, session));
            }
        }
        out
    }

    fn has_visible_chat_view_in(&self, cx: &gpui::App) -> bool {
        !self.visible_chat_panes(cx).is_empty()
    }

    fn pane_chat_poll_interval(
        &self,
        pane: PaneId,
        session: SessionId,
        cx: &gpui::App,
    ) -> Duration {
        use krill_proto::control::AgentState;
        let key = (self.layout.host(pane).clone(), session);
        let eff_state = self.effective_chat_agent_state(&key, cx);
        if eff_state == AgentState::Working {
            return Duration::from_millis(250);
        }
        match self.session_status(&key, cx).map(|(state, _)| state) {
            Some(AgentState::Working) => Duration::from_millis(250),
            Some(
                AgentState::Done | AgentState::Waiting | AgentState::Blocked | AgentState::Exited,
            ) if !self.chat.poll_failed.contains(&key) => Duration::from_millis(1500),
            _ => Duration::from_millis(800),
        }
    }

    fn active_chat_poll_interval(&self, cx: &gpui::App) -> Duration {
        let visible = self.visible_chat_panes(cx);
        if let Some(min_interval) = visible
            .into_iter()
            .map(|(pane, session)| self.pane_chat_poll_interval(pane, session, cx))
            .min()
        {
            return min_interval;
        }
        let Some(pane) = self.layout.focused() else {
            return Duration::from_millis(800);
        };
        let Some(session) = self.layout.session(pane) else {
            return Duration::from_millis(800);
        };
        self.pane_chat_poll_interval(pane, session, cx)
    }

    pub(super) fn maybe_poll_active_chat(&mut self, cx: &mut Context<Self>) {
        self.prune_chat_lists();
        if !self.has_visible_chat_view_in(cx) {
            return;
        }
        let interval = self.active_chat_poll_interval(cx);
        let now = std::time::Instant::now();
        if self
            .chat
            .last_poll
            .is_some_and(|last| now.duration_since(last) < interval)
        {
            return;
        }
        self.poll_visible_chats(cx);
    }

    // Transcript flushes and hook binding can happen after the final PTY redraw.
    // Keep retrying while any Chat pane is visible, with at most one request in flight per session.
    fn ensure_chat_poll_timer(&mut self, cx: &mut Context<Self>) {
        if self.chat.poll_timer.is_some() {
            return;
        }
        let mut sleep_for = self.active_chat_poll_interval(cx);
        self.chat.poll_timer = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(sleep_for).await;
                let next_interval = this
                    .update(cx, |this, cx| {
                        if this.has_blocking_overlay()
                            || this.dashboard.is_some()
                            || !this.has_visible_chat_view_in(cx)
                        {
                            this.chat.poll_timer = None;
                            return None;
                        }
                        this.poll_visible_chats(cx);
                        Some(this.active_chat_poll_interval(cx))
                    })
                    .ok()
                    .flatten();
                match next_interval {
                    Some(interval) => sleep_for = interval,
                    None => break,
                }
            }
        }));
    }

    /// 데몬에 `Action::ChatPoll`을 요청해 보이는 모든 Chat 패인의 증분 트랜스크립트를 가져온다.
    pub(super) fn poll_visible_chats(&mut self, cx: &mut Context<Self>) {
        let panes = self.visible_chat_panes(cx);
        for (pane, session) in panes {
            self.poll_session_chat(pane, session, cx);
        }
    }

    /// 데몬에 `Action::ChatPoll`을 요청해 활성 세션의 증분 트랜스크립트를 가져온다.
    pub(super) fn poll_active_chat(&mut self, cx: &mut Context<Self>) {
        self.poll_visible_chats(cx);
    }

    /// Returns true when `host` is a remote host that is either not yet loaded/registered in
    /// `remote_hosts()` or whose sidebar connection status is not `Connected` (`G-01`).
    pub(super) fn is_remote_host_offline(
        &self,
        host: &krill_app_core::hosts::HostId,
        cx: &gpui::App,
    ) -> bool {
        let krill_app_core::hosts::HostId::Remote(host_id) = host else {
            return false;
        };
        self.sidebar
            .read(cx)
            .remote_hosts()
            .iter()
            .find(|h| h.id == *host_id)
            .is_none_or(|h| h.status != krill_app_core::hosts::HostStatus::Connected)
    }

    pub(super) fn poll_session_chat(
        &mut self,
        pane: super::PaneId,
        session: SessionId,
        cx: &mut Context<Self>,
    ) {
        if !self.is_pane_chat_view(pane, cx) {
            return;
        }
        let host = self.layout.host(pane).clone();
        let key = (host.clone(), session);
        if self.is_remote_host_offline(&host, cx) {
            // BOT-19: skip polling and suppress POLL_FAILED while a remote host is non-Connected.
            self.chat.poll_tasks.remove(&key);
            if self.chat.poll_failed.remove(&key) {
                self.chat.poll_failure_reasons.remove(&key);
                cx.notify();
            }
            return;
        }
        if self.chat.poll_tasks.contains_key(&key) {
            return;
        }
        self.ensure_chat_poll_timer(cx);
        if self.bound_bot_id_for_chat(&key, cx).is_some() {
            self.refresh_bot_chat_state(&key, cx);
        }
        let Some(target) = self.target_for_host(&host) else {
            let reason = "missing_host_target";
            let reason_changed =
                self.chat.poll_failure_reasons.get(&key).map(String::as_str) != Some(reason);
            let inserted = self.chat.poll_failed.insert(key.clone());
            if inserted || reason_changed {
                tracing::warn!(
                    host = %key.0,
                    session = key.1.0,
                    reason,
                    "chat history poll failed"
                );
                self.chat
                    .poll_failure_reasons
                    .insert(key, reason.to_owned());
            }
            if inserted {
                cx.notify();
            }
            return;
        };
        let call = krill_app_core::agent_history::daemon_call_for(Some(target));
        #[cfg(test)]
        let call = self.chat.poll_call.clone().unwrap_or(call);
        #[cfg(test)]
        let gate = self.chat.next_poll_io.take();
        self.chat.last_poll = Some(std::time::Instant::now());
        self.chat.next_poll_generation = self.chat.next_poll_generation.wrapping_add(1);
        let generation = self.chat.next_poll_generation;
        self.chat.poll_generations.insert(key.clone(), generation);
        let offset = self.chat.logs.get(&key).map_or(0, |log| log.offset);
        let seeded = self.chat.logs.get(&key).is_some_and(|log| log.seeded);
        let workflow = self.workflow_call_for_key(&key);
        #[cfg(test)]
        let workflow = workflow.filter(|_| self.chat.workflow_call.is_some());
        let (seed, incremental_workflow) = if seeded {
            (None, workflow)
        } else {
            (workflow, None)
        };
        let local = host.is_local();
        let settled = self
            .chat
            .logs
            .get(&key)
            .filter(|log| log.bound && log.meta.model.is_some())
            .map(|log| log.binding.clone());
        let task_key = key.clone();
        let task = cx.spawn(async move |this, cx| {
            let seeding = seed.is_some();
            let (page, reply, cleared_at_ms, meta, workflow_err) = cx
                .background_executor()
                .spawn(async move {
                    #[cfg(test)]
                    if let Some(gate) = gate {
                        gate.await.ok();
                    }
                    let mut workflow_err: Option<String> = None;
                    let mut workflow_no_fallback_err: Option<std::io::Error> = None;
                    let is_transport_stall = |err: &std::io::Error| {
                        matches!(
                            err.kind(),
                            std::io::ErrorKind::TimedOut
                                | std::io::ErrorKind::WouldBlock
                                | std::io::ErrorKind::NotConnected
                                | std::io::ErrorKind::ConnectionReset
                                | std::io::ErrorKind::ConnectionAborted
                                | std::io::ErrorKind::BrokenPipe
                                | std::io::ErrorKind::UnexpectedEof
                        )
                    };
                    let page = match seed {
                        Some(workflow) => match workflow(&chat_tail_request(session, None)) {
                            Ok(raw) => match parse_chat_page_detailed(&raw) {
                                Ok(page) => Some(page),
                                Err(err @ WireParseError::UnsupportedByDaemon(_)) => {
                                    workflow_err = Some(err.summary("tail"));
                                    None
                                }
                                Err(err) => {
                                    // P0-1: Never fall back to binary `Action::ChatPoll { offset: 0 }`
                                    // on a JSON parse/schema/RPC failure — preserve existing log state.
                                    let summary = err.summary("tail");
                                    workflow_err = Some(summary.clone());
                                    workflow_no_fallback_err = Some(std::io::Error::new(
                                        std::io::ErrorKind::InvalidData,
                                        summary,
                                    ));
                                    None
                                }
                            },
                            Err(err) => {
                                workflow_err = Some(format!("tail_io({:?}): {}", err.kind(), err));
                                if is_transport_stall(&err) {
                                    workflow_no_fallback_err = Some(err);
                                }
                                None
                            }
                        },
                        None => None,
                    };
                    let mut cleared_at_ms: Option<u64> = None;
                    let reply = if page.is_some() {
                        None
                    } else if let Some(err) = workflow_no_fallback_err {
                        // BOT-19 / P0-1: skip binary Action::ChatPoll fallback on transport stalls
                        // or JSON deserialization/RPC errors (never replay from byte 0).
                        Some(Err(err))
                    } else {
                        let json_snap = match incremental_workflow {
                            Some(workflow) => {
                                match workflow(&chat_incremental_poll_request(session, offset)) {
                                    Ok(raw) => match parse_chat_snapshot_detailed(&raw) {
                                        Ok(parsed) => Some(parsed),
                                        Err(err @ WireParseError::UnsupportedByDaemon(_)) => {
                                            workflow_err = Some(err.summary("incremental"));
                                            None
                                        }
                                        Err(err) => {
                                            let summary = err.summary("incremental");
                                            workflow_err = Some(summary.clone());
                                            workflow_no_fallback_err = Some(std::io::Error::new(
                                                std::io::ErrorKind::InvalidData,
                                                summary,
                                            ));
                                            None
                                        }
                                    },
                                    Err(err) => {
                                        workflow_err =
                                            Some(format!("inc_io({:?}): {}", err.kind(), err));
                                        if is_transport_stall(&err) {
                                            workflow_no_fallback_err = Some(err);
                                        }
                                        None
                                    }
                                }
                            }
                            None => None,
                        };
                        if let Some((snap, cleared_ms)) = json_snap {
                            cleared_at_ms = cleared_ms;
                            Some(Ok(Reply::AgentHistory(Response::ChatPolled(snap))))
                        } else if let Some(err) = workflow_no_fallback_err {
                            Some(Err(err))
                        } else {
                            Some(call(&Request::AgentHistory(Action::ChatPoll {
                                session,
                                offset,
                            })))
                        }
                    };
                    let meta = match (&page, &reply) {
                        (Some(page), _) => poll_composer_meta(&page.snapshot, local, None),
                        (None, Some(Ok(Reply::AgentHistory(Response::ChatPolled(snap))))) => {
                            poll_composer_meta(snap, local, settled.as_ref())
                        }
                        _ => None,
                    };
                    (page, reply, cleared_at_ms, meta, workflow_err)
                })
                .await;
            this.update(cx, |this, cx| {
                if this.chat.poll_generations.get(&task_key).copied() != Some(generation) {
                    return;
                }
                this.chat.poll_tasks.remove(&task_key);
                this.sync_chat_interrupt_latches(cx);
                if this.layout.pane_exists(pane)
                    && this.layout.host(pane) == &host
                    && this.layout.session(pane) == Some(session)
                    && this.is_pane_chat_view(pane, cx)
                    && this.chat.logs.get(&task_key).map_or(0, |log| log.offset) == offset
                {
                    let agent_state = this.effective_chat_agent_state(&task_key, cx);
                    let now = std::time::Instant::now();
                    let mut should_notify = false;
                    if let Some(page) = page {
                        if this.chat.poll_failed.remove(&task_key) {
                            this.chat.poll_failure_reasons.remove(&task_key);
                            this.chat
                                .images
                                .clear_transient_remote_failures(&task_key.0);
                            tracing::info!(
                                host = %task_key.0,
                                session = task_key.1.0,
                                "chat history poll recovered"
                            );
                        }
                        let cutoff_changed =
                            this.apply_chat_tail(session, host, page, meta, agent_state, now);
                        if cutoff_changed {
                            this.sync_bot_item_notes(&task_key, cx);
                        }
                        this.refresh_chat_composer(&task_key, false, cx);
                        this.flush_queued_chat_prompt_if_ready(&task_key, cx);
                        should_notify = true;
                    } else if let Some(Ok(Reply::AgentHistory(Response::ChatPolled(snapshot)))) =
                        reply
                    {
                        let composer_interval = if this
                            .chat
                            .logs
                            .get(&task_key)
                            .is_none_or(|log| log.meta.model.is_none() || !log.meta.supported)
                        {
                            Duration::from_millis(1500)
                        } else {
                            Duration::from_secs(5)
                        };
                        let refresh_composer = snapshot.reset
                            || !snapshot.items.is_empty()
                            || this
                                .chat
                                .last_composer_poll
                                .get(&task_key)
                                .is_none_or(|t| t.elapsed() >= composer_interval);
                        let cleared_failure = this.chat.poll_failed.remove(&task_key);
                        if cleared_failure {
                            this.chat.poll_failure_reasons.remove(&task_key);
                            this.chat
                                .images
                                .clear_transient_remote_failures(&task_key.0);
                            tracing::info!(
                                host = %task_key.0,
                                session = task_key.1.0,
                                "chat history poll recovered"
                            );
                        }
                        let poll_changed = this.apply_chat_poll_for_host_with_state(
                            session,
                            host,
                            snapshot,
                            meta,
                            agent_state,
                            now,
                        );
                        let cutoff_changed = cleared_at_ms.is_some_and(|server_ms| {
                            this.observe_chat_poll_cleared_at(&task_key, server_ms)
                        });
                        if cutoff_changed {
                            this.sync_bot_item_notes(&task_key, cx);
                        }
                        let mut seeded_changed = false;
                        if seeding {
                            let log = this.chat.logs.entry(task_key.clone()).or_default();
                            if !log.replace_on_next_poll && !log.seeded {
                                log.seeded = true;
                                seeded_changed = true;
                            }
                        }
                        if refresh_composer {
                            this.refresh_chat_composer(&task_key, false, cx);
                        }
                        this.flush_queued_chat_prompt_if_ready(&task_key, cx);
                        should_notify =
                            cleared_failure || poll_changed || seeded_changed || cutoff_changed;
                    } else {
                        let reason = summarize_poll_failure(reply.as_ref());
                        let reason_changed = this
                            .chat
                            .poll_failure_reasons
                            .get(&task_key)
                            .map(String::as_str)
                            != Some(reason.as_str());
                        let inserted = this.chat.poll_failed.insert(task_key.clone());
                        if inserted || reason_changed {
                            tracing::warn!(
                                host = %task_key.0,
                                session = task_key.1.0,
                                offset,
                                seeded = !seeding,
                                reason = %reason,
                                workflow_reason = ?workflow_err,
                                "chat history poll failed"
                            );
                            this.chat
                                .poll_failure_reasons
                                .insert(task_key.clone(), reason);
                        }
                        if inserted {
                            should_notify = true;
                        }
                    }
                    this.load_earlier_chat(pane, &task_key, cx);
                    if should_notify {
                        cx.notify();
                    }
                }
            })
            .ok();
        });
        self.chat.poll_tasks.insert(key, task);
    }

    /// Shows the newest rows at once. Older rows arrive above the viewport through
    /// `load_earlier_chat`, so nothing visible moves while they load.
    fn apply_chat_tail(
        &mut self,
        session: SessionId,
        host: krill_app_core::hosts::HostId,
        page: ChatPage,
        meta: Option<ComposerMeta>,
        agent_state: krill_proto::control::AgentState,
        now: std::time::Instant,
    ) -> bool {
        let key = (host.clone(), session);
        if self
            .chat
            .logs
            .get(&key)
            .is_some_and(|log| log.replace_on_next_poll)
            && !page.snapshot.bound
            && page.snapshot.items.is_empty()
            && !page.snapshot.reset
        {
            let log = self.chat.logs.entry(key).or_default();
            if !page.snapshot.agent.is_empty() {
                log.agent = page.snapshot.agent;
            }
            log.offset = page.snapshot.next_offset;
            log.sync_timing(agent_state, now);
            return false;
        }
        let cutoff_changed = page
            .cleared_at_ms
            .is_some_and(|server_ms| self.observe_chat_poll_cleared_at(&key, server_ms));
        let incoming_bound = page.snapshot.bound;
        let incoming_binding = (
            page.snapshot.session_id.clone(),
            page.snapshot.transcript_path.clone(),
        );
        // CHAT-9: Only force a binding reset when not already bound to the exact same transcript
        // (or when explicitly resetting/replacing). When `log.items` is already populated on the
        // same binding, preserve `queued_prompts` and `binding_epoch` across the tail refresh
        // without duplicating rows or snapping scrolled-up readers to the bottom.
        let (need_binding_clear, preserve_queued, saved_binding_epoch) = {
            let log = self.chat.logs.entry(key.clone()).or_default();
            let same_bound = log.bound
                && log.binding == incoming_binding
                && !page.snapshot.reset
                && !log.replace_on_next_poll;
            (
                !same_bound || !log.items.is_empty(),
                same_bound,
                same_bound.then_some(log.binding_epoch),
            )
        };
        let saved_queued = if preserve_queued && incoming_bound {
            self.chat
                .logs
                .get_mut(&key)
                .map(|log| std::mem::take(&mut log.queued_prompts))
                .unwrap_or_default()
        } else {
            VecDeque::new()
        };
        if need_binding_clear && incoming_bound {
            let log = self.chat.logs.entry(key.clone()).or_default();
            log.binding = Default::default();
            if log.items.is_empty() && log.base_index < CHAT_BASE_ORIGIN {
                let delta = CHAT_BASE_ORIGIN - log.base_index;
                log.base_index = CHAT_BASE_ORIGIN;
                log.rebase_by(delta);
                let epoch = log.epoch;
                ChatState::rebase_original_thinking_set(
                    &mut self.chat.show_original_thinking,
                    &key,
                    delta,
                );
                if let Some(pending) = self.chat.pending_prompts.get_mut(&key) {
                    for entry in pending.iter_mut() {
                        if self.chat.pending_epochs.get(&(key.clone(), entry.id)) == Some(&epoch)
                            && entry.origin_item < CHAT_BASE_ORIGIN
                        {
                            entry.origin_item = entry.origin_item.saturating_add(delta);
                        }
                    }
                }
            }
        }
        self.apply_chat_poll_for_host_with_state(
            session,
            host,
            page.snapshot,
            meta,
            agent_state,
            now,
        );
        let log = self.chat.logs.entry(key.clone()).or_default();
        if let Some(binding_epoch) = saved_binding_epoch
            && incoming_bound
        {
            log.binding_epoch = binding_epoch;
        }
        if !saved_queued.is_empty() && log.queued_prompts.is_empty() {
            log.queued_prompts = saved_queued;
        }
        if incoming_bound {
            let old_base = log.base_index;
            log.base_index = CHAT_BASE_ORIGIN;
            log.seeded = true;
            log.earlier = page.has_earlier.then_some(page.start);
            log.cached_feed = None;
            if old_base < CHAT_BASE_ORIGIN {
                let delta = CHAT_BASE_ORIGIN - old_base;
                let epoch = log.epoch;
                log.rebase_by(delta);
                ChatState::rebase_original_thinking_set(
                    &mut self.chat.show_original_thinking,
                    &key,
                    delta,
                );
                if let Some(pending) = self.chat.pending_prompts.get_mut(&key) {
                    for entry in pending.iter_mut() {
                        if self.chat.pending_epochs.get(&(key.clone(), entry.id)) == Some(&epoch)
                            && entry.origin_item < CHAT_BASE_ORIGIN
                        {
                            entry.origin_item = entry.origin_item.saturating_add(delta);
                        }
                    }
                }
            }
            log.sync_timing(agent_state, now);
        } else if page.cleared_at_ms.is_some() {
            log.seeded = true;
        }
        cutoff_changed
    }

    pub(super) fn reset_earlier_chat_retries(&mut self, key: &ChatKey) {
        self.chat.earlier_failures.remove(key);
        self.chat.earlier_retry_after.remove(key);
    }

    fn load_earlier_chat(&mut self, pane: super::PaneId, key: &ChatKey, cx: &mut Context<Self>) {
        let Some(log) = self.chat.logs.get(key) else {
            return;
        };
        let Some(before) = log.earlier else {
            return;
        };
        if self
            .chat
            .earlier_failures
            .get(key)
            .is_some_and(|&(failed_before, count)| {
                failed_before == before && count >= MAX_EARLIER_RETRIES
            })
        {
            return;
        }
        if self.chat.earlier_retry_after.contains_key(key) {
            return;
        }
        let near_top = log.items.len() < CHAT_PRELOAD_ITEMS
            || self
                .chat
                .lists
                .get(&(pane, key.1))
                .is_some_and(|list| list.near_top(log.base_index, CHAT_PRELOAD_ITEMS / 2));
        if !near_top
            || log.items.len() >= MAX_CHAT_KEPT
            || self.chat.earlier_tasks.contains_key(key)
        {
            return;
        }
        let Some(call) = self.workflow_call_for_key(key) else {
            return;
        };
        let task_key = key.clone();
        let session = key.1;
        let task = cx.spawn(async move |this, cx| {
            let page_result: Result<ChatPage, String> = cx
                .background_executor()
                .spawn(async move {
                    match call(&chat_tail_request(session, Some(before))) {
                        Ok(raw) => {
                            parse_chat_page_detailed(&raw).map_err(|err| err.summary("earlier"))
                        }
                        Err(err) => Err(format!("earlier_io({:?}): {}", err.kind(), err)),
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                this.chat.earlier_tasks.remove(&task_key);
                let Some(log) = this.chat.logs.get_mut(&task_key) else {
                    return;
                };
                if log.earlier != Some(before) {
                    return;
                }
                let page = match page_result {
                    Ok(page) => page,
                    Err(err_reason) => {
                        let failures = match this.chat.earlier_failures.get(&task_key).copied() {
                            Some((prev_before, count)) if prev_before == before => {
                                count.saturating_add(1)
                            }
                            _ => 1,
                        };
                        this.chat
                            .earlier_failures
                            .insert(task_key.clone(), (before, failures));
                        if failures >= MAX_EARLIER_RETRIES {
                            this.chat.earlier_retry_after.remove(&task_key);
                            tracing::warn!(
                                host = %task_key.0,
                                session = task_key.1.0,
                                before,
                                failures,
                                max_retries = MAX_EARLIER_RETRIES,
                                error = %err_reason,
                                "load_earlier_chat exhausted automatic retries; waiting for manual scroll or retry"
                            );
                            cx.notify();
                            return;
                        }
                        let backoff_secs = EARLIER_RETRY_BASE_SECS
                            .saturating_mul(1u64 << failures.saturating_sub(1));
                        tracing::warn!(
                            host = %task_key.0,
                            session = task_key.1.0,
                            before,
                            failures,
                            retry_secs = backoff_secs,
                            error = %err_reason,
                            "load_earlier_chat failed; scheduling exponential backoff retry"
                        );
                        let retry_key = task_key.clone();
                        let cooldown = cx.spawn(async move |this, cx| {
                            cx.background_executor()
                                .timer(Duration::from_secs(backoff_secs))
                                .await;
                            this.update(cx, |this, cx| {
                                if this.chat.earlier_retry_after.remove(&retry_key).is_some()
                                    && let Some(retry_pane) = this.chat_pane(&retry_key)
                                {
                                    this.load_earlier_chat(retry_pane, &retry_key, cx);
                                    cx.notify();
                                }
                            })
                            .ok();
                        });
                        this.chat
                            .earlier_retry_after
                            .insert(task_key.clone(), cooldown);
                        cx.notify();
                        return;
                    }
                };
                this.chat.earlier_retry_after.remove(&task_key);
                this.chat.earlier_failures.remove(&task_key);
                let snapshot = page.snapshot;
                if log.binding != (snapshot.session_id, snapshot.transcript_path) {
                    return;
                }
                log.prepend_earlier(
                    snapshot.items,
                    (page.has_earlier && page.start < before).then_some(page.start),
                );
                this.recompute_chat_find(&task_key);
                cx.notify();
            })
            .ok();
        });
        self.chat.earlier_tasks.insert(key.clone(), task);
    }

    pub(super) fn trigger_load_earlier_if_near_top(
        &mut self,
        pane: super::PaneId,
        key: &ChatKey,
        cx: &mut Context<Self>,
    ) {
        self.load_earlier_chat(pane, key, cx);
    }

    #[cfg(test)]
    pub(super) fn apply_chat_poll(&mut self, session: SessionId, snap: ChatPollSnapshot) {
        let host = self
            .layout
            .visible()
            .into_iter()
            .find(|&pane| self.layout.session(pane) == Some(session))
            .map(|pane| self.layout.host(pane).clone());
        let Some(host) = host else {
            return;
        };
        self.apply_chat_poll_for_host(session, host, snap, None);
    }

    #[cfg(test)]
    pub(super) fn apply_chat_poll_for_host(
        &mut self,
        session: SessionId,
        host: krill_app_core::hosts::HostId,
        snap: ChatPollSnapshot,
        observed: Option<ComposerMeta>,
    ) {
        self.apply_chat_poll_for_host_with_state(
            session,
            host,
            snap,
            observed,
            krill_proto::control::AgentState::Unknown,
            std::time::Instant::now(),
        );
    }

    pub(super) fn apply_chat_poll_for_host_with_state(
        &mut self,
        session: SessionId,
        host: krill_app_core::hosts::HostId,
        snap: ChatPollSnapshot,
        observed: Option<ComposerMeta>,
        agent_state: krill_proto::control::AgentState,
        now: std::time::Instant,
    ) -> bool {
        let key = (host.clone(), session);
        let host = Some(host);
        let prev_pending_len = self.chat.pending_prompts.get(&key).map_or(0, Vec::len);
        let log = self.chat.logs.entry(key.clone()).or_default();
        let prev_agent = log.agent.clone();
        let prev_offset = log.offset;
        let prev_bound = log.bound;
        let prev_rev = log.revision;
        let prev_unread = log.unread_from;
        let prev_meta = (
            log.meta.model.clone(),
            log.meta.effort.clone(),
            log.meta.context_percent,
        );
        let prev_usage = log.context_usage.clone();
        let prev_timing_active = log.timing.is_active();
        let prev_notified_elapsed = log.last_notified_elapsed_secs;
        if log.replace_on_next_poll && !snap.bound && snap.items.is_empty() && !snap.reset {
            if !snap.agent.is_empty() {
                log.agent = snap.agent;
            }
            log.offset = snap.next_offset;
            log.sync_timing(agent_state, now);
            let current_elapsed = log.timing.turn_elapsed_secs(now);
            let elapsed_ticked = current_elapsed != prev_notified_elapsed;
            log.last_notified_elapsed_secs = current_elapsed;
            return log.agent != prev_agent
                || log.offset != prev_offset
                || log.timing.is_active() != prev_timing_active
                || elapsed_ticked;
        }
        let replace_carried = log.replace_on_next_poll;
        let prev_binding = log.binding.clone();
        let binding = (snap.session_id.clone(), snap.transcript_path.clone());
        let same_host = log.host.is_none() || log.host == host;
        // CHAT-4: Keep the loaded transcript intact across a transient `bound == false` poll
        // (e.g., daemon scan budget timeout or atomic file rotation) when no explicit `reset`
        // occurred on the same host.
        if log.bound && !snap.bound && !snap.reset && same_host && !replace_carried {
            if !snap.agent.is_empty() {
                log.agent = snap.agent;
            }
            log.sync_timing(agent_state, now);
            let current_elapsed = log.timing.turn_elapsed_secs(now);
            let elapsed_ticked = current_elapsed != prev_notified_elapsed;
            log.last_notified_elapsed_secs = current_elapsed;
            return log.agent != prev_agent
                || log.timing.is_active() != prev_timing_active
                || elapsed_ticked;
        }
        // CHAT-6: Treat the first bind from an empty unbound log as `initial_bind` even when
        // `snap.reset == true` so `log.epoch` does not jump and orphan `pending_epochs` submitted
        // while unbound.
        let initial_bind =
            !log.bound && snap.bound && same_host && (!snap.reset || log.items.is_empty());
        let stay_unbound = !log.bound && !snap.bound && !snap.reset && same_host;
        let reset = replace_carried
            || (!initial_bind
                && !stay_unbound
                && (snap.reset || log.binding != binding || !same_host || !snap.bound));
        if !snap.agent.is_empty() {
            log.agent = snap.agent;
        }
        log.bound = snap.bound;
        if initial_bind || reset || !snap.items.is_empty() {
            log.revision = log.revision.wrapping_add(1);
        }
        let prev_binding_epoch = log.binding_epoch;
        if reset {
            // A structured bot's model and effort come from its state, not from the transcript:
            // the chips must not fall back to the agent's bare name until the next refresh.
            let bot_meta = (log.agent == prev_agent
                && self.chat.bot_chat_states.get(&key).is_some_and(|s| {
                    s.engine_mode == krill_proto::bots::BotEngineMode::Structured
                }))
            .then(|| ComposerMeta {
                context_percent: None,
                ..std::mem::take(&mut log.meta)
            });
            log.reset_transcript();
            log.meta = bot_meta.unwrap_or_default();
            self.chat.earlier_failures.remove(&key);
            self.chat.earlier_retry_after.remove(&key);
            self.chat.fold_live_grace_timers.remove(&key);
            self.chat.open_memory_notes.retain(|(k, _)| k != &key);
            ChatState::clear_original_thinking_set(&mut self.chat.show_original_thinking, &key);
            self.chat.streaming_reasoning_expanded.remove(&key);
            let new_epoch = log.epoch;
            let same_binding = prev_bound
                && snap.bound
                && same_host
                && prev_binding == binding
                && !replace_carried;
            if same_binding {
                log.binding_epoch = prev_binding_epoch;
                if !snap.items.is_empty() {
                    // Bound same-binding reset already populated the replacement transcript;
                    // keep `seeded = true` so the next poll does not fire `apply_chat_tail`
                    // and wipe/reset the log a second time.
                    log.seeded = true;
                }
            }
            // P0-1: Always migrate active pending epochs across resets (including intermediate
            // `!snap.bound` polls) so pending prompts are never orphaned when `log.epoch` bumps.
            if let Some(entries) = self.chat.pending_prompts.get_mut(&key) {
                let snap_len = snap.items.len();
                for entry in entries.iter_mut() {
                    if matches!(
                        entry.status,
                        PendingStatus::Queued | PendingStatus::Submitted | PendingStatus::Sending
                    ) {
                        self.chat
                            .pending_epochs
                            .insert((key.clone(), entry.id), new_epoch);
                        if !snap.bound || !same_binding || entry.origin_item > snap_len {
                            entry.origin_item = 0;
                            self.chat
                                .rebased_pending_prompts
                                .insert((key.clone(), entry.id));
                        }
                    }
                }
            }
            self.chat.request_tasks.remove(&key);
            if self
                .chat
                .copied_code
                .as_ref()
                .is_some_and(|(copied_key, _)| *copied_key == key)
            {
                self.chat.copied_code = None;
                self.chat.copied_code_timer = None;
            }
            if self
                .chat
                .copied_item
                .as_ref()
                .is_some_and(|(copied_key, ..)| *copied_key == key)
            {
                self.chat.copied_item = None;
                self.chat.copied_item_timer = None;
            }
        }
        log.binding = binding;
        let is_local = host
            .as_ref()
            .is_some_and(krill_app_core::hosts::HostId::is_local);
        log.host = host;
        if is_local
            && snap.bound
            && (initial_bind || reset || !snap.items.is_empty() || log.meta.model.is_none())
            && let Some(observed) = observed
        {
            if observed.model.is_some() {
                log.meta.model = observed.model;
            }
            if observed.effort.is_some() {
                log.meta.effort = observed.effort;
            }
            if observed.context_percent.is_some() {
                log.meta.context_percent = observed.context_percent;
            }
        }
        let is_scrolled_up = self.chat.lists.iter().any(|((_, sid), list)| {
            *sid == session && list.host == key.0 && !list.state.is_following_tail()
        });
        let has_list_following = self.chat.lists.iter().any(|((_, sid), list)| {
            *sid == session && list.host == key.0 && list.state.is_following_tail()
        });
        let observed_now_ms = self.chat_now_epoch_ms();
        let log = self.chat.logs.entry(key.clone()).or_default();
        if let Some(mut usage) = snap.context_usage {
            // A window proven larger earlier (e.g. 1M after passing 200k) outlives compaction
            // on the same transcript binding, but never carries across `/clear` or session rebinds.
            if !replace_carried
                && same_host
                && prev_binding == log.binding
                && let Some(prev) = &prev_usage
                && prev.model == usage.model
            {
                usage.context_window_tokens =
                    usage.context_window_tokens.max(prev.context_window_tokens);
            }
            if let Some(pct) = usage.percent() {
                log.meta.context_percent = Some(pct);
            }
            if is_local {
                if usage.captured_at_ms > 0 {
                    log.last_turn_completed_at_ms = Some(usage.captured_at_ms);
                } else if observed_now_ms > 0 {
                    log.last_turn_completed_at_ms = Some(observed_now_ms);
                }
            } else if observed_now_ms > 0 {
                // A-13 / G3: Keep remote prompt cache timestamps in the local clock domain so
                // remote host clock skew never shows bogus countdowns or expires immediately.
                let captured_changed =
                    prev_usage.as_ref().map(|u| u.captured_at_ms) != Some(usage.captured_at_ms);
                if (!initial_bind && !reset && captured_changed)
                    || (prev_timing_active && agent_state == krill_proto::control::AgentState::Done)
                {
                    log.last_turn_completed_at_ms = Some(observed_now_ms);
                } else if log.last_turn_completed_at_ms.is_none() && usage.captured_at_ms > 0 {
                    let remote_latest_ms = snap
                        .items
                        .iter()
                        .filter_map(work_run::item_epoch_ms)
                        .max()
                        .unwrap_or(usage.captured_at_ms);
                    if remote_latest_ms >= usage.captured_at_ms {
                        let age_ms = remote_latest_ms.saturating_sub(usage.captured_at_ms);
                        log.last_turn_completed_at_ms =
                            Some(observed_now_ms.saturating_sub(age_ms));
                    }
                }
            }
            log.context_usage = Some(usage);
        } else if prev_timing_active
            && agent_state == krill_proto::control::AgentState::Done
            && observed_now_ms > 0
        {
            log.last_turn_completed_at_ms = Some(observed_now_ms);
        }
        if !snap.items.is_empty() {
            let old_end_abs = log.base_index.saturating_add(log.items.len());
            // G3: Only record local Mac `observed_user_at_ms` for local hosts so remote host
            // clock skew never mixes local timestamps into remote daemon note interleaving.
            if is_local && !initial_bind && !reset && !replace_carried && observed_now_ms > 0 {
                for (rel, item) in snap.items.iter().enumerate() {
                    if item.kind == ChatItemKind::User && item.at.trim().is_empty() {
                        log.observed_user_at_ms
                            .insert(old_end_abs.saturating_add(rel), observed_now_ms);
                    }
                }
            }
            let first_visible_abs = snap
                .items
                .iter()
                .position(|item| !is_hidden_quiet_assistant_item(item))
                .map(|rel| old_end_abs.saturating_add(rel));
            if !initial_bind && !reset && is_scrolled_up {
                if let Some(first_abs) = first_visible_abs {
                    log.unread_from.get_or_insert(first_abs);
                }
            } else if has_list_following {
                log.unread_from = None;
            }
            log.append_and_trim(snap.items, MAX_CHAT_KEPT);
        } else if has_list_following && log.unread_from.take().is_some() {
            log.cached_feed = None;
        }
        log.sync_timing(agent_state, now);
        let current_elapsed = log.timing.turn_elapsed_secs(now);
        let timing_state_changed = log.timing.is_active() != prev_timing_active;
        let elapsed_ticked = current_elapsed != prev_notified_elapsed;
        log.last_notified_elapsed_secs = current_elapsed;
        log.offset = snap.next_offset;
        // A matching transcript result is evidence of a response; queue delivery is not.
        let resolved: Vec<_> = log
            .items
            .iter()
            .enumerate()
            .filter(|(index, item)| {
                matches!(item.kind, ChatItemKind::Question | ChatItemKind::Permission)
                    && !item.tool_id.is_empty()
                    && log.items.iter().skip(index + 1).any(|later| {
                        later.kind == ChatItemKind::ToolResult && later.tool_id == item.tool_id
                    })
            })
            .map(|(index, item)| format!("{}:{}", item.tool_id, log.base_index + index))
            .collect();
        let mut resolved_changed = false;
        for resolved_key in resolved {
            if log.answered.insert(resolved_key.clone()) {
                resolved_changed = true;
            }
            if !matches!(
                log.submissions.insert(resolved_key, Submission::Confirmed),
                Some(Submission::Confirmed)
            ) {
                resolved_changed = true;
            }
        }
        // P0-2: Only recompute chat-find when feed rows could actually change, and only emit a
        // lightweight repaint when timing transitions or displayed `turn_elapsed_secs` advances
        // by >= 1s (never on every 250ms poll tick).
        let feed_content_changed = log.revision != prev_rev || log.unread_from != prev_unread;
        let log_changed = feed_content_changed
            || log.agent != prev_agent
            || log.offset != prev_offset
            || log.bound != prev_bound
            || timing_state_changed
            || elapsed_ticked
            || resolved_changed
            || log.context_usage != prev_usage
            || (
                log.meta.model.as_ref(),
                log.meta.effort.as_ref(),
                log.meta.context_percent,
            ) != (prev_meta.0.as_ref(), prev_meta.1.as_ref(), prev_meta.2);
        if agent_state == krill_proto::control::AgentState::Working
            && let Some(entries) = self.chat.pending_prompts.get(&key)
        {
            for entry in entries {
                if matches!(
                    entry.status,
                    PendingStatus::Sending | PendingStatus::Submitted | PendingStatus::Queued
                ) {
                    self.chat
                        .pending_saw_working
                        .insert((key.clone(), entry.id));
                }
            }
        }
        self.reconcile_pending_prompts_on_poll_with_state(&key, Some(agent_state));
        let mut exited_escalated = false;
        if agent_state == krill_proto::control::AgentState::Exited
            && let Some(entries) = self.chat.pending_prompts.get_mut(&key)
        {
            for entry in entries.iter_mut() {
                if matches!(
                    entry.status,
                    PendingStatus::Queued | PendingStatus::Submitted
                ) {
                    entry.status = PendingStatus::ReviewRequired;
                    exited_escalated = true;
                }
            }
            if exited_escalated {
                self.chat.prompt_review.insert(key.clone());
                self.chat.pending_revision = self.chat.pending_revision.wrapping_add(1);
            }
        }
        let pending_changed = exited_escalated
            || self.chat.pending_prompts.get(&key).map_or(0, Vec::len) != prev_pending_len;
        if feed_content_changed {
            self.recompute_chat_find(&key);
        }
        log_changed || pending_changed
    }

    fn send_to_session(&mut self, key: &ChatKey, bytes: &[u8], cx: &mut Context<Self>) -> bool {
        self.chat_pane(key)
            .is_some_and(|pane| self.send_to_chat_pane(pane, key.1, bytes, cx))
    }

    pub(super) fn workflow_call_for_key(
        &self,
        key: &ChatKey,
    ) -> Option<krill_app_core::agent_history::WorkflowCall> {
        #[cfg(test)]
        if let Some(call) = &self.chat.workflow_call {
            return Some(call.clone());
        }
        let target = self.target_for_host(&key.0)?;
        Some(krill_app_core::agent_history::workflow_call_for(Some(
            target,
        )))
    }

    pub(super) fn stop_composer_models_retry(&mut self, key: &ChatKey) {
        self.chat.composer_models_retry_tasks.remove(key);
        self.chat.composer_models_retry_attempts.remove(key);
    }

    pub(super) fn retry_chat_composer_models(&mut self, key: &ChatKey, cx: &mut Context<Self>) {
        self.stop_composer_models_retry(key);
        self.chat.composer_models_in_flight.remove(key);
        self.chat.composer_models_bot_fallback_tried.remove(key);
        let log = self.chat.logs.entry(key.clone()).or_default();
        log.meta.models_loading = true;
        log.meta.models_error = None;
        self.refresh_chat_composer(key, true, cx);
        cx.notify();
    }

    fn schedule_composer_models_retry(&mut self, key: &ChatKey, cx: &mut Context<Self>) {
        const MAX_RETRIES: u8 = 20;
        const RETRY_INTERVAL: Duration = Duration::from_millis(600);
        if !self.is_model_picker_open(key)
            || self.chat.composer_models_retry_tasks.contains_key(key)
        {
            return;
        }
        let attempts = self
            .chat
            .composer_models_retry_attempts
            .get(key)
            .copied()
            .unwrap_or(0);
        if attempts >= MAX_RETRIES {
            let log = self.chat.logs.entry(key.clone()).or_default();
            if log.meta.models.is_empty() && log.meta.models_loading {
                log.meta.models_loading = false;
                if log.meta.models_error.is_none() {
                    log.meta.models_error = Some(
                        "Model list did not finish loading. Try again in a moment.".to_owned(),
                    );
                }
                cx.notify();
            }
            return;
        }
        self.chat
            .composer_models_retry_attempts
            .insert(key.clone(), attempts.saturating_add(1));
        let retry_key = key.clone();
        let retry_agent = krill_proto::agent::canonical_id(&self.chat_agent_id(key, cx)).to_owned();
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(RETRY_INTERVAL).await;
            this.update(cx, |this, cx| {
                this.chat.composer_models_retry_tasks.remove(&retry_key);
                if !this.is_model_picker_open(&retry_key) {
                    return;
                }
                let cur_agent =
                    krill_proto::agent::canonical_id(&this.chat_agent_id(&retry_key, cx))
                        .to_owned();
                if !retry_agent.is_empty() && !cur_agent.is_empty() && retry_agent != cur_agent {
                    return;
                }
                let still_empty = this
                    .chat
                    .logs
                    .get(&retry_key)
                    .is_none_or(|log| log.meta.models.is_empty());
                if !still_empty {
                    this.chat.composer_models_retry_attempts.remove(&retry_key);
                    return;
                }
                this.refresh_chat_composer(&retry_key, true, cx);
            })
            .ok();
        });
        self.chat
            .composer_models_retry_tasks
            .insert(key.clone(), task);
    }

    fn try_bot_models_fallback(&mut self, key: &ChatKey, agent_id: &str, cx: &mut Context<Self>) {
        let canon = krill_proto::agent::canonical_id(agent_id).to_owned();
        if canon.is_empty()
            || self.bound_bot_id_for_chat(key, cx).is_none()
            || self
                .chat
                .composer_models_bot_fallback_in_flight
                .contains(key)
            || self.chat.composer_models_bot_fallback_tried.contains(key)
        {
            return;
        }
        let Some(rpc) = self.bot_rpc_on(&key.0) else {
            return;
        };
        self.chat
            .composer_models_bot_fallback_in_flight
            .insert(key.clone());
        self.chat
            .composer_models_bot_fallback_tried
            .insert(key.clone());
        let task_key = key.clone();
        let query_agent = canon.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    krill_bots_ui::bots::rpc::call_checked(
                        &rpc,
                        &krill_proto::bots::BotRpcRequest::ListAgentModels {
                            agent_id: query_agent,
                        },
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                this.chat
                    .composer_models_bot_fallback_in_flight
                    .remove(&task_key);
                let cur_agent =
                    krill_proto::agent::canonical_id(&this.chat_agent_id(&task_key, cx)).to_owned();
                if !cur_agent.is_empty() && cur_agent != canon {
                    return;
                }
                let log = this.chat.logs.entry(task_key.clone()).or_default();
                if !log.meta.models.is_empty() {
                    return;
                }
                match res {
                    Ok(krill_proto::bots::BotRpcResponse::AgentModels(reply)) => {
                        let items: Vec<ComposerModelItem> = reply
                            .models
                            .into_iter()
                            .filter(|m| !m.id.trim().is_empty())
                            .map(|m| ComposerModelItem {
                                label: if m.label.trim().is_empty() {
                                    m.id.clone()
                                } else {
                                    m.label
                                },
                                id: m.id,
                                efforts: Vec::new(),
                                default_effort: None,
                            })
                            .collect();
                        if !items.is_empty() {
                            log.meta.models = items;
                            log.meta.models_loading = false;
                            log.meta.models_error = None;
                            this.stop_composer_models_retry(&task_key);
                            cx.notify();
                        } else if let Some(reason) = reply.reason.filter(|s| !s.trim().is_empty()) {
                            if reason.to_ascii_lowercase().contains("still loading") {
                                log.meta.models_loading = true;
                                log.meta.models_error = None;
                                this.schedule_composer_models_retry(&task_key, cx);
                            } else {
                                log.meta.models_loading = false;
                                log.meta.models_error = Some(reason);
                            }
                            cx.notify();
                        }
                    }
                    Ok(_) => {}
                    Err(err) => {
                        if log.meta.models_error.is_none() && !err.trim().is_empty() {
                            log.meta.models_loading = false;
                            log.meta.models_error = Some(err);
                            cx.notify();
                        }
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn refresh_chat_composer(
        &mut self,
        key: &ChatKey,
        include_models: bool,
        cx: &mut Context<Self>,
    ) {
        if self.is_remote_host_offline(&key.0, cx) {
            return;
        }
        let req_agent = krill_proto::agent::canonical_id(&self.chat_agent_id(key, cx)).to_owned();
        if self
            .chat
            .composer_applies
            .get(key)
            .is_some_and(|a| a.in_flight.is_some())
            || self.chat.logs.get(key).is_some_and(|log| log.meta.pending)
        {
            return;
        }
        if let Some(in_flight_agent) = self.chat.composer_models_in_flight.get(key)
            && (!include_models || in_flight_agent == &req_agent)
        {
            return;
        }
        let Some(call) = self.workflow_call_for_key(key) else {
            return;
        };
        let task_key = key.clone();
        let session = key.1.0;
        let poll_gen = self.bump_composer_poll_gen(key);
        if include_models {
            self.chat
                .composer_models_in_flight
                .insert(key.clone(), req_agent.clone());
        }
        self.chat
            .last_composer_poll
            .insert(key.clone(), std::time::Instant::now());
        let task = cx.spawn(async move |this, cx| {
            let (status_raw, models_raw) = cx
                .background_executor()
                .spawn(async move {
                    let status_req =
                        serde_json::json!({"action": "chat_composer", "session": session})
                            .to_string();
                    let status_res = call(&status_req).ok();
                    let models_res = if include_models {
                        let models_req =
                            serde_json::json!({"action": "composer_models", "session": session})
                                .to_string();
                        call(&models_req).ok()
                    } else {
                        None
                    };
                    (status_res, models_res)
                })
                .await;
            this.update(cx, |this, cx| {
                if this.chat.composer_poll_generations.get(&task_key).copied() != Some(poll_gen) {
                    return;
                }
                this.chat.composer_poll_tasks.remove(&task_key);
                if include_models {
                    this.chat.composer_models_in_flight.remove(&task_key);
                }
                if this
                    .chat
                    .composer_applies
                    .get(&task_key)
                    .is_some_and(|a| a.in_flight.is_some())
                {
                    return;
                }
                let cur_agent =
                    krill_proto::agent::canonical_id(&this.chat_agent_id(&task_key, cx)).to_owned();
                let stale_provider =
                    !req_agent.is_empty() && !cur_agent.is_empty() && req_agent != cur_agent;
                let mut should_retry_loading = false;
                let mut should_try_bot_fallback = false;
                let changed = {
                    let log = this.chat.logs.entry(task_key.clone()).or_default();
                    let prev_meta = log.meta.clone();
                    let prev_agent = log.agent.clone();
                    if let Some(raw) = status_raw
                        && let Some(agent) = apply_composer_status_json(&raw, &mut log.meta)
                        && log.agent.is_empty()
                    {
                        log.agent = agent;
                    }
                    if include_models && !stale_provider {
                        if let Some(raw) = models_raw {
                            apply_composer_models_json(&raw, &mut log.meta);
                        }
                        if log.meta.models.is_empty() {
                            if log.meta.models_loading {
                                should_retry_loading = true;
                            } else {
                                should_try_bot_fallback = true;
                            }
                        } else {
                            this.chat.composer_models_retry_attempts.remove(&task_key);
                            this.chat
                                .composer_models_bot_fallback_tried
                                .remove(&task_key);
                        }
                    }
                    log.meta != prev_meta || log.agent != prev_agent
                };
                if should_retry_loading {
                    this.schedule_composer_models_retry(&task_key, cx);
                } else if should_try_bot_fallback {
                    this.try_bot_models_fallback(&task_key, &cur_agent, cx);
                }
                this.sync_auto_continue(&task_key, cx);
                if changed {
                    cx.notify();
                }
            })
            .ok();
        });
        self.chat.composer_poll_tasks.insert(key.clone(), task);
    }

    fn bump_composer_poll_gen(&mut self, key: &ChatKey) -> u64 {
        self.chat.next_composer_poll_gen = self.chat.next_composer_poll_gen.wrapping_add(1);
        let next_gen = self.chat.next_composer_poll_gen;
        self.chat
            .composer_poll_generations
            .insert(key.clone(), next_gen);
        next_gen
    }

    pub(super) fn is_model_picker_open(&self, key: &ChatKey) -> bool {
        self.chat
            .composer_popover
            .get(key)
            .is_some_and(|p| p.mode == ComposerPopoverMode::ModelAndEffort)
    }

    pub(super) fn is_effort_picker_open(&self, key: &ChatKey) -> bool {
        self.chat
            .composer_popover
            .get(key)
            .is_some_and(|p| p.mode == ComposerPopoverMode::EffortOnly)
    }

    /// Polls `GetBotChatState` for a bound bot chat session (`v0.5.20`), degrading cleanly on
    /// older daemons that do not advertise `BOTS_STRUCTURED_CAPABILITY`.
    pub(super) fn refresh_bot_chat_state(&mut self, key: &ChatKey, cx: &mut Context<Self>) {
        if self.is_remote_host_offline(&key.0, cx)
            || self.chat.bot_state_unsupported.contains(&key.0)
            || self.chat.bot_state_tasks.contains_key(key)
        {
            return;
        }
        let Some(bot_id) = self.bound_bot_id_for_chat(key, cx) else {
            return;
        };
        let Some(rpc) = self.bot_rpc_on(&key.0) else {
            return;
        };
        self.chat.next_bot_state_gen = self.chat.next_bot_state_gen.wrapping_add(1);
        let generation = self.chat.next_bot_state_gen;
        self.chat
            .bot_state_generations
            .insert(key.clone(), generation);
        let task_key = key.clone();
        let session = key.1;
        let task = cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(
                    async move { krill_bots_ui::bots::get_bot_chat_state(&rpc, bot_id, session) },
                )
                .await;
            this.update(cx, |this, cx| {
                if this.chat.bot_state_generations.get(&task_key).copied() != Some(generation) {
                    return;
                }
                this.chat.bot_state_tasks.remove(&task_key);
                match res {
                    Ok(snap) => {
                        this.apply_bot_chat_state(&task_key, snap, cx);
                    }
                    Err(err) if krill_bots_ui::bots::is_unsupported_structured_error(&err) => {
                        this.chat.bot_state_unsupported.insert(task_key.0.clone());
                    }
                    Err(_) => {}
                }
            })
            .ok();
        });
        self.chat.bot_state_tasks.insert(key.clone(), task);
    }

    /// Applies a `BotChatStateSnapshot` into `ChatState`, `SessionChatLog`, and cached sidebar rows.
    pub(super) fn apply_bot_chat_state(
        &mut self,
        key: &ChatKey,
        snap: krill_proto::bots::BotChatStateSnapshot,
        cx: &mut Context<Self>,
    ) {
        let prev = self.chat.bot_chat_states.get(key).cloned();
        let prev_working = prev.as_ref().is_some_and(|s| s.working);
        let prev_waiting = prev.as_ref().is_some_and(|s| s.pending_prompt.is_some());
        let next_agent = snap.active_agent_id.trim().to_owned();
        if prev.as_ref() == Some(&snap) {
            if !next_agent.is_empty()
                && let Some(log) = self.chat.logs.get_mut(key)
                && krill_proto::agent::canonical_id(&log.agent)
                    != krill_proto::agent::canonical_id(&next_agent)
            {
                log.switch_agent(next_agent);
                cx.notify();
            }
            return;
        }
        let apply_in_flight = self
            .chat
            .composer_applies
            .get(key)
            .is_some_and(|a| a.in_flight.is_some());
        {
            let log = self.chat.logs.entry(key.clone()).or_default();
            if !next_agent.is_empty()
                && krill_proto::agent::canonical_id(&log.agent)
                    != krill_proto::agent::canonical_id(&next_agent)
            {
                log.switch_agent(next_agent.clone());
            }
            if !apply_in_flight {
                if let Some(model) = snap
                    .model
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    log.meta.model = Some(model.to_owned());
                    log.meta.current_model_id = Some(model.to_owned());
                } else if snap.engine_mode == krill_proto::bots::BotEngineMode::Structured
                    && snap.model.is_none()
                {
                    log.meta.model = None;
                    log.meta.current_model_id = None;
                    log.meta.model_label = None;
                }
                if let Some(effort) = snap
                    .effort
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    log.meta.effort = Some(effort.to_owned());
                } else if snap.engine_mode == krill_proto::bots::BotEngineMode::Structured {
                    log.meta.effort = None;
                }
            }
            if snap.engine_mode == krill_proto::bots::BotEngineMode::Structured
                && snap.lifecycle != krill_proto::bots::BotSessionLifecycle::PtyTakeover
            {
                log.meta.supported = true;
                log.meta.unavailable_reason = None;
                log.meta.restart_required = false;
                log.meta.requested_model = None;
                let agent_for_effort = if next_agent.is_empty() {
                    log.agent.as_str()
                } else {
                    next_agent.as_str()
                };
                log.meta.effort_supported = krill_bots_ui::bots::rpc::effort_options_for_model(
                    agent_for_effort,
                    snap.model.as_deref(),
                )
                .len()
                    > 1;
            }
        }
        let staged_agent_id = snap
            .staged_switch
            .as_ref()
            .map(|sw| sw.agent_id.clone())
            .filter(|id| !id.trim().is_empty());
        for bot in &mut self.sidebar_bots {
            if bot.host == key.0 && bot.id == snap.bot_id {
                bot.permission = snap.permission_mode;
                for sess in &mut bot.sessions {
                    if sess.session_id == key.1 {
                        sess.engine_mode = snap.engine_mode;
                        sess.lifecycle = snap.lifecycle;
                        sess.working = snap.working;
                        sess.live =
                            snap.lifecycle != krill_proto::bots::BotSessionLifecycle::Closed;
                        if !next_agent.is_empty() {
                            sess.active_agent_id = Some(next_agent.clone());
                        }
                        sess.staged_agent_id.clone_from(&staged_agent_id);
                    }
                }
            }
        }
        if let Some(cached) = self.chat.cached_bots.get_mut(key)
            && cached.id == snap.bot_id
        {
            cached.permission = snap.permission_mode;
        }
        let active_prompt_id = snap.pending_prompt.as_ref().map(|p| p.request_id.clone());
        self.chat
            .bot_structured_prompt_selected
            .retain(|(k, req_id), _| {
                k != key || active_prompt_id.as_deref() == Some(req_id.as_str())
            });
        self.chat
            .bot_structured_prompt_inputs
            .retain(|(k, req_id), _| {
                k != key || active_prompt_id.as_deref() == Some(req_id.as_str())
            });
        self.chat
            .bot_structured_prompt_input_subs
            .retain(|(k, req_id), _| {
                k != key || active_prompt_id.as_deref() == Some(req_id.as_str())
            });
        let finished_turn = prev_working && !snap.working;
        let started_turn = !prev_working && snap.working;
        let cleared_waiting = prev_waiting && snap.pending_prompt.is_none() && !snap.working;
        let fence_bumped = prev
            .as_ref()
            .is_some_and(|p| p.runtime_fence != snap.runtime_fence);
        let streaming_reasoning_empty = snap.streaming_reasoning.trim().is_empty()
            && !work_run::has_reasoning_translation(snap.streaming_reasoning_translated.as_deref());
        if finished_turn || started_turn || fence_bumped || streaming_reasoning_empty {
            self.chat.clear_original_thinking_live(key);
            self.chat.clear_streaming_reasoning_expanded(key);
        }
        self.chat.bot_chat_states.insert(key.clone(), snap);
        let matching_panes: Vec<PaneId> = (0..self.layout.tabs().len())
            .flat_map(|idx| self.layout.tab_panes(idx))
            .filter(|&p| self.layout.host(p) == &key.0 && self.layout.session(p) == Some(key.1))
            .collect();
        for p in matching_panes {
            if self.should_skip_pty_attach_for_pane(p, cx) {
                self.live.remove(&p);
            }
        }
        if finished_turn || fence_bumped {
            self.poll_visible_chats(cx);
        }
        if finished_turn || cleared_waiting {
            self.flush_queued_chat_prompt_if_ready(key, cx);
        }
        cx.notify();
    }

    pub(super) fn is_bot_agent_picker_open(&self, key: &ChatKey) -> bool {
        self.chat
            .composer_popover
            .get(key)
            .is_some_and(|p| p.mode == ComposerPopoverMode::BotAgent)
    }

    pub(super) fn available_bot_switch_agents(
        &self,
        key: &ChatKey,
        cx: &gpui::App,
    ) -> Vec<(String, String)> {
        let active = krill_proto::agent::canonical_id(&self.chat_agent_id(key, cx)).to_owned();
        let installed: BTreeSet<String> = self
            .available_chat_providers(&key.0, cx)
            .into_iter()
            .map(|(id, _)| krill_proto::agent::canonical_id(&id).to_owned())
            .collect();
        let mut out = Vec::new();
        for rt in krill_bots_ui::bots::BOT_RUNTIMES {
            if rt.id == active || installed.is_empty() || installed.contains(rt.id) {
                out.push((rt.id.to_owned(), rt.label().to_owned()));
            }
        }
        if !active.is_empty() && !out.iter().any(|(id, _)| id == &active) {
            out.insert(
                0,
                (
                    active.clone(),
                    krill_bots_ui::bots::rpc::runtime_display_label(&active),
                ),
            );
        }
        out
    }

    pub(super) fn toggle_bot_agent_picker(&mut self, key: &ChatKey, cx: &mut Context<Self>) {
        if self.is_bot_agent_picker_open(key) {
            self.chat.composer_popover.remove(key);
            cx.notify();
            return;
        }
        self.close_all_composer_popovers(key);
        if let Some(ac) = self.chat.autocomplete.get_mut(key) {
            ac.dismiss_current();
        }
        let choices = self.available_bot_switch_agents(key, cx);
        let active = krill_proto::agent::canonical_id(&self.chat_agent_id(key, cx)).to_owned();
        let initial_idx = choices
            .iter()
            .position(|(id, _)| id.eq_ignore_ascii_case(&active))
            .unwrap_or(0);
        let list_scroll = gpui::ScrollHandle::new();
        list_scroll.scroll_to_item(initial_idx);
        self.chat.composer_popover.insert(
            key.clone(),
            ModelPickerState {
                mode: ComposerPopoverMode::BotAgent,
                query: String::new(),
                search_input: None,
                _search_sub: None,
                selected_idx: initial_idx,
                list_scroll,
            },
        );
        cx.notify();
    }

    /// Switches a structured/at-rest bot chat session's active agent in place (preserving
    /// conversation history), staging the switch if a turn is running (`v0.5.20`).
    pub(super) fn switch_bot_session_agent(
        &mut self,
        key: &ChatKey,
        target_agent_id: &str,
        cx: &mut Context<Self>,
    ) {
        let target = krill_proto::agent::canonical_id(target_agent_id)
            .trim()
            .to_owned();
        if target.is_empty() {
            return;
        }
        self.chat.quick_menu.remove(key);
        self.chat.composer_popover.remove(key);
        let Some(bot_id) = self.bound_bot_id_for_chat(key, cx) else {
            return;
        };
        let Some(rpc) = self.bot_rpc_on(&key.0) else {
            self.notice = Some(
                krill_app_core::i18n::catalog::bots::DAEMON_UNAVAILABLE
                    .get()
                    .to_owned(),
            );
            cx.notify();
            return;
        };
        if !self.chat.bot_agent_switch_pending.insert(key.clone()) {
            return;
        }
        // Detach any live PTY pane proactively before an immediate in-place switch so daemon
        // `kill_bot_session_keep_id` -> `Frame::Closed` cannot race with an attached terminal pane.
        if self.effective_chat_agent_state(key, cx) != krill_proto::control::AgentState::Working {
            let matching_panes: Vec<PaneId> = (0..self.layout.tabs().len())
                .flat_map(|idx| self.layout.tab_panes(idx))
                .filter(|&p| self.layout.host(p) == &key.0 && self.layout.session(p) == Some(key.1))
                .collect();
            for p in matching_panes {
                self.live.remove(&p);
            }
        }
        let host = key.0.clone();
        let session = key.1;
        let task_key = key.clone();
        let target_bg = target.clone();
        let task = cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    krill_bots_ui::bots::switch_bot_session_agent(
                        &rpc, bot_id, session, target_bg, None, None, None,
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                this.chat.bot_agent_switch_tasks.remove(&task_key);
                this.chat.bot_agent_switch_pending.remove(&task_key);
                match res {
                    Ok(maybe_snap) => {
                        let staged_target = maybe_snap
                            .as_ref()
                            .and_then(|s| s.staged_switch.as_ref())
                            .map(|sw| {
                                krill_bots_ui::bots::rpc::runtime_display_label(&sw.agent_id)
                            });
                        let got_snapshot = maybe_snap.is_some();
                        if let Some(snap) = maybe_snap {
                            this.apply_bot_chat_state(&task_key, snap, cx);
                        } else if let Some(log) = this.chat.logs.get_mut(&task_key) {
                            log.agent.clone_from(&target);
                            log.meta.models.clear();
                            log.meta.model = None;
                            log.meta.current_model_id = None;
                            log.meta.model_label = None;
                            log.meta.effort = None;
                            log.meta.models_loading = true;
                            log.meta.models_error = None;
                        }
                        if let Some(staged_label) = staged_target {
                            this.notice = Some(
                                ctext::AGENT_SWITCH_STAGED_NOTICE
                                    .format(&[("target", &staged_label)]),
                            );
                        } else {
                            let agent_label =
                                krill_bots_ui::bots::rpc::runtime_display_label(&target);
                            this.notice = Some(
                                ctext::AGENT_SWITCH_DONE_NOTICE.format(&[("agent", &agent_label)]),
                            );
                            this.chat.composer_applies.remove(&task_key);
                            this.stop_composer_models_retry(&task_key);
                            this.chat.composer_models_in_flight.remove(&task_key);
                            this.chat
                                .composer_models_bot_fallback_tried
                                .remove(&task_key);
                            if let Some(log) = this.chat.logs.get_mut(&task_key)
                                && log.meta.models.is_empty()
                            {
                                log.meta.models_loading = true;
                                log.meta.models_error = None;
                            }
                            this.poll_visible_chats(cx);
                            this.refresh_chat_composer(&task_key, true, cx);
                        }
                        if !got_snapshot {
                            this.refresh_bot_chat_state(&task_key, cx);
                        }
                        this.bot_ui.panel.stale = true;
                        this.refresh_bots_for_host(&host, true, cx);
                    }
                    Err(err) if krill_bots_ui::bots::is_unsupported_structured_error(&err) => {
                        this.chat.bot_state_unsupported.insert(host);
                        this.notice = Some(ctext::AGENT_SWITCH_UNSUPPORTED.get().to_owned());
                    }
                    Err(err) => {
                        this.notice = Some(err);
                    }
                }
                cx.notify();
            })
            .ok();
        });
        self.chat.bot_agent_switch_tasks.insert(key.clone(), task);
        cx.notify();
    }

    pub(super) fn is_provider_picker_open(&self, key: &ChatKey) -> bool {
        self.chat
            .composer_popover
            .get(key)
            .is_some_and(|p| p.mode == ComposerPopoverMode::Provider)
    }

    pub(super) fn toggle_chat_provider_picker(&mut self, key: &ChatKey, cx: &mut Context<Self>) {
        if self.is_provider_picker_open(key) {
            self.chat.composer_popover.remove(key);
            cx.notify();
            return;
        }
        self.close_all_composer_popovers(key);
        if let Some(ac) = self.chat.autocomplete.get_mut(key) {
            ac.dismiss_current();
        }
        let providers = self.available_chat_providers(&key.0, cx);
        let active = self.resolved_selected_chat_provider(key, cx);
        let initial_idx = active
            .as_ref()
            .and_then(|(active_id, _)| providers.iter().position(|(id, _)| id == active_id))
            .unwrap_or(0);
        let list_scroll = gpui::ScrollHandle::new();
        list_scroll.scroll_to_item(initial_idx);
        self.chat.composer_popover.insert(
            key.clone(),
            ModelPickerState {
                mode: ComposerPopoverMode::Provider,
                query: String::new(),
                search_input: None,
                _search_sub: None,
                selected_idx: initial_idx,
                list_scroll,
            },
        );
        cx.notify();
    }

    pub(super) fn select_chat_provider(
        &mut self,
        key: &ChatKey,
        provider_id: &str,
        cx: &mut Context<Self>,
    ) {
        let trimmed = provider_id.trim();
        if trimmed.is_empty() {
            return;
        }
        self.chat.quick_menu.remove(key);
        self.chat.composer_popover.remove(key);
        self.chat
            .selected_providers
            .insert(key.clone(), trimmed.to_owned());
        cx.notify();
    }

    pub(super) fn close_all_composer_popovers(&mut self, key: &ChatKey) -> bool {
        let mut closed = false;
        closed |= self.chat.quick_menu.remove(key);
        closed |= self.chat.composer_popover.remove(key).is_some();
        self.stop_composer_models_retry(key);
        closed |= self.chat.permission_picker.remove(key);
        closed |= self.chat.agy_auth_picker.remove(key);
        closed |= self.chat.resume_search.remove(key).is_some();
        closed
    }

    pub(super) fn toggle_chat_model_picker(
        &mut self,
        key: &ChatKey,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if self.is_chat_without_agent(key, cx) {
            self.toggle_chat_provider_picker(key, cx);
            return;
        }
        if self.is_model_picker_open(key) {
            let search_had_focus = window
                .as_deref()
                .is_some_and(|w| self.chat_model_search_is_focused(key, w, cx));
            self.chat.composer_popover.remove(key);
            self.stop_composer_models_retry(key);
            if search_had_focus
                && let Some(window) = window
                && let Some(input) = self.chat.inputs.get(key).map(|(input, _)| input.clone())
            {
                input.update(cx, |state, cx| state.focus(window, cx));
            }
            cx.notify();
            return;
        }
        self.close_all_composer_popovers(key);
        self.chat.composer_models_retry_attempts.remove(key);
        self.chat.composer_models_bot_fallback_tried.remove(key);
        if let Some(ac) = self.chat.autocomplete.get_mut(key) {
            ac.dismiss_current();
        }
        if let Some(log) = self.chat.logs.get_mut(key) {
            log.meta.apply_error = None;
        }
        let agent = self.chat_agent_id(key, cx);
        let meta = self.chat.logs.get(key).map(|l| &l.meta);
        let (models, _) = composer::resolved_composer_choices(&agent, meta);
        let active_model = self
            .chat
            .composer_applies
            .get(key)
            .and_then(|a| a.optimistic_model.as_deref())
            .or_else(|| meta.and_then(|m| m.current_model_id.as_deref().or(m.model.as_deref())));
        let has_exact_match = composer::has_exact_model_match(active_model, &models);
        let initial_idx = models
            .iter()
            .position(|item| {
                composer::model_choice_is_selected(active_model, &item.id, has_exact_match)
            })
            .unwrap_or(0);
        let list_scroll = gpui::ScrollHandle::new();
        list_scroll.scroll_to_item(initial_idx);

        let (search_input, search_sub) = if let Some(window) = window {
            let input = cx.new(|cx| {
                gpui_component::input::InputState::new(window, cx)
                    .placeholder(ctext::PICKER_MODEL_SEARCH_PLACEHOLDER.get())
            });
            input.update(cx, |state, cx| state.focus(window, cx));
            let search_id = input.entity_id();
            let sub = cx.subscribe_in(
                &input,
                window,
                move |this, state, ev: &InputEvent, _, cx| {
                    if matches!(ev, InputEvent::Change) {
                        let Some(picker_key) =
                            this.chat.composer_popover.iter().find_map(|(k, p)| {
                                p.search_input
                                    .as_ref()
                                    .is_some_and(|e| e.entity_id() == search_id)
                                    .then(|| k.clone())
                            })
                        else {
                            return;
                        };
                        let next_query = state.read(cx).value().to_string();
                        if let Some(picker) = this.chat.composer_popover.get_mut(&picker_key)
                            && picker.query != next_query
                        {
                            picker.query = next_query;
                            picker.selected_idx = 0;
                            picker.list_scroll.scroll_to_item(0);
                            cx.notify();
                        }
                    }
                },
            );
            (Some(input), Some(sub))
        } else {
            (None, None)
        };

        self.chat.composer_popover.insert(
            key.clone(),
            ModelPickerState {
                mode: ComposerPopoverMode::ModelAndEffort,
                query: String::new(),
                search_input,
                _search_sub: search_sub,
                selected_idx: initial_idx,
                list_scroll,
            },
        );
        self.refresh_chat_composer(key, true, cx);
        cx.notify();
    }

    pub(super) fn toggle_chat_effort_picker(&mut self, key: &ChatKey, cx: &mut Context<Self>) {
        if self.is_effort_picker_open(key) {
            self.chat.composer_popover.remove(key);
            cx.notify();
            return;
        }
        self.close_all_composer_popovers(key);
        if let Some(ac) = self.chat.autocomplete.get_mut(key) {
            ac.dismiss_current();
        }
        if let Some(log) = self.chat.logs.get_mut(key) {
            log.meta.apply_error = None;
        }
        self.chat.composer_popover.insert(
            key.clone(),
            ModelPickerState {
                mode: ComposerPopoverMode::EffortOnly,
                query: String::new(),
                search_input: None,
                _search_sub: None,
                selected_idx: 0,
                list_scroll: gpui::ScrollHandle::new(),
            },
        );
        self.refresh_chat_composer(key, false, cx);
        cx.notify();
    }

    pub(super) fn chat_agent_id(&self, key: &ChatKey, cx: &gpui::App) -> String {
        let resolve_name = |raw: &str| -> String {
            let trimmed = raw.trim();
            if let Some(settings) = self.agents.as_ref()
                && let Some(profile) = settings
                    .profiles
                    .iter()
                    .find(|p| p.name.trim().eq_ignore_ascii_case(trimmed))
                && (krill_proto::agent::infer_provider(&profile.id).is_some()
                    || krill_proto::agent::infer_provider(trimmed).is_none())
            {
                return profile.id.clone();
            }
            trimmed.to_owned()
        };
        if let Some(agent) = self
            .bot_chat_state(key)
            .map(|st| st.active_agent_id.as_str())
            .filter(|a| !a.trim().is_empty())
            .or_else(|| {
                self.chat_bot_session_summary(key)
                    .and_then(|s| s.active_agent_id.as_deref())
                    .filter(|a| !a.trim().is_empty())
            })
        {
            return resolve_name(agent);
        }
        if let Some(agent) = self
            .chat
            .logs
            .get(key)
            .map(|l| l.agent.as_str())
            .filter(|a| !a.trim().is_empty())
        {
            return resolve_name(agent);
        }
        if let Some(bot) = self.chat_bot(key) {
            let canon = krill_proto::agent::canonical_id(&bot.agent_id);
            if !canon.is_empty() {
                return resolve_name(canon);
            }
        }
        if let Some(session) = self.sidebar.read(cx).session_on(&key.0, key.1) {
            if !session.status.agent.trim().is_empty() {
                return resolve_name(&session.status.agent);
            }
            if let Some(fg) = session.status.foreground.as_deref()
                && krill_proto::agent::infer_provider(fg).is_some()
            {
                return resolve_name(fg);
            }
        }
        if let Some(pane) = self.chat_pane(key) {
            if let Some(profile) = self
                .live
                .get(&pane)
                .and_then(|l| l.launch.as_ref())
                .map(|launch| launch.profile.trim())
                .filter(|profile| !profile.is_empty())
            {
                return resolve_name(profile);
            }
            if let Some(krill_proto::control::Program::Agent { id }) =
                self.layout.launch(pane).map(|l| &l.program)
            {
                let base = super::tabs::launch_agent_id(id);
                let decoded = krill_proto::agent::decode_agent_program_id(base)
                    .map_or(base, |(agent, _)| agent);
                if !decoded.trim().is_empty() {
                    return resolve_name(decoded);
                }
            }
        }
        String::new()
    }

    /// Returns `true` when `(host, session)` is a plain shell session in Chat view with no bot
    /// binding, no active or configured agent profile, and no bound transcript/history.
    pub(super) fn is_chat_without_agent(&self, key: &ChatKey, cx: &gpui::App) -> bool {
        if self.chat_bot(key).is_some()
            || self.bound_bot_id_for_chat(key, cx).is_some()
            || self.is_bot_chat_worker_session(&key.0, key.1, cx)
        {
            return false;
        }
        if !self.chat_agent_id(key, cx).trim().is_empty() {
            return false;
        }
        if self
            .chat
            .logs
            .get(key)
            .is_some_and(|l| l.bound || !l.items.is_empty())
        {
            return false;
        }
        if self.chat.prompt_tasks.contains_key(key)
            || self
                .chat
                .pending_prompts
                .get(key)
                .is_some_and(|entries| !entries.is_empty())
        {
            return false;
        }
        if matches!(
            self.effective_chat_agent_state(key, cx),
            krill_proto::control::AgentState::Working
                | krill_proto::control::AgentState::Waiting
                | krill_proto::control::AgentState::Blocked
                | krill_proto::control::AgentState::Done
        ) {
            return false;
        }
        // Only classify as an agentless plain shell when we have positive evidence of a plain shell
        // or default-chat empty shell: default view is Chat, pane launch is explicitly
        // `Program::Login`, or the daemon reported this session (sidebar / chat poll) with no agent.
        let is_default_chat = krill_app_core::settings::default_view_mode(cx)
            == krill_app_core::settings::DefaultViewMode::Chat;
        let is_explicit_login = self.chat_pane(key).is_some_and(|pane| {
            matches!(
                self.layout.launch(pane).map(|l| &l.program),
                Some(krill_proto::control::Program::Login)
            )
        });
        let daemon_reported_plain = self.sidebar.read(cx).session_on(&key.0, key.1).is_some()
            || self.chat.logs.contains_key(key);
        is_default_chat || is_explicit_login || daemon_reported_plain
    }

    /// Returns `(agent_id, display_name)` providers available to launch on `host`.
    /// On the local host, built-in and preset profiles are filtered by `InstalledAgents` once
    /// background PATH detection completes; custom user profiles in `self.agents` stay listed.
    pub(super) fn available_chat_providers(
        &self,
        host: &krill_app_core::hosts::HostId,
        cx: &gpui::App,
    ) -> Vec<(String, String)> {
        let local = host.is_local();
        if let Some(settings) = &self.agents
            && !settings.profiles.is_empty()
        {
            let has_agy = settings.profiles.iter().any(|p| p.id == "agy");
            return settings
                .profiles
                .iter()
                .filter(|p| !(has_agy && p.id == "gemini"))
                .filter(|p| {
                    !local
                        || krill_proto::agent::agent_homepage(&p.id).is_none()
                        || krill_app_core::accounts::installed::agent_maybe_installed(cx, &p.id)
                })
                .map(|p| {
                    let label = if p.name.trim().is_empty() {
                        composer::agent_display_name(&p.id)
                    } else {
                        p.name.clone()
                    };
                    (p.id.clone(), label)
                })
                .collect();
        }
        if local
            && let Some(found) = cx
                .try_global::<krill_app_core::accounts::installed::InstalledAgents>()
                .and_then(|i| i.0.as_ref())
        {
            const BUILTIN_ORDER: &[&str] = &["claude", "codex", "agy", "opencode", "cursor"];
            let mut out = Vec::new();
            for &id in BUILTIN_ORDER
                .iter()
                .chain(krill_proto::agent::PRESET_ORDER.iter())
            {
                if found.contains(id) {
                    out.push((id.to_owned(), composer::agent_display_name(id)));
                }
            }
            return out;
        }
        Vec::new()
    }

    /// Returns the currently selected `(agent_id, display_name)` for an agentless chat composer.
    /// Defaults to configured `default_agent` (when available) or the first installed provider,
    /// returning `None` if no providers are available or selection was explicitly cleared (`""`).
    pub(super) fn resolved_selected_chat_provider(
        &self,
        key: &ChatKey,
        cx: &gpui::App,
    ) -> Option<(String, String)> {
        let providers = self.available_chat_providers(&key.0, cx);
        if providers.is_empty() {
            return None;
        }
        if let Some(chosen) = self.chat.selected_providers.get(key) {
            let trimmed = chosen.trim();
            if trimmed.is_empty() {
                return None;
            }
            if let Some(found) = providers.iter().find(|(id, _)| {
                id.eq_ignore_ascii_case(trimmed)
                    || krill_proto::agent::canonical_id(id)
                        .eq_ignore_ascii_case(krill_proto::agent::canonical_id(trimmed))
            }) {
                return Some(found.clone());
            }
        }
        let configured = krill_app_core::settings::current(cx).default_agent;
        let preferred = configured.trim();
        if !preferred.is_empty()
            && let Some(found) = providers.iter().find(|(id, _)| {
                id.eq_ignore_ascii_case(preferred)
                    || krill_proto::agent::canonical_id(id)
                        .eq_ignore_ascii_case(krill_proto::agent::canonical_id(preferred))
            })
        {
            return Some(found.clone());
        }
        providers.into_iter().next()
    }

    fn can_close_daemon_session(&self, host: &krill_app_core::hosts::HostId) -> bool {
        #[cfg(test)]
        if self.close_call.is_some() {
            return true;
        }
        self.target_for_host(host).is_some()
    }

    /// Replaces an empty (no-agent) shell pane in place with a fresh `Program::Agent` session in
    /// the pane's current working directory, preserving Chat view and optionally delivering the
    /// user's first prompt once the agent CLI finishes booting.
    fn launch_chat_provider_in_pane(
        &mut self,
        pane: PaneId,
        provider_id: &str,
        first_prompt: Option<ChatFirstPrompt>,
        window: Option<gpui::AnyWindowHandle>,
        cx: &mut Context<Self>,
    ) {
        if !self.layout.pane_exists(pane) || self.layout.file(pane).is_some() {
            return;
        }
        let provider_id = provider_id.trim().to_owned();
        if provider_id.is_empty() {
            return;
        }
        if self.layout.session(pane).is_none()
            && matches!(
                self.layout.launch(pane).map(|l| &l.program),
                Some(krill_proto::control::Program::Agent { .. })
            )
        {
            return;
        }
        let host = self.layout.host(pane).clone();
        let old_session = self.layout.session(pane);
        let cwd_bytes = self.pane_cwd_bytes(pane, cx);
        let (cols, rows) = self
            .live
            .get(&pane)
            .and_then(|l| l.pane.grid())
            .or_else(|| self.initial_pane_grid(pane))
            .unwrap_or(krill_app_core::pane::SIZE);

        if let Some(old_sid) = old_session {
            let old_key = (host.clone(), old_sid);
            self.close_all_composer_popovers(&old_key);
            self.chat.selected_providers.remove(&old_key);
            if first_prompt.is_none() {
                let draft_text = self
                    .chat
                    .inputs
                    .get(&old_key)
                    .map(|(inp, _)| {
                        let state = inp.read(cx);
                        strip_image_token_spans(state.value().as_ref(), state.tokens())
                    })
                    .unwrap_or_default();
                let draft_atts = self
                    .chat
                    .draft_attachments
                    .get(&old_key)
                    .cloned()
                    .unwrap_or_default();
                if !draft_text.trim().is_empty() || !draft_atts.is_empty() {
                    self.chat
                        .carried_drafts
                        .insert(pane, (draft_text, draft_atts));
                }
            }
        }

        self.drop_stale_pastes_for_pane(pane, None, cx);
        self.chat.launch_prompt_tasks.remove(&pane);
        if let Some(mut live) = self.live.remove(&pane) {
            live.cut();
        }
        self.creations.remove(&pane);
        self.outcome_unknown.remove(&pane);
        self.restarting_panes.remove(&pane);
        self.titles.remove(&pane);

        krill_app_core::star_nag::record_agent_start(cx);
        self.change(true, cx, |l| {
            l.clear_session(pane);
            l.set_launch(
                pane,
                krill_proto::control::Create {
                    account: None,
                    program: krill_proto::control::Program::Agent {
                        id: provider_id.clone(),
                    },
                    cwd: cwd_bytes,
                    cols,
                    rows,
                },
            );
            l.set_chat_view(pane, true);
            if let Some(tab) = l.tab_of_pane(pane) {
                l.activate(tab);
            }
            l.focus(pane);
        });

        if let Some(old_sid) = old_session
            && !self.layout.sessions_for_host(&host).contains(&old_sid)
            && !self.is_bot_bound_session(&host, old_sid, cx)
            && self.can_close_daemon_session(&host)
        {
            self.close_daemon_session(&host, old_sid, cx);
        }

        if let Some(first) = first_prompt {
            self.start_chat_launch_first_prompt(
                pane,
                host,
                old_session,
                provider_id,
                first,
                window,
                cx,
            );
        }
        cx.notify();
    }

    fn restore_failed_launch_first_prompt(
        &mut self,
        failure: &FailedLaunchPrompt<'_>,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.chat.launch_prompt_tasks.remove(&failure.pane);
        let agent_name = self.agent_display_name(failure.provider_id);
        let err_msg = super::handoff::fail_text(failure.kind, &agent_name);
        if let Some(key) = failure.key {
            if let Some(pid) = failure.pending_id {
                self.remove_pending_prompt_by_id(key, pid);
            }
            self.restore_chat_draft_if_empty(
                failure.pane,
                key,
                &failure.first.display_text,
                &failure.first.attachments,
                window,
                cx,
            );
            self.chat.prompt_failed.insert(key.clone());
            self.chat.prompt_error_messages.insert(key.clone(), err_msg);
        } else {
            self.chat.carried_drafts.insert(
                failure.pane,
                (
                    failure.first.display_text.clone(),
                    failure.first.attachments.clone(),
                ),
            );
            self.notice = Some(err_msg);
        }
        cx.notify();
    }

    fn remove_pending_prompt_by_id(&mut self, key: &ChatKey, pending_id: u64) {
        if let Some(entries) = self.chat.pending_prompts.get_mut(key) {
            entries.retain(|entry| entry.id != pending_id);
            if entries.is_empty() {
                self.chat.pending_prompts.remove(key);
            }
        }
        self.chat.pending_epochs.remove(&(key.clone(), pending_id));
        self.chat
            .rebased_pending_prompts
            .remove(&(key.clone(), pending_id));
        self.chat
            .pending_origin_at_ms
            .remove(&(key.clone(), pending_id));
        self.chat
            .pending_origin_was_working
            .remove(&(key.clone(), pending_id));
        self.chat
            .pending_saw_working
            .remove(&(key.clone(), pending_id));
        self.chat.turn_tasks.remove(&(key.clone(), pending_id));
        self.chat.pending_revision = self.chat.pending_revision.wrapping_add(1);
    }

    fn restore_chat_draft_if_empty(
        &mut self,
        pane: PaneId,
        key: &ChatKey,
        draft_text: &str,
        attachments: &[DraftAttachment],
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let has_existing_text = self
            .chat
            .inputs
            .get(key)
            .is_some_and(|(inp, _)| !inp.read(cx).value().trim().is_empty());
        let has_existing_atts = self
            .chat
            .draft_attachments
            .get(key)
            .is_some_and(|atts| !atts.is_empty());
        if has_existing_text || has_existing_atts {
            return;
        }
        if let Some(window) = window {
            if !attachments.is_empty() {
                self.chat
                    .draft_attachments
                    .insert(key.clone(), attachments.to_vec());
            }
            let input = self.ensure_chat_input(key.clone(), window, cx);
            input.update(cx, |state, cx| {
                state.set_placeholder(ctext::PROMPT_PLACEHOLDER.get(), window, cx);
                state.set_value(draft_text.to_owned(), window, cx);
            });
            if !attachments.is_empty() {
                self.sync_chat_image_tokens(key, &input, window, cx);
            }
        } else {
            self.chat
                .carried_drafts
                .insert(pane, (draft_text.to_owned(), attachments.to_vec()));
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "first-prompt launch task needs pane, host, retired session, provider, draft, and window handle"
    )]
    fn start_chat_launch_first_prompt(
        &mut self,
        pane: PaneId,
        host: krill_app_core::hosts::HostId,
        old_session: Option<SessionId>,
        provider_id: String,
        first: ChatFirstPrompt,
        window: Option<gpui::AnyWindowHandle>,
        cx: &mut Context<Self>,
    ) {
        const SESSION_POLL: Duration = Duration::from_millis(50);
        let win = window.or(self.window);
        let timeout = super::handoff::BOOT_TIMEOUT;
        let task = cx.spawn(async move |this, cx| {
            struct WaitReady {
                sid: SessionId,
                pending_id: u64,
                target: Option<krill_app_core::hosts::HostTarget>,
                #[cfg(test)]
                ready_hook: Option<LaunchReadyHook>,
                #[cfg(test)]
                has_test_send: bool,
            }
            enum WaitStep {
                Ready(Box<WaitReady>),
                Wait,
                Dropped,
                Failed(Option<(ChatKey, u64)>, super::handoff::FailKind),
            }

            let start = Instant::now();
            let mut recorded_pending: Option<(SessionId, u64)> = None;
            let (new_sid, pending_id, target, test_ready_hook, test_send_present) = loop {
                let step = this.update(cx, |this, cx| {
                    if !this.layout.pane_exists(pane)
                        || this.layout.host(pane) != &host
                        || !matches!(
                            this.layout.launch(pane).map(|l| &l.program),
                            Some(krill_proto::control::Program::Agent { id }) if id == &provider_id
                        )
                    {
                        return WaitStep::Dropped;
                    }
                    if let Some(live) = this.live.get(&pane) {
                        if let Some(err) = live.error.clone() {
                            return WaitStep::Failed(
                                recorded_pending.map(|(sid, pid)| ((host.clone(), sid), pid)),
                                super::handoff::FailKind::Transport(err),
                            );
                        }
                        if live.pane.is_closed() || live.pane.is_cold() {
                            return WaitStep::Failed(
                                recorded_pending.map(|(sid, pid)| ((host.clone(), sid), pid)),
                                super::handoff::FailKind::Exited,
                            );
                        }
                    }
                    if let Some(sid) = this
                        .layout
                        .session(pane)
                        .filter(|&s| Some(s) != old_session)
                    {
                        let new_key = (host.clone(), sid);
                        let pid = if let Some((rec_sid, rec_pid)) = recorded_pending
                            && rec_sid == sid
                        {
                            rec_pid
                        } else {
                            this.chat.next_pending_id = this.chat.next_pending_id.wrapping_add(1);
                            let pid = this.chat.next_pending_id;
                            let submitted_at_ms = this.chat_now_epoch_ms();
                            let log = this.chat.logs.entry(new_key.clone()).or_default();
                            if log.agent.is_empty() {
                                log.agent.clone_from(&provider_id);
                            }
                            let origin_epoch = log.epoch;
                            this.chat
                                .pending_prompts
                                .entry(new_key.clone())
                                .or_default()
                                .push(PendingChatPrompt {
                                    id: pid,
                                    origin_item: 0,
                                    submitted_payload: first.submitted_payload.clone(),
                                    display_text: first.display_text.clone(),
                                    attachments: first.attachments.clone(),
                                    status: PendingStatus::Sending,
                                    submitted_at_ms,
                                });
                            this.chat
                                .pending_epochs
                                .insert((new_key.clone(), pid), origin_epoch);
                            this.record_pending_origin_meta(&new_key, pid, false);
                            this.record_chat_prompt_history(&new_key, &first.display_text);
                            this.notify_voice_sent(
                                &super::voice::VoiceComposerTarget::Chat(new_key.clone()),
                                &first.display_text,
                                cx,
                            );
                            this.chat.pending_revision = this.chat.pending_revision.wrapping_add(1);
                            recorded_pending = Some((sid, pid));
                            cx.notify();
                            pid
                        };
                        #[cfg(test)]
                        let has_test_send = this.chat.send_input.is_some();
                        let linked = this.live.get(&pane).is_some_and(|l| {
                            l.pane.is_linked() && l.pane.session() == Some(sid) && !l.suspended
                        });
                        #[cfg(test)]
                        let ready_to_boot = linked || has_test_send;
                        #[cfg(not(test))]
                        let ready_to_boot = linked;
                        if ready_to_boot {
                            return WaitStep::Ready(Box::new(WaitReady {
                                sid,
                                pending_id: pid,
                                target: this
                                    .live
                                    .get(&pane)
                                    .and_then(|l| l.target.clone())
                                    .or_else(|| this.target_for_pane(pane)),
                                #[cfg(test)]
                                ready_hook: this.chat.launch_ready_hook.clone(),
                                #[cfg(test)]
                                has_test_send,
                            }));
                        }
                    }
                    if start.elapsed() >= timeout {
                        return WaitStep::Failed(
                            recorded_pending.map(|(sid, pid)| ((host.clone(), sid), pid)),
                            super::handoff::FailKind::Timeout,
                        );
                    }
                    WaitStep::Wait
                });
                match step {
                    Ok(WaitStep::Ready(ready)) => {
                        let WaitReady {
                            sid,
                            pending_id,
                            target,
                            #[cfg(test)]
                            ready_hook,
                            #[cfg(test)]
                            has_test_send,
                        } = *ready;
                        #[cfg(test)]
                        let hook_and_send = (ready_hook, has_test_send);
                        #[cfg(not(test))]
                        let hook_and_send = ((), false);
                        break (sid, pending_id, target, hook_and_send.0, hook_and_send.1);
                    }
                    Ok(WaitStep::Wait) => cx.background_executor().timer(SESSION_POLL).await,
                    Ok(WaitStep::Dropped) | Err(_) => {
                        this.update(cx, |this, _| {
                            this.chat.launch_prompt_tasks.remove(&pane);
                        })
                        .ok();
                        return;
                    }
                    Ok(WaitStep::Failed(pending_ctx, kind)) => {
                        prompt::update_with_optional_window(&this, win, cx, |this, window, cx| {
                            this.restore_failed_launch_first_prompt(
                                &FailedLaunchPrompt {
                                    pane,
                                    key: pending_ctx.as_ref().map(|(k, _)| k),
                                    pending_id: pending_ctx.as_ref().map(|(_, pid)| *pid),
                                    provider_id: &provider_id,
                                    first: &first,
                                    kind: &kind,
                                },
                                window,
                                cx,
                            );
                        });
                        return;
                    }
                }
            };

            let remaining = timeout.saturating_sub(start.elapsed());
            let boot_result = {
                #[cfg(test)]
                let test_hook = test_ready_hook;
                #[cfg(not(test))]
                let _ = (test_ready_hook, test_send_present);
                #[cfg(test)]
                if let Some(hook) = test_hook {
                    cx.background_executor()
                        .spawn(async move { hook(new_sid) })
                        .await
                } else if let Some(target) = target {
                    cx.background_executor()
                        .spawn(async move {
                            super::handoff::wait_agent_ready(&target, new_sid, remaining)
                        })
                        .await
                } else if test_send_present {
                    Ok(())
                } else {
                    Err(super::handoff::FailKind::Transport(
                        "daemon not connected".to_owned(),
                    ))
                }
                #[cfg(not(test))]
                if let Some(target) = target {
                    cx.background_executor()
                        .spawn(async move {
                            super::handoff::wait_agent_ready(&target, new_sid, remaining)
                        })
                        .await
                } else {
                    Err(super::handoff::FailKind::Transport(
                        "daemon not connected".to_owned(),
                    ))
                }
            };

            let new_key = (host.clone(), new_sid);
            if let Err(kind) = boot_result {
                prompt::update_with_optional_window(&this, win, cx, |this, window, cx| {
                    this.restore_failed_launch_first_prompt(
                        &FailedLaunchPrompt {
                            pane,
                            key: Some(&new_key),
                            pending_id: Some(pending_id),
                            provider_id: &provider_id,
                            first: &first,
                            kind: &kind,
                        },
                        window,
                        cx,
                    );
                });
                return;
            }

            prompt::update_with_optional_window(&this, win, cx, |this, window, cx| {
                this.chat.launch_prompt_tasks.remove(&pane);
                if !this.layout.pane_exists(pane)
                    || this.layout.host(pane) != &host
                    || this.layout.session(pane) != Some(new_sid)
                {
                    this.remove_pending_prompt_by_id(&new_key, pending_id);
                    return;
                }
                #[cfg(test)]
                let transport_ready = this.chat.send_input.is_some()
                    || this.live.get(&pane).is_some_and(|l| {
                        l.pane.is_linked()
                            && l.pane.session() == Some(new_sid)
                            && !l.pane.is_closed()
                            && !l.pane.is_cold()
                            && !l.suspended
                    });
                #[cfg(not(test))]
                let transport_ready = this.live.get(&pane).is_some_and(|l| {
                    l.pane.is_linked()
                        && l.pane.session() == Some(new_sid)
                        && !l.pane.is_closed()
                        && !l.pane.is_cold()
                        && !l.suspended
                });
                if !transport_ready {
                    let kind =
                        super::handoff::FailKind::Transport("pane is not attached".to_owned());
                    this.restore_failed_launch_first_prompt(
                        &FailedLaunchPrompt {
                            pane,
                            key: Some(&new_key),
                            pending_id: Some(pending_id),
                            provider_id: &provider_id,
                            first: &first,
                            kind: &kind,
                        },
                        window,
                        cx,
                    );
                    return;
                }
                let agent_for_norm = this.chat_agent_id(&new_key, cx);
                let submitted_payload =
                    if first.attachments.is_empty() && first.side_prefix.is_none() {
                        catalog::normalize_local_slash_payload(
                            &agent_for_norm,
                            &first.submitted_payload,
                        )
                    } else {
                        first.submitted_payload.clone()
                    };
                let modes = this
                    .live
                    .get(&pane)
                    .map_or_else(Default::default, |live| live.pane.modes());
                let (origin_epoch, _origin_item, opens_terminal, mut local_slash) = this
                    .pending_prompt_meta(
                        &new_key,
                        &submitted_payload,
                        first.attachments.is_empty(),
                        cx,
                    );
                if first.side_prefix.is_some() {
                    local_slash = true;
                }
                let krill_app_core::security::PastePlan::Immediate(bytes) =
                    this.plan_terminal_paste(pane, submitted_payload.as_bytes(), modes, cx)
                else {
                    this.remove_pending_prompt_by_id(&new_key, pending_id);
                    this.restore_chat_draft_if_empty(
                        pane,
                        &new_key,
                        &first.display_text,
                        &first.attachments,
                        window,
                        cx,
                    );
                    this.chat.multiline_blocked.insert(new_key.clone());
                    cx.notify();
                    return;
                };
                this.chat
                    .pending_epochs
                    .insert((new_key.clone(), pending_id), origin_epoch);
                if let Some(list) = this.chat.lists.get_mut(&(pane, new_sid)) {
                    list.state.set_follow_mode(gpui::FollowMode::Tail);
                }
                this.dispatch_pending_chat_prompt(
                    PendingDispatch {
                        key: new_key,
                        pane,
                        session: new_sid,
                        pending_id,
                        submitted_payload,
                        bytes,
                        modes,
                        opens_terminal,
                        local_slash,
                        steer: false,
                    },
                    window,
                    cx,
                );
            });
        });
        self.chat.launch_prompt_tasks.insert(pane, task);
    }

    pub(super) fn filtered_model_choices(
        &self,
        key: &ChatKey,
        cx: &gpui::App,
    ) -> Vec<ComposerModelItem> {
        let agent = self.chat_agent_id(key, cx);
        let meta = self.chat.logs.get(key).map(|l| &l.meta);
        let (models, _) = composer::resolved_composer_choices(&agent, meta);
        let query = self
            .chat
            .composer_popover
            .get(key)
            .map(|p| {
                p.search_input.as_ref().map_or_else(
                    || p.query.trim().to_lowercase(),
                    |si| si.read(cx).value().trim().to_lowercase(),
                )
            })
            .unwrap_or_default();
        if query.is_empty() {
            return models;
        }
        models
            .into_iter()
            .filter(|item| {
                item.label.to_lowercase().contains(&query)
                    || item.id.to_lowercase().contains(&query)
            })
            .collect()
    }

    pub(super) fn step_chat_model_picker(
        &mut self,
        key: &ChatKey,
        delta: isize,
        cx: &gpui::App,
    ) -> bool {
        let len = if self.is_provider_picker_open(key) {
            self.available_chat_providers(&key.0, cx).len()
        } else if self.is_model_picker_open(key) {
            self.filtered_model_choices(key, cx).len()
        } else {
            return false;
        };
        if len == 0 {
            return false;
        }
        let Some(picker) = self.chat.composer_popover.get_mut(key) else {
            return false;
        };
        let cur = picker.selected_idx.min(len - 1);
        let next = if delta >= 0 {
            (cur + 1) % len
        } else if cur == 0 {
            len - 1
        } else {
            cur - 1
        };
        picker.selected_idx = next;
        picker.list_scroll.scroll_to_item(next);
        true
    }

    pub(super) fn accept_chat_model_picker(
        &mut self,
        key: &ChatKey,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.is_provider_picker_open(key) {
            let providers = self.available_chat_providers(&key.0, cx);
            if providers.is_empty() {
                return false;
            }
            let idx = self
                .chat
                .composer_popover
                .get(key)
                .map_or(0, |p| p.selected_idx.min(providers.len() - 1));
            let provider_id = providers[idx].0.clone();
            self.select_chat_provider(key, &provider_id, cx);
            return true;
        }
        if !self.is_model_picker_open(key) {
            return false;
        }
        let meta = self.chat.logs.get(key).map(|l| &l.meta);
        if !meta.is_some_and(|m| m.supported) {
            return false;
        }
        let models = self.filtered_model_choices(key, cx);
        if models.is_empty() {
            return false;
        }
        let idx = self
            .chat
            .composer_popover
            .get(key)
            .map_or(0, |p| p.selected_idx.min(models.len() - 1));
        let model_id = models[idx].id.clone();
        // Plan A Pillar 4: pressing Enter on a model applies optimistically and KEEPS POPOVER OPEN
        // so the user can adjust reasoning effort right below without reopening.
        self.select_chat_model(key, &model_id, cx);
        cx.notify();
        true
    }

    pub(super) fn chat_composer_apply_in_flight(&self, key: &ChatKey) -> bool {
        self.chat
            .composer_applies
            .get(key)
            .is_some_and(|a| a.in_flight.is_some())
    }

    pub(super) fn select_chat_model(
        &mut self,
        key: &ChatKey,
        model_id: &str,
        cx: &mut Context<Self>,
    ) {
        self.chat.quick_menu.remove(key);
        if self.workflow_call_for_key(key).is_none() {
            return;
        }
        let agent = self.chat_agent_id(key, cx);
        let (models, _) =
            composer::resolved_composer_choices(&agent, self.chat.logs.get(key).map(|l| &l.meta));
        let picked_item = models.iter().find(|item| item.id == model_id).cloned();
        let current_effort = self
            .chat
            .composer_applies
            .get(key)
            .and_then(|a| a.optimistic_effort.clone())
            .or_else(|| self.chat.logs.get(key).and_then(|l| l.meta.effort.clone()));
        let next_opt_effort = if let Some(item) = &picked_item {
            if item.efforts.is_empty() {
                if agent.eq_ignore_ascii_case("claude") {
                    current_effort
                } else {
                    None
                }
            } else {
                current_effort
                    .filter(|eff| item.efforts.contains(eff))
                    .or_else(|| item.default_effort.clone())
            }
        } else {
            current_effort
        };

        let apply = self.chat.composer_applies.entry(key.clone()).or_default();
        apply.optimistic_model = Some(model_id.to_owned());
        apply.optimistic_label = picked_item.as_ref().map(|item| item.label.clone());
        apply.optimistic_effort.clone_from(&next_opt_effort);
        if let Some(log) = self.chat.logs.get_mut(key) {
            log.meta.apply_error = None;
        }
        if apply.in_flight.is_some() {
            apply.queued_model = Some(model_id.to_owned());
            cx.notify();
            return;
        }
        self.dispatch_composer_model(key, model_id, next_opt_effort, cx);
    }

    pub(super) fn select_chat_effort(
        &mut self,
        key: &ChatKey,
        effort: &str,
        cx: &mut Context<Self>,
    ) {
        // Plan A Pillars 3 & 4: clicking an effort closes popover immediately and queues behind
        // any in-flight `set_model` (e.g. Claude sequential apply).
        self.chat.quick_menu.remove(key);
        self.chat.composer_popover.remove(key);
        if self.workflow_call_for_key(key).is_none() {
            return;
        }
        let apply = self.chat.composer_applies.entry(key.clone()).or_default();
        apply.optimistic_effort = Some(effort.to_owned());
        if let Some(log) = self.chat.logs.get_mut(key) {
            log.meta.apply_error = None;
        }
        if apply.in_flight.is_some() {
            apply.queued_effort = Some(effort.to_owned());
            cx.notify();
            return;
        }
        self.dispatch_composer_effort(key, effort, false, cx);
    }

    fn dispatch_composer_model(
        &mut self,
        key: &ChatKey,
        model_id: &str,
        compatible_effort: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(call) = self.workflow_call_for_key(key) else {
            return;
        };
        let agent = self.chat_agent_id(key, cx);
        let is_claude = agent.eq_ignore_ascii_case("claude");
        // Plan A Pillar 5: Claude ALWAYS sends `effort: None` to `set_model` (claude.rs rejects
        // combined model+effort); Codex/Agy send compatible effort natively in one RPC.
        let rpc_effort = if is_claude { None } else { compatible_effort };
        let snapshot = {
            let log = self.chat.logs.entry(key.clone()).or_default();
            log.meta.pending = true;
            log.meta.apply_error = None;
            log.meta.restart_required = false;
            log.meta.requested_model = None;
            ComposerRollbackSnapshot {
                model: log.meta.model.clone(),
                model_label: log.meta.model_label.clone(),
                current_model_id: log.meta.current_model_id.clone(),
                effort: log.meta.effort.clone(),
                model_queued: log.meta.model_queued,
            }
        };
        self.chat.composer_poll_tasks.remove(key);
        self.bump_composer_poll_gen(key);
        self.chat.composer_models_in_flight.remove(key);
        let apply = self.chat.composer_applies.entry(key.clone()).or_default();
        apply.generation = apply.generation.wrapping_add(1);
        let generation = apply.generation;
        apply.in_flight = Some(ComposerApplyOp::Model);
        apply.rollback = Some(snapshot);

        let task_key = key.clone();
        let session = key.1.0;
        let req_json = serde_json::json!({
            "action": "set_model",
            "session": session,
            "model": model_id,
            "effort": rpc_effort,
        })
        .to_string();
        let task = cx.spawn(async move |this, cx| {
            let reply = cx
                .background_executor()
                .spawn(async move { call(&req_json) })
                .await;
            this.update(cx, |this, cx| {
                this.finish_composer_apply(&task_key, generation, reply, cx);
            })
            .ok();
        });
        if let Some(apply) = self.chat.composer_applies.get_mut(key) {
            apply.task = Some(task);
        }
        cx.notify();
    }

    fn dispatch_composer_effort(
        &mut self,
        key: &ChatKey,
        effort: &str,
        delay_for_guard: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(call) = self.workflow_call_for_key(key) else {
            return;
        };
        let snapshot = {
            let log = self.chat.logs.entry(key.clone()).or_default();
            log.meta.pending = true;
            log.meta.apply_error = None;
            log.meta.restart_required = false;
            log.meta.requested_model = None;
            ComposerRollbackSnapshot {
                model: log.meta.model.clone(),
                model_label: log.meta.model_label.clone(),
                current_model_id: log.meta.current_model_id.clone(),
                effort: log.meta.effort.clone(),
                model_queued: log.meta.model_queued,
            }
        };
        self.chat.composer_poll_tasks.remove(key);
        self.bump_composer_poll_gen(key);
        self.chat.composer_models_in_flight.remove(key);
        let apply = self.chat.composer_applies.entry(key.clone()).or_default();
        apply.generation = apply.generation.wrapping_add(1);
        let generation = apply.generation;
        apply.in_flight = Some(ComposerApplyOp::Effort);
        apply.rollback = Some(snapshot);

        let task_key = key.clone();
        let session = key.1.0;
        let req_json = serde_json::json!({
            "action": "set_effort",
            "session": session,
            "effort": effort,
        })
        .to_string();
        let task = cx.spawn(async move |this, cx| {
            #[cfg(not(test))]
            if delay_for_guard {
                // Empirical Plan A safety pause so even older/unpatched daemons clear
                // `input.rs:265`'s 250ms `last_input_ns` guard cleanly after `set_model`.
                cx.background_executor()
                    .timer(Duration::from_millis(350))
                    .await;
            }
            #[cfg(test)]
            let _ = delay_for_guard;
            let reply = cx
                .background_executor()
                .spawn(async move { call(&req_json) })
                .await;
            this.update(cx, |this, cx| {
                this.finish_composer_apply(&task_key, generation, reply, cx);
            })
            .ok();
        });
        if let Some(apply) = self.chat.composer_applies.get_mut(key) {
            apply.task = Some(task);
        }
        cx.notify();
    }

    fn finish_composer_apply(
        &mut self,
        key: &ChatKey,
        generation: u64,
        reply: std::io::Result<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(current_gen) = self.chat.composer_applies.get(key).map(|a| a.generation) else {
            return;
        };
        if current_gen != generation {
            return;
        }
        self.bump_composer_poll_gen(key);
        let finished_op = self
            .chat
            .composer_applies
            .get(key)
            .and_then(|a| a.in_flight);
        let applied = {
            let log = self.chat.logs.entry(key.clone()).or_default();
            match reply {
                Ok(raw) => apply_composer_set_json(&raw, &mut log.meta),
                Err(err) => {
                    log.meta.apply_error = Some(err.to_string());
                    log.meta.restart_required = false;
                    log.meta.requested_model = None;
                    false
                }
            }
        };
        if applied {
            let next_model = self
                .chat
                .composer_applies
                .get_mut(key)
                .and_then(|a| a.queued_model.take());
            if let Some(model_id) = next_model {
                let agent = self.chat_agent_id(key, cx);
                let is_claude = agent.eq_ignore_ascii_case("claude");
                let combined_effort = if is_claude {
                    None
                } else {
                    self.chat
                        .composer_applies
                        .get_mut(key)
                        .and_then(|a| a.queued_effort.take())
                        .or_else(|| {
                            self.chat
                                .composer_applies
                                .get(key)
                                .and_then(|a| a.optimistic_effort.clone())
                        })
                };
                self.dispatch_composer_model(key, &model_id, combined_effort, cx);
                return;
            }
            let next_effort = self
                .chat
                .composer_applies
                .get_mut(key)
                .and_then(|a| a.queued_effort.take());
            if let Some(effort) = next_effort {
                let after_model = finished_op == Some(ComposerApplyOp::Model);
                self.dispatch_composer_effort(key, &effort, after_model, cx);
                return;
            }
            if let Some(apply) = self.chat.composer_applies.get_mut(key) {
                apply.in_flight = None;
                apply.optimistic_model = None;
                apply.optimistic_label = None;
                apply.optimistic_effort = None;
                apply.rollback = None;
                apply.task = None;
            }
            if let Some(log) = self.chat.logs.get_mut(key) {
                log.meta.pending = false;
            }
            if self.bound_bot_id_for_chat(key, cx).is_some() {
                self.refresh_bot_chat_state(key, cx);
                self.bot_ui.panel.stale = true;
                self.refresh_bots_for_host(&key.0, true, cx);
            }
            self.flush_queued_chat_prompt_if_ready(key, cx);
            cx.notify();
        } else {
            let rollback = self.chat.composer_applies.get_mut(key).and_then(|a| {
                a.in_flight = None;
                a.optimistic_model = None;
                a.optimistic_label = None;
                a.optimistic_effort = None;
                a.queued_model = None;
                a.queued_effort = None;
                a.task = None;
                a.rollback.take()
            });
            if let Some(log) = self.chat.logs.get_mut(key) {
                log.meta.pending = false;
                if let Some(snap) = rollback {
                    log.meta.model = snap.model;
                    log.meta.model_label = snap.model_label;
                    log.meta.current_model_id = snap.current_model_id;
                    log.meta.effort = snap.effort;
                    log.meta.model_queued = snap.model_queued;
                }
            }
            self.flush_queued_chat_prompt_if_ready(key, cx);
            cx.notify();
        }
    }

    fn send_to_chat_pane(
        &mut self,
        pane: super::PaneId,
        session: SessionId,
        bytes: &[u8],
        cx: &mut Context<Self>,
    ) -> bool {
        if self
            .chat
            .prompt_tasks
            .contains_key(&(self.layout.host(pane).clone(), session))
        {
            return false;
        }
        self.send_chat_prompt_input(pane, session, bytes, cx)
    }

    fn send_chat_prompt_input(
        &mut self,
        pane: super::PaneId,
        session: SessionId,
        bytes: &[u8],
        cx: &mut Context<Self>,
    ) -> bool {
        // Pane::input also returns None when disconnected: preflight the exact
        // pane before interpreting its queue result. This is not an agent ACK.
        if self.paste_queue.has_pending_for(pane)
            || self.layout.file(pane).is_some()
            || self.layout.session(pane) != Some(session)
            || self.live.get(&pane).is_none_or(|live| {
                live.target.as_ref().is_none_or(|target| {
                    target.host() != self.layout.host(pane) || !target.is_current()
                }) || live.pane.session() != Some(session)
                    || !live.pane.is_linked()
                    || live.pane.is_closed()
                    || live.pane.is_cold()
                    || live.pane.account_switching()
                    || live.suspended
            })
        {
            return false;
        }
        #[cfg(test)]
        if let Some(send) = self.chat.send_input.as_mut() {
            return send(bytes.to_vec());
        }
        let Some(live) = self.live.get_mut(&pane) else {
            return false;
        };
        live.clear_selection();
        live.echo.key_sent(std::time::Instant::now());
        let notice = live.pane.input(bytes, super::Now::get());
        self.show(notice.as_ref(), cx);
        cx.notify();
        notice.is_none()
    }

    pub(super) fn ensure_chat_input(
        &mut self,
        key: ChatKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Entity<TextareaState> {
        let stopping = self.is_chat_stop_cooldown(&key, cx);
        let placeholder = if self.chat.side_chat_mode.contains_key(&key) {
            ctext::SIDE_CHAT_PLACEHOLDER.get()
        } else if self.chat.reply_targets.contains_key(&key) {
            krill_bots_ui::bots::i18n::CHAT_REPLY_PLACEHOLDER.get()
        } else if stopping {
            ctext::SEND_AFTER_STOP.get()
        } else {
            ctext::PROMPT_PLACEHOLDER.get()
        };
        if let Some((input, _)) = self.chat.inputs.get(&key) {
            let input = input.clone();
            if input.read(cx).presentation().placeholder().as_ref() != placeholder {
                input.update(cx, |state, cx| {
                    state.set_placeholder(placeholder, window, cx);
                });
            }
            return input;
        }
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 8)
                .submit_on_enter(true)
                .placeholder(placeholder)
        });
        let input_id = input.entity_id();
        let sub = cx.subscribe_in(
            &input,
            window,
            move |this, state, ev: &InputEvent, window, cx| {
                let Some(focus_key) = this
                    .chat
                    .inputs
                    .iter()
                    .find_map(|(k, (ent, _))| (ent.entity_id() == input_id).then(|| k.clone()))
                else {
                    return;
                };
                match ev {
                    InputEvent::Focus => {
                        this.chat.queued_focused.remove(&focus_key);
                        // Plan A Pillar 4 close trigger #4: focusing the composer closes open model/effort popovers.
                        this.chat.composer_popover.remove(&focus_key);
                        if let Some(pane) = this.chat_pane(&focus_key)
                            && this.layout.focused() != Some(pane)
                        {
                            this.change(false, cx, |l| l.focus(pane));
                            this.files.refocus = false;
                        } else {
                            cx.notify();
                        }
                    }
                    InputEvent::Change => {
                        let mut visual_changed = false;
                        visual_changed |= this.chat.prompt_review.remove(&focus_key);
                        visual_changed |= this.chat.prompt_failed.remove(&focus_key);
                        visual_changed |=
                            this.chat.prompt_error_messages.remove(&focus_key).is_some();
                        visual_changed |= this.chat.multiline_blocked.remove(&focus_key);
                        this.chat.history_cursor.remove(&focus_key);
                        this.chat.history_saved_draft.remove(&focus_key);
                        let (raw_non_empty, trimmed_non_empty) = {
                            let val = state.read(cx).value();
                            (!val.is_empty(), !val.trim().is_empty())
                        };
                        let prev_non_empty = this
                            .chat
                            .composer_non_empty
                            .insert(focus_key.clone(), (raw_non_empty, trimmed_non_empty))
                            .unwrap_or((false, false));
                        visual_changed |= prev_non_empty != (raw_non_empty, trimmed_non_empty);
                        // CHAT-27: if the user clears an abandoned queued edit, release `editing_queued`
                        // and any saved draft so `/btw` side-chat pill works again and a stale draft
                        // cannot overwrite the composer on a later submit.
                        if !trimmed_non_empty
                            && this.chat.editing_queued.contains(&focus_key)
                            && this
                                .chat
                                .draft_attachments
                                .get(&focus_key)
                                .is_none_or(Vec::is_empty)
                        {
                            this.chat.editing_queued.remove(&focus_key);
                            this.chat.editing_queued_pos.remove(&focus_key);
                            this.chat.editing_queued_saved_draft.remove(&focus_key);
                            visual_changed = true;
                        }
                        let prev_side_chat = this.chat.side_chat_mode.get(&focus_key).cloned();
                        let prev_ac = this.chat.autocomplete.get(&focus_key).map(|ac| {
                            (ac.trigger.clone(), ac.loading, ac.items.len(), ac.selected)
                        });
                        this.sync_side_chat_pill(&focus_key, window, cx);
                        this.sync_chat_autocomplete(&focus_key, window, cx);
                        if this.chat.side_chat_mode.get(&focus_key) != prev_side_chat.as_ref() {
                            visual_changed = true;
                        }
                        let next_ac = this.chat.autocomplete.get(&focus_key).map(|ac| {
                            (ac.trigger.clone(), ac.loading, ac.items.len(), ac.selected)
                        });
                        if next_ac != prev_ac {
                            visual_changed = true;
                        }
                        if visual_changed {
                            cx.notify();
                        }
                    }
                    InputEvent::Blur => {
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => {}
                }
            },
        );
        let active =
            self.layout.focused().and_then(|pane| self.chat_key(pane)) == Some(key.clone());
        self.chat.inputs.insert(key, (input.clone(), sub));
        if active {
            input.update(cx, |state, cx| state.focus(window, cx));
        }
        input
    }

    pub(super) fn sync_side_chat_pill(
        &mut self,
        key: &ChatKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((input, _)) = self.chat.inputs.get(key) else {
            return;
        };
        let input = input.clone();
        if Self::chat_input_is_composing(&input, window, cx) {
            return;
        }
        let agent_id = self.chat_agent_id(key, cx);
        let supported =
            side_chat::supports_side_chat(&agent_id, self.chat.editing_queued.contains(key));
        if !supported {
            self.chat.side_chat_had_text.remove(key);
            if let Some(prefix) = self.chat.side_chat_mode.remove(key) {
                let current = input.read(cx).value().to_string();
                let restored = prefix.compose(&current);
                input.update(cx, |state, cx| {
                    state.set_placeholder(ctext::PROMPT_PLACEHOLDER.get(), window, cx);
                    state.set_value(restored, window, cx);
                });
            }
            return;
        }
        let value = input.read(cx).value().to_string();
        if self.chat.side_chat_mode.contains_key(key) {
            if !value.is_empty() {
                self.chat.side_chat_had_text.insert(key.clone());
            } else if self.chat.side_chat_had_text.remove(key) {
                // A-03: Once the user clears a non-empty side-chat draft back to empty,
                // automatically exit `side_chat_mode` so the pill never stays stranded.
                self.chat.side_chat_mode.remove(key);
                input.update(cx, |state, cx| {
                    state.set_placeholder(ctext::PROMPT_PLACEHOLDER.get(), window, cx);
                });
                cx.notify();
            }
            return;
        }
        if let Some(parsed) = side_chat::parse_leading_side_chat_command(&value) {
            let prefix = parsed.prefix;
            let rest = parsed.rest.to_owned();
            self.chat.side_chat_mode.insert(key.clone(), prefix);
            if rest.is_empty() {
                self.chat.side_chat_had_text.remove(key);
            } else {
                self.chat.side_chat_had_text.insert(key.clone());
            }
            if let Some(ac) = self.chat.autocomplete.get_mut(key) {
                ac.close();
                ac.dismissed = None;
            }
            input.update(cx, |state, cx| {
                state.set_placeholder(ctext::SIDE_CHAT_PLACEHOLDER.get(), window, cx);
                state.set_value(rest, window, cx);
            });
        }
    }

    pub(super) fn dismiss_side_chat_pill(
        &mut self,
        key: &ChatKey,
        restore_command: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.chat.side_chat_had_text.remove(key);
        let Some(prefix) = self.chat.side_chat_mode.remove(key) else {
            return;
        };
        if let Some((input, _)) = self.chat.inputs.get(key) {
            let input = input.clone();
            let next_val = if restore_command {
                let current = input.read(cx).value().to_string();
                if current.is_empty() {
                    prefix.command.clone()
                } else {
                    format!("{}{current}", prefix.command)
                }
            } else {
                input.read(cx).value().to_string()
            };
            input.update(cx, |state, cx| {
                state.set_placeholder(ctext::PROMPT_PLACEHOLDER.get(), window, cx);
                if restore_command {
                    state.set_value(next_val, window, cx);
                    let col = u32::try_from(prefix.command.len()).unwrap_or(0);
                    state.set_cursor_position(
                        gpui_component::input::Position::new(0, col),
                        window,
                        cx,
                    );
                } else {
                    state.focus(window, cx);
                }
            });
        }
        cx.notify();
    }

    pub(super) fn side_chat_backspace(
        &mut self,
        key: &ChatKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.chat.side_chat_mode.contains_key(key) {
            return false;
        }
        let Some((input, _)) = self.chat.inputs.get(key) else {
            return false;
        };
        let (cursor, has_selection) = {
            let state = input.read(cx);
            (state.cursor(), !state.selected_range().is_empty())
        };
        if cursor != 0 || has_selection {
            return false;
        }
        self.dismiss_side_chat_pill(key, true, window, cx);
        true
    }

    pub(super) fn chat_model_search_is_focused(
        &self,
        key: &ChatKey,
        window: &Window,
        cx: &gpui::App,
    ) -> bool {
        use gpui::Focusable as _;
        self.chat
            .composer_popover
            .get(key)
            .and_then(|p| p.search_input.as_ref())
            .is_some_and(|si| si.read(cx).focus_handle(cx).is_focused(window))
    }

    pub(super) fn chat_model_search_is_composing(
        &self,
        key: &ChatKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.chat
            .composer_popover
            .get(key)
            .and_then(|p| p.search_input.as_ref())
            .cloned()
            .is_some_and(|si| krill_app_core::jump::entity_input_is_composing(&si, window, cx))
    }

    pub(super) fn chat_pane_has_focus(
        &self,
        pane: PaneId,
        window: &Window,
        cx: &gpui::App,
    ) -> bool {
        use gpui::Focusable as _;
        let Some(key) = self.chat_key(pane) else {
            return false;
        };
        if self
            .chat
            .inputs
            .get(&key)
            .is_some_and(|(input, _)| input.read(cx).focus_handle(cx).is_focused(window))
        {
            return true;
        }
        if self.chat_model_search_is_focused(&key, window, cx) {
            return true;
        }
        self.chat
            .question_other_inputs
            .iter()
            .any(|((k, _), input)| k == &key && input.read(cx).focus_handle(cx).is_focused(window))
    }

    pub(super) fn chat_focus_blocked(&self, window: &Window, cx: &gpui::App) -> bool {
        self.page_open()
            || self.has_workspace_focus_blocker()
            || self.has_side_panel_focus(window, cx)
            || self.bot_ui.search.is_some()
    }

    pub(super) fn flush_chat_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.chat_focus_blocked(window, cx) {
            return;
        }
        let Some(focused) = self.layout.focused() else {
            return;
        };
        let Some(pane_key) = self.chat_key(focused) else {
            return;
        };
        match &self.chat.focus_pending {
            Some(ChatFocus::Terminal(id)) if *id == pane_key => {
                self.chat.focus_pending = None;
                window.focus(&self.focus, cx);
            }
            Some(ChatFocus::Composer(id))
                if *id == pane_key && self.is_pane_chat_view(focused, cx) =>
            {
                let key = id.clone();
                self.chat.focus_pending = None;
                let input = self.ensure_chat_input(key, window, cx);
                input.update(cx, |state, cx| state.focus(window, cx));
            }
            _ => {}
        }
    }

    pub(super) fn ensure_question_other_input(
        &mut self,
        key: &ChatKey,
        answer_key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Entity<gpui_component::input::InputState> {
        let map_key = (key.clone(), answer_key.to_owned());
        if let Some(existing) = self.chat.question_other_inputs.get(&map_key) {
            let existing = existing.clone();
            krill_app_core::i18n::sync_input_placeholder(
                &existing,
                ctext::OTHER_OPTION_PLACEHOLDER.get(),
                window,
                cx,
            );
            return existing;
        }
        let state = cx.new(|cx| {
            gpui_component::input::InputState::new(window, cx)
                .placeholder(ctext::OTHER_OPTION_PLACEHOLDER.get())
        });
        let sub = cx.subscribe(
            &state,
            |_, _, ev: &gpui_component::input::InputEvent, cx| {
                if matches!(
                    ev,
                    gpui_component::input::InputEvent::Change
                        | gpui_component::input::InputEvent::Focus
                        | gpui_component::input::InputEvent::Blur
                ) {
                    cx.notify();
                }
            },
        );
        self.chat
            .question_other_inputs
            .insert(map_key.clone(), state.clone());
        self.chat.question_other_subs.insert(map_key, sub);
        state
    }

    pub(super) fn ensure_structured_prompt_input(
        &mut self,
        key: &ChatKey,
        request_id: &str,
        has_options: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Entity<gpui_component::input::InputState> {
        let placeholder = if has_options {
            ctext::STRUCTURED_PROMPT_CUSTOM_PLACEHOLDER.get()
        } else {
            ctext::STRUCTURED_PROMPT_ANSWER_PLACEHOLDER.get()
        };
        let map_key = (key.clone(), request_id.to_owned());
        if let Some(existing) = self.chat.bot_structured_prompt_inputs.get(&map_key) {
            let existing = existing.clone();
            krill_app_core::i18n::sync_input_placeholder(&existing, placeholder, window, cx);
            return existing;
        }
        let state = cx
            .new(|cx| gpui_component::input::InputState::new(window, cx).placeholder(placeholder));
        let sub = cx.subscribe(
            &state,
            |_, _, ev: &gpui_component::input::InputEvent, cx| {
                if matches!(
                    ev,
                    gpui_component::input::InputEvent::Change
                        | gpui_component::input::InputEvent::Focus
                        | gpui_component::input::InputEvent::Blur
                ) {
                    cx.notify();
                }
            },
        );
        self.chat
            .bot_structured_prompt_inputs
            .insert(map_key.clone(), state.clone());
        self.chat
            .bot_structured_prompt_input_subs
            .insert(map_key, sub);
        state
    }

    pub(super) fn mark_chat_read(&mut self, key: &ChatKey) {
        if let Some(log) = self.chat.logs.get_mut(key)
            && log.unread_from.take().is_some()
        {
            log.cached_feed = None;
            log.revision = log.revision.wrapping_add(1);
        }
    }

    #[cfg(all(test, unix))]
    pub(super) fn steer_chat_prompt(
        &mut self,
        key: &ChatKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.submit_chat_prompt_with_mode(key, ChatSubmitMode::Steer, false, window, cx);
    }

    pub(super) fn steer_chat_prompt_from_click(
        &mut self,
        key: &ChatKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.submit_chat_prompt_with_mode(key, ChatSubmitMode::Steer, true, window, cx);
    }

    pub(super) fn submit_chat_prompt(
        &mut self,
        key: &ChatKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.submit_chat_prompt_with_mode(key, ChatSubmitMode::Auto, false, window, cx);
    }

    pub(super) fn submit_chat_prompt_from_click(
        &mut self,
        key: &ChatKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.submit_chat_prompt_with_mode(key, ChatSubmitMode::Auto, true, window, cx);
    }

    pub(super) fn queue_chat_prompt_from_click(
        &mut self,
        key: &ChatKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.submit_chat_prompt_with_mode(key, ChatSubmitMode::Queue, true, window, cx);
    }

    fn chat_drop_policy(&self, key: &ChatKey, cx: &gpui::App) -> krill_term::paste::DropPolicy {
        if let Some(pane) = self.chat_pane(key) {
            return self.drop_policy_for(pane, cx);
        }
        let windows = !key.0.is_remote() && cfg!(windows);
        krill_term::paste::DropPolicy {
            shell: if windows {
                krill_term::paste::ShellFamily::WindowsUnknown
            } else {
                krill_term::paste::ShellFamily::Posix
            },
            image_attachments: false,
            windows_images: windows,
        }
    }

    pub(super) fn submit_alternate_chat_prompt(
        &mut self,
        key: &ChatKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mode = if self.chat_bot(key).is_some()
            && !krill_app_core::settings::bot_queue_follow_ups(cx)
        {
            ChatSubmitMode::Queue
        } else {
            ChatSubmitMode::Steer
        };
        self.submit_chat_prompt_with_mode(key, mode, true, window, cx);
    }

    fn submit_chat_prompt_with_mode(
        &mut self,
        key: &ChatKey,
        mode: ChatSubmitMode,
        unmark_ime: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Orca parity: busy bot chats default to Steer ("Pick up at the next step") unless
        // `bot_queue_follow_ups` is enabled (Queue = "Wait until done").
        let is_bot_chat = self.chat_bot(key).is_some();
        let mode = if mode == ChatSubmitMode::Auto
            && is_bot_chat
            && !krill_app_core::settings::bot_queue_follow_ups(cx)
            && self.effective_chat_agent_state(key, cx) == krill_proto::control::AgentState::Working
            && self
                .chat
                .draft_attachments
                .get(key)
                .is_none_or(Vec::is_empty)
            && !self.chat.prompt_review.contains(key)
            && !self.chat_composer_apply_in_flight(key)
            && self
                .chat_pane(key)
                .is_none_or(|pane| !self.paste_queue.has_pending_for(pane))
            && self.chat.inputs.get(key).is_some_and(|(input, _)| {
                let text = input.read(cx).value();
                !text.trim().is_empty() && !catalog::clears_bot_chat(&text)
            }) {
            ChatSubmitMode::Steer
        } else {
            mode
        };
        let steer = mode == ChatSubmitMode::Steer;
        // CHAT-16: Clicking Send / Queue / Steer commits active Korean IME text before submitting.
        if unmark_ime && let Some((input, _)) = self.chat.inputs.get(key) {
            let input = input.clone();
            input.update(cx, |state, cx| {
                gpui::EntityInputHandler::unmark_text(state, window, cx);
            });
        }
        // Orca `#47815`: submitting `/resume <query>` opens immediate in-chat session search
        // even if the current turn is running.
        if let Some((input, _)) = self.chat.inputs.get(key) {
            let input = input.clone();
            if !Self::chat_input_is_composing(&input, window, cx) {
                let raw = input.read(cx).value().to_string();
                if let Some(query) = raw
                    .trim()
                    .strip_prefix("/resume")
                    .map(str::trim)
                    .filter(|q| !q.is_empty())
                {
                    self.chat.side_chat_mode.remove(key);
                    self.chat.editing_queued.remove(key);
                    self.chat.editing_queued_pos.remove(key);
                    self.chat.editing_queued_saved_draft.remove(key);
                    self.chat
                        .resume_search
                        .insert(key.clone(), query.to_owned());
                    input.update(cx, |state, cx| {
                        state.set_placeholder(ctext::PROMPT_PLACEHOLDER.get(), window, cx);
                        state.set_value(String::new(), window, cx);
                    });
                    if let Some(ac) = self.chat.autocomplete.get_mut(key) {
                        ac.close();
                        ac.dismissed = None;
                    }
                    cx.notify();
                    return;
                }
            }
        }
        let agent_state = self.effective_chat_agent_state(key, cx);
        // CHAT-8 / CHAT-3: Never clear/drop the draft when the bot is paused, the session has
        // exited, or the session is still starting/linking. Paused and exited bot chats already
        // render dedicated top banners with Resume CTAs; avoid popping a top-right toast that
        // slides over those banner buttons.
        if self.chat_submit_blocked_reason(key, cx).is_some() {
            return;
        }
        if self
            .chat_pane(key)
            .is_some_and(|pane| self.chat.launch_prompt_tasks.contains_key(&pane))
        {
            return;
        }
        if self.is_chat_without_agent(key, cx) {
            let Some((provider_id, _)) = self.resolved_selected_chat_provider(key, cx) else {
                return;
            };
            let Some(pane) = self.chat_pane(key) else {
                return;
            };
            let Some((input, _)) = self.chat.inputs.get(key) else {
                return;
            };
            let input = input.clone();
            if Self::chat_input_is_composing(&input, window, cx) {
                return;
            }
            let (raw_text, tokens) = {
                let state = input.read(cx);
                (state.value().to_string(), state.tokens().to_vec())
            };
            let attachments = self
                .chat
                .draft_attachments
                .get(key)
                .cloned()
                .unwrap_or_default();
            let drop_policy = self.chat_drop_policy(key, cx);
            let Some(base_payload) = build_chat_payload_with_tokens_for_policy(
                &raw_text,
                &tokens,
                &attachments,
                drop_policy,
            ) else {
                return;
            };
            let base_display = strip_image_token_spans(&raw_text, &tokens);
            let side_prefix = self.chat.side_chat_mode.get(key).cloned();
            if side_prefix.is_some() && base_display.trim().is_empty() {
                return;
            }
            let reply_target = if base_display.trim_start().starts_with('/') {
                None
            } else {
                self.chat.reply_targets.get(key).cloned()
            };
            if reply_target.is_some() && base_display.trim().is_empty() {
                return;
            }
            let (base_display, base_payload) = match &reply_target {
                Some(reply) => (reply.compose(&base_display), reply.compose(&base_payload)),
                None => (base_display, base_payload),
            };
            let (display_text, submitted_payload) = match &side_prefix {
                Some(prefix) => (prefix.compose(&base_display), prefix.compose(&base_payload)),
                None => (base_display, base_payload),
            };
            self.chat.multiline_blocked.remove(key);
            self.chat.side_chat_mode.remove(key);
            self.chat.side_chat_had_text.remove(key);
            if reply_target.is_some() {
                self.chat.reply_targets.remove(key);
            }
            self.chat.editing_queued.remove(key);
            self.chat.editing_queued_pos.remove(key);
            self.chat.editing_queued_saved_draft.remove(key);
            self.chat.draft_attachments.remove(key);
            self.chat.image_tokens.remove(key);
            input.update(cx, |state, cx| {
                state.set_placeholder(ctext::PROMPT_PLACEHOLDER.get(), window, cx);
                state.set_value(String::new(), window, cx);
            });
            if let Some(ac) = self.chat.autocomplete.get_mut(key) {
                ac.close();
                ac.dismissed = None;
            }
            self.launch_chat_provider_in_pane(
                pane,
                &provider_id,
                Some(ChatFirstPrompt {
                    display_text,
                    submitted_payload,
                    attachments,
                    side_prefix,
                }),
                Some(window.window_handle()),
                cx,
            );
            return;
        }
        let working = agent_state == krill_proto::control::AgentState::Working;
        let has_pending_paste = self
            .chat_pane(key)
            .is_some_and(|pane| self.paste_queue.has_pending_for(pane));
        let in_flight_delivery = !has_pending_paste
            && !self.chat.prompt_review.contains(key)
            && self.chat.prompt_tasks.contains_key(key);
        let composer_apply_in_flight =
            !self.chat.prompt_review.contains(key) && self.chat_composer_apply_in_flight(key);
        // A direct Home takes a message at any time, but a clear would end its turn.
        let clears = |(input, _): &(gpui::Entity<TextareaState>, _)| {
            catalog::clears_bot_chat(&input.read(cx).value())
        };
        let waits_for_turn = working
            && (!self.is_direct_bot_home(key) || self.chat.inputs.get(key).is_some_and(clears));
        let queue_for_working_or_delivery = (waits_for_turn || in_flight_delivery)
            && matches!(mode, ChatSubmitMode::Auto | ChatSubmitMode::Queue);
        'queue_prompt: {
            if has_pending_paste || !(queue_for_working_or_delivery || composer_apply_in_flight) {
                break 'queue_prompt;
            }
            let Some((input, _)) = self.chat.inputs.get(key) else {
                return;
            };
            let input = input.clone();
            if Self::chat_input_is_composing(&input, window, cx) {
                return;
            }
            let (raw_text, tokens) = {
                let state = input.read(cx);
                (state.value().to_string(), state.tokens().to_vec())
            };
            let attachments = self
                .chat
                .draft_attachments
                .get(key)
                .cloned()
                .unwrap_or_default();
            let drop_policy = self.chat_drop_policy(key, cx);
            let Some(base_payload) = build_chat_payload_with_tokens_for_policy(
                &raw_text,
                &tokens,
                &attachments,
                drop_policy,
            ) else {
                return;
            };
            let base_display = strip_image_token_spans(&raw_text, &tokens);
            let side_prefix = self.chat.side_chat_mode.get(key).cloned();
            if side_prefix.is_some() && base_display.trim().is_empty() {
                return;
            }
            // When serializing behind an in-flight model/effort apply while otherwise idle,
            // let `/clear` and bare `/model` fall through to their immediate handlers below.
            if !queue_for_working_or_delivery && attachments.is_empty() && side_prefix.is_none() {
                let agent_for_norm = self.chat_agent_id(key, cx);
                if catalog::is_clear_slash_command_for_agent(&agent_for_norm, &base_payload)
                    || (base_payload.trim().eq_ignore_ascii_case("/model")
                        && self.chat.logs.get(key).is_some_and(|l| l.meta.supported))
                {
                    break 'queue_prompt;
                }
            }
            // S-06: Enforce the A-03 `/btw` / `/side` bot guard BEFORE queueing during
            // `Working` or in-flight delivery so side-chat commands never enter `queued_prompts`
            // and get flushed into `SendBotChatPrompt`.
            let typed_side_chat = side_chat::parse_leading_side_chat_command(&base_display);
            if (side_prefix.is_some() || typed_side_chat.is_some()) && self.chat_bot(key).is_some()
            {
                self.chat.side_chat_mode.remove(key);
                self.chat.side_chat_had_text.remove(key);
                let preserved =
                    typed_side_chat.map_or_else(|| base_display.clone(), |p| p.rest.to_owned());
                input.update(cx, |state, cx| {
                    state.set_placeholder(ctext::PROMPT_PLACEHOLDER.get(), window, cx);
                    state.set_value(preserved, window, cx);
                });
                self.notice = Some(ctext::SIDE_CHAT_UNSUPPORTED_NOTICE.get().to_owned());
                cx.notify();
                return;
            }
            let reply_target = if base_display.trim_start().starts_with('/') {
                None
            } else {
                self.chat.reply_targets.get(key).cloned()
            };
            if reply_target.is_some() && base_display.trim().is_empty() {
                return;
            }
            let side_prefix = self.chat.side_chat_mode.remove(key);
            if reply_target.is_some() {
                self.chat.reply_targets.remove(key);
            }
            let (base_display, base_payload) = match &reply_target {
                Some(reply) => (reply.compose(&base_display), reply.compose(&base_payload)),
                None => (base_display, base_payload),
            };
            let (display_text, submitted_payload) = match side_prefix {
                Some(prefix) => (prefix.compose(&base_display), prefix.compose(&base_payload)),
                None => (base_display, base_payload),
            };
            self.chat.editing_queued.remove(key);
            let insert_pos = self.chat.editing_queued_pos.remove(key);
            let saved_draft = self.chat.editing_queued_saved_draft.remove(key);
            self.cancel_auto_continue(key, cx);
            self.mark_auto_continue_resolved_by_user(key, cx);
            self.record_chat_prompt_history(key, &display_text);
            self.notify_voice_sent(
                &super::voice::VoiceComposerTarget::Chat(key.clone()),
                &display_text,
                cx,
            );
            self.chat.draft_attachments.remove(key);
            self.chat.image_tokens.remove(key);
            if let Some((restored_text, restored_atts)) = saved_draft {
                if !restored_atts.is_empty() {
                    self.chat
                        .draft_attachments
                        .insert(key.clone(), restored_atts);
                }
                input.update(cx, |state, cx| {
                    state.set_placeholder(ctext::PROMPT_PLACEHOLDER.get(), window, cx);
                    state.set_value(restored_text, window, cx);
                });
                self.sync_chat_image_tokens(key, &input, window, cx);
            } else {
                input.update(cx, |state, cx| {
                    state.set_placeholder(ctext::PROMPT_PLACEHOLDER.get(), window, cx);
                    state.set_value(String::new(), window, cx);
                });
            }
            if let Some(ac) = self.chat.autocomplete.get_mut(key) {
                ac.close();
                ac.dismissed = None;
            }
            self.chat.next_pending_id = self.chat.next_pending_id.wrapping_add(1);
            let queued_id = self.chat.next_pending_id;
            let entry = QueuedChatPrompt {
                id: queued_id,
                display_text,
                submitted_payload,
                attachments,
            };
            let queue = &mut self
                .chat
                .logs
                .entry(key.clone())
                .or_default()
                .queued_prompts;
            if let Some(pos) = insert_pos {
                let clamped = pos.min(queue.len());
                queue.insert(clamped, entry);
            } else {
                queue.push_back(entry);
            }
            self.chat.pending_revision = self.chat.pending_revision.wrapping_add(1);
            cx.notify();
            return;
        }
        if self.chat.prompt_tasks.contains_key(key)
            || self.chat.prompt_review.contains(key)
            || self
                .chat_pane(key)
                .is_some_and(|pane| self.paste_queue.has_pending_for(pane))
        {
            return;
        }
        let Some((input, _)) = self.chat.inputs.get(key) else {
            return;
        };
        let input = input.clone();
        if Self::chat_input_is_composing(&input, window, cx) {
            return;
        }
        let (raw_text, tokens) = {
            let state = input.read(cx);
            (state.value().to_string(), state.tokens().to_vec())
        };
        let attachments = self
            .chat
            .draft_attachments
            .get(key)
            .cloned()
            .unwrap_or_default();
        let drop_policy = self.chat_drop_policy(key, cx);
        let Some(base_payload) = build_chat_payload_with_tokens_for_policy(
            &raw_text,
            &tokens,
            &attachments,
            drop_policy,
        ) else {
            return;
        };
        let base_display = strip_image_token_spans(&raw_text, &tokens);
        let side_prefix = self.chat.side_chat_mode.get(key).cloned();
        if side_prefix.is_some() && base_display.trim().is_empty() {
            return;
        }
        // A-03 / S-06: Claude's `/btw` is an ephemeral TUI overlay that never writes JSONL or
        // triggers a Stop hook. In bot chat view (which has no live TUI overlay), intercept `/btw`
        // and `/side` cleanly (both pill-activated and pasted/typed) with a non-destructive notice.
        let typed_side_chat = side_chat::parse_leading_side_chat_command(&base_display);
        if (side_prefix.is_some() || typed_side_chat.is_some()) && self.chat_bot(key).is_some() {
            self.chat.side_chat_mode.remove(key);
            self.chat.side_chat_had_text.remove(key);
            let preserved =
                typed_side_chat.map_or_else(|| base_display.clone(), |p| p.rest.to_owned());
            input.update(cx, |state, cx| {
                state.set_placeholder(ctext::PROMPT_PLACEHOLDER.get(), window, cx);
                state.set_value(preserved, window, cx);
            });
            self.notice = Some(ctext::SIDE_CHAT_UNSUPPORTED_NOTICE.get().to_owned());
            cx.notify();
            return;
        }
        let reply_target = if base_display.trim_start().starts_with('/') {
            None
        } else {
            self.chat.reply_targets.get(key).cloned()
        };
        if reply_target.is_some() && base_display.trim().is_empty() {
            return;
        }
        let (base_display, base_payload) = match &reply_target {
            Some(reply) => (reply.compose(&base_display), reply.compose(&base_payload)),
            None => (base_display, base_payload),
        };
        let (display_text, submitted_payload) = match &side_prefix {
            Some(prefix) => (prefix.compose(&base_display), prefix.compose(&base_payload)),
            None => (base_display, base_payload),
        };
        let Some(pane) = self.chat_pane(key) else {
            return;
        };
        let agent_for_norm = self.chat_agent_id(key, cx);
        if attachments.is_empty()
            && side_prefix.is_none()
            && catalog::is_clear_slash_command_for_agent(&agent_for_norm, &submitted_payload)
        {
            self.execute_chat_clear(key, pane, Some(window), cx);
            return;
        }
        if attachments.is_empty()
            && side_prefix.is_none()
            && submitted_payload.trim().eq_ignore_ascii_case("/model")
            && self.chat.logs.get(key).is_some_and(|l| l.meta.supported)
        {
            self.chat.multiline_blocked.remove(key);
            self.chat.editing_queued.remove(key);
            self.chat.editing_queued_pos.remove(key);
            self.chat.editing_queued_saved_draft.remove(key);
            input.update(cx, |state, cx| {
                state.set_placeholder(ctext::PROMPT_PLACEHOLDER.get(), window, cx);
                state.set_value(String::new(), window, cx);
            });
            if let Some(ac) = self.chat.autocomplete.get_mut(key) {
                ac.close();
                ac.dismissed = None;
            }
            self.toggle_chat_model_picker(key, Some(window), cx);
            return;
        }
        let submitted_payload = if attachments.is_empty() && side_prefix.is_none() {
            catalog::normalize_local_slash_payload(&agent_for_norm, &submitted_payload)
        } else {
            submitted_payload
        };
        let session = key.1;
        let modes = self
            .live
            .get(&pane)
            .map_or_else(Default::default, |live| live.pane.modes());
        let (origin_epoch, origin_item, opens_terminal, mut local_slash) =
            self.pending_prompt_meta(key, &submitted_payload, attachments.is_empty(), cx);
        // A-03: Side-chat `/btw` / `/side` on non-bot sessions is an ephemeral TUI command that
        // never echoes to JSONL; treat as `local_slash` so PTY delivery confirms cleanly without
        // sticking a pending card or working spinner.
        if side_prefix.is_some() {
            local_slash = true;
        }
        // DAEMON-2 / CHAT-3: When routing via `BotRpcRequest::SendBotChatPrompt`, `krilld`
        // handles bracketed paste and submit confirmation server-side, so do not block multiline
        // bot prompts before desktop PTY links or receives `TERM_MODES`. Local PTY fallback still
        // enforces `is_pty_chat_pane_unlinked` and `plan_terminal_paste`.
        let bytes = if self.will_use_bot_chat_prompt_rpc(key, opens_terminal, local_slash, cx) {
            submitted_payload.as_bytes().to_vec()
        } else {
            if self.is_pty_chat_pane_unlinked(key) {
                return;
            }
            // Use the terminal consumer's paste plan, then submit separately.
            // Unknown unbracketed consumers retain the multiline draft for review.
            let krill_app_core::security::PastePlan::Immediate(bytes) =
                self.plan_terminal_paste(pane, submitted_payload.as_bytes(), modes, cx)
            else {
                self.chat.multiline_blocked.insert(key.clone());
                cx.notify();
                return;
            };
            bytes
        };
        self.chat.multiline_blocked.remove(key);
        self.chat.side_chat_mode.remove(key);
        self.chat.side_chat_had_text.remove(key);
        if reply_target.is_some() {
            self.chat.reply_targets.remove(key);
        }
        self.chat.editing_queued.remove(key);
        self.chat.editing_queued_pos.remove(key);
        let saved_draft = self.chat.editing_queued_saved_draft.remove(key);
        self.cancel_auto_continue(key, cx);
        self.mark_auto_continue_resolved_by_user(key, cx);
        self.chat.next_pending_id = self.chat.next_pending_id.wrapping_add(1);
        let pending_id = self.chat.next_pending_id;
        self.record_chat_prompt_history(key, &display_text);
        self.notify_voice_sent(
            &super::voice::VoiceComposerTarget::Chat(key.clone()),
            &display_text,
            cx,
        );
        self.chat.draft_attachments.remove(key);
        self.chat.image_tokens.remove(key);
        if let Some((restored_text, restored_atts)) = saved_draft {
            if !restored_atts.is_empty() {
                self.chat
                    .draft_attachments
                    .insert(key.clone(), restored_atts);
            }
            input.update(cx, |state, cx| {
                state.set_placeholder(ctext::PROMPT_PLACEHOLDER.get(), window, cx);
                state.set_value(restored_text, window, cx);
            });
            self.sync_chat_image_tokens(key, &input, window, cx);
        } else {
            input.update(cx, |state, cx| {
                state.set_placeholder(ctext::PROMPT_PLACEHOLDER.get(), window, cx);
                state.set_value(String::new(), window, cx);
            });
        }
        if let Some(ac) = self.chat.autocomplete.get_mut(key) {
            ac.close();
            ac.dismissed = None;
        }
        let submitted_at_ms = self.chat_now_epoch_ms();
        self.chat
            .pending_prompts
            .entry(key.clone())
            .or_default()
            .push(PendingChatPrompt {
                id: pending_id,
                origin_item,
                submitted_payload: submitted_payload.clone(),
                display_text,
                attachments,
                status: PendingStatus::Sending,
                submitted_at_ms,
            });
        self.chat
            .pending_epochs
            .insert((key.clone(), pending_id), origin_epoch);
        self.record_pending_origin_meta(key, pending_id, working);
        self.chat.pending_revision = self.chat.pending_revision.wrapping_add(1);
        if let Some(list) = self.chat.lists.get_mut(&(pane, session)) {
            list.state.set_follow_mode(gpui::FollowMode::Tail);
        }
        self.dispatch_pending_chat_prompt(
            PendingDispatch {
                key: key.clone(),
                pane,
                session,
                pending_id,
                submitted_payload,
                bytes,
                modes,
                opens_terminal,
                local_slash,
                steer,
            },
            Some(window),
            cx,
        );
    }

    fn toggle_chat_multi_option(
        &mut self,
        request: &RequestIdentity,
        opt_idx: usize,
        cx: &mut Context<Self>,
    ) {
        if !self.chat_request_is_current(request, cx) || opt_idx >= request.item.options.len() {
            return;
        }
        let answer_key = request.key.clone();
        let Some(log) = self.chat.logs.get_mut(&request.chat_key()) else {
            return;
        };
        if log
            .submissions
            .get(&answer_key)
            .is_some_and(Submission::blocks_input)
        {
            return;
        }
        let set = log.multi_selected.entry(answer_key).or_default();
        if !set.remove(&opt_idx) {
            set.insert(opt_idx);
        }
        cx.notify();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChatSubmitMode {
    Auto,
    Queue,
    Steer,
}

struct ChatFirstPrompt {
    display_text: String,
    submitted_payload: String,
    attachments: Vec<DraftAttachment>,
    side_prefix: Option<side_chat::SideChatPrefix>,
}

struct FailedLaunchPrompt<'a> {
    pane: PaneId,
    key: Option<&'a ChatKey>,
    pending_id: Option<u64>,
    provider_id: &'a str,
    first: &'a ChatFirstPrompt,
    kind: &'a super::handoff::FailKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ChatSubmitBlock {
    PausedBot,
    ExitedSession,
    Starting,
    AccountSwitching,
    AccountSwitchFailed,
    NoAgent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ComposerSubmissionState {
    Ready,
    InFlight,
    ReviewRequired,
    Blocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ComposerPrimaryInput {
    pub(super) agent_state: krill_proto::control::AgentState,
    pub(super) submission: ComposerSubmissionState,
    pub(super) draft_empty: bool,
    pub(super) stop_cooling_down: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ComposerPrimaryAction {
    Send {
        enabled: bool,
    },
    Sending,
    Stop {
        cooling_down: bool,
    },
    SendAndStop {
        send_enabled: bool,
        stop_cooling_down: bool,
    },
}

pub(super) fn composer_primary_action(input: ComposerPrimaryInput) -> ComposerPrimaryAction {
    if input.submission == ComposerSubmissionState::InFlight {
        ComposerPrimaryAction::Sending
    } else if input.agent_state == krill_proto::control::AgentState::Exited {
        ComposerPrimaryAction::Send { enabled: false }
    } else if input.agent_state == krill_proto::control::AgentState::Working {
        if !input.draft_empty && input.submission == ComposerSubmissionState::Ready {
            ComposerPrimaryAction::SendAndStop {
                send_enabled: true,
                stop_cooling_down: input.stop_cooling_down,
            }
        } else {
            ComposerPrimaryAction::Stop {
                cooling_down: input.stop_cooling_down,
            }
        }
    } else {
        ComposerPrimaryAction::Send {
            enabled: !input.draft_empty && input.submission == ComposerSubmissionState::Ready,
        }
    }
}

impl Shell {
    fn session_status(
        &self,
        key: &ChatKey,
        cx: &gpui::App,
    ) -> Option<(krill_proto::control::AgentState, u64)> {
        self.sidebar
            .read(cx)
            .session_on(&key.0, key.1)
            .map(|s| (s.status.state, s.status.since_unix_ns))
    }

    pub(super) fn remove_queued_chat_prompt(
        &mut self,
        key: &ChatKey,
        queued_id: u64,
        cx: &mut Context<Self>,
    ) {
        if let Some(log) = self.chat.logs.get_mut(key) {
            let before = log.queued_prompts.len();
            log.queued_prompts.retain(|q| q.id != queued_id);
            if log.queued_prompts.len() != before {
                if self.chat.queued_focused.get(key) == Some(&queued_id) {
                    self.chat.queued_focused.remove(key);
                }
                self.chat.pending_revision = self.chat.pending_revision.wrapping_add(1);
                cx.notify();
            }
        }
    }

    fn pending_prompt_meta(
        &self,
        key: &ChatKey,
        submitted_payload: &str,
        no_attachments: bool,
        cx: &gpui::App,
    ) -> (u64, usize, bool, bool) {
        let agent = self.chat_agent_id(key, cx);
        self.chat.logs.get(key).map_or_else(
            || {
                (
                    0,
                    0,
                    no_attachments
                        && catalog::slash_command_opens_in_terminal(
                            &agent,
                            submitted_payload,
                            false,
                        ),
                    no_attachments
                        && catalog::slash_command_is_local_non_echoed(&agent, submitted_payload),
                )
            },
            |l| {
                let opens = no_attachments
                    && catalog::slash_command_opens_in_terminal(
                        &agent,
                        submitted_payload,
                        l.meta.supported,
                    );
                let local = no_attachments
                    && !opens
                    && catalog::slash_command_is_local_non_echoed(&agent, submitted_payload);
                (
                    l.epoch,
                    l.base_index.saturating_add(l.items.len()),
                    opens,
                    local,
                )
            },
        )
    }

    pub(super) fn flush_queued_chat_prompt_if_ready(
        &mut self,
        key: &ChatKey,
        cx: &mut Context<Self>,
    ) {
        if self.chat.prompt_tasks.contains_key(key)
            || self.chat.prompt_review.contains(key)
            || self.chat_composer_apply_in_flight(key)
        {
            return;
        }
        if self.chat_submit_blocked_reason(key, cx).is_some() || self.is_chat_without_agent(key, cx)
        {
            return;
        }
        let agent_state = self.effective_chat_agent_state(key, cx);
        // Only a composer change or another delivery holds a message for a direct Home, and only
        // a clear waits for its turn.
        let next = |log: &SessionChatLog| {
            let next = log.queued_prompts.front()?;
            Some(!catalog::clears_bot_chat(&next.submitted_payload))
        };
        let direct =
            self.is_direct_bot_home(key) && self.chat.logs.get(key).and_then(next) == Some(true);
        if matches!(
            agent_state,
            krill_proto::control::AgentState::Working
                | krill_proto::control::AgentState::Waiting
                | krill_proto::control::AgentState::Blocked
        ) && !direct
            || agent_state == krill_proto::control::AgentState::Exited
        {
            return;
        }
        let Some(pane) = self.chat_pane(key) else {
            return;
        };
        if self.paste_queue.has_pending_for(pane) {
            return;
        }
        let Some(queued) = self
            .chat
            .logs
            .get_mut(key)
            .and_then(|log| log.queued_prompts.pop_front())
        else {
            return;
        };
        let agent_for_norm = self.chat_agent_id(key, cx);
        // S-06: Reject queued `/btw` / `/side` on bot chats; treat as `local_slash` on regular chats.
        let is_side_chat =
            side_chat::parse_leading_side_chat_command(&queued.submitted_payload).is_some();
        if is_side_chat && self.chat_bot(key).is_some() {
            self.notice = Some(ctext::SIDE_CHAT_UNSUPPORTED_NOTICE.get().to_owned());
            self.chat.pending_revision = self.chat.pending_revision.wrapping_add(1);
            cx.notify();
            return;
        }
        let has_bot_rpc =
            self.bound_bot_id_for_chat(key, cx).is_some() && self.bot_rpc_on(&key.0).is_some();
        if queued.attachments.is_empty()
            && catalog::is_clear_slash_command_for_agent(&agent_for_norm, &queued.submitted_payload)
        {
            if !has_bot_rpc && self.is_pty_chat_pane_unlinked(key) {
                if let Some(log) = self.chat.logs.get_mut(key) {
                    log.queued_prompts.push_front(queued);
                }
                return;
            }
            self.execute_chat_clear(key, pane, None, cx);
            return;
        }
        let session = key.1;
        let normalized_payload = if queued.attachments.is_empty() {
            catalog::normalize_local_slash_payload(&agent_for_norm, &queued.submitted_payload)
        } else {
            queued.submitted_payload.clone()
        };
        let modes = self
            .live
            .get(&pane)
            .map_or_else(Default::default, |live| live.pane.modes());
        let (origin_epoch, origin_item, opens_terminal, base_local_slash) =
            self.pending_prompt_meta(key, &normalized_payload, queued.attachments.is_empty(), cx);
        let local_slash = base_local_slash || is_side_chat;
        let bytes = if self.will_use_bot_chat_prompt_rpc(key, opens_terminal, local_slash, cx) {
            normalized_payload.as_bytes().to_vec()
        } else {
            if self.is_pty_chat_pane_unlinked(key) {
                if let Some(log) = self.chat.logs.get_mut(key) {
                    log.queued_prompts.push_front(queued);
                }
                return;
            }
            let krill_app_core::security::PastePlan::Immediate(bytes) =
                self.plan_terminal_paste(pane, normalized_payload.as_bytes(), modes, cx)
            else {
                if let Some(log) = self.chat.logs.get_mut(key) {
                    log.queued_prompts.push_front(queued);
                }
                self.chat.multiline_blocked.insert(key.clone());
                cx.notify();
                return;
            };
            bytes
        };
        self.chat.multiline_blocked.remove(key);
        let pending_id = queued.id;
        let submitted_payload = normalized_payload;
        let submitted_at_ms = self.chat_now_epoch_ms();
        self.chat
            .pending_prompts
            .entry(key.clone())
            .or_default()
            .push(PendingChatPrompt {
                id: pending_id,
                origin_item,
                submitted_payload: submitted_payload.clone(),
                display_text: queued.display_text,
                attachments: queued.attachments,
                status: PendingStatus::Sending,
                submitted_at_ms,
            });
        self.chat
            .pending_epochs
            .insert((key.clone(), pending_id), origin_epoch);
        self.record_pending_origin_meta(key, pending_id, false);
        self.chat.pending_revision = self.chat.pending_revision.wrapping_add(1);
        self.dispatch_pending_chat_prompt(
            PendingDispatch {
                key: key.clone(),
                pane,
                session,
                pending_id,
                submitted_payload,
                bytes,
                modes,
                opens_terminal,
                local_slash,
                steer: false,
            },
            None,
            cx,
        );
        if direct {
            self.flush_queued_chat_prompt_if_ready(key, cx);
        }
    }

    pub(super) fn is_chat_stop_cooldown(&self, key: &ChatKey, cx: &gpui::App) -> bool {
        let Some(entry) = self.chat.stop_cooldown.get(key) else {
            return false;
        };
        if std::time::Instant::now() >= entry.until {
            return false;
        }
        if self.session_status(key, cx).is_some_and(|(state, since)| {
            state == krill_proto::control::AgentState::Working && since == entry.turn_since
        }) {
            return true;
        }
        entry.turn_since == 0 && self.bot_chat_state(key).is_some_and(|st| st.working)
    }

    fn arm_chat_stop_cooldown(
        &mut self,
        key: &ChatKey,
        since_unix_ns: u64,
        cx: &mut Context<Self>,
    ) {
        let until = std::time::Instant::now() + STOP_COOLDOWN;
        self.chat.stop_cooldown.insert(
            key.clone(),
            StopCooldown {
                turn_since: since_unix_ns,
                until,
            },
        );
        let cd_key = key.clone();
        let cd_task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(STOP_COOLDOWN).await;
            this.update(cx, |this, cx| {
                // Remove only if this timer's cooldown has expired (do not clobber a newer retry).
                let expired = this
                    .chat
                    .stop_cooldown
                    .get(&cd_key)
                    .is_some_and(|entry| entry.until <= until);
                if expired {
                    this.chat.stop_cooldown.remove(&cd_key);
                    this.chat.stop_cooldown_timers.remove(&cd_key);
                }
                cx.notify();
            })
            .ok();
        });
        self.chat.stop_cooldown_timers.insert(key.clone(), cd_task);
    }

    /// Synchronizes Stop cooldowns (clearing immediately on leaving `Working`) and freezes
    /// `WorkRunTimingState` elapsed timers on sidebar status transitions (CHAT-29).
    /// Method name is preserved so `shell.rs` requires zero edits.
    pub(super) fn sync_chat_interrupt_latches(&mut self, cx: &gpui::App) {
        let sidebar = self.sidebar.read(cx);
        let now = std::time::Instant::now();
        if !self.chat.stop_cooldown.is_empty() || !self.chat.stop_cooldown_timers.is_empty() {
            let bot_states = &self.chat.bot_chat_states;
            self.chat.stop_cooldown.retain(|key, entry| {
                now < entry.until
                    && (sidebar.session_on(&key.0, key.1).is_some_and(|s| {
                        s.status.state == krill_proto::control::AgentState::Working
                            && s.status.since_unix_ns == entry.turn_since
                    }) || (entry.turn_since == 0
                        && bot_states.get(key).is_some_and(|st| st.working)))
            });
            let active_cooldowns = &self.chat.stop_cooldown;
            self.chat
                .stop_cooldown_timers
                .retain(|key, _| active_cooldowns.contains_key(key));
        }
        // CHAT-29: sync WorkRunTimingState immediately on sidebar Working -> Done transitions.
        for (key, log) in &mut self.chat.logs {
            if let Some(session) = sidebar.session_on(&key.0, key.1) {
                log.sync_timing(session.status.state, now);
            }
        }
    }

    pub(super) fn interrupt_chat_turn(&mut self, key: &ChatKey, cx: &mut Context<Self>) -> bool {
        self.sync_chat_interrupt_latches(cx);
        let is_bot_chat = self.bound_bot_id_for_chat(key, cx).is_some();
        let structured_working = self.bot_chat_state(key).is_some_and(|st| st.working);
        let (is_working, since_unix_ns) = match self.session_status(key, cx) {
            Some((krill_proto::control::AgentState::Working, since)) => (true, since),
            _ => (structured_working, 0),
        };
        // S-09: Bound bot chats send via daemon `SendBotChatPrompt` (which can wait up to 50s);
        // allow Stop/Esc while the bot is working or its RPC prompt task is in flight, while
        // keeping raw PTY prompt paste protection intact for non-bot chats.
        let bot_prompt_in_flight = is_bot_chat && self.bot_prompt_in_flight(key);
        if !is_working && !bot_prompt_in_flight {
            return false;
        }
        if self.is_chat_stop_cooldown(key, cx)
            || (!is_bot_chat && self.chat.prompt_tasks.contains_key(key))
        {
            return false;
        }
        if self.bot_supports_structured_controls(key, cx)
            && let (Some(bot_id), Some(rpc)) =
                (self.bound_bot_id_for_chat(key, cx), self.bot_rpc_on(&key.0))
        {
            self.arm_chat_stop_cooldown(key, since_unix_ns, cx);
            let session = key.1;
            let host = key.0.clone();
            let err_key = key.clone();
            cx.spawn(async move |this, cx| {
                let res =
                    cx.background_executor()
                        .spawn(async move {
                            krill_bots_ui::bots::interrupt_bot_turn(&rpc, bot_id, session)
                        })
                        .await;
                this.update(cx, |this, cx| {
                    match res {
                        Ok(maybe_snap) => {
                            if let Some(snap) = maybe_snap {
                                this.apply_bot_chat_state(&err_key, snap, cx);
                            }
                            this.refresh_bot_chat_state(&err_key, cx);
                            this.poll_visible_chats(cx);
                        }
                        Err(err) if krill_bots_ui::bots::is_unsupported_structured_error(&err) => {
                            this.chat.stop_cooldown.remove(&err_key);
                            this.chat.stop_cooldown_timers.remove(&err_key);
                            this.chat.bot_state_unsupported.insert(host);
                        }
                        Err(err) => {
                            this.chat.stop_cooldown.remove(&err_key);
                            this.chat.stop_cooldown_timers.remove(&err_key);
                            this.chat.prompt_failed.insert(err_key.clone());
                            this.chat.prompt_error_messages.insert(err_key, err);
                        }
                    }
                    cx.notify();
                })
                .ok();
            })
            .detach();
            cx.notify();
            return true;
        }
        let Some(pane) = self.chat_pane(key) else {
            return false;
        };
        if self.paste_queue.has_pending_for(pane) {
            return false;
        }
        let agent = self.chat_agent_id(key, cx);
        let seq = chat_interrupt_sequence(&agent);
        if !self.send_chat_prompt_input(pane, key.1, seq, cx) {
            // S-09: Desktop PTY pane is unlinked (e.g. freshly attached bot chat). Fall back to
            // daemon control `Request::SendInput` so Stop/Esc still interrupts the live session.
            let target_opt = match self.resolved_target_for_host(&key.0) {
                super::bot_section::ResolvedHostTarget::Offline => None,
                super::bot_section::ResolvedHostTarget::Target(t) => Some(*t),
                super::bot_section::ResolvedHostTarget::Local => {
                    #[cfg(test)]
                    {
                        None
                    }
                    #[cfg(not(test))]
                    {
                        krill_app_core::hosts::HostTarget::local_dev().ok()
                    }
                }
            };
            let Some(target) = target_opt else {
                tracing::warn!(
                    host = %key.0,
                    session = key.1.0,
                    "interrupt chat turn failed: pane unlinked and daemon target unavailable"
                );
                self.chat.prompt_failed.insert(key.clone());
                self.chat.prompt_error_messages.insert(
                    key.clone(),
                    krill_app_core::i18n::catalog::bots::DAEMON_UNAVAILABLE
                        .get()
                        .to_owned(),
                );
                cx.notify();
                return false;
            };
            let session = key.1;
            let bytes = seq.to_vec();
            let err_key = key.clone();
            cx.spawn(async move |this, cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        let call = krill_app_core::resources::daemon_call_for(Some(target));
                        match call(&krill_proto::control::Request::SendInput {
                            session,
                            bytes,
                            submit: false,
                            wait_submit: false,
                        }) {
                            Ok(krill_proto::control::Reply::Failed(failure)) => {
                                Err(failure.to_string())
                            }
                            Ok(_) => Ok(()),
                            Err(err) => Err(err.to_string()),
                        }
                    })
                    .await;
                if let Err(err) = res {
                    this.update(cx, |this, cx| {
                        tracing::warn!(
                            host = %err_key.0,
                            session = err_key.1.0,
                            error = %err,
                            "interrupt chat turn daemon fallback failed"
                        );
                        this.chat.stop_cooldown.remove(&err_key);
                        this.chat.stop_cooldown_timers.remove(&err_key);
                        this.chat.prompt_failed.insert(err_key.clone());
                        this.chat.prompt_error_messages.insert(err_key, err);
                        cx.notify();
                    })
                    .ok();
                }
            })
            .detach();
        }
        self.arm_chat_stop_cooldown(key, since_unix_ns, cx);
        cx.notify();
        true
    }
}

enum ChatClipboardContent {
    Attachments(Vec<DraftAttachment>),
    Text(String),
    UploadFailed,
    None,
}

pub(super) fn upload_chat_attachments_with(
    attachments: Vec<DraftAttachment>,
    mut upload: impl FnMut(&std::path::Path) -> Option<String>,
) -> Option<Vec<DraftAttachment>> {
    let mut uploaded = Vec::with_capacity(attachments.len());
    for mut att in attachments {
        let local_path = att.path.clone();
        let remote_path = upload(&local_path)?;
        if remote_path.is_empty() || remote_path.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return None;
        }
        att.path = std::path::PathBuf::from(remote_path);
        att.preview_path = att.is_image.then_some(local_path);
        uploaded.push(att);
    }
    Some(uploaded)
}

fn upload_chat_attachments_to_remote(
    target: Option<&super::security::RemoteUploadTarget>,
    attachments: Vec<DraftAttachment>,
) -> Option<Vec<DraftAttachment>> {
    if attachments.is_empty() {
        return Some(Vec::new());
    }
    let target = target?;
    upload_chat_attachments_with(attachments, |path| {
        super::security::upload_local_file_to_remote(target, path)
    })
}

fn classify_chat_clipboard_item(item: &gpui::ClipboardItem) -> ChatClipboardContent {
    const MAX_IMAGE_BYTES: usize = 64 * 1024 * 1024;
    let has_valid_image = item.entries().iter().any(|entry| {
        matches!(
            entry,
            gpui::ClipboardEntry::Image(img)
                if !img.bytes.is_empty() && img.bytes.len() <= MAX_IMAGE_BYTES
        )
    });
    let mut skipped_dead_external_paths = false;
    for entry in item.entries() {
        if let gpui::ClipboardEntry::ExternalPaths(paths) = entry
            && !paths.paths().is_empty()
        {
            if has_valid_image {
                let existing_paths: Vec<&std::path::PathBuf> =
                    paths.paths().iter().filter(|p| p.exists()).collect();
                if !existing_paths.is_empty() {
                    let staged: Vec<DraftAttachment> = existing_paths
                        .into_iter()
                        .cloned()
                        .filter_map(DraftAttachment::from_path)
                        .collect();
                    if !staged.is_empty() {
                        return ChatClipboardContent::Attachments(staged);
                    }
                    // The copied path(s) exist on disk (e.g. a folder or macOS document package
                    // rejected by `DraftAttachment::from_path`), not a dead screenshot temp path.
                    // Never fall through to attaching Finder's icon TIFF as an image.
                    return ChatClipboardContent::None;
                }
                skipped_dead_external_paths = true;
            } else {
                let has_existing_paths = paths.paths().iter().any(|p| p.exists());
                let staged: Vec<DraftAttachment> = paths
                    .paths()
                    .iter()
                    .cloned()
                    .filter_map(DraftAttachment::from_path)
                    .collect();
                if !staged.is_empty() {
                    return ChatClipboardContent::Attachments(staged);
                }
                if has_existing_paths {
                    return ChatClipboardContent::None;
                }
            }
        }
    }
    if !skipped_dead_external_paths {
        let has_usable_string = item.entries().iter().any(|entry| match entry {
            gpui::ClipboardEntry::String(s) => {
                if has_valid_image {
                    !s.text().trim().is_empty()
                } else {
                    !s.text().is_empty()
                }
            }
            _ => false,
        });
        if has_usable_string
            && let Some(text) = item.text()
            && !text.is_empty()
        {
            const LONG_PASTE_BYTES: usize = 32 * 1024;
            if text.len() >= LONG_PASTE_BYTES
                && let Ok(path) = super::security::save_clipboard_text(&text)
                && let Some(att) = DraftAttachment::from_path(path)
            {
                return ChatClipboardContent::Attachments(vec![att]);
            }
            return ChatClipboardContent::Text(text);
        }
    }
    for entry in item.entries() {
        if let gpui::ClipboardEntry::Image(img) = entry
            && !img.bytes.is_empty()
            && img.bytes.len() <= MAX_IMAGE_BYTES
            && let Ok(path) = super::security::save_clipboard_image(img)
            && let Some(att) = DraftAttachment::from_path(path)
        {
            return ChatClipboardContent::Attachments(vec![att]);
        }
    }
    ChatClipboardContent::None
}

/// The id prefix of an image chip in the composer text (its token id is this and the image path).
pub(super) const IMAGE_TOKEN_PREFIX: &str = "chat-image:";

/// Orca's composer image chip (`NativeChatPromptPill`, `promptPill` badge): the image icon and
/// "이미지 #n", or "이미지가 제거됨" with a crossed-out image once it is gone.
pub(super) fn image_token_pill(
    number: Option<usize>,
    selected: bool,
    cx: &gpui::App,
) -> gpui::AnyElement {
    use gpui::prelude::FluentBuilder as _;
    use gpui::{InteractiveElement as _, IntoElement as _, ParentElement as _, Styled as _};
    let palette = krill_app_core::ui::palette(cx);
    let selector = number.map_or_else(
        || "chat-attachment-image-pill-removed".to_owned(),
        |n| format!("chat-attachment-image-pill-{n}"),
    );
    gpui::div()
        .debug_selector(move || selector.clone())
        .flex()
        .items_center()
        .gap_1()
        .rounded_full()
        .border_1()
        .border_color(palette.border)
        .when(number.is_none(), |d| d.border_dashed().opacity(0.7))
        .when(selected, |d| d.border_color(palette.ring))
        .bg(palette.secondary)
        .px_1p5()
        .text_size(krill_app_core::ui::TEXT_XS)
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(palette.muted_foreground)
        .child(
            gpui_component::Icon::default()
                .data(if number.is_some() {
                    krill_app_core::ui::icons::IMAGE_SVG
                } else {
                    krill_app_core::ui::icons::IMAGE_OFF_SVG
                })
                .size(gpui::px(12.)),
        )
        .child(number.map_or_else(
            || ctext::IMAGE_REMOVED.get().to_owned(),
            |n| ctext::IMAGE_NUMBER.format(&[("number", &n.to_string())]),
        ))
        .into_any_element()
}

fn strip_ranges_cleanly(text: &str, ranges: &[std::ops::Range<usize>]) -> String {
    if ranges.is_empty() {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    let mut removed_since_output = false;

    let append_slice = |out: &mut String, slice: &str, removed_since_output: &mut bool| {
        if slice.is_empty() {
            return;
        }
        let slice = if *removed_since_output {
            if out.is_empty() {
                slice.trim_start()
            } else if out.chars().next_back().is_some_and(char::is_whitespace) {
                slice.trim_start_matches([' ', '\t'])
            } else {
                slice
            }
        } else {
            slice
        };
        if slice.is_empty() {
            return;
        }
        if *removed_since_output {
            if slice.starts_with(['\n', '\r']) {
                let trimmed_len = out.trim_end_matches([' ', '\t']).len();
                out.truncate(trimmed_len);
            } else if !out.is_empty()
                && out.chars().next_back().is_some_and(|c| !c.is_whitespace())
                && slice.chars().next().is_some_and(|c| !c.is_whitespace())
            {
                out.push(' ');
            }
        }
        out.push_str(slice);
        *removed_since_output = false;
    };

    for range in ranges {
        if range.start < at
            || range.end < range.start
            || range.end > text.len()
            || !text.is_char_boundary(range.start)
            || !text.is_char_boundary(range.end)
        {
            continue;
        }
        if let Some(before) = text.get(at..range.start) {
            append_slice(&mut out, before, &mut removed_since_output);
        }
        if out.trim().is_empty() {
            out.clear();
        }
        removed_since_output = true;
        at = range.end;
    }
    if let Some(tail) = text.get(at..)
        && !(removed_since_output && tail.trim().is_empty())
    {
        append_slice(&mut out, tail, &mut removed_since_output);
    }
    if removed_since_output {
        let trimmed_len = out.trim_end().len();
        out.truncate(trimmed_len);
    }
    out
}

pub(super) fn strip_image_token_spans(
    text: &str,
    tokens: &[gpui_component::input::InlineTokenSpan],
) -> String {
    let ranges: Vec<std::ops::Range<usize>> = tokens
        .iter()
        .filter(|span| span.token().id().starts_with(IMAGE_TOKEN_PREFIX))
        .map(gpui_component::input::InlineTokenSpan::range)
        .collect();
    strip_ranges_cleanly(text, &ranges)
}

fn looks_like_local_image_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    let is_abs_or_home = path.starts_with('/')
        || path.starts_with("~/")
        || path.starts_with("\\\\")
        || (bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'\\' | b'/'));
    is_abs_or_home && krill_term::paste::is_image_path(path.as_bytes())
}

fn parse_leading_path_token(s: &str) -> Option<(String, &str)> {
    let s = s.strip_prefix('@').unwrap_or(s);
    if let Some(after_quote) = s.strip_prefix('\'') {
        let mut out = String::new();
        let mut rest = after_quote;
        loop {
            let close = rest.find('\'')?;
            out.push_str(rest.get(..close)?);
            let tail = rest.get(close + 1..)?;
            // POSIX single-quote escape sequence `'\''` inside a single-quoted path.
            if let Some(after_esc) = tail.strip_prefix("\\''") {
                out.push('\'');
                rest = after_esc;
                continue;
            }
            if !tail.is_empty() && !tail.chars().next().is_some_and(char::is_whitespace) {
                return None;
            }
            return Some((out, tail));
        }
    }
    if let Some(after_quote) = s.strip_prefix('"') {
        let mut out = String::new();
        let chars = after_quote.char_indices();
        let mut escaped = false;
        for (idx, ch) in chars {
            if escaped {
                match ch {
                    '"' | '\\' => out.push(ch),
                    other => {
                        out.push('\\');
                        out.push(other);
                    }
                }
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                let tail = after_quote.get(idx + 1..)?;
                if !tail.is_empty() && !tail.chars().next().is_some_and(char::is_whitespace) {
                    return None;
                }
                return Some((out, tail));
            } else {
                out.push(ch);
            }
        }
        return None;
    }
    let mut out = String::new();
    let mut chars = s.char_indices().peekable();
    let mut end_idx = s.len();
    while let Some((idx, ch)) = chars.next() {
        if ch == '\\'
            && let Some(&(_, next_ch)) = chars.peek()
            && matches!(next_ch, ' ' | '\\' | '\'' | '"')
        {
            chars.next();
            out.push(next_ch);
            continue;
        }
        if ch.is_whitespace() {
            end_idx = idx;
            break;
        }
        out.push(ch);
    }
    if out.is_empty() {
        return None;
    }
    Some((out, s.get(end_idx..).unwrap_or_default()))
}

/// Extracts leading local image file paths (unquoted, shell-quoted, backslash-escaped, or
/// `@`-prefixed) from a user prompt and returns `(paths, remaining_text)`.
pub(super) fn extract_leading_local_image_paths(text: &str) -> (Vec<std::path::PathBuf>, String) {
    let mut paths = Vec::new();
    let mut rest = text;
    loop {
        let trimmed = rest.trim_start();
        let Some((candidate, after)) = parse_leading_path_token(trimmed) else {
            break;
        };
        if !looks_like_local_image_path(&candidate) {
            break;
        }
        paths.push(std::path::PathBuf::from(candidate));
        rest = after;
    }
    if paths.is_empty() {
        (paths, text.to_owned())
    } else {
        (paths, rest.trim_start().to_owned())
    }
}

fn find_chat_image_marker_ranges(text: &str) -> Vec<std::ops::Range<usize>> {
    const PREFIX: &[u8] = b"[image #";
    let bytes = text.as_bytes();
    let mut ranges = Vec::new();
    let mut i = 0;
    while let Some(head) = bytes.get(i..i + PREFIX.len()) {
        if head.eq_ignore_ascii_case(PREFIX) {
            let digits_start = i + PREFIX.len();
            let mut j = digits_start;
            while bytes.get(j).is_some_and(u8::is_ascii_digit) {
                j += 1;
            }
            if j > digits_start && bytes.get(j) == Some(&b']') {
                ranges.push(i..j + 1);
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    ranges
}

pub(super) fn strip_chat_image_markers(text: &str) -> String {
    let ranges = find_chat_image_marker_ranges(text);
    strip_ranges_cleanly(text, &ranges)
}

fn format_chat_attachment_path(path: &[u8], policy: krill_term::paste::DropPolicy) -> String {
    use krill_term::paste::{ShellFamily, quote_path, shell_quote};
    let windows_target = policy.windows_images
        || matches!(
            policy.shell,
            ShellFamily::Cmd | ShellFamily::PowerShell | ShellFamily::WindowsUnknown
        );
    if windows_target {
        let shell = if policy.windows_images || policy.image_attachments {
            ShellFamily::WindowsUnknown
        } else {
            policy.shell
        };
        if let Some(quoted) = quote_path(path, shell) {
            return String::from_utf8_lossy(&quoted).into_owned();
        }
        // Chat View targets an AI agent composer rather than raw cmd.exe: keep paths with
        // literal `%`/`!`/`$` (e.g. `매출 100%.pdf`) double-quoted instead of dropping Send.
        if !path.is_empty() && !path.iter().any(|&b| b < 0x20 || b == 0x7f || b == b'"') {
            return format!("\"{}\"", String::from_utf8_lossy(path));
        }
        if let Some(quoted) = quote_path(path, ShellFamily::PowerShell) {
            return String::from_utf8_lossy(&quoted).into_owned();
        }
    }
    let quoted = shell_quote(path);
    String::from_utf8_lossy(&quoted).into_owned()
}

/// Orca places a pasted image where its chip sits: each image chip becomes that image's quoted
/// path in place, a chip whose image was removed drops out, and images without a chip (or other
/// files) lead the prompt as before.
#[cfg(test)]
pub(super) fn build_chat_payload_with_tokens(
    display_text: &str,
    tokens: &[gpui_component::input::InlineTokenSpan],
    attachments: &[DraftAttachment],
) -> Option<String> {
    build_chat_payload_with_tokens_for_policy(
        display_text,
        tokens,
        attachments,
        krill_term::paste::DropPolicy::default(),
    )
}

pub(super) fn build_chat_payload_with_tokens_for_policy(
    display_text: &str,
    tokens: &[gpui_component::input::InlineTokenSpan],
    attachments: &[DraftAttachment],
    policy: krill_term::paste::DropPolicy,
) -> Option<String> {
    use krill_proto::os::ffi::OsStrExt as _;
    let mut text = String::with_capacity(display_text.len());
    let mut used: Vec<&std::path::Path> = Vec::new();
    let mut at = 0;
    let mut just_inserted_path = false;
    for span in tokens {
        let Some(path) = span.token().id().strip_prefix(IMAGE_TOKEN_PREFIX) else {
            continue;
        };
        let range = span.range();
        let (Some(before), true) = (display_text.get(at..range.start), range.end >= at) else {
            continue;
        };
        if !before.is_empty() {
            if just_inserted_path && before.chars().next().is_some_and(|c| !c.is_whitespace()) {
                text.push(' ');
            }
            text.push_str(before);
            just_inserted_path = false;
        }
        if let Some(att) = attachments
            .iter()
            .find(|a| a.is_image && a.path.as_os_str() == std::ffi::OsStr::new(path))
        {
            if text.chars().next_back().is_some_and(|c| !c.is_whitespace()) {
                text.push(' ');
            }
            text.push_str(&format_chat_attachment_path(
                att.path.as_os_str().as_bytes(),
                policy,
            ));
            used.push(&att.path);
            just_inserted_path = true;
        }
        at = range.end;
    }
    let tail = display_text.get(at..).unwrap_or_default();
    if !tail.is_empty() {
        if just_inserted_path && tail.chars().next().is_some_and(|c| !c.is_whitespace()) {
            text.push(' ');
        }
        text.push_str(tail);
    }
    let rest: Vec<DraftAttachment> = attachments
        .iter()
        .filter(|a| !used.contains(&a.path.as_path()))
        .cloned()
        .collect();
    build_submitted_chat_payload_with_policy(&text, &rest, policy)
}

pub(super) fn build_submitted_chat_payload(
    display_text: &str,
    attachments: &[DraftAttachment],
) -> Option<String> {
    build_submitted_chat_payload_with_policy(
        display_text,
        attachments,
        krill_term::paste::DropPolicy::default(),
    )
}

pub(super) fn build_submitted_chat_payload_with_policy(
    display_text: &str,
    attachments: &[DraftAttachment],
    policy: krill_term::paste::DropPolicy,
) -> Option<String> {
    use krill_proto::os::ffi::OsStrExt as _;
    if attachments.is_empty() {
        return (!display_text.trim().is_empty()).then(|| display_text.to_owned());
    }
    let escaped: Vec<String> = attachments
        .iter()
        .map(|att| format_chat_attachment_path(att.path.as_os_str().as_bytes(), policy))
        .collect();
    let joined = escaped.join(" ");
    if display_text.trim().is_empty() {
        Some(joined)
    } else {
        Some(format!("{joined} {display_text}"))
    }
}

#[derive(Clone, Copy)]
pub(super) struct PendingReview<'a> {
    pub key: &'a ChatKey,
    pub pending_id: u64,
    pub immediate_send_failure: bool,
}

#[cfg(test)]
fn format_chat_quote(text: &str) -> Option<String> {
    selection_quote::format_selection_quote(text)
}

pub(super) struct PendingDispatch {
    pub(super) key: ChatKey,
    pub(super) pane: super::PaneId,
    pub(super) session: SessionId,
    pub(super) pending_id: u64,
    pub(super) submitted_payload: String,
    pub(super) bytes: Vec<u8>,
    pub(super) modes: krill_proto::term_modes::Modes,
    pub(super) opens_terminal: bool,
    pub(super) local_slash: bool,
    pub(super) steer: bool,
}

struct UnbracketedWatch {
    key: ChatKey,
    pane: super::PaneId,
    session: SessionId,
    pending_id: u64,
    submitted_payload: String,
    steer: bool,
    is_agy: bool,
    baseline_queued: usize,
}

impl Shell {
    pub(super) fn record_chat_prompt_history(&mut self, key: &ChatKey, text: &str) {
        let text = selection_quote::typed_words(text);
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            let history = self.chat.sent_history.entry(key.clone()).or_default();
            if history.last().is_none_or(|prev| prev != trimmed) {
                history.push(text.to_owned());
                if history.len() > 50 {
                    let overflow = history.len() - 50;
                    history.drain(..overflow);
                }
            }
        }
        self.chat.history_cursor.remove(key);
        self.chat.history_saved_draft.remove(key);
    }

    pub(super) fn step_chat_prompt_history(
        &mut self,
        key: &ChatKey,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if delta == 0
            || self
                .chat
                .autocomplete
                .get(key)
                .is_some_and(catalog::AutocompleteState::should_render_popover)
            || self.chat.quick_menu.contains(key)
            || self.chat.composer_popover.contains_key(key)
        {
            return false;
        }
        let Some(history) = self
            .chat
            .sent_history
            .get(key)
            .filter(|h| !h.is_empty())
            .cloned()
        else {
            return false;
        };
        let Some((input, _)) = self.chat.inputs.get(key) else {
            return false;
        };
        let input = input.clone();
        if Self::chat_input_is_composing(&input, window, cx) {
            return false;
        }
        let (value, cursor) = {
            let state = input.read(cx);
            (state.value().to_string(), state.cursor())
        };
        let clamped = value
            .char_indices()
            .map(|(i, _)| i)
            .find(|&i| i >= cursor)
            .unwrap_or(value.len());
        let on_first_line = value
            .get(..clamped)
            .is_none_or(|before| !before.contains('\n'));
        let on_last_line = value
            .get(clamped..)
            .is_none_or(|after| !after.contains('\n'));

        let next_text = if delta < 0 {
            let current = self.chat.history_cursor.get(key).copied();
            if !value.is_empty() && !on_first_line {
                return false;
            }
            if current.is_none() {
                self.chat.history_saved_draft.insert(key.clone(), value);
            }
            let next_idx = current.unwrap_or(history.len()).saturating_sub(1);
            self.chat.history_cursor.insert(key.clone(), next_idx);
            history.get(next_idx).cloned().unwrap_or_default()
        } else {
            let Some(current) = self.chat.history_cursor.get(key).copied() else {
                return false;
            };
            if !on_last_line {
                return false;
            }
            let next_idx = current.saturating_add(1);
            if next_idx >= history.len() {
                self.chat.history_cursor.remove(key);
                self.chat
                    .history_saved_draft
                    .remove(key)
                    .unwrap_or_default()
            } else {
                self.chat.history_cursor.insert(key.clone(), next_idx);
                history.get(next_idx).cloned().unwrap_or_default()
            }
        };
        input.update(cx, |state, cx| {
            state.set_value(next_text, window, cx);
        });
        true
    }

    pub(super) fn quote_text_into_chat_composer(
        &mut self,
        key: &ChatKey,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        struct ComposerTarget<'a, 'b> {
            state: &'a mut TextareaState,
            window: &'a mut Window,
            cx: &'a mut Context<'b, TextareaState>,
        }
        impl selection_quote::SelectionQuoteTarget for ComposerTarget<'_, '_> {
            fn current_draft(&self) -> String {
                self.state.value().to_string()
            }
            fn set_draft_and_focus(&mut self, next: String) {
                self.state.set_value(next, self.window, self.cx);
                self.state.focus(self.window, self.cx);
            }
        }
        if selection_quote::format_selection_quote(text).is_none() {
            return;
        }
        let input = self.ensure_chat_input(key.clone(), window, cx);
        let applied = input.update(cx, |state, cx| {
            let mut target = ComposerTarget { state, window, cx };
            selection_quote::quote_selection_for_composer(&mut target, text)
        });
        if applied {
            self.chat.history_cursor.remove(key);
            self.chat.history_saved_draft.remove(key);
            cx.notify();
        }
    }

    pub(super) fn set_chat_reply_target(
        &mut self,
        key: &ChatKey,
        text: &str,
        label: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(target) = selection_quote::ActiveReplyTarget::from_message(text, label) else {
            return false;
        };
        self.chat.reply_targets.insert(key.clone(), target);
        let input = self.ensure_chat_input(key.clone(), window, cx);
        input.update(cx, |state, cx| {
            state.set_placeholder(
                krill_bots_ui::bots::i18n::CHAT_REPLY_PLACEHOLDER.get(),
                window,
                cx,
            );
            state.focus(window, cx);
        });
        cx.notify();
        true
    }

    pub(super) fn dismiss_chat_reply_target(
        &mut self,
        key: &ChatKey,
        cx: &mut Context<Self>,
    ) -> bool {
        let removed = self.chat.reply_targets.remove(key).is_some();
        if removed {
            cx.notify();
        }
        removed
    }

    pub(super) fn sync_chat_selection_quote(
        &mut self,
        key: &ChatKey,
        anchor: Option<gpui::Point<gpui::Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selected = gpui_component::TextSelection::selected_text(window, cx);
        if selected.trim().is_empty() {
            let cleared = self.chat.selection_quote.take().is_some();
            self.chat.selection_quote_dismissed = None;
            if cleared {
                cx.notify();
            }
            return;
        }
        if self.chat.selection_quote_dismissed.as_deref() == Some(selected.as_str()) {
            return;
        }
        self.chat.selection_quote = Some(selection_quote::ActiveSelectionQuote {
            key: key.clone(),
            text: selected,
            _anchor: anchor,
        });
        cx.notify();
    }

    pub(super) fn dismiss_chat_selection_quote(
        &mut self,
        key: &ChatKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let live = gpui_component::TextSelection::selected_text(window, cx);
        let had_active = self
            .chat
            .selection_quote
            .as_ref()
            .is_some_and(|sq| &sq.key == key)
            || !live.trim().is_empty();
        if !had_active {
            return false;
        }
        if !live.trim().is_empty() {
            self.chat.selection_quote_dismissed = Some(live);
        }
        self.chat.selection_quote = None;
        gpui_component::TextSelection::clear(window, cx);
        cx.notify();
        true
    }

    pub(super) fn quote_chat_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.page_open() || self.dashboard.is_some() || !self.is_active_chat_view_in(cx) {
            return;
        }
        let Some(pane) = self.layout.focused() else {
            return;
        };
        let Some(session) = self.layout.session(pane) else {
            return;
        };
        let key = (self.layout.host(pane).clone(), session);
        let selected = gpui_component::TextSelection::selected_text(window, cx);
        let fallback = if selected.trim().is_empty() {
            self.chat
                .logs
                .get(&key)
                .and_then(|log| quote_fallback_text(&log.items))
        } else {
            Some(selected)
        };
        if let Some(text) = fallback {
            self.quote_text_into_chat_composer(&key, &text, window, cx);
        }
    }

    pub(super) fn reuse_chat_prompt(
        &mut self,
        key: &ChatKey,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // CHAT-11: Clear transient side-chat / queued-edit composer modes so reusing a prior
        // prompt never silently sends under `/btw` or overwrites an unrelated queued item.
        self.chat.side_chat_mode.remove(key);
        self.chat.reply_targets.remove(key);
        self.chat.editing_queued.remove(key);
        self.chat.editing_queued_pos.remove(key);
        self.chat.editing_queued_saved_draft.remove(key);
        let input = self.ensure_chat_input(key.clone(), window, cx);
        let text = text.to_owned();
        input.update(cx, |state, cx| {
            state.set_placeholder(ctext::PROMPT_PLACEHOLDER.get(), window, cx);
            state.set_value(text, window, cx);
            state.focus(window, cx);
        });
        self.chat.history_cursor.remove(key);
        self.chat.history_saved_draft.remove(key);
        cx.notify();
    }

    pub(super) fn mark_chat_pending_copied(
        &mut self,
        key: ChatKey,
        pending_id: u64,
        cx: &mut Context<Self>,
    ) {
        let stamped = std::time::Instant::now();
        self.chat.copied_pending = Some((key.clone(), pending_id, stamped));
        self.chat.copied_pending_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1500))
                .await;
            this.update(cx, |this, cx| {
                if this
                    .chat
                    .copied_pending
                    .as_ref()
                    .is_some_and(|(k, id, at)| *k == key && *id == pending_id && *at == stamped)
                {
                    this.chat.copied_pending = None;
                    this.chat.copied_pending_timer = None;
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    pub(super) fn dismiss_open_composer_popover(&mut self, key: &ChatKey) -> bool {
        if self
            .chat
            .autocomplete
            .get(key)
            .is_some_and(catalog::AutocompleteState::should_render_popover)
        {
            if let Some(ac) = self.chat.autocomplete.get_mut(key) {
                ac.dismiss_current();
            }
            return true;
        }
        if self.close_all_composer_popovers(key) {
            return true;
        }
        false
    }

    pub(super) fn chat_input_is_composing(
        input: &gpui::Entity<TextareaState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        use gpui::Focusable as _;
        input.update(cx, |state, cx| {
            state.focus_handle(cx).is_focused(window)
                && gpui::EntityInputHandler::marked_text_range(state, window, cx).is_some()
        })
    }

    pub(super) fn chat_is_agy(&self, key: &ChatKey, cx: &gpui::App) -> bool {
        krill_proto::agent::infer_provider(&self.chat_agent_id(key, cx)) == Some("agy")
    }

    fn will_use_bot_chat_prompt_rpc(
        &self,
        key: &ChatKey,
        opens_terminal: bool,
        local_slash: bool,
        cx: &gpui::App,
    ) -> bool {
        if opens_terminal || local_slash {
            return false;
        }
        #[cfg(test)]
        if self.chat.send_input.is_some() {
            return false;
        }
        self.bound_bot_id_for_chat(key, cx).is_some() && self.bot_rpc_on(&key.0).is_some()
    }

    fn dispatch_pending_chat_prompt(
        &mut self,
        dispatch: PendingDispatch,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        // DAEMON-2 / CHAT-3: Route regular chat prompts for bound bot sessions through
        // `BotRpcRequest::SendBotChatPrompt` so `krilld` serializes behind `preamble_gate` and
        // `delivery_lock`, confirms submit, and tracks turn/error state. Leave `/clear`,
        // TUI/local slash commands, non-bot sessions, and raw Terminal View untouched.
        if self.will_use_bot_chat_prompt_rpc(
            &dispatch.key,
            dispatch.opens_terminal,
            dispatch.local_slash,
            cx,
        ) && let Some(bot_id) = self.bound_bot_id_for_chat(&dispatch.key, cx)
            && let Some(rpc) = self.bot_rpc_on(&dispatch.key.0)
        {
            self.start_bot_chat_prompt_rpc(bot_id, rpc, dispatch, window.as_deref(), cx);
            return;
        }
        self.dispatch_pending_chat_prompt_via_pty(dispatch, window, cx);
    }

    pub(super) fn dispatch_pending_chat_prompt_via_pty(
        &mut self,
        mut dispatch: PendingDispatch,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        // Re-check paste safety here when falling back from `SendBotChatPrompt` (older daemon)
        // since upfront `plan_terminal_paste` was intentionally bypassed for Bot RPC routing.
        let live_modes = self
            .live
            .get(&dispatch.pane)
            .map_or(dispatch.modes, |live| live.pane.modes());
        dispatch.modes = live_modes;
        if dispatch.submitted_payload.contains(['\n', '\r'])
            && !dispatch.bytes.starts_with(b"\x1b[200~")
        {
            if let krill_app_core::security::PastePlan::Immediate(planned) = self
                .plan_terminal_paste(
                    dispatch.pane,
                    dispatch.submitted_payload.as_bytes(),
                    dispatch.modes,
                    cx,
                )
            {
                dispatch.bytes = planned;
            } else {
                self.chat.multiline_blocked.insert(dispatch.key.clone());
                self.transition_pending_to_review_required(
                    PendingReview {
                        key: &dispatch.key,
                        pending_id: dispatch.pending_id,
                        immediate_send_failure: true,
                    },
                    window,
                    cx,
                );
                return;
            }
        }
        let is_agy = self.chat_is_agy(&dispatch.key, cx);
        if dispatch
            .modes
            .contains(krill_proto::term_modes::Modes::BRACKETED_PASTE)
            || dispatch.submitted_payload.contains(['\n', '\r'])
        {
            let kind = if dispatch.opens_terminal {
                prompt::PromptKind::OpensTerminal
            } else if dispatch.local_slash {
                prompt::PromptKind::LocalSlash
            } else {
                prompt::PromptKind::Regular
            };
            self.start_chat_prompt(
                prompt::ChatPrompt {
                    pane: dispatch.pane,
                    session: dispatch.session,
                    pending_id: dispatch.pending_id,
                    submitted_payload: dispatch.submitted_payload,
                    bytes: dispatch.bytes,
                    kind,
                    steer: dispatch.steer,
                    is_agy,
                },
                window,
                cx,
            );
            return;
        }
        let baseline_queued = if is_agy {
            self.live.get(&dispatch.pane).map_or(0, |live| {
                krill_proto::screen::agy::count_queued_matches(
                    live.pane.screen(),
                    &dispatch.submitted_payload,
                )
                .count
            })
        } else {
            0
        };
        let initial_status = self.session_status(&dispatch.key, cx);
        dispatch.bytes.push(b'\r');
        if self.send_to_session(&dispatch.key, &dispatch.bytes, cx) {
            self.chat.prompt_failed.remove(&dispatch.key);
            self.chat.prompt_error_messages.remove(&dispatch.key);
            if !dispatch.local_slash
                && !dispatch.opens_terminal
                && let Some(log) = self.chat.logs.get_mut(&dispatch.key)
            {
                log.meta.rate_limited = false;
                log.rate_limited_account = None;
                log.rate_limit_account_switched = false;
            }
            if dispatch.opens_terminal || dispatch.local_slash {
                let origin = prompt::Origin {
                    pane: dispatch.pane,
                    session: dispatch.session,
                    host: dispatch.key.0.clone(),
                    target: self
                        .live
                        .get(&dispatch.pane)
                        .and_then(|live| live.target.clone()),
                    epoch: self.chat.logs.get(&dispatch.key).map_or(0, |log| log.epoch),
                    initial_status,
                };
                let Some(receipt) = self
                    .live
                    .get(&dispatch.pane)
                    .map(|live| live.pane.input_receipt())
                else {
                    self.transition_pending_to_review_required(
                        PendingReview {
                            key: &dispatch.key,
                            pending_id: dispatch.pending_id,
                            immediate_send_failure: true,
                        },
                        window,
                        cx,
                    );
                    cx.notify();
                    return;
                };
                match self.chat_prompt_delivery(&origin, receipt, cx) {
                    krill_proto::input::Delivery::Applied => {
                        self.confirm_pending_prompt(&dispatch.key, dispatch.pending_id);
                        if dispatch.opens_terminal {
                            self.switch_pane_to_terminal_opt(
                                dispatch.pane,
                                &dispatch.key,
                                window,
                                cx,
                            );
                        }
                    }
                    krill_proto::input::Delivery::Uncertain => {
                        self.transition_pending_to_review_required(
                            PendingReview {
                                key: &dispatch.key,
                                pending_id: dispatch.pending_id,
                                immediate_send_failure: false,
                            },
                            window,
                            cx,
                        );
                    }
                    krill_proto::input::Delivery::Pending => {
                        self.spawn_unbracketed_receipt_watcher(
                            origin,
                            dispatch.pending_id,
                            receipt,
                            dispatch.opens_terminal,
                            window.as_deref(),
                            cx,
                        );
                    }
                }
            } else {
                self.spawn_unbracketed_turn_watcher(
                    UnbracketedWatch {
                        key: dispatch.key,
                        pane: dispatch.pane,
                        session: dispatch.session,
                        pending_id: dispatch.pending_id,
                        submitted_payload: dispatch.submitted_payload,
                        steer: dispatch.steer,
                        is_agy,
                        baseline_queued,
                    },
                    initial_status,
                    window.as_deref(),
                    cx,
                );
            }
        } else {
            self.transition_pending_to_review_required(
                PendingReview {
                    key: &dispatch.key,
                    pending_id: dispatch.pending_id,
                    immediate_send_failure: true,
                },
                window,
                cx,
            );
        }
        cx.notify();
    }

    fn spawn_unbracketed_receipt_watcher(
        &mut self,
        origin: prompt::Origin,
        pending_id: u64,
        receipt: krill_proto::input::Receipt,
        switch_to_terminal: bool,
        window: Option<&Window>,
        cx: &mut Context<Self>,
    ) {
        let task_key = origin.key();
        let pane = origin.pane;
        let map_key = (task_key.clone(), pending_id);
        let win = window.map(Window::window_handle).or(self.window);
        let task = cx.spawn(async move |this, cx| {
            enum Step {
                Wait,
                Applied(bool),
                Failed,
            }
            for _ in 0..prompt::RECEIPT_POLLS {
                cx.background_executor().timer(prompt::POLL).await;
                let Ok(step) = this.update(cx, |this, cx| {
                    if !this.has_pending_prompt(&task_key, pending_id) {
                        return Step::Applied(false);
                    }
                    match this.chat_prompt_delivery(&origin, receipt, cx) {
                        krill_proto::input::Delivery::Applied => {
                            Step::Applied(this.chat_prompt_current(&origin, cx))
                        }
                        krill_proto::input::Delivery::Uncertain => Step::Failed,
                        krill_proto::input::Delivery::Pending => Step::Wait,
                    }
                }) else {
                    return;
                };
                match step {
                    Step::Wait => {}
                    Step::Applied(current) => {
                        prompt::update_with_optional_window(&this, win, cx, |this, window, cx| {
                            this.confirm_pending_prompt(&task_key, pending_id);
                            if current && switch_to_terminal {
                                this.switch_pane_to_terminal_opt(pane, &task_key, window, cx);
                            } else {
                                cx.notify();
                            }
                        });
                        return;
                    }
                    Step::Failed => break,
                }
            }
            prompt::update_with_optional_window(&this, win, cx, |this, window, cx| {
                this.transition_pending_to_review_required(
                    PendingReview {
                        key: &task_key,
                        pending_id,
                        immediate_send_failure: false,
                    },
                    window,
                    cx,
                );
            });
        });
        self.chat.turn_tasks.insert(map_key, task);
    }

    fn spawn_unbracketed_turn_watcher(
        &mut self,
        watch: UnbracketedWatch,
        initial_status: Option<(krill_proto::control::AgentState, u64)>,
        window: Option<&Window>,
        cx: &mut Context<Self>,
    ) {
        const POLL: Duration = Duration::from_millis(20);
        const TURN_POLLS: usize = 750;
        let task_key = watch.key;
        let pane = watch.pane;
        let session = watch.session;
        let pending_id = watch.pending_id;
        let submitted_payload = watch.submitted_payload;
        let steer = watch.steer;
        let is_agy = watch.is_agy;
        let baseline_queued = watch.baseline_queued;
        let origin_epoch = self
            .chat
            .pending_epochs
            .get(&(task_key.clone(), pending_id))
            .copied()
            .unwrap_or(0);
        let origin = prompt::Origin {
            pane,
            session,
            host: task_key.0.clone(),
            target: self.live.get(&pane).and_then(|live| live.target.clone()),
            epoch: origin_epoch,
            initial_status,
        };
        let win = window.map(Window::window_handle).or(self.window);
        let map_key = (task_key.clone(), pending_id);
        let task = cx.spawn(async move |this, cx| {
            enum Outcome {
                Confirmed,
                AgyQueued { send_immediately_hint: bool },
                Hidden,
                Detached,
                Failed,
                Wait,
            }
            for step in 0..TURN_POLLS {
                cx.background_executor().timer(POLL).await;
                let Ok(outcome) = this.update(cx, |this, cx| {
                    this.reconcile_pending_prompts_on_poll(&task_key);
                    if !this.has_pending_prompt(&task_key, pending_id) {
                        return Outcome::Confirmed;
                    }
                    #[cfg(test)]
                    {
                        if let Some(confirmed) = this.chat.prompt_confirmed {
                            if confirmed {
                                return Outcome::Confirmed;
                            }
                        } else if this.chat_prompt_turn_started(&task_key, initial_status, cx)
                            || (this.chat.send_input.is_some() && this.chat.poll_call.is_none())
                        {
                            return Outcome::Confirmed;
                        }
                    }
                    #[cfg(not(test))]
                    if this.chat_prompt_turn_started(&task_key, initial_status, cx) {
                        return Outcome::Confirmed;
                    }
                    let transport_current = this.chat_prompt_transport_current(&origin);
                    if transport_current
                        && is_agy
                        && let Some(qm) =
                            this.chat_agy_queued_match(&origin, &submitted_payload, baseline_queued)
                    {
                        return Outcome::AgyQueued {
                            send_immediately_hint: qm.send_immediately_hint,
                        };
                    }
                    if this.chat_prompt_view_detached(&origin, cx) {
                        return Outcome::Detached;
                    }
                    if this.chat_prompt_pane_hidden(&origin, cx) {
                        return Outcome::Hidden;
                    }
                    if !transport_current {
                        return Outcome::Failed;
                    }
                    if step % 5 == 0 {
                        this.poll_session_chat(pane, session, cx);
                    }
                    Outcome::Wait
                }) else {
                    return;
                };
                match outcome {
                    Outcome::Confirmed | Outcome::Detached => {
                        this.update(cx, |this, cx| {
                            this.confirm_pending_prompt(&task_key, pending_id);
                            cx.notify();
                        })
                        .ok();
                        return;
                    }
                    Outcome::Hidden => {
                        this.update(cx, |this, cx| {
                            this.mark_pending_prompt_queued(&task_key, pending_id, cx);
                        })
                        .ok();
                        return;
                    }
                    Outcome::AgyQueued {
                        send_immediately_hint,
                    } => {
                        this.update(cx, |this, cx| {
                            if steer
                                && send_immediately_hint
                                && this.chat_prompt_current(&origin, cx)
                            {
                                let _ = this.send_chat_prompt_input(
                                    pane,
                                    session,
                                    krill_proto::screen::agy::SEND_IMMEDIATELY_KEY,
                                    cx,
                                );
                            }
                            this.mark_pending_prompt_queued(&task_key, pending_id, cx);
                        })
                        .ok();
                        return;
                    }
                    Outcome::Failed => break,
                    Outcome::Wait => {}
                }
            }
            if steer {
                let stayed_working = this
                    .update(cx, |this, cx| {
                        if this.chat_prompt_transport_current(&origin)
                            && this.effective_chat_agent_state(&task_key, cx)
                                == krill_proto::control::AgentState::Working
                        {
                            this.mark_pending_prompt_queued(&task_key, pending_id, cx);
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                if stayed_working {
                    return;
                }
            }
            prompt::update_with_optional_window(&this, win, cx, |this, window, cx| {
                this.transition_pending_to_review_required(
                    PendingReview {
                        key: &task_key,
                        pending_id,
                        immediate_send_failure: false,
                    },
                    window,
                    cx,
                );
            });
        });
        self.chat.turn_tasks.insert(map_key, task);
    }

    fn record_pending_origin_meta(
        &mut self,
        key: &ChatKey,
        pending_id: u64,
        origin_was_working: bool,
    ) {
        let origin_at_ms = self
            .chat
            .logs
            .get(key)
            .and_then(|log| {
                log.items
                    .iter()
                    .filter_map(|it| work_run::item_epoch_ms(it))
                    .max()
            })
            .unwrap_or(0);
        let entry_key = (key.clone(), pending_id);
        if origin_at_ms > 0 {
            self.chat
                .pending_origin_at_ms
                .insert(entry_key.clone(), origin_at_ms);
        } else {
            self.chat.pending_origin_at_ms.remove(&entry_key);
        }
        let origin_was_working = origin_was_working
            || self.is_direct_bot_home(key)
                && (self
                    .bot_chat_state(key)
                    .is_some_and(|st| st.working || st.pending_prompt.is_some())
                    || self.chat.pending_prompts.get(key).is_some_and(|entries| {
                        entries.iter().any(|p| {
                            p.id != pending_id
                                && matches!(
                                    p.status,
                                    PendingStatus::Sending | PendingStatus::Submitted
                                )
                        })
                    }));
        if origin_was_working {
            self.chat
                .pending_origin_was_working
                .insert(entry_key.clone());
        } else {
            self.chat.pending_origin_was_working.remove(&entry_key);
        }
        self.chat.pending_saw_working.remove(&entry_key);
    }

    fn clear_pending_aux_state(&mut self, key: &ChatKey, pending_id: u64) {
        let entry_key = (key.clone(), pending_id);
        self.chat.pending_epochs.remove(&entry_key);
        self.chat.rebased_pending_prompts.remove(&entry_key);
        self.chat.pending_origin_at_ms.remove(&entry_key);
        self.chat.pending_origin_was_working.remove(&entry_key);
        self.chat.cancelling_pending_prompts.remove(&entry_key);
        self.chat.promoting_pending_prompts.remove(&entry_key);
        self.chat.pending_saw_working.remove(&entry_key);
        self.chat.turn_tasks.remove(&entry_key);
    }

    /// Marks an optimistic pending prompt as `Submitted` (delivered & confirmed by daemon
    /// `SendBotChatPrompt`, awaiting transcript echo without showing `"Queued"` badge — `P0-1`).
    pub(super) fn mark_pending_prompt_submitted(
        &mut self,
        key: &ChatKey,
        pending_id: u64,
        cx: &mut Context<Self>,
    ) {
        self.chat.prompt_tasks.remove(key);
        self.chat.turn_tasks.remove(&(key.clone(), pending_id));
        // Messages to a direct Home overlap: one arriving says nothing about one that failed.
        if !self.is_direct_bot_home(key) {
            self.chat.prompt_failed.remove(key);
            self.chat.prompt_error_messages.remove(key);
        }
        if let Some(entries) = self.chat.pending_prompts.get_mut(key)
            && let Some(entry) = entries.iter_mut().find(|p| p.id == pending_id)
            && entry.status != PendingStatus::Submitted
        {
            entry.status = PendingStatus::Submitted;
            self.chat.pending_revision = self.chat.pending_revision.wrapping_add(1);
        }
        cx.notify();
    }

    pub(super) fn mark_pending_prompt_queued(
        &mut self,
        key: &ChatKey,
        pending_id: u64,
        cx: &mut Context<Self>,
    ) {
        self.chat.prompt_tasks.remove(key);
        self.chat.turn_tasks.remove(&(key.clone(), pending_id));
        self.chat.prompt_failed.remove(key);
        self.chat.prompt_error_messages.remove(key);
        if let Some(entries) = self.chat.pending_prompts.get_mut(key)
            && let Some(entry) = entries.iter_mut().find(|p| p.id == pending_id)
            && entry.status != PendingStatus::Queued
        {
            entry.status = PendingStatus::Queued;
            self.chat.pending_revision = self.chat.pending_revision.wrapping_add(1);
        }
        cx.notify();
    }

    pub(super) fn has_pending_prompt(&self, key: &ChatKey, pending_id: u64) -> bool {
        self.chat
            .pending_prompts
            .get(key)
            .is_some_and(|list| list.iter().any(|p| p.id == pending_id))
    }

    pub(super) fn confirm_pending_prompt(&mut self, key: &ChatKey, pending_id: u64) {
        self.clear_pending_aux_state(key, pending_id);
        if self
            .chat
            .copied_pending
            .as_ref()
            .is_some_and(|(k, id, _)| k == key && *id == pending_id)
        {
            self.chat.copied_pending = None;
            self.chat.copied_pending_timer = None;
        }
        let mut removed = false;
        if let Some(entries) = self.chat.pending_prompts.get_mut(key) {
            let before = entries.len();
            entries.retain(|p| p.id != pending_id);
            removed = entries.len() != before;
            if entries.is_empty() {
                self.chat.pending_prompts.remove(key);
            }
        }
        if removed {
            self.chat.pending_revision = self.chat.pending_revision.wrapping_add(1);
        }
    }

    #[cfg_attr(
        not(test),
        expect(
            clippy::unused_self,
            reason = "test builds read self.chat.now_override"
        )
    )]
    pub(super) fn chat_now_epoch_ms(&self) -> u64 {
        let system_now_ms = || {
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        };
        #[cfg(test)]
        {
            self.chat
                .now_override
                .map_or_else(system_now_ms, |s| s.saturating_mul(1_000))
        }
        #[cfg(not(test))]
        {
            system_now_ms()
        }
    }

    pub(super) fn reconcile_pending_prompts_on_poll(&mut self, key: &ChatKey) {
        self.reconcile_pending_prompts_on_poll_with_state(key, None);
    }

    pub(super) fn reconcile_pending_prompts_on_poll_with_state(
        &mut self,
        key: &ChatKey,
        agent_state: Option<krill_proto::control::AgentState>,
    ) {
        const SUBMITTED_UNBOUND_TIMEOUT_MS: u64 = 120_000;
        let now_ms = self.chat_now_epoch_ms();
        let direct = self.is_direct_bot_home(key);
        // The turn that waiting messages stood below is over, and its Home takes them in order.
        let direct_idle = direct
            && matches!(
                agent_state,
                Some(
                    krill_proto::control::AgentState::Done
                        | krill_proto::control::AgentState::Unknown
                )
            )
            && self.chat_bot(key).is_some_and(|bot| !bot.paused);
        let Some(log) = self.chat.logs.get_mut(key) else {
            return;
        };
        log.direct_idle_since_ms = direct_idle.then(|| log.direct_idle_since_ms.unwrap_or(now_ms));
        let log_bound = log.bound;
        let Some(entries) = self.chat.pending_prompts.get_mut(key) else {
            return;
        };
        if entries.is_empty() {
            return;
        }
        let is_remote = key.0.is_remote();
        let mut matched_ids = Vec::new();
        let mut matched_positions: Vec<(usize, usize)> = Vec::new();
        if log_bound {
            for (entry_idx, entry) in entries.iter().enumerate() {
                let entry_key = (key.clone(), entry.id);
                if self.chat.pending_epochs.get(&entry_key) != Some(&log.epoch) {
                    continue;
                }
                let rebased = self.chat.rebased_pending_prompts.contains(&entry_key);
                let origin_at_ms = self
                    .chat
                    .pending_origin_at_ms
                    .get(&entry_key)
                    .copied()
                    .unwrap_or(0);
                let target_norm = normalized(&entry.submitted_payload);
                let target_unbracketed = normalized_unbracketed(&entry.submitted_payload);
                let target_bounded = (entry.submitted_payload.len()
                    > krill_proto::agent_history::MAX_CHAT_TEXT)
                    .then(|| {
                        let mut end = krill_proto::agent_history::MAX_CHAT_TEXT;
                        while end > 0 && !entry.submitted_payload.is_char_boundary(end) {
                            end = end.saturating_sub(1);
                        }
                        normalized(entry.submitted_payload.get(..end).unwrap_or_default())
                    });
                let (display_imgs, display_body) =
                    extract_leading_local_image_paths(&entry.display_text);
                let clean_display_raw =
                    strip_chat_image_markers(&krill_proto::git::clean_user_prompt(&display_body));
                let clean_display = normalized(&clean_display_raw);
                let clean_display_unbracketed = normalized_unbracketed(&clean_display_raw);
                let (payload_imgs, payload_body) =
                    extract_leading_local_image_paths(&entry.submitted_payload);
                let clean_payload_raw =
                    strip_chat_image_markers(&krill_proto::git::clean_user_prompt(&payload_body));
                let clean_payload = normalized(&clean_payload_raw);
                let clean_payload_unbracketed = normalized_unbracketed(&clean_payload_raw);
                let entry_has_images = entry.attachments.iter().any(|a| a.is_image)
                    || !display_imgs.is_empty()
                    || !payload_imgs.is_empty()
                    || !find_chat_image_marker_ranges(&entry.display_text).is_empty()
                    || entry.display_text.contains("[Image #");
                let found_abs = log.items.iter().enumerate().find_map(|(i, item)| {
                    let abs_idx = log.base_index.saturating_add(i);
                    // G3: Never compare a remote host's `item.at` directly against local Mac
                    // `entry.submitted_at_ms`; anchor rebased comparisons to same-host `origin_at_ms`.
                    let time_ok = if !rebased {
                        true
                    } else if origin_at_ms > 0 {
                        work_run::item_epoch_ms(item).is_none_or(|ts| ts >= origin_at_ms)
                    } else if !is_remote && entry.submitted_at_ms > 0 {
                        work_run::item_epoch_ms(item)
                            .is_none_or(|ts| ts.saturating_add(5_000) >= entry.submitted_at_ms)
                    } else {
                        true
                    };
                    if abs_idx < entry.origin_item
                        || !time_ok
                        || log.consumed_user_indices.contains(&abs_idx)
                        || item.kind != ChatItemKind::User
                    {
                        return None;
                    }
                    // P0-1: Strip Claude `<pasted_content id="...">...</pasted_content id="...">`
                    // BEFORE `strip_launch_preamble` so bracketed multiline prompts match 100%,
                    // and also tolerate `" | "` <-> `"\n"` flattened unbracketed submits.
                    let paste_unwrapped = work_run::unwrap_claude_pasted_content(&item.text);
                    let unwrapped = krill_proto::bots::strip_launch_preamble(&paste_unwrapped)
                        .unwrap_or(&paste_unwrapped);
                    let norm = normalized(unwrapped);
                    let norm_unbracketed = normalized_unbracketed(unwrapped);
                    let (_, item_body) = extract_leading_local_image_paths(unwrapped);
                    let clean_item_raw =
                        strip_chat_image_markers(&krill_proto::git::clean_user_prompt(&item_body));
                    let clean_item = normalized(&clean_item_raw);
                    let clean_item_unbracketed = normalized_unbracketed(&clean_item_raw);
                    let item_has_images = !item.file_path.is_empty()
                        || !find_chat_image_marker_ranges(unwrapped).is_empty()
                        || unwrapped.contains("[Image #");
                    let matched = norm == target_norm
                        || norm_unbracketed == target_unbracketed
                        || target_bounded.as_ref().is_some_and(|b| norm == *b)
                        || (!clean_display.is_empty()
                            && (clean_item == clean_display
                                || clean_item_unbracketed == clean_display_unbracketed))
                        || (!clean_payload.is_empty()
                            && (clean_item == clean_payload
                                || clean_item_unbracketed == clean_payload_unbracketed))
                        || (clean_display.is_empty()
                            && clean_item.is_empty()
                            && entry_has_images
                            && item_has_images);
                    matched.then_some(abs_idx)
                });
                if let Some(abs_idx) = found_abs {
                    log.consumed_user_indices.insert(abs_idx);
                    if entry.submitted_at_ms > 0
                        && !is_remote
                        && let Some(rel) = abs_idx.checked_sub(log.base_index)
                        && log
                            .items
                            .get(rel)
                            .is_some_and(|item| item.at.trim().is_empty())
                    {
                        log.observed_user_at_ms
                            .insert(abs_idx, entry.submitted_at_ms);
                        log.cached_feed = None;
                    }
                    matched_ids.push(entry.id);
                    matched_positions.push((entry_idx, abs_idx));
                }
            }
        }
        if direct_idle
            && let Some(next) = entries
                .iter()
                .find(|p| p.status != PendingStatus::ReviewRequired && !matched_ids.contains(&p.id))
        {
            self.chat
                .pending_origin_was_working
                .remove(&(key.clone(), next.id));
        }
        let mut unplaced_ids = Vec::new();
        // P0-1 / S-10: Evict stale `Submitted` and `Queued` entries on newer `User`/`Assistant`
        // turns (when bound), or when the session completes a turn (`Working -> Done`/`Waiting`/
        // `Unknown`) even when `!log.bound`, plus a bounded timeout for unbound `Submitted` cards.
        for (entry_idx, entry) in entries.iter().enumerate() {
            if !matches!(
                entry.status,
                PendingStatus::Queued | PendingStatus::Submitted
            ) || matched_ids.contains(&entry.id)
            {
                continue;
            }
            if direct {
                // krilld writes a row for every message it ran, in any order, so only its own row
                // settles a bubble. One an idle bot still has no row for never arrived.
                if log.direct_idle_since_ms.is_some_and(|idle| {
                    now_ms.saturating_sub(idle.max(entry.submitted_at_ms))
                        >= SUBMITTED_UNBOUND_TIMEOUT_MS
                }) {
                    unplaced_ids.push(entry.id);
                }
                continue;
            }
            let entry_key = (key.clone(), entry.id);
            let rebased = self.chat.rebased_pending_prompts.contains(&entry_key);
            let origin_at_ms = self
                .chat
                .pending_origin_at_ms
                .get(&entry_key)
                .copied()
                .unwrap_or(0);
            let origin_was_working = self.chat.pending_origin_was_working.contains(&entry_key);
            let saw_working = self.chat.pending_saw_working.contains(&entry_key);
            let can_evict_on_assistant =
                entry.status == PendingStatus::Submitted || !origin_was_working;
            let superseded_by_later_match = matched_positions
                .iter()
                .any(|&(later_idx, _)| later_idx > entry_idx);
            let (superseded_by_later_user, superseded_by_assistant) = if log_bound {
                let later_user = log.items.iter().enumerate().any(|(i, item)| {
                    let abs_idx = log.base_index.saturating_add(i);
                    if abs_idx < entry.origin_item
                        || item.kind != ChatItemKind::User
                        || work_run::parse_inbound_notice(&item.text).is_some()
                        || bot_rows::is_orchestration_mail_prompt(&item.text)
                        || work_run::is_context_cleared_marker(&item.text)
                    {
                        return false;
                    }
                    if origin_at_ms > 0 {
                        work_run::item_epoch_ms(item).is_some_and(|ts| ts > origin_at_ms)
                    } else if !is_remote && entry.submitted_at_ms > 0 {
                        work_run::item_epoch_ms(item)
                            .is_some_and(|ts| ts >= entry.submitted_at_ms.saturating_add(5_000))
                    } else {
                        false
                    }
                });
                let mut saw_user_after_origin = false;
                let mut has_assistant_after_origin = false;
                let mut has_user_then_assistant_after_origin = false;
                for (i, item) in log.items.iter().enumerate() {
                    let abs_idx = log.base_index.saturating_add(i);
                    if abs_idx < entry.origin_item {
                        continue;
                    }
                    if rebased
                        && origin_at_ms > 0
                        && work_run::item_epoch_ms(item).is_some_and(|ts| ts <= origin_at_ms)
                    {
                        continue;
                    }
                    if item.kind == ChatItemKind::User
                        && work_run::parse_inbound_notice(&item.text).is_none()
                        && !bot_rows::is_orchestration_mail_prompt(&item.text)
                        && !work_run::is_context_cleared_marker(&item.text)
                    {
                        saw_user_after_origin = true;
                    } else if item.kind == ChatItemKind::Assistant && !item.text.trim().is_empty() {
                        has_assistant_after_origin = true;
                        if saw_user_after_origin {
                            has_user_then_assistant_after_origin = true;
                        }
                    }
                }
                let by_assistant = has_user_then_assistant_after_origin
                    || (has_assistant_after_origin
                        && can_evict_on_assistant
                        && (!rebased || origin_at_ms > 0));
                (later_user, by_assistant)
            } else {
                (false, false)
            };
            let superseded_by_completed_turn = saw_working
                && can_evict_on_assistant
                && matches!(
                    agent_state,
                    Some(
                        krill_proto::control::AgentState::Done
                            | krill_proto::control::AgentState::Waiting
                            | krill_proto::control::AgentState::Unknown
                    )
                );
            let unbound_submitted_timed_out = !log_bound
                && entry.status == PendingStatus::Submitted
                && entry.submitted_at_ms > 0
                && now_ms.saturating_sub(entry.submitted_at_ms) >= SUBMITTED_UNBOUND_TIMEOUT_MS
                && agent_state != Some(krill_proto::control::AgentState::Working);
            if superseded_by_later_match
                || superseded_by_later_user
                || superseded_by_assistant
                || superseded_by_completed_turn
                || unbound_submitted_timed_out
            {
                matched_ids.push(entry.id);
            }
        }
        for entry in entries.iter_mut() {
            if unplaced_ids.contains(&entry.id) {
                entry.status = PendingStatus::ReviewRequired;
                self.chat.pending_revision = self.chat.pending_revision.wrapping_add(1);
            }
        }
        if matched_ids.is_empty() {
            return;
        }
        entries.retain(|entry| !matched_ids.contains(&entry.id));
        if entries.is_empty() {
            self.chat.pending_prompts.remove(key);
        }
        for id in matched_ids {
            self.clear_pending_aux_state(key, id);
            if self
                .chat
                .copied_pending
                .as_ref()
                .is_some_and(|(k, pid, _)| k == key && *pid == id)
            {
                self.chat.copied_pending = None;
                self.chat.copied_pending_timer = None;
            }
        }
        self.chat.pending_revision = self.chat.pending_revision.wrapping_add(1);
    }

    pub(super) fn transition_pending_to_review_required(
        &mut self,
        review: PendingReview<'_>,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let PendingReview {
            key,
            pending_id,
            immediate_send_failure,
        } = review;
        self.chat.turn_tasks.remove(&(key.clone(), pending_id));
        if !self.has_pending_prompt(key, pending_id) {
            return;
        }
        let input_empty = self
            .chat
            .inputs
            .get(key)
            .is_none_or(|(inp, _)| inp.read(cx).value().is_empty());
        let attachments_empty = self
            .chat
            .draft_attachments
            .get(key)
            .is_none_or(Vec::is_empty);

        if input_empty
            && attachments_empty
            && let Some(window) = window
        {
            let removed = self.chat.pending_prompts.get_mut(key).and_then(|entries| {
                let pos = entries.iter().position(|p| p.id == pending_id)?;
                Some(entries.remove(pos))
            });
            if self
                .chat
                .pending_prompts
                .get(key)
                .is_some_and(Vec::is_empty)
            {
                self.chat.pending_prompts.remove(key);
            }
            self.clear_pending_aux_state(key, pending_id);
            if let Some(entry) = removed {
                let restored_images = !entry.attachments.is_empty();
                if restored_images {
                    self.chat.image_tokens.remove(key);
                    self.chat
                        .draft_attachments
                        .insert(key.clone(), entry.attachments);
                }
                if !entry.display_text.is_empty() {
                    if let Some(trig) = catalog::detect_autocomplete_trigger(
                        &entry.display_text,
                        entry.display_text.len(),
                    ) {
                        self.chat
                            .autocomplete
                            .entry(key.clone())
                            .or_default()
                            .dismissed = Some((trig.kind, trig.replace_range.start, trig.query));
                    }
                    let input = self.ensure_chat_input(key.clone(), window, cx);
                    let restored_text = entry.display_text;
                    input.update(cx, |state, cx| state.set_value(restored_text, window, cx));
                    if restored_images {
                        self.sync_chat_image_tokens(key, &input, window, cx);
                    }
                } else if restored_images {
                    let input = self.ensure_chat_input(key.clone(), window, cx);
                    self.sync_chat_image_tokens(key, &input, window, cx);
                }
                self.chat.pending_revision = self.chat.pending_revision.wrapping_add(1);
            }
            if immediate_send_failure {
                self.chat.prompt_failed.insert(key.clone());
            } else {
                self.chat.prompt_review.insert(key.clone());
            }
            cx.notify();
            return;
        }

        if let Some(entries) = self.chat.pending_prompts.get_mut(key)
            && let Some(entry) = entries.iter_mut().find(|p| p.id == pending_id)
            && entry.status != PendingStatus::ReviewRequired
        {
            entry.status = PendingStatus::ReviewRequired;
            self.chat.pending_revision = self.chat.pending_revision.wrapping_add(1);
        }
        if immediate_send_failure {
            self.chat.prompt_failed.insert(key.clone());
        }
        cx.notify();
    }

    /// Dismisses a stuck `ReviewRequired` pending card without retrying or `/clear` (CHAT-26).
    pub(super) fn dismiss_pending_chat_prompt(
        &mut self,
        key: &ChatKey,
        pending_id: u64,
        cx: &mut Context<Self>,
    ) {
        let mut removed = false;
        if let Some(entries) = self.chat.pending_prompts.get_mut(key) {
            let before = entries.len();
            entries.retain(|p| p.id != pending_id);
            removed = entries.len() != before;
        }
        if self
            .chat
            .pending_prompts
            .get(key)
            .is_some_and(Vec::is_empty)
        {
            self.chat.pending_prompts.remove(key);
        }
        if removed {
            self.clear_pending_aux_state(key, pending_id);
            let any_review = self.chat.pending_prompts.get(key).is_some_and(|entries| {
                entries
                    .iter()
                    .any(|p| p.status == PendingStatus::ReviewRequired)
            });
            if !any_review {
                self.chat.prompt_review.remove(key);
                self.chat.prompt_failed.remove(key);
                self.chat.prompt_error_messages.remove(key);
            }
            self.chat.pending_revision = self.chat.pending_revision.wrapping_add(1);
            cx.notify();
        }
    }

    /// Requests cancellation of a follow-up prompt currently waiting in the daemon's queue
    /// beneath an active Home turn.
    pub(super) fn cancel_queued_bot_prompt(
        &mut self,
        key: &ChatKey,
        pending_id: u64,
        cx: &mut Context<Self>,
    ) {
        let entry_key = (key.clone(), pending_id);
        if self.chat.cancelling_pending_prompts.contains(&entry_key)
            || self.chat.promoting_pending_prompts.contains(&entry_key)
        {
            return;
        }
        let Some(bot_id) = self.bound_bot_id_for_chat(key, cx) else {
            return;
        };
        let Some(rpc) = self.bot_rpc_on(&key.0) else {
            return;
        };
        let Some(prompt) = self.chat.pending_prompts.get(key).and_then(|entries| {
            entries
                .iter()
                .find(|p| p.id == pending_id && p.status == PendingStatus::Submitted)
                .map(|p| {
                    if p.submitted_payload.trim().is_empty() {
                        p.display_text.clone()
                    } else {
                        p.submitted_payload.clone()
                    }
                })
        }) else {
            return;
        };
        self.chat
            .cancelling_pending_prompts
            .insert(entry_key.clone());
        cx.notify();

        let task_key = key.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    krill_bots_ui::bots::rpc::cancel_queued_prompt(&rpc, bot_id, task_key.1, prompt)
                })
                .await;
            this.update(cx, |this, cx| {
                // `pending_id` is globally unique across chats; clearing by (host, pending_id)
                // handles session rebinds that happened while the cancel RPC was in flight.
                let active_key = if this
                    .chat
                    .pending_prompts
                    .get(&entry_key.0)
                    .is_some_and(|entries| entries.iter().any(|p| p.id == pending_id))
                {
                    entry_key.0.clone()
                } else {
                    this.chat
                        .pending_prompts
                        .iter()
                        .find_map(|((h, sid), entries)| {
                            (*h == entry_key.0.0 && entries.iter().any(|p| p.id == pending_id))
                                .then(|| (h.clone(), *sid))
                        })
                        .unwrap_or_else(|| entry_key.0.clone())
                };
                this.chat
                    .cancelling_pending_prompts
                    .retain(|((h, _), id)| !(*h == entry_key.0.0 && *id == pending_id));
                match result {
                    Ok(()) => {
                        this.dismiss_pending_chat_prompt(&active_key, pending_id, cx);
                    }
                    Err(krill_bots_ui::bots::rpc::CancelQueuedError::NotQueued) => {
                        this.notice = Some(ctext::PENDING_CANCEL_ALREADY_RUNNING.get().to_owned());
                        let panes = this.visible_chat_panes(cx);
                        for (pane, session) in panes {
                            if session == active_key.1 && *this.layout.host(pane) == active_key.0 {
                                this.poll_session_chat(pane, session, cx);
                            }
                        }
                        cx.notify();
                    }
                    Err(krill_bots_ui::bots::rpc::CancelQueuedError::Unsupported) => {
                        this.notice = Some(ctext::PENDING_CANCEL_DAEMON_OUTDATED.get().to_owned());
                        cx.notify();
                    }
                    Err(krill_bots_ui::bots::rpc::CancelQueuedError::Failed(msg)) => {
                        this.notice = Some(msg);
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// Requests promoting a follow-up prompt currently waiting in the daemon's queue directly
    /// into its own parallel work, bypassing same-folder write serialization.
    pub(super) fn promote_queued_bot_prompt(
        &mut self,
        key: &ChatKey,
        pending_id: u64,
        cx: &mut Context<Self>,
    ) {
        let entry_key = (key.clone(), pending_id);
        if self.chat.promoting_pending_prompts.contains(&entry_key)
            || self.chat.cancelling_pending_prompts.contains(&entry_key)
        {
            return;
        }
        let Some(bot_id) = self.bound_bot_id_for_chat(key, cx) else {
            return;
        };
        let Some(rpc) = self.bot_rpc_on(&key.0) else {
            return;
        };
        let Some(prompt) = self.chat.pending_prompts.get(key).and_then(|entries| {
            entries
                .iter()
                .find(|p| p.id == pending_id && p.status == PendingStatus::Submitted)
                .map(|p| {
                    if p.submitted_payload.trim().is_empty() {
                        p.display_text.clone()
                    } else {
                        p.submitted_payload.clone()
                    }
                })
        }) else {
            return;
        };
        self.chat
            .promoting_pending_prompts
            .insert(entry_key.clone());
        cx.notify();

        let task_key = key.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    krill_bots_ui::bots::rpc::promote_queued_prompt(
                        &rpc, bot_id, task_key.1, prompt,
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                // Clear by (host, pending_id) to stay accurate across session rebinds during RPC.
                let active_key = if this
                    .chat
                    .pending_prompts
                    .get(&entry_key.0)
                    .is_some_and(|entries| entries.iter().any(|p| p.id == pending_id))
                {
                    entry_key.0.clone()
                } else {
                    this.chat
                        .pending_prompts
                        .iter()
                        .find_map(|((h, sid), entries)| {
                            (*h == entry_key.0.0 && entries.iter().any(|p| p.id == pending_id))
                                .then(|| (h.clone(), *sid))
                        })
                        .unwrap_or_else(|| entry_key.0.clone())
                };
                this.chat
                    .promoting_pending_prompts
                    .retain(|((h, _), id)| !(*h == entry_key.0.0 && *id == pending_id));
                let poll_chat_and_items = |this: &mut Self, cx: &mut Context<Self>| {
                    this.reread_bot_items(&active_key.0);
                    let panes = this.visible_chat_panes(cx);
                    for (pane, session) in panes {
                        if session == active_key.1 && *this.layout.host(pane) == active_key.0 {
                            this.poll_session_chat(pane, session, cx);
                        }
                    }
                };
                match result {
                    Ok(_) => {
                        this.dismiss_pending_chat_prompt(&active_key, pending_id, cx);
                        poll_chat_and_items(this, cx);
                        cx.notify();
                    }
                    Err(krill_bots_ui::bots::rpc::PromoteQueuedError::AlreadyStarted) => {
                        this.notice = Some(ctext::PENDING_PROMOTE_ALREADY_STARTED.get().to_owned());
                        poll_chat_and_items(this, cx);
                        cx.notify();
                    }
                    Err(krill_bots_ui::bots::rpc::PromoteQueuedError::Unsupported) => {
                        this.notice = Some(ctext::PENDING_PROMOTE_DAEMON_OUTDATED.get().to_owned());
                        cx.notify();
                    }
                    Err(krill_bots_ui::bots::rpc::PromoteQueuedError::Failed(msg)) => {
                        this.notice = Some(msg);
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn retry_pending_chat_prompt(
        &mut self,
        key: &ChatKey,
        pending_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.chat.prompt_tasks.contains_key(key)
            || self.chat_submit_blocked_reason(key, cx).is_some()
            || self.is_chat_without_agent(key, cx)
        {
            return;
        }
        let Some((submitted_payload, no_attachments)) =
            self.chat.pending_prompts.get(key).and_then(|entries| {
                entries
                    .iter()
                    .find(|p| p.id == pending_id && p.status == PendingStatus::ReviewRequired)
                    .map(|p| (p.submitted_payload.clone(), p.attachments.is_empty()))
            })
        else {
            return;
        };
        let Some(pane) = self.chat_pane(key) else {
            return;
        };
        let agent = self.chat_agent_id(key, cx);
        if no_attachments && catalog::is_clear_slash_command_for_agent(&agent, &submitted_payload) {
            self.execute_chat_clear(key, pane, Some(window), cx);
            return;
        }
        // CHAT-26: if the agent is currently `Working`, queue the retried prompt instead of writing
        // directly to the busy PTY.
        if self.effective_chat_agent_state(key, cx) == krill_proto::control::AgentState::Working
            && !self.is_direct_bot_home(key)
        {
            let removed = self.chat.pending_prompts.get_mut(key).and_then(|entries| {
                let pos = entries.iter().position(|p| p.id == pending_id)?;
                Some(entries.remove(pos))
            });
            if self
                .chat
                .pending_prompts
                .get(key)
                .is_some_and(Vec::is_empty)
            {
                self.chat.pending_prompts.remove(key);
            }
            if let Some(entry) = removed {
                self.clear_pending_aux_state(key, pending_id);
                self.chat.prompt_failed.remove(key);
                self.chat.prompt_error_messages.remove(key);
                self.chat.prompt_review.remove(key);
                self.chat
                    .logs
                    .entry(key.clone())
                    .or_default()
                    .queued_prompts
                    .push_back(QueuedChatPrompt {
                        id: entry.id,
                        display_text: entry.display_text,
                        submitted_payload: entry.submitted_payload,
                        attachments: entry.attachments,
                    });
                self.chat.pending_revision = self.chat.pending_revision.wrapping_add(1);
                cx.notify();
            }
            return;
        }
        let session = key.1;
        let modes = self
            .live
            .get(&pane)
            .map_or_else(Default::default, |live| live.pane.modes());
        let (origin_epoch, origin_item, opens_terminal, local_slash) =
            self.pending_prompt_meta(key, &submitted_payload, no_attachments, cx);
        let bytes = if self.will_use_bot_chat_prompt_rpc(key, opens_terminal, local_slash, cx) {
            submitted_payload.as_bytes().to_vec()
        } else {
            let krill_app_core::security::PastePlan::Immediate(bytes) =
                self.plan_terminal_paste(pane, submitted_payload.as_bytes(), modes, cx)
            else {
                self.chat.multiline_blocked.insert(key.clone());
                cx.notify();
                return;
            };
            bytes
        };
        self.chat.multiline_blocked.remove(key);
        if let Some(entries) = self.chat.pending_prompts.get_mut(key)
            && let Some(entry) = entries.iter_mut().find(|p| p.id == pending_id)
        {
            entry.origin_item = origin_item;
            entry.status = PendingStatus::Sending;
        }
        self.chat
            .pending_epochs
            .insert((key.clone(), pending_id), origin_epoch);
        self.record_pending_origin_meta(key, pending_id, false);
        self.chat.pending_revision = self.chat.pending_revision.wrapping_add(1);
        self.chat.prompt_failed.remove(key);
        self.chat.prompt_error_messages.remove(key);
        self.chat.prompt_review.remove(key);
        self.dispatch_pending_chat_prompt(
            PendingDispatch {
                key: key.clone(),
                pane,
                session,
                pending_id,
                submitted_payload,
                bytes,
                modes,
                opens_terminal,
                local_slash,
                steer: false,
            },
            Some(window),
            cx,
        );
    }

    pub(super) fn stage_chat_attachments(
        &mut self,
        key: &ChatKey,
        attachments: Vec<DraftAttachment>,
        cx: &mut Context<Self>,
    ) {
        if attachments.is_empty() {
            return;
        }
        self.chat.prompt_review.remove(key);
        let list = self.chat.draft_attachments.entry(key.clone()).or_default();
        let mut capped = false;
        for att in attachments {
            if list.iter().any(|existing| existing.path == att.path) {
                continue;
            }
            if list.len() >= MAX_DRAFT_ATTACHMENTS {
                capped = true;
                break;
            }
            if att.is_image
                && let Some(local) = &att.preview_path
            {
                self.chat
                    .images
                    .register_remote_preview(att.path.clone(), local.clone());
            }
            list.push(att);
        }
        if capped {
            self.notice = Some(
                ctext::ATTACH_LIMIT_EXCEEDED
                    .format(&[("limit", &MAX_DRAFT_ATTACHMENTS.to_string())]),
            );
        }
        cx.notify();
    }

    /// Not now (`created: None`) or the bot made from a proposal, recorded on the proposal.
    pub(super) fn resolve_bot_offer(
        &mut self,
        key: &ChatKey,
        offer_id: &str,
        created: Option<krill_proto::bots::BotId>,
        cx: &mut Context<Self>,
    ) {
        let Some(rpc) = self.bot_rpc_on(&key.0) else {
            return;
        };
        let host = key.0.clone();
        let request = krill_proto::bots::BotRpcRequest::ResolveBotOffer {
            offer_id: offer_id.to_owned(),
            created,
        };
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { krill_bots_ui::bots::rpc::call_checked(&rpc, &request) })
                .await;
            this.update(cx, |this, cx| {
                if let Err(err) = res {
                    this.notice = Some(err);
                }
                // Read the cards again now rather than on the next refresh.
                this.chat.bot_notes.retain(|(h, _), _| h != &host);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Create bot on a proposal: a bot with its name, its purpose as its SOUL.md line, the
    /// proposer's agent, and the card's mascot (Orca's create offer).
    pub(super) fn create_offered_bot(
        &mut self,
        key: &ChatKey,
        offer: &krill_proto::bots::BotOffer,
        cx: &mut Context<Self>,
    ) {
        let Some(rpc) = self.bot_rpc_on(&key.0) else {
            return;
        };
        if !self.chat.creating_offers.insert(offer.offer_id.clone()) {
            return;
        }
        cx.notify();
        let host = key.0.clone();
        let agent_id = self
            .chat_bot(key)
            .map_or_else(|| "claude".to_owned(), |bot| bot.agent_id.clone());
        let params = krill_proto::bots::CreateBotParams {
            name: offer.name.clone(),
            agent_id,
            description: offer.purpose.clone(),
            emoji: None,
            avatar: view::offer_mascot(offer),
            model: None,
            effort: None,
            permission_mode: None,
            workspace: None,
            template_id: None,
            initial_soul: Some(format!("# {}\n\n{}\n", offer.name, offer.purpose)),
            can_orchestrate_bots: None,
        };
        let offer_id = offer.offer_id.clone();
        let done_offer_id = offer_id.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let request = krill_proto::bots::BotRpcRequest::CreateBot(Box::new(params));
                    let bot = match krill_bots_ui::bots::rpc::call_checked(&rpc, &request)? {
                        krill_proto::bots::BotRpcResponse::Bot(bot) => bot.id,
                        other => {
                            return Err(
                                krill_app_core::i18n::catalog::bots::ERR_UNEXPECTED_RESPONSE
                                    .format(&[("detail", &format!("CreateBot: {other:?}"))]),
                            );
                        }
                    };
                    krill_bots_ui::bots::rpc::call_checked(
                        &rpc,
                        &krill_proto::bots::BotRpcRequest::ResolveBotOffer {
                            offer_id,
                            created: Some(bot.clone()),
                        },
                    )?;
                    Ok(bot)
                })
                .await;
            this.update(cx, |this, cx| {
                this.chat.creating_offers.remove(&done_offer_id);
                if let Err(err) = res {
                    this.notice = Some(err);
                }
                this.chat.bot_notes.retain(|(h, _), _| h != &host);
                this.refresh_bots_for_host(&host, true, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Puts a chip for each newly attached image at the caret (Orca inserts the image reference
    /// where you paste). A chip is put once; deleting it leaves the image attached.
    pub(super) fn sync_chat_image_tokens(
        &mut self,
        key: &ChatKey,
        input: &gpui::Entity<TextareaState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let images: Vec<std::path::PathBuf> = self
            .chat
            .draft_attachments
            .get(key)
            .map(|list| {
                list.iter()
                    .filter(|a| a.is_image)
                    .map(|a| a.path.clone())
                    .collect()
            })
            .unwrap_or_default();
        let placed = self.chat.image_tokens.entry(key.clone()).or_default();
        placed.retain(|path| images.contains(path));
        for (ix, path) in images.iter().enumerate() {
            if placed.contains(path) {
                continue;
            }
            let number = (ix + 1).to_string();
            let token_id = format!("{IMAGE_TOKEN_PREFIX}{}", path.display());
            let token = gpui_component::input::InlineToken::new(
                token_id.clone(),
                format!("[Image #{number}]"),
            )
            .with_label(ctext::IMAGE_NUMBER.format(&[("number", &number)]));
            let inserted = input.update(cx, |state, cx| {
                let existing = state
                    .tokens()
                    .iter()
                    .find(|span| span.token().id().as_ref() == token_id.as_str())
                    .map(gpui_component::input::InlineTokenSpan::range);
                match existing {
                    Some(range) => state
                        .replace_range_with_token(range, token, window, cx)
                        .is_ok(),
                    None => state.replace_with_token(token, window, cx).is_ok(),
                }
            });
            if inserted {
                placed.insert(path.clone());
            }
        }
        if placed.is_empty() {
            self.chat.image_tokens.remove(key);
        }
    }

    pub(super) fn remove_chat_attachment(
        &mut self,
        key: &ChatKey,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        self.chat.prompt_review.remove(key);
        if let Some(list) = self.chat.draft_attachments.get_mut(key) {
            if index < list.len() {
                list.remove(index);
            }
            if list.is_empty() {
                self.chat.draft_attachments.remove(key);
            }
            cx.notify();
        }
    }

    pub(super) fn attach_dropped_paths_to_chat(
        &mut self,
        key: &ChatKey,
        paths: &gpui::ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !key.0.is_remote() {
            let mut staged = Vec::new();
            let mut unreadable = None;
            for path in paths.paths().iter().cloned() {
                match DraftAttachment::from_path_checked(path) {
                    Ok(att) => staged.push(att),
                    Err(name) if !name.is_empty() && unreadable.is_none() => {
                        unreadable = Some(name);
                    }
                    Err(_) => {}
                }
            }
            self.stage_chat_attachments(key, staged, cx);
            if let Some(name) = unreadable {
                self.notice = Some(ctext::ATTACH_UNREADABLE.format(&[("name", name.as_str())]));
                cx.notify();
            }
            let input = self.ensure_chat_input(key.clone(), window, cx);
            input.update(cx, |state, cx| state.focus(window, cx));
            return;
        }
        let remote_target = self
            .chat_pane(key)
            .and_then(|pane| self.remote_upload_target_for_pane(pane, cx));
        let paths = paths.paths().to_vec();
        self.chat.next_attach_id = self.chat.next_attach_id.wrapping_add(1);
        let attach_id = self.chat.next_attach_id;
        let task_key = key.clone();
        let entry_key = (task_key.clone(), attach_id);
        let task = cx.spawn_in(window, async move |this, cx| {
            let (uploaded, unreadable) = cx
                .background_executor()
                .spawn(async move {
                    let mut staged = Vec::new();
                    let mut unreadable = None;
                    for path in paths {
                        match DraftAttachment::from_path_checked(path) {
                            Ok(att) => staged.push(att),
                            Err(name) if !name.is_empty() && unreadable.is_none() => {
                                unreadable = Some(name);
                            }
                            Err(_) => {}
                        }
                    }
                    (
                        upload_chat_attachments_to_remote(remote_target.as_ref(), staged),
                        unreadable,
                    )
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.chat
                    .attach_tasks
                    .remove(&(task_key.clone(), attach_id));
                match uploaded {
                    Some(staged) if !staged.is_empty() => {
                        this.stage_chat_attachments(&task_key, staged, cx);
                        if let Some(name) = unreadable {
                            this.notice =
                                Some(ctext::ATTACH_UNREADABLE.format(&[("name", name.as_str())]));
                            cx.notify();
                        }
                        let input = this.ensure_chat_input(task_key.clone(), window, cx);
                        input.update(cx, |state, cx| state.focus(window, cx));
                    }
                    Some(_) => {
                        if let Some(name) = unreadable {
                            this.notice =
                                Some(ctext::ATTACH_UNREADABLE.format(&[("name", name.as_str())]));
                            cx.notify();
                        }
                    }
                    None => {
                        this.notice = Some(ctext::ATTACH_REMOTE_UPLOAD_FAILED.get().to_owned());
                        cx.notify();
                    }
                }
            })
            .ok();
        });
        self.chat.attach_tasks.insert(entry_key, task);
    }

    pub(super) fn prompt_for_chat_attachments(&mut self, key: &ChatKey, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(ctext::ATTACH_FILE.get().into()),
        });
        let is_remote = key.0.is_remote();
        let remote_target = is_remote
            .then(|| {
                self.chat_pane(key)
                    .and_then(|pane| self.remote_upload_target_for_pane(pane, cx))
            })
            .flatten();
        self.chat.next_attach_id = self.chat.next_attach_id.wrapping_add(1);
        let attach_id = self.chat.next_attach_id;
        let task_key = key.clone();
        let entry_key = (task_key.clone(), attach_id);
        let task = cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = chosen.await else {
                this.update(cx, |this, _| {
                    this.chat.attach_tasks.remove(&(task_key, attach_id));
                })
                .ok();
                return;
            };
            let (staged, unreadable) = cx
                .background_executor()
                .spawn(async move {
                    let mut staged = Vec::new();
                    let mut unreadable = None;
                    for path in paths {
                        match DraftAttachment::from_path_checked(path) {
                            Ok(att) => staged.push(att),
                            Err(name) if !name.is_empty() && unreadable.is_none() => {
                                unreadable = Some(name);
                            }
                            Err(_) => {}
                        }
                    }
                    let uploaded = if is_remote {
                        upload_chat_attachments_to_remote(remote_target.as_ref(), staged)
                    } else {
                        Some(staged)
                    };
                    (uploaded, unreadable)
                })
                .await;
            this.update(cx, |this, cx| {
                this.chat
                    .attach_tasks
                    .remove(&(task_key.clone(), attach_id));
                if let Some(staged) = staged {
                    this.stage_chat_attachments(&task_key, staged, cx);
                    if let Some(name) = unreadable {
                        this.notice =
                            Some(ctext::ATTACH_UNREADABLE.format(&[("name", name.as_str())]));
                        cx.notify();
                    }
                } else {
                    this.notice = Some(ctext::ATTACH_REMOTE_UPLOAD_FAILED.get().to_owned());
                    cx.notify();
                }
            })
            .ok();
        });
        self.chat.attach_tasks.insert(entry_key, task);
    }

    pub(super) fn intercept_chat_clipboard_paste(
        &mut self,
        key: &ChatKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_remote = key.0.is_remote();
        let remote_target = is_remote
            .then(|| {
                self.chat_pane(key)
                    .and_then(|pane| self.remote_upload_target_for_pane(pane, cx))
            })
            .flatten();
        let read = cx.read_from_clipboard_async();
        self.chat.next_attach_id = self.chat.next_attach_id.wrapping_add(1);
        let attach_id = self.chat.next_attach_id;
        let task_key = key.clone();
        let entry_key = (task_key.clone(), attach_id);
        let task = cx.spawn_in(window, async move |this, cx| {
            let item = read.await.ok().flatten();
            #[cfg(not(test))]
            let item = super::security::augment_clipboard_item_from_pasteboard(item);
            let Some(item) = item else {
                this.update_in(cx, |this, _, _| {
                    this.chat.attach_tasks.remove(&(task_key, attach_id));
                })
                .ok();
                return;
            };
            let classified = cx
                .background_executor()
                .spawn(async move {
                    match classify_chat_clipboard_item(&item) {
                        ChatClipboardContent::Attachments(atts) if is_remote => {
                            match upload_chat_attachments_to_remote(remote_target.as_ref(), atts) {
                                Some(uploaded) => ChatClipboardContent::Attachments(uploaded),
                                None => ChatClipboardContent::UploadFailed,
                            }
                        }
                        other => other,
                    }
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.chat
                    .attach_tasks
                    .remove(&(task_key.clone(), attach_id));
                match classified {
                    ChatClipboardContent::Attachments(atts) => {
                        this.stage_chat_attachments(&task_key, atts, cx);
                        let input = this.ensure_chat_input(task_key.clone(), window, cx);
                        input.update(cx, |state, cx| state.focus(window, cx));
                    }
                    ChatClipboardContent::Text(text) => {
                        // CHAT-33 & CHAT-17: do not steal focus if user switched panes or opened
                        // Cmd+F while clipboard read was in flight; unmark active IME syllable and
                        // insert via atomic undo (`state.replace`).
                        let Some((input, _)) = this.chat.inputs.get(&task_key) else {
                            return;
                        };
                        let input = input.clone();
                        let still_focused =
                            gpui::Focusable::focus_handle(input.read(cx), cx).is_focused(window);
                        if !still_focused {
                            return;
                        }
                        input.update(cx, |state, cx| {
                            gpui::EntityInputHandler::unmark_text(state, window, cx);
                            state.replace(text, window, cx);
                        });
                    }
                    ChatClipboardContent::UploadFailed => {
                        this.notice = Some(ctext::ATTACH_REMOTE_UPLOAD_FAILED.get().to_owned());
                        cx.notify();
                    }
                    ChatClipboardContent::None => {}
                }
            })
            .ok();
        });
        self.chat.attach_tasks.insert(entry_key, task);
    }

    pub(super) fn sync_chat_autocomplete(
        &mut self,
        key: &ChatKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((input, _)) = self.chat.inputs.get(key) else {
            return;
        };
        let input = input.clone();
        let (text, cursor, ime_composing) = input.update(cx, |state, cx| {
            (
                state.value().to_string(),
                state.cursor(),
                gpui::EntityInputHandler::marked_text_range(state, window, cx).is_some(),
            )
        });
        if ime_composing {
            if let Some(ac) = self.chat.autocomplete.get_mut(key) {
                ac.close();
            }
            return;
        }
        let Some(trigger) = catalog::detect_autocomplete_trigger(&text, cursor) else {
            if let Some(ac) = self.chat.autocomplete.get_mut(key) {
                ac.close();
                ac.dismissed = None;
            }
            return;
        };
        {
            let ac = self.chat.autocomplete.entry(key.clone()).or_default();
            if ac.dismissed.as_ref()
                == Some(&(
                    trigger.kind,
                    trigger.replace_range.start,
                    trigger.query.clone(),
                ))
            {
                ac.close();
                return;
            }
            ac.dismissed = None;
            if ac.trigger.as_ref() == Some(&trigger) && (!ac.items.is_empty() || ac.loading) {
                return;
            }
        }
        let is_local = key.0.is_local();
        let remote_call = (!is_local)
            .then(|| self.workflow_call_for_key(key))
            .flatten();
        let session_u64 = key.1.0;
        let cwd = if is_local {
            self.chat_pane(key).and_then(|pane| self.pane_cwd(pane, cx))
        } else {
            None
        };
        let orch_bots: Option<(
            krill_proto::bots::BotId,
            Vec<krill_bots_ui::bots::SidebarBot>,
        )> = (trigger.kind == catalog::AutocompleteKind::File)
            .then(|| {
                let bot = self.chat_bot(key)?;
                if !bot.can_orchestrate_bots {
                    return None;
                }
                let self_id = bot.id.clone();
                let peers: Vec<krill_bots_ui::bots::SidebarBot> = self
                    .sidebar_bots
                    .iter()
                    .filter(|b| b.host == key.0 && b.id != self_id)
                    .cloned()
                    .collect();
                Some((self_id, peers))
            })
            .flatten();
        if trigger.kind == catalog::AutocompleteKind::File
            && cwd.is_none()
            && remote_call.is_none()
            && orch_bots.is_none()
        {
            if let Some(ac) = self.chat.autocomplete.get_mut(key) {
                ac.close();
            }
            return;
        }
        let agent = self.chat_agent_id(key, cx);
        let now = std::time::Instant::now();
        let cache_miss = trigger.kind == catalog::AutocompleteKind::File
            && cwd
                .as_deref()
                .is_some_and(|dir| !catalog::has_fresh_workspace_files_cache(dir));
        let debounce = if cache_miss
            && self
                .chat
                .autocomplete_missed_at
                .get(key)
                .is_some_and(|at| now.duration_since(*at) < Duration::from_millis(120))
        {
            Some(Duration::from_millis(120))
        } else {
            None
        };
        if cache_miss {
            self.chat.autocomplete_missed_at.insert(key.clone(), now);
        }
        let ac = self.chat.autocomplete.entry(key.clone()).or_default();
        ac.generation = ac.generation.wrapping_add(1);
        let generation = ac.generation;
        let trigger_kind = trigger.kind;
        let query = trigger.query.clone();
        // CHAT-04: clear stale items and reset selection to 0 whenever query changes so fast
        // `/clear` + Enter never accepts a stale item from an earlier scan.
        ac.items.clear();
        ac.selected = 0;
        ac.trigger = Some(trigger);
        ac.loading = true;
        let home = if is_local {
            catalog::user_home_dir()
        } else {
            None
        };
        let task_key = key.clone();
        let remote_cache_key = (!is_local).then(|| catalog::RemoteSlashCacheKey {
            host: key.0.clone(),
            session: key.1,
            agent: agent.clone(),
        });
        let task = cx.spawn(async move |this, cx| {
            if let Some(delay) = debounce {
                cx.background_executor().timer(delay).await;
            }
            let items = cx
                .background_executor()
                .spawn(async move {
                    match trigger_kind {
                        catalog::AutocompleteKind::File => {
                            let mut combined = match orch_bots {
                                Some((self_id, peers)) => catalog::build_bot_mention_candidates(
                                    &query,
                                    Some(&self_id),
                                    &peers,
                                ),
                                None => Vec::new(),
                            };
                            let files = match cwd {
                                Some(dir) => catalog::scan_workspace_files(&dir, &query),
                                None => remote_call
                                    .and_then(|call| {
                                        let req = serde_json::json!({
                                            "action": "mention_files",
                                            "session": session_u64,
                                            "query": query,
                                        })
                                        .to_string();
                                        catalog::parse_remote_mention_items(
                                            &call(&req).ok()?,
                                            &query,
                                        )
                                    })
                                    .unwrap_or_default(),
                            };
                            combined.extend(files);
                            combined.truncate(catalog::MAX_AUTOCOMPLETE_ITEMS);
                            combined
                        }
                        catalog::AutocompleteKind::Slash => {
                            if let Some(cache_key) = remote_cache_key.as_ref() {
                                return catalog::resolve_remote_slash_catalog(
                                    cache_key,
                                    &agent,
                                    &query,
                                    || {
                                        let call = remote_call?;
                                        let req = serde_json::json!({
                                            "action": "command_catalog",
                                            "session": session_u64,
                                        })
                                        .to_string();
                                        call(&req).ok()
                                    },
                                );
                            }
                            let agents_cfg = catalog::load_local_agents_config();
                            let config_dir =
                                catalog::inherited_provider_config_dir(&agent, agents_cfg.as_ref());
                            catalog::scan_slash_catalog_with_context(
                                home.as_deref(),
                                cwd.as_deref(),
                                &agent,
                                agents_cfg.as_ref(),
                                config_dir.as_deref(),
                                is_local,
                                &query,
                            )
                        }
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                let Some(ac) = this.chat.autocomplete.get_mut(&task_key) else {
                    return;
                };
                if ac.generation != generation {
                    return;
                }
                ac.loading = false;
                ac.task = None;
                ac.items = items;
                ac.selected = 0;
                if !ac.items.is_empty() {
                    this.close_all_composer_popovers(&task_key);
                }
                cx.notify();
            })
            .ok();
        });
        ac.task = Some(task);
    }

    #[inline(never)]
    fn execute_structured_bot_chat_clear(
        &mut self,
        key: &ChatKey,
        pane: PaneId,
        bot_id: krill_proto::bots::BotId,
        rpc: krill_bots_ui::bots::BotRpcCall,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let session = key.1;
        let host = key.0.clone();
        self.chat.multiline_blocked.remove(key);
        self.chat.side_chat_mode.remove(key);
        self.chat.side_chat_had_text.remove(key);
        self.chat.reply_targets.remove(key);
        self.chat.editing_queued.remove(key);
        self.chat.editing_queued_pos.remove(key);
        self.chat.editing_queued_saved_draft.remove(key);
        self.cancel_auto_continue(key, cx);
        self.mark_auto_continue_resolved_by_user(key, cx);
        self.record_chat_prompt_history(key, "/clear");
        if let Some((input, _)) = self.chat.inputs.get(key) {
            let input = input.clone();
            if let Some(window) = window.as_deref_mut() {
                input.update(cx, |state, cx| {
                    state.set_placeholder(ctext::PROMPT_PLACEHOLDER.get(), window, cx);
                    state.set_value(String::new(), window, cx);
                });
            }
        }
        self.chat.draft_attachments.remove(key);
        self.chat.image_tokens.remove(key);
        if let Some(ac) = self.chat.autocomplete.get_mut(key) {
            ac.close();
            ac.dismissed = None;
        }
        self.chat.prompt_review.remove(key);
        self.chat.prompt_failed.remove(key);
        self.chat.prompt_error_messages.remove(key);
        self.chat.bot_takeover_busy.remove(key);
        // Proactively detach any attached PTY panes (and exit Term View back to Chat View)
        // before `ClearBotChat` terminates the live PTY, so `Frame::Closed` never closes the
        // bot tab or leaves a stale `Live` handle behind.
        let matching_panes: Vec<PaneId> = (0..self.layout.tabs().len())
            .flat_map(|idx| self.layout.tab_panes(idx))
            .filter(|&p| {
                p == pane
                    || (self.layout.host(p) == &host && self.layout.session(p) == Some(session))
            })
            .collect();
        let mut switched_to_chat = false;
        for p in matching_panes {
            self.live.remove(&p);
            if !self.is_pane_chat_view(p, cx) {
                self.pane_views.remove(&p);
                if self.pane_rename.as_ref().is_some_and(|r| r.pane == p) {
                    self.pane_rename = None;
                    self.files.refocus = true;
                }
                self.layout.set_chat_view(p, true);
                switched_to_chat = true;
            }
        }
        if switched_to_chat {
            if self.layout.focused() == Some(pane) {
                self.chat.focus_pending = Some(ChatFocus::Composer(key.clone()));
            }
            self.save();
        }
        let prior_state = self.chat.bot_chat_states.get(key).cloned();
        if let Some(st) = self.chat.bot_chat_states.get_mut(key) {
            st.staged_switch = None;
            st.pending_prompt = None;
            st.streaming_text.clear();
            st.streaming_reasoning.clear();
            st.streaming_reasoning_translated = None;
            st.working = false;
            st.lifecycle = krill_proto::bots::BotSessionLifecycle::AtRest;
        }
        self.chat.clear_original_thinking_for_key(key);
        self.chat.clear_streaming_reasoning_expanded(key);
        let task_key = key.clone();
        let win = window.as_deref().map(Window::window_handle).or(self.window);
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { krill_bots_ui::bots::clear_bot_chat(&rpc, bot_id, session) })
                .await;
            prompt::update_with_optional_window(&this, win, cx, |this, window, cx| {
                match res {
                    Ok(maybe_snap) => {
                        this.chat.pending_prompts.remove(&task_key);
                        this.chat.pending_epochs.retain(|(k, _), _| k != &task_key);
                        this.chat
                            .rebased_pending_prompts
                            .retain(|(k, _)| k != &task_key);
                        this.chat
                            .pending_origin_at_ms
                            .retain(|(k, _), _| k != &task_key);
                        this.chat
                            .pending_origin_was_working
                            .retain(|(k, _)| k != &task_key);
                        this.chat
                            .cancelling_pending_prompts
                            .retain(|(k, _)| k != &task_key);
                        this.chat
                            .promoting_pending_prompts
                            .retain(|(k, _)| k != &task_key);
                        this.chat
                            .pending_saw_working
                            .retain(|(k, _)| k != &task_key);
                        this.chat.prompt_tasks.remove(&task_key);
                        this.chat.turn_tasks.retain(|(k, _), _| k != &task_key);
                        this.chat.request_tasks.remove(&task_key);
                        this.chat.fork_rewind_tasks.remove(&task_key);
                        this.chat.prompt_cache_timers.remove(&task_key);
                        this.chat.turn_diff_cache.remove(&task_key);
                        this.chat.suggestions_cache.remove(&task_key);
                        this.chat.inline_visual_cache.remove(&task_key);
                        this.chat
                            .bot_structured_prompt_selected
                            .retain(|(k, _), _| k != &task_key);
                        this.chat
                            .bot_structured_prompt_inputs
                            .retain(|(k, _), _| k != &task_key);
                        this.chat
                            .bot_structured_prompt_input_subs
                            .retain(|(k, _), _| k != &task_key);
                        if let Some(log) = this.chat.logs.get_mut(&task_key) {
                            log.queued_prompts.clear();
                        }
                        this.chat.pending_revision = this.chat.pending_revision.wrapping_add(1);
                        if let Some(snap) = maybe_snap {
                            this.apply_bot_chat_state(&task_key, snap, cx);
                        }
                        this.poll_visible_chats(cx);
                        this.refresh_bot_chat_state(&task_key, cx);
                        this.refresh_bots_for_host(&host, true, cx);
                    }
                    Err(err) if krill_bots_ui::bots::is_unsupported_structured_error(&err) => {
                        match prior_state {
                            Some(prev) => {
                                this.chat.bot_chat_states.insert(task_key.clone(), prev);
                            }
                            None => {
                                this.chat.bot_chat_states.remove(&task_key);
                            }
                        }
                        this.chat.bot_state_unsupported.insert(host);
                        if this.layout.pane_exists(pane) {
                            this.execute_chat_clear(&task_key, pane, window, cx);
                        }
                    }
                    Err(err) => {
                        match prior_state {
                            Some(prev) => {
                                this.chat.bot_chat_states.insert(task_key.clone(), prev);
                            }
                            None => {
                                this.chat.bot_chat_states.remove(&task_key);
                            }
                        }
                        this.refresh_bot_chat_state(&task_key, cx);
                        this.notice = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Executes `/clear` end-to-end: resets local chat UI immediately, retires the session's
    /// bound conversation in `krilld` via `chat_clear` (preventing stale polls/hooks from
    /// resurrecting pre-clear messages), and delivers the provider's native clear command to PTY.
    pub(super) fn execute_chat_clear(
        &mut self,
        key: &ChatKey,
        pane: PaneId,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        // Never send `/clear` into a bare fallback shell after the agent exited, while the
        // bot is paused / still starting. For bound bot chats, ALWAYS route `/clear` through
        // `SendBotChatPrompt` so `krilld` serializes it via `delivery_lock`/`preamble_gate`
        // (`S-12`); for non-bot chats, require a linked PTY pane.
        if self.chat_submit_blocked_reason(key, cx).is_some()
            || self.is_chat_session_exited(key, cx)
            || self.is_chat_without_agent(key, cx)
        {
            return;
        }
        let bot_rpc_clear = match (self.bound_bot_id_for_chat(key, cx), self.bot_rpc_on(&key.0)) {
            (Some(bot_id), Some(rpc)) => Some((bot_id, rpc)),
            _ => None,
        };
        if let Some((bot_id, rpc)) = bot_rpc_clear.clone()
            && self.bot_supports_structured_controls(key, cx)
        {
            self.execute_structured_bot_chat_clear(key, pane, bot_id, rpc, window, cx);
            return;
        }
        if bot_rpc_clear.is_none() && self.is_pty_chat_pane_unlinked(key) {
            return;
        }
        let session = key.1;
        catalog::invalidate_remote_slash_cache(&key.0, session);
        let agent = self.chat_agent_id(key, cx);
        let clear_cmd = catalog::provider_clear_command(&agent).to_owned();
        let modes = self
            .live
            .get(&pane)
            .map_or_else(Default::default, |live| live.pane.modes());
        let bytes = if bot_rpc_clear.is_some() {
            clear_cmd.as_bytes().to_vec()
        } else {
            let krill_app_core::security::PastePlan::Immediate(bytes) =
                self.plan_terminal_paste(pane, clear_cmd.as_bytes(), modes, cx)
            else {
                self.chat.multiline_blocked.insert(key.clone());
                cx.notify();
                return;
            };
            bytes
        };
        self.chat.multiline_blocked.remove(key);
        self.chat.side_chat_mode.remove(key);
        self.chat.side_chat_had_text.remove(key);
        self.chat.reply_targets.remove(key);
        self.chat.side_chat_had_text.remove(key);
        self.chat.editing_queued.remove(key);
        self.chat.editing_queued_pos.remove(key);
        self.chat.editing_queued_saved_draft.remove(key);
        self.cancel_auto_continue(key, cx);
        self.mark_auto_continue_resolved_by_user(key, cx);
        self.record_chat_prompt_history(key, "/clear");

        if let Some((input, _)) = self.chat.inputs.get(key) {
            let input = input.clone();
            if let Some(window) = window.as_deref_mut() {
                input.update(cx, |state, cx| {
                    state.set_placeholder(ctext::PROMPT_PLACEHOLDER.get(), window, cx);
                    state.set_value(String::new(), window, cx);
                });
            }
        }
        self.chat.draft_attachments.remove(key);
        self.chat.image_tokens.remove(key);
        if let Some(ac) = self.chat.autocomplete.get_mut(key) {
            ac.close();
            ac.dismissed = None;
        }
        self.chat.prompt_review.remove(key);
        self.chat.prompt_failed.remove(key);
        self.chat.prompt_error_messages.remove(key);
        self.chat.pending_prompts.remove(key);
        self.chat.pending_epochs.retain(|(k, _), _| k != key);
        self.chat.rebased_pending_prompts.retain(|(k, _)| k != key);
        self.chat.pending_origin_at_ms.retain(|(k, _), _| k != key);
        self.chat
            .pending_origin_was_working
            .retain(|(k, _)| k != key);
        self.chat
            .cancelling_pending_prompts
            .retain(|(k, _)| k != key);
        self.chat
            .promoting_pending_prompts
            .retain(|(k, _)| k != key);
        self.chat.pending_saw_working.retain(|(k, _)| k != key);
        self.chat.turn_tasks.retain(|(k, _), _| k != key);
        self.chat.request_tasks.remove(key);
        self.chat.fork_rewind_tasks.remove(key);
        self.chat.prompt_cache_timers.remove(key);
        self.chat.turn_diff_cache.remove(key);
        self.chat.suggestions_cache.remove(key);
        self.chat.inline_visual_cache.remove(key);
        if self
            .chat
            .selection_quote
            .as_ref()
            .is_some_and(|q| &q.key == key)
        {
            self.chat.selection_quote = None;
            self.chat.selection_quote_dismissed = None;
        }

        // Reset local chat log immediately and invalidate any in-flight poll of the old transcript.
        self.chat.poll_tasks.remove(key);
        self.chat.next_poll_generation = self.chat.next_poll_generation.wrapping_add(1);
        let clear_generation = self.chat.next_poll_generation;
        self.chat
            .poll_generations
            .insert(key.clone(), clear_generation);
        let submitted_at_ms = self.chat_now_epoch_ms();
        let optimistic_cutoff = submitted_at_ms.max(self.max_visible_bot_note_at_ms(key));
        self.chat
            .cleared_cutoffs
            .entry(key.clone())
            .or_default()
            .set_optimistic(optimistic_cutoff);
        self.prune_hidden_open_memory_notes(key, optimistic_cutoff);
        let log = self.chat.logs.entry(key.clone()).or_default();
        log.reset_transcript();
        log.set_item_notes(Vec::new(), Vec::new());
        log.bound = false;
        log.offset = 0;
        log.binding = (String::new(), String::new());
        log.revision = log.revision.wrapping_add(1);
        let origin_epoch = log.epoch;
        self.recompute_chat_find(key);

        self.chat.next_pending_id = self.chat.next_pending_id.wrapping_add(1);
        let pending_id = self.chat.next_pending_id;
        self.chat
            .pending_prompts
            .entry(key.clone())
            .or_default()
            .push(PendingChatPrompt {
                id: pending_id,
                origin_item: 0,
                submitted_payload: clear_cmd.clone(),
                display_text: "/clear".to_owned(),
                attachments: Vec::new(),
                status: PendingStatus::Sending,
                submitted_at_ms,
            });
        self.chat
            .pending_epochs
            .insert((key.clone(), pending_id), origin_epoch);
        self.chat.pending_revision = self.chat.pending_revision.wrapping_add(1);
        if let Some(list) = self.chat.lists.get_mut(&(pane, session)) {
            list.state.set_follow_mode(gpui::FollowMode::Tail);
        }

        let workflow = self.workflow_call_for_key(key);
        #[cfg(test)]
        let workflow = workflow.filter(|_| self.chat.workflow_call.is_some());
        if let Some(workflow) = workflow {
            let task_key = key.clone();
            let win = window.as_deref().map(Window::window_handle).or(self.window);
            let req = chat_clear_request(session);
            // Hold the `poll_tasks` slot while `chat_clear` runs in `krilld` so no concurrent
            // poll can race and re-populate the pre-clear transcript before retirement persists.
            let task = cx.spawn(async move |this, cx| {
                let clear_res = cx
                    .background_executor()
                    .spawn(async move { workflow(&req) })
                    .await;
                let server_cleared_at_ms = match clear_res {
                    Ok(raw) => parse_chat_clear_at_ms(&raw),
                    Err(err) => {
                        tracing::warn!(
                            host = %task_key.0,
                            session = session.0,
                            error = %err,
                            "daemon chat_clear failed; proceeding with PTY clear"
                        );
                        None
                    }
                };
                prompt::update_with_optional_window(&this, win, cx, |this, window, cx| {
                    if this.chat.poll_generations.get(&task_key).copied() != Some(clear_generation)
                    {
                        if let Some(entries) = this.chat.pending_prompts.get_mut(&task_key) {
                            entries.retain(|e| e.id != pending_id);
                            if entries.is_empty() {
                                this.chat.pending_prompts.remove(&task_key);
                            }
                        }
                        this.chat
                            .pending_epochs
                            .remove(&(task_key.clone(), pending_id));
                        this.chat
                            .rebased_pending_prompts
                            .remove(&(task_key.clone(), pending_id));
                        this.chat.pending_revision = this.chat.pending_revision.wrapping_add(1);
                        cx.notify();
                        return;
                    }
                    this.chat.poll_tasks.remove(&task_key);
                    if let Some(server_ms) = server_cleared_at_ms {
                        let changed = this
                            .chat
                            .cleared_cutoffs
                            .entry(task_key.clone())
                            .or_default()
                            .confirm_clear_reply(server_ms);
                        if changed {
                            this.sync_bot_item_notes(&task_key, cx);
                            cx.notify();
                        }
                    }
                    let dispatch = PendingDispatch {
                        key: task_key.clone(),
                        pane,
                        session,
                        pending_id,
                        submitted_payload: clear_cmd,
                        bytes,
                        modes,
                        opens_terminal: false,
                        local_slash: true,
                        steer: false,
                    };
                    if let Some((bot_id, rpc)) = bot_rpc_clear {
                        this.start_bot_chat_prompt_rpc(
                            bot_id,
                            rpc,
                            dispatch,
                            window.as_deref(),
                            cx,
                        );
                    } else {
                        this.dispatch_pending_chat_prompt(dispatch, window, cx);
                    }
                });
            });
            self.chat.poll_tasks.insert(key.clone(), task);
            cx.notify();
            return;
        }

        let dispatch = PendingDispatch {
            key: key.clone(),
            pane,
            session,
            pending_id,
            submitted_payload: clear_cmd,
            bytes,
            modes,
            opens_terminal: false,
            local_slash: true,
            steer: false,
        };
        if let Some((bot_id, rpc)) = bot_rpc_clear {
            self.start_bot_chat_prompt_rpc(bot_id, rpc, dispatch, window.as_deref(), cx);
        } else {
            self.dispatch_pending_chat_prompt(dispatch, window, cx);
        }
    }

    pub(super) fn chat_autocomplete_should_submit_directly(
        &self,
        key: &ChatKey,
        input: &gpui::Entity<TextareaState>,
        cx: &gpui::App,
    ) -> bool {
        let Some(ac) = self.chat.autocomplete.get(key) else {
            return false;
        };
        let Some(trigger) = ac.trigger.as_ref() else {
            return false;
        };
        if trigger.kind != catalog::AutocompleteKind::Slash {
            return false;
        }
        let current = input.read(cx).value();
        let trimmed = current.trim();
        let agent = self.chat_agent_id(key, cx);
        let model_supported = self.chat.logs.get(key).is_some_and(|l| l.meta.supported);
        let is_direct_cmd = catalog::is_clear_slash_command_for_agent(&agent, trimmed)
            || catalog::slash_command_is_local_non_echoed(&agent, trimmed)
            || catalog::slash_command_opens_in_terminal(&agent, trimmed, model_supported)
            || (model_supported && trimmed.eq_ignore_ascii_case("/model"));
        if !is_direct_cmd {
            return false;
        }
        // CHAT-04: allow bare `/clear` and direct local/TUI slash commands to submit even while
        // `ac.loading == true`; when loaded, require the highlighted candidate to match or be empty.
        if ac.loading || ac.items.is_empty() {
            return true;
        }
        ac.items
            .get(ac.selected)
            .is_some_and(|candidate| trimmed.eq_ignore_ascii_case(&candidate.label))
    }

    pub(super) fn accept_chat_autocomplete(
        &mut self,
        key: &ChatKey,
        index: Option<usize>,
        execute_zero_arg: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((input, _)) = self.chat.inputs.get(key) else {
            return false;
        };
        let input = input.clone();
        if Self::chat_input_is_composing(&input, window, cx) {
            return false;
        }
        let agent = self.chat_agent_id(key, cx);
        let Some((replace_range, insert_text, label)) =
            self.chat.autocomplete.get_mut(key).and_then(|ac| {
                if ac.loading {
                    return None;
                }
                let trigger = ac.trigger.as_ref()?;
                let idx = index.unwrap_or(ac.selected);
                let candidate = ac.items.get(idx)?;
                let range = trigger.replace_range.clone();
                let is_clear = catalog::is_clear_slash_command_for_agent(&agent, &candidate.label);
                let insert = if is_clear {
                    candidate.label.clone()
                } else {
                    candidate.insert_text.clone()
                };
                let label = candidate.label.clone();
                ac.close();
                ac.dismissed = is_clear.then(|| {
                    (
                        catalog::AutocompleteKind::Slash,
                        range.start,
                        label.trim_start_matches('/').to_owned(),
                    )
                });
                Some((range, insert, label))
            })
        else {
            return false;
        };
        input.update(cx, |state, cx| {
            let current = state.value().to_string();
            let (start, end, adjusted_insert) =
                adjust_autocomplete_insertion(&current, replace_range, &insert_text);
            let start_u16 = catalog::utf8_to_utf16_offset(&current, start);
            let end_u16 = catalog::utf8_to_utf16_offset(&current, end);
            state.focus(window, cx);
            gpui::EntityInputHandler::replace_text_in_range(
                state,
                Some(start_u16..end_u16),
                &adjusted_insert,
                window,
                cx,
            );
        });
        if let Some(ac) = self.chat.autocomplete.get_mut(key) {
            ac.close();
        }
        self.sync_side_chat_pill(key, window, cx);
        if execute_zero_arg
            && catalog::is_clear_slash_command_for_agent(&agent, &label)
            && catalog::is_clear_slash_command_for_agent(&agent, input.read(cx).value().as_ref())
        {
            self.submit_chat_prompt(key, window, cx);
            return true;
        }
        cx.notify();
        true
    }
}

fn adjust_autocomplete_insertion(
    current: &str,
    replace_range: std::ops::Range<usize>,
    insert_text: &str,
) -> (usize, usize, String) {
    let start = catalog::clamp_char_boundary(current, replace_range.start);
    let mut end = catalog::clamp_char_boundary(current, replace_range.end).max(start);
    let before = current.get(..start).unwrap_or("");
    let after = current.get(end..).unwrap_or("");
    let prev_char = before.chars().next_back();
    let next_char = after.chars().next();

    let mut adjusted = insert_text.to_owned();
    if prev_char.is_some_and(|ch| !ch.is_whitespace()) && !adjusted.starts_with(char::is_whitespace)
    {
        adjusted.insert(0, ' ');
    }
    if adjusted.ends_with(' ') {
        if next_char == Some(' ') {
            end += 1;
        } else if next_char == Some('\t') {
            adjusted.pop();
        }
    } else if next_char.is_some_and(|ch| !ch.is_whitespace())
        && !adjusted.ends_with(char::is_whitespace)
    {
        adjusted.push(' ');
    }
    (start, end, adjusted)
}

impl Shell {
    pub(super) fn chat_find_is_open(&self, _cx: &gpui::App) -> bool {
        let Some(pane) = self.layout.focused() else {
            return false;
        };
        let Some(key) = self.chat_key(pane) else {
            return false;
        };
        self.chat.finds.contains_key(&key)
    }

    pub(super) fn toggle_chat_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pane) = self.layout.focused() else {
            return;
        };
        let Some(key) = self.chat_key(pane) else {
            return;
        };
        if let Some(find) = self.chat.finds.get(&key) {
            let input = find.input.clone();
            input.update(cx, |state, cx| state.focus(window, cx));
            cx.notify();
            return;
        }
        let input = cx.new(|cx| {
            gpui_component::input::InputState::new(window, cx)
                .placeholder(ctext::FIND_PLACEHOLDER.get())
        });
        input.update(cx, |state, cx| state.focus(window, cx));
        let find_input_id = input.entity_id();
        let sub = cx.subscribe_in(
            &input,
            window,
            move |this, state, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    let Some(find_key) = this.chat.finds.iter().find_map(|(k, f)| {
                        (f.input.entity_id() == find_input_id).then(|| k.clone())
                    }) else {
                        return;
                    };
                    let next_query = state.read(cx).value().to_string();
                    if let Some(find) = this.chat.finds.get_mut(&find_key)
                        && find.query != next_query
                    {
                        find.query = next_query;
                        this.recompute_chat_find(&find_key);
                        this.reveal_active_chat_find(&find_key);
                        cx.notify();
                    }
                }
            },
        );
        self.chat.finds.insert(
            key.clone(),
            ChatFindState {
                query: String::new(),
                input,
                _sub: sub,
                matches: Vec::new(),
                active: 0,
                #[cfg(test)]
                recompute_count: 0,
            },
        );
        cx.notify();
    }

    pub(super) fn close_chat_find(
        &mut self,
        key: &ChatKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.chat.finds.remove(key).is_some() {
            if let Some((input, _)) = self.chat.inputs.get(key) {
                let input = input.clone();
                if !gpui::Focusable::focus_handle(input.read(cx), cx).is_focused(window) {
                    input.update(cx, |state, cx| state.focus(window, cx));
                }
            } else {
                window.focus(&self.focus, cx);
            }
            cx.notify();
        }
    }

    pub(super) fn step_chat_find(
        &mut self,
        direction: krill_proto::search::Direction,
        cx: &mut Context<Self>,
    ) {
        let Some(pane) = self.layout.focused() else {
            return;
        };
        let Some(key) = self.chat_key(pane) else {
            return;
        };
        let Some(find) = self.chat.finds.get_mut(&key) else {
            return;
        };
        if find.matches.is_empty() {
            return;
        }
        let len = find.matches.len();
        find.active = match direction {
            krill_proto::search::Direction::Next => (find.active + 1) % len,
            krill_proto::search::Direction::Previous => {
                if find.active == 0 {
                    len - 1
                } else {
                    find.active - 1
                }
            }
        };
        self.reveal_active_chat_find(&key);
        cx.notify();
    }

    pub(super) fn step_chat_find_for_key(
        &mut self,
        key: &ChatKey,
        direction: krill_proto::search::Direction,
        cx: &mut Context<Self>,
    ) {
        let Some(find) = self.chat.finds.get_mut(key) else {
            return;
        };
        if find.matches.is_empty() {
            return;
        }
        let len = find.matches.len();
        find.active = match direction {
            krill_proto::search::Direction::Next => (find.active + 1) % len,
            krill_proto::search::Direction::Previous => {
                if find.active == 0 {
                    len - 1
                } else {
                    find.active - 1
                }
            }
        };
        self.reveal_active_chat_find(key);
        cx.notify();
    }

    pub(super) fn active_chat_find_row(&self, key: &ChatKey) -> Option<usize> {
        let find = self.chat.finds.get(key)?;
        if find.query.trim().is_empty() {
            return None;
        }
        find.matches.get(find.active).copied()
    }

    fn recompute_chat_find(&mut self, key: &ChatKey) {
        let Some(query) = self.chat.finds.get(key).map(|f| f.query.trim().to_owned()) else {
            return;
        };
        let matches = if query.is_empty() {
            Vec::new()
        } else if let Some(log) = self.chat.logs.get_mut(key) {
            let feed = log.display_feed();
            let q_lower = query.to_lowercase();
            feed.rows()
                .iter()
                .enumerate()
                .filter_map(|(ix, row)| display_row_matches_query(row, &q_lower).then_some(ix))
                .collect()
        } else {
            Vec::new()
        };
        if let Some(find) = self.chat.finds.get_mut(key) {
            #[cfg(test)]
            {
                find.recompute_count = find.recompute_count.saturating_add(1);
            }
            find.matches = matches;
            if find.active >= find.matches.len() {
                find.active = 0;
            }
        }
    }

    fn reveal_active_chat_find(&self, key: &ChatKey) {
        let Some(row_ix) = self.active_chat_find_row(key) else {
            return;
        };
        let Some(pane) = self.chat_pane(key) else {
            return;
        };
        if let Some(list) = self.chat.lists.get(&(pane, key.1)) {
            list.state.scroll_to(gpui::ListOffset {
                item_ix: row_ix,
                offset_in_item: gpui::px(0.),
            });
        }
    }

    pub(super) fn scroll_chat_overlay_home(&mut self, cx: &mut Context<Self>) {
        let Some(pane) = self.layout.focused() else {
            return;
        };
        let Some(session) = self.layout.session(pane) else {
            return;
        };
        let key = (self.layout.host(pane).clone(), session);
        self.reset_earlier_chat_retries(&key);
        if let Some(list) = self.chat.lists.get(&(pane, session)) {
            list.state.scroll_to(gpui::ListOffset {
                item_ix: 0,
                offset_in_item: gpui::px(0.),
            });
            cx.notify();
        }
    }

    pub(super) fn scroll_chat_overlay_end(&mut self, cx: &mut Context<Self>) {
        let Some(pane) = self.layout.focused() else {
            return;
        };
        let Some(session) = self.layout.session(pane) else {
            return;
        };
        if let Some(list) = self.chat.lists.get(&(pane, session)) {
            list.state.set_follow_mode(gpui::FollowMode::Tail);
            cx.notify();
        }
    }

    pub(super) fn scroll_chat_overlay_page(&mut self, delta_dir: isize, cx: &mut Context<Self>) {
        let Some(pane) = self.layout.focused() else {
            return;
        };
        let Some(session) = self.layout.session(pane) else {
            return;
        };
        if let Some(list) = self.chat.lists.get(&(pane, session)) {
            let total = list.state.item_count();
            if total == 0 {
                return;
            }
            if delta_dir < 0 {
                let top = list.state.logical_scroll_top().item_ix;
                let target = top.saturating_sub(6);
                list.state.scroll_to(gpui::ListOffset {
                    item_ix: target,
                    offset_in_item: gpui::px(0.),
                });
            } else {
                let top = list.state.logical_scroll_top().item_ix;
                let target = top.saturating_add(6);
                if target + 1 >= total {
                    list.state.set_follow_mode(gpui::FollowMode::Tail);
                } else {
                    list.state.scroll_to(gpui::ListOffset {
                        item_ix: target,
                        offset_in_item: gpui::px(0.),
                    });
                }
            }
            cx.notify();
        }
    }
}

fn is_hidden_quiet_assistant_item(item: &ChatItem) -> bool {
    item.kind == ChatItemKind::Assistant
        && krill_proto::bots::strip_quiet_marker(&item.text) == Some("")
}

fn quote_fallback_text(items: &[Arc<ChatItem>]) -> Option<String> {
    items.iter().rev().find_map(|item| match item.kind {
        ChatItemKind::User => {
            let text =
                krill_proto::bots::strip_bot_prompt_wrappers(&item.text).unwrap_or(&item.text);
            (!text.trim().is_empty()).then(|| text.to_owned())
        }
        ChatItemKind::Assistant => {
            let text = krill_proto::bots::strip_quiet_marker(&item.text).unwrap_or(&item.text);
            (!text.trim().is_empty()).then(|| text.to_owned())
        }
        _ => None,
    })
}

fn display_row_matches_query(row: &work_run::DisplayRow, query_lower: &str) -> bool {
    match row {
        work_run::DisplayRow::Item { item, .. } => {
            item.text.to_lowercase().contains(query_lower)
                || item
                    .translated_text
                    .as_deref()
                    .is_some_and(|t| t.to_lowercase().contains(query_lower))
                || item.title.to_lowercase().contains(query_lower)
                || item.file_path.to_lowercase().contains(query_lower)
        }
        work_run::DisplayRow::WorkRun(run) => run.steps.iter().any(|step| {
            step.headline().to_lowercase().contains(query_lower)
                || step.headline_for(true).to_lowercase().contains(query_lower)
                || step.file_path().to_lowercase().contains(query_lower)
                || step
                    .body_sections()
                    .iter()
                    .any(|sec| sec.text.to_lowercase().contains(query_lower))
                || step
                    .body_sections_for(true)
                    .iter()
                    .any(|sec| sec.text.to_lowercase().contains(query_lower))
        }),
        work_run::DisplayRow::TimeDivider { .. }
        | work_run::DisplayRow::UnreadDivider { .. }
        | work_run::DisplayRow::ContextCleared { .. }
        | work_run::DisplayRow::HarnessSwitch { .. }
        | work_run::DisplayRow::ContextRollover { .. }
        | work_run::DisplayRow::TurnBar { .. } => false,
        work_run::DisplayRow::BotCard { card, .. } => {
            card.search_text().to_lowercase().contains(query_lower)
        }
        work_run::DisplayRow::QuestionBatch { items } => items.iter().any(|(_, item)| {
            item.text.to_lowercase().contains(query_lower)
                || item.title.to_lowercase().contains(query_lower)
        }),
        work_run::DisplayRow::Notice { notice, .. } => {
            notice.detail.to_lowercase().contains(query_lower)
                || notice
                    .from
                    .iter()
                    .any(|f| f.to_lowercase().contains(query_lower))
        }
        work_run::DisplayRow::ItemNote { note, .. } => match &note.action {
            work_run::NoteAction::Memory(receipt) => receipt
                .added
                .iter()
                .chain(&receipt.removed)
                .any(|fact| fact.to_lowercase().contains(query_lower)),
            work_run::NoteAction::CreateOffer(offer) => {
                offer.name.to_lowercase().contains(query_lower)
                    || offer.purpose.to_lowercase().contains(query_lower)
            }
            _ => {
                note.title.to_lowercase().contains(query_lower)
                    || note.detail.to_lowercase().contains(query_lower)
            }
        },
    }
}

/// How long a reading of a bot's items stays current.
const BOT_ITEMS_REFRESH: Duration = Duration::from_secs(5);

/// An item change and the chat that made it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BotNote {
    pub note: Arc<work_run::ItemNote>,
    pub session: Option<SessionId>,
}

/// A bot's proposals of new bots, as cards in the chat that made them (Orca's create offer).
fn offer_notes(offers: Vec<krill_proto::bots::BotOffer>) -> Vec<BotNote> {
    use work_run::{ItemNote, NoteAction, NoteActor};
    offers
        .into_iter()
        .map(|offer| BotNote {
            session: offer.session_id.map(SessionId),
            note: Arc::new(ItemNote {
                at_ms: offer.offered_at_ms,
                actor: NoteActor::Bot,
                item_uid: None,
                number: None,
                card: false,
                title: offer.name.clone(),
                action: NoteAction::CreateOffer(Box::new(offer)),
                status: krill_proto::bots::BotItemStatus::Planned,
                detail: String::new(),
            }),
        })
        .collect()
}

/// A bot's own memory edits as chat lines (Orca's turn memory receipts). Owner and housekeeping
/// edits (tidy, heal) are not said in chat.
fn memory_notes(entries: &[krill_proto::bots::BotMemoryHistoryEntry]) -> Vec<BotNote> {
    use work_run::{ItemNote, MemoryReceipt, NoteAction, NoteActor};
    entries
        .iter()
        .filter(|e| e.actor.starts_with("bot:") || e.actor == "bot")
        .map(|e| {
            let other_changes = e.added.is_empty() && e.removed.is_empty();
            BotNote {
                note: Arc::new(ItemNote {
                    at_ms: e.timestamp_ms,
                    actor: NoteActor::Bot,
                    action: NoteAction::Memory(MemoryReceipt {
                        added: e.added.clone(),
                        removed: e.removed.clone(),
                        other_changes,
                    }),
                    item_uid: None,
                    number: None,
                    card: false,
                    title: String::new(),
                    status: krill_proto::bots::BotItemStatus::Done,
                    detail: String::new(),
                }),
                session: e.turn_session().map(SessionId),
            }
        })
        .collect()
}

/// What a link event attached, as `"{kind}:{target}"` records it.
fn linked_to(text: &str) -> krill_proto::bots::BotItemLink {
    use krill_proto::bots::BotItemLink;
    let (kind, target) = text.split_once(':').unwrap_or(("", text));
    match kind {
        "dispatch" => BotItemLink::Dispatch(target.to_owned()),
        "pr" => BotItemLink::Pr(target.to_owned()),
        "file" => BotItemLink::File(target.to_owned()),
        _ => BotItemLink::Url(target.to_owned()),
    }
}

/// A bot's item events as chat lines, oldest first (snoozes are not said in chat).
/// Preserves each event's status at the time of the event instead of overwriting historical
/// events with the item's final `item.status` (`P0-2`).
fn bot_notes(items: &[krill_proto::bots::BotItem]) -> Vec<BotNote> {
    use krill_proto::bots::{BotItemActor, BotItemEventKind, BotItemStatus};
    use work_run::{ItemNote, NoteAction, NoteActor};
    let mut out = Vec::new();
    for item in items {
        let mut running_status = BotItemStatus::Planned;
        for event in &item.events {
            let action = match event.kind {
                BotItemEventKind::Made => {
                    running_status = BotItemStatus::Planned;
                    NoteAction::Added
                }
                BotItemEventKind::Edited => NoteAction::Updated,
                BotItemEventKind::Commented => NoteAction::Commented,
                BotItemEventKind::Linked => NoteAction::Linked(linked_to(&event.text)),
                BotItemEventKind::Status => {
                    let to = event
                        .text
                        .rsplit("-> ")
                        .next()
                        .unwrap_or_default()
                        .split(':')
                        .next()
                        .unwrap_or_default()
                        .trim();
                    let Some(status) = BotItemStatus::ALL.into_iter().find(|s| s.as_str() == to)
                    else {
                        continue;
                    };
                    running_status = status;
                    NoteAction::Status(status)
                }
                BotItemEventKind::Snoozed | BotItemEventKind::Unsnoozed => continue,
            };
            let (actor, session) = match &event.actor {
                BotItemActor::Owner { .. } => (NoteActor::Owner, None),
                BotItemActor::Bot { session_id, .. } => (NoteActor::Bot, *session_id),
                BotItemActor::System { .. } => (NoteActor::Bot, None),
            };
            let detail = if event.kind == BotItemEventKind::Commented {
                event.text.split_whitespace().collect::<Vec<_>>().join(" ")
            } else {
                String::new()
            };
            out.push(BotNote {
                note: Arc::new(ItemNote {
                    at_ms: event.created_at_ms,
                    actor,
                    action,
                    item_uid: Some(item.uid.clone()),
                    number: Some(item.number),
                    card: false,
                    title: item.title.clone(),
                    status: running_status,
                    detail,
                }),
                session,
            });
        }
    }
    out.sort_by_key(|n| n.note.at_ms);
    out
}

impl Shell {
    pub(super) fn prompt_cache_timer_active(&self, key: &ChatKey, cx: &Context<Self>) -> bool {
        if !krill_app_core::settings::prompt_cache_timer_enabled(cx) {
            return false;
        }
        if self.chat_pane(key).is_none() {
            return false;
        }
        if self.effective_chat_agent_state(key, cx) == krill_proto::control::AgentState::Working {
            return false;
        }
        let ttl_ms = krill_app_core::settings::prompt_cache_ttl_ms(cx);
        let completed_at_ms = self
            .chat
            .logs
            .get(key)
            .and_then(|l| {
                l.last_turn_completed_at_ms.or_else(|| {
                    (!key.0.is_remote())
                        .then(|| {
                            l.context_usage
                                .as_ref()
                                .map(|u| u.captured_at_ms)
                                .filter(|&ts| ts > 0)
                        })
                        .flatten()
                })
            })
            .unwrap_or(0);
        let now_ms = self.chat_now_epoch_ms();
        composer::prompt_cache_remaining_ms(completed_at_ms, now_ms, ttl_ms).is_some()
    }

    pub(super) fn sync_prompt_cache_timer(
        &mut self,
        key: &ChatKey,
        active: bool,
        cx: &mut Context<Self>,
    ) {
        if !active {
            self.chat.prompt_cache_timers.remove(key);
            return;
        }
        if self.chat.prompt_cache_timers.contains_key(key) {
            return;
        }
        let timer_key = key.clone();
        let task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let keep_running = this
                    .update(cx, |this, cx| {
                        let still_active = this.prompt_cache_timer_active(&timer_key, cx);
                        if !still_active {
                            this.chat.prompt_cache_timers.remove(&timer_key);
                        }
                        cx.notify();
                        still_active
                    })
                    .unwrap_or(false);
                if !keep_running {
                    break;
                }
            }
        });
        self.chat.prompt_cache_timers.insert(key.clone(), task);
    }
}

#[cfg(test)]
mod turn_index_guard_tests {
    use super::*;

    fn user(text: &str) -> Arc<ChatItem> {
        Arc::new(ChatItem {
            kind: ChatItemKind::User,
            text: text.to_owned(),
            ..Default::default()
        })
    }

    fn assistant(text: &str) -> Arc<ChatItem> {
        Arc::new(ChatItem {
            kind: ChatItemKind::Assistant,
            text: text.to_owned(),
            ..Default::default()
        })
    }

    #[test]
    fn turn_index_rejects_paginated_head_trimmed_and_missing_user_prefix() {
        // 1. Paginated log (earlier.is_some()) must return None instead of a relative window index.
        let paginated = SessionChatLog {
            items: vec![user("later prompt"), assistant("later reply")],
            base_index: CHAT_BASE_ORIGIN,
            seeded: true,
            earlier: Some(4096),
            ..Default::default()
        };
        assert_eq!(paginated.turn_index_for_abs_idx(CHAT_BASE_ORIGIN), None);
        assert_eq!(paginated.turn_index_for_abs_idx(CHAT_BASE_ORIGIN + 1), None);

        // 2. Unseeded log with base_index > 0 must return None.
        let shifted = SessionChatLog {
            items: vec![user("q"), assistant("a")],
            base_index: 5,
            seeded: false,
            earlier: None,
            ..Default::default()
        };
        assert_eq!(shifted.turn_index_for_abs_idx(5), None);
        assert_eq!(shifted.turn_index_for_abs_idx(6), None);

        // 3. Head-trimmed log via append_and_trim must return None.
        let mut trimmed = SessionChatLog::default();
        trimmed.append_and_trim(
            vec![
                ChatItem {
                    kind: ChatItemKind::User,
                    text: "q0".into(),
                    ..Default::default()
                },
                ChatItem {
                    kind: ChatItemKind::Assistant,
                    text: "a0".into(),
                    ..Default::default()
                },
                ChatItem {
                    kind: ChatItemKind::User,
                    text: "q1".into(),
                    ..Default::default()
                },
            ],
            2,
        );
        assert_eq!(trimmed.turn_index_for_abs_idx(trimmed.base_index), None);
        assert_eq!(trimmed.turn_index_for_abs_idx(trimmed.base_index + 1), None);

        // 4. Items with no preceding User item must return None (never fall back to 0).
        let no_user = SessionChatLog {
            items: vec![assistant("orphan reply"), user("first real prompt")],
            ..Default::default()
        };
        assert_eq!(no_user.turn_index_for_abs_idx(0), None);
        assert_eq!(no_user.turn_index_for_abs_idx(1), Some(0));

        // 5. Seeded full transcript (earlier == None, not trimmed, base_index <= CHAT_BASE_ORIGIN) works.
        let full_seeded = SessionChatLog {
            items: vec![user("q0"), assistant("a0"), user("q1"), assistant("a1")],
            base_index: CHAT_BASE_ORIGIN,
            seeded: true,
            earlier: None,
            ..Default::default()
        };
        assert_eq!(
            full_seeded.turn_index_for_abs_idx(CHAT_BASE_ORIGIN),
            Some(0)
        );
        assert_eq!(
            full_seeded.turn_index_for_abs_idx(CHAT_BASE_ORIGIN + 1),
            Some(0)
        );
        assert_eq!(
            full_seeded.turn_index_for_abs_idx(CHAT_BASE_ORIGIN + 2),
            Some(1)
        );
        assert_eq!(
            full_seeded.turn_index_for_abs_idx(CHAT_BASE_ORIGIN + 3),
            Some(1)
        );
    }

    #[cfg(unix)]
    #[gpui::test]
    fn rebind_chat_session_drops_inflight_autocomplete_and_attach_tasks(
        cx: &mut gpui::TestAppContext,
    ) {
        use std::sync::atomic::{AtomicBool, Ordering};

        struct DropFlag(Arc<AtomicBool>);
        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }

        let (shell, cx) = crate::shell::tests::open(
            cx,
            crate::shell::tests::state_path("rebind-autocomplete-attach"),
        );
        let old_sid = SessionId(10);
        let new_sid = SessionId(20);
        let other_sid = SessionId(30);
        let old_key = (krill_app_core::hosts::HostId::Local, old_sid);
        let new_key = (krill_app_core::hosts::HostId::Local, new_sid);
        let other_key = (krill_app_core::hosts::HostId::Local, other_sid);

        let ac_dropped = Arc::new(AtomicBool::new(false));
        let attach_dropped = Arc::new(AtomicBool::new(false));
        let other_dropped = Arc::new(AtomicBool::new(false));
        let (_tx1, rx1) = tokio::sync::oneshot::channel::<()>();
        let (_tx2, rx2) = tokio::sync::oneshot::channel::<()>();
        let (_tx3, rx3) = tokio::sync::oneshot::channel::<()>();

        shell.update(cx, |s, cx| {
            let pane = s.layout.focused().unwrap();
            let ac_flag = DropFlag(Arc::clone(&ac_dropped));
            let ac_task = cx.spawn(async move |_, _| {
                let _guard = ac_flag;
                rx1.await.ok();
            });
            s.chat.autocomplete.insert(
                old_key.clone(),
                catalog::AutocompleteState {
                    trigger: Some(catalog::AutocompleteTrigger {
                        kind: catalog::AutocompleteKind::File,
                        query: "src".into(),
                        replace_range: 0..4,
                    }),
                    loading: true,
                    generation: 3,
                    task: Some(ac_task),
                    ..Default::default()
                },
            );
            s.chat
                .autocomplete_missed_at
                .insert(old_key.clone(), std::time::Instant::now());

            let attach_flag = DropFlag(Arc::clone(&attach_dropped));
            let attach_task = cx.spawn(async move |_, _| {
                let _guard = attach_flag;
                rx2.await.ok();
            });
            s.chat
                .attach_tasks
                .insert((old_key.clone(), 1), attach_task);

            let other_flag = DropFlag(Arc::clone(&other_dropped));
            let other_task = cx.spawn(async move |_, _| {
                let _guard = other_flag;
                rx3.await.ok();
            });
            s.chat
                .attach_tasks
                .insert((other_key.clone(), 2), other_task);

            s.rebind_chat_session(
                &krill_app_core::hosts::HostId::Local,
                old_sid,
                new_sid,
                &[pane],
            );

            assert!(!s.chat.autocomplete.contains_key(&old_key));
            assert!(
                !s.chat.autocomplete.contains_key(&new_key),
                "in-flight autocomplete state must not migrate wedged onto new_key"
            );
            assert!(!s.chat.autocomplete_missed_at.contains_key(&old_key));
            assert!(!s.chat.attach_tasks.contains_key(&(old_key.clone(), 1)));
            assert!(s.chat.attach_tasks.contains_key(&(other_key.clone(), 2)));
        });
        cx.run_until_parked();

        assert!(ac_dropped.load(Ordering::Acquire));
        assert!(attach_dropped.load(Ordering::Acquire));
        assert!(!other_dropped.load(Ordering::Acquire));
    }

    #[cfg(unix)]
    #[gpui::test]
    fn bot_chat_prompt_rpc_session_started_rebinds_pane_sidebar_bot_and_chat_state(
        cx: &mut gpui::TestAppContext,
    ) {
        use krill_proto::bots::{BotId, BotRpcRequest, BotRpcResponse, BotSessionSummary};

        let (shell, cx) = crate::shell::tests::open(
            cx,
            crate::shell::tests::state_path("bot-chat-rpc-session-started-rebind"),
        );
        let old_sid = SessionId(410);
        let new_sid = SessionId(411);
        let host = krill_app_core::hosts::HostId::Local;
        let old_key = (host.clone(), old_sid);
        let new_key = (host.clone(), new_sid);
        let bot_id = BotId::new("krill-bot").unwrap();
        let bot_id_rpc = bot_id.clone();

        let rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| match req {
            BotRpcRequest::SendBotChatPrompt {
                bot_id: req_bot,
                session_id,
                prompt,
            } => {
                assert_eq!(req_bot, &bot_id_rpc);
                assert_eq!(*session_id, old_sid);
                assert_eq!(prompt, "auto resume message");
                Ok(BotRpcResponse::SessionStarted {
                    bot_id: bot_id_rpc.clone(),
                    session_id: new_sid,
                    pid: 9876,
                })
            }
            BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(Vec::new())),
            _ => Ok(BotRpcResponse::Ok),
        });

        cx.update(|window, cx| {
            shell.update(cx, |s, cx| {
                let pane = s.layout.focused().unwrap();
                s.layout.set_session(pane, old_sid);
                s.layout.set_chat_view(pane, true);
                s.sidebar_bots.push(krill_bots_ui::bots::SidebarBot {
                    host: host.clone(),
                    id: bot_id.clone(),
                    name: "Krill Bot".into(),
                    emoji: None,
                    avatar: krill_bots_ui::bots::avatar::Avatar::from_fields(
                        None,
                        None,
                        None,
                        "Krill Bot",
                    ),
                    avatar_color: None,
                    description: String::new(),
                    slug: "krill-bot".into(),
                    paused: false,
                    agent_id: "agy".into(),
                    permission: krill_proto::agent::Permission::Yolo,
                    can_orchestrate_bots: false,
                    workspace: None,
                    attention: 0,
                    items_open: 0,
                    items_need_you: 0,
                    access_requesters: Vec::new(),
                    sessions: vec![BotSessionSummary {
                        session_id: old_sid,
                        bot_id: bot_id.clone(),
                        link_id: None,
                        pid: 0,
                        live: false,
                        working: false,
                        label: String::new(),
                        created_at_ms: 1_000,
                        kind: krill_proto::bots::BotSessionKind::Home,
                        last_error: None,
                        last_message: None,
                        last_activity_at_ms: 0,
                        engine_mode: krill_proto::bots::BotEngineMode::Pty,
                        lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
                        active_agent_id: None,
                        staged_agent_id: None,
                    }],
                    updated_at_ms: 1_000,
                    schedules: Vec::new(),
                });
                let pending_id = 77;
                s.chat
                    .pending_prompts
                    .entry(old_key.clone())
                    .or_default()
                    .push(PendingChatPrompt {
                        id: pending_id,
                        display_text: "auto resume message".into(),
                        submitted_payload: "auto resume message".into(),
                        attachments: Vec::new(),
                        origin_item: 0,
                        status: PendingStatus::Sending,
                        submitted_at_ms: 0,
                    });
                let dispatch = PendingDispatch {
                    key: old_key.clone(),
                    pane,
                    session: old_sid,
                    pending_id,
                    submitted_payload: "auto resume message".into(),
                    bytes: b"auto resume message".to_vec(),
                    modes: krill_proto::term_modes::Modes::default(),
                    opens_terminal: false,
                    local_slash: false,
                    steer: false,
                };
                s.start_bot_chat_prompt_rpc(
                    bot_id.clone(),
                    rpc.clone(),
                    dispatch,
                    Some(&*window),
                    cx,
                );
            });
        });
        cx.run_until_parked();

        shell.read_with(cx, |s, _| {
            let pane = s.layout.focused().unwrap();
            assert_eq!(s.layout.session(pane), Some(new_sid));
            assert!(!s.chat.prompt_tasks.contains_key(&old_key));
            assert!(!s.chat.prompt_tasks.contains_key(&new_key));
            assert!(!s.chat.prompt_review.contains(&old_key));
            assert!(!s.chat.prompt_review.contains(&new_key));
            let rebound_pending = s
                .chat
                .pending_prompts
                .get(&new_key)
                .expect("rebound pending");
            assert_eq!(rebound_pending.len(), 1);
            assert_eq!(rebound_pending[0].status, PendingStatus::Submitted);
            assert_eq!(s.sidebar_bots[0].sessions[0].session_id, new_sid);
            assert!(s.sidebar_bots[0].sessions[0].live);
        });
    }

    #[cfg(unix)]
    #[gpui::test]
    fn context_window_tokens_reset_on_rebind_and_replace_but_persist_on_same_binding(
        cx: &mut gpui::TestAppContext,
    ) {
        use krill_proto::agent_history::{ChatPollSnapshot, ContextUsageSnapshot};
        use krill_proto::control::AgentState;

        let (shell, cx) = crate::shell::tests::open(
            cx,
            crate::shell::tests::state_path("chat-context-window-rebind-reset"),
        );
        let sid = SessionId(510);
        let host = krill_app_core::hosts::HostId::Local;
        let key = (host.clone(), sid);
        let now = std::time::Instant::now();

        let mk_snap =
            |session_id: &str, path: &str, window_tokens: u64, reset: bool| ChatPollSnapshot {
                agent: "claude".into(),
                bound: true,
                reset,
                session_id: session_id.into(),
                transcript_path: path.into(),
                next_offset: 100,
                items: Vec::new(),
                context_usage: Some(ContextUsageSnapshot {
                    input_tokens: 50_000,
                    cache_creation_input_tokens: 0,
                    cache_read_input_tokens: 0,
                    output_tokens: 1_000,
                    context_window_tokens: window_tokens,
                    model: "claude-opus-4-6".into(),
                    captured_at_ms: 1_000,
                }),
            };

        shell.update(cx, |s, _| {
            // 1. Bind to 1M session.
            s.apply_chat_poll_for_host_with_state(
                sid,
                host.clone(),
                mk_snap("sess-1m", "/tmp/1m.jsonl", 1_000_000, false),
                None,
                AgentState::Done,
                now,
            );
            assert_eq!(
                s.chat.logs[&key]
                    .context_usage
                    .as_ref()
                    .map(|u| u.context_window_tokens),
                Some(1_000_000)
            );

            // 2. Compaction on the SAME transcript binding keeps the proven 1M window.
            s.apply_chat_poll_for_host_with_state(
                sid,
                host.clone(),
                mk_snap("sess-1m", "/tmp/1m.jsonl", 200_000, true),
                None,
                AgentState::Done,
                now,
            );
            assert_eq!(
                s.chat.logs[&key]
                    .context_usage
                    .as_ref()
                    .map(|u| u.context_window_tokens),
                Some(1_000_000)
            );

            // 3. Rebinding to a new 200k transcript binding must NOT inherit 1M.
            s.apply_chat_poll_for_host_with_state(
                sid,
                host.clone(),
                mk_snap("sess-200k", "/tmp/200k.jsonl", 200_000, true),
                None,
                AgentState::Done,
                now,
            );
            assert_eq!(
                s.chat.logs[&key]
                    .context_usage
                    .as_ref()
                    .map(|u| u.context_window_tokens),
                Some(200_000)
            );

            // 4. `replace_on_next_poll` (`/clear` / carried rebind) also drops old 1M window.
            s.apply_chat_poll_for_host_with_state(
                sid,
                host.clone(),
                mk_snap("sess-200k", "/tmp/200k.jsonl", 1_000_000, false),
                None,
                AgentState::Done,
                now,
            );
            s.chat.logs.get_mut(&key).unwrap().replace_on_next_poll = true;
            s.apply_chat_poll_for_host_with_state(
                sid,
                host.clone(),
                mk_snap("sess-200k", "/tmp/200k.jsonl", 200_000, false),
                None,
                AgentState::Done,
                now,
            );
            assert_eq!(
                s.chat.logs[&key]
                    .context_usage
                    .as_ref()
                    .map(|u| u.context_window_tokens),
                Some(200_000)
            );
        });
    }

    #[cfg(unix)]
    #[gpui::test]
    fn submit_chat_prompt_queues_followup_while_previous_prompt_task_is_in_flight(
        cx: &mut gpui::TestAppContext,
    ) {
        let (shell, cx) = crate::shell::tests::open(
            cx,
            crate::shell::tests::state_path("chat-inflight-enter-queues"),
        );
        let sid = SessionId(610);
        let key = (krill_app_core::hosts::HostId::Local, sid);
        let (_hold_tx, hold_rx) = tokio::sync::oneshot::channel::<()>();

        cx.update(|window, cx| {
            shell.update(cx, |s, cx| {
                let pane = s.layout.focused().unwrap();
                s.layout.set_session(pane, sid);
                s.layout.set_chat_view(pane, true);
                let input = s.ensure_chat_input(key.clone(), window, cx);
                input.update(cx, |state, cx| {
                    state.set_value("second follow-up message".to_owned(), window, cx);
                });
                // Simulate first prompt delivery still in flight before AgentState turns Working.
                let inflight = cx.spawn(async move |_, _| {
                    hold_rx.await.ok();
                });
                s.chat.prompt_tasks.insert(key.clone(), inflight);

                s.submit_chat_prompt(&key, window, cx);

                assert_eq!(
                    input.read(cx).value().as_ref(),
                    "",
                    "Enter during in-flight delivery must consume and queue the draft"
                );
                let queued = &s.chat.logs[&key].queued_prompts;
                assert_eq!(queued.len(), 1);
                assert_eq!(queued[0].display_text, "second follow-up message");
            });
        });
    }

    #[cfg(unix)]
    #[gpui::test]
    fn split_chat_panes_sharing_chat_key_single_mount_inputs_without_notify_loop_and_switch_on_click(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::Focusable as _;
        use krill_proto::agent_history::ChatQuestionOption;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let (shell, cx) = crate::shell::tests::open(
            cx,
            crate::shell::tests::state_path("chat-split-same-key-single-mount"),
        );
        let sid = SessionId(712);
        let key = (krill_app_core::hosts::HostId::Local, sid);
        let now = std::time::Instant::now();

        let (pane_1, pane_2, input) = cx.update(|window, cx| {
            shell.update(cx, |s, cx| {
                let p1 = s.layout.focused().unwrap();
                s.layout.set_session(p1, sid);
                s.layout.set_chat_view(p1, true);
                s.layout.split(krill_app_core::layout::Axis::Horizontal);
                let p2 = s.layout.focused().unwrap();
                assert_ne!(p1, p2);
                s.layout.set_session(p2, sid);
                s.layout.set_chat_view(p2, true);

                s.apply_chat_poll_for_host_with_state(
                    sid,
                    krill_app_core::hosts::HostId::Local,
                    ChatPollSnapshot {
                        agent: "claude".into(),
                        session_id: "sess-split-712".into(),
                        transcript_path: "/tmp/split-712.jsonl".into(),
                        bound: true,
                        reset: true,
                        items: vec![ChatItem {
                            kind: ChatItemKind::Question,
                            title: "방식 선택".into(),
                            text: "어느 쪽으로 진행할까요?".into(),
                            options: vec![
                                ChatQuestionOption {
                                    label: "A안".into(),
                                    description: String::new(),
                                },
                                ChatQuestionOption {
                                    label: "Other".into(),
                                    description: String::new(),
                                },
                            ],
                            ..Default::default()
                        }],
                        next_offset: 1,
                        context_usage: None,
                    },
                    None,
                    krill_proto::control::AgentState::Waiting,
                    now,
                );

                let input = s.ensure_chat_input(key.clone(), window, cx);
                input.update(cx, |state, cx| {
                    state.set_value("분할 화면 공유 드래프트".to_owned(), window, cx);
                });
                s.toggle_chat_find(window, cx);
                cx.notify();
                (p1, p2, input)
            })
        });

        cx.refresh().unwrap();
        cx.update(|_, cx| {
            let s = shell.read(cx);
            assert!(
                s.chat.inputs.contains_key(&key),
                "existing chat.inputs map contract must remain intact"
            );
            assert_eq!(s.primary_chat_pane_for_key(&key, cx), Some(pane_2));
            assert!(s.is_primary_chat_pane_for_key(pane_2, &key, cx));
            assert!(!s.is_primary_chat_pane_for_key(pane_1, &key, cx));
        });

        // Secondary duplicate pane (`pane_1`) renders lightweight slots instead of mounting
        // `Textarea` / `Input` entities twice.
        let slot_p1 = cx
            .debug_bounds("chat-composer-input-slot")
            .expect("secondary duplicate pane must render lightweight composer click slot");
        assert!(
            cx.debug_bounds("chat-find-input-slot").is_some(),
            "secondary duplicate pane must render lightweight find click slot"
        );
        assert!(
            cx.debug_bounds("chat-question-other-slot").is_some(),
            "secondary duplicate pane must render lightweight question-other click slot"
        );

        // Settle once, then verify consecutive refreshes do NOT trigger 60/120Hz `geometry_changed`
        // -> `cx.notify()` ping-pong on either `shell` or `input`.
        cx.refresh().unwrap();
        let shell_notifies = Arc::new(AtomicUsize::new(0));
        let input_notifies = Arc::new(AtomicUsize::new(0));
        let sn = Arc::clone(&shell_notifies);
        let in_n = Arc::clone(&input_notifies);
        let (_sub1, _sub2) = cx.update(|_, cx| {
            (
                cx.observe(&shell, move |_, _| {
                    sn.fetch_add(1, Ordering::Relaxed);
                }),
                cx.observe(&input, move |_, _| {
                    in_n.fetch_add(1, Ordering::Relaxed);
                }),
            )
        });
        for _ in 0..5 {
            cx.refresh().unwrap();
        }
        assert_eq!(
            shell_notifies.load(Ordering::Relaxed),
            0,
            "split panes sharing ChatKey must not emit continuous Shell notifications across frames"
        );
        assert_eq!(
            input_notifies.load(Ordering::Relaxed),
            0,
            "TextareaState must not ping-pong geometry_changed across duplicate split panes"
        );

        // Clicking `pane_1`'s lightweight slot immediately switches active pane & primary mount to `pane_1`,
        // focuses `Textarea` in `pane_1`, and preserves the draft text.
        cx.simulate_click(slot_p1.center(), gpui::Modifiers::none());
        cx.refresh().unwrap();
        cx.update(|window, cx| {
            let s = shell.read(cx);
            assert_eq!(s.layout.focused(), Some(pane_1));
            assert_eq!(s.primary_chat_pane_for_key(&key, cx), Some(pane_1));
            assert!(s.is_primary_chat_pane_for_key(pane_1, &key, cx));
            assert!(!s.is_primary_chat_pane_for_key(pane_2, &key, cx));
            assert!(input.read(cx).focus_handle(cx).is_focused(window));
            assert_eq!(input.read(cx).value().as_ref(), "분할 화면 공유 드래프트");
        });
        let slot_p2 = cx
            .debug_bounds("chat-composer-input-slot")
            .expect("former primary pane_2 now renders the lightweight click slot");
        assert!(
            slot_p2.origin.x > slot_p1.origin.x,
            "click slot must move from left pane_1 ({slot_p1:?}) to right pane_2 ({slot_p2:?})"
        );

        shell_notifies.store(0, Ordering::Relaxed);
        input_notifies.store(0, Ordering::Relaxed);
        for _ in 0..5 {
            cx.refresh().unwrap();
        }
        assert_eq!(shell_notifies.load(Ordering::Relaxed), 0);
        assert_eq!(input_notifies.load(Ordering::Relaxed), 0);
    }
}
