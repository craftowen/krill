# Hello Declarative

A minimal **declarative-tier** Krill plugin. It contains only declarative data —
a command, a shortcut, and settings-page metadata — and runs no code. It requests
the two permissions allowed at this tier: `config_read` and `notifications`.

## Install

Copy this whole directory into your Krill plugins directory and enable it:

```
<state dir>/plugins/hello-declarative/
```

Default plugins directories:

- Windows: `%LOCALAPPDATA%\Krill\plugins\hello-declarative`
- macOS: `~/Library/Application Support/<bundle>/plugins/hello-declarative`
- Linux: `~/.local/share/<bundle>/plugins/hello-declarative`

Then enable it:

```sh
krill plugins enable hello-declarative
```

Krill shows the requested permissions (`config_read`, `notifications`) before
recording the approval. You can also enable/disable it in **Settings → Plugins**.

## Usage

This plugin declares:

- a command `hello-declarative.greet` (sample notification),
- a shortcut `ctrl+alt+g` bound to that command, and
- metadata for a settings page (`plugin.json` → `settings_page`).

Declarative command/shortcut execution and settings-page rendering are planned
follow-ups in this release — the manifest, discovery, metadata, and enable/disable
state are what is implemented today (see [docs/PLUGINS.md](../../docs/PLUGINS.md)).
Confirm discovery with:

```sh
krill plugins list --json
```

## Files

- `krill-plugin.json` — schema v1 manifest; `entry` points at `plugin.json`.
- `plugin.json` — declarative command, shortcut, and settings-page metadata.

Licensed under Apache-2.0, like Krill.
