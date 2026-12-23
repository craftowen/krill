//! Lightweight bot display/view types shared between settings, sidebar, and bot views.

use std::collections::BTreeSet;

use krill_proto::bots::{BotConfig, BotId};
use serde::{Deserialize, Serialize};

use crate::i18n::catalog::bots as text;
use crate::tab_color::TabColor;

/// Orca `BOT_SIDEBAR_SORT_CHOICES`: ids and meanings match the projects' Sort by.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotSidebarSort {
    /// The saved order. New bots go on top.
    #[default]
    Manual,
    /// "Agent Activity": bots that need you, then most recent activity.
    Smart,
    Recent,
    Name,
}

impl BotSidebarSort {
    pub const ALL: [Self; 4] = [Self::Manual, Self::Smart, Self::Recent, Self::Name];

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Manual => text::SBO_SORT_MANUAL.get(),
            Self::Smart => text::SBO_SORT_SMART.get(),
            Self::Recent => text::SBO_SORT_RECENT.get(),
            Self::Name => text::SBO_SORT_NAME.get(),
        }
    }

    #[must_use]
    pub fn description(self) -> Option<&'static str> {
        match self {
            Self::Manual => Some(text::SBO_SORT_MANUAL_DESC.get()),
            Self::Smart => Some(text::SBO_SORT_SMART_DESC.get()),
            Self::Recent | Self::Name => None,
        }
    }
}

/// Orca `BotSidebarView`: how this computer's bots list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BotSidebarView {
    pub sort: BotSidebarSort,
    pub hide_paused: bool,
    /// A bot's worker lines with nothing running drop off, as the projects' Hide sleeping.
    pub hide_sleeping_workers: bool,
    /// Selected bots to show (`"<host_key>:<bot_id>"`). Empty means all bots are shown.
    pub selected_bots: BTreeSet<String>,
    /// Collapsed sidebar folders (`"<host_key>:<folder_id>"`).
    pub collapsed_folders: BTreeSet<String>,
}

impl BotSidebarView {
    /// Stable persistence key for `(host_key, bot_id)`.
    #[must_use]
    pub fn bot_filter_key(host_key: &str, bot_id: &str) -> String {
        format!("{host_key}:{bot_id}")
    }

    /// Stable persistence key for `(host_key, folder_id)`.
    #[must_use]
    pub fn folder_key(host_key: &str, folder_id: &str) -> String {
        format!("{host_key}:{folder_id}")
    }

    /// Whether a specific `(host_key, folder_id)` is collapsed.
    #[must_use]
    pub fn is_folder_collapsed(&self, host_key: &str, folder_id: &str) -> bool {
        self.collapsed_folders
            .contains(&Self::folder_key(host_key, folder_id))
    }

    /// Toggles collapsed state for `(host_key, folder_id)`, returning the new collapsed value.
    pub fn toggle_folder_collapsed(&mut self, host_key: &str, folder_id: &str) -> bool {
        let key = Self::folder_key(host_key, folder_id);
        if self.collapsed_folders.remove(&key) {
            false
        } else {
            self.collapsed_folders.insert(key);
            true
        }
    }

    /// Explicitly sets collapsed state for `(host_key, folder_id)`.
    pub fn set_folder_collapsed(&mut self, host_key: &str, folder_id: &str, collapsed: bool) {
        let key = Self::folder_key(host_key, folder_id);
        if collapsed {
            self.collapsed_folders.insert(key);
        } else {
            self.collapsed_folders.remove(&key);
        }
    }

    /// Whether a specific `(host_key, bot_id)` is explicitly checked in `selected_bots`.
    #[must_use]
    pub fn is_bot_selected(&self, host_key: &str, bot_id: &str) -> bool {
        self.selected_bots
            .contains(&Self::bot_filter_key(host_key, bot_id))
    }

    /// Whether a specific `(host_key, bot_id)` passes the bot selection filter.
    #[must_use]
    pub fn contains_bot(&self, host_key: &str, bot_id: &str) -> bool {
        self.selected_bots.is_empty() || self.is_bot_selected(host_key, bot_id)
    }

    /// Toggles `(host_key, bot_id)` in `selected_bots`.
    pub fn toggle_bot(&mut self, host_key: &str, bot_id: &str) {
        let key = Self::bot_filter_key(host_key, bot_id);
        if !self.selected_bots.remove(&key) {
            self.selected_bots.insert(key);
        }
    }

    /// Clears `selected_bots` so all bots are shown.
    pub fn clear_selected_bots(&mut self) {
        self.selected_bots.clear();
    }

    /// Whether the bot selection filter is active.
    #[must_use]
    pub fn has_bot_filter(&self) -> bool {
        !self.selected_bots.is_empty()
    }

    /// How many options differ from the default, for the button's badge.
    #[must_use]
    pub fn active_filters(&self) -> usize {
        usize::from(self.hide_paused)
            + usize::from(self.hide_sleeping_workers)
            + usize::from(!self.selected_bots.is_empty())
    }
}

/// Maps a bot's saved avatar color hex or name to a semantic [`TabColor`].
#[must_use]
pub fn parse_avatar_color(raw: Option<&str>) -> Option<TabColor> {
    let trimmed = raw?.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.as_str() {
        "purple" | "#a855f7" | "#8b5cf6" | "#c9b8e8" => Some(TabColor::Purple),
        "pink" | "#ec4899" | "#f4c4cf" => Some(TabColor::Pink),
        "red" | "#ef4444" => Some(TabColor::Red),
        "orange" | "#f97316" | "#f8cfa8" => Some(TabColor::Orange),
        "yellow" | "#eab308" | "#f6e3a1" => Some(TabColor::Yellow),
        "green" | "#22c55e" | "#c5dfb5" => Some(TabColor::Green),
        "teal" | "#14b8a6" | "#06b6d4" | "#b5e3d8" => Some(TabColor::Teal),
        "gray" | "grey" | "#9ca3af" | "#6b7280" | "#ffffff" | "#8fa3b8" | "#3a3f4b" | "#1f2126" => {
            Some(TabColor::Gray)
        }
        _ => Some(TabColor::Blue),
    }
}

/// Lightweight UI identity cached for sessions owned by a bot (shown in tabs & sidebar rows).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotSessionMeta {
    pub bot_id: BotId,
    pub bot_name: String,
    pub emoji: Option<String>,
    pub avatar_color: Option<String>,
}

impl BotSessionMeta {
    /// Builds display metadata from a [`BotConfig`].
    #[must_use]
    pub fn from_bot(bot: &BotConfig) -> Self {
        Self {
            bot_id: bot.id.clone(),
            bot_name: bot.name.clone(),
            emoji: bot
                .emoji
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            avatar_color: bot
                .avatar_color
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
        }
    }

    /// Formats `<emoji> <bot_name>` when emoji is set, or `<bot_name>` otherwise.
    #[must_use]
    pub fn display_prefix(&self) -> String {
        match self
            .emoji
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(emoji) => format!("{emoji} {}", self.bot_name),
            None => self.bot_name.clone(),
        }
    }

    /// Resolves the mapped semantic [`TabColor`] if a known hex/name is set.
    #[must_use]
    pub fn tab_color(&self) -> Option<TabColor> {
        parse_avatar_color(self.avatar_color.as_deref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_avatar_color_accepts_all_orca_palette_swatches() {
        let orca_swatches = [
            ("#b3dbf4", TabColor::Blue),
            ("#ffffff", TabColor::Gray),
            ("#c9b8e8", TabColor::Purple),
            ("#f4c4cf", TabColor::Pink),
            ("#f8cfa8", TabColor::Orange),
            ("#f6e3a1", TabColor::Yellow),
            ("#c5dfb5", TabColor::Green),
            ("#b5e3d8", TabColor::Teal),
            ("#8fa3b8", TabColor::Gray),
            ("#3a3f4b", TabColor::Gray),
            ("#1f2126", TabColor::Gray),
        ];
        for (hex, expected) in orca_swatches {
            assert_eq!(
                parse_avatar_color(Some(hex)),
                Some(expected),
                "Orca avatar background swatch {hex} must map to {expected:?} (BOTS-25)"
            );
        }
        assert_eq!(parse_avatar_color(Some("   ")), None);
        assert_eq!(parse_avatar_color(None), None);
    }
}
