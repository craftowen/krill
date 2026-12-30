//! Carries a legacy PTY binding's native conversation into `bot-chats.db`.
//!
//! Bots that predate the structured engine keep their conversation only in the provider's own
//! transcript. The journal is what a provider switch hands off and what a structured chat shows,
//! so a binding promoted without its transcript would silently lose everything said before.

use krill_proto::SessionId;
use krill_proto::agent_history::{ChatItem, ChatItemKind};
use krill_proto::diag::redact_secrets;

use crate::bots::BotsManager;
use crate::bots::journal::{
    DEFAULT_CONTINUATION_MAX_ROWS, JournalItemInput, JournalItemKind, NATIVE_ITEM_KEY_PREFIX,
    ProviderHandle, ROLLOVER_BOUNDARY_PREFIX,
};
use crate::bots::structured::claude::{probe_claude_transcript, resolve_claude_config_dir};
use crate::bots::structured::handoff::{MAX_TOOL_OUTPUT_CHARS, truncate_middle_chars};
use crate::registry::Registry;

/// Most native rows copied into the journal, matching what one handoff can read back.
pub(crate) const MAX_NATIVE_ROWS: usize = DEFAULT_CONTINUATION_MAX_ROWS;

/// The conversation a session's launch record authoritatively names.
#[derive(Debug)]
pub(crate) enum NativeHistory {
    /// The launch record names no conversation (never started, cleared, or only guessed from cwd).
    Unbound,
    /// A conversation is named but its transcript cannot be read.
    Unreadable,
    Found {
        provider: String,
        /// Id the provider's structured engine resumes by; `None` for daemon-kept chat logs.
        resume_id: Option<String>,
        /// Chronological `(stable key, item)` tail of the transcript.
        rows: Vec<(String, ChatItem)>,
    },
}

/// Whether `item` is conversation content worth carrying over. Reasoning is never handed off, and
/// a finished PTY prompt must not reappear as an answerable card.
pub(crate) fn is_carried(item: &ChatItem) -> bool {
    matches!(
        item.kind,
        ChatItemKind::User
            | ChatItemKind::Assistant
            | ChatItemKind::ToolCall
            | ChatItemKind::ToolResult
    )
}

/// Both chat UIs translate this exact text, so changing it means changing their catalogs too.
pub(super) const UNREADABLE_LABEL: &str =
    "Earlier conversation could not be read and was not carried over";

/// Copies `session_id`'s native conversation into its journal row and records the native id for
/// `--resume`. Safe to repeat: rows are keyed by transcript position, and a journal that already
/// holds structured turns since the last boundary is left alone.
pub(super) fn import(mgr: &BotsManager, registry: &Registry, session_id: SessionId, now_ms: u64) {
    if let Err(err) = try_import(mgr, registry, session_id, now_ms) {
        tracing::warn!(
            session = session_id.0,
            kind = ?err.kind(),
            "failed to carry legacy bot conversation into the journal"
        );
    }
}

fn try_import(
    mgr: &BotsManager,
    registry: &Registry,
    session_id: SessionId,
    now_ms: u64,
) -> std::io::Result<()> {
    let journal = mgr.journal();
    let Some(rec) = journal.get_session(session_id)? else {
        return Ok(());
    };
    // An automatic rollover already moved this chat to a new context. The launch record still names
    // the old conversation, so importing now would resume what the rollover left behind.
    if rec
        .context_boundary_id
        .starts_with(ROLLOVER_BOUNDARY_PREFIX)
    {
        return Ok(());
    }
    if journal.has_structured_items_since(session_id, rec.context_boundary_seq)? {
        return Ok(());
    }
    let history = registry.native_bot_history(session_id);
    let missing = match &history {
        NativeHistory::Unreadable => true,
        NativeHistory::Unbound => mgr.runtime().has_last_prompt(session_id),
        NativeHistory::Found { rows, .. } => {
            rows.is_empty() && mgr.runtime().has_last_prompt(session_id)
        }
    };
    if missing {
        // Both chat UIs draw `harness_switch` rows as a labelled hairline, and handoff skips them.
        journal.append_item(
            session_id,
            &JournalItemInput {
                item_key: format!("divider:native-unreadable:{}", rec.context_boundary_seq),
                turn_id: String::new(),
                fence: rec.runtime_fence,
                kind: JournalItemKind::HarnessSwitch,
                text: UNREADABLE_LABEL.to_owned(),
                title: UNREADABLE_LABEL.to_owned(),
                tool_name: String::new(),
                tool_id: String::new(),
                file_path: String::new(),
                is_error: false,
                multi_select: false,
                options: Vec::new(),
                meta_json: String::new(),
            },
            now_ms,
        )?;
    }
    let NativeHistory::Found {
        provider,
        resume_id,
        rows,
    } = history
    else {
        return Ok(());
    };

    for (key, item) in &rows {
        let mut input = JournalItemInput::from_chat_item(
            format!("{NATIVE_ITEM_KEY_PREFIX}{key}"),
            "",
            rec.runtime_fence,
            item,
        );
        input.text = redact_secrets(&input.text);
        input.title = redact_secrets(&input.title);
        if matches!(item.kind, ChatItemKind::ToolCall | ChatItemKind::ToolResult) {
            // Handoff keeps no more than this, and bulky output would crowd out the conversation.
            input.text = truncate_middle_chars(&input.text, MAX_TOOL_OUTPUT_CHARS);
        }
        journal.append_item(session_id, &input, now_ms)?;
    }

    let canonical = krill_proto::agent::canonical_id;
    let same_provider = canonical(&rec.provider) == canonical(&provider);
    let resume_id = resume_id.filter(|id| {
        same_provider
            // Claude starts a blank conversation under the same id when the transcript is not in
            // the account it launches with, so that miss has to be caught here.
            && (canonical(&provider) != "claude"
                || resolve_claude_config_dir(rec.account_home.as_deref().map(std::path::Path::new))
                    .is_some_and(|dir| {
                        probe_claude_transcript(&dir, std::path::Path::new(&rec.cwd), id).is_some()
                    }))
    });
    if let Some(native_id) = resume_id {
        if !rec
            .provider_handles
            .iter()
            .any(|h| canonical(&h.provider) == canonical(&provider))
        {
            journal.upsert_provider_handle(
                session_id,
                ProviderHandle {
                    provider: rec.provider,
                    native_id,
                    leaf_uuid: None,
                    account_home: rec.account_home,
                    updated_at_ms: now_ms,
                },
                now_ms,
            )?;
        }
    } else if !rows.is_empty() && rec.provider_handoff.is_none() && rec.provider_handles.is_empty()
    {
        journal.require_context_handoff(session_id, &provider, now_ms)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
