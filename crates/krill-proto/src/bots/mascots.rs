// Adapted from Orca (Copyright (c) 2026 Lovecast Inc., MIT License).
//! Bundled sea-creature bot mascots shared between desktop UI (`krill-bots-ui`) and
//! daemon/mobile PWA (`krilld`).
//!
//! Mascot SVGs are copied verbatim from Orca (`mascots/`, hashes in `mascots/sources.json`).
//! Each paints its background with `var(--avatar-bg,#b3dbf4)` and keeps an outline layer at
//! `var(--avatar-rim,0)`; both are substituted before rendering or serving over mobile RPC.

/// Every bundled mascot, in Orca's order.
pub const MASCOT_IDS: [&str; 20] = [
    "A1", "B1", "D1", "E1", "F1", "G1", "H1", "H2", "I1", "J1", "K2", "L2", "M1", "N1", "O1", "P3",
    "Q1", "R3", "S2", "T1",
];

/// The New bot picker leaves out `S2`, which Orca keeps for a template.
pub const PICKER_MASCOTS: [&str; 19] = [
    "A1", "B1", "D1", "E1", "F1", "G1", "H1", "H2", "I1", "J1", "K2", "L2", "M1", "N1", "O1", "P3",
    "Q1", "R3", "T1",
];

/// Orca's default mascot background (Sky, `#b3dbf4`).
pub const DEFAULT_AVATAR_BACKGROUND: u32 = 0x00b3_dbf4;

/// Stored filename of an uploaded bot avatar picture (`avatar.png` in the bot folder).
pub const UPLOAD_AVATAR: &str = "avatar.png";

const MASCOT_SVGS: [&[u8]; 20] = [
    include_bytes!("mascots/A1.svg"),
    include_bytes!("mascots/B1.svg"),
    include_bytes!("mascots/D1.svg"),
    include_bytes!("mascots/E1.svg"),
    include_bytes!("mascots/F1.svg"),
    include_bytes!("mascots/G1.svg"),
    include_bytes!("mascots/H1.svg"),
    include_bytes!("mascots/H2.svg"),
    include_bytes!("mascots/I1.svg"),
    include_bytes!("mascots/J1.svg"),
    include_bytes!("mascots/K2.svg"),
    include_bytes!("mascots/L2.svg"),
    include_bytes!("mascots/M1.svg"),
    include_bytes!("mascots/N1.svg"),
    include_bytes!("mascots/O1.svg"),
    include_bytes!("mascots/P3.svg"),
    include_bytes!("mascots/Q1.svg"),
    include_bytes!("mascots/R3.svg"),
    include_bytes!("mascots/S2.svg"),
    include_bytes!("mascots/T1.svg"),
];

/// Canonical mascot ID for a stored avatar value (`B1` or Orca's `mascot:B1`).
#[must_use]
pub fn mascot_id(raw: &str) -> Option<&'static str> {
    let raw = raw.trim();
    let id = raw.strip_prefix("mascot:").unwrap_or(raw);
    MASCOT_IDS
        .iter()
        .copied()
        .find(|m| m.eq_ignore_ascii_case(id))
}

/// True when `raw` references an uploaded `avatar.png` picture (`avatar.png` or Orca's `upload:*`).
#[must_use]
pub fn is_upload_avatar(raw: &str) -> bool {
    let raw = raw.trim();
    raw == UPLOAD_AVATAR || raw.starts_with("upload:")
}

/// `#rrggbb` → `0xRRGGBB`.
#[must_use]
pub fn parse_avatar_color(raw: &str) -> Option<u32> {
    let hex = raw.trim().strip_prefix('#')?;
    (hex.len() == 6)
        .then(|| u32::from_str_radix(hex, 16).ok())
        .flatten()
}

/// `0xRRGGBB` → lowercase `#rrggbb`, the form Orca stores.
#[must_use]
pub fn format_avatar_color(rgb: u32) -> String {
    format!("#{rgb:06x}")
}

/// WCAG relative luminance below 0.18 turns on the mascot's outline so it reads on dark ink.
#[must_use]
pub fn is_dark_avatar_color(rgb: u32) -> bool {
    fn channel(c: u32) -> f32 {
        let v = f32::from(u8::try_from(c & 0xff).unwrap_or(0)) / 255.0;
        if v <= 0.039_28 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    }
    let l = 0.0722f32.mul_add(
        channel(rgb),
        0.2126f32.mul_add(channel(rgb >> 16), 0.7152 * channel(rgb >> 8)),
    );
    l < 0.18
}

/// The mascot SVG with its background and outline filled in, ready for resvg or browser `<img>`.
#[must_use]
pub fn mascot_svg(id: &str, background: u32) -> Option<String> {
    let index = MASCOT_IDS.iter().position(|m| *m == id)?;
    let src = std::str::from_utf8(MASCOT_SVGS.get(index)?).ok()?;
    let rim = if is_dark_avatar_color(background) {
        "1"
    } else {
        "0"
    };
    Some(
        src.replace("var(--avatar-bg,#b3dbf4)", &format_avatar_color(background))
            .replace("var(--avatar-rim,0)", rim)
            // resvg rasterises at the intrinsic size; 256px keeps the 112px picker sharp on Retina.
            .replacen(
                r#"viewBox="0 0 128 128">"#,
                r#"width="256" height="256" viewBox="0 0 128 128">"#,
                1,
            ),
    )
}

/// Resolves a bot's `avatar` + `avatar_color` fields into a ready-to-render mascot SVG when
/// `avatar` identifies one of the 20 bundled mascots.
#[must_use]
pub fn resolve_bot_mascot_svg(avatar: Option<&str>, avatar_color: Option<&str>) -> Option<String> {
    let id = avatar.and_then(mascot_id)?;
    let background = avatar_color
        .and_then(parse_avatar_color)
        .unwrap_or(DEFAULT_AVATAR_BACKGROUND);
    mascot_svg(id, background)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha256_hex(bytes: &[u8]) -> String {
        let digest = ring::digest::digest(&ring::digest::SHA256, bytes);
        let mut hex = String::with_capacity(digest.as_ref().len().saturating_mul(2));
        for b in digest.as_ref() {
            use std::fmt::Write as _;
            write!(&mut hex, "{b:02x}").unwrap();
        }
        hex
    }

    #[test]
    fn mascot_svg_fills_background_and_turns_rim_on_for_dark_ink() {
        for id in MASCOT_IDS {
            let light = mascot_svg(id, 0xff_ffff).unwrap();
            assert!(!light.contains("var(--"), "{id} keeps a CSS variable");
            assert!(light.contains("fill:#ffffff"), "{id} background");
            assert!(light.contains("opacity:0"), "{id} rim stays off on light");
            assert!(light.contains(r#"width="256""#), "{id} raster size");
            let dark = mascot_svg(id, 0x1f_2126).unwrap();
            assert!(dark.contains("opacity:1"), "{id} rim on for Ink");
        }
        assert!(is_dark_avatar_color(0x3a_3f4b) && is_dark_avatar_color(0x1f_2126));
        assert!(
            !is_dark_avatar_color(0x8f_a3b8) && !is_dark_avatar_color(DEFAULT_AVATAR_BACKGROUND)
        );
    }

    #[test]
    fn bundled_mascots_match_their_recorded_hashes() {
        let manifest: serde_json::Value =
            serde_json::from_str(include_str!("mascots/sources.json")).unwrap();
        let files = manifest["files"].as_array().unwrap();
        assert_eq!(files.len(), MASCOT_IDS.len());
        for (entry, (id, bytes)) in files.iter().zip(MASCOT_IDS.iter().zip(MASCOT_SVGS)) {
            assert_eq!(entry["file"], format!("{id}.svg"));
            let hex = sha256_hex(bytes);
            assert_eq!(
                entry["sha256"], hex,
                "{id}.svg changed without updating sources.json"
            );
        }
        assert!(PICKER_MASCOTS.iter().all(|m| *m != "S2"));
    }

    #[test]
    fn resolve_bot_mascot_svg_handles_bare_and_prefixed_ids_and_non_mascots() {
        let svg = resolve_bot_mascot_svg(Some("mascot:q1"), Some("#1f2126")).unwrap();
        assert!(svg.contains("fill:#1f2126"));
        assert!(svg.contains("opacity:1"));

        let default_bg = resolve_bot_mascot_svg(Some("B1"), None).unwrap();
        assert!(default_bg.contains("fill:#b3dbf4"));
        assert!(default_bg.contains("opacity:0"));

        assert!(resolve_bot_mascot_svg(Some("avatar.png"), None).is_none());
        assert!(resolve_bot_mascot_svg(Some("upload:1"), None).is_none());
        assert!(resolve_bot_mascot_svg(Some("🦀"), None).is_none());
        assert!(resolve_bot_mascot_svg(None, None).is_none());
        assert!(is_upload_avatar("avatar.png"));
        assert!(is_upload_avatar("upload:3"));
        assert!(!is_upload_avatar("B1"));
    }
}
