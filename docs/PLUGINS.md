# Krill Community Plugins

Krill plugins extend the editor with themes, commands, shortcuts, recipes, and — in
later tiers — Settings pages and background workers. A plugin is a directory with a
`krill-plugin.json` manifest. Plugins are **disabled by default** and must be enabled
explicitly by the user.

> **Implementation status (issue #421).** The items marked **Implemented now** below
> are the manifest/state/CLI/Settings surface. The runtime items marked **Planned** are
> design contracts only — they are *not* available in this release. Do not assume a
> documented tier runs code today. See [Implemented vs. planned](#implemented-vs-planned).

## Contents

- [Manifest (`krill-plugin.json`, schema v1)](#manifest-krill-pluginjson-schema-v1)
- [Execution tiers and permissions](#execution-tiers-and-permissions)
- [Plugin directory, discovery, and state](#plugin-directory-discovery-and-state)
- [Failure isolation](#failure-isolation)
- [CLI](#cli)
- [Settings → Plugins tab](#settings--plugins-tab)
- [Authoring a plugin](#authoring-a-plugin)
- [Community distribution](#community-distribution)
- [Security notes](#security-notes)
- [Implemented vs. planned](#implemented-vs-planned)
- [Prior art and licensing](#prior-art-and-licensing)

---

## Manifest (`krill-plugin.json`, schema v1)

Every plugin directory must contain a manifest named exactly `krill-plugin.json` at
its root. The manifest is JSON with a top-level object.

| Field | Type | Required | Constraints |
| --- | --- | --- | --- |
| `schema_version` | integer | yes | Must be `1`. Other values are rejected. |
| `id` | string | yes | Lowercase ASCII `[a-z0-9-_.]`, max 64 characters. Must be unique among installed plugins; it is the directory name and the CLI address. |
| `name` | string | yes | Human-readable display name (non-empty). |
| `version` | string | yes | Version string, e.g. `"0.1.0"`. |
| `author` | string | yes | Author or community name. |
| `description` | string | no | Optional short summary (may be empty); not shown by `krill plugins list` or the Settings tab. |
| `tier` | string | yes | One of `data`, `declarative`, `sandboxed_ui`, `trusted_worker` (see below). |
| `permissions` | array of strings | yes | Permission identifiers; must be a subset of the permissions allowed for the declared `tier`. Empty array means no permissions. |
| `entry` | string | no | Relative path to a plugin entry file. Only meaningful for tiers that load code (future work); ignored by `data` and `declarative` tiers today. |

Minimal `data`-tier manifest:

```json
{
  "schema_version": 1,
  "id": "hello-data",
  "name": "Hello Data",
  "version": "0.1.0",
  "author": "Krill community",
  "description": "Example data-tier plugin (theme colors).",
  "tier": "data",
  "permissions": []
}
```

### Validation rules

A manifest is accepted only if all of the following hold:

1. The file parses as a JSON object.
2. `schema_version` is exactly `1`.
3. `id` is non-empty, at most 64 characters, and matches `^[a-z0-9-_.]+$` (lowercase
   ASCII letters, digits, `-`, `_`, `.` only). No uppercase, spaces, slashes, or
   path separators are permitted — the `id` is used as a directory name.
4. `name`, `version`, and `author` are present and are non-empty strings.
5. `tier` is one of the four supported tier identifiers.
6. `permissions` is an array of known permission identifiers, and every entry is
   allowed for the declared `tier` (tier escalation is rejected). Duplicate permissions
   are not currently rejected.
7. `entry`, when present, is intended to be a relative path staying inside the plugin
   directory (no absolute paths and no `..` traversal). This validation is planned and
   is not enforced yet.

An invalid manifest is **not** a fatal error: the plugin is skipped and its validation
error is recorded for display (see [Failure isolation](#failure-isolation)).

---

## Execution tiers and permissions

Tiers are ordered from least to most privilege. A plugin declares exactly one tier;
the tier caps which permissions it may request.

| Tier | Intended content | Allowed permissions | Code execution |
| --- | --- | --- | --- |
| `data` | Themes, syntax definitions, translations | none (`permissions` must be `[]`) | No code. Pure data files interpreted by Krill. |
| `declarative` | Commands, shortcuts, recipes | `config_read`, `notifications` | No code. Declarative descriptions only. |
| `sandboxed_ui` | Settings pages and panels built from host UI primitives | `config_read`, `notifications`, plus UI state permissions; explicitly **not** `filesystem_write` or `background_service` | Runs inside the host UI sandbox; no direct OS or filesystem access. |
| `trusted_worker` | An external process with explicit capabilities | `config_read`, `config_write`, `filesystem_read`, `filesystem_write`, `network`, `notifications`, `agent_info`, `background_service` | Runs as a separate process, only with the permissions the user approved. |

Permission identifiers:

| Permission | Meaning |
| --- | --- |
| `config_read` | Read Krill configuration values. |
| `config_write` | Write Krill configuration values through the host API (validated/backed up by the host — future work). |
| `filesystem_read` | Read files the plugin has been granted access to. |
| `filesystem_write` | Write files through the host API. Not available to `sandboxed_ui`. |
| `network` | Make outbound network requests. Trusted tier only. |
| `notifications` | Raise user notifications through Krill. |
| `agent_info` | Read limited information about the active agent/session. Trusted tier only. |
| `background_service` | Run a long-lived background worker. Not available to `sandboxed_ui`. |

A permission requested at a lower tier than it belongs to is a validation error. The
least-privilege rule applies in both directions: a `data` plugin may not request any
permission, and a `declarative` plugin may not request filesystem or network access.

---

## Plugin directory, discovery, and state

Plugins are discovered from the Krill state directory:

```
<state dir>/plugins/<id>/krill-plugin.json
```

Default state directories:

| Platform | Plugins directory |
| --- | --- |
| Windows | `%LOCALAPPDATA%\Krill\plugins` |
| macOS | `~/Library/Application Support/<bundle>/plugins` |
| Linux | `~/.local/share/<bundle>/plugins` |

`<bundle>` is the Krill application bundle identifier (for example `dev.krill.app`
on macOS). A custom state directory may be supplied through the Krill state-dir
environment override; discovery always looks under `<state dir>/plugins`.

Each subdirectory of `plugins/` is treated as a candidate plugin. Krill reads
`krill-plugin.json` from that directory; subdirectories without a valid manifest are
skipped with a per-plugin error.

### State file

`<state dir>/plugins-state.json` records the user's choices:

- the set of **enabled plugin ids** (plugins are disabled by default; absent ids are disabled), and
- the **approved permissions** per plugin — permissions the user confirmed at enable time.

Approved permissions can never exceed the permissions declared in the manifest. If a
plugin later requests more permissions, it must be re-approved before it is enabled.
The state file is host-managed; do not hand-edit it while Krill is running.

---

## Failure isolation

A malformed or broken plugin must never crash Krill:

- Invalid JSON, unknown fields' bad values, rejected `id`, or tier escalation produce
  a **per-plugin error**, not a process failure. Missing `entry` targets and `entry`
  path-traversal checks are not enforced yet.
- A plugin that fails to load is marked disabled with an error visible in
  `krill plugins list` and in the Settings → Plugins tab.
- One plugin's failure does not prevent other plugins from loading.
- Failures are surfaced with the plugin `id` and a reason so the user can decide to
  fix or remove it.

---

## CLI

```
krill plugins list [--json]          # list discovered plugins and their state
krill plugins enable <id>            # enable a plugin (requests permission approval)
krill plugins disable <id>           # disable a plugin
```

`list` reports each plugin's `id`, `name`, `version`, `author`, `tier`, declared
`permissions`, enabled state, and any load error. `--json` emits the same information
as machine-readable JSON for scripts. `enable` and `disable` only change
`plugins-state.json`; they do not install or delete plugin files.

---

## Settings → Plugins tab

The desktop app has a **Settings → Plugins** tab. For each installed plugin it shows:

- name, version, author, tier, declared permissions, and enabled/disabled state,
- any load/validation error for that plugin, and
- an enable/disable toggle.

Enabling shows the requested permissions before the change is written to state. The
tab is a view over the same discovery and state file the CLI uses.

---

## Authoring a plugin

1. Create a directory whose name matches the manifest `id`.
2. Add `krill-plugin.json` following the [schema](#manifest-krill-pluginjson-schema-v1).
3. Choose the least-privileged tier that fits, and request only the permissions you
   actually need.
4. Add your data files (e.g. `themes/<id>.json` for a data-tier theme).
5. Include a `LICENSE` file (see [Community distribution](#community-distribution)).
6. Test locally by copying the directory into the plugins directory of your state dir
   and enabling it with `krill plugins enable <id>` (or the Settings tab).

See [`examples/plugins/hello-data`](../examples/plugins/hello-data) and
[`examples/plugins/hello-declarative`](../examples/plugins/hello-declarative) for
minimal working examples.

---

## Community distribution

Plugins are distributed independently of the Krill repository:

- Publish each plugin in its **own public GitHub repository** with the topic
  `krill-plugin` so it can be discovered.
- Tag releases as `vX.Y.Z` (for example `v0.1.0`); the tag's version should match the
  manifest `version`.
- Include a **`LICENSE`** file in the plugin repository. Krill itself is Apache-2.0;
  plugin authors choose their own license, which must be stated clearly.
- An **optional community catalog** may list plugins. Each catalog entry pins a
  release to a **commit and a file hash**, so an installed plugin can be verified
  against a known-good artifact before it is trusted. The catalog is a discovery
  aid, not a runtime requirement; installing from a catalog is future work.

---

## Security notes

- **Permissions are shown before enabling.** The user explicitly approves the
  permissions a plugin requests; approval is recorded in `plugins-state.json`.
- **No secret exposure.** Plugins never receive Krill's API keys, tokens, or other
  secrets. `agent_info` exposes only limited session information, never credentials.
- **Writes are host-mediated (future).** `config_write` and `filesystem_write` are
  intended to go through host APIs that validate paths and back up prior values;
  this host-mediated write path is planned, not available today.
- **Tier runtime is future work.** `sandboxed_ui` page rendering and `trusted_worker`
  process execution are design contracts only. A plugin declaring these tiers is
  documented and discoverable, but its code/runtime does not execute in this release.

### Implemented vs. planned

**Implemented now**

- Manifest validation (`krill-plugin.json`, schema v1) and per-plugin error reporting.
- Plugin discovery from `<state dir>/plugins/<id>/`.
- Enabled/disabled state and approved-permission tracking in `plugins-state.json`.
- CLI: `krill plugins list [--json]`, `enable <id>`, `disable <id>`.
- Settings → Plugins tab (list with metadata and enable/disable).

**Planned follow-ups (not implemented)**

- Sandboxed UI page/panel rendering for `sandboxed_ui` plugins.
- Trusted worker process execution and capability enforcement for `trusted_worker`.
- Community catalog, install/update commands, and commit+hash verification.
- Host-mediated, backed-up `config_write`/`filesystem_write` APIs.

---

## Prior art and licensing

The Krill plugin design adapts ideas from the **Orca** plugin system — notably the
`orca-plugin.json` manifest and `orca-catalog.json` commit+hash pinning for
community releases — reworked for Krill's tier and permission model. Krill and this
documentation are distributed under the **Apache-2.0** license.
