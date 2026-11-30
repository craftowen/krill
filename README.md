<h1 align="center">
  <a href="https://krill.page/en"><img src="https://krill.page/icon-192.png" alt="Krill" width="56" valign="middle" /></a> Krill
</h1>

<p align="center">
  <a href="https://github.com/craftowen/krill/stargazers"><img src="https://img.shields.io/github/stars/craftowen/krill?style=flat&amp;label=%E2%98%85&amp;color=ff5238" alt="GitHub stars" /></a>
  <a href="https://github.com/craftowen/krill/releases/latest"><img src="https://img.shields.io/github/v/release/craftowen/krill?style=flat&amp;color=2a3040" alt="Latest release" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-3b82f6?style=flat" alt="License: Apache-2.0" /></a>
  <img src="https://img.shields.io/badge/macOS%20Apple%20Silicon%20%7C%20Windows%20x64%20%7C%20Mobile%20PWA-10b981?style=flat" alt="Platforms: macOS Apple Silicon, Windows x64 preview, Mobile PWA" />
</p>

<p align="center">
  <sub><a href="README.ko.md">한국어</a> · <a href="README.zh-CN.md">简体中文</a> · <a href="README.ja.md">日本語</a> · <a href="https://krill.page/en">Website</a> · <a href="https://krill.page/en/docs">CLI Reference</a> · <a href="GETTING_STARTED.md">Getting Started</a> · <a href="https://github.com/craftowen/krill/releases/latest">Releases</a></sub>
</p>

<p align="center">
  <strong>Run many CLI coding agents side by side in a native app — no Electron, no web view.</strong><br/>
  Claude Code, Codex, Antigravity, Cursor, and OpenCode each get a Git worktree and terminal. Step in by chat while an agent works, leave long jobs to Bots, and check in from your phone.
</p>

<p align="center">
  <a href="https://krill.page/en"><img src="https://krill.page/krill-demo.gif" alt="Krill 0.4.3 demo: three worktrees in parallel, a follow-up sent by chat mid-task, and Bots on the phone PWA" width="960" /></a>
  <br/>
  <sub>30-second demo in a sample repository (Krill 0.4.3): 3 worktrees in parallel → a follow-up by chat while the agent works → Bots on the phone PWA. <a href="https://krill.page/krill-demo.mp4">MP4</a></sub>
</p>

- **Step in while agents work.** Send follow-ups mid-turn, switch the model, press `Esc` to stop. Hit a usage limit? Switch accounts from the banner in one click and the work continues.
- **Leave agents running as Bots, check from your phone.** Bots come back after a reboot and tell you why they are waiting; the phone PWA has five tabs and local voice input.
- **Windows, Korean included.** Hangul IME composition is protected, background Git does not flash console windows, and the installer speaks Korean and English. Free and open source (Apache-2.0).

---

## Why Krill over Orca (Electron) &amp; `tmux`?

Agent workspaces like [Orca](https://github.com/stablyai/orca) already keep terminal sessions alive across app restarts and manage Git worktrees. **Session survival across app restarts is table stakes — not the differentiator.**

The difference is **resource efficiency and process architecture**. Orca is built on Electron (Chromium + Node.js), spawning separate main, GPU, renderer, and daemon processes. Krill delivers the same parallel-agent workflow as a **single Rust (`gpui`) UI process with no Electron or web view**, attaching UI render state only to visible panes while keeping terminal state in a single lightweight daemon (`krilld`) backed by a panic-free PTY parent (`krill-holder`).

### Measured: Krill 0.4.3 vs. Orca 1.4.283 (2026-11-30, screen on)

| Metric (10 terminals, 3-run median) | Krill 0.4.3 | Orca 1.4.283 | Krill vs. Orca |
|---|---:|---:|---|
| Memory (`phys_footprint`, all app + daemon processes) | **137.4 MiB** | 1,208.5 MiB | about 1/9th |
| Idle CPU (30 s average after output, screen on) | **3.4%** | 50.2% | about 1/15th |
| Install size (`.app` bundle) | **168.8 MiB** | 662.9 MiB | about 1/4th |

<details>
<summary><strong>Measurement conditions</strong></summary>

- Mac mini (Apple M6, 32 GB, macOS 27.2.1), display on and unlocked. Krill 0.4.3 from `/Applications`; Orca 1.4.283 is the latest GitHub release (arm64 zip, SHA-512 matched to its update manifest). Both run unmodified.
- Fresh isolated profile per run, `1200×760pt` window, 10 login-shell tabs in the same 1-commit Git repository with one tab visible. Each tab prints 20,000 lines (~2.8 MB of Korean, ANSI color, and >120-column text) and then idles.
- 30 s after output, `phys_footprint` is sampled 3 times at 5 s intervals and the per-process medians are summed across every app, helper, GPU, renderer, and daemon process; then idle CPU is measured for 30 s. Login shells and generators are excluded on both sides. Agent processes are excluded because they are identical in both apps.
- 3 repetitions per app with alternating order; 6/6 runs valid. One shared workstation (1-minute load average 3.1–5.0), so CPU can fluctuate more than memory.

</details>

---

## Features

<table>
<tr>
<td width="50%" valign="top">

### 1. Step In While Agents Work
Agent sessions open as a chat next to the terminal. Send a follow-up while the agent is still working, change the model or reasoning effort mid-session, and press `Esc` to stop a turn. When an account hits its usage limit, switch accounts from the banner in one click and the interrupted turn continues.

<a href="https://krill.page/shot-chat.png"><img src="https://krill.page/shot-chat.png" alt="Krill chat view with a follow-up sent while Claude Code is working" width="100%" /></a>

</td>
<td width="50%" valign="top">

### 2. Bots You Can Leave Running
Give a bot a folder, an agent, and a role, then leave it in the sidebar. Bots have their own chat, group chats, and templates, show why they are waiting when they need you, and their sessions are restored after a reboot.

<a href="https://krill.page/shot-bots.png"><img src="https://krill.page/shot-bots.png" alt="Krill Bots sidebar and bot chat" width="100%" /></a>

</td>
</tr>
<tr>
<td width="50%" valign="top">

### 3. Check In From Your Phone
Scan a QR code in **Settings → Mobile** to open an end-to-end encrypted (**ChaCha20-Poly1305**, `HKDF-SHA256`) phone web app (PWA) over Relay or Tailscale. Five tabs cover Bots, Projects, To Do, Usage, and Settings. Dictate prompts with local voice input on desktop and phone.

The desktop signs in with Google only when you choose the hosted relay; the phone authenticates with its QR pairing or saved device key. [Mobile Setup →](https://krill.page/en/docs#mobile)

</td>
<td width="50%" valign="top">

<a href="https://krill.page/shot-mobile.png"><img src="https://krill.page/shot-mobile.png" alt="Krill mobile PWA with the five-tab bottom bar" width="100%" /></a>

</td>
</tr>
<tr>
<td width="50%" valign="top">

### 4. Sessions That Outlive the App
Quit, crash, or update `krill-app` while your agents keep working in the background. Reopen the app (or run `krill attach <id>`) to replay retained keyframes and `zstd` scrollback segments, with explicit `Gap` markers if retention overflows.

[Architecture §4.1 →](docs/ARCHITECTURE.md#41-장애별-보장-범위-규범) (Korean)

</td>
<td width="50%" valign="top">

### 5. Parallel Git Worktrees &amp; Diff Review
Create an isolated Git worktree per task from the sidebar or via `krill worktree new`, review repository setup scripts before running them, inspect changes across 5 review tabs (`Changes`, `Files`, `Search`, `Checks`, `History`), and drop inline diff comments right beside the terminal.

[Getting Started →](GETTING_STARTED.md)

</td>
</tr>
<tr>
<td width="50%" valign="top">

### 6. Waiting Agents First (`Needs You`)
Built-in lifecycle hooks (`krill hook install`) track 6 states — `working`, `waiting`, `done`, `blocked`, `idle`, and `exited` — surfacing agents that need your input at the top of the **Needs You** queue, macOS notifications, and Dock badges.

[CLI Hooks Reference →](https://krill.page/en/docs#c-agents)

</td>
<td width="50%" valign="top">

### 7. Multi-Agent Task DAGs &amp; Decision Gates
Let a coordinator agent break down dependent tasks (`krill orchestration run-create`, `task-create`), spawn worker agents in isolated worktrees (`worker-start`), exchange blocking `ask`/`reply` messages, and pause at human decision gates (`gate-create`).

[Orchestration Docs →](https://krill.page/en/docs#c-orch)

</td>
</tr>
<tr>
<td width="50%" valign="top">

### 8. 1-Click Sandboxed Artifacts (`share.krill.page`)
Publish agent-generated HTML reports, architecture diagrams, and Markdown documents as a single sandboxed public link (configurable expiry, including no expiry; 10 MiB limit) and update or revoke the same URL anytime with `krill artifacts share`.

[Artifacts Guide →](docs/ARTIFACTS.md)

</td>
<td width="50%" valign="top">

### 9. Windows, Korean Included
The Windows x64 preview protects Hangul IME composition in the terminal and chat, runs background Git without flashing console windows, and ships a Korean and English installer.

[Windows packaging →](packaging/windows/README.md) (Korean)

</td>
</tr>
</table>

**Also in the box:**

- **Headless `krill` CLI &amp; Remote SSH Hosts** — Drive every session, worktree, and orchestration run without the GUI (`krill ls`, `new`, `send`, `read`, `wait`, `attach`, `handoff`) or across supported remote Mac hosts (`krill --host user@host`).
- **Account Switcher (`krill account`)** — Manage multiple agent accounts, inspect usage, and switch accounts by hand; the usage-limit banner offers a one-click switch.
- **Scheduled Agent Runs (`krill schedule`)** — Run recurring agent tasks on a UTC cron schedule ([Scheduling docs](docs/SCHEDULING.md)).
- **45 Terminal Themes &amp; First-Class Korean IME** — Ships with 15 Krill themes (including **Krill Deep**) plus 30 Orca-compatible built-in themes (and Ghostty/Warp theme import) and a dedicated Hangul IME composition state machine.
- **Quick Open &amp; Workspace Context** — Search across worktrees, sessions, files, detected local server ports (`krill ports`), and attached reference URLs (`krill reference`).

---

## Supported Agents

Works with **any CLI agent or TUI** — if it runs in a terminal, it gets persistent PTY protection in Krill. Built-in profiles and status hooks (`krill hook install`) are included for:

<p>
  <kbd>Claude Code</kbd> &nbsp;
  <kbd>OpenAI Codex</kbd> &nbsp;
  <kbd>Antigravity (agy)</kbd> &nbsp;
  <kbd>Cursor CLI</kbd> &nbsp;
  <kbd>OpenCode</kbd> &nbsp;
  <kbd>+ any shell, dev server, or TUI</kbd>
</p>

---

## Install a Release

Binary installation does **not** require Rust or a source build. Install and authenticate your chosen AI agent separately; Git is needed for Git worktrees. Krill does not include agent subscriptions or credentials.

Usage metrics are enabled by default without a consent dialog: a random installation ID, first launch, app launches, daily interaction, version, OS, and architecture. Prompts, terminal output, commands, project paths, and account details are excluded. Run `krill telemetry disable` to stop collection; `DO_NOT_TRACK=1` also disables it. See [usage metrics](services/telemetry/CLIENT.md) for delivery status and operator setup. Error reporting has a separate, default-off setting.

### macOS (Apple Silicon `arm64`)

The installer requires Bash, `curl`, Python 3, and the macOS system archive/signature tools. It installs `/Applications/Krill.app`, links the CLI at `~/.local/bin/krill`, and opens the app:

```sh
curl -fsSL https://krill.page/install.sh -o /tmp/krill-install.sh
# Review the installer before running it.
bash /tmp/krill-install.sh
export PATH="$HOME/.local/bin:$PATH"
krill --help
```

The macOS release is **not notarized**. The installer verifies the archive checksum and app signature and removes the downloaded app's quarantine attribute. A valid local/ad-hoc signature is not Apple Developer ID approval. See [packaging details](packaging/README.md) (Korean).

### Windows (`x64` Preview)

In PowerShell, download and review the installer, then run it:

```powershell
Invoke-WebRequest https://krill.page/install.ps1 -OutFile "$env:TEMP\krill-install.ps1"
Get-Content "$env:TEMP\krill-install.ps1"
powershell -ExecutionPolicy Bypass -File "$env:TEMP\krill-install.ps1"
```

The installer verifies the ZIP's SHA-256, installs under `%LOCALAPPDATA%\Programs\Krill`, adds a Start menu shortcut and user `PATH` entry, and opens the app. Open a new terminal for the updated `PATH`, then run `krill --help`. Windows Authenticode signing remains pending; checksum or update-signature verification does not mean the app has a trusted publisher signature.

[Release assets](https://github.com/craftowen/krill/releases/latest) · [Windows packaging](packaging/windows/README.md) (Korean). Check the assets attached to the release you choose; do not infer downloads from source directories. The Homebrew tooling currently assembles a personal tap, rather than providing an official Homebrew installation command.

### Platform Support Matrix

| Platform | Current scope | Installation |
|---|---|---|
| **macOS, Apple Silicon (`arm64`)** | Primary desktop platform | Release app and CLI, or source build |
| **Windows, `x64`** | Native desktop preview; desktop GUI, interactive logon, sleep, and reboot behavior still need validation beyond the recorded Windows Server VM tests | Windows release ZIP and PowerShell installer |
| **Mobile (iOS / Android)** | Companion web app (PWA) paired via QR code over Relay or Tailscale (ChaCha20-Poly1305 E2EE) | Scan QR from **Settings → Mobile** in the Mac or Windows app (no app-store binary) |
| **macOS, Intel (`x86_64`)** | Not supported for this public preview | No supported release bundle or source-install promise |
| **Windows 11, ARM64** | Runs the `x64` package through Windows 11 x64 emulation; no native ARM64 build | Same Windows release ZIP and PowerShell installer |
| **Windows 10 on ARM / 32-bit Windows** | Not supported | No release package |

Platform-specific failure guarantees and validation scope follow [Architecture §4.1](docs/ARCHITECTURE.md#41-장애별-보장-범위-규범) (Korean).

---

## First Successful Session

1. Open Krill and use **Open folder…** to select a local Git repository. On first launch, Krill automatically follows your OS language (English on non-Korean systems), and you can switch anytime in **Settings → Appearance → Language**.
2. Open the **New session** (`+`) menu and choose **Terminal**, or choose an installed, authenticated agent such as Claude Code or Codex. Ask the agent to inspect the repository.
3. Use **New worktree** in the sidebar, enter a unique name, and choose **Create**. Review any setup script before approving it, or choose **Skip setup**. Start a second agent there to work independently.
4. Record the session IDs with `krill ls`. Quit and reopen the app while leaving the session tabs intact; check that the running sessions reconnect with the same IDs. Closing a session tab/pane explicitly terminates that session.

For copyable GUI, CLI, and source-build walkthroughs, see [Getting started](GETTING_STARTED.md).

---

## What Survives a Failure

| Event | Running agent process | Output and recovery |
|---|---|---|
| **App quit, crash, or restart** | Continues while the session services remain alive | Reconnect to the same session; retained history is bounded and overflow can produce a `Gap` |
| **`krilld` crash** | Can continue because the holder retains the PTY/handles | Bytes read but not yet recorded may be lost; recovery marks a `Gap` |
| **Both session services stop, or the machine reboots** | Does not survive | Saved history is not a live process; agent conversation resume is a separate action |

This is continuity across app restarts, not a guarantee against every form of data loss. Platform-specific recovery and validation limits are defined in [Architecture §4.1](docs/ARCHITECTURE.md#41-장애별-보장-범위-규범) (Korean).

---

## Build and Contribute

Source builds need Rust **1.98 or newer** (MSRV in [Cargo.toml](Cargo.toml), Homebrew `rustc` recommended, `rustup` not required), Git, and macOS Command Line Tools on Apple Silicon. Python 3.9+ is needed for release assembly scripts; a full Xcode installation and Apple Developer membership are not required for local source execution. Follow the [source walkthrough](GETTING_STARTED.md#build-from-source-on-macos).

[Contributing](CONTRIBUTING.md) explains checks by change scope: Markdown-only changes use `git diff --check`; the full `scripts/check.sh` is a release-candidate gate. [Security policy and private reporting](SECURITY.md) · [Code of conduct](CODE_OF_CONDUCT.md).

Design documents currently remain in Korean: [Architecture](docs/ARCHITECTURE.md), [Roadmap](docs/ROADMAP.md), [Code conventions](docs/CONVENTIONS.md), [UI style guide](docs/STYLEGUIDE.md).

---

## License

Apache-2.0 — [LICENSE](LICENSE), Copyright 2026 Krill contributors. See [third-party notices](THIRD_PARTY_NOTICES.md) and [license records](docs/licensing/README.md) (Korean). Do not read or copy Zed's GPL-3.0 `terminal` or `terminal_view` code when contributing; credit any permitted Orca source reuse as described in [Contributing](CONTRIBUTING.md).
