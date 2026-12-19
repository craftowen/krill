# Hello Data

A minimal **data-tier** Krill plugin. It contains only data (a small set of theme
colors), requests no permissions, and runs no code.

## Install

Copy this whole directory into your Krill plugins directory and enable it:

```
<state dir>/plugins/hello-data/
```

Default plugins directories:

- Windows: `%LOCALAPPDATA%\Krill\plugins\hello-data`
- macOS: `~/Library/Application Support/<bundle>/plugins/hello-data`
- Linux: `~/.local/share/<bundle>/plugins/hello-data`

Then enable it:

```sh
krill plugins enable hello-data
```

or use **Settings → Plugins** in the desktop app.

## Usage

Data-tier plugins are interpreted by Krill; they do not execute code. This example
ships `themes/hello-data.json` with a small color palette that Krill can use as a
theme (theme loading itself is a planned follow-up in this release — see
[docs/PLUGINS.md](../../docs/PLUGINS.md)).

Confirm discovery with:

```sh
krill plugins list --json
```

## Files

- `krill-plugin.json` — schema v1 manifest (`tier: "data"`, no permissions).
- `themes/hello-data.json` — example theme colors data file.

Licensed under Apache-2.0, like Krill.
