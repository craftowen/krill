# Krill Plugin Authoring Guide

Krill plugins extend the app with zero external runtime dependencies and without jeopardizing terminal session survival (`krill-holder` never loads plugins).

## Execution Tiers

| Tier | `execution` | Capabilities | Approval model |
| --- | --- | --- | --- |
| Tier 0 | `"data"` | Custom app UI themes, terminal ANSI themes, language packs, agent presets, screen rules, agent skills | 1-click install and enable |
| Tier 1 | `"declarative"` | All Tier 0 capabilities plus commands (closed built-in actions or quick commands), keybindings, quick commands, and static status bar items | Explicit consent review required before enabling and on any content change |

No arbitrary code execution (JavaScript, shell scripts, or native libraries) is permitted in Tier 0 or Tier 1 plugins.

## Quick Start

1. Create a folder with `krill-plugin.json` (referencing `examples/plugins/krill-plugin.v2.schema.json`).
2. Validate locally without starting the daemon:
   ```bash
   krill plugin validate ./my-plugin
   ```
3. Inspect and install locally or from a pinned Git URL:
   ```bash
   krill plugin inspect ./my-plugin
   krill plugin install ./my-plugin --approve
   krill plugin install https://github.com/alice/krill-ocean-theme.git --ref v1.0.0 --approve
   ```
4. During development, link a folder live and reload on edits:
   ```bash
   krill plugin dev add ./my-plugin
   krill plugin reload
   ```

## App UI Themes (`contributes.themes`)

Each theme JSON specifies `"base": "dark" | "light"` and a `"tokens"` map of hex colors (`#RRGGBB` or `#RRGGBBAA`). Only `--background` and `--foreground` are required; Krill derives all remaining semantic surface, border, and hover tokens automatically and enforces WCAG AA contrast (4.5:1 for text, 3.0:1 for focus rings). Any token failing contrast falls back to the base built-in palette with a warning in `Settings -> Plugins`.

Security surfaces (such as the plugin consent review card) always render with Krill's built-in palette and cannot be restyled by plugins.

## Terminal Themes (`contributes.terminalThemes`)

Each terminal theme JSON specifies `"mode": "dark" | "light"` and `"terminal"` containing hex colors (`background`, `foreground`, optional `cursor`, `selectionBackground`, and ANSI 16 colors `black` through `brightWhite`). Selecting a plugin terminal theme in `Settings -> Appearance` pushes the palette directly to `krilld` via `FEAT_THEME`.

## Language Packs (`contributes.languagePacks`)

Each language pack JSON specifies `"locale"` (BCP-47 tag such as `"ja"`, `"fr"`, `"zh-CN"`) and `"strings"` mapping Krill catalog keys (`"settings.TAB_PLUGINS"`, etc.) to translated UTF-8 text. Missing keys automatically fall back to Krill's built-in language.

## Declarative Extensions (`execution: "declarative"`)

- **Commands**: Map to a closed built-in Krill action (`settings.open`, `jump.open`, `terminal.new`, etc.) or reference a plugin `quickCommand` by ID.
- **Keybindings**: Bind normalized chords (`mod+shift+k`, where `mod` maps to `Cmd` on macOS and `Ctrl` on Windows/Linux). Built-in Krill bindings and user `keys.toml` overrides always win; cross-plugin chord conflicts are isolated automatically.
- **Quick Commands**: Appear in the desktop command palette, toolbar quick menu, and Krill Mobile PWA quick actions sheet.
- **Status Bar Items**: Up to 4 items per plugin (8 globally across all plugins) rendered cleanly in the desktop status bar.

## Examples

See working plugins in:
- `examples/plugins/example-ocean-theme` (`data` tier: dark/light app themes, terminal theme, Japanese language pack, agent skill)
- `examples/plugins/example-dev-shortcuts` (`declarative` tier: quick commands, commands, keybindings, status bar item)
