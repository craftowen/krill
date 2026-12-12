//! Workspace Cleanup Policy contracts and pure evaluation logic (Orca parity).
//!
//! Mirrors Orca's `workspace-cleanup-policy.js`, `workspace-cleanup-run.js`, and
//! `workspace-cleanup-verdict-labels.js` so `krilld`, `krill` CLI, and `krill-app-core`
//! share one exact policy schema, verdict model, and safety evaluator.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::orchestration::{Dispatch, WorktreeStore, worktree_key};

/// Minimum allowed threshold in days for day-based cleanup rules (`unchanged`, `inactive`).
pub const WORKSPACE_CLEANUP_POLICY_MIN_DAYS: u32 = 1;
/// Maximum allowed threshold in days for day-based cleanup rules.
pub const WORKSPACE_CLEANUP_POLICY_MAX_DAYS: u32 = 3650;
/// Default `unchanged` rule threshold in days.
pub const WORKSPACE_CLEANUP_UNCHANGED_DEFAULT_DAYS: u32 = 1;
/// Default `inactive` rule threshold in days.
pub const WORKSPACE_CLEANUP_INACTIVE_DEFAULT_DAYS: u32 = 30;
/// Whether native workspace archiving is globally supported (Orca `WORKSPACE_ARCHIVE_SUPPORTED`).
pub const WORKSPACE_ARCHIVE_SUPPORTED: bool = false;
/// Maximum number of cleanup runs retained in persisted history reports.
pub const WORKSPACE_CLEANUP_REPORT_RUN_LIMIT: usize = 20;
/// Maximum number of per-workspace rows retained in a single cleanup report.
pub const WORKSPACE_CLEANUP_REPORT_ROW_LIMIT: usize = 200;
/// Maximum number of sample ignored file paths attached to a verdict row.
pub const WORKSPACE_CLEANUP_ROW_IGNORED_FILE_LIMIT: usize = 3;

/// Canonical rule keys in evaluation order.
pub const WORKSPACE_CLEANUP_RULE_KEYS: [&str; 5] = [
    "merged",
    "unchanged",
    "inactive",
    "automation_runs",
    "orchestration_workers",
];

/// Local file protection policy.
///
/// - `Uncommitted`: keeps uncommitted changes, untracked files, and unpushed commits.
/// - `AnyLocalFiles`: also keeps Git-ignored local files such as `.env`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CleanupKeepWhen {
    #[serde(rename = "uncommitted")]
    Uncommitted,
    #[default]
    #[serde(rename = "any-local-files", alias = "any_local_files")]
    AnyLocalFiles,
}

impl CleanupKeepWhen {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Uncommitted => "uncommitted",
            Self::AnyLocalFiles => "any-local-files",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "uncommitted" => Ok(Self::Uncommitted),
            "any-local-files" | "any_local_files" => Ok(Self::AnyLocalFiles),
            other => Err(format!(
                "invalid keep_when {other:?}; expected uncommitted|any-local-files"
            )),
        }
    }
}

/// Action taken when the `inactive` rule matches a workspace.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CleanupInactiveAction {
    Delete,
    #[default]
    Archive,
}

impl CleanupInactiveAction {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Delete => "delete",
            Self::Archive => "archive",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "delete" => Ok(Self::Delete),
            "archive" => Ok(Self::Archive),
            other => Err(format!(
                "invalid inactive action {other:?}; expected delete|archive"
            )),
        }
    }
}

/// Configuration for a single workspace cleanup rule.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CleanupRule {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "afterDays")]
    pub after_days: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<CleanupInactiveAction>,
}

impl CleanupRule {
    #[must_use]
    pub const fn toggle(enabled: bool) -> Self {
        Self {
            enabled,
            after_days: None,
            action: None,
        }
    }

    #[must_use]
    pub const fn after_days(enabled: bool, days: u32) -> Self {
        Self {
            enabled,
            after_days: Some(clamp_policy_days(days)),
            action: None,
        }
    }

    #[must_use]
    pub const fn inactive(enabled: bool, days: u32, action: CleanupInactiveAction) -> Self {
        Self {
            enabled,
            after_days: Some(clamp_policy_days(days)),
            action: Some(action),
        }
    }

    #[must_use]
    pub const fn effective_after_days(&self, fallback: u32) -> u32 {
        match self.after_days {
            Some(days) => clamp_policy_days(days),
            None => clamp_policy_days(fallback),
        }
    }

    #[must_use]
    pub const fn effective_inactive_action(&self) -> CleanupInactiveAction {
        match self.action {
            Some(action) => action,
            None => CleanupInactiveAction::Archive,
        }
    }
}

/// Clamp a day threshold into `[WORKSPACE_CLEANUP_POLICY_MIN_DAYS, WORKSPACE_CLEANUP_POLICY_MAX_DAYS]`.
#[must_use]
pub const fn clamp_policy_days(days: u32) -> u32 {
    if days < WORKSPACE_CLEANUP_POLICY_MIN_DAYS {
        WORKSPACE_CLEANUP_POLICY_MIN_DAYS
    } else if days > WORKSPACE_CLEANUP_POLICY_MAX_DAYS {
        WORKSPACE_CLEANUP_POLICY_MAX_DAYS
    } else {
        days
    }
}

/// Global or per-project workspace cleanup policy rules (all rules default to off).
///
/// `keep_when` is placed before the nested `CleanupRule` tables so TOML serialization always
/// emits scalar keys before sub-tables.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspaceCleanupPolicy {
    #[serde(alias = "keepWhen")]
    pub keep_when: CleanupKeepWhen,
    pub merged: CleanupRule,
    pub unchanged: CleanupRule,
    pub inactive: CleanupRule,
    #[serde(alias = "automationRuns")]
    pub automation_runs: CleanupRule,
    #[serde(alias = "orchestrationWorkers")]
    pub orchestration_workers: CleanupRule,
}

impl Default for WorkspaceCleanupPolicy {
    fn default() -> Self {
        Self {
            keep_when: CleanupKeepWhen::AnyLocalFiles,
            merged: CleanupRule::toggle(false),
            unchanged: CleanupRule::after_days(false, WORKSPACE_CLEANUP_UNCHANGED_DEFAULT_DAYS),
            inactive: CleanupRule::inactive(
                false,
                WORKSPACE_CLEANUP_INACTIVE_DEFAULT_DAYS,
                CleanupInactiveAction::Archive,
            ),
            automation_runs: CleanupRule::toggle(false),
            orchestration_workers: CleanupRule::toggle(false),
        }
    }
}

impl WorkspaceCleanupPolicy {
    /// Returns `true` when at least one cleanup rule is enabled.
    #[must_use]
    pub const fn has_enabled_rule(&self) -> bool {
        self.merged.enabled
            || self.unchanged.enabled
            || self.inactive.enabled
            || self.automation_runs.enabled
            || self.orchestration_workers.enabled
    }

    /// Repairs missing or out-of-range fields to their normalized defaults.
    #[must_use]
    pub fn normalize(&self) -> Self {
        Self {
            keep_when: self.keep_when,
            merged: CleanupRule::toggle(self.merged.enabled),
            unchanged: CleanupRule::after_days(
                self.unchanged.enabled,
                self.unchanged
                    .effective_after_days(WORKSPACE_CLEANUP_UNCHANGED_DEFAULT_DAYS),
            ),
            inactive: CleanupRule::inactive(
                self.inactive.enabled,
                self.inactive
                    .effective_after_days(WORKSPACE_CLEANUP_INACTIVE_DEFAULT_DAYS),
                self.inactive.effective_inactive_action(),
            ),
            automation_runs: CleanupRule::toggle(self.automation_runs.enabled),
            orchestration_workers: CleanupRule::toggle(self.orchestration_workers.enabled),
        }
    }

    /// Returns a copy with every rule turned off while keeping thresholds and `keep_when`.
    #[must_use]
    pub fn with_every_rule_off(&self) -> Self {
        let mut norm = self.normalize();
        norm.merged.enabled = false;
        norm.unchanged.enabled = false;
        norm.inactive.enabled = false;
        norm.automation_runs.enabled = false;
        norm.orchestration_workers.enabled = false;
        norm
    }
}

/// Optional per-repository policy override (Orca `RepoWorkspaceCleanupPolicy`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "kebab-case")]
pub enum RepoWorkspaceCleanupPolicy {
    #[default]
    Inherit,
    Off,
    Custom {
        #[serde(default)]
        rules: WorkspaceCleanupPolicy,
    },
}

/// Where a project's effective policy came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CleanupPolicySource {
    Global,
    ProjectCustom,
    ProjectOff,
}

/// Resolved effective cleanup policy for a repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedWorkspaceCleanupPolicy {
    pub source: CleanupPolicySource,
    pub rules: WorkspaceCleanupPolicy,
    pub inactive_action_supported: bool,
}

/// Resolves the effective cleanup policy for a repository from global settings and optional override.
#[must_use]
pub fn resolve_workspace_cleanup_policy(
    global: &WorkspaceCleanupPolicy,
    repo_override: Option<&RepoWorkspaceCleanupPolicy>,
) -> ResolvedWorkspaceCleanupPolicy {
    let global_norm = global.normalize();
    let (source, rules) = match repo_override {
        Some(RepoWorkspaceCleanupPolicy::Custom { rules }) => {
            (CleanupPolicySource::ProjectCustom, rules.normalize())
        }
        Some(RepoWorkspaceCleanupPolicy::Off) => (
            CleanupPolicySource::ProjectOff,
            global_norm.with_every_rule_off(),
        ),
        Some(RepoWorkspaceCleanupPolicy::Inherit) | None => {
            (CleanupPolicySource::Global, global_norm)
        }
    };
    let inactive_action_supported = rules.inactive.effective_inactive_action()
        != CleanupInactiveAction::Archive
        || WORKSPACE_ARCHIVE_SUPPORTED;
    ResolvedWorkspaceCleanupPolicy {
        source,
        rules,
        inactive_action_supported,
    }
}

/// Rule that matched a workspace candidate (Orca `WORKSPACE_CLEANUP_RULE_REASON_LABELS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CleanupRuleReason {
    Merged,
    Unchanged,
    Inactive,
    AutomationRun,
    OrchestrationWorker,
}

impl CleanupRuleReason {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Merged => "merged",
            Self::Unchanged => "no changes",
            Self::Inactive => "inactive",
            Self::AutomationRun => "finished automation run",
            Self::OrchestrationWorker => "released orchestration worker",
        }
    }
}

/// Cause explaining why a workspace was kept untouched (Orca `WORKSPACE_CLEANUP_KEEP_CAUSE_LABELS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CleanupKeepCause {
    NotRemovable,
    ProjectOff,
    RulesOff,
    Pinned,
    NoRuleMatched,
    Waiting,
    RecentlyActive,
    ActiveWorkspace,
    AgentRunning,
    TerminalRunning,
    TerminalUnknown,
    UnsavedEditorChanges,
    UncommittedChanges,
    UnpushedCommits,
    IgnoredFiles,
    GitUnknown,
    ArchiveUnavailable,
    ArchiveScript,
    Removing,
    FolderWorkspaceSibling,
    OpenPr,
    BotHold,
}

impl CleanupKeepCause {
    /// Workspaces no rule watches are omitted from concise run receipts.
    #[must_use]
    pub const fn is_unwatched(self) -> bool {
        matches!(self, Self::NotRemovable | Self::ProjectOff | Self::RulesOff)
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::NotRemovable => "main workspace or folder project",
            Self::ProjectOff => "cleanup off for this project",
            Self::RulesOff => "no rule on",
            Self::Pinned => "pinned",
            Self::NoRuleMatched => "no rule matched",
            Self::Waiting => "waiting",
            Self::RecentlyActive => "used recently",
            Self::ActiveWorkspace => "active workspace",
            Self::AgentRunning => "agent running",
            Self::TerminalRunning => "terminal running a process",
            Self::TerminalUnknown => "terminal state unknown",
            Self::UnsavedEditorChanges => "unsaved editor changes",
            Self::UncommittedChanges => "uncommitted changes",
            Self::UnpushedCommits => "unpushed commits",
            Self::IgnoredFiles => "ignored local files",
            Self::GitUnknown => "Git status unknown",
            Self::ArchiveUnavailable => "archive not available",
            Self::ArchiveScript => "has an archive script",
            Self::Removing => "already being removed",
            Self::FolderWorkspaceSibling => "another repository in this workspace is still in use",
            Self::OpenPr => "open pull request",
            Self::BotHold => "in use by a bot",
        }
    }
}

/// Progress toward a day-based cleanup threshold when a workspace is still waiting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupWaiting {
    pub elapsed_days: u32,
    pub after_days: u32,
}

/// Formats a keep cause using exact Orca verdict labels.
#[must_use]
pub fn format_keep_cause(cause: CleanupKeepCause, waiting: Option<CleanupWaiting>) -> String {
    if cause == CleanupKeepCause::Waiting
        && let Some(wait) = waiting
    {
        return format!("waiting {} of {} days", wait.elapsed_days, wait.after_days);
    }
    cause.label().to_owned()
}

/// Planned action for an inspected workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CleanupAction {
    Keep,
    Delete,
    Archive,
}

impl CleanupAction {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Keep => "keep",
            Self::Delete => "delete",
            Self::Archive => "archive",
        }
    }
}

/// Final outcome of applying (or previewing) a verdict for a workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CleanupOutcome {
    Removed,
    Archived,
    Kept,
    Failed,
}

impl CleanupOutcome {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Removed => "removed",
            Self::Archived => "archived",
            Self::Kept => "kept",
            Self::Failed => "failed",
        }
    }
}

/// Evaluated verdict for a single worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceCleanupVerdict {
    pub repo: PathBuf,
    pub repo_name: String,
    pub path: PathBuf,
    pub name: String,
    pub branch: Option<String>,
    pub action: CleanupAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<CleanupRuleReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_cause: Option<CleanupKeepCause>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting: Option<CleanupWaiting>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ignored_files: Vec<String>,
    pub why: String,
    pub disk_bytes: u64,
}

/// Per-worktree execution row in a cleanup report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceCleanupRow {
    pub verdict: WorkspaceCleanupVerdict,
    pub outcome: CleanupOutcome,
    pub branch_deleted: bool,
    pub freed_bytes: u64,
    #[serde(default)]
    pub kept_on_recheck: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Aggregate counts for a cleanup run or dry-run preview.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceCleanupCounts {
    pub removed: usize,
    pub archived: usize,
    pub kept: usize,
    pub failed: usize,
}

/// Full structured report returned by policy-based workspace cleanup.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceCleanupReport {
    pub dry_run: bool,
    pub policy: WorkspaceCleanupPolicy,
    pub counts: WorkspaceCleanupCounts,
    pub freed_bytes: u64,
    pub rows: Vec<WorkspaceCleanupRow>,
}

/// Collected facts about one git worktree used by [`evaluate_worktree_policy`].
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent safety guards and rule inputs for deterministic cleanup evaluation"
)]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorktreePolicyFacts {
    pub repo: PathBuf,
    pub repo_name: String,
    pub path: PathBuf,
    pub name: String,
    pub branch: Option<String>,
    pub is_main: bool,
    pub is_locked_or_pinned: bool,
    pub has_nested_worktrees: bool,
    pub has_live_session: bool,
    pub session_state_unknown: bool,
    pub has_bot_hold: bool,
    pub has_open_pr: bool,
    pub has_active_git_operation: bool,
    pub git_status_unknown: bool,
    pub has_uncommitted_changes: bool,
    pub has_unpushed_commits: bool,
    pub ignored_files: Vec<String>,
    pub has_untrusted_archive_script: bool,
    pub is_merged: bool,
    pub is_unchanged_from_base: bool,
    pub is_finished_automation_run: bool,
    /// Only a Krill-created child worktree (recorded lineage, never the main worktree) whose
    /// dispatches are all released. Compute it with [`OrchestrationWorktreeUse`].
    pub is_released_orchestration_worker: bool,
    pub is_already_archived: bool,
    pub idle_days: u32,
    pub disk_bytes: u64,
}

fn keep_verdict(
    facts: &WorktreePolicyFacts,
    cause: CleanupKeepCause,
    reason: Option<CleanupRuleReason>,
    waiting: Option<CleanupWaiting>,
    ignored_files: Vec<String>,
    detail: Option<&str>,
) -> WorkspaceCleanupVerdict {
    let base = format_keep_cause(cause, waiting);
    let why = match (detail, reason) {
        (Some(extra), Some(r)) => format!("{base}: {extra} ({})", r.label()),
        (Some(extra), None) => format!("{base}: {extra}"),
        (None, Some(r)) => format!("{base} ({})", r.label()),
        (None, None) => base,
    };
    WorkspaceCleanupVerdict {
        repo: facts.repo.clone(),
        repo_name: facts.repo_name.clone(),
        path: facts.path.clone(),
        name: facts.name.clone(),
        branch: facts.branch.clone(),
        action: CleanupAction::Keep,
        reason,
        keep_cause: Some(cause),
        waiting,
        ignored_files,
        why,
        disk_bytes: facts.disk_bytes,
    }
}

/// Evaluates one worktree against a normalized [`WorkspaceCleanupPolicy`] using fail-closed
/// safety guards before applying rule matching.
#[must_use]
pub fn evaluate_worktree_policy(
    facts: &WorktreePolicyFacts,
    policy: &WorkspaceCleanupPolicy,
    project_off: bool,
) -> WorkspaceCleanupVerdict {
    let policy = policy.normalize();

    if facts.is_main || facts.has_nested_worktrees {
        return keep_verdict(
            facts,
            CleanupKeepCause::NotRemovable,
            None,
            None,
            Vec::new(),
            facts
                .has_nested_worktrees
                .then_some("contains another registered worktree"),
        );
    }
    if project_off {
        return keep_verdict(
            facts,
            CleanupKeepCause::ProjectOff,
            None,
            None,
            Vec::new(),
            None,
        );
    }
    if !policy.has_enabled_rule() {
        return keep_verdict(
            facts,
            CleanupKeepCause::RulesOff,
            None,
            None,
            Vec::new(),
            None,
        );
    }
    if facts.is_locked_or_pinned {
        return keep_verdict(
            facts,
            CleanupKeepCause::Pinned,
            None,
            None,
            Vec::new(),
            None,
        );
    }

    // Rule matching determines *whether* this worktree is a candidate; safety guards always
    // veto destructive actions and annotate the matched rule so receipts explain why it was kept.
    let mut matched: Option<(CleanupAction, CleanupRuleReason)> = None;
    let mut waiting_candidate: Option<(CleanupRuleReason, CleanupWaiting)> = None;

    if policy.merged.enabled && facts.is_merged {
        matched = Some((CleanupAction::Delete, CleanupRuleReason::Merged));
    } else if policy.automation_runs.enabled && facts.is_finished_automation_run {
        matched = Some((CleanupAction::Delete, CleanupRuleReason::AutomationRun));
    } else if policy.orchestration_workers.enabled && facts.is_released_orchestration_worker {
        matched = Some((
            CleanupAction::Delete,
            CleanupRuleReason::OrchestrationWorker,
        ));
    }

    if matched.is_none() && policy.unchanged.enabled && facts.is_unchanged_from_base {
        let after_days = policy
            .unchanged
            .effective_after_days(WORKSPACE_CLEANUP_UNCHANGED_DEFAULT_DAYS);
        if facts.idle_days >= after_days {
            matched = Some((CleanupAction::Delete, CleanupRuleReason::Unchanged));
        } else {
            waiting_candidate = Some((
                CleanupRuleReason::Unchanged,
                CleanupWaiting {
                    elapsed_days: facts.idle_days,
                    after_days,
                },
            ));
        }
    }

    if matched.is_none() && policy.inactive.enabled {
        let after_days = policy
            .inactive
            .effective_after_days(WORKSPACE_CLEANUP_INACTIVE_DEFAULT_DAYS);
        if facts.idle_days >= after_days {
            let action = match policy.inactive.effective_inactive_action() {
                CleanupInactiveAction::Delete => CleanupAction::Delete,
                CleanupInactiveAction::Archive => CleanupAction::Archive,
            };
            if action == CleanupAction::Archive && facts.is_already_archived {
                return keep_verdict(
                    facts,
                    CleanupKeepCause::NoRuleMatched,
                    Some(CleanupRuleReason::Inactive),
                    None,
                    Vec::new(),
                    Some("already archived"),
                );
            }
            matched = Some((action, CleanupRuleReason::Inactive));
        } else if waiting_candidate.is_none() {
            waiting_candidate = Some((
                CleanupRuleReason::Inactive,
                CleanupWaiting {
                    elapsed_days: facts.idle_days,
                    after_days,
                },
            ));
        }
    }

    let Some((action, reason)) = matched else {
        if let Some((wait_reason, wait)) = waiting_candidate {
            return keep_verdict(
                facts,
                CleanupKeepCause::Waiting,
                Some(wait_reason),
                Some(wait),
                Vec::new(),
                None,
            );
        }
        return keep_verdict(
            facts,
            CleanupKeepCause::NoRuleMatched,
            None,
            None,
            Vec::new(),
            None,
        );
    };

    // Safety guards (fail-closed): NEVER delete or archive if any guard trips.
    if facts.session_state_unknown {
        return keep_verdict(
            facts,
            CleanupKeepCause::TerminalUnknown,
            Some(reason),
            None,
            Vec::new(),
            None,
        );
    }
    if facts.has_live_session {
        return keep_verdict(
            facts,
            CleanupKeepCause::TerminalRunning,
            Some(reason),
            None,
            Vec::new(),
            None,
        );
    }
    if facts.has_bot_hold {
        return keep_verdict(
            facts,
            CleanupKeepCause::BotHold,
            Some(reason),
            None,
            Vec::new(),
            None,
        );
    }
    if facts.has_open_pr {
        return keep_verdict(
            facts,
            CleanupKeepCause::OpenPr,
            Some(reason),
            None,
            Vec::new(),
            None,
        );
    }
    if facts.has_active_git_operation {
        return keep_verdict(
            facts,
            CleanupKeepCause::UncommittedChanges,
            Some(reason),
            None,
            Vec::new(),
            Some("active Git operation in progress"),
        );
    }
    if facts.git_status_unknown {
        return keep_verdict(
            facts,
            CleanupKeepCause::GitUnknown,
            Some(reason),
            None,
            Vec::new(),
            None,
        );
    }
    if facts.has_uncommitted_changes {
        return keep_verdict(
            facts,
            CleanupKeepCause::UncommittedChanges,
            Some(reason),
            None,
            Vec::new(),
            None,
        );
    }
    if facts.has_unpushed_commits {
        return keep_verdict(
            facts,
            CleanupKeepCause::UnpushedCommits,
            Some(reason),
            None,
            Vec::new(),
            None,
        );
    }
    if policy.keep_when == CleanupKeepWhen::AnyLocalFiles && !facts.ignored_files.is_empty() {
        let sample: Vec<String> = facts
            .ignored_files
            .iter()
            .take(WORKSPACE_CLEANUP_ROW_IGNORED_FILE_LIMIT)
            .cloned()
            .collect();
        return keep_verdict(
            facts,
            CleanupKeepCause::IgnoredFiles,
            Some(reason),
            None,
            sample,
            None,
        );
    }
    if action == CleanupAction::Delete && facts.has_untrusted_archive_script {
        return keep_verdict(
            facts,
            CleanupKeepCause::ArchiveScript,
            Some(reason),
            None,
            Vec::new(),
            None,
        );
    }

    WorkspaceCleanupVerdict {
        repo: facts.repo.clone(),
        repo_name: facts.repo_name.clone(),
        path: facts.path.clone(),
        name: facts.name.clone(),
        branch: facts.branch.clone(),
        action,
        reason: Some(reason),
        keep_cause: None,
        waiting: None,
        ignored_files: Vec::new(),
        why: reason.label().to_owned(),
        disk_bytes: facts.disk_bytes,
    }
}

#[derive(Debug, Default, Deserialize)]
struct SettingsPolicySubset {
    #[serde(default, alias = "workspaceCleanupPolicy")]
    workspace_cleanup_policy: WorkspaceCleanupPolicy,
}

/// Loads `[workspace_cleanup_policy]` from `<state_dir>/settings.toml`, falling back to defaults.
#[must_use]
pub fn load_workspace_cleanup_policy(state_dir: &Path) -> WorkspaceCleanupPolicy {
    let Ok(raw) = std::fs::read_to_string(state_dir.join("settings.toml")) else {
        return WorkspaceCleanupPolicy::default();
    };
    toml::from_str::<SettingsPolicySubset>(&raw)
        .map(|s| s.workspace_cleanup_policy.normalize())
        .unwrap_or_default()
}

/// Which worktrees orchestration dispatches point at, keyed by [`worktree_key`].
///
/// The `orchestration_workers` cleanup rule must never match the user's main or ordinary
/// worktree just because a released dispatch used it as its default `cwd`. A worktree is a
/// released orchestration worker only when it is a Krill child worktree (lineage recorded in
/// [`WorktreeStore::parents`]), it is not the main worktree, at least one released dispatch
/// points at it, and no non-released dispatch (active, settled, retained, ...) still uses it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OrchestrationWorktreeUse {
    /// Worktree keys referenced by at least one released dispatch.
    pub released: BTreeSet<String>,
    /// Worktree keys referenced by at least one dispatch that is not released.
    pub in_use: BTreeSet<String>,
}

impl OrchestrationWorktreeUse {
    fn key(path: &Path) -> String {
        let first = worktree_key(path);
        // Re-canonicalize the discovered worktree root in case `path` pointed to a deleted
        // subdirectory beneath a symlinked parent (e.g. `/var` vs `/private/var` on macOS).
        worktree_key(Path::new(&first))
    }

    /// Groups dispatch `cwd`s (normalized to their enclosing worktree root) by release state.
    #[must_use]
    pub fn from_dispatches(dispatches: &[Dispatch]) -> Self {
        let mut out = Self::default();
        for dispatch in dispatches {
            let cwd = dispatch.cwd.trim();
            if cwd.is_empty() {
                continue;
            }
            let key = Self::key(Path::new(cwd));
            if dispatch.is_released() {
                out.released.insert(key);
            } else {
                out.in_use.insert(key);
            }
        }
        out
    }

    /// Adds an externally known released worker path.
    pub fn add_released(&mut self, path: &Path) {
        self.released.insert(Self::key(path));
    }

    /// Adds an externally known path still used by a non-released dispatch.
    pub fn add_in_use(&mut self, path: &Path) {
        self.in_use.insert(Self::key(path));
    }

    /// Whether `path` may match the `orchestration_workers` rule (see the type docs).
    #[must_use]
    pub fn is_released_child_worker(
        &self,
        path: &Path,
        is_main: bool,
        worktrees: &WorktreeStore,
    ) -> bool {
        if is_main {
            return false;
        }
        let key = Self::key(path);
        self.released.contains(&key)
            && !self.in_use.contains(&key)
            && worktrees
                .parent_of(&key)
                .is_some_and(|parent| parent != key)
    }
}

/// Collects all workspace paths and home folders currently bound to configured bots under
/// `<state_dir>/bots/bots.json` so workspace cleanup never deletes a bot's active folder.
#[must_use]
pub fn bot_held_worktrees(state_dir: &Path) -> BTreeSet<PathBuf> {
    let bots_root = state_dir.join("bots");
    let index_path = bots_root.join("bots.json");
    let Ok(bytes) = std::fs::read(&index_path) else {
        return BTreeSet::new();
    };
    let Ok(bots) = serde_json::from_slice::<Vec<crate::bots::BotConfig>>(&bytes) else {
        return BTreeSet::new();
    };
    let mut held = BTreeSet::new();
    for bot in bots {
        if let Some(ws) = bot
            .workspace
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            held.insert(PathBuf::from(ws));
        }
        let folder = bot.folder.trim();
        if !folder.is_empty() {
            let folder_path = Path::new(folder);
            if folder_path.is_absolute() {
                held.insert(folder_path.to_path_buf());
            } else {
                held.insert(bots_root.join(folder_path));
            }
        }
    }
    held
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_facts() -> WorktreePolicyFacts {
        WorktreePolicyFacts {
            repo: PathBuf::from("/repo"),
            repo_name: "repo".to_owned(),
            path: PathBuf::from("/wt/feat"),
            name: "feat".to_owned(),
            branch: Some("feat".to_owned()),
            is_merged: true,
            idle_days: 5,
            disk_bytes: 1024,
            ..WorktreePolicyFacts::default()
        }
    }

    #[test]
    fn default_policy_matches_orca_defaults() {
        let p = WorkspaceCleanupPolicy::default();
        assert!(!p.has_enabled_rule());
        assert_eq!(p.keep_when, CleanupKeepWhen::AnyLocalFiles);
        assert_eq!(p.unchanged.after_days, Some(1));
        assert_eq!(p.inactive.after_days, Some(30));
        assert_eq!(p.inactive.action, Some(CleanupInactiveAction::Archive));
        assert_eq!(WORKSPACE_CLEANUP_POLICY_MIN_DAYS, 1);
        assert_eq!(WORKSPACE_CLEANUP_POLICY_MAX_DAYS, 3650);
    }

    #[test]
    fn normalize_clamps_day_thresholds_and_toml_roundtrips() {
        let raw = WorkspaceCleanupPolicy {
            keep_when: CleanupKeepWhen::Uncommitted,
            merged: CleanupRule::toggle(true),
            unchanged: CleanupRule {
                enabled: true,
                after_days: Some(0),
                action: None,
            },
            inactive: CleanupRule {
                enabled: true,
                after_days: Some(99_999),
                action: Some(CleanupInactiveAction::Delete),
            },
            automation_runs: CleanupRule::toggle(false),
            orchestration_workers: CleanupRule::toggle(true),
        };
        let norm = raw.normalize();
        assert_eq!(norm.unchanged.after_days, Some(1));
        assert_eq!(norm.inactive.after_days, Some(3650));

        let encoded = toml::to_string(&norm).unwrap();
        let decoded: WorkspaceCleanupPolicy = toml::from_str(&encoded).unwrap();
        assert_eq!(decoded, norm);
    }

    #[test]
    fn resolve_policy_respects_project_overrides() {
        let mut global = WorkspaceCleanupPolicy::default();
        global.merged.enabled = true;
        let resolved_global = resolve_workspace_cleanup_policy(&global, None);
        assert_eq!(resolved_global.source, CleanupPolicySource::Global);
        assert!(resolved_global.rules.merged.enabled);
        assert!(!resolved_global.inactive_action_supported);

        let resolved_off =
            resolve_workspace_cleanup_policy(&global, Some(&RepoWorkspaceCleanupPolicy::Off));
        assert_eq!(resolved_off.source, CleanupPolicySource::ProjectOff);
        assert!(!resolved_off.rules.has_enabled_rule());

        let custom = WorkspaceCleanupPolicy {
            inactive: CleanupRule::inactive(true, 14, CleanupInactiveAction::Delete),
            ..WorkspaceCleanupPolicy::default()
        };
        let resolved_custom = resolve_workspace_cleanup_policy(
            &global,
            Some(&RepoWorkspaceCleanupPolicy::Custom { rules: custom }),
        );
        assert_eq!(resolved_custom.source, CleanupPolicySource::ProjectCustom);
        assert!(resolved_custom.inactive_action_supported);
        assert_eq!(resolved_custom.rules.inactive.after_days, Some(14));
    }

    #[test]
    fn safety_guards_protect_main_live_session_dirty_unpushed_and_ignored_files() {
        let mut policy = WorkspaceCleanupPolicy::default();
        policy.merged.enabled = true;

        // Clean merged worktree -> Delete
        let clean = evaluate_worktree_policy(&base_facts(), &policy, false);
        assert_eq!(clean.action, CleanupAction::Delete);
        assert_eq!(clean.reason, Some(CleanupRuleReason::Merged));

        // Main worktree -> Keep(NotRemovable)
        let mut main = base_facts();
        main.is_main = true;
        let v = evaluate_worktree_policy(&main, &policy, false);
        assert_eq!(v.action, CleanupAction::Keep);
        assert_eq!(v.keep_cause, Some(CleanupKeepCause::NotRemovable));

        // Live session -> Keep(TerminalRunning)
        let mut live = base_facts();
        live.has_live_session = true;
        let v = evaluate_worktree_policy(&live, &policy, false);
        assert_eq!(v.action, CleanupAction::Keep);
        assert_eq!(v.keep_cause, Some(CleanupKeepCause::TerminalRunning));

        // Active git op -> Keep(UncommittedChanges)
        let mut git_op = base_facts();
        git_op.has_active_git_operation = true;
        let v = evaluate_worktree_policy(&git_op, &policy, false);
        assert_eq!(v.action, CleanupAction::Keep);
        assert_eq!(v.keep_cause, Some(CleanupKeepCause::UncommittedChanges));

        // Uncommitted changes -> Keep(UncommittedChanges)
        let mut dirty = base_facts();
        dirty.has_uncommitted_changes = true;
        let v = evaluate_worktree_policy(&dirty, &policy, false);
        assert_eq!(v.action, CleanupAction::Keep);
        assert_eq!(v.keep_cause, Some(CleanupKeepCause::UncommittedChanges));

        // Unpushed commits -> Keep(UnpushedCommits)
        let mut unpushed = base_facts();
        unpushed.has_unpushed_commits = true;
        let v = evaluate_worktree_policy(&unpushed, &policy, false);
        assert_eq!(v.action, CleanupAction::Keep);
        assert_eq!(v.keep_cause, Some(CleanupKeepCause::UnpushedCommits));

        // Ignored files protected under AnyLocalFiles, allowed under Uncommitted
        let mut ignored = base_facts();
        ignored.ignored_files = vec![
            ".env".to_owned(),
            "a".to_owned(),
            "b".to_owned(),
            "c".to_owned(),
        ];
        let v_any = evaluate_worktree_policy(&ignored, &policy, false);
        assert_eq!(v_any.action, CleanupAction::Keep);
        assert_eq!(v_any.keep_cause, Some(CleanupKeepCause::IgnoredFiles));
        assert_eq!(
            v_any.ignored_files.len(),
            WORKSPACE_CLEANUP_ROW_IGNORED_FILE_LIMIT
        );

        policy.keep_when = CleanupKeepWhen::Uncommitted;
        let v_uncommitted = evaluate_worktree_policy(&ignored, &policy, false);
        assert_eq!(v_uncommitted.action, CleanupAction::Delete);
    }

    #[test]
    fn waiting_and_inactive_archive_verdicts_format_like_orca() {
        let policy = WorkspaceCleanupPolicy {
            inactive: CleanupRule::inactive(true, 30, CleanupInactiveAction::Archive),
            ..WorkspaceCleanupPolicy::default()
        };
        let mut facts = base_facts();
        facts.is_merged = false;
        facts.idle_days = 10;

        let waiting = evaluate_worktree_policy(&facts, &policy, false);
        assert_eq!(waiting.action, CleanupAction::Keep);
        assert_eq!(waiting.keep_cause, Some(CleanupKeepCause::Waiting));
        assert_eq!(waiting.why, "waiting 10 of 30 days (inactive)");

        facts.idle_days = 30;
        let archive = evaluate_worktree_policy(&facts, &policy, false);
        assert_eq!(archive.action, CleanupAction::Archive);
        assert_eq!(archive.reason, Some(CleanupRuleReason::Inactive));
        assert_eq!(archive.why, "inactive");
    }

    fn dispatch(id: &str, cwd: &Path, released: bool) -> Dispatch {
        use crate::orchestration::{DispatchReleaseState, DispatchSessionOrigin, DispatchStatus};
        Dispatch {
            id: id.to_owned(),
            run_id: "run".to_owned(),
            task_id: None,
            worker_name: id.to_owned(),
            agent: "claude".to_owned(),
            session_id: None,
            depth: 1,
            cwd: cwd.to_string_lossy().into_owned(),
            prompt: String::new(),
            status: if released {
                DispatchStatus::Released
            } else {
                DispatchStatus::Active
            },
            summary: None,
            archived_output: None,
            started_at_ms: 0,
            ended_at_ms: None,
            release_state: if released {
                DispatchReleaseState::Released
            } else {
                DispatchReleaseState::Active
            },
            session_origin: DispatchSessionOrigin::Created,
            model: None,
            effort: None,
            retry_of: None,
            request_id: None,
        }
    }

    #[test]
    fn orchestration_worker_rule_never_matches_main_ordinary_or_in_use_worktrees() {
        let root = std::env::temp_dir().join(format!("mk-wcp-orch-use-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let main = root.join("main");
        let child = root.join("child");
        let busy_child = root.join("busy-child");
        let ordinary = root.join("ordinary");
        for dir in [&main, &child, &busy_child, &ordinary] {
            std::fs::create_dir_all(dir.join(".git")).unwrap();
            std::fs::create_dir_all(dir.join("sub")).unwrap();
        }
        let mut worktrees = WorktreeStore::default();
        for wt in [&child, &busy_child] {
            worktrees
                .set_parent(&wt.to_string_lossy(), Some(&main.to_string_lossy()))
                .unwrap();
        }

        let usage = OrchestrationWorktreeUse::from_dispatches(&[
            dispatch("main-released", &main, true),
            dispatch("ordinary-released", &ordinary, true),
            dispatch("child-released", &child.join("sub"), true),
            dispatch("busy-released", &busy_child, true),
            dispatch("busy-active", &busy_child.join("sub"), false),
        ]);

        // A released Krill child worktree with no other user is eligible.
        assert!(usage.is_released_child_worker(&child, false, &worktrees));
        // The main worktree is never eligible, even with a released dispatch and a parent record.
        worktrees
            .set_parent(&main.to_string_lossy(), Some(&ordinary.to_string_lossy()))
            .unwrap();
        assert!(!usage.is_released_child_worker(&main, true, &worktrees));
        // An ordinary worktree used as a default cwd has no Krill child lineage.
        assert!(!usage.is_released_child_worker(&ordinary, false, &worktrees));
        // A child still used by a non-released dispatch is kept.
        assert!(!usage.is_released_child_worker(&busy_child, false, &worktrees));

        let mut extra = usage.clone();
        extra.add_in_use(&child);
        assert!(!extra.is_released_child_worker(&child, false, &worktrees));

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn tier1_cleanup_protects_open_pr_and_bot_held_worktrees() {
        let policy = WorkspaceCleanupPolicy {
            merged: CleanupRule::toggle(true),
            inactive: CleanupRule::inactive(true, 7, CleanupInactiveAction::Delete),
            ..WorkspaceCleanupPolicy::default()
        };
        let mut open_pr = base_facts();
        open_pr.is_merged = false;
        open_pr.idle_days = 14;
        open_pr.has_open_pr = true;
        let v_pr = evaluate_worktree_policy(&open_pr, &policy, false);
        assert_eq!(v_pr.action, CleanupAction::Keep);
        assert_eq!(v_pr.keep_cause, Some(CleanupKeepCause::OpenPr));

        let mut bot_held = base_facts();
        bot_held.has_bot_hold = true;
        let v_bot = evaluate_worktree_policy(&bot_held, &policy, false);
        assert_eq!(v_bot.action, CleanupAction::Keep);
        assert_eq!(v_bot.keep_cause, Some(CleanupKeepCause::BotHold));

        // Verify bot_held_worktrees reads <state_dir>/bots/bots.json.
        let dir = std::env::temp_dir().join(format!("tier1-bot-hold-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(dir.join("bots")).unwrap();
        let mut bot = crate::bots::BotConfig::new(
            crate::bots::BotId::new("bot-1").unwrap(),
            "Helper Bot",
            "claude",
            1,
        )
        .unwrap();
        bot.workspace = Some("/tmp/my-bot-wt".to_owned());
        std::fs::write(
            dir.join("bots/bots.json"),
            serde_json::to_vec(&vec![bot]).unwrap(),
        )
        .unwrap();
        let held = bot_held_worktrees(&dir);
        assert!(held.contains(&PathBuf::from("/tmp/my-bot-wt")));
        assert!(held.contains(&dir.join("bots/helper-bot")));
        std::fs::remove_dir_all(&dir).ok();
    }
}
