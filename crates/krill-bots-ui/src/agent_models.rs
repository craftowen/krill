//! Built-in model lists the chat composer and the New bot dialog show until krilld reports the
//! agent's own catalog (Codex `models_cache.json`, `agy models`). One list, so the two never drift.

/// One built-in model. `id` is what the agent CLI's `--model` accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuiltinModel {
    pub id: &'static str,
    pub label: &'static str,
    pub efforts: &'static [&'static str],
    pub default_effort: Option<&'static str>,
}

const LMH: &[&str] = &["low", "medium", "high"];
const LMHX: &[&str] = &["low", "medium", "high", "xhigh"];
const LMHXM: &[&str] = &["low", "medium", "high", "xhigh", "max"];

const fn model(
    id: &'static str,
    label: &'static str,
    efforts: &'static [&'static str],
) -> BuiltinModel {
    BuiltinModel {
        id,
        label,
        efforts,
        default_effort: None,
    }
}

const CLAUDE: &[BuiltinModel] = &[
    model("default", "Default", LMHXM),
    model("opus", "Opus 5.6", LMHXM),
    model("fable", "Fable 5.2", LMHXM),
    model("sonnet", "Sonnet 5.6", LMHXM),
    model("haiku", "Haiku 5.5", LMH),
];

const CODEX: &[BuiltinModel] = &[
    BuiltinModel {
        default_effort: Some("high"),
        ..model("gpt-5.4", "GPT-5.4", LMHX)
    },
    BuiltinModel {
        default_effort: Some("high"),
        ..model("gpt-5.3-codex", "GPT-5.3 Codex", LMHX)
    },
    BuiltinModel {
        default_effort: Some("medium"),
        ..model("gpt-5.4-mini", "GPT-5.4 Mini", LMH)
    },
];

/// Built-in models and efforts for `agent`. Antigravity has no built-in models: its ids change
/// with every account and CLI release, so only `agy models` (via krilld) can name them.
#[must_use]
pub fn builtin(agent: &str) -> (&'static [BuiltinModel], &'static [&'static str]) {
    match agent.to_ascii_lowercase().as_str() {
        "claude" | "claude-code" | "claudecode" => (CLAUDE, LMHXM),
        "codex" => (CODEX, LMHX),
        "agy" | "antigravity" => (&[], LMHXM),
        // "gemini" and unknown agents have no built-in model/effort overrides.
        _ => (&[], &[]),
    }
}

/// Whether krilld's discovered list replaces the built-in one unconditionally.
/// Older daemons only report configured Claude models, so see [`uses_discovered`].
#[must_use]
pub fn prefers_discovered(agent: &str) -> bool {
    krill_proto::agent::canonical_id(agent) != "claude"
}

/// Whether `discovered` from `ListAgentModels` should replace the built-in model list.
/// Updated `krilld` daemons include native Claude aliases (`opus`, `sonnet`, `fable`, `haiku`)
/// with dynamic served labels (e.g. `Opus 5.6`, future `Opus 5.7`), whereas older remote
/// daemons that only report custom entries like `opus[1m]` safely retain builtin aliases.
#[must_use]
pub fn uses_discovered(agent: &str, discovered: &[krill_proto::bots::BotAgentModel]) -> bool {
    if discovered.is_empty() {
        return false;
    }
    if krill_proto::agent::canonical_id(agent) == "claude" {
        return discovered.iter().any(|m| {
            matches!(
                m.id.trim().to_ascii_lowercase().as_str(),
                "opus" | "sonnet" | "fable" | "haiku"
            )
        });
    }
    prefers_discovered(agent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_returns_empty_for_unknown_or_other_agents() {
        for claude in ["claude", "Claude", "claude-code", "claudecode"] {
            let (models, efforts) = builtin(claude);
            assert_eq!(models, CLAUDE, "{claude}");
            assert_eq!(efforts, LMHXM, "{claude}");
            assert!(
                !prefers_discovered(claude),
                "claude alias {claude:?} must not prefer discovered over native aliases"
            );
            assert!(!uses_discovered(claude, &[]));
            assert!(!uses_discovered(
                claude,
                &[krill_proto::bots::BotAgentModel {
                    id: "opus[1m]".into(),
                    label: "opus[1m]".into(),
                }]
            ));
            assert!(uses_discovered(
                claude,
                &[krill_proto::bots::BotAgentModel {
                    id: "opus".into(),
                    label: "Opus 5.7".into(),
                }]
            ));
        }
        assert_eq!(builtin("codex"), (CODEX, LMHX));
        assert_eq!(builtin("Codex"), (CODEX, LMHX));
        assert!(prefers_discovered("codex"));
        for agy in ["agy", "antigravity", "Antigravity"] {
            assert_eq!(builtin(agy), (&[][..], LMHXM), "{agy}");
            assert!(prefers_discovered(agy));
        }
        assert_eq!(builtin("gemini"), (&[][..], &[][..]));
        assert!(prefers_discovered("gemini"));
        for other in ["opencode", "cursor", "pi", "custom-agent", ""] {
            assert_eq!(
                builtin(other),
                (&[][..], &[][..]),
                "unknown agent {other:?} must not fall back to Claude models"
            );
        }
    }

    #[test]
    fn all_builtin_model_and_effort_combos_pass_proto_validation() {
        assert_eq!(
            builtin("gemini"),
            (&[][..], &[][..]),
            "gemini must not advertise unsupported built-in models or efforts"
        );
        let agents = krill_proto::agent::Agents::load(None).expect("built-in agent profiles");
        for agent in ["claude", "claude-code", "codex", "agy", "antigravity"] {
            let canon = krill_proto::agent::canonical_id(agent);
            let (_, profile) = agents.resolve(canon).expect("built-in agent profile");
            let (models, efforts) = builtin(agent);
            for &effort in efforts {
                let ov = krill_proto::agent::LaunchOverrides {
                    model: None,
                    effort: Some(effort.to_owned()),
                };
                let res = krill_proto::agent::validate_launch_overrides(canon, profile, &ov);
                assert!(
                    res.is_ok(),
                    "builtin effort {effort:?} for {agent:?} failed proto validation: {res:?}"
                );
            }
            for m in models {
                let model_opt = (m.id != "default").then(|| m.id.to_owned());
                let ov_model = krill_proto::agent::LaunchOverrides {
                    model: model_opt.clone(),
                    effort: None,
                };
                let res = krill_proto::agent::validate_launch_overrides(canon, profile, &ov_model);
                assert!(
                    res.is_ok(),
                    "builtin model {:?} for {agent:?} failed proto validation: {res:?}",
                    m.id
                );
                for &effort in m.efforts {
                    let ov = krill_proto::agent::LaunchOverrides {
                        model: model_opt.clone(),
                        effort: Some(effort.to_owned()),
                    };
                    let res = krill_proto::agent::validate_launch_overrides(canon, profile, &ov);
                    assert!(
                        res.is_ok(),
                        "builtin model {:?} + effort {effort:?} for {agent:?} failed proto validation: {res:?}",
                        m.id
                    );
                }
            }
        }
    }
}
