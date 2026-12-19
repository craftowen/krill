//! Dynamic community plugin app themes (`data` tier): synthesizes a 40-token [`Palette`]
//! from validated CSS hex tokens, derives omitted surface/chrome tokens ergonomically, and
//! enforces WCAG AA 4.5:1 (text) / 3.0:1 (focus ring) contrast with automatic fallback.

use std::collections::BTreeMap;
use std::sync::{OnceLock, RwLock};

use gpui::Hsla;
use krill_proto::plugins::manifest::{ThemeBase, parse_hex_color};
use krill_proto::plugins::rpc::ResolvedPluginAppTheme;

use super::app_themes::MIDNIGHT;
use super::theme::{LIGHT, Palette, color_mix, rgba_bytes};

/// Selection value prefix persisted in `settings.toml` (`plugin:<plugin_key>:<theme_id>`).
pub const PLUGIN_APP_THEME_PREFIX: &str = "plugin:";

/// Hard upper bound on leaked unique dynamic palettes across process lifetime (64 * ~640B ≈ 40 KiB).
const MAX_INTERNED_PALETTES: usize = 64;

/// Cached active plugin app theme entry with its synthesized, WCAG-checked [`Palette`].
#[derive(Debug, Clone)]
pub struct PluginAppThemeEntry {
    pub plugin_key: String,
    pub theme_id: String,
    pub selection_key: String,
    pub title: String,
    pub base: ThemeBase,
    pub palette: Palette,
    pub warnings: Vec<String>,
}

type InternedPaletteList = Vec<([u8; 160], &'static Palette)>;

static ACTIVE_PLUGIN_THEMES: OnceLock<RwLock<Vec<PluginAppThemeEntry>>> = OnceLock::new();
static INTERNED_PALETTES: OnceLock<RwLock<InternedPaletteList>> = OnceLock::new();

fn themes_store() -> &'static RwLock<Vec<PluginAppThemeEntry>> {
    ACTIVE_PLUGIN_THEMES.get_or_init(|| RwLock::new(Vec::new()))
}

fn interned_store() -> &'static RwLock<InternedPaletteList> {
    INTERNED_PALETTES.get_or_init(|| RwLock::new(Vec::new()))
}

/// Replaces the set of active plugin app themes whenever the daemon snapshot refreshes.
pub fn set_plugin_app_themes(resolved: &[ResolvedPluginAppTheme]) {
    let entries: Vec<PluginAppThemeEntry> = resolved
        .iter()
        .map(|item| {
            let (palette, mut warnings) = build_palette_from_tokens(item.base, &item.tokens);
            warnings.extend(item.warnings.iter().cloned());
            PluginAppThemeEntry {
                plugin_key: item.plugin_key.clone(),
                theme_id: item.theme_id.clone(),
                selection_key: item.selection_key.clone(),
                title: item.title.clone(),
                base: item.base,
                palette,
                warnings,
            }
        })
        .collect();
    if let Ok(mut guard) = themes_store().write() {
        *guard = entries;
    }
}

/// Returns all currently active plugin app themes.
#[must_use]
pub fn plugin_app_themes() -> Vec<PluginAppThemeEntry> {
    themes_store()
        .read()
        .map(|guard| guard.clone())
        .unwrap_or_default()
}

/// Resolves an active plugin app theme selection key (`plugin:<plugin_key>:<theme_id>`)
/// into a stable `&'static Palette` matching `want_dark`. Returns `None` if absent or disabled.
#[must_use]
pub fn resolve_plugin_palette(selection_key: &str, want_dark: bool) -> Option<&'static Palette> {
    let trimmed = selection_key.trim();
    if trimmed.is_empty() {
        return None;
    }
    let palette = themes_store().read().ok().and_then(|guard| {
        guard
            .iter()
            .find(|e| {
                e.selection_key.eq_ignore_ascii_case(trimmed)
                    && ((e.base == ThemeBase::Dark) == want_dark)
            })
            .map(|e| e.palette)
    })?;
    intern_palette(&palette)
}

fn intern_palette(palette: &Palette) -> Option<&'static Palette> {
    let fp = palette_fingerprint(palette);
    if let Ok(guard) = interned_store().read()
        && let Some((_, ptr)) = guard.iter().find(|(key, _)| *key == fp)
    {
        return Some(*ptr);
    }
    let mut guard = interned_store().write().ok()?;
    if let Some((_, ptr)) = guard.iter().find(|(key, _)| *key == fp) {
        return Some(*ptr);
    }
    if guard.len() >= MAX_INTERNED_PALETTES {
        return None;
    }
    let leaked: &'static Palette = Box::leak(Box::new(*palette));
    guard.push((fp, leaked));
    Some(leaked)
}

fn palette_fingerprint(p: &Palette) -> [u8; 160] {
    let colors: [Hsla; 40] = [
        p.background,
        p.editor_surface,
        p.foreground,
        p.card,
        p.card_foreground,
        p.popover,
        p.popover_foreground,
        p.primary,
        p.primary_foreground,
        p.secondary,
        p.secondary_foreground,
        p.muted,
        p.muted_foreground,
        p.accent,
        p.accent_foreground,
        p.destructive,
        p.destructive_foreground,
        p.border,
        p.input,
        p.ring,
        p.sidebar,
        p.sidebar_foreground,
        p.sidebar_primary,
        p.sidebar_primary_foreground,
        p.sidebar_accent,
        p.sidebar_accent_foreground,
        p.sidebar_border,
        p.sidebar_ring,
        p.worktree_sidebar,
        p.worktree_sidebar_foreground,
        p.worktree_sidebar_accent,
        p.worktree_sidebar_border,
        p.success,
        p.warning,
        p.warning_foreground,
        p.agent_question,
        p.unread,
        p.preserve,
        p.split_divider,
        p.split_divider_strong,
    ];
    let mut out = [0u8; 160];
    for (idx, hsla) in colors.iter().enumerate() {
        let rgba = hsla.to_rgb();
        let base = idx * 4;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped 0..=255 channel byte"
        )]
        let bytes = [
            (rgba.r * 255.0).round().clamp(0.0, 255.0) as u8,
            (rgba.g * 255.0).round().clamp(0.0, 255.0) as u8,
            (rgba.b * 255.0).round().clamp(0.0, 255.0) as u8,
            (rgba.a * 255.0).round().clamp(0.0, 255.0) as u8,
        ];
        if let Some(slot) = out.get_mut(base..base + 4) {
            slot.copy_from_slice(&bytes);
        }
    }
    out
}

/// Builds a 40-token [`Palette`] from CSS variable tokens (`--background`, `--foreground`, etc.),
/// deriving omitted surfaces and enforcing WCAG 4.5:1 text / 3.0:1 focus ring contrast.
#[must_use]
pub fn build_palette_from_tokens(
    base: ThemeBase,
    tokens: &BTreeMap<String, String>,
) -> (Palette, Vec<String>) {
    let fallback = match base {
        ThemeBase::Dark => MIDNIGHT,
        ThemeBase::Light => LIGHT,
    };
    let dark = base == ThemeBase::Dark;
    let mut p = fallback;
    let mut warnings = Vec::new();

    let parse = |key: &str| -> Option<Hsla> {
        let raw = tokens.get(key)?;
        let [red, green, blue, alpha] = parse_hex_color(raw)?;
        Some(rgba_bytes(red, green, blue, alpha))
    };

    // 1. Primary canvas pair (--background, --foreground) + ergonomic surface derivation.
    if let Some(bg) = parse("--background") {
        p.background = bg;
        p.card = color_mix(p.foreground, if dark { 0.04 } else { 0.01 }, bg);
        p.popover = color_mix(p.foreground, if dark { 0.05 } else { 0.0 }, bg);
        p.sidebar = color_mix(p.foreground, if dark { 0.025 } else { 0.03 }, bg);
        p.worktree_sidebar = color_mix(p.foreground, if dark { 0.08 } else { 0.05 }, bg);
        p.editor_surface = color_mix(p.foreground, if dark { 0.05 } else { 0.0 }, bg);
        p.secondary = color_mix(p.foreground, if dark { 0.09 } else { 0.05 }, bg);
        p.muted = color_mix(p.foreground, if dark { 0.09 } else { 0.05 }, bg);
        p.accent = color_mix(p.foreground, if dark { 0.14 } else { 0.07 }, bg);
        p.sidebar_accent = color_mix(p.foreground, if dark { 0.10 } else { 0.07 }, p.sidebar);
        p.worktree_sidebar_accent = color_mix(
            p.foreground,
            if dark { 0.10 } else { 0.06 },
            p.worktree_sidebar,
        );
    }
    if let Some(fg) = parse("--foreground") {
        p.foreground = fg;
        p.card_foreground = fg;
        p.popover_foreground = fg;
        p.secondary_foreground = fg;
        p.accent_foreground = fg;
        p.sidebar_foreground = fg;
        p.sidebar_accent_foreground = fg;
        p.worktree_sidebar_foreground = fg;
        p.muted_foreground = color_mix(fg, if dark { 0.65 } else { 0.58 }, p.background);
        p.border = if dark {
            fg.opacity(0.11)
        } else {
            color_mix(fg, 0.14, p.background)
        };
        p.input = if dark {
            fg.opacity(0.16)
        } else {
            color_mix(fg, 0.18, p.background)
        };
        p.sidebar_border = if dark {
            fg.opacity(0.08)
        } else {
            color_mix(fg, 0.12, p.sidebar)
        };
        p.worktree_sidebar_border = p.sidebar_border;
    }

    // Re-derive surfaces once both --background and --foreground are applied.
    if tokens.contains_key("--background") && tokens.contains_key("--foreground") {
        p.card = color_mix(p.foreground, if dark { 0.04 } else { 0.01 }, p.background);
        p.popover = color_mix(p.foreground, if dark { 0.05 } else { 0.0 }, p.background);
        p.sidebar = color_mix(p.foreground, if dark { 0.025 } else { 0.03 }, p.background);
        p.worktree_sidebar = color_mix(p.foreground, if dark { 0.08 } else { 0.05 }, p.background);
        p.editor_surface = color_mix(p.foreground, if dark { 0.05 } else { 0.0 }, p.background);
        p.secondary = color_mix(p.foreground, if dark { 0.09 } else { 0.05 }, p.background);
        p.muted = color_mix(p.foreground, if dark { 0.09 } else { 0.05 }, p.background);
        p.accent = color_mix(p.foreground, if dark { 0.14 } else { 0.07 }, p.background);
        p.sidebar_accent = color_mix(p.foreground, if dark { 0.10 } else { 0.07 }, p.sidebar);
        p.worktree_sidebar_accent = color_mix(
            p.foreground,
            if dark { 0.10 } else { 0.06 },
            p.worktree_sidebar,
        );
    }

    // 2. Explicit token overrides.
    if let Some(c) = parse("--editor-surface") {
        p.editor_surface = c;
    }
    if let Some(c) = parse("--card") {
        p.card = c;
    }
    if let Some(c) = parse("--card-foreground") {
        p.card_foreground = c;
    }
    if let Some(c) = parse("--popover") {
        p.popover = c;
    }
    if let Some(c) = parse("--popover-foreground") {
        p.popover_foreground = c;
    }
    if let Some(c) = parse("--primary") {
        p.primary = c;
        p.ring = c;
        p.sidebar_ring = c;
    }
    if let Some(c) = parse("--primary-foreground") {
        p.primary_foreground = c;
    }
    if let Some(c) = parse("--secondary") {
        p.secondary = c;
    }
    if let Some(c) = parse("--secondary-foreground") {
        p.secondary_foreground = c;
    }
    if let Some(c) = parse("--muted") {
        p.muted = c;
    }
    if let Some(c) = parse("--muted-foreground") {
        p.muted_foreground = c;
    }
    if let Some(c) = parse("--accent") {
        p.accent = c;
    }
    if let Some(c) = parse("--accent-foreground") {
        p.accent_foreground = c;
    }
    if let Some(c) = parse("--destructive") {
        p.destructive = c;
    }
    if let Some(c) = parse("--destructive-foreground") {
        p.destructive_foreground = c;
    }
    if let Some(c) = parse("--border") {
        p.border = c;
    }
    if let Some(c) = parse("--input") {
        p.input = c;
    }
    if let Some(c) = parse("--ring") {
        p.ring = c;
        p.sidebar_ring = c;
    }
    if let Some(c) = parse("--sidebar") {
        p.sidebar = c;
    }
    if let Some(c) = parse("--sidebar-foreground") {
        p.sidebar_foreground = c;
    }
    if let Some(c) = parse("--sidebar-primary") {
        p.sidebar_primary = c;
    }
    if let Some(c) = parse("--sidebar-primary-foreground") {
        p.sidebar_primary_foreground = c;
    }
    if let Some(c) = parse("--sidebar-accent") {
        p.sidebar_accent = c;
    }
    if let Some(c) = parse("--sidebar-accent-foreground") {
        p.sidebar_accent_foreground = c;
    }
    if let Some(c) = parse("--sidebar-border") {
        p.sidebar_border = c;
    }
    if let Some(c) = parse("--sidebar-ring") {
        p.sidebar_ring = c;
    }
    if let Some(c) = parse("--worktree-sidebar") {
        p.worktree_sidebar = c;
    }
    if let Some(c) = parse("--worktree-sidebar-foreground") {
        p.worktree_sidebar_foreground = c;
    }
    if let Some(c) = parse("--worktree-sidebar-accent") {
        p.worktree_sidebar_accent = c;
    }
    if let Some(c) = parse("--worktree-sidebar-border") {
        p.worktree_sidebar_border = c;
    }
    if let Some(c) = parse("--success") {
        p.success = c;
    }
    if let Some(c) = parse("--warning") {
        p.warning = c;
    }
    if let Some(c) = parse("--warning-foreground") {
        p.warning_foreground = c;
    }
    if let Some(c) = parse("--agent-question") {
        p.agent_question = c;
    }
    if let Some(c) = parse("--unread") {
        p.unread = c;
    }
    if let Some(c) = parse("--preserve") {
        p.preserve = c;
    }
    if let Some(c) = parse("--split-divider") {
        p.split_divider = c;
    }
    if let Some(c) = parse("--split-divider-strong") {
        p.split_divider_strong = c;
    }

    // 3. Enforce WCAG contrast on critical text & focus pairs; drop failing pairs to built-in fallback.
    if wcag_contrast(p.foreground, p.background) < 4.5 {
        p.background = fallback.background;
        p.foreground = fallback.foreground;
        warnings.push("dropped --background/--foreground pair (contrast < 4.5:1)".to_owned());
    }
    if wcag_contrast(p.card_foreground, p.card) < 4.5 {
        p.card = fallback.card;
        p.card_foreground = fallback.card_foreground;
        warnings.push("dropped --card/--card-foreground pair (contrast < 4.5:1)".to_owned());
    }
    if wcag_contrast(p.sidebar_foreground, p.sidebar) < 4.5 {
        p.sidebar = fallback.sidebar;
        p.sidebar_foreground = fallback.sidebar_foreground;
        warnings.push("dropped --sidebar/--sidebar-foreground pair (contrast < 4.5:1)".to_owned());
    }
    if wcag_contrast(p.primary_foreground, p.primary) < 4.5 {
        p.primary = fallback.primary;
        p.primary_foreground = fallback.primary_foreground;
        warnings.push("dropped --primary/--primary-foreground pair (contrast < 4.5:1)".to_owned());
    }
    if wcag_contrast(p.muted_foreground, p.background) < 4.5 {
        p.muted_foreground = color_mix(p.foreground, if dark { 0.72 } else { 0.68 }, p.background);
        if wcag_contrast(p.muted_foreground, p.background) < 4.5 {
            p.muted_foreground = fallback.muted_foreground;
        }
        warnings.push("adjusted --muted-foreground to meet 4.5:1 contrast".to_owned());
    }
    if wcag_contrast(composite_over(p.ring, p.background), p.background) < 3.0 {
        p.ring = fallback.ring;
        p.sidebar_ring = fallback.sidebar_ring;
        warnings.push("dropped --ring (contrast < 3.0:1)".to_owned());
    }

    (p, warnings)
}

fn composite_over(fg: Hsla, bg: Hsla) -> Hsla {
    let f = fg.to_rgb();
    let b = bg.to_rgb();
    let a = f.a.clamp(0.0, 1.0);
    Hsla::from(gpui::Rgba {
        r: f.r * a + b.r * (1.0 - a),
        g: f.g * a + b.g * (1.0 - a),
        b: f.b * a + b.b * (1.0 - a),
        a: 1.0,
    })
}

fn relative_luminance(c: Hsla) -> f64 {
    let rgb = c.to_rgb();
    let lin = |v: f32| -> f64 {
        let vf = f64::from(v.clamp(0.0, 1.0));
        if vf <= 0.03928 {
            vf / 12.92
        } else {
            ((vf + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(rgb.r) + 0.7152 * lin(rgb.g) + 0.0722 * lin(rgb.b)
}

fn wcag_contrast(fg: Hsla, bg: Hsla) -> f64 {
    let fg_eff = composite_over(fg, bg);
    let l1 = relative_luminance(fg_eff);
    let l2 = relative_luminance(bg);
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_token_dark_theme_synthesizes_and_enforces_wcag() {
        let mut good = BTreeMap::new();
        good.insert("--background".to_owned(), "#0d1b2a".to_owned());
        good.insert("--foreground".to_owned(), "#e0f2fe".to_owned());
        let (pal, warns) = build_palette_from_tokens(ThemeBase::Dark, &good);
        assert!(warns.is_empty(), "unexpected warnings: {warns:?}");
        assert!(wcag_contrast(pal.foreground, pal.background) >= 4.5);
        assert!(wcag_contrast(pal.muted_foreground, pal.background) >= 4.5);

        let mut bad = BTreeMap::new();
        bad.insert("--background".to_owned(), "#222222".to_owned());
        bad.insert("--foreground".to_owned(), "#2a2a2a".to_owned());
        let (pal_bad, warns_bad) = build_palette_from_tokens(ThemeBase::Dark, &bad);
        assert!(!warns_bad.is_empty());
        assert_eq!(pal_bad.background, MIDNIGHT.background);
        assert_eq!(pal_bad.foreground, MIDNIGHT.foreground);
    }
}
