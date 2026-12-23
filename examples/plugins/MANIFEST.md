# Krill Plugin Manifest v2 Reference

Every plugin must contain a `krill-plugin.json` file at its root directory (or specified `--subpath` for Git monorepos). Unknown top-level or nested keys are rejected.

## Required Fields

| Field | Type | Rules |
| --- | --- | --- |
| `manifestVersion` | `2` | Must equal `2`. |
| `execution` | `"data" \| "declarative"` | Controls allowed `contributes` sections and consent policy. |
| `id` | string | Lowercase kebab-case (`a-z`, `0-9`, `-`), 1 to 64 chars. Prefix `krill-` is reserved. |
| `name` | string | 1 to 128 chars, no control or bidi override characters. |
| `version` | string | Semver (`MAJOR.MINOR.PATCH`). |
| `engines.krill` | string | Semver range checked against running Krill version (e.g. `>=0.5.12`). |

## Identity & Provenance

Publisher names are derived strictly from the installation source and never read from `krill-plugin.json`:
- Local folder installs receive publisher `local` (`local.<id>`).
- Development folder links receive publisher `dev` (`dev.<id>`).
- Git URL installs derive the publisher from the normalized repository owner (`<owner>.<id>`). Reserved owner namespaces (`craftowen`, `krill`, `official`, `anthropic`, `openai`, `github`) are protected from third-party impersonation.

## Packaging Limits

- Maximum 2,000 files per plugin tree.
- Maximum 50 MiB total tree size.
- Symlinks, absolute paths, `..` traversal, Windows reserved device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`..`COM9`, `LPT1`..`LPT9`), and case-insensitive filename collisions are rejected deterministically on every OS.
- Deterministic tree digest (`krill-plugin-tree-v1`) hashes sorted normalized paths and file contents with SHA-256.

## CLI Reference

```bash
krill plugin ls [--json]
krill plugin validate <path> [--json]
krill plugin inspect <path-or-git-url> [--ref <tag-or-sha>] [--subpath <dir>] [--json]
krill plugin install <path-or-git-url> [--ref <tag-or-sha>] [--subpath <dir>] [--approve] [--json]
krill plugin enable <plugin-key> [--approve] [--json]
krill plugin disable <plugin-key> [--json]
krill plugin rollback <plugin-key> [--json]
krill plugin remove <plugin-key> [--json]
krill plugin reload [--json]
krill plugin set-master <on|off> [--json]
krill plugin dev add <path> [--json]
krill plugin dev rm <path> [--json]
krill plugin logs [<plugin-key>] [--limit <n>] [--json]
```
