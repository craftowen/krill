// Adapted from Orca (Copyright (c) 2026 Lovecast Inc., MIT License).
//! Durable multi-bot group chat threads, messages, `@mention` + [`BotGroupReplyMode`] routing,
//! and active turn completion relay.

use std::collections::BTreeMap;
use std::fs::{self, DirBuilder};
use std::io;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use krill_proto::SessionId;
use krill_proto::bots::{
    BotConfig, BotGroupChat, BotGroupMessage, BotGroupReplyAudience, BotGroupReplyMode,
    BotGroupRoomView, BotGroupSummary, BotGroupThread, BotGroupTurnInfo, BotGroupView, BotId,
};
use krill_proto::os::fs::DirBuilderExt as _;
use krill_proto::os::write_atomic_0600;
use serde::{Deserialize, Serialize};

use crate::bots::secrets::ensure_no_symlink_path;
use crate::bots::store::BotStore;
use crate::session::lock;

const THREADS_FILE: &str = "group-threads.json";
const MESSAGES_FILE: &str = "group-messages.json";
const TURNS_FILE: &str = "group-turns.json";
const META_FILE: &str = "group-meta.json";
const MAX_GROUP_JSON_BYTES: usize = 8 * 1024 * 1024;
const MAX_MESSAGES_PER_THREAD: usize = 200;
const MAX_TOTAL_GROUP_MESSAGES: usize = 2_000;
const MAX_GROUP_MESSAGES_SERIALIZED_BYTES: usize = 6 * 1024 * 1024;
const MAX_MESSAGE_BYTES: usize = 32 * 1024;
/// Sentinel `SessionId` marking a synchronously reserved async group dispatch slot before
/// the target bot's PTY session is bound (`D-09`).
const PENDING_DISPATCH_SESSION_ID: SessionId = SessionId(0);
const DEFAULT_READ_LIMIT: usize = 100;
/// Maximum consecutive bot-to-bot mention hops allowed in a group thread before requiring
/// an owner message to reset the chain (`BOT-07`).
pub const MAX_BOT_TO_BOT_HOPS: u32 = 4;

static MSG_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ActiveGroupTurn {
    pub group_id: String,
    pub thread_id: String,
    pub bot_id: BotId,
    pub session_id: SessionId,
    pub placeholder_message_id: String,
    pub started_at_ms: u64,
    #[serde(default)]
    pub turn_seq: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct GroupRuntimeData {
    #[serde(default)]
    threads: Vec<BotGroupThread>,
    #[serde(default)]
    messages: Vec<BotGroupMessage>,
    #[serde(default)]
    turns: Vec<ActiveGroupTurn>,
    #[serde(default)]
    audiences: BTreeMap<String, BotGroupReplyAudience>,
    #[serde(skip)]
    bot_hops: BTreeMap<(String, String), u32>,
}

/// Dispatch plan produced when posting a message to a group thread.
#[derive(Debug, Clone)]
pub(crate) struct GroupDispatchPlan {
    pub group: BotGroupChat,
    pub thread: BotGroupThread,
    pub posted_message: BotGroupMessage,
    pub target_bots: Vec<BotConfig>,
    pub prompt_for_bot: String,
    pub hop_limit_reached: bool,
}

/// Strictly-lazy durable coordinator for multi-bot group conversations.
#[derive(Debug)]
pub struct GroupCoordinator {
    bots_root: PathBuf,
    io_lock: Mutex<()>,
    state: Mutex<Option<GroupRuntimeData>>,
    revision: AtomicU64,
}

impl GroupCoordinator {
    /// Creates a lazy [`GroupCoordinator`] doing zero disk I/O until first group operation.
    #[must_use]
    pub fn new(bots_root: PathBuf) -> Self {
        Self {
            bots_root,
            io_lock: Mutex::new(()),
            state: Mutex::new(None),
            revision: AtomicU64::new(1),
        }
    }

    /// Cheap monotonic in-memory revision bumped on every persisted group mutation.
    #[must_use]
    pub(crate) fn state_revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    pub fn update_group(
        store: &BotStore,
        group_id: &str,
        name: Option<&str>,
        description: Option<String>,
        bot_ids: Option<Vec<BotId>>,
        now_ms: u64,
    ) -> io::Result<BotGroupChat> {
        store.update_group(group_id, name, description, bot_ids, now_ms)
    }

    pub fn delete_group(&self, store: &BotStore, group_id: &str) -> io::Result<()> {
        store.delete_group(group_id)?;
        let _io = lock(&self.io_lock);
        // D-17: Group deletion must succeed even if persisted group runtime JSON failed to load.
        if let Err(err) = self.ensure_loaded_locked() {
            tracing::warn!(
                group_id,
                kind = ?err.kind(),
                "failed loading group state during DeleteGroup; group removed from store"
            );
            return Ok(());
        }
        let mut guard = lock(&self.state);
        if let Some(data) = guard.as_mut() {
            data.threads.retain(|t| t.group_id != group_id);
            data.messages.retain(|m| m.group_id != group_id);
            data.turns.retain(|t| t.group_id != group_id);
            data.audiences.remove(group_id);
            data.bot_hops.retain(|(gid, _), _| gid != group_id);
            self.persist_locked(data)?;
        }
        Ok(())
    }

    pub(crate) fn prune_removed_members_for_updated_group(
        &self,
        group: &BotGroupChat,
    ) -> Vec<(BotId, SessionId)> {
        let _io = lock(&self.io_lock);
        if self.ensure_loaded_locked().is_err() {
            return Vec::new();
        }
        let mut guard = lock(&self.state);
        let Some(data) = guard.as_mut() else {
            return Vec::new();
        };
        let mut changed = false;
        if let Some(BotGroupReplyAudience::Bot { bot_id }) = data.audiences.get(&group.id)
            && !group.bot_ids.contains(bot_id)
        {
            data.audiences
                .insert(group.id.clone(), BotGroupReplyAudience::Mentions);
            changed = true;
        }
        let mut removed = Vec::new();
        let mut removed_placeholders = Vec::new();
        data.turns.retain(|t| {
            let drop_turn = t.group_id == group.id && !group.bot_ids.contains(&t.bot_id);
            if drop_turn {
                removed.push((t.bot_id.clone(), t.session_id));
                removed_placeholders.push(t.placeholder_message_id.clone());
                changed = true;
            }
            !drop_turn
        });
        if !removed_placeholders.is_empty() {
            data.messages.retain(|m| {
                !(removed_placeholders.contains(&m.message_id)
                    && m.in_progress
                    && m.body.trim().is_empty())
            });
            for msg in &mut data.messages {
                if removed_placeholders.contains(&msg.message_id) && msg.in_progress {
                    msg.in_progress = false;
                }
            }
        }
        if changed {
            self.persist_locked(data).ok();
        }
        removed
    }

    #[cfg(test)]
    pub(crate) fn prune_audience_for_updated_group(&self, group: &BotGroupChat) {
        let _ = self.prune_removed_members_for_updated_group(group);
    }

    pub fn reorder_groups(store: &BotStore, group_ids: &[String]) -> io::Result<Vec<BotGroupChat>> {
        store.reorder_groups(group_ids)
    }

    pub fn new_thread(
        &self,
        store: &BotStore,
        group_id: &str,
        title: Option<&str>,
        now_ms: u64,
    ) -> io::Result<BotGroupThread> {
        let group = store.get_group(group_id)?.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("group not found: {group_id}"),
            )
        })?;
        let cleaned_title = title
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("New thread")
            .to_owned();

        let _io = lock(&self.io_lock);
        self.ensure_loaded_locked()?;
        let mut guard = lock(&self.state);
        let data = guard
            .as_mut()
            .ok_or_else(|| io::Error::other("missing state"))?;
        let seq = MSG_SEQ.fetch_add(1, Ordering::Relaxed);
        let thread = BotGroupThread {
            thread_id: format!("thr-{now_ms}-{seq}"),
            group_id: group.id,
            title: cleaned_title,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        };
        data.threads.push(thread.clone());
        self.persist_locked(data)?;
        Ok(thread)
    }

    pub fn list_group_summaries(&self, store: &BotStore) -> io::Result<Vec<BotGroupSummary>> {
        let groups = store.list_groups()?;
        let _io = lock(&self.io_lock);
        self.ensure_loaded_locked()?;
        let guard = lock(&self.state);
        let data = guard
            .as_ref()
            .ok_or_else(|| io::Error::other("missing state"))?;

        Ok(groups
            .into_iter()
            .map(|group| {
                let mut threads: Vec<BotGroupThread> = data
                    .threads
                    .iter()
                    .filter(|t| t.group_id == group.id)
                    .cloned()
                    .collect();
                threads.sort_by_key(|a| std::cmp::Reverse(a.updated_at_ms));
                let latest_message = data
                    .messages
                    .iter()
                    .rev()
                    .find(|m| {
                        m.group_id == group.id && (!m.body.trim().is_empty() || m.in_progress)
                    })
                    .cloned();
                let active_turns = data
                    .turns
                    .iter()
                    .filter(|t| t.group_id == group.id)
                    .map(|t| BotGroupTurnInfo {
                        group_id: t.group_id.clone(),
                        thread_id: t.thread_id.clone(),
                        bot_id: t.bot_id.clone(),
                        session_id: t.session_id,
                        message_id: t.placeholder_message_id.clone(),
                        started_at_ms: t.started_at_ms,
                    })
                    .collect();
                let reply_audience =
                    effective_audience(data.audiences.get(&group.id), &group.bot_ids);
                BotGroupSummary {
                    group,
                    reply_audience,
                    threads,
                    latest_message,
                    active_turns,
                }
            })
            .collect())
    }

    pub fn set_reply_audience(
        &self,
        store: &BotStore,
        group_id: &str,
        audience: BotGroupReplyAudience,
    ) -> io::Result<BotGroupReplyAudience> {
        let group = store.get_group(group_id)?.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("group not found: {group_id}"),
            )
        })?;
        if let BotGroupReplyAudience::Bot { ref bot_id } = audience
            && !group.bot_ids.contains(bot_id)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "bot {} is not a member of group {group_id}",
                    bot_id.as_str()
                ),
            ));
        }
        let _io = lock(&self.io_lock);
        self.ensure_loaded_locked()?;
        let mut guard = lock(&self.state);
        let data = guard
            .as_mut()
            .ok_or_else(|| io::Error::other("missing state"))?;
        data.audiences.insert(group.id, audience.clone());
        self.persist_locked(data)?;
        Ok(audience)
    }

    pub fn read_group_room(
        &self,
        store: &BotStore,
        group_id: &str,
        thread_id: Option<&str>,
        before_message_id: Option<&str>,
        limit: Option<u32>,
    ) -> io::Result<BotGroupRoomView> {
        let group = store.get_group(group_id)?.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("group not found: {group_id}"),
            )
        })?;

        let _io = lock(&self.io_lock);
        self.ensure_loaded_locked()?;
        let guard = lock(&self.state);
        let data = guard
            .as_ref()
            .ok_or_else(|| io::Error::other("missing state"))?;

        let mut threads: Vec<BotGroupThread> = data
            .threads
            .iter()
            .filter(|t| t.group_id == group.id)
            .cloned()
            .collect();
        threads.sort_by_key(|a| std::cmp::Reverse(a.updated_at_ms));

        let selected_thread_id = match thread_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(explicit) => {
                if !threads.iter().any(|t| t.thread_id == explicit) {
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        format!("group thread not found: {explicit}"),
                    ));
                }
                Some(explicit.to_owned())
            }
            None => threads.first().map(|t| t.thread_id.clone()),
        };

        let cap = limit
            .and_then(|n| usize::try_from(n).ok())
            .map_or(DEFAULT_READ_LIMIT, |n| n.clamp(1, MAX_MESSAGES_PER_THREAD));

        let mut thread_msgs: Vec<BotGroupMessage> = if let Some(ref tid) = selected_thread_id {
            data.messages
                .iter()
                .filter(|m| m.group_id == group.id && &m.thread_id == tid)
                .cloned()
                .collect()
        } else {
            Vec::new()
        };

        let end = before_message_id
            .and_then(|anchor| thread_msgs.iter().position(|m| m.message_id == anchor))
            .unwrap_or(thread_msgs.len());
        let start = end.saturating_sub(cap);
        let has_earlier = start > 0;
        let messages = thread_msgs.drain(start..end).collect();

        let active_turns = data
            .turns
            .iter()
            .filter(|t| {
                t.group_id == group.id
                    && selected_thread_id
                        .as_ref()
                        .is_none_or(|tid| &t.thread_id == tid)
            })
            .map(|t| BotGroupTurnInfo {
                group_id: t.group_id.clone(),
                thread_id: t.thread_id.clone(),
                bot_id: t.bot_id.clone(),
                session_id: t.session_id,
                message_id: t.placeholder_message_id.clone(),
                started_at_ms: t.started_at_ms,
            })
            .collect();
        let reply_audience = effective_audience(data.audiences.get(&group.id), &group.bot_ids);

        Ok(BotGroupRoomView {
            group,
            reply_audience,
            threads,
            active_thread_id: selected_thread_id,
            messages,
            has_earlier,
            active_turns,
        })
    }

    pub fn read_group(
        &self,
        store: &BotStore,
        group_id: &str,
        thread_id: Option<&str>,
        limit: Option<u32>,
    ) -> io::Result<BotGroupView> {
        let room = self.read_group_room(store, group_id, thread_id, None, limit)?;
        let active_run =
            !room.active_turns.is_empty() || room.messages.iter().any(|m| m.in_progress);
        Ok(BotGroupView {
            group: room.group,
            threads: room.threads,
            messages: room.messages,
            active_run,
        })
    }

    #[expect(clippy::too_many_arguments, reason = "group message dispatch inputs")]
    pub(crate) fn prepare_message_dispatch(
        &self,
        store: &BotStore,
        group_id: &str,
        thread_id: Option<&str>,
        sender: &str,
        text: &str,
        reply_mode: Option<BotGroupReplyMode>,
        now_ms: u64,
    ) -> io::Result<GroupDispatchPlan> {
        let audience = reply_mode.map(|mode| match mode {
            BotGroupReplyMode::All | BotGroupReplyMode::Selected => BotGroupReplyAudience::All,
            BotGroupReplyMode::Mentions => BotGroupReplyAudience::Mentions,
        });
        let legacy_selected = reply_mode == Some(BotGroupReplyMode::Selected);
        self.prepare_message_dispatch_inner(
            store,
            group_id,
            thread_id,
            sender,
            text,
            audience,
            legacy_selected,
            now_ms,
        )
    }

    #[expect(clippy::too_many_arguments, reason = "group message dispatch inputs")]
    pub(crate) fn prepare_message_dispatch_with_audience(
        &self,
        store: &BotStore,
        group_id: &str,
        thread_id: Option<&str>,
        sender: &str,
        text: &str,
        audience: BotGroupReplyAudience,
        now_ms: u64,
    ) -> io::Result<GroupDispatchPlan> {
        self.prepare_message_dispatch_inner(
            store,
            group_id,
            thread_id,
            sender,
            text,
            Some(audience),
            false,
            now_ms,
        )
    }

    #[expect(clippy::too_many_arguments, reason = "group message dispatch inputs")]
    fn prepare_message_dispatch_inner(
        &self,
        store: &BotStore,
        group_id: &str,
        thread_id: Option<&str>,
        sender: &str,
        text: &str,
        audience: Option<BotGroupReplyAudience>,
        legacy_selected: bool,
        now_ms: u64,
    ) -> io::Result<GroupDispatchPlan> {
        let trimmed_text = text.trim();
        if trimmed_text.is_empty() || trimmed_text.len() > MAX_MESSAGE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "group message text must be between 1 and 32768 bytes",
            ));
        }
        let sender_clean = sender.trim();
        let sender_name = if sender_clean.is_empty() {
            "owner".to_owned()
        } else {
            sender_clean.to_owned()
        };

        let group = store.get_group(group_id)?.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("group not found: {group_id}"),
            )
        })?;

        let all_bots = store.list_bots()?;
        let mut member_bots = Vec::new();
        for bid in &group.bot_ids {
            if let Some(bot) = all_bots.iter().find(|b| &b.id == bid) {
                member_bots.push(bot.clone());
            }
        }

        let _io = lock(&self.io_lock);
        self.ensure_loaded_locked()?;
        let mut guard = lock(&self.state);
        let data = guard
            .as_mut()
            .ok_or_else(|| io::Error::other("missing state"))?;

        let mentioned_ids = extract_mentions(trimmed_text, &member_bots);
        let resolved_audience = if legacy_selected {
            if mentioned_ids.is_empty() {
                member_bots
                    .first()
                    .map_or(BotGroupReplyAudience::Mentions, |b| {
                        BotGroupReplyAudience::Bot {
                            bot_id: b.id.clone(),
                        }
                    })
            } else {
                BotGroupReplyAudience::Mentions
            }
        } else {
            match audience {
                Some(explicit) => explicit,
                None => effective_audience(data.audiences.get(&group.id), &group.bot_ids),
            }
        };
        let sender_bot = member_bots.iter().find(|b| {
            sender_name == b.id.as_str()
                || sender_name == format!("bot:{}", b.id.as_str())
                || sender_name == format!("bot:{}", b.slug.as_str())
        });
        let sender_bot_id = sender_bot.map(|b| b.id.clone());
        // FLOW-17: Preserve bot display name on bot-authored group messages instead of raw bot_id.
        let posted_sender_id =
            sender_bot.map_or_else(|| sender_name.clone(), |b| b.id.as_str().to_owned());
        let posted_sender_name = sender_bot.map_or_else(|| sender_name.clone(), |b| b.name.clone());
        let target_ids: Vec<BotId> = match resolved_audience {
            BotGroupReplyAudience::All => member_bots
                .iter()
                .filter(|b| sender_bot_id.as_ref() != Some(&b.id))
                .map(|b| b.id.clone())
                .collect(),
            BotGroupReplyAudience::Mentions => mentioned_ids.clone(),
            BotGroupReplyAudience::Bot { bot_id } => {
                if mentioned_ids.is_empty() {
                    vec![bot_id]
                } else {
                    mentioned_ids.clone()
                }
            }
        };

        // D-18: Capture human-readable `Name (@slug)` labels before `member_bots` is filtered.
        let member_labels: Vec<String> = group
            .bot_ids
            .iter()
            .map(|id| {
                member_bots.iter().find(|b| &b.id == id).map_or_else(
                    || id.as_str().to_owned(),
                    |b| format!("{} (@{})", b.name, b.slug.as_str()),
                )
            })
            .collect();

        let mut target_bots: Vec<BotConfig> = member_bots
            .into_iter()
            .filter(|b| {
                target_ids.contains(&b.id) && !b.paused && sender_bot_id.as_ref() != Some(&b.id)
            })
            .collect();

        let thread = if let Some(explicit) = thread_id.map(str::trim).filter(|s| !s.is_empty()) {
            let pos = data
                .threads
                .iter()
                .position(|t| t.group_id == group.id && t.thread_id == explicit)
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        format!("group thread not found: {explicit}"),
                    )
                })?;
            let Some(t) = data.threads.get_mut(pos) else {
                return Err(io::Error::other("group thread vanished"));
            };
            t.updated_at_ms = now_ms;
            t.clone()
        } else if let Some(pos) = data
            .threads
            .iter()
            .enumerate()
            .filter(|(_, t)| t.group_id == group.id)
            .max_by_key(|(_, t)| t.updated_at_ms)
            .map(|(i, _)| i)
        {
            let Some(t) = data.threads.get_mut(pos) else {
                return Err(io::Error::other("group thread vanished"));
            };
            t.updated_at_ms = now_ms;
            t.clone()
        } else {
            let seq = MSG_SEQ.fetch_add(1, Ordering::Relaxed);
            let created = BotGroupThread {
                thread_id: format!("thr-{now_ms}-{seq}"),
                group_id: group.id.clone(),
                title: "Main thread".to_owned(),
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
            };
            data.threads.push(created.clone());
            created
        };

        let hop_key = (group.id.clone(), thread.thread_id.clone());
        let mut hop_limit_reached = false;
        if sender_bot_id.is_none() {
            data.bot_hops.remove(&hop_key);
        } else if !target_bots.is_empty() {
            let hops = data.bot_hops.entry(hop_key).or_insert(0);
            if *hops >= MAX_BOT_TO_BOT_HOPS {
                target_bots.clear();
                hop_limit_reached = true;
            } else {
                *hops = hops.saturating_add(1);
            }
        }

        let seq = MSG_SEQ.fetch_add(1, Ordering::Relaxed);
        let posted_message = BotGroupMessage {
            message_id: format!("gmsg-{now_ms}-{seq}"),
            group_id: group.id.clone(),
            thread_id: thread.thread_id.clone(),
            sender_id: posted_sender_id,
            sender_name: posted_sender_name,
            body: trimmed_text.to_owned(),
            mentions: mentioned_ids,
            created_at_ms: now_ms,
            in_progress: false,
        };
        data.messages.push(posted_message.clone());
        prune_thread_messages(&mut data.messages, &group.id, &thread.thread_id);

        let recent_context: Vec<String> = data
            .messages
            .iter()
            .filter(|m| m.group_id == group.id && m.thread_id == thread.thread_id && !m.in_progress)
            .rev()
            .take(10)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|m| format!("{}: {}", m.sender_name, m.body))
            .collect();

        let prompt_for_bot = format!(
            "[Group Chat '{}' ({}) | Thread: '{}' ({}) | Members: {}]\n\
             Recent messages:\n{}\n\n\
             Reply concisely as yourself in this group thread. Your final reply will be posted back to the group.",
            group.name,
            group.id,
            thread.title,
            thread.thread_id,
            member_labels.join(", "),
            recent_context.join("\n"),
        );

        self.persist_locked(data)?;
        Ok(GroupDispatchPlan {
            group,
            thread,
            posted_message,
            target_bots,
            prompt_for_bot,
            hop_limit_reached,
        })
    }

    #[cfg(test)]
    pub(crate) fn record_turn_started(
        &self,
        group_id: &str,
        thread_id: &str,
        bot: &BotConfig,
        session_id: SessionId,
        now_ms: u64,
    ) -> io::Result<()> {
        self.record_turn_started_seq(group_id, thread_id, bot, session_id, None, now_ms)
    }

    /// Synchronously reserves an `in_progress` placeholder slot before an async group target
    /// wake binds a real PTY session (`D-09`), so `read_group_room` immediately reflects
    /// `active_run: true` and subsequent binding updates the slot in place without flicker.
    pub(crate) fn record_pending_dispatch(
        &self,
        group_id: &str,
        thread_id: &str,
        bot: &BotConfig,
        now_ms: u64,
    ) -> io::Result<String> {
        let _io = lock(&self.io_lock);
        self.ensure_loaded_locked()?;
        let mut guard = lock(&self.state);
        let data = guard
            .as_mut()
            .ok_or_else(|| io::Error::other("missing state"))?;

        let seq = MSG_SEQ.fetch_add(1, Ordering::Relaxed);
        let placeholder_id = format!("gmsg-{now_ms}-{seq}");
        data.messages.push(BotGroupMessage {
            message_id: placeholder_id.clone(),
            group_id: group_id.to_owned(),
            thread_id: thread_id.to_owned(),
            sender_id: bot.id.as_str().to_owned(),
            sender_name: bot.name.clone(),
            body: String::new(),
            mentions: Vec::new(),
            created_at_ms: now_ms,
            in_progress: true,
        });
        data.turns.push(ActiveGroupTurn {
            group_id: group_id.to_owned(),
            thread_id: thread_id.to_owned(),
            bot_id: bot.id.clone(),
            session_id: PENDING_DISPATCH_SESSION_ID,
            placeholder_message_id: placeholder_id.clone(),
            started_at_ms: now_ms,
            turn_seq: None,
        });
        prune_thread_messages(&mut data.messages, group_id, thread_id);
        self.persist_locked(data)?;
        Ok(placeholder_id)
    }

    /// Returns `true` if the async pending dispatch slot identified by `placeholder_id` has not
    /// been cancelled by `StopGroup`, `StopGroupMember`, `ClearGroupThread`, `DeleteGroup`,
    /// `UpdateGroup`, or `DeleteBot`.
    #[must_use]
    pub(crate) fn is_pending_dispatch_active(&self, placeholder_id: &str) -> bool {
        let _io = lock(&self.io_lock);
        if self.ensure_loaded_locked().is_err() {
            return false;
        }
        let guard = lock(&self.state);
        guard.as_ref().is_some_and(|data| {
            data.turns.iter().any(|t| {
                t.placeholder_message_id == placeholder_id
                    && t.session_id == PENDING_DISPATCH_SESSION_ID
            })
        })
    }

    /// Binds a specific reserved pending dispatch slot (`placeholder_id`) to `(session_id, turn_seq)`.
    ///
    /// Returns `Ok(true)` if the slot was still pending and bound in place, or `Ok(false)` if it
    /// was already cancelled (in which case NO new `ActiveGroupTurn` or bubble is created).
    #[expect(
        clippy::too_many_arguments,
        reason = "group pending slot binding context"
    )]
    pub(crate) fn record_turn_started_for_pending(
        &self,
        group_id: &str,
        thread_id: &str,
        bot: &BotConfig,
        placeholder_id: &str,
        session_id: SessionId,
        turn_seq: Option<u64>,
        now_ms: u64,
    ) -> io::Result<bool> {
        let _io = lock(&self.io_lock);
        self.ensure_loaded_locked()?;
        let mut guard = lock(&self.state);
        let data = guard
            .as_mut()
            .ok_or_else(|| io::Error::other("missing state"))?;

        let Some(pending_idx) = data.turns.iter().position(|t| {
            t.placeholder_message_id == placeholder_id
                && t.group_id == group_id
                && t.thread_id == thread_id
                && t.bot_id == bot.id
                && t.session_id == PENDING_DISPATCH_SESSION_ID
        }) else {
            return Ok(false);
        };
        if let Some(turn) = data.turns.get_mut(pending_idx) {
            turn.session_id = session_id;
            turn.turn_seq = turn_seq;
            turn.started_at_ms = now_ms;
        }
        let mut replaced_placeholders = Vec::new();
        data.turns.retain(|t| {
            if t.placeholder_message_id == placeholder_id {
                return true;
            }
            let same_slot =
                t.group_id == group_id && t.thread_id == thread_id && t.bot_id == bot.id;
            if !same_slot || t.session_id == PENDING_DISPATCH_SESSION_ID {
                return true;
            }
            let keep_distinct_queued_turn = t.session_id == session_id
                && matches!((t.turn_seq, turn_seq), (Some(existing), Some(incoming)) if existing != incoming);
            if keep_distinct_queued_turn {
                true
            } else {
                replaced_placeholders.push(t.placeholder_message_id.clone());
                false
            }
        });
        if !replaced_placeholders.is_empty() {
            data.messages.retain(|m| {
                !(replaced_placeholders.contains(&m.message_id)
                    && m.in_progress
                    && m.body.trim().is_empty())
            });
            for msg in &mut data.messages {
                if replaced_placeholders.contains(&msg.message_id) && msg.in_progress {
                    msg.in_progress = false;
                }
            }
        }
        self.persist_locked(data)?;
        Ok(true)
    }

    pub(crate) fn record_turn_started_seq(
        &self,
        group_id: &str,
        thread_id: &str,
        bot: &BotConfig,
        session_id: SessionId,
        turn_seq: Option<u64>,
        now_ms: u64,
    ) -> io::Result<()> {
        let _io = lock(&self.io_lock);
        self.ensure_loaded_locked()?;
        let mut guard = lock(&self.state);
        let data = guard
            .as_mut()
            .ok_or_else(|| io::Error::other("missing state"))?;

        // D-09: If an async dispatch already reserved a pending `SessionId(0)` placeholder for
        // this `(group, thread, bot)` slot, bind it in place (FIFO) to avoid UI flicker and
        // preserve queued burst turns.
        if let Some(pending_idx) = data.turns.iter().position(|t| {
            t.group_id == group_id
                && t.thread_id == thread_id
                && t.bot_id == bot.id
                && t.session_id == PENDING_DISPATCH_SESSION_ID
        }) {
            let pending_placeholder_id = data
                .turns
                .get(pending_idx)
                .map(|t| t.placeholder_message_id.clone())
                .unwrap_or_default();
            if let Some(turn) = data.turns.get_mut(pending_idx) {
                turn.session_id = session_id;
                turn.turn_seq = turn_seq;
                turn.started_at_ms = now_ms;
            }
            // Drop any stale bound turns on a different session or identical `turn_seq` while
            // preserving distinct queued `turn_seq` entries and any other pending `SessionId(0)`
            // slots for burst messages.
            let mut replaced_placeholders = Vec::new();
            data.turns.retain(|t| {
                if t.placeholder_message_id == pending_placeholder_id {
                    return true;
                }
                let same_slot =
                    t.group_id == group_id && t.thread_id == thread_id && t.bot_id == bot.id;
                if !same_slot || t.session_id == PENDING_DISPATCH_SESSION_ID {
                    return true;
                }
                let keep_distinct_queued_turn = t.session_id == session_id
                    && matches!((t.turn_seq, turn_seq), (Some(existing), Some(incoming)) if existing != incoming);
                if keep_distinct_queued_turn {
                    true
                } else {
                    replaced_placeholders.push(t.placeholder_message_id.clone());
                    false
                }
            });
            if !replaced_placeholders.is_empty() {
                data.messages.retain(|m| {
                    !(replaced_placeholders.contains(&m.message_id)
                        && m.in_progress
                        && m.body.trim().is_empty())
                });
                for msg in &mut data.messages {
                    if replaced_placeholders.contains(&msg.message_id) && msg.in_progress {
                        msg.in_progress = false;
                    }
                }
            }
            self.persist_locked(data)?;
            return Ok(());
        }

        let mut replaced_placeholders = Vec::new();
        data.turns.retain(|t| {
            let same_slot =
                t.group_id == group_id && t.thread_id == thread_id && t.bot_id == bot.id;
            // Preserve queued/in-flight turns belonging to the SAME session with a distinct
            // monotonic `turn_seq` so burst group messages queued in `BotRuntime` do not evict
            // earlier placeholders before their replies finish (MB-03).
            let keep_distinct_queued_turn = t.session_id == session_id
                && matches!((t.turn_seq, turn_seq), (Some(existing), Some(incoming)) if existing != incoming);
            let replacing = same_slot
                && t.session_id != PENDING_DISPATCH_SESSION_ID
                && !keep_distinct_queued_turn;
            if replacing {
                replaced_placeholders.push(t.placeholder_message_id.clone());
            }
            !replacing
        });
        if !replaced_placeholders.is_empty() {
            data.messages.retain(|m| {
                !(replaced_placeholders.contains(&m.message_id)
                    && m.in_progress
                    && m.body.trim().is_empty())
            });
            for msg in &mut data.messages {
                if replaced_placeholders.contains(&msg.message_id) && msg.in_progress {
                    msg.in_progress = false;
                }
            }
        }

        let seq = MSG_SEQ.fetch_add(1, Ordering::Relaxed);
        let placeholder_id = format!("gmsg-{now_ms}-{seq}");
        data.messages.push(BotGroupMessage {
            message_id: placeholder_id.clone(),
            group_id: group_id.to_owned(),
            thread_id: thread_id.to_owned(),
            sender_id: bot.id.as_str().to_owned(),
            sender_name: bot.name.clone(),
            body: String::new(),
            mentions: Vec::new(),
            created_at_ms: now_ms,
            in_progress: true,
        });
        data.turns.push(ActiveGroupTurn {
            group_id: group_id.to_owned(),
            thread_id: thread_id.to_owned(),
            bot_id: bot.id.clone(),
            session_id,
            placeholder_message_id: placeholder_id,
            started_at_ms: now_ms,
            turn_seq,
        });
        prune_thread_messages(&mut data.messages, group_id, thread_id);
        self.persist_locked(data)?;
        Ok(())
    }

    /// Converts a specific still-pending async dispatch slot (`placeholder_id`) into a visible
    /// `[dispatch failed: ...]` message. If the slot was already cancelled (by stop/clear/delete/
    /// member removal), returns `Ok(None)` without injecting a ghost failure message.
    pub(crate) fn record_dispatch_failure_for_pending(
        &self,
        group_id: &str,
        thread_id: &str,
        bot: &BotConfig,
        placeholder_id: &str,
        error: &str,
        now_ms: u64,
    ) -> io::Result<Option<BotGroupMessage>> {
        let _io = lock(&self.io_lock);
        self.ensure_loaded_locked()?;
        let mut guard = lock(&self.state);
        let data = guard
            .as_mut()
            .ok_or_else(|| io::Error::other("missing state"))?;

        let Some(pending_idx) = data.turns.iter().position(|t| {
            t.placeholder_message_id == placeholder_id
                && t.group_id == group_id
                && t.thread_id == thread_id
                && t.bot_id == bot.id
                && t.session_id == PENDING_DISPATCH_SESSION_ID
        }) else {
            return Ok(None);
        };
        data.turns.remove(pending_idx);
        let body = format!("[dispatch failed: {}]", error.trim());
        let msg = if let Some(existing) = data
            .messages
            .iter_mut()
            .find(|m| m.message_id == placeholder_id)
        {
            body.clone_into(&mut existing.body);
            existing.in_progress = false;
            existing.created_at_ms = now_ms;
            existing.clone()
        } else {
            let msg = BotGroupMessage {
                message_id: placeholder_id.to_owned(),
                group_id: group_id.to_owned(),
                thread_id: thread_id.to_owned(),
                sender_id: bot.id.as_str().to_owned(),
                sender_name: bot.name.clone(),
                body,
                mentions: Vec::new(),
                created_at_ms: now_ms,
                in_progress: false,
            };
            data.messages.push(msg.clone());
            msg
        };
        if let Some(t) = data
            .threads
            .iter_mut()
            .find(|t| t.group_id == group_id && t.thread_id == thread_id)
        {
            t.updated_at_ms = now_ms;
        }
        prune_thread_messages(&mut data.messages, group_id, thread_id);
        self.persist_locked(data)?;
        Ok(Some(msg))
    }

    /// Records a visible dispatch failure note in a group thread when a targeted bot could not
    /// be started or woken (e.g., missing CLI, unknown agent, or spawn error).
    pub(crate) fn record_dispatch_failure(
        &self,
        group_id: &str,
        thread_id: &str,
        bot: &BotConfig,
        error: &str,
        now_ms: u64,
    ) -> io::Result<BotGroupMessage> {
        let _io = lock(&self.io_lock);
        self.ensure_loaded_locked()?;
        let mut guard = lock(&self.state);
        let data = guard
            .as_mut()
            .ok_or_else(|| io::Error::other("missing state"))?;

        let body = format!("[dispatch failed: {}]", error.trim());
        // D-09: If a pending async dispatch slot was reserved for this `(group, thread, bot)`,
        // convert its placeholder in place instead of leaving a stuck `in_progress` bubble.
        let pending_placeholder = data
            .turns
            .iter()
            .position(|t| {
                t.group_id == group_id
                    && t.thread_id == thread_id
                    && t.bot_id == bot.id
                    && t.session_id == PENDING_DISPATCH_SESSION_ID
            })
            .map(|idx| data.turns.remove(idx).placeholder_message_id);

        let msg = if let Some(ref pid) = pending_placeholder
            && let Some(existing) = data.messages.iter_mut().find(|m| &m.message_id == pid)
        {
            body.clone_into(&mut existing.body);
            existing.in_progress = false;
            existing.created_at_ms = now_ms;
            existing.clone()
        } else {
            let seq = MSG_SEQ.fetch_add(1, Ordering::Relaxed);
            let msg = BotGroupMessage {
                message_id: format!("gmsg-{now_ms}-{seq}"),
                group_id: group_id.to_owned(),
                thread_id: thread_id.to_owned(),
                sender_id: bot.id.as_str().to_owned(),
                sender_name: bot.name.clone(),
                body,
                mentions: Vec::new(),
                created_at_ms: now_ms,
                in_progress: false,
            };
            data.messages.push(msg.clone());
            msg
        };
        if let Some(t) = data
            .threads
            .iter_mut()
            .find(|t| t.group_id == group_id && t.thread_id == thread_id)
        {
            t.updated_at_ms = now_ms;
        }
        prune_thread_messages(&mut data.messages, group_id, thread_id);
        self.persist_locked(data)?;
        Ok(msg)
    }

    /// Relays a finished bot turn's output into any matching active group chat turn.
    #[cfg(test)]
    pub(crate) fn on_bot_turn_finished(
        &self,
        bot_id: &BotId,
        session_id: SessionId,
        reply_text: &str,
        now_ms: u64,
    ) -> io::Result<Option<BotGroupMessage>> {
        self.on_bot_turn_finished_seq(bot_id, session_id, None, reply_text, now_ms)
    }

    /// Relays a finished bot turn's output into a matching active group chat turn, enforcing
    /// `turn_seq` correlation so an earlier non-group or untracked (`None`) completion cannot
    /// hijack or delete a sequence-tagged (`Some(n)`) group placeholder (R4D-02).
    pub(crate) fn on_bot_turn_finished_seq(
        &self,
        bot_id: &BotId,
        session_id: SessionId,
        turn_seq: Option<u64>,
        reply_text: &str,
        now_ms: u64,
    ) -> io::Result<Option<BotGroupMessage>> {
        self.on_bot_turn_finished_with_store(None, bot_id, session_id, turn_seq, reply_text, now_ms)
    }

    /// Relays a finished bot turn's output into a matching active group chat turn, populating
    /// parsed `@mention` IDs and human display names when `store` is supplied (`D-18`).
    pub(crate) fn on_bot_turn_finished_with_store(
        &self,
        store: Option<&BotStore>,
        bot_id: &BotId,
        session_id: SessionId,
        turn_seq: Option<u64>,
        reply_text: &str,
        now_ms: u64,
    ) -> io::Result<Option<BotGroupMessage>> {
        let trimmed = reply_text.trim();
        let all_bots = if trimmed.is_empty() {
            Vec::new()
        } else {
            store.and_then(|s| s.list_bots().ok()).unwrap_or_default()
        };

        let _io = lock(&self.io_lock);
        self.ensure_loaded_locked()?;
        let mut guard = lock(&self.state);
        let data = guard
            .as_mut()
            .ok_or_else(|| io::Error::other("missing state"))?;

        let Some(turn_idx) = data.turns.iter().position(|t| {
            &t.bot_id == bot_id
                && t.session_id == session_id
                && match (t.turn_seq, turn_seq) {
                    (Some(expected), Some(actual)) => expected == actual,
                    (None, _) => true,
                    (Some(_), None) => false,
                }
        }) else {
            return Ok(None);
        };
        let turn = data.turns.remove(turn_idx);
        let mut completed_msg = None;

        let mentions = if trimmed.is_empty() {
            Vec::new()
        } else if let Some(s) = store
            && let Ok(Some(group)) = s.get_group(&turn.group_id)
        {
            let members: Vec<BotConfig> = group
                .bot_ids
                .iter()
                .filter_map(|bid| all_bots.iter().find(|b| &b.id == bid).cloned())
                .collect();
            extract_mentions(trimmed, &members)
        } else {
            Vec::new()
        };
        let display_name = all_bots
            .iter()
            .find(|b| &b.id == bot_id)
            .map_or_else(|| bot_id.as_str().to_owned(), |b| b.name.clone());

        if trimmed.is_empty() {
            data.messages
                .retain(|m| m.message_id != turn.placeholder_message_id);
        } else if let Some(msg) = data
            .messages
            .iter_mut()
            .find(|m| m.message_id == turn.placeholder_message_id)
        {
            trimmed.clone_into(&mut msg.body);
            msg.mentions = mentions;
            msg.in_progress = false;
            msg.created_at_ms = now_ms;
            completed_msg = Some(msg.clone());
        } else {
            let seq = MSG_SEQ.fetch_add(1, Ordering::Relaxed);
            let msg = BotGroupMessage {
                message_id: format!("gmsg-{now_ms}-{seq}"),
                group_id: turn.group_id.clone(),
                thread_id: turn.thread_id.clone(),
                sender_id: bot_id.as_str().to_owned(),
                sender_name: display_name,
                body: trimmed.to_owned(),
                mentions,
                created_at_ms: now_ms,
                in_progress: false,
            };
            data.messages.push(msg.clone());
            prune_thread_messages(&mut data.messages, &turn.group_id, &turn.thread_id);
            completed_msg = Some(msg);
        }
        if let Some(t) = data
            .threads
            .iter_mut()
            .find(|t| t.group_id == turn.group_id && t.thread_id == turn.thread_id)
        {
            t.updated_at_ms = now_ms;
        }
        self.persist_locked(data)?;
        Ok(completed_msg)
    }

    /// Cancels all active turns for `group_id` (optionally scoped to `thread_id`) and returns
    /// `(bot_id, session_id)` pairs to interrupt in `BotRuntime`.
    pub(crate) fn stop_group(
        &self,
        store: &BotStore,
        group_id: &str,
        thread_id: Option<&str>,
    ) -> io::Result<Vec<(BotId, SessionId)>> {
        self.stop_group_member(store, group_id, thread_id, None)
    }

    pub(crate) fn stop_group_member(
        &self,
        store: &BotStore,
        group_id: &str,
        thread_id: Option<&str>,
        bot_id: Option<&BotId>,
    ) -> io::Result<Vec<(BotId, SessionId)>> {
        if store.get_group(group_id)?.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("group not found: {group_id}"),
            ));
        }

        let _io = lock(&self.io_lock);
        self.ensure_loaded_locked()?;
        let mut guard = lock(&self.state);
        let data = guard
            .as_mut()
            .ok_or_else(|| io::Error::other("missing state"))?;

        let mut stopped = Vec::new();
        let mut keep_turns = Vec::with_capacity(data.turns.len());
        for turn in std::mem::take(&mut data.turns) {
            let matches_group = turn.group_id == group_id;
            let matches_thread = thread_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_none_or(|tid| turn.thread_id == tid);
            let matches_bot = bot_id.is_none_or(|bid| &turn.bot_id == bid);
            if matches_group && matches_thread && matches_bot {
                if turn.session_id != PENDING_DISPATCH_SESSION_ID {
                    stopped.push((turn.bot_id, turn.session_id));
                }
            } else {
                keep_turns.push(turn);
            }
        }
        data.turns = keep_turns;

        for msg in &mut data.messages {
            let matches_thread = thread_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_none_or(|tid| msg.thread_id == tid);
            let matches_bot = bot_id.is_none_or(|bid| msg.sender_id == bid.as_str());
            if msg.group_id == group_id && matches_thread && matches_bot && msg.in_progress {
                msg.in_progress = false;
                if msg.body.trim().is_empty() {
                    "[stopped]".clone_into(&mut msg.body);
                }
            }
        }
        data.messages.retain(|m| {
            !(m.group_id == group_id
                && m.body == "[stopped]"
                && !m.in_progress
                && m.sender_id.is_empty())
        });

        self.persist_locked(data)?;
        Ok(stopped)
    }

    /// Clears the active (or explicit) group thread by cancelling any active turns on it,
    /// resetting bot-to-bot hop counters, and opening a fresh empty thread. Returns the
    /// cleared thread ID (if one existed) so the caller can recycle bound member sessions,
    /// together with the fresh [`BotGroupRoomView`].
    pub(crate) fn clear_group_thread(
        &self,
        store: &BotStore,
        group_id: &str,
        thread_id: Option<&str>,
        now_ms: u64,
    ) -> io::Result<(Option<String>, BotGroupRoomView)> {
        let group = store.get_group(group_id)?.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("group not found: {group_id}"),
            )
        })?;
        let (cleared_tid, fresh_tid) = {
            let _io = lock(&self.io_lock);
            self.ensure_loaded_locked()?;
            let mut guard = lock(&self.state);
            let data = guard
                .as_mut()
                .ok_or_else(|| io::Error::other("missing state"))?;

            let target_tid = thread_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .or_else(|| {
                    data.threads
                        .iter()
                        .filter(|t| t.group_id == group.id)
                        .max_by_key(|t| t.updated_at_ms)
                        .map(|t| t.thread_id.clone())
                });

            if let Some(ref tid) = target_tid {
                data.turns
                    .retain(|t| !(t.group_id == group.id && &t.thread_id == tid));
                for msg in &mut data.messages {
                    if msg.group_id == group.id && &msg.thread_id == tid && msg.in_progress {
                        msg.in_progress = false;
                        if msg.body.trim().is_empty() {
                            "[stopped]".clone_into(&mut msg.body);
                        }
                    }
                }
                data.bot_hops.remove(&(group.id.clone(), tid.clone()));
            }

            let seq = MSG_SEQ.fetch_add(1, Ordering::Relaxed);
            let fresh = BotGroupThread {
                thread_id: format!("thr-{now_ms}-{seq}"),
                group_id: group.id.clone(),
                title: "New thread".to_owned(),
                created_at_ms: now_ms,
                updated_at_ms: now_ms.saturating_add(1),
            };
            let fresh_id = fresh.thread_id.clone();
            data.threads.push(fresh);
            self.persist_locked(data)?;
            (target_tid, fresh_id)
        };
        let room = self.read_group_room(store, group_id, Some(&fresh_tid), None, None)?;
        Ok((cleared_tid, room))
    }

    /// Rebinds active group turns when a bot session hands off to a new session on account switch.
    pub(crate) fn rebind_session(&self, old: SessionId, new: SessionId) {
        let _io = lock(&self.io_lock);
        if self.ensure_loaded_locked().is_err() {
            return;
        }
        let mut guard = lock(&self.state);
        if let Some(data) = guard.as_mut() {
            let mut changed = false;
            for turn in &mut data.turns {
                if turn.session_id == old {
                    turn.session_id = new;
                    changed = true;
                }
            }
            if changed {
                self.persist_locked(data).ok();
            }
        }
    }

    /// Reconciles persisted active group turns and `in_progress` placeholders against live
    /// daemon sessions on boot so dead sessions never leave `active_run: true` stuck (CORE-19).
    #[cfg(test)]
    pub(crate) fn reconcile_live_sessions(&self, is_live: impl Fn(SessionId) -> bool) -> usize {
        self.reconcile_active_turns(|sid, _seq| is_live(sid), |_, _, _| None, 0)
    }

    /// Reconciles persisted active group turns against live active/queued runtime turns on boot
    /// (`D-08`). If a turn completed while `krilld` was restarting (session is live but no longer
    /// active/queued), `extract_missed_reply` recovers and finalizes its reply in place; otherwise
    /// orphaned `in_progress` placeholders are pruned cleanly so `active_run` never wedges.
    pub(crate) fn reconcile_active_turns(
        &self,
        is_turn_active: impl Fn(SessionId, Option<u64>) -> bool,
        extract_missed_reply: impl Fn(&BotId, SessionId, Option<u64>) -> Option<String>,
        now_ms: u64,
    ) -> usize {
        // Snapshot candidate turns first so `extract_missed_reply` never runs under `io_lock`.
        let candidates: Vec<ActiveGroupTurn> = {
            let _io = lock(&self.io_lock);
            if self.ensure_loaded_locked().is_err() {
                return 0;
            }
            let guard = lock(&self.state);
            let Some(data) = guard.as_ref() else {
                return 0;
            };
            data.turns
                .iter()
                .filter(|t| {
                    t.session_id == PENDING_DISPATCH_SESSION_ID
                        || !is_turn_active(t.session_id, t.turn_seq)
                })
                .cloned()
                .collect()
        };

        let mut recovered_replies: BTreeMap<String, String> = BTreeMap::new();
        for turn in &candidates {
            if turn.session_id != PENDING_DISPATCH_SESSION_ID
                && let Some(reply) =
                    extract_missed_reply(&turn.bot_id, turn.session_id, turn.turn_seq)
            {
                let trimmed = reply.trim();
                if !trimmed.is_empty() {
                    recovered_replies
                        .insert(turn.placeholder_message_id.clone(), trimmed.to_owned());
                }
            }
        }

        let _io = lock(&self.io_lock);
        if self.ensure_loaded_locked().is_err() {
            return 0;
        }
        let mut guard = lock(&self.state);
        let Some(data) = guard.as_mut() else {
            return 0;
        };
        let mut removed_placeholders = Vec::new();
        let before_turns = data.turns.len();
        data.turns.retain(|t| {
            if t.session_id != PENDING_DISPATCH_SESSION_ID
                && is_turn_active(t.session_id, t.turn_seq)
            {
                true
            } else {
                removed_placeholders.push(t.placeholder_message_id.clone());
                false
            }
        });
        let pruned_turns = before_turns.saturating_sub(data.turns.len());
        let active_placeholders: std::collections::HashSet<&str> = data
            .turns
            .iter()
            .map(|t| t.placeholder_message_id.as_str())
            .collect();
        let mut changed = pruned_turns > 0;

        // Fill recovered replies into their placeholders before pruning orphaned empties.
        for msg in &mut data.messages {
            if let Some(reply) = recovered_replies.get(&msg.message_id) {
                reply.clone_into(&mut msg.body);
                msg.in_progress = false;
                if now_ms > 0 {
                    msg.created_at_ms = now_ms;
                }
                changed = true;
            }
        }

        let before_msgs = data.messages.len();
        data.messages.retain(|m| {
            let orphaned = removed_placeholders.contains(&m.message_id)
                || (m.in_progress && !active_placeholders.contains(m.message_id.as_str()));
            !(orphaned && m.in_progress && m.body.trim().is_empty())
        });
        if data.messages.len() != before_msgs {
            changed = true;
        }
        for msg in &mut data.messages {
            let orphaned = removed_placeholders.contains(&msg.message_id)
                || (msg.in_progress && !active_placeholders.contains(msg.message_id.as_str()));
            if orphaned && msg.in_progress {
                msg.in_progress = false;
                changed = true;
            }
        }
        if changed {
            self.persist_locked(data).ok();
        }
        pruned_turns
    }

    pub(crate) fn on_session_removed(&self, session_id: SessionId) {
        if session_id == PENDING_DISPATCH_SESSION_ID {
            return;
        }
        let _io = lock(&self.io_lock);
        if self.ensure_loaded_locked().is_err() {
            return;
        }
        let mut guard = lock(&self.state);
        if let Some(data) = guard.as_mut() {
            let mut removed_placeholders = Vec::new();
            data.turns.retain(|t| {
                if t.session_id == session_id {
                    removed_placeholders.push(t.placeholder_message_id.clone());
                    false
                } else {
                    true
                }
            });
            if !removed_placeholders.is_empty() {
                data.messages.retain(|m| {
                    !(removed_placeholders.contains(&m.message_id)
                        && m.in_progress
                        && m.body.trim().is_empty())
                });
                for msg in &mut data.messages {
                    if removed_placeholders.contains(&msg.message_id) && msg.in_progress {
                        msg.in_progress = false;
                    }
                }
                self.persist_locked(data).ok();
            }
        }
    }

    /// Cleans up active turns, placeholders, audiences, and pruned 0-member groups when a bot is deleted.
    pub(crate) fn on_bot_deleted(&self, bot_id: &BotId, removed_group_ids: &[String]) {
        let _io = lock(&self.io_lock);
        if self.ensure_loaded_locked().is_err() {
            return;
        }
        let mut guard = lock(&self.state);
        if let Some(data) = guard.as_mut() {
            let mut changed = false;
            let mut removed_placeholders = Vec::new();
            data.turns.retain(|t| {
                let drop_turn =
                    &t.bot_id == bot_id || removed_group_ids.iter().any(|gid| gid == &t.group_id);
                if drop_turn {
                    removed_placeholders.push(t.placeholder_message_id.clone());
                    changed = true;
                }
                !drop_turn
            });
            if !removed_placeholders.is_empty() {
                data.messages.retain(|m| {
                    !(removed_placeholders.contains(&m.message_id)
                        && m.in_progress
                        && m.body.trim().is_empty())
                });
                for msg in &mut data.messages {
                    if removed_placeholders.contains(&msg.message_id) && msg.in_progress {
                        msg.in_progress = false;
                    }
                }
            }
            if !removed_group_ids.is_empty() {
                let prev_t = data.threads.len();
                let prev_m = data.messages.len();
                data.threads
                    .retain(|t| !removed_group_ids.iter().any(|gid| gid == &t.group_id));
                data.messages
                    .retain(|m| !removed_group_ids.iter().any(|gid| gid == &m.group_id));
                for gid in removed_group_ids {
                    if data.audiences.remove(gid).is_some() {
                        changed = true;
                    }
                    data.bot_hops.retain(|(g, _), _| g != gid);
                }
                if data.threads.len() != prev_t || data.messages.len() != prev_m {
                    changed = true;
                }
            }
            for audience in data.audiences.values_mut() {
                if matches!(audience, BotGroupReplyAudience::Bot { bot_id: b } if b == bot_id) {
                    *audience = BotGroupReplyAudience::Mentions;
                    changed = true;
                }
            }
            if changed {
                self.persist_locked(data).ok();
            }
        }
    }

    fn ensure_loaded_locked(&self) -> io::Result<()> {
        if lock(&self.state).is_some() {
            return Ok(());
        }
        ensure_no_symlink_path(&self.bots_root)?;
        let threads: Vec<BotGroupThread> = self.read_json_or_default(THREADS_FILE)?;
        let messages: Vec<BotGroupMessage> = self.read_json_or_default(MESSAGES_FILE)?;
        let turns: Vec<ActiveGroupTurn> = self.read_json_or_default(TURNS_FILE)?;
        let audiences: BTreeMap<String, BotGroupReplyAudience> =
            self.read_json_or_default(META_FILE)?;
        *lock(&self.state) = Some(GroupRuntimeData {
            threads,
            messages,
            turns,
            audiences,
            bot_hops: BTreeMap::new(),
        });
        Ok(())
    }

    fn persist_locked(&self, data: &mut GroupRuntimeData) -> io::Result<()> {
        prune_global_messages(&mut data.messages);
        ensure_no_symlink_path(&self.bots_root)?;
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.bots_root)?;
        self.write_json(THREADS_FILE, &data.threads)?;
        self.write_json(MESSAGES_FILE, &data.messages)?;
        self.write_json(TURNS_FILE, &data.turns)?;
        self.write_json(META_FILE, &data.audiences)?;
        self.revision.fetch_add(1, Ordering::Release);
        Ok(())
    }

    fn read_json_or_default<T: Default + for<'de> Deserialize<'de>>(
        &self,
        filename: &str,
    ) -> io::Result<T> {
        let path = self.bots_root.join(filename);
        ensure_no_symlink_path(&path)?;
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(T::default()),
            Err(err) => return Err(err),
        };
        // D-17: Quarantine oversized or corrupt group JSON files instead of permanently bricking
        // every group RPC across all groups.
        let corrupt_reason = if bytes.len() > MAX_GROUP_JSON_BYTES {
            Some("oversized")
        } else {
            match serde_json::from_slice::<T>(&bytes) {
                Ok(parsed) => return Ok(parsed),
                Err(_) => Some("corrupt_json"),
            }
        };
        if let Some(reason) = corrupt_reason {
            let seq = MSG_SEQ.fetch_add(1, Ordering::Relaxed);
            let quarantine = self
                .bots_root
                .join(format!("{filename}.{reason}.{seq}.bak"));
            if let Err(rename_err) = fs::rename(&path, &quarantine) {
                tracing::warn!(
                    file = filename,
                    bytes = bytes.len(),
                    reason,
                    error = %rename_err,
                    "failed to quarantine unreadable group metadata file; failing closed"
                );
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("unreadable group metadata file {filename} ({reason}): {rename_err}"),
                ));
            }
            tracing::warn!(
                file = filename,
                bytes = bytes.len(),
                reason,
                "quarantined unreadable group metadata file; starting fresh"
            );
        }
        Ok(T::default())
    }

    fn write_json<T: Serialize + ?Sized>(&self, filename: &str, value: &T) -> io::Result<()> {
        let path = self.bots_root.join(filename);
        ensure_no_symlink_path(&path)?;
        let mut bytes = serde_json::to_vec_pretty(value)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        bytes.push(b'\n');
        write_atomic_0600(&path, &bytes)
    }
}

fn effective_audience(
    saved: Option<&BotGroupReplyAudience>,
    member_ids: &[BotId],
) -> BotGroupReplyAudience {
    match saved {
        Some(BotGroupReplyAudience::Bot { bot_id }) if member_ids.contains(bot_id) => {
            BotGroupReplyAudience::Bot {
                bot_id: bot_id.clone(),
            }
        }
        Some(BotGroupReplyAudience::All) => BotGroupReplyAudience::All,
        _ => BotGroupReplyAudience::Mentions,
    }
}

fn extract_mentions(text: &str, members: &[BotConfig]) -> Vec<BotId> {
    let refs: Vec<(&BotId, &str, &str)> = members
        .iter()
        .map(|b| (&b.id, b.slug.as_str(), b.name.as_str()))
        .collect();
    krill_proto::bots::extract_group_mention_ids(text, &refs)
}

fn prune_thread_messages(messages: &mut Vec<BotGroupMessage>, group_id: &str, thread_id: &str) {
    let count = messages
        .iter()
        .filter(|m| m.group_id == group_id && m.thread_id == thread_id)
        .count();
    if count > MAX_MESSAGES_PER_THREAD {
        let mut to_drop = count.saturating_sub(MAX_MESSAGES_PER_THREAD);
        messages.retain(|m| {
            if to_drop > 0 && m.group_id == group_id && m.thread_id == thread_id && !m.in_progress {
                to_drop -= 1;
                false
            } else {
                true
            }
        });
    }
    prune_global_messages(messages);
}

/// Enforces a global count and serialized byte cap across `group-messages.json` so multi-thread
/// history can never exceed `MAX_GROUP_JSON_BYTES` (8 MiB) and brick group loading (`D-17`).
fn prune_global_messages(messages: &mut Vec<BotGroupMessage>) {
    if messages.len() > MAX_TOTAL_GROUP_MESSAGES {
        let mut to_drop = messages.len().saturating_sub(MAX_TOTAL_GROUP_MESSAGES);
        messages.retain(|m| {
            if to_drop > 0 && !m.in_progress {
                to_drop -= 1;
                false
            } else {
                true
            }
        });
    }
    let estimated_bytes = |msgs: &[BotGroupMessage]| -> usize {
        msgs.iter()
            .map(|m| {
                m.body
                    .len()
                    .saturating_add(m.sender_name.len())
                    .saturating_add(m.sender_id.len())
                    .saturating_add(m.group_id.len())
                    .saturating_add(m.thread_id.len())
                    .saturating_add(m.message_id.len())
                    .saturating_add(256)
            })
            .sum()
    };
    // Trim oldest completed messages if estimated serialized size approaches the 6 MiB budget.
    if estimated_bytes(messages) > MAX_GROUP_MESSAGES_SERIALIZED_BYTES {
        let mut current = estimated_bytes(messages);
        messages.retain(|m| {
            if current > MAX_GROUP_MESSAGES_SERIALIZED_BYTES && !m.in_progress {
                let weight = m
                    .body
                    .len()
                    .saturating_add(m.sender_name.len())
                    .saturating_add(m.sender_id.len())
                    .saturating_add(m.group_id.len())
                    .saturating_add(m.thread_id.len())
                    .saturating_add(m.message_id.len())
                    .saturating_add(256);
                current = current.saturating_sub(weight);
                false
            } else {
                true
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use krill_proto::bots::CreateBotParams;
    use std::path::PathBuf;

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "krilld-bot-groups-{label}-{}-{n}",
            std::process::id()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn group_threads_mentions_turn_completion_and_stop() {
        let root = temp_dir("flow");
        let store = BotStore::new(root.clone());
        let groups = GroupCoordinator::new(root.clone());

        let alice = store
            .create_bot(
                CreateBotParams {
                    name: "Alice Bot".to_owned(),
                    agent_id: "claude".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap();
        let bob = store
            .create_bot(
                CreateBotParams {
                    name: "Bob Bot".to_owned(),
                    agent_id: "codex".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_100,
            )
            .unwrap();

        let grp = store
            .create_group(
                "Triage Room",
                vec![alice.id.clone(), bob.id.clone()],
                "Joint triage".to_owned(),
                1_200,
            )
            .unwrap();

        let thr = groups
            .new_thread(&store, &grp.id, Some("Release v2"), 1_300)
            .unwrap();

        let plan_mention = groups
            .prepare_message_dispatch(
                &store,
                &grp.id,
                Some(&thr.thread_id),
                "owner",
                "@alice-bot please check CI",
                Some(BotGroupReplyMode::Mentions),
                1_400,
            )
            .unwrap();
        assert_eq!(plan_mention.target_bots.len(), 1);
        assert_eq!(plan_mention.target_bots.first().unwrap().id, alice.id);

        groups
            .record_turn_started(&grp.id, &thr.thread_id, &alice, SessionId(77), 1_450)
            .unwrap();
        let view_active = groups
            .read_group(&store, &grp.id, Some(&thr.thread_id), None)
            .unwrap();
        assert!(view_active.active_run);

        let reply = groups
            .on_bot_turn_finished(&alice.id, SessionId(77), "CI is green!", 1_500)
            .unwrap()
            .unwrap();
        assert_eq!(reply.body, "CI is green!");
        assert!(!reply.in_progress);

        let view_done = groups
            .read_group(&store, &grp.id, Some(&thr.thread_id), None)
            .unwrap();
        assert!(!view_done.active_run);
        assert_eq!(view_done.messages.len(), 2);

        // `All` dispatches both bots, `stop_group` cancels both active turns cleanly.
        let plan_all = groups
            .prepare_message_dispatch(
                &store,
                &grp.id,
                Some(&thr.thread_id),
                "owner",
                "Everyone check this",
                Some(BotGroupReplyMode::All),
                1_600,
            )
            .unwrap();
        assert_eq!(plan_all.target_bots.len(), 2);
        groups
            .record_turn_started(&grp.id, &thr.thread_id, &alice, SessionId(78), 1_610)
            .unwrap();
        groups
            .record_turn_started(&grp.id, &thr.thread_id, &bob, SessionId(79), 1_620)
            .unwrap();
        let stopped = groups
            .stop_group(&store, &grp.id, Some(&thr.thread_id))
            .unwrap();
        assert_eq!(stopped.len(), 2);
        let view_stopped = groups
            .read_group(&store, &grp.id, Some(&thr.thread_id), None)
            .unwrap();
        assert!(!view_stopped.active_run);

        // Reorder + update + delete group.
        let grp2 = store
            .create_group("Ops Room", vec![bob.id.clone()], String::new(), 1_700)
            .unwrap();
        let reordered =
            GroupCoordinator::reorder_groups(&store, &[grp2.id.clone(), grp.id.clone()]).unwrap();
        assert_eq!(reordered.first().unwrap().id, grp2.id);

        groups.delete_group(&store, &grp.id).unwrap();
        assert!(store.get_group(&grp.id).unwrap().is_none());

        // V2 room pagination, reply audience persistence & pruning, @everyone, and per-member stop.
        let grp3 = store
            .create_group(
                "Incident Room",
                vec![alice.id.clone(), bob.id.clone()],
                String::new(),
                2_000,
            )
            .unwrap();
        let saved = groups
            .set_reply_audience(
                &store,
                &grp3.id,
                BotGroupReplyAudience::Bot {
                    bot_id: bob.id.clone(),
                },
            )
            .unwrap();
        assert_eq!(
            saved,
            BotGroupReplyAudience::Bot {
                bot_id: bob.id.clone()
            }
        );

        let plan_default = groups
            .prepare_message_dispatch_with_audience(
                &store,
                &grp3.id,
                None,
                "owner",
                "first message",
                saved.clone(),
                2_100,
            )
            .unwrap();
        assert_eq!(plan_default.target_bots.len(), 1);
        assert_eq!(plan_default.target_bots[0].id, bob.id);

        let plan_everyone = groups
            .prepare_message_dispatch_with_audience(
                &store,
                &grp3.id,
                Some(&plan_default.thread.thread_id),
                "owner",
                "@everyone status?",
                BotGroupReplyAudience::Mentions,
                2_200,
            )
            .unwrap();
        assert_eq!(plan_everyone.target_bots.len(), 2);

        groups
            .record_turn_started(
                &grp3.id,
                &plan_default.thread.thread_id,
                &alice,
                SessionId(91),
                2_210,
            )
            .unwrap();
        groups
            .record_turn_started(
                &grp3.id,
                &plan_default.thread.thread_id,
                &bob,
                SessionId(92),
                2_220,
            )
            .unwrap();
        let stopped_one = groups
            .stop_group_member(
                &store,
                &grp3.id,
                Some(&plan_default.thread.thread_id),
                Some(&alice.id),
            )
            .unwrap();
        assert_eq!(stopped_one, vec![(alice.id.clone(), SessionId(91))]);
        let room_mid = groups
            .read_group_room(&store, &grp3.id, None, None, Some(1))
            .unwrap();
        assert!(room_mid.has_earlier);
        assert_eq!(room_mid.messages.len(), 1);
        assert_eq!(room_mid.active_turns.len(), 1);
        assert_eq!(room_mid.active_turns[0].bot_id, bob.id);

        let updated = GroupCoordinator::update_group(
            &store,
            &grp3.id,
            None,
            None,
            Some(vec![alice.id.clone()]),
            2_300,
        )
        .unwrap();
        assert_eq!(updated.bot_ids, vec![alice.id.clone()]);

        // D-07(a): on_session_removed only cleans placeholders for that exact session_id.
        groups
            .record_turn_started_seq(
                &grp3.id,
                &plan_default.thread.thread_id,
                &alice,
                SessionId(201),
                Some(1),
                2_400,
            )
            .unwrap();
        groups
            .record_turn_started_seq(
                &grp3.id,
                &plan_default.thread.thread_id,
                &bob,
                SessionId(202),
                Some(1),
                2_410,
            )
            .unwrap();
        groups.on_session_removed(SessionId(201));
        let room_after_remove = groups
            .read_group_room(
                &store,
                &grp3.id,
                Some(&plan_default.thread.thread_id),
                None,
                Some(50),
            )
            .unwrap();
        assert_eq!(room_after_remove.active_turns.len(), 1);
        assert_eq!(room_after_remove.active_turns[0].bot_id, bob.id);
        assert!(
            room_after_remove
                .messages
                .iter()
                .any(|m| m.sender_id == bob.id.as_str() && m.in_progress),
            "bob's in_progress placeholder must remain untouched when alice's session is removed"
        );

        // S-01: turn_seq mismatch must NOT consume bob's active group placeholder.
        let wrong_seq = groups
            .on_bot_turn_finished_seq(
                &bob.id,
                SessionId(202),
                Some(999),
                "Private reply leak",
                2_420,
            )
            .unwrap();
        assert!(wrong_seq.is_none());
        let right_seq = groups
            .on_bot_turn_finished_seq(&bob.id, SessionId(202), Some(1), "Real group reply", 2_430)
            .unwrap()
            .unwrap();
        assert_eq!(right_seq.body, "Real group reply");

        // D-07(d): All reply mode excludes the sending bot itself.
        let grp_both = store
            .create_group(
                "Both",
                vec![alice.id.clone(), bob.id.clone()],
                String::new(),
                2_500,
            )
            .unwrap();
        let self_plan = groups
            .prepare_message_dispatch(
                &store,
                &grp_both.id,
                None,
                alice.id.as_str(),
                "Broadcast from alice",
                Some(BotGroupReplyMode::All),
                2_510,
            )
            .unwrap();
        assert_eq!(self_plan.target_bots.len(), 1);
        assert_eq!(self_plan.target_bots[0].id, bob.id);

        // D-07(c): replacing an active turn from a DIFFERENT session removes the old empty placeholder.
        groups
            .record_turn_started_seq(
                &grp_both.id,
                &self_plan.thread.thread_id,
                &bob,
                SessionId(300),
                Some(1),
                2_515,
            )
            .unwrap();
        groups
            .record_turn_started_seq(
                &grp_both.id,
                &self_plan.thread.thread_id,
                &bob,
                SessionId(301),
                Some(1),
                2_520,
            )
            .unwrap();
        let room_after_session_replace = groups
            .read_group_room(
                &store,
                &grp_both.id,
                Some(&self_plan.thread.thread_id),
                None,
                Some(50),
            )
            .unwrap();
        assert_eq!(
            room_after_session_replace
                .messages
                .iter()
                .filter(|m| m.in_progress)
                .count(),
            1
        );

        // MB-03: queuing a second distinct `turn_seq` on the SAME session preserves BOTH
        // placeholders and delivers BOTH replies cleanly without dropping turn 1.
        groups
            .record_turn_started_seq(
                &grp_both.id,
                &self_plan.thread.thread_id,
                &bob,
                SessionId(301),
                Some(2),
                2_530,
            )
            .unwrap();
        let room_queued = groups
            .read_group_room(
                &store,
                &grp_both.id,
                Some(&self_plan.thread.thread_id),
                None,
                Some(50),
            )
            .unwrap();
        let in_prog_count = room_queued
            .messages
            .iter()
            .filter(|m| m.in_progress)
            .count();
        assert_eq!(in_prog_count, 2);

        let reply1 = groups
            .on_bot_turn_finished_seq(&bob.id, SessionId(301), Some(1), "First burst reply", 2_535)
            .unwrap()
            .unwrap();
        assert_eq!(reply1.body, "First burst reply");
        assert!(!reply1.in_progress);

        // D-07(b): empty reply cleans remaining active turn and placeholder.
        groups
            .on_bot_turn_finished_seq(&bob.id, SessionId(301), Some(2), "", 2_540)
            .unwrap();
        let view_clean = groups
            .read_group(
                &store,
                &grp_both.id,
                Some(&self_plan.thread.thread_id),
                Some(50),
            )
            .unwrap();
        assert!(!view_clean.active_run);
        assert!(
            view_clean
                .messages
                .iter()
                .any(|m| m.body == "First burst reply" && !m.in_progress)
        );
        groups.prune_audience_for_updated_group(&updated);
        let summaries = groups.list_group_summaries(&store).unwrap();
        let summary3 = summaries.iter().find(|s| s.group.id == grp3.id).unwrap();
        assert_eq!(summary3.reply_audience, BotGroupReplyAudience::Mentions);

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn r4d_02_untracked_completion_cannot_hijack_seq_tagged_group_turn() {
        let root = temp_dir("r4d-02");
        let store = BotStore::new(root.clone());
        let groups = GroupCoordinator::new(root.clone());

        let alice = store
            .create_bot(
                CreateBotParams {
                    name: "Alice Bot".to_owned(),
                    agent_id: "claude".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap();
        let grp = store
            .create_group("Burst Room", vec![alice.id.clone()], String::new(), 1_000)
            .unwrap();
        let plan = groups
            .prepare_message_dispatch(
                &store,
                &grp.id,
                None,
                "owner",
                "Check burst turn",
                Some(BotGroupReplyMode::All),
                1_010,
            )
            .unwrap();

        // Register a queued seq-tagged group turn (`turn_seq = Some(2)`).
        groups
            .record_turn_started_seq(
                &grp.id,
                &plan.thread.thread_id,
                &alice,
                SessionId(401),
                Some(2),
                1_020,
            )
            .unwrap();

        // An untracked (`None`) completion — non-empty OR empty — must NOT hijack or delete
        // the `Some(2)` placeholder.
        assert!(
            groups
                .on_bot_turn_finished_seq(
                    &alice.id,
                    SessionId(401),
                    None,
                    "Spurious untracked output",
                    1_030,
                )
                .unwrap()
                .is_none()
        );
        assert!(
            groups
                .on_bot_turn_finished_seq(&alice.id, SessionId(401), None, "", 1_035)
                .unwrap()
                .is_none()
        );

        let room_mid = groups
            .read_group_room(
                &store,
                &grp.id,
                Some(&plan.thread.thread_id),
                None,
                Some(50),
            )
            .unwrap();
        assert_eq!(room_mid.active_turns.len(), 1);
        assert!(
            room_mid
                .messages
                .iter()
                .any(|m| m.sender_id == alice.id.as_str() && m.in_progress),
            "R4D-02: queued Some(2) placeholder must remain in_progress after None completions"
        );
        assert!(
            room_mid
                .messages
                .iter()
                .all(|m| !m.body.contains("Spurious untracked output"))
        );

        // Real completion with `Some(2)` fills and completes the placeholder cleanly.
        let real = groups
            .on_bot_turn_finished_seq(
                &alice.id,
                SessionId(401),
                Some(2),
                "Real queued turn 2 reply",
                1_040,
            )
            .unwrap()
            .unwrap();
        assert_eq!(real.body, "Real queued turn 2 reply");
        assert!(!real.in_progress);
        let view_done = groups
            .read_group(&store, &grp.id, Some(&plan.thread.thread_id), Some(50))
            .unwrap();
        assert!(!view_done.active_run);

        // Legacy untracked turns (`t.turn_seq = None`) still complete cleanly for both `None`
        // and `Some(n)` completions.
        groups
            .record_turn_started(
                &grp.id,
                &plan.thread.thread_id,
                &alice,
                SessionId(402),
                1_050,
            )
            .unwrap();
        let legacy_none = groups
            .on_bot_turn_finished_seq(
                &alice.id,
                SessionId(402),
                None,
                "Legacy untracked reply",
                1_060,
            )
            .unwrap()
            .unwrap();
        assert_eq!(legacy_none.body, "Legacy untracked reply");
        assert!(!legacy_none.in_progress);

        groups
            .record_turn_started(
                &grp.id,
                &plan.thread.thread_id,
                &alice,
                SessionId(403),
                1_070,
            )
            .unwrap();
        let legacy_some = groups
            .on_bot_turn_finished_seq(
                &alice.id,
                SessionId(403),
                Some(7),
                "Legacy with seq reply",
                1_080,
            )
            .unwrap()
            .unwrap();
        assert_eq!(legacy_some.body, "Legacy with seq reply");
        assert!(!legacy_some.in_progress);

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn reconcile_live_sessions_prunes_dead_turns_and_placeholders_on_boot() {
        let root = std::env::temp_dir().join(format!("krill-core19-boot-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let store = BotStore::new(root.clone());
        let alice = store
            .create_bot(
                krill_proto::bots::CreateBotParams {
                    name: "Alice".to_owned(),
                    agent_id: "claude".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap();
        let grp = store
            .create_group("Ops", vec![alice.id.clone()], String::new(), 1_000)
            .unwrap();

        let g1 = GroupCoordinator::new(root.clone());
        let plan = g1
            .prepare_message_dispatch(&store, &grp.id, None, "owner", "Check status", None, 1_000)
            .unwrap();
        g1.record_turn_started_seq(
            &grp.id,
            &plan.thread.thread_id,
            &alice,
            SessionId(901),
            Some(1),
            1_010,
        )
        .unwrap();

        // Simulate daemon reboot: fresh GroupCoordinator loads persisted turns from disk.
        let g2 = GroupCoordinator::new(root.clone());
        let before = g2.read_group(&store, &grp.id, None, None).unwrap();
        assert!(before.active_run);

        let pruned = g2.reconcile_live_sessions(|sid| sid == SessionId(999));
        assert_eq!(pruned, 1);

        let after = g2.read_group(&store, &grp.id, None, None).unwrap();
        assert!(
            !after.active_run,
            "boot reconciliation must clear active_run for dead sessions"
        );
        assert!(
            after.messages.iter().all(|m| !m.in_progress),
            "boot reconciliation must remove empty in_progress placeholders"
        );

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn sender_bot_is_excluded_in_mentions_and_bot_modes() {
        let root = std::env::temp_dir().join(format!("krill-core20-self-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let store = BotStore::new(root.clone());
        let alice = store
            .create_bot(
                krill_proto::bots::CreateBotParams {
                    name: "Alice".to_owned(),
                    agent_id: "claude".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap();
        let bob = store
            .create_bot(
                krill_proto::bots::CreateBotParams {
                    name: "Bob".to_owned(),
                    agent_id: "claude".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_001,
            )
            .unwrap();
        let grp = store
            .create_group(
                "Team",
                vec![alice.id.clone(), bob.id.clone()],
                String::new(),
                1_000,
            )
            .unwrap();

        let groups = GroupCoordinator::new(root.clone());
        // Mentions mode with @everyone sent by Alice must NOT dispatch back to Alice.
        let plan_mentions = groups
            .prepare_message_dispatch_with_audience(
                &store,
                &grp.id,
                None,
                alice.id.as_str(),
                "@everyone hi",
                BotGroupReplyAudience::Mentions,
                1_010,
            )
            .unwrap();
        assert_eq!(
            plan_mentions
                .target_bots
                .iter()
                .map(|b| b.id.clone())
                .collect::<Vec<_>>(),
            vec![bob.id.clone()],
            "Mentions mode must exclude sender_bot_id"
        );

        // Bot mode targeting Alice sent by Alice must NOT dispatch back to Alice.
        let plan_bot = groups
            .prepare_message_dispatch_with_audience(
                &store,
                &grp.id,
                None,
                alice.id.as_str(),
                "ping",
                BotGroupReplyAudience::Bot {
                    bot_id: alice.id.clone(),
                },
                1_020,
            )
            .unwrap();
        assert!(
            plan_bot.target_bots.is_empty(),
            "Bot mode must exclude sender_bot_id"
        );

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn bot_to_bot_hops_cap_at_four_and_reset_on_owner_message_and_clear_thread_resets() {
        let root = std::env::temp_dir().join(format!("krill-groups-hops-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let store = BotStore::new(root.clone());
        let alice = store
            .create_bot(
                krill_proto::bots::CreateBotParams {
                    name: "Alice".to_owned(),
                    description: String::new(),
                    agent_id: "claude".to_owned(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap();
        let bob = store
            .create_bot(
                krill_proto::bots::CreateBotParams {
                    name: "Bob".to_owned(),
                    description: String::new(),
                    agent_id: "claude".to_owned(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_001,
            )
            .unwrap();

        let grp = store
            .create_group(
                "Ops",
                vec![alice.id.clone(), bob.id.clone()],
                String::new(),
                1_010,
            )
            .unwrap();
        let groups = GroupCoordinator::new(root.clone());

        // 4 consecutive bot-to-bot hops are allowed (`BOT-07`).
        for hop in 0..MAX_BOT_TO_BOT_HOPS {
            let (sender, target) = if hop % 2 == 0 {
                (alice.id.as_str(), "@bob")
            } else {
                (bob.id.as_str(), "@alice")
            };
            let plan = groups
                .prepare_message_dispatch_with_audience(
                    &store,
                    &grp.id,
                    None,
                    sender,
                    &format!("hop {hop} {target}"),
                    BotGroupReplyAudience::Mentions,
                    1_020 + u64::from(hop),
                )
                .unwrap();
            assert!(!plan.hop_limit_reached, "hop {hop} must not trip cap");
            assert_eq!(plan.target_bots.len(), 1);
        }

        // 5th consecutive bot-to-bot hop hits the cap and dispatches 0 turns.
        let capped = groups
            .prepare_message_dispatch_with_audience(
                &store,
                &grp.id,
                None,
                alice.id.as_str(),
                "hop 4 @bob",
                BotGroupReplyAudience::Mentions,
                1_030,
            )
            .unwrap();
        assert!(capped.hop_limit_reached, "5th bot hop must hit hop limit");
        assert!(capped.target_bots.is_empty());

        // An owner message resets the hop counter back to 0.
        let owner_plan = groups
            .prepare_message_dispatch_with_audience(
                &store,
                &grp.id,
                None,
                "owner",
                "@alice continue",
                BotGroupReplyAudience::Mentions,
                1_040,
            )
            .unwrap();
        assert!(!owner_plan.hop_limit_reached);
        assert_eq!(owner_plan.target_bots.len(), 1);

        let after_reset = groups
            .prepare_message_dispatch_with_audience(
                &store,
                &grp.id,
                None,
                alice.id.as_str(),
                "fresh hop @bob",
                BotGroupReplyAudience::Mentions,
                1_050,
            )
            .unwrap();
        assert!(!after_reset.hop_limit_reached);
        assert_eq!(after_reset.target_bots.len(), 1);

        // `clear_group_thread` (`BOT-05`) opens a fresh empty thread.
        let old_tid = owner_plan.thread.thread_id.clone();
        let (_, cleared) = groups
            .clear_group_thread(&store, &grp.id, Some(&old_tid), 1_060)
            .unwrap();
        assert!(cleared.messages.is_empty());
        assert_ne!(cleared.active_thread_id.as_deref(), Some(old_tid.as_str()));

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn corrupt_group_json_fails_closed_without_wiping_history() {
        let root = temp_dir("daemon19-corrupt");
        let store = BotStore::new(root.clone());
        let alice = store
            .create_bot(
                CreateBotParams {
                    name: "Alice".to_owned(),
                    agent_id: "claude".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap();
        let grp = store
            .create_group("Ops", vec![alice.id.clone()], String::new(), 1_000)
            .unwrap();

        let g1 = GroupCoordinator::new(root.clone());
        g1.prepare_message_dispatch(
            &store,
            &grp.id,
            None,
            "owner",
            "Important history",
            None,
            1_010,
        )
        .unwrap();

        // D-17: Corrupt group-messages.json on disk must be quarantined to a `.bak` copy
        // (preserving the original bytes without silent wiping) so group reads/writes recover
        // cleanly instead of permanently bricking every group RPC.
        let messages_path = root.join(MESSAGES_FILE);
        let original_threads = fs::read(root.join(THREADS_FILE)).unwrap();
        fs::write(&messages_path, b"{corrupt json").unwrap();

        let g2 = GroupCoordinator::new(root.clone());
        let view = g2
            .read_group(&store, &grp.id, None, None)
            .expect("D-17: corrupt group-messages.json must recover via quarantine backup");
        assert!(view.messages.is_empty());
        let backup = fs::read_dir(&root)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| {
                p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                    n.starts_with("group-messages.json.corrupt_json.")
                        && p.extension()
                            .is_some_and(|ext| ext.eq_ignore_ascii_case("bak"))
                })
            })
            .expect("corrupt file must be quarantined to .bak without wiping");
        assert_eq!(
            fs::read(&backup).unwrap(),
            b"{corrupt json",
            "quarantine backup must preserve exact corrupt bytes"
        );
        assert_eq!(fs::read(root.join(THREADS_FILE)).unwrap(), original_threads);
        g2.new_thread(&store, &grp.id, Some("Second"), 1_020)
            .expect("writes must succeed cleanly after quarantine");

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn prune_removed_members_cancels_turns_clears_placeholders_and_resets_audience() {
        let root = temp_dir("daemon19-prune-members");
        let store = BotStore::new(root.clone());
        let alice = store
            .create_bot(
                CreateBotParams {
                    name: "Alice".to_owned(),
                    agent_id: "claude".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap();
        let bob = store
            .create_bot(
                CreateBotParams {
                    name: "Bob".to_owned(),
                    agent_id: "codex".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_001,
            )
            .unwrap();

        let grp = store
            .create_group(
                "Triage",
                vec![alice.id.clone(), bob.id.clone()],
                String::new(),
                1_010,
            )
            .unwrap();
        let other_grp = store
            .create_group("Other", vec![bob.id.clone()], String::new(), 1_011)
            .unwrap();

        let groups = GroupCoordinator::new(root.clone());
        groups
            .set_reply_audience(
                &store,
                &grp.id,
                BotGroupReplyAudience::Bot {
                    bot_id: bob.id.clone(),
                },
            )
            .unwrap();

        let plan = groups
            .prepare_message_dispatch(&store, &grp.id, None, "owner", "Check CI", None, 1_020)
            .unwrap();
        let other_plan = groups
            .prepare_message_dispatch(
                &store,
                &other_grp.id,
                None,
                "owner",
                "Other work",
                Some(BotGroupReplyMode::All),
                1_021,
            )
            .unwrap();

        groups
            .record_turn_started_seq(
                &grp.id,
                &plan.thread.thread_id,
                &alice,
                SessionId(501),
                Some(1),
                1_030,
            )
            .unwrap();
        groups
            .record_turn_started_seq(
                &grp.id,
                &plan.thread.thread_id,
                &bob,
                SessionId(502),
                Some(1),
                1_031,
            )
            .unwrap();
        groups
            .record_turn_started_seq(
                &other_grp.id,
                &other_plan.thread.thread_id,
                &bob,
                SessionId(503),
                Some(1),
                1_032,
            )
            .unwrap();

        // Remove bob from `grp` only.
        let updated = GroupCoordinator::update_group(
            &store,
            &grp.id,
            None,
            None,
            Some(vec![alice.id.clone()]),
            1_040,
        )
        .unwrap();
        let cancelled = groups.prune_removed_members_for_updated_group(&updated);
        assert_eq!(cancelled, vec![(bob.id.clone(), SessionId(502))]);

        // Reload from disk to confirm persistence.
        let reloaded = GroupCoordinator::new(root.clone());
        let room = reloaded
            .read_group_room(
                &store,
                &grp.id,
                Some(&plan.thread.thread_id),
                None,
                Some(50),
            )
            .unwrap();
        assert_eq!(room.reply_audience, BotGroupReplyAudience::Mentions);
        assert_eq!(room.active_turns.len(), 1);
        assert_eq!(room.active_turns[0].bot_id, alice.id);
        assert!(
            room.messages
                .iter()
                .all(|m| !(m.sender_id == bob.id.as_str() && m.in_progress)),
            "removed member's in_progress placeholder must be cleaned up"
        );
        assert!(
            room.messages
                .iter()
                .any(|m| m.sender_id == alice.id.as_str() && m.in_progress),
            "remaining member's in_progress placeholder must stay intact"
        );

        // Bob's turn in `other_grp` must be untouched.
        let other_room = reloaded
            .read_group_room(
                &store,
                &other_grp.id,
                Some(&other_plan.thread.thread_id),
                None,
                Some(50),
            )
            .unwrap();
        assert_eq!(other_room.active_turns.len(), 1);
        assert_eq!(other_room.active_turns[0].session_id, SessionId(503));

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn d08_d09_d17_d18_group_pending_slot_recovery_cap_quarantine_and_mentions() {
        let root = temp_dir("d08-d09-d17-d18");
        let store = BotStore::new(root.clone());
        let groups = GroupCoordinator::new(root.clone());

        let alice = store
            .create_bot(
                CreateBotParams {
                    name: "개발봇".to_owned(),
                    agent_id: "claude".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap();
        let bob = store
            .create_bot(
                CreateBotParams {
                    name: "Bob Helper".to_owned(),
                    agent_id: "codex".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap();
        let grp = store
            .create_group(
                "Core Team",
                vec![alice.id.clone(), bob.id.clone()],
                String::new(),
                1_000,
            )
            .unwrap();

        // D-18: prompt_for_bot lists `Name (@slug)` instead of raw bot IDs.
        let plan = groups
            .prepare_message_dispatch(
                &store,
                &grp.id,
                None,
                "owner",
                "@개발봇아 확인해줘",
                Some(BotGroupReplyMode::Mentions),
                1_010,
            )
            .unwrap();
        assert_eq!(plan.target_bots.len(), 1);
        assert_eq!(plan.target_bots[0].id, alice.id);
        assert!(
            plan.prompt_for_bot
                .contains(&format!("개발봇 (@{})", alice.slug.as_str())),
            "prompt must format Name (@slug): {}",
            plan.prompt_for_bot
        );
        assert!(
            plan.prompt_for_bot
                .contains(&format!("Bob Helper (@{})", bob.slug.as_str())),
            "prompt must format peer Name (@slug): {}",
            plan.prompt_for_bot
        );

        // D-09: record_pending_dispatch reserves SessionId(0) placeholder and binds in place.
        groups
            .record_pending_dispatch(&grp.id, &plan.thread.thread_id, &alice, 1_015)
            .unwrap();
        let before_bind = groups
            .read_group_room(
                &store,
                &grp.id,
                Some(&plan.thread.thread_id),
                None,
                Some(20),
            )
            .unwrap();
        let placeholder_id = before_bind
            .messages
            .iter()
            .find(|m| m.sender_id == alice.id.as_str() && m.in_progress)
            .expect("pending placeholder")
            .message_id
            .clone();
        groups
            .record_turn_started_seq(
                &grp.id,
                &plan.thread.thread_id,
                &alice,
                SessionId(901),
                Some(1),
                1_020,
            )
            .unwrap();

        // D-18: on_bot_turn_finished_with_store populates mentions on bot replies.
        let completed = groups
            .on_bot_turn_finished_with_store(
                Some(&store),
                &alice.id,
                SessionId(901),
                Some(1),
                "확인 완료! @Bob Helper님도 봐주세요",
                1_030,
            )
            .unwrap()
            .expect("completed reply");
        assert_eq!(completed.message_id, placeholder_id);
        assert_eq!(completed.mentions, vec![bob.id.clone()]);

        // D-09: record_dispatch_failure converts pending SessionId(0) slot in place.
        groups
            .record_pending_dispatch(&grp.id, &plan.thread.thread_id, &bob, 1_040)
            .unwrap();
        groups
            .record_dispatch_failure(&grp.id, &plan.thread.thread_id, &bob, "cli missing", 1_045)
            .unwrap();
        let after_fail = groups
            .read_group_room(
                &store,
                &grp.id,
                Some(&plan.thread.thread_id),
                None,
                Some(20),
            )
            .unwrap();
        assert!(after_fail.active_turns.is_empty());
        assert!(
            after_fail
                .messages
                .iter()
                .any(|m| m.sender_id == bob.id.as_str()
                    && !m.in_progress
                    && m.body.contains("cli missing"))
        );

        // D-08: reconcile_active_turns recovers a reply for a turn that finished during restart.
        groups
            .record_turn_started_seq(
                &grp.id,
                &plan.thread.thread_id,
                &alice,
                SessionId(902),
                Some(2),
                1_050,
            )
            .unwrap();
        let pruned = groups.reconcile_active_turns(
            |_sid, _seq| false,
            |_bid, sid, _seq| (sid == SessionId(902)).then(|| "Recovered post-restart".to_owned()),
            1_060,
        );
        assert_eq!(pruned, 1);
        let after_recover = groups
            .read_group_room(
                &store,
                &grp.id,
                Some(&plan.thread.thread_id),
                None,
                Some(20),
            )
            .unwrap();
        assert!(after_recover.active_turns.is_empty());
        assert!(
            after_recover
                .messages
                .iter()
                .any(|m| m.body == "Recovered post-restart" && !m.in_progress)
        );

        // D-17: Corrupt group-messages.json is quarantined on reload instead of bricking group RPCs.
        fs::write(root.join(MESSAGES_FILE), b"{not valid json!!!").unwrap();
        let fresh_loader = GroupCoordinator::new(root.clone());
        let recovered_room = fresh_loader
            .read_group_room(&store, &grp.id, None, None, Some(20))
            .expect("corrupt messages file must quarantine and recover");
        assert!(recovered_room.messages.is_empty());
        let has_quarantine = fs::read_dir(&root)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().contains("corrupt_json"));
        assert!(has_quarantine, "corrupt file must be quarantined as .bak");

        // D-17: Global retention cap trims messages above MAX_TOTAL_GROUP_MESSAGES.
        let mut many: Vec<BotGroupMessage> = (0..MAX_TOTAL_GROUP_MESSAGES + 50)
            .map(|i| BotGroupMessage {
                message_id: format!("m-{i}"),
                group_id: grp.id.clone(),
                thread_id: format!("t-{}", i / 100),
                sender_id: "owner".to_owned(),
                sender_name: "owner".to_owned(),
                body: format!("msg {i}"),
                mentions: Vec::new(),
                created_at_ms: i as u64,
                in_progress: false,
            })
            .collect();
        prune_global_messages(&mut many);
        assert_eq!(many.len(), MAX_TOTAL_GROUP_MESSAGES);

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn pending_dispatch_cancelled_by_stop_clear_delete_or_member_removal_never_creates_ghost_turn()
    {
        let root = temp_dir("pending-cancel-race");
        let store = BotStore::new(root.clone());
        let mk_bot = |name: &str| {
            store
                .create_bot(
                    CreateBotParams {
                        name: name.to_owned(),
                        agent_id: "claude".to_owned(),
                        description: String::new(),
                        emoji: None,
                        avatar: None,
                        model: None,
                        effort: None,
                        permission_mode: None,
                        workspace: None,
                        template_id: None,
                        initial_soul: None,
                        can_orchestrate_bots: None,
                    },
                    1_000,
                )
                .unwrap()
        };
        let alice = mk_bot("Alice");
        let bob = mk_bot("Bob");
        let grp = store
            .create_group(
                "Cancel Race",
                vec![alice.id.clone(), bob.id.clone()],
                String::new(),
                1_000,
            )
            .unwrap();
        let groups = GroupCoordinator::new(root.clone());
        let plan = groups
            .prepare_message_dispatch(
                &store,
                &grp.id,
                None,
                "owner",
                "hello both",
                Some(BotGroupReplyMode::All),
                1_010,
            )
            .unwrap();

        // 1. StopGroup cancels Alice's pending slot -> mid-wake bind AND failure must both no-op.
        let pid_a = groups
            .record_pending_dispatch(&grp.id, &plan.thread.thread_id, &alice, 1_015)
            .unwrap();
        assert!(groups.is_pending_dispatch_active(&pid_a));
        groups
            .stop_group(&store, &grp.id, Some(&plan.thread.thread_id))
            .unwrap();
        assert!(!groups.is_pending_dispatch_active(&pid_a));
        assert!(
            !groups
                .record_turn_started_for_pending(
                    &grp.id,
                    &plan.thread.thread_id,
                    &alice,
                    &pid_a,
                    SessionId(401),
                    Some(1),
                    1_020,
                )
                .unwrap(),
            "cancelled pending slot must refuse late bind without creating a ghost ActiveGroupTurn"
        );
        assert!(
            groups
                .record_dispatch_failure_for_pending(
                    &grp.id,
                    &plan.thread.thread_id,
                    &alice,
                    &pid_a,
                    "late spawn error",
                    1_025,
                )
                .unwrap()
                .is_none(),
            "cancelled pending slot must not inject a ghost [dispatch failed] message"
        );
        let room = groups
            .read_group_room(
                &store,
                &grp.id,
                Some(&plan.thread.thread_id),
                None,
                Some(20),
            )
            .unwrap();
        assert!(room.active_turns.is_empty());
        assert!(
            !room
                .messages
                .iter()
                .any(|m| m.in_progress || m.body.contains("dispatch failed"))
        );

        // 2. Removing Bob from the group via UpdateGroup cancels Bob's pending slot cleanly.
        let pid_b = groups
            .record_pending_dispatch(&grp.id, &plan.thread.thread_id, &bob, 1_030)
            .unwrap();
        let updated_grp = GroupCoordinator::update_group(
            &store,
            &grp.id,
            None,
            None,
            Some(vec![alice.id.clone()]),
            1_035,
        )
        .unwrap();
        let _ = groups.prune_removed_members_for_updated_group(&updated_grp);
        assert!(!groups.is_pending_dispatch_active(&pid_b));
        assert!(
            !groups
                .record_turn_started_for_pending(
                    &grp.id,
                    &plan.thread.thread_id,
                    &bob,
                    &pid_b,
                    SessionId(402),
                    Some(1),
                    1_040,
                )
                .unwrap()
        );

        // 3. Uncancelled pending slot still binds in place and converts failures in place.
        let pid_ok = groups
            .record_pending_dispatch(&grp.id, &plan.thread.thread_id, &alice, 1_045)
            .unwrap();
        assert!(
            groups
                .record_turn_started_for_pending(
                    &grp.id,
                    &plan.thread.thread_id,
                    &alice,
                    &pid_ok,
                    SessionId(403),
                    Some(2),
                    1_050,
                )
                .unwrap()
        );
        let pid_fail = groups
            .record_pending_dispatch(&grp.id, &plan.thread.thread_id, &alice, 1_055)
            .unwrap();
        let fail_msg = groups
            .record_dispatch_failure_for_pending(
                &grp.id,
                &plan.thread.thread_id,
                &alice,
                &pid_fail,
                "missing binary",
                1_060,
            )
            .unwrap()
            .expect("active pending slot must convert failure in place");
        assert_eq!(fail_msg.message_id, pid_fail);
        assert!(fail_msg.body.contains("missing binary"));

        fs::remove_dir_all(&root).ok();
    }
}
