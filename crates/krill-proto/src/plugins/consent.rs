//! Plugin trust levels, consent state machine, consent fingerprinting, and
//! update access-growth detection.

use ring::digest::{Context, SHA256};
use serde::{Deserialize, Serialize};

use super::hash::hex_lower;
use super::manifest::{ExecutionProfile, PluginManifest};

/// Provenance of an installed or development plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PluginSource {
    LocalFolder {
        path: String,
    },
    Git {
        url: String,
        #[serde(default)]
        ref_name: Option<String>,
        commit: String,
        #[serde(default)]
        subpath: Option<String>,
    },
    DevFolder {
        path: String,
    },
}

/// Host-derived trust badge (never read from manifest text).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PluginTrustLevel {
    Dev,
    Local,
    UnverifiedGit,
    Official,
}

/// Activation approval state of a plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PluginConsentState {
    Approved,
    Pending,
    Disabled,
}

/// Computes the deterministic SHA-256 consent fingerprint for a plugin.
///
/// - `data` tier fingerprints execution profile only (one-click enable, safe updates).
/// - `declarative` tier binds execution profile, commands, keybindings, quick commands,
///   status bar items, and `content_identity` (exact tree SHA-256) so any tampered or
///   upgraded declarative instructions require explicit review.
#[must_use]
pub fn compute_consent_fingerprint(manifest: &PluginManifest, content_identity: &str) -> String {
    let mut ctx = Context::new(&SHA256);
    ctx.update(b"krill-plugin-consent-v1\0execution:");
    ctx.update(manifest.execution.as_str().as_bytes());
    if manifest.execution >= ExecutionProfile::Declarative {
        ctx.update(b"\0declarative-content:");
        ctx.update(content_identity.as_bytes());
        let mut cmds: Vec<&str> = manifest
            .contributes
            .commands
            .iter()
            .map(|c| c.id.as_str())
            .collect();
        cmds.sort_unstable();
        for c in cmds {
            ctx.update(b"\0cmd:");
            ctx.update(c.as_bytes());
        }
        let mut keys: Vec<String> = manifest
            .contributes
            .keybindings
            .iter()
            .map(|k| format!("{}={}", k.key, k.command))
            .collect();
        keys.sort();
        for k in keys {
            ctx.update(b"\0kb:");
            ctx.update(k.as_bytes());
        }
        let mut qcs: Vec<String> = manifest
            .contributes
            .quick_commands
            .iter()
            .map(|q| format!("{}={}", q.id, q.text))
            .collect();
        qcs.sort();
        for q in qcs {
            ctx.update(b"\0qc:");
            ctx.update(q.as_bytes());
        }
    }
    format!("sha256-{}", hex_lower(ctx.finish().as_ref()))
}

/// Result of comparing an already-approved plugin release with a candidate update.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateAccessAssessment {
    pub needs_reconsent: bool,
    pub reasons: Vec<String>,
}

/// Checks whether updating from `old` to `new` increases privileges or moves repository.
#[must_use]
pub fn evaluate_update_access_growth(
    old_manifest: &PluginManifest,
    old_source: &PluginSource,
    new_manifest: &PluginManifest,
    new_source: &PluginSource,
) -> UpdateAccessAssessment {
    let mut reasons = Vec::new();
    if new_manifest.execution > old_manifest.execution {
        reasons.push(format!(
            "execution tier increased from {} to {}",
            old_manifest.execution.as_str(),
            new_manifest.execution.as_str()
        ));
    }
    if !same_source_origin(old_source, new_source) {
        reasons.push("plugin source repository or directory changed".to_owned());
    }
    if new_manifest.contributes.commands != old_manifest.contributes.commands {
        reasons.push("contributed commands changed".to_owned());
    }
    if new_manifest.contributes.keybindings != old_manifest.contributes.keybindings {
        reasons.push("contributed keybindings changed".to_owned());
    }
    if new_manifest.contributes.quick_commands != old_manifest.contributes.quick_commands {
        reasons.push("contributed quick commands changed".to_owned());
    }
    if new_manifest.contributes.status_bar_items != old_manifest.contributes.status_bar_items {
        reasons.push("contributed status bar items changed".to_owned());
    }
    UpdateAccessAssessment {
        needs_reconsent: !reasons.is_empty(),
        reasons,
    }
}

fn same_source_origin(a: &PluginSource, b: &PluginSource) -> bool {
    match (a, b) {
        (PluginSource::LocalFolder { path: p1 }, PluginSource::LocalFolder { path: p2 })
        | (PluginSource::DevFolder { path: p1 }, PluginSource::DevFolder { path: p2 }) => p1 == p2,
        (
            PluginSource::Git {
                url: u1,
                subpath: s1,
                ..
            },
            PluginSource::Git {
                url: u2,
                subpath: s2,
                ..
            },
        ) => u1.eq_ignore_ascii_case(u2) && s1 == s2,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::manifest::parse_and_validate_manifest;

    #[test]
    fn data_vs_declarative_fingerprint_and_growth() {
        let m_data = parse_and_validate_manifest(
            br#"{
                "manifestVersion": 2,
                "execution": "data",
                "id": "demo",
                "name": "Demo",
                "version": "1.0.0",
                "engines": { "krill": ">=0.5.0" }
            }"#,
            None,
        )
        .unwrap();
        let m_decl = parse_and_validate_manifest(
            br#"{
                "manifestVersion": 2,
                "execution": "declarative",
                "id": "demo",
                "name": "Demo",
                "version": "1.1.0",
                "engines": { "krill": ">=0.5.0" },
                "contributes": {
                    "commands": [{ "id": "open-settings", "title": "Open Settings", "action": "settings.open" }]
                }
            }"#,
            None,
        )
        .unwrap();

        let fp1 = compute_consent_fingerprint(&m_data, "aaa");
        let fp2 = compute_consent_fingerprint(&m_data, "bbb");
        assert_eq!(fp1, fp2);

        let fp3 = compute_consent_fingerprint(&m_decl, "aaa");
        let fp4 = compute_consent_fingerprint(&m_decl, "bbb");
        assert_ne!(fp3, fp4);

        let src = PluginSource::LocalFolder {
            path: "/tmp/demo".to_owned(),
        };
        let growth = evaluate_update_access_growth(&m_data, &src, &m_decl, &src);
        assert!(growth.needs_reconsent);
        assert!(!growth.reasons.is_empty());
    }
}
