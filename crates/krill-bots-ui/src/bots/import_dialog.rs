// Adapted from Orca (Copyright (c) 2026 Lovecast Inc., MIT License).
//! Orca's "Import from another app" (`ImportBotDialog`, `ImportBotHero`, `ImportBotSourceList`,
//! `ImportBotExportFields`): the old bot, an arrow and the new one; its name and picture picker;
//! the bots `OpenClaw`, Hermes, `OpenBot` or Orca keep on this computer, one to pick, then "Another
//! app…" (send the old bot a message asking for a copy of itself, then add the folder it made);
//! collapsible "Runs on <host> with <agent> · Change"; and a footer saying keys and logins stay
//! behind (or "Update <bot>" when re-importing an unchanged selection).

use std::path::PathBuf;

use gpui::{
    AnyElement, Context, ExternalPaths, FontWeight, Pixels, SharedString, Subscription, Task,
    Window, div, prelude::*, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_component::{Disableable as _, Icon, Sizable as _};
use gpui_kit_assets::IconName;
use krill_proto::bots::{
    BOT_IMPORT_EXPORT_PROMPT, BotConfig, BotId, BotRpcRequest, BotRpcResponse, CreateBotParams,
    CreateBotV2Params, ExternalBotCandidate, ExternalBotSourceApp, bot_import_app_label,
    bot_name_from_export_folder,
};

use super::pickers::{
    BotAgentSetup, HostChoice, RunsOnVariant, available_runtimes, find_imported_bot,
    render_bot_name_suggestion, render_runs_on_picker,
};
use super::picture_picker::PictureState;
use super::rpc::{BotRpcCall, call_checked, call_checked_on, unexpected_response_error};
use super::{OpenBotHome, View, avatar};
use crate::hosts::HostId;
use crate::i18n::catalog::bot_misc_ux as misc_text;
use crate::i18n::catalog::import_bot as text;
use crate::ui;

/// The dialog's width (Orca `sm:max-w-md`).
pub(super) const DIALOG_WIDTH: Pixels = px(448.);

/// Orca's `BOT_IMPORT_EXPORT_PROMPT`: what the old bot is asked to do.
pub(super) const EXPORT_PROMPT: &str = BOT_IMPORT_EXPORT_PROMPT;

/// Matches Orca `BotPickList.tsx` (`FILTER_FROM = 10`).
const FILTER_FROM: usize = 10;

/// What the dialog shows: the bots found, or the two steps for another app.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum ImportView {
    #[default]
    Pick,
    Export,
}

/// The import dialog's own state.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent UI state flags matching Orca ImportBotDialog"
)]
pub(super) struct ImportDialog {
    pub view: ImportView,
    /// The picked bot's source key (`"{app:?}:{path}"`).
    pub picked: Option<String>,
    /// The name as typed; `None` follows the pick (or stays blank for previously imported sources).
    pub name_input: Option<gpui::Entity<InputState>>,
    pub typed: Option<String>,
    /// The name field's live text while an IME composition (e.g. a Korean syllable) is still
    /// marked; preedit does not emit `InputEvent::Change`, so `typed` alone would lag behind.
    pub composing_name: Option<String>,
    pub reply_input: Option<gpui::Entity<TextareaState>>,
    pub filter_input: Option<gpui::Entity<InputState>>,
    pub clear_filter_pending: bool,
    pub folder: Option<PathBuf>,
    pub files: Vec<PathBuf>,
    pub copied: bool,
    pub message_open: bool,
    pub creating: bool,
    pub scanning: bool,
    pub scanned: bool,
    pub scan_host: Option<HostId>,
    pub candidates: Vec<ExternalBotCandidate>,
    pub canonical_paths: std::collections::HashMap<String, String>,
    pub host_bots: Vec<BotConfig>,
    pub imported_sources: Vec<(String, BotId)>,
    pub picture: PictureState,
    pub runs_on: Option<BotAgentSetup>,
    pub(super) scan_task: Option<Task<()>>,
    subs: Vec<Subscription>,
}

impl ImportDialog {
    #[must_use]
    pub fn new(cx: &mut gpui::App) -> Self {
        Self {
            view: ImportView::Pick,
            picked: None,
            name_input: None,
            typed: None,
            composing_name: None,
            reply_input: None,
            filter_input: None,
            clear_filter_pending: false,
            folder: None,
            files: Vec::new(),
            copied: false,
            message_open: false,
            creating: false,
            scanning: false,
            scanned: false,
            scan_host: None,
            candidates: Vec::new(),
            canonical_paths: std::collections::HashMap::new(),
            host_bots: Vec::new(),
            imported_sources: Vec::new(),
            picture: PictureState::new("import-bot", None, cx),
            runs_on: None,
            scan_task: None,
            subs: Vec::new(),
        }
    }

    pub fn input_is_composing(&self, window: &mut Window, app: &mut gpui::App) -> bool {
        super::opt_input_composing(self.name_input.as_ref(), window, app)
            || super::opt_textarea_composing(self.reply_input.as_ref(), window, app)
            || super::opt_input_composing(self.filter_input.as_ref(), window, app)
            || self.picture.input_is_composing(window, app)
    }

    pub(super) fn add_export_paths(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        for path in paths {
            if path.is_dir() {
                if self.folder.is_none() {
                    self.folder = Some(path);
                }
            } else if self.folder.as_ref() != Some(&path) && !self.files.contains(&path) {
                self.files.push(path);
            }
        }
    }
}

fn pick_key(c: &ExternalBotCandidate) -> String {
    format!("{:?}:{}:{}", c.app, c.agent, c.path)
}

/// "Hermes default profile", "`OpenClaw` agent", or "imported before as `<bot>`".
fn row_detail(c: &ExternalBotCandidate, existing: Option<&BotConfig>) -> String {
    if let Some(bot) = existing {
        return text::IMPORTED_AS.format(&[("bot", &bot.name)]);
    }
    let kind = match (c.app, c.agent.as_str()) {
        (ExternalBotSourceApp::Hermes, "default") => text::DEFAULT_PROFILE.get(),
        (ExternalBotSourceApp::Hermes, _) => text::PROFILE.get(),
        _ => text::AGENT.get(),
    };
    text::ROW_DETAIL.format(&[("app", bot_import_app_label(c.app)), ("kind", kind)])
}

/// Orca's `botNameFromExportFolder`: "sage-export" is "Sage".
pub(super) fn name_from_export_folder(path: &std::path::Path) -> Option<String> {
    bot_name_from_export_folder(&path.to_string_lossy())
}

/// The first turn of a bot made from another app's export (Orca `botImportKickoff`).
pub(super) fn export_kickoff(
    name: &str,
    folder: &std::path::Path,
    files: &[PathBuf],
    reply: &str,
) -> String {
    let mut where_ = format!("Its files are in {}", folder.display());
    if !files.is_empty() {
        let list: Vec<String> = files.iter().map(|f| f.display().to_string()).collect();
        where_.push_str(", plus ");
        where_.push_str(&list.join(", "));
    }
    where_.push('.');
    let mut out = format!(
        "Your owner made you to take over \"{name}\" from another app. {where_}\n\nBring it over instead of the usual setup: read those files, write what defines it into your SOUL.md and what it knew into MEMORY.md, and tell your owner what came over and what didn't. Never copy passwords, keys, tokens or cookies."
    );
    if !reply.trim().is_empty() {
        out.push_str("\n\nWhat it wrote back:\n\n");
        out.push_str(reply.trim());
    }
    out
}

/// Longest bot name the footer CTA interpolates before eliding (`Create “…”` / `Update …`), so
/// a 64-byte name never pushes the button past the 448px dialog edge (DESK-18).
const CTA_NAME_MAX_CHARS: usize = 20;

/// The name as the footer button shows it: trimmed and elided past [`CTA_NAME_MAX_CHARS`].
fn cta_name(name: &str) -> String {
    let name = name.trim();
    if name.chars().count() <= CTA_NAME_MAX_CHARS {
        return name.to_owned();
    }
    let mut out: String = name.chars().take(CTA_NAME_MAX_CHARS - 1).collect();
    out.truncate(out.trim_end().len());
    out.push('…');
    out
}

/// The bots dialog frame (`shell.rs`) draws a 1px border on each side inside `page_modal_size`.
const IMPORT_FRAME_BORDER: Pixels = px(2.);

/// The import view's height cap: Orca's 760px, but never taller than the window's modal frame,
/// so the footer stays on screen and the body scrolls instead (DESK-2).
pub(super) fn import_view_max_height(viewport: gpui::Size<Pixels>) -> Pixels {
    (ui::page_modal_size(viewport).height - IMPORT_FRAME_BORDER)
        .min(px(760.))
        .max(px(0.))
}

fn initial(name: &str) -> String {
    name.trim()
        .chars()
        .next()
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_default()
}

impl View {
    /// The bots dialog is the small import dialog: its frame takes this width.
    #[must_use]
    pub fn dialog_width(&self) -> Option<Pixels> {
        (self.screen == super::Screen::Import).then_some(DIALOG_WIDTH)
    }

    fn import_host_choices(&self, _cx: &gpui::App) -> Vec<HostChoice> {
        let mut choices: Vec<HostChoice> = self
            .available_hosts
            .iter()
            .map(|(id, label, target)| HostChoice {
                id: id.clone(),
                label: label.clone().into(),
                rpc: if id == &self.host {
                    self.rpc.clone()
                } else {
                    super::daemon_bot_rpc_for_host(id, target.clone())
                },
            })
            .collect();
        if let Some(pos) = choices.iter().position(|c| c.id == self.host) {
            let cur = choices.remove(pos);
            choices.insert(0, cur);
        } else {
            choices.insert(
                0,
                HostChoice {
                    id: self.host.clone(),
                    label: self.host_label().into(),
                    rpc: self.rpc.clone(),
                },
            );
        }
        choices
    }

    /// Opens Import: a fresh dialog, and a look for bots on the active host.
    pub(super) fn reset_import_dialog(&mut self, cx: &mut Context<Self>) {
        self.import_dialog.picture.cancel_running_generation();
        let mut next = ImportDialog::new(cx);
        let choices = self.import_host_choices(cx);
        let setup = BotAgentSetup::from_hosts(choices, Self::import_runs_on_mut, cx);
        next.runs_on = Some(setup);
        next.host_bots.clone_from(&self.bots);
        next.subs.push(
            cx.observe_global::<crate::accounts::installed::InstalledAgents>(|this, cx| {
                if let Some(setup) = this.import_dialog.runs_on.as_mut() {
                    setup.reconcile_runtime(Self::import_runs_on_mut, cx);
                }
                cx.notify();
            }),
        );
        self.import_dialog = next;
        self.import_state.candidates.clear();
        self.import_state.source_filter = None;
        self.scan_import_host(cx);
    }

    fn import_runs_on_mut(&mut self) -> Option<&mut BotAgentSetup> {
        self.import_dialog.runs_on.as_mut()
    }

    fn import_picture_mut(&mut self) -> &mut PictureState {
        &mut self.import_dialog.picture
    }

    fn on_import_update_host(_: &mut Self, cx: &mut Context<Self>) {
        cx.emit(super::OpenRemoteSettings);
    }

    fn scan_import_host(&mut self, cx: &mut Context<Self>) {
        self.scan_import_host_in(None, cx);
    }

    fn scan_import_host_in(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        let (rpc, host_id) = match &self.import_dialog.runs_on {
            Some(setup) => (setup.rpc.clone(), setup.host_id.clone()),
            None => (self.rpc.clone(), self.host.clone()),
        };
        let is_local = host_id.is_local();
        if self
            .import_dialog
            .scan_host
            .as_ref()
            .is_some_and(|prev| *prev != host_id)
        {
            // A pick, a typed name or the bot list from the previous computer mean nothing here.
            self.import_dialog.picked = None;
            self.import_dialog.typed = None;
            self.import_dialog.composing_name = None;
            self.import_dialog.host_bots.clear();
        }
        self.import_dialog.scan_host = Some(host_id.clone());
        self.import_dialog.scanning = true;
        self.import_dialog.scanned = false;
        self.import_dialog.candidates.clear();
        self.import_dialog.canonical_paths.clear();
        self.import_dialog.imported_sources.clear();
        if let Some(window) = window {
            self.import_dialog.clear_filter_pending = false;
            if let Some(input) = &self.import_dialog.filter_input {
                input.update(cx, |s, cx| s.set_value("", window, cx));
            }
        } else {
            self.import_dialog.clear_filter_pending = true;
        }
        self.error = None;
        let active_host = self.host.clone();
        let active_bots = self.bots.clone();

        self.import_dialog.scan_task = Some(cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    let BotRpcResponse::ImportedExternalBots {
                        candidates: cands, ..
                    } = call_checked(
                        &rpc,
                        &BotRpcRequest::ImportExternalBots {
                            source: None,
                            path: None,
                            dry_run: true,
                        },
                    )?
                    else {
                        return Err(unexpected_response_error());
                    };
                    let mut canonical_paths = std::collections::HashMap::new();
                    if is_local {
                        for cand in &cands {
                            if let Ok(canon) =
                                krill_proto::os::canonicalize(std::path::Path::new(&cand.path))
                            {
                                canonical_paths.insert(
                                    cand.path.clone(),
                                    canon.to_string_lossy().into_owned(),
                                );
                            }
                        }
                    }
                    let imported_sources =
                        match call_checked(&rpc, &BotRpcRequest::ListImportedSources) {
                            Ok(BotRpcResponse::ImportedSources(sources)) => sources,
                            _ => Vec::new(),
                        };
                    let bots = if host_id == active_host && !active_bots.is_empty() {
                        active_bots
                    } else {
                        match call_checked(&rpc, &BotRpcRequest::ListBots) {
                            Ok(BotRpcResponse::Bots(list)) => list,
                            _ => Vec::new(),
                        }
                    };
                    Ok::<_, String>((cands, canonical_paths, imported_sources, bots))
                })
                .await;
            this.update(cx, |this, cx| {
                this.import_dialog.scanning = false;
                this.import_dialog.scanned = true;
                match outcome {
                    Ok((cands, canonical_paths, sources, bots)) => {
                        this.import_dialog.candidates.clone_from(&cands);
                        this.import_dialog.canonical_paths = canonical_paths;
                        this.import_dialog.imported_sources = sources;
                        this.import_dialog.host_bots = bots;
                        this.import_state.candidates = cands;
                    }
                    Err(err) => {
                        this.error = Some(SharedString::from(err));
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn ensure_runs_on_initialized(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.import_dialog.runs_on.is_none() {
            let choices = self.import_host_choices(cx);
            let setup = BotAgentSetup::from_hosts(choices, Self::import_runs_on_mut, cx);
            self.import_dialog.runs_on = Some(setup);
            self.import_dialog.host_bots = self.bots.clone();
            if self.import_dialog.scan_host.is_none() {
                self.scan_import_host_in(Some(window), cx);
            }
        } else if let Some(setup) = &self.import_dialog.runs_on
            && self.import_dialog.scan_host.as_ref() != Some(&setup.host_id)
        {
            self.scan_import_host_in(Some(window), cx);
        }
    }

    fn import_filter_query(&self, cx: &gpui::App) -> String {
        if self.import_dialog.candidates.len() > FILTER_FROM {
            self.import_dialog
                .filter_input
                .as_ref()
                .map(|i| i.read(cx).value().trim().to_lowercase())
                .unwrap_or_default()
        } else {
            String::new()
        }
    }

    fn filtered_import_candidates(&self, cx: &gpui::App) -> Vec<&ExternalBotCandidate> {
        let query = self.import_filter_query(cx);
        self.import_dialog
            .candidates
            .iter()
            .filter(|c| query.is_empty() || c.name.to_lowercase().contains(&query))
            .collect()
    }

    fn import_pick(&self, cx: &gpui::App) -> Option<&ExternalBotCandidate> {
        let visible = self.filtered_import_candidates(cx);
        self.import_dialog
            .picked
            .as_ref()
            .and_then(|key| visible.iter().copied().find(|c| &pick_key(c) == key))
            .or_else(|| visible.first().copied())
    }

    fn import_exporting(&self) -> bool {
        self.import_dialog.view == ImportView::Export
            || (self.import_dialog.scanned
                && !self.import_dialog.scanning
                && self.import_dialog.candidates.is_empty())
    }

    fn imported_before<'a>(&'a self, pick: Option<&ExternalBotCandidate>) -> Option<&'a BotConfig> {
        let cand = pick?;
        find_imported_bot(
            &self.import_dialog.host_bots,
            &self.import_dialog.imported_sources,
            &cand.path,
            self.import_dialog
                .canonical_paths
                .get(&cand.path)
                .map(String::as_str),
        )
    }

    fn import_name(&self, cx: &gpui::App) -> String {
        if let Some(live) = &self.import_dialog.composing_name {
            return live.clone();
        }
        if let Some(t) = &self.import_dialog.typed {
            return t.clone();
        }
        if self.import_exporting() {
            return String::new();
        }
        let pick = self.import_pick(cx);
        if self.imported_before(pick).is_some() {
            String::new()
        } else {
            pick.map(|c| c.name.clone()).unwrap_or_default()
        }
    }

    pub(super) fn ensure_import_dialog_inputs(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.import_dialog.name_input.is_none() {
            let input =
                cx.new(|cx| InputState::new(window, cx).placeholder(text::NAME_PLACEHOLDER.get()));
            let sub =
                cx.subscribe_in(
                    &input,
                    window,
                    |this, inp, ev: &InputEvent, window, cx| match ev {
                        InputEvent::Change => {
                            this.import_dialog.typed = Some(inp.read(cx).value().to_string());
                            cx.notify();
                        }
                        InputEvent::PressEnter {
                            secondary: false,
                            shift: false,
                        } if !crate::jump::entity_input_is_composing(inp, window, cx) => {
                            this.submit_import_in(window, cx);
                        }
                        _ => {}
                    },
                );
            self.import_dialog.subs.push(sub);
            // IME preedit only notifies the input: mirror its live text so the CTA label and
            // enabled state follow a marked Korean syllable before it is committed (DESK-2).
            let observe = cx.observe_in(&input, window, |this, inp, window, cx| {
                let composing = crate::jump::entity_input_is_composing(&inp, window, cx);
                let next = composing.then(|| inp.read(cx).value().to_string());
                if next != this.import_dialog.composing_name {
                    this.import_dialog.composing_name = next;
                    cx.notify();
                }
            });
            self.import_dialog.subs.push(observe);
            input.update(cx, |s, cx| s.focus(window, cx));
            self.import_dialog.name_input = Some(input);
        }
        if let Some(reply) = &self.import_dialog.reply_input {
            crate::i18n::sync_textarea_placeholder(
                reply,
                text::REPLY_PLACEHOLDER.get(),
                window,
                cx,
            );
        } else {
            let reply = cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(3, 6)
                    .placeholder(text::REPLY_PLACEHOLDER.get())
            });
            self.import_dialog.reply_input = Some(reply);
        }
        if let Some(filter) = &self.import_dialog.filter_input {
            crate::i18n::sync_input_placeholder(filter, text::FILTER.get(), window, cx);
        } else {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(text::FILTER.get()));
            let sub = cx.observe(&input, |_, _, cx| cx.notify());
            self.import_dialog.subs.push(sub);
            if let Some(setup) = self.import_dialog.runs_on.as_mut() {
                setup.reconcile_runtime(Self::import_runs_on_mut, cx);
            }
            self.import_dialog.filter_input = Some(input);
        }
        if self.import_dialog.clear_filter_pending {
            self.import_dialog.clear_filter_pending = false;
            if let Some(input) = &self.import_dialog.filter_input
                && !input.read(cx).value().is_empty()
            {
                input.update(cx, |s, cx| s.set_value("", window, cx));
            }
        }
    }

    fn take_name_suggestion(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        self.import_dialog.typed = Some(name.clone());
        if let Some(inp) = &self.import_dialog.name_input {
            inp.update(cx, |s, cx| {
                s.set_value(name, window, cx);
                s.focus(window, cx);
            });
        }
        cx.notify();
    }

    /// Syncs the heading name input when picking a row, and swaps placeholder when re-importing.
    fn sync_import_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pick = (!self.import_exporting())
            .then(|| self.import_pick(cx).cloned())
            .flatten();
        let again =
            self.imported_before(pick.as_ref()).is_some() && self.import_name(cx).trim().is_empty();
        let wanted_placeholder = if again {
            text::NAME_ANOTHER.get()
        } else {
            text::NAME_PLACEHOLDER.get()
        };
        if let Some(input) = self.import_dialog.name_input.clone() {
            crate::i18n::sync_input_placeholder(&input, wanted_placeholder, window, cx);
        }
        if let Some(reply) = self.import_dialog.reply_input.clone() {
            crate::i18n::sync_textarea_placeholder(
                &reply,
                text::REPLY_PLACEHOLDER.get(),
                window,
                cx,
            );
        }
        if let Some(filter) = self.import_dialog.filter_input.clone() {
            crate::i18n::sync_input_placeholder(&filter, text::FILTER.get(), window, cx);
        }
        if self.import_dialog.typed.is_some() || self.import_dialog.composing_name.is_some() {
            return;
        }
        // Never overwrite a marked (uncommitted) IME syllable with the pick's name.
        if let Some(input) = self.import_dialog.name_input.clone()
            && crate::jump::entity_input_is_composing(&input, window, cx)
        {
            return;
        }
        let target = self.import_name(cx);
        if let Some(input) = &self.import_dialog.name_input
            && input.read(cx).value().as_ref() != target
        {
            input.update(cx, |s, cx| s.set_value(target, window, cx));
            // Setting value emits Change; stay un-typed so it continues tracking the selection.
            self.import_dialog.typed = None;
        }
    }

    /// Submit from the UI (button or Enter): commits a marked IME syllable in the name field
    /// first so `Create` uses what the user sees, like `GroupDialog::submit_in`.
    pub(super) fn submit_import_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(input) = self.import_dialog.name_input.clone() {
            let was_composing = self.import_dialog.composing_name.take().is_some()
                || crate::jump::entity_input_is_composing(&input, window, cx);
            input.update(cx, |s, cx| {
                gpui::EntityInputHandler::unmark_text(s, window, cx);
            });
            if was_composing {
                self.import_dialog.typed = Some(input.read(cx).value().to_string());
            }
        }
        self.submit_import_or_update(cx);
    }

    pub(super) fn submit_import_or_update(&mut self, cx: &mut Context<Self>) {
        if self.import_dialog.creating {
            return;
        }
        if self
            .import_dialog
            .runs_on
            .as_ref()
            .is_some_and(BotAgentSetup::is_blocked)
        {
            return;
        }
        if !self.import_exporting() {
            let trimmed = self.import_name(cx).trim().to_owned();
            if trimmed.is_empty()
                && let Some(existing) = self.imported_before(self.import_pick(cx)).cloned()
                && let Some(pick) = self.import_pick(cx).cloned()
            {
                let host = self
                    .import_dialog
                    .runs_on
                    .as_ref()
                    .map_or_else(|| self.host.clone(), |s| s.host_id.clone());
                let draft = text::UPDATE_DRAFT.format(&[
                    ("name", &pick.name),
                    ("app", bot_import_app_label(pick.app)),
                ]);
                self.screen = super::Screen::Detail;
                if host == self.host {
                    self.selected_bot_id = Some(existing.id.clone());
                }
                cx.emit(OpenBotHome {
                    bot_id: existing.id.clone(),
                    kickoff: Some(draft),
                    host,
                    warning: None,
                    bot: Some(Box::new(existing)),
                    as_draft: true,
                });
                cx.notify();
                return;
            }
        }
        self.create_imported_bot(cx);
    }

    /// Create: imports the picked candidate (allowing copies with chosen settings) or creates a
    /// new bot initialized with the export folder + reply kickoff.
    pub(super) fn create_imported_bot(&mut self, cx: &mut Context<Self>) {
        if self.import_dialog.creating {
            return;
        }
        // A chosen photo still decoding would silently fall back to the mascot (DESK-2).
        if self.import_dialog.picture.is_reading() {
            return;
        }
        let name = self.import_name(cx).trim().to_owned();
        if name.is_empty() {
            return;
        }
        if let Err(err) = krill_proto::bots::validate_bot_name(&name) {
            self.error = Some(SharedString::from(err.to_string()));
            cx.notify();
            return;
        }
        if let Some(setup) = self.import_dialog.runs_on.as_mut() {
            setup.reconcile_runtime(Self::import_runs_on_mut, cx);
        }
        let Some(setup) = &self.import_dialog.runs_on else {
            return;
        };
        let available = available_runtimes(setup.host_is_local, cx);
        if setup.is_blocked() || available.is_empty() || !available.contains(&setup.runtime) {
            return;
        }
        let rpc: BotRpcCall = setup.rpc.clone();
        let host = setup.host_id.clone();
        let host_name = (!setup.host_is_local).then(|| setup.host_label.to_string());
        let agent = setup.runtime.to_owned();
        let model = setup.model.clone();
        let effort = setup.effort.clone();
        let permission_mode = setup.permission_mode;
        let (avatar_field, avatar_color, upload_png) =
            self.import_dialog.picture.avatar_and_upload();
        let exporting = self.import_exporting();

        let job = if exporting {
            if !host.is_local() {
                return;
            }
            let Some(folder) = self
                .import_dialog
                .folder
                .clone()
                .or_else(|| self.import_dialog.files.first().cloned())
            else {
                return;
            };
            let files: Vec<PathBuf> = self
                .import_dialog
                .files
                .iter()
                .filter(|f| **f != folder)
                .cloned()
                .collect();
            let reply = self
                .import_dialog
                .reply_input
                .as_ref()
                .map(|i| i.read(cx).value().to_string())
                .unwrap_or_default();
            Err(export_kickoff(&name, &folder, &files, &reply))
        } else {
            let Some(pick) = self.import_pick(cx).cloned() else {
                return;
            };
            Ok(pick)
        };

        let params = CreateBotV2Params {
            base: CreateBotParams {
                name,
                agent_id: agent,
                description: String::new(),
                emoji: None,
                avatar: avatar_field,
                model,
                effort,
                permission_mode,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            },
            slug: None,
            avatar_color,
            skills: Vec::new(),
            events: Vec::new(),
            can_orchestrate_bots: None,
        };

        self.import_dialog.creating = true;
        self.error = None;
        self.notice = None;
        cx.notify();

        self.import_create_task = Some(cx.spawn(async move |this, cx| {
            let made = cx
                .background_executor()
                .spawn(async move {
                    let (mut bot, kickoff) = match job {
                        Ok(pick) => {
                            let res = call_checked_on(
                                &rpc,
                                &BotRpcRequest::ImportExternalBotCopy {
                                    source: Some(pick.app),
                                    path: pick.path,
                                    params: Box::new(params),
                                },
                                host_name.as_deref(),
                            )?;
                            match res {
                                BotRpcResponse::Bot(b) => (*b, None),
                                _ => return Err(unexpected_response_error()),
                            }
                        }
                        Err(kickoff) => {
                            let res = call_checked_on(
                                &rpc,
                                &BotRpcRequest::CreateBotV2(Box::new(params)),
                                host_name.as_deref(),
                            )?;
                            match res {
                                BotRpcResponse::Bot(b) => (*b, Some(kickoff)),
                                _ => return Err(unexpected_response_error()),
                            }
                        }
                    };
                    let mut avatar_warning: Option<String> = None;
                    if let Some(png_bytes) = upload_png {
                        match call_checked_on(
                            &rpc,
                            &BotRpcRequest::UploadBotAvatar {
                                bot_id: bot.id.clone(),
                                png_bytes,
                            },
                            host_name.as_deref(),
                        ) {
                            Ok(BotRpcResponse::BotAvatar(_)) => {
                                bot.avatar = Some(avatar::UPLOAD_AVATAR.to_owned());
                            }
                            Ok(_) => {
                                avatar_warning = Some(unexpected_response_error());
                            }
                            Err(err) => {
                                avatar_warning = Some(err);
                            }
                        }
                    }
                    Ok::<_, String>((bot, kickoff, avatar_warning))
                })
                .await;

            this.update(cx, |this, cx| {
                this.import_dialog.creating = false;
                match made {
                    Ok((bot, kickoff, warning)) => {
                        let id = bot.id.clone();
                        if host == this.host {
                            this.upsert_bot_config(bot.clone());
                            this.emit_badge(cx);
                            this.selected_bot_id = Some(id.clone());
                        }
                        if let Some(err) = &warning {
                            this.error = Some(SharedString::from(err.clone()));
                        }
                        this.screen = super::Screen::Detail;
                        cx.emit(OpenBotHome {
                            bot_id: id,
                            kickoff,
                            host,
                            warning,
                            bot: Some(Box::new(bot)),
                            as_draft: false,
                        });
                    }
                    Err(err) => this.error = Some(SharedString::from(err)),
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn pick_export_folder(cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: true,
            multiple: true,
            prompt: Some(text::CHOOSE_FOLDER.get().into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = chosen.await {
                this.update(cx, |this, cx| {
                    this.import_dialog.add_export_paths(paths);
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    /// Accepts the suggested export-folder bot name when pressing unmodified Tab on the Import
    /// screen (invoked from capture phase outside `modal_focus_scope`, R2A-18).
    pub(super) fn try_accept_import_name_suggestion(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.import_dialog.input_is_composing(window, cx)
            || self.import_dialog.typed.is_some()
            || !self.import_exporting()
        {
            return false;
        }
        let Some(s) = self
            .import_dialog
            .folder
            .clone()
            .or_else(|| self.import_dialog.files.first().cloned())
            .as_deref()
            .and_then(name_from_export_folder)
        else {
            return false;
        };
        self.take_name_suggestion(s, window, cx);
        true
    }

    /// Orca's `ImportBotDialog`.
    pub(super) fn render_import_dialog(
        &mut self,
        p: &ui::Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        self.ensure_runs_on_initialized(window, cx);
        self.ensure_import_dialog_inputs(window, cx);
        self.sync_import_name(window, cx);

        let exporting = self.import_exporting();
        let name = self.import_name(cx);
        let trimmed = name.trim().to_owned();
        let pick_opt = (!exporting)
            .then(|| self.import_pick(cx).cloned())
            .flatten();
        let existing_match = pick_opt
            .as_ref()
            .and_then(|p| {
                find_imported_bot(
                    &self.import_dialog.host_bots,
                    &self.import_dialog.imported_sources,
                    &p.path,
                    self.import_dialog
                        .canonical_paths
                        .get(&p.path)
                        .map(String::as_str),
                )
            })
            .cloned();
        let again = if trimmed.is_empty() {
            existing_match
        } else {
            None
        };

        let export_path = self
            .import_dialog
            .folder
            .clone()
            .or_else(|| self.import_dialog.files.first().cloned());
        let suggestion = (exporting && self.import_dialog.typed.is_none())
            .then(|| export_path.as_deref().and_then(name_from_export_folder))
            .flatten();

        let (setup_local, setup_blocked, has_agents) = match &self.import_dialog.runs_on {
            Some(setup) => {
                let available = available_runtimes(setup.host_is_local, cx);
                (
                    setup.host_is_local,
                    setup.is_blocked(),
                    !available.is_empty() && available.contains(&setup.runtime),
                )
            }
            None => (self.host.is_local(), false, true),
        };
        let picture_reading = self.import_dialog.picture.is_reading();
        let missing: Option<String> = if exporting && !setup_local {
            Some(text::EXPORT_NOT_ON_SERVER.get().to_owned())
        } else if exporting && export_path.is_none() {
            Some(text::ADD_FOLDER.get().to_owned())
        } else if !exporting && pick_opt.is_none() {
            None
        } else if trimmed.is_empty() && again.is_none() {
            Some(text::NAME_IT.get().to_owned())
        } else if picture_reading && again.is_none() {
            Some(
                crate::i18n::catalog::bots::NB_VAL_PICTURE_LOADING
                    .get()
                    .to_owned(),
            )
        } else {
            None
        };

        let ready = missing.is_none()
            && !trimmed.is_empty()
            && if exporting {
                export_path.is_some()
            } else {
                pick_opt.is_some()
            };
        let can_create = ready
            && !self.import_dialog.creating
            && !setup_blocked
            && has_agents
            && !picture_reading;

        let (old_initial, old_label) = if exporting {
            match &export_path {
                Some(path) => (
                    name_from_export_folder(path).map(|n| initial(&n)),
                    path.file_name()
                        .map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
                ),
                None => (None, text::OLD_BOT.get().to_owned()),
            }
        } else {
            match &pick_opt {
                Some(c) => (
                    Some(initial(&c.name)),
                    bot_import_app_label(c.app).to_owned(),
                ),
                None => (None, text::OLD_BOT.get().to_owned()),
            }
        };

        let face_label = |label: String| {
            div()
                .h(px(16.))
                .max_w_full()
                .truncate()
                .text_size(ui::TEXT_XS)
                .line_height(px(16.))
                .text_color(p.muted_foreground)
                .child(label)
        };
        let old_face = match old_initial {
            Some(i) => div()
                .size(px(72.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(16.))
                .bg(p.muted)
                .text_size(ui::TEXT_2XL)
                .font_weight(FontWeight::SEMIBOLD)
                .child(i),
            None => div()
                .size(px(72.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(16.))
                .border_1()
                .border_dashed()
                .border_color(p.input)
                .text_size(ui::TEXT_2XL)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.muted_foreground)
                .child("?"),
        };

        let right_face = if let Some(ref bot) = again {
            let cached_img = self.settings.avatar_cache.get(&bot.id).cloned();
            div()
                .w(px(112.))
                .flex()
                .flex_col()
                .items_center()
                .gap_1p5()
                .child(avatar::render(
                    &avatar::Avatar::of(bot),
                    cached_img,
                    &bot.name,
                    px(96.),
                    px(16.),
                    p,
                ))
                .child(face_label(bot.name.clone()))
        } else {
            div()
                .w(px(112.))
                .flex()
                .flex_col()
                .items_center()
                .gap_1p5()
                .child(self.import_dialog.picture.render_import_face_trigger(
                    Self::import_picture_mut,
                    p,
                    cx,
                ))
                .child(face_label(text::NEW_BOT_LABEL.get().to_owned()))
        };

        let hero = div()
            .debug_selector(|| "bot-import-hero".into())
            .h(px(128.))
            .flex()
            .items_center()
            .justify_center()
            .gap_3()
            .child(
                div()
                    .w(px(112.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1p5()
                    .child(old_face)
                    .child(face_label(old_label)),
            )
            .child(
                div().mb_5().child(
                    Icon::new(IconName::ArrowRight)
                        .size(px(20.))
                        .text_color(p.muted_foreground),
                ),
            )
            .child(right_face);

        let again_hint = again.as_ref().map(|bot| {
            div()
                .text_size(ui::TEXT_XS)
                .text_color(p.muted_foreground)
                .child(text::IMPORTED_BEFORE.format(&[("bot", &bot.name)]))
                .into_any_element()
        });
        let suggestion_row = render_bot_name_suggestion(
            "bot-import-suggestion",
            suggestion,
            again_hint,
            Self::take_name_suggestion,
            p,
            cx,
        );

        let name_input = self.import_dialog.name_input.clone();
        let intake_error = self.import_dialog.picture.intake_error().map(|err| {
            div()
                .id("bot-import-picture-error")
                .debug_selector(|| "bot-import-picture-error".into())
                .role(gpui::Role::Alert)
                .mt_1()
                .flex()
                .items_center()
                .gap_1p5()
                .text_size(ui::TEXT_XS)
                .text_color(p.destructive)
                .child(
                    Icon::new(IconName::CircleAlert)
                        .size(px(ui::ICON_MD))
                        .text_color(p.destructive),
                )
                .child(err.message())
        });
        let name_field = div()
            .flex()
            .flex_col()
            .children(name_input.map(|i| {
                div()
                    .text_size(ui::TEXT_LG)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(Input::new(&i).large())
            }))
            .children(intake_error)
            .child(suggestion_row);

        let body: AnyElement = if exporting {
            self.render_import_export_steps(p, cx).into_any_element()
        } else {
            self.render_import_sources(p, cx).into_any_element()
        };

        let runs_on_row = if again.is_none()
            && let Some(setup) = self.import_dialog.runs_on.as_ref()
        {
            let taken: Vec<String> = self
                .import_dialog
                .host_bots
                .iter()
                .map(|b| b.name.clone())
                .collect();
            Some(render_runs_on_picker(
                "import-bot",
                RunsOnVariant::Row,
                setup,
                Some(&name),
                &taken,
                false,
                Self::import_runs_on_mut,
                Self::on_import_update_host,
                p,
                cx,
            ))
        } else {
            None
        };

        let back_to_pick = self.import_dialog.view == ImportView::Export
            && !self.import_dialog.candidates.is_empty();
        let footer = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(ui::TEXT_XS)
                    .text_color(p.muted_foreground)
                    .child(match missing {
                        Some(m) => div().child(m).into_any_element(),
                        None if again.is_some() => div().into_any_element(),
                        None => div()
                            .id("bot-import-keys-stay")
                            .child(text::KEYS_STAY.get())
                            .tooltip(|w, cx| {
                                ui::tooltip_view("bot-import-keys", text::NEVER_COPIED.get(), w, cx)
                            })
                            .into_any_element(),
                    }),
            )
            .child(
                ui::ghost(
                    "bot-import-cancel",
                    if back_to_pick {
                        text::BACK.get()
                    } else {
                        text::CANCEL.get()
                    },
                )
                .small()
                .disabled(self.import_dialog.creating)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if back_to_pick {
                        this.import_dialog.view = ImportView::Pick;
                        this.import_dialog.typed = None;
                        cx.notify();
                    } else {
                        this.import_dialog.picture.cancel_running_generation();
                        cx.emit(super::Close);
                    }
                })),
            )
            .child(if let Some(bot) = again {
                let bot_name = bot.name;
                ui::primary(
                    "bot-import-update",
                    text::UPDATE_BOT.format(&[("bot", &cta_name(&bot_name))]),
                )
                .debug_selector(|| "bot-import-update".into())
                .small()
                .flex_none()
                .when(cta_name(&bot_name) != bot_name.trim(), |b| {
                    b.tooltip(text::UPDATE_BOT.format(&[("bot", &bot_name)]))
                })
                .disabled(self.import_dialog.creating || setup_blocked)
                .on_click(cx.listener(|this, _, window, cx| this.submit_import_in(window, cx)))
            } else {
                let idle_label = if trimmed.is_empty() {
                    text::CREATE.get().to_owned()
                } else {
                    text::CREATE_NAMED.format(&[("name", &cta_name(&trimmed))])
                };
                ui::button_with_reserved_label(
                    "bot-import-create",
                    idle_label,
                    text::CREATING.get(),
                    self.import_dialog.creating,
                )
                .primary()
                .debug_selector(|| "bot-import-create".into())
                .small()
                .flex_none()
                .when(cta_name(&trimmed) != trimmed, |b| {
                    b.tooltip(text::CREATE_NAMED.format(&[("name", &trimmed)]))
                })
                .disabled(!can_create)
                .on_click(cx.listener(|this, _, window, cx| this.submit_import_in(window, cx)))
            });

        div()
            .id("bots-import-view")
            .debug_selector(|| "bots-import-view".into())
            .relative()
            .w_full()
            .max_h(import_view_max_height(window.viewport_size()))
            .flex()
            .flex_col()
            .gap_4()
            .p_6()
            .capture_action(
                cx.listener(|this, _: &gpui_component::input::Paste, _, cx| {
                    if this
                        .import_dialog
                        .picture
                        .paste_image(Self::import_picture_mut, cx)
                    {
                        cx.stop_propagation();
                    }
                }),
            )
            .child(
                div().absolute().top_4().right_4().child(
                    Button::new("bot-import-close")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .accessibility_label(text::CLOSE.get())
                        .debug_selector(|| "bot-import-close".into())
                        .disabled(self.import_dialog.creating)
                        .on_click(cx.listener(|this, _, _, cx| {
                            if !this.import_dialog.creating {
                                this.import_dialog.picture.cancel_running_generation();
                                cx.emit(super::Close);
                            }
                        })),
                ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_2()
                    .text_center()
                    .child(
                        div()
                            .text_size(ui::TEXT_LG)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(text::TITLE.get()),
                    )
                    .child(
                        div()
                            .text_size(ui::TEXT_SM)
                            .text_color(p.muted_foreground)
                            .child(if exporting {
                                text::EXPORT_DESCRIPTION.get()
                            } else {
                                text::DESCRIPTION.get()
                            }),
                    ),
            )
            .child(
                div()
                    .id("bot-import-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(hero)
                    .child(name_field)
                    .children(
                        self.error
                            .clone()
                            .map(|e| ui::error_banner(p, crate::i18n::cached_notice(&e))),
                    )
                    .child(body)
                    .children(runs_on_row),
            )
            .child(footer)
    }

    /// Orca's `ImportBotSourceList`: "Bring over", the bots found, "Another app…" last.
    fn render_import_sources(&self, p: &ui::Palette, cx: &mut Context<Self>) -> gpui::Div {
        let cands = &self.import_dialog.candidates;
        let visible = self.filtered_import_candidates(cx);
        let picked = self.import_pick(cx).map(pick_key);
        let row = |id: SharedString, debug_sel: String, on: bool| {
            div()
                .id(id)
                .debug_selector(move || debug_sel.clone())
                .role(gpui::Role::Button)
                .tab_index(0)
                .flex()
                .items_center()
                .gap_2p5()
                .rounded(ui::RADIUS_LG)
                .px_2()
                .py_1p5()
                .cursor_pointer()
                .when(on, |d| d.bg(p.accent))
                .when(!on, |d| d.hover(|d| d.bg(p.accent.opacity(0.5))))
        };
        let tile = |t: String| {
            div()
                .size(px(28.))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(ui::RADIUS_LG)
                .bg(p.muted)
                .text_size(ui::TEXT_SM)
                .font_weight(FontWeight::SEMIBOLD)
                .child(t)
        };
        let words = |name: String, detail: String| {
            div()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .truncate()
                        .text_size(ui::TEXT_SM)
                        .font_weight(FontWeight::MEDIUM)
                        .child(name),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(ui::TEXT_XS)
                        .text_color(p.muted_foreground)
                        .child(detail),
                )
        };
        let mut rows = div()
            .id("bot-import-rows")
            .max_h(px(300.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_0p5()
            .rounded(ui::RADIUS_LG)
            .border_1()
            .border_color(p.border)
            .p_1();
        if visible.is_empty() && !cands.is_empty() {
            rows = rows.child(
                div()
                    .id("bot-import-no-match")
                    .debug_selector(|| "bot-import-no-match".into())
                    .px_2()
                    .py_3()
                    .text_center()
                    .text_size(ui::TEXT_XS)
                    .text_color(p.muted_foreground)
                    .child(text::NO_MATCH.get()),
            );
        }
        for (idx, c) in visible.into_iter().enumerate() {
            let key = pick_key(c);
            let on = picked.as_deref() == Some(key.as_str());
            let existing = find_imported_bot(
                &self.import_dialog.host_bots,
                &self.import_dialog.imported_sources,
                &c.path,
                self.import_dialog
                    .canonical_paths
                    .get(&c.path)
                    .map(String::as_str),
            );
            rows = rows.child(
                row(
                    format!("bot-import-pick-{idx}-{key}").into(),
                    format!("bot-import-pick-{}", c.name),
                    on,
                )
                .aria_selected(on)
                .child(tile(initial(&c.name)))
                .child(words(c.name.clone(), row_detail(c, existing)))
                .when(on, |d| {
                    d.child(
                        Icon::new(IconName::Check)
                            .size(px(16.))
                            .text_color(p.foreground),
                    )
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.import_dialog.picked = Some(key.clone());
                    this.import_dialog.typed = None;
                    cx.notify();
                })),
            );
        }
        rows = rows.child(
            row(
                "bot-import-other-app".into(),
                "bot-import-other-app".to_owned(),
                false,
            )
            .child(
                div()
                    .size(px(28.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(ui::RADIUS_LG)
                    .border_1()
                    .border_dashed()
                    .border_color(p.input)
                    .child(
                        Icon::new(IconName::Plus)
                            .size(px(14.))
                            .text_color(p.muted_foreground),
                    ),
            )
            .child(words(
                text::OTHER_APP.get().to_owned(),
                text::OTHER_APP_NOTE.get().to_owned(),
            ))
            .child(
                Icon::new(IconName::ChevronRight)
                    .size(px(16.))
                    .text_color(p.muted_foreground),
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.import_dialog.view = ImportView::Export;
                this.import_dialog.typed = None;
                cx.notify();
            })),
        );
        let count = if self.import_dialog.scanning {
            text::LOOKING.get().to_owned()
        } else {
            text::FOUND.format(&[("n", &cands.len().to_string())])
        };
        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .mb_2()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(ui::TEXT_SM)
                            .font_weight(FontWeight::MEDIUM)
                            .child(text::BRING_OVER.get()),
                    )
                    .child(
                        div()
                            .text_size(ui::TEXT_XS)
                            .text_color(p.muted_foreground)
                            .child(count),
                    ),
            )
            .when(cands.len() > FILTER_FROM, |d| {
                d.children(self.import_dialog.filter_input.clone().map(|i| {
                    div()
                        .debug_selector(|| "bot-import-filter".into())
                        .mb_2()
                        .child(
                            Input::new(&i)
                                .small()
                                .prefix(Icon::new(IconName::Search).size(px(14.))),
                        )
                }))
            })
            .child(rows)
    }

    /// Orca's `ImportBotExportFields`: send the old bot the message, then add the folder it made
    /// (and its reply).
    fn render_import_export_steps(&self, p: &ui::Palette, cx: &mut Context<Self>) -> gpui::Div {
        let copied = self.import_dialog.copied;
        let chosen = self.import_dialog.folder.is_some() || !self.import_dialog.files.is_empty();
        let circle = |n: usize, done: bool| {
            div()
                .mt(px(6.))
                .size(px(20.))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .border_1()
                .text_size(ui::TEXT_2XS)
                .font_weight(FontWeight::SEMIBOLD)
                .when(done, |d| {
                    d.border_color(p.primary)
                        .bg(p.primary)
                        .text_color(p.primary_foreground)
                        .child(Icon::new(IconName::Check).size(px(12.)))
                })
                .when(!done, |d| {
                    d.border_color(p.border)
                        .text_color(p.muted_foreground)
                        .child(n.to_string())
                })
        };
        let head = |title: &'static str| {
            div()
                .min_h(px(32.))
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .text_size(ui::TEXT_SM)
                        .font_weight(FontWeight::MEDIUM)
                        .child(title),
                )
        };
        let message_open = self.import_dialog.message_open;
        let step1 = div().flex().gap_2p5().child(circle(1, copied)).child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1p5()
                .child(
                    head(text::SEND_STEP.get()).child(
                        Button::new("bot-import-copy")
                            .debug_selector(|| "bot-import-copy".into())
                            .xsmall()
                            .when(copied, gpui_component::button::ButtonVariants::ghost)
                            .when(!copied, gpui_component::button::Button::outline)
                            .label(if copied {
                                text::COPIED.get()
                            } else {
                                text::COPY_MESSAGE.get()
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                    EXPORT_PROMPT.to_owned(),
                                ));
                                this.import_dialog.copied = true;
                                cx.notify();
                            })),
                    ),
                )
                .child(
                    div()
                        .id("bot-import-see-message")
                        .flex()
                        .items_center()
                        .gap_1()
                        .cursor_pointer()
                        .text_size(ui::TEXT_XS)
                        .text_color(p.muted_foreground)
                        .hover(|d| d.text_color(p.foreground))
                        .child(text::SEE_MESSAGE.get())
                        .child(
                            Icon::new(if message_open {
                                IconName::ChevronUp
                            } else {
                                IconName::ChevronDown
                            })
                            .size(px(12.)),
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.import_dialog.message_open = !this.import_dialog.message_open;
                            cx.notify();
                        })),
                )
                .when(message_open, |d| {
                    d.child(
                        div()
                            .rounded(ui::RADIUS_LG)
                            .border_1()
                            .border_color(p.border)
                            .px(px(10.))
                            .py_2()
                            .text_size(ui::TEXT_XS)
                            .text_color(p.muted_foreground)
                            .child(EXPORT_PROMPT),
                    )
                }),
        );
        let chip = |id: String, path: &std::path::Path, folder: bool, idx: Option<usize>| {
            let name = path.file_name().map_or_else(
                || path.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            );
            div()
                .flex()
                .items_center()
                .gap_2()
                .rounded(ui::RADIUS_LG)
                .border_1()
                .border_color(p.border)
                .py_1()
                .pr_1()
                .pl(px(10.))
                .text_size(ui::TEXT_XS)
                .child(
                    Icon::new(if folder {
                        IconName::Folder
                    } else {
                        IconName::File
                    })
                    .size(px(14.))
                    .text_color(p.muted_foreground),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(path.display().to_string()),
                )
                .child(
                    Button::new(SharedString::from(id))
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(IconName::X).size(px(12.)))
                        .accessibility_label(SharedString::from(
                            text::REMOVE_PATH.format(&[("name", &name)]),
                        ))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            match idx {
                                None => this.import_dialog.folder = None,
                                Some(i) if i < this.import_dialog.files.len() => {
                                    this.import_dialog.files.remove(i);
                                }
                                Some(_) => {}
                            }
                            cx.notify();
                        })),
                )
        };
        let mut drop_list = div()
            .id("bot-import-dropzone")
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                this.import_dialog
                    .add_export_paths(paths.paths().iter().cloned());
                cx.notify();
            }))
            .flex()
            .flex_col()
            .gap_1p5();
        if let Some(f) = &self.import_dialog.folder {
            drop_list = drop_list.child(chip("bot-import-remove-folder".into(), f, true, None));
        }
        for (i, f) in self.import_dialog.files.iter().enumerate() {
            drop_list = drop_list.child(chip(
                format!("bot-import-remove-file-{i}"),
                f,
                false,
                Some(i),
            ));
        }
        if chosen {
            // Keep the picker reachable after the first chip: the export folder often comes
            // after a loose file, or needs extra files next to it (DESK-2).
            drop_list = drop_list.child(
                div()
                    .id("bot-import-add-more")
                    .debug_selector(|| "bot-import-add-more".into())
                    .role(gpui::Role::Button)
                    .tab_index(0)
                    .self_start()
                    .cursor_pointer()
                    .text_size(ui::TEXT_XS)
                    .text_color(p.muted_foreground)
                    .hover(|d| d.text_color(p.foreground))
                    .focus_visible(|d| d.text_color(p.foreground).underline())
                    .child(misc_text::IMPORT_ADD_MORE.get())
                    .on_click(cx.listener(|_, _, _, cx| Self::pick_export_folder(cx))),
            );
        } else {
            drop_list = drop_list.child(
                div()
                    .rounded(ui::RADIUS_LG)
                    .border_1()
                    .border_dashed()
                    .border_color(p.input)
                    .px(px(10.))
                    .py(px(10.))
                    .flex()
                    .justify_center()
                    .gap_1()
                    .text_size(ui::TEXT_XS)
                    .text_color(p.muted_foreground)
                    .child(text::DROP_HINT.get())
                    .child(
                        div()
                            .id("bot-import-choose-folder")
                            .debug_selector(|| "bot-import-choose-folder".into())
                            .cursor_pointer()
                            .text_color(p.foreground)
                            .hover(gpui::Styled::underline)
                            .child(text::CHOOSE_FOLDER.get())
                            .on_click(cx.listener(|_, _, _, cx| Self::pick_export_folder(cx))),
                    ),
            );
        }
        let step2 = div().flex().gap_2p5().child(circle(2, chosen)).child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1p5()
                .child(head(text::ADD_STEP.get()))
                .child(drop_list)
                .when(chosen, |d| {
                    d.children(
                        self.import_dialog
                            .reply_input
                            .clone()
                            .map(|i| Textarea::new(&i).small()),
                    )
                }),
        );
        let none_found = self.import_dialog.view == ImportView::Pick;
        div()
            .flex()
            .flex_col()
            .gap_2()
            .when(none_found, |d| {
                d.child(
                    div()
                        .text_center()
                        .text_size(ui::TEXT_XS)
                        .text_color(p.muted_foreground)
                        .child(text::NONE_FOUND.get()),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(step1)
                    .child(step2),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_folder_names_the_bot() {
        assert_eq!(
            name_from_export_folder(std::path::Path::new("/Users/me/Downloads/sage-export")),
            Some("Sage".to_owned())
        );
        assert_eq!(
            name_from_export_folder(std::path::Path::new("/x/research_desk")),
            Some("Research desk".to_owned())
        );
        let k = export_kickoff("Sage", std::path::Path::new("/d/sage-export"), &[], "hi");
        assert!(k.contains("/d/sage-export") && k.ends_with("hi"));
    }

    #[gpui::test]
    fn export_paths_skip_duplicate_or_extra_directories(cx: &mut gpui::TestAppContext) {
        let dir1 = std::env::temp_dir().join(format!("krill-import-dir1-{}", std::process::id()));
        let dir2 = std::env::temp_dir().join(format!("krill-import-dir2-{}", std::process::id()));
        std::fs::create_dir_all(&dir1).unwrap();
        std::fs::create_dir_all(&dir2).unwrap();
        let file = dir1.join("notes.md");
        std::fs::write(&file, b"hello").unwrap();

        cx.update(|cx| {
            let mut dialog = ImportDialog::new(cx);
            dialog.add_export_paths([dir1.clone()]);
            assert_eq!(dialog.folder.as_ref(), Some(&dir1));
            assert!(dialog.files.is_empty());

            // Dropping/picking the same folder again or another folder must NOT append into files.
            dialog.add_export_paths([dir1.clone(), dir2.clone(), file.clone(), file.clone()]);
            assert_eq!(dialog.folder.as_ref(), Some(&dir1));
            assert_eq!(dialog.files, vec![file.clone()]);
        });

        std::fs::remove_file(&file).ok();
        std::fs::remove_dir(&dir1).ok();
        std::fs::remove_dir(&dir2).ok();
    }

    #[gpui::test]
    fn import_tab_accepts_suggested_name_and_surfaces_avatar_upload_errors(
        cx: &mut gpui::TestAppContext,
    ) {
        use std::sync::{Arc, Mutex};

        let dir = std::env::temp_dir().join(format!(
            "krill-import-tab-sage-export-{}",
            std::process::id()
        ));
        std::fs::remove_dir_all(&dir).ok();
        let export_dir = dir.join("sage-export");
        std::fs::create_dir_all(&export_dir).unwrap();

        let created_bot = BotConfig::new(
            BotId::new("sage").unwrap(),
            "Sage",
            "claude",
            1_700_000_000_000,
        )
        .unwrap();
        let created_rpc = created_bot.clone();
        let rpc: super::super::BotRpcCall = Arc::new(move |req| match req {
            BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(Vec::new())),
            BotRpcRequest::CreateBotV2(_) => Ok(BotRpcResponse::Bot(Box::new(created_rpc.clone()))),
            BotRpcRequest::UploadBotAvatar { .. } => Err("avatar upload rejected".to_owned()),
            _ => Ok(BotRpcResponse::Ok),
        });

        cx.update(|cx| {
            gpui_component::init(cx);
            crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
        });
        let emitted: Arc<Mutex<Vec<OpenBotHome>>> = Arc::new(Mutex::new(Vec::new()));
        let emitted_sub = emitted.clone();
        let (view, vcx) = cx.add_window_view(|_, cx| {
            let mut v = View::with_rpc(rpc, None, cx);
            v.screen = super::super::Screen::Import;
            v
        });
        vcx.update(|_, cx| {
            cx.subscribe(&view, move |_, ev: &OpenBotHome, _| {
                emitted_sub.lock().unwrap().push(ev.clone());
            })
            .detach();
        });
        vcx.simulate_resize(gpui::size(px(900.), px(780.)));
        vcx.run_until_parked();

        // Set export folder so the "Use Sage [Tab]" suggestion is active, then focus the scope
        // and press Tab: capture_key_down outside modal_focus_scope must accept the suggestion (R2A-18).
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.import_dialog.view = ImportView::Export;
                v.import_dialog.add_export_paths([export_dir.clone()]);
                v.focus.focus(window, cx);
                cx.notify();
            });
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("tab");
        vcx.run_until_parked();
        // DESK-2: with a folder chosen, the picker stays reachable as a compact link.
        assert!(vcx.debug_bounds("bot-import-add-more").is_some());
        assert!(vcx.debug_bounds("bot-import-choose-folder").is_none());
        vcx.update(|_, cx| {
            assert_eq!(
                view.read(cx).import_name(cx),
                "Sage",
                "Tab on Import screen must accept the suggested export-folder name"
            );
        });

        // Attach a custom PNG avatar and submit: UploadBotAvatar failure must surface (R2A-07).
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                let png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
                let img = Arc::new(gpui::Image::from_bytes(gpui::ImageFormat::Png, png.clone()));
                v.import_dialog.picture.custom = Some((png, img, None, "Your image".to_owned()));
                v.import_dialog.picture.showing_custom = true;
                v.create_imported_bot(cx);
            });
        });
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let v = view.read(cx);
            assert!(
                v.error
                    .as_deref()
                    .is_some_and(|e| e.contains("avatar upload rejected")),
                "UploadBotAvatar error must be surfaced on view.error, got {:?}",
                v.error
            );
        });
        let events = emitted.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].warning.as_deref(), Some("avatar upload rejected"));

        std::fs::remove_dir_all(&dir).ok();
    }

    #[gpui::test]
    fn switching_import_host_clears_filter_and_small_host_ignores_hidden_filter(
        cx: &mut gpui::TestAppContext,
    ) {
        use std::sync::Arc;

        let mk_cand = |name: &str| ExternalBotCandidate {
            app: ExternalBotSourceApp::Hermes,
            agent: "default".to_owned(),
            name: name.to_owned(),
            path: format!("/fake/{name}"),
            soul_preview: None,
        };
        let local_cands: Vec<ExternalBotCandidate> =
            (0..12).map(|i| mk_cand(&format!("Alpha{i}"))).collect();
        let remote_cands = vec![mk_cand("BetaOne"), mk_cand("BetaTwo")];

        let local_cands_rpc = local_cands.clone();
        let local_rpc: super::super::BotRpcCall = Arc::new(move |req| match req {
            BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(Vec::new())),
            BotRpcRequest::ImportExternalBots { .. } => Ok(BotRpcResponse::ImportedExternalBots {
                candidates: local_cands_rpc.clone(),
                imported: Vec::new(),
            }),
            BotRpcRequest::ListImportedSources => Ok(BotRpcResponse::ImportedSources(Vec::new())),
            _ => Ok(BotRpcResponse::Ok),
        });
        let remote_cands_rpc = remote_cands.clone();
        let remote_rpc: super::super::BotRpcCall = Arc::new(move |req| match req {
            BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(Vec::new())),
            BotRpcRequest::ImportExternalBots { .. } => Ok(BotRpcResponse::ImportedExternalBots {
                candidates: remote_cands_rpc.clone(),
                imported: Vec::new(),
            }),
            BotRpcRequest::ListImportedSources => Ok(BotRpcResponse::ImportedSources(Vec::new())),
            _ => Ok(BotRpcResponse::Ok),
        });

        cx.update(|cx| {
            gpui_component::init(cx);
            crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
        });
        let remote_host = HostId::Remote("studio".into());
        let (view, vcx) = cx.add_window_view(|_, cx| {
            let mut v = View::with_rpc(local_rpc.clone(), None, cx);
            v.screen = super::super::Screen::Import;
            let choices = vec![
                HostChoice {
                    id: HostId::Local,
                    label: "Local".into(),
                    rpc: local_rpc.clone(),
                },
                HostChoice {
                    id: remote_host.clone(),
                    label: "Studio".into(),
                    rpc: remote_rpc.clone(),
                },
            ];
            v.import_dialog.runs_on = Some(BotAgentSetup::from_hosts(
                choices,
                View::import_runs_on_mut,
                cx,
            ));
            v
        });
        vcx.simulate_resize(gpui::size(px(900.), px(780.)));
        vcx.run_until_parked();

        // Filter on the 12-candidate local host so only Alpha11 matches.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                let filter = v
                    .import_dialog
                    .filter_input
                    .clone()
                    .expect("filter_input initialized");
                filter.update(cx, |s, cx| s.set_value("Alpha11", window, cx));
            });
        });
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("bot-import-filter").is_some());
        assert!(vcx.debug_bounds("bot-import-pick-Alpha11").is_some());
        assert!(vcx.debug_bounds("bot-import-pick-Alpha0").is_none());

        // Switch import host to Studio (2 candidates): scan_import_host must clear filter_input
        // and show both remote candidates.
        let old_bot = BotConfig::new(BotId::new("old-local").unwrap(), "Old", "claude", 1).unwrap();
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.import_dialog.picked = Some("Hermes:default:/fake/Alpha11".to_owned());
                v.import_dialog.typed = Some("Typed on local".to_owned());
                v.import_dialog.host_bots = vec![old_bot.clone()];
                let setup = v.import_dialog.runs_on.as_mut().unwrap();
                setup.host_id = remote_host.clone();
                setup.host_is_local = false;
                setup.rpc = remote_rpc.clone();
                cx.notify();
            });
        });
        vcx.run_until_parked();
        vcx.read_entity(&view, |v, _| {
            // DESK-18: the previous host's pick, typed name and bot list are dropped.
            assert_ne!(
                v.import_dialog.picked.as_deref(),
                Some("Hermes:default:/fake/Alpha11")
            );
            assert_ne!(v.import_dialog.typed.as_deref(), Some("Typed on local"));
            assert!(
                !v.import_dialog.host_bots.iter().any(|b| b.id == old_bot.id),
                "host switch must not keep the previous host's bots"
            );
        });
        vcx.read_entity(&view, |v, cx| {
            assert!(
                v.import_dialog
                    .filter_input
                    .as_ref()
                    .unwrap()
                    .read(cx)
                    .value()
                    .is_empty(),
                "switching import host must clear filter_input"
            );
        });
        assert!(vcx.debug_bounds("bot-import-filter").is_none());
        assert!(vcx.debug_bounds("bot-import-pick-BetaOne").is_some());
        assert!(vcx.debug_bounds("bot-import-pick-BetaTwo").is_some());

        // Defensive guard: even if filter_input is non-empty when candidates <= FILTER_FROM,
        // the hidden filter must be ignored so candidates remain visible.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                let filter = v.import_dialog.filter_input.clone().unwrap();
                filter.update(cx, |s, cx| s.set_value("no-match", window, cx));
            });
        });
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("bot-import-pick-BetaOne").is_some());
        assert!(vcx.debug_bounds("bot-import-pick-BetaTwo").is_some());
    }

    #[gpui::test]
    fn import_dialog_render_does_not_retrigger_placeholder_notifications_and_syncs_language(
        cx: &mut gpui::TestAppContext,
    ) {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        cx.update(|cx| {
            gpui_component::init(cx);
            crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
        });
        let orig_lang = crate::i18n::language();
        cx.update(|cx| crate::i18n::set_language(crate::i18n::Language::En, cx));

        let cand = ExternalBotCandidate {
            app: ExternalBotSourceApp::OpenClaw,
            agent: "claude".to_owned(),
            name: "Scout".to_owned(),
            path: "/tmp/scout".to_owned(),
            soul_preview: Some("Helps with triage".to_owned()),
        };
        let rpc: super::super::BotRpcCall = Arc::new(move |req| match req {
            BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(Vec::new())),
            BotRpcRequest::ImportExternalBots { dry_run: true, .. } => {
                Ok(BotRpcResponse::ImportedExternalBots {
                    candidates: vec![cand.clone()],
                    imported: Vec::new(),
                })
            }
            _ => Ok(BotRpcResponse::Ok),
        });

        let (view, vcx) = cx.add_window_view(|_, cx| {
            let mut v = View::with_rpc(rpc, None, cx);
            v.open_import(cx);
            v
        });
        vcx.simulate_resize(gpui::size(px(800.), px(700.)));
        vcx.run_until_parked();

        let notify_count = Arc::new(AtomicUsize::new(0));
        let notify_cap = Arc::clone(&notify_count);
        vcx.update(|_, cx| {
            let name_input = view
                .read(cx)
                .import_dialog
                .name_input
                .clone()
                .expect("name_input initialized");
            cx.observe(&name_input, move |_, _| {
                notify_cap.fetch_add(1, Ordering::SeqCst);
            })
            .detach();
        });

        // Calling sync_import_name repeatedly while placeholder text is unchanged must NOT notify
        // `name_input` (an unconditional `set_placeholder` would trigger redraws every frame).
        for _ in 0..3 {
            vcx.update(|window, cx| {
                view.update(cx, |v, cx| v.sync_import_name(window, cx));
            });
            vcx.run_until_parked();
        }
        assert_eq!(
            notify_count.load(Ordering::SeqCst),
            0,
            "unchanged sync_import_name calls must not notify name_input via set_placeholder"
        );

        // Runtime language switch must update name, reply, and filter placeholders, notifying once.
        vcx.update(|window, cx| {
            crate::i18n::set_language(crate::i18n::Language::Ko, cx);
            view.update(cx, |v, cx| {
                v.ensure_import_dialog_inputs(window, cx);
                v.sync_import_name(window, cx);
            });
        });
        vcx.run_until_parked();

        vcx.read_entity(&view, |v, cx| {
            let name_ph = v
                .import_dialog
                .name_input
                .as_ref()
                .unwrap()
                .read(cx)
                .presentation()
                .placeholder()
                .to_string();
            let reply_ph = v
                .import_dialog
                .reply_input
                .as_ref()
                .unwrap()
                .read(cx)
                .presentation()
                .placeholder()
                .to_string();
            let filter_ph = v
                .import_dialog
                .filter_input
                .as_ref()
                .unwrap()
                .read(cx)
                .presentation()
                .placeholder()
                .to_string();
            assert_eq!(name_ph, text::NAME_PLACEHOLDER.get());
            assert_eq!(reply_ph, text::REPLY_PLACEHOLDER.get());
            assert_eq!(filter_ph, text::FILTER.get());
        });
        assert_eq!(
            notify_count.load(Ordering::SeqCst),
            1,
            "language change should update name_input placeholder exactly once"
        );

        // Repeated renders after language switch remain quiet (no further notifications).
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.sync_import_name(window, cx));
        });
        vcx.run_until_parked();
        assert_eq!(
            notify_count.load(Ordering::SeqCst),
            1,
            "subsequent sync_import_name calls after language switch must not re-notify"
        );

        cx.update(|cx| crate::i18n::set_language(orig_lang, cx));
    }

    /// BOTS-2: Updating an already-imported bot from the import dialog emits `OpenBotHome` with
    /// `bot: Some(...)` and `as_draft: true`, while creating a new imported bot emits `bot: Some`
    /// and `as_draft: false`.
    #[gpui::test]
    fn bots2_import_dialog_emits_open_bot_home_with_bot_config_and_draft_flag(
        cx: &mut gpui::TestAppContext,
    ) {
        use std::sync::{Arc, Mutex};

        let existing = BotConfig::new(
            BotId::new("existing-bot").unwrap(),
            "Existing",
            "claude",
            1_700_000_000_000,
        )
        .unwrap();
        let created = BotConfig::new(
            BotId::new("imported-bot").unwrap(),
            "Imported",
            "claude",
            1_700_000_000_001,
        )
        .unwrap();
        let candidate = ExternalBotCandidate {
            app: ExternalBotSourceApp::Hermes,
            agent: "default".to_owned(),
            name: "Imported".to_owned(),
            path: "/fake/hermes-src".to_owned(),
            soul_preview: None,
        };
        let imported_src = (candidate.path.clone(), existing.id.clone());

        let candidate_for_rpc = candidate.clone();
        let existing_for_rpc = existing.clone();
        let created_for_rpc = created.clone();
        let imported_src_for_rpc = imported_src.clone();
        let rpc: super::super::BotRpcCall = Arc::new(move |req| match req {
            BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(vec![existing_for_rpc.clone()])),
            BotRpcRequest::ImportExternalBots { .. } => Ok(BotRpcResponse::ImportedExternalBots {
                candidates: vec![candidate_for_rpc.clone()],
                imported: vec![created_for_rpc.clone()],
            }),
            BotRpcRequest::ListImportedSources => Ok(BotRpcResponse::ImportedSources(vec![
                imported_src_for_rpc.clone(),
            ])),
            BotRpcRequest::CreateBotV2(_) | BotRpcRequest::ImportExternalBotCopy { .. } => {
                Ok(BotRpcResponse::Bot(Box::new(created_for_rpc.clone())))
            }
            _ => Ok(BotRpcResponse::Ok),
        });

        cx.update(|cx| {
            gpui_component::init(cx);
            crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
        });
        let events: Arc<Mutex<Vec<OpenBotHome>>> = Arc::new(Mutex::new(Vec::new()));
        let events_sub = Arc::clone(&events);
        let (view, vcx) = cx.add_window_view(|_, cx| {
            let mut v = View::with_rpc(rpc.clone(), None, cx);
            v.bots = vec![existing.clone()];
            v.screen = super::super::Screen::Import;
            v.import_dialog.runs_on = Some(BotAgentSetup::from_hosts(
                vec![HostChoice {
                    id: HostId::Local,
                    label: "Local".into(),
                    rpc: rpc.clone(),
                }],
                View::import_runs_on_mut,
                cx,
            ));
            v
        });
        vcx.update(|_, cx| {
            cx.subscribe(&view, move |_, ev: &OpenBotHome, _| {
                events_sub.lock().unwrap().push(ev.clone());
            })
            .detach();
        });
        vcx.simulate_resize(gpui::size(px(900.), px(780.)));
        vcx.run_until_parked();

        // 1. Blank name with `imported_before` updates existing bot with `as_draft: true`.
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.import_dialog.host_bots = vec![existing.clone()];
                v.import_dialog.imported_sources = vec![imported_src.clone()];
                v.import_dialog.candidates = vec![candidate.clone()];
                v.import_dialog.picked = Some(pick_key(&candidate));
                v.import_dialog.typed = None;
                v.submit_import_or_update(cx);
            });
        });
        vcx.run_until_parked();
        {
            let got = events.lock().unwrap();
            assert_eq!(got.len(), 1);
            assert_eq!(got[0].bot_id, existing.id);
            assert!(got[0].as_draft, "existing bot update must stage as_draft");
            assert_eq!(
                got[0].bot.as_ref().map(|b| b.id.clone()),
                Some(existing.id.clone())
            );
            assert!(got[0].kickoff.is_some());
        }

        // 2. Non-empty name creates a new imported bot with `bot: Some` and `as_draft: false`.
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.screen = super::super::Screen::Import;
                v.import_dialog.typed = Some("Imported".to_owned());
                v.submit_import_or_update(cx);
            });
        });
        vcx.run_until_parked();
        {
            let got = events.lock().unwrap();
            assert_eq!(got.len(), 2);
            assert_eq!(got[1].bot_id, created.id);
            assert!(!got[1].as_draft, "new imported bot keeps kickoff execution");
            assert_eq!(
                got[1].bot.as_ref().map(|b| b.id.clone()),
                Some(created.id.clone())
            );
        }
    }

    #[gpui::test]
    fn host_target_change_resets_import_dialog_creating_flag_so_escape_closes(
        cx: &mut gpui::TestAppContext,
    ) {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let rpc: super::super::BotRpcCall = Arc::new(|_| Ok(BotRpcResponse::Ok));
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
        });
        let closed = Arc::new(AtomicUsize::new(0));
        let closed_sub = Arc::clone(&closed);
        let (view, vcx) = cx.add_window_view(|window, cx| {
            let mut v = View::with_rpc(rpc, None, cx);
            v.screen = super::super::Screen::Import;
            window.focus(&v.focus, cx);
            v
        });
        vcx.update(|_, cx| {
            cx.subscribe(&view, move |_, _: &super::super::Close, _| {
                closed_sub.fetch_add(1, Ordering::SeqCst);
            })
            .detach();
        });
        vcx.run_until_parked();

        // Simulate in-flight import creation/scan + topic read, then trigger a host target change.
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.import_dialog.creating = true;
                v.import_dialog.scanning = true;
                v.import_dialog.scan_task = Some(cx.spawn(async move |_, _| {
                    std::future::pending::<()>().await;
                }));
                v.import_create_task = Some(cx.spawn(async move |_, _| {
                    std::future::pending::<()>().await;
                }));
                v.soul_memory.topic_loading = true;
                v.topic_read_task = Some(cx.spawn(async move |_, _| {
                    std::future::pending::<()>().await;
                }));
                v.rpc_is_mock = false;
                v.set_host_target(HostId::Remote("host-reconnected".into()), None, Vec::new(), cx);
                assert!(
                    !v.import_dialog.creating,
                    "set_host_target must clear import_dialog.creating when cancelling import_create_task"
                );
                assert!(
                    !v.import_dialog.scanning,
                    "set_host_target must clear import_dialog.scanning"
                );
                assert!(
                    v.import_dialog.scan_task.is_none(),
                    "set_host_target must cancel import_dialog.scan_task"
                );
                assert!(
                    !v.soul_memory.topic_loading,
                    "set_host_target must clear soul_memory.topic_loading"
                );
            });
        });
        vcx.run_until_parked();

        // Escape must now close the import modal instead of being permanently locked out.
        vcx.update(|window, cx| {
            let focus = view.read(cx).focus.clone();
            window.focus(&focus, cx);
        });
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        assert_eq!(
            closed.load(Ordering::SeqCst),
            1,
            "Escape must emit Close after host target change clears import_dialog.creating"
        );
    }

    #[test]
    fn cta_name_elides_long_bot_names_only() {
        assert_eq!(cta_name("  Sage  "), "Sage");
        let exact: String = "a".repeat(CTA_NAME_MAX_CHARS);
        assert_eq!(cta_name(&exact), exact);
        let long = "Research desk for the quarterly planning group";
        let shown = cta_name(long);
        assert!(shown.ends_with('…'), "{shown}");
        assert!(shown.chars().count() <= CTA_NAME_MAX_CHARS, "{shown}");
        // Multi-byte names are cut on char boundaries.
        let ko = "가".repeat(40);
        assert_eq!(cta_name(&ko).chars().count(), CTA_NAME_MAX_CHARS);
    }

    #[test]
    fn import_view_height_never_exceeds_the_window_modal_frame() {
        for (w, h) in [(900., 600.), (1200., 700.), (1400., 1200.), (500., 300.)] {
            let viewport = gpui::size(px(w), px(h));
            let max = import_view_max_height(viewport);
            assert!(max <= px(760.), "{w}x{h}: {max:?}");
            assert!(
                max <= ui::page_modal_size(viewport).height - IMPORT_FRAME_BORDER,
                "{w}x{h}: {max:?} must fit inside the bordered modal frame (DESK-2)"
            );
        }
        // Short windows (< ~824px) get less than Orca's 760px so the footer stays visible.
        assert!(import_view_max_height(gpui::size(px(900.), px(700.))) < px(760.));
    }

    /// DESK-2/18: a marked Korean syllable in the name field counts as the name before it is
    /// committed (Create instead of Update, never overwritten by the pick sync), submitting
    /// commits it, and a still-decoding picture blocks Create.
    #[gpui::test]
    fn import_name_follows_ime_preedit_and_picture_reading_blocks_create(
        cx: &mut gpui::TestAppContext,
    ) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, Mutex};

        let existing = BotConfig::new(
            BotId::new("existing-bot").unwrap(),
            "Existing",
            "claude",
            1_700_000_000_000,
        )
        .unwrap();
        let created = BotConfig::new(
            BotId::new("imported-bot").unwrap(),
            "Imported",
            "claude",
            1_700_000_000_001,
        )
        .unwrap();
        let candidate = ExternalBotCandidate {
            app: ExternalBotSourceApp::Hermes,
            agent: "default".to_owned(),
            name: "Imported".to_owned(),
            path: "/fake/hermes-ime".to_owned(),
            soul_preview: None,
        };
        let imported_src = (candidate.path.clone(), existing.id.clone());
        let creates = Arc::new(AtomicUsize::new(0));

        let candidate_rpc = candidate.clone();
        let existing_rpc = existing.clone();
        let created_rpc = created.clone();
        let imported_src_rpc = imported_src.clone();
        let creates_rpc = creates.clone();
        let rpc: super::super::BotRpcCall = Arc::new(move |req| match req {
            BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(vec![existing_rpc.clone()])),
            BotRpcRequest::ImportExternalBots { .. } => Ok(BotRpcResponse::ImportedExternalBots {
                candidates: vec![candidate_rpc.clone()],
                imported: vec![created_rpc.clone()],
            }),
            BotRpcRequest::ListImportedSources => Ok(BotRpcResponse::ImportedSources(vec![
                imported_src_rpc.clone(),
            ])),
            BotRpcRequest::CreateBotV2(_) | BotRpcRequest::ImportExternalBotCopy { .. } => {
                creates_rpc.fetch_add(1, Ordering::SeqCst);
                Ok(BotRpcResponse::Bot(Box::new(created_rpc.clone())))
            }
            _ => Ok(BotRpcResponse::Ok),
        });

        cx.update(|cx| {
            gpui_component::init(cx);
            crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
        });
        let events: Arc<Mutex<Vec<OpenBotHome>>> = Arc::new(Mutex::new(Vec::new()));
        let events_sub = Arc::clone(&events);
        let (view, vcx) = cx.add_window_view(|_, cx| {
            let mut v = View::with_rpc(rpc.clone(), None, cx);
            v.bots = vec![existing.clone()];
            v.screen = super::super::Screen::Import;
            v.import_dialog.runs_on = Some(BotAgentSetup::from_hosts(
                vec![HostChoice {
                    id: HostId::Local,
                    label: "Local".into(),
                    rpc: rpc.clone(),
                }],
                View::import_runs_on_mut,
                cx,
            ));
            v
        });
        vcx.update(|_, cx| {
            cx.subscribe(&view, move |_, ev: &OpenBotHome, _| {
                events_sub.lock().unwrap().push(ev.clone());
            })
            .detach();
        });
        vcx.simulate_resize(gpui::size(px(900.), px(780.)));
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.import_dialog.picked = Some(pick_key(&candidate));
                v.import_dialog.typed = None;
                cx.notify();
            });
        });
        vcx.run_until_parked();
        // Re-importing an unchanged pick offers "Update <bot>".
        assert!(vcx.debug_bounds("bot-import-update").is_some());

        let input = vcx.update(|_, cx| view.read(cx).import_dialog.name_input.clone().unwrap());
        vcx.update(|window, cx| {
            input.update(cx, |s, cx| {
                s.focus(window, cx);
                gpui::EntityInputHandler::replace_and_mark_text_in_range(
                    s, None, "새", None, window, cx,
                );
            });
        });
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            assert_eq!(view.read(cx).import_name(cx), "새");
            assert_eq!(
                input.read(cx).value().as_ref(),
                "새",
                "re-render must not overwrite the marked syllable with the pick's name"
            );
        });
        assert!(vcx.debug_bounds("bot-import-create").is_some());
        assert!(vcx.debug_bounds("bot-import-update").is_none());

        // A picture still decoding blocks Create (it would silently fall back to the mascot).
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.import_dialog.picture.set_reading_for_test(true);
                v.submit_import_in(window, cx);
            });
        });
        vcx.run_until_parked();
        assert_eq!(creates.load(Ordering::SeqCst), 0);
        assert!(events.lock().unwrap().is_empty());
        vcx.update(|window, cx| {
            let v = view.read(cx);
            assert_eq!(
                v.import_dialog.typed.as_deref(),
                Some("새"),
                "submit commits"
            );
            assert!(!crate::jump::entity_input_is_composing(&input, window, cx));
        });

        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.import_dialog.picture.set_reading_for_test(false);
                v.submit_import_in(window, cx);
            });
        });
        vcx.run_until_parked();
        assert_eq!(creates.load(Ordering::SeqCst), 1);
        let got = events.lock().unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].bot_id, created.id);
        assert!(!got[0].as_draft, "a new name creates, it does not update");
    }
}
