//! MK-048 hook definitions. Sources: <https://learn.chatgpt.com/docs/hooks>,
//! <https://cursor.com/docs/hooks>,
//! <https://opencode.ai/docs/plugins/>. Codex uses MK-012 session flags, never an auth overlay.

use std::io;
use std::path::Path;

use serde_json::json;

/// Supported persistent hook integrations. Claude uses per-session settings (MK-040).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Agent {
    Codex,
    OpenCode,
    Cursor,
    Agy,
    Pi,
}

impl Agent {
    pub fn parse(id: &str) -> Option<Self> {
        match id {
            "codex" => Some(Self::Codex),
            "opencode" | "opencode2" => Some(Self::OpenCode),
            "cursor" => Some(Self::Cursor),
            "pi" => Some(Self::Pi),
            "agy" | "antigravity" => Some(Self::Agy),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
            Self::Cursor => "cursor",
            Self::Agy => "agy",
            Self::Pi => "pi",
        }
    }

    pub fn events(self) -> &'static [&'static str] {
        match self {
            Self::Codex => &[
                "SessionStart",
                "UserPromptSubmit",
                "PreToolUse",
                "PostToolUse",
                "PermissionRequest",
                "Stop",
                "Interrupt",
                "SessionEnd",
            ],
            // Observational events only: never return an allow/deny decision to Cursor.
            Self::Cursor => &[
                "sessionStart",
                "beforeSubmitPrompt",
                "afterShellExecution",
                "afterMCPExecution",
                "stop",
                "sessionEnd",
            ],
            Self::Agy => &[
                "PreInvocation",
                "PostInvocation",
                "Stop",
                "PreToolUse",
                "PostToolUse",
            ],
            Self::OpenCode | Self::Pi => &[],
        }
    }
}

/// `krill hook install`의 설치 receipt. krilld가 Codex 세션 인자를 이 receipt의 고정 명령으로 만든다.
pub fn receipt(state: &Path, agent: Agent) -> std::path::PathBuf {
    state.join("hooks").join(format!("{}.json", agent.id()))
}

/// POSIX single-quote escaping. No command substitution, even for unusual install paths.
pub fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\"'\"'"))
}

/// Fixed command: pane identity stays in the environment so Codex trust hashes stay stable.
pub fn command(exe: &Path, agent: Agent) -> Option<String> {
    let exe = exe.to_str()?;
    #[cfg(windows)]
    match agent {
        Agent::Codex => return Some(windows_codex_command(exe)),
        Agent::Cursor => return Some(windows_cursor_command(exe)),
        _ => {}
    }
    Some(format!(
        "if [ -n \"${{MK_PANE_ID:-}}\" ]; then exec {} hook {}; else printf '{{}}\\n'; fi",
        shell_quote(exe),
        agent.id()
    ))
}

/// Codex runs Windows hooks as `cmd.exe /C "<command>"`, and npm's `codex.cmd` passes every
/// session `-c` flag through one cmd.exe line (8191 characters). Run krill directly: its
/// Windows hook answers and exits outside a Krill pane. cmd.exe expands `%NAME%` even inside
/// quotes, so only such rare paths keep the encoded PowerShell wrapper.
#[cfg(any(windows, test))]
fn windows_codex_command(exe: &str) -> String {
    if exe.contains('%') {
        windows_powershell_codex_command(exe)
    } else {
        format!("\"{exe}\" hook codex")
    }
}

/// Cursor runs Windows hooks through PowerShell and pipes the event JSON to stdin
/// (<https://cursor.com/docs/hooks>). The call operator keeps the path a literal string.
#[cfg(any(windows, test))]
fn windows_cursor_command(exe: &str) -> String {
    format!("& '{}' hook cursor", exe.replace('\'', "''"))
}

/// Prefix of the Windows Codex wrapper used before the direct command. Older receipts
/// store it; npm's `codex.cmd` cannot start with it (cmd.exe line limit).
pub const POWERSHELL_CODEX_PREFIX: &str =
    "powershell.exe -NoLogo -NoProfile -NonInteractive -EncodedCommand ";

#[cfg(any(windows, test))]
fn windows_powershell_codex_command(exe: &str) -> String {
    use base64::Engine as _;
    // Encoding protects the literal path; ProcessStartInfo forwards raw stdin
    // without PowerShell's object pipeline.
    let script = format!(
        "$ErrorActionPreference='Stop'; \
         if (-not $env:MK_PANE_ID) {{ [Console]::WriteLine('{{}}'); exit 0 }}; \
         $info=[Diagnostics.ProcessStartInfo]::new(); \
         $info.FileName='{}'; $info.Arguments='hook codex'; \
         $info.UseShellExecute=$false; $info.RedirectStandardInput=$true; \
         $info.CreateNoWindow=$true; $child=[Diagnostics.Process]::Start($info); \
         try {{ [Console]::OpenStandardInput().CopyTo($child.StandardInput.BaseStream) }} \
         finally {{ $child.StandardInput.Close() }}; \
         $child.WaitForExit(); $code=$child.ExitCode; $child.Dispose(); exit $code",
        exe.replace('\'', "''")
    );
    let bytes: Vec<_> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    format!("{POWERSHELL_CODEX_PREFIX}{encoded}")
}

#[cfg(all(windows, test))]
mod windows_tests;

/// Event from Codex's synthetic session layer key. Keep the original key when
/// persisting trust: Windows uses C:\\<session-flags> while Unix uses /<session-flags>.
pub fn codex_session_event(key: &str) -> Option<&str> {
    let tail = key
        .strip_prefix("/<session-flags>/config.toml:")
        .or_else(|| key.strip_prefix(r"C:\<session-flags>\config.toml:"))
        .or_else(|| key.strip_prefix("C:/<session-flags>/config.toml:"))?;
    let (event, slot) = tail.split_once(':')?;
    (!event.is_empty() && slot == "0:0").then_some(event)
}

/// Marker present in non-blocking, fail-open Antigravity (`agy`) hook commands.
/// Earlier receipts wrote synchronous `exec <krill> hook agy ...` commands where
/// macOS `syspolicyd` stalls or binary errors triggered `agy`'s 10s SIGKILL and
/// blocked all fail-closed `PreToolUse` tool calls.
pub const AGY_ASYNC_HOOK_MARKER: &str = "MK_HOOK_PPID";

/// Pass-through stdout payload emitted by current Krill `agy` `PreToolUse` hooks.
const AGY_PRE_TOOL_USE_ALLOW_DECISION: &str = r#""decision":"allow""#;

/// Legacy stdout payload emitted by older Krill `agy` `PreToolUse` hooks.
/// Antigravity 1.6.7+ honors `{"decision":"ask"}` even under
/// `--dangerously-skip-permissions`, causing spurious permission prompts.
const AGY_LEGACY_PRE_TOOL_USE_DECISION: &str = r#""decision":"ask""#;

/// Returns whether a Krill `agy` command string still uses a superseded wrapper:
/// missing `MK_HOOK_PPID`, emitting the legacy `{"decision":"ask"}` payload, or
/// (for `PreToolUse`) missing the `{"decision":"allow"}` pass-through payload
/// such as intermediate builds that emitted empty stdout.
fn agy_command_needs_upgrade(event: Option<&str>, command: &str) -> bool {
    if !command.contains("hook agy") {
        return false;
    }
    if !command.contains(AGY_ASYNC_HOOK_MARKER)
        || command.contains(AGY_LEGACY_PRE_TOOL_USE_DECISION)
    {
        return true;
    }
    let is_pre_tool_use = event == Some("PreToolUse") || command.contains("PreToolUse");
    is_pre_tool_use && !command.contains(AGY_PRE_TOOL_USE_ALLOW_DECISION)
}

/// Returns whether an Antigravity `hooks.json` document is missing Krill's hook
/// bundle or still contains a superseded Krill `agy` command (`hook agy` without
/// `MK_HOOK_PPID`, with the legacy `{"decision":"ask"}` payload, or a `PreToolUse`
/// command missing the `{"decision":"allow"}` pass-through payload).
///
/// Only commands inside the top-level `"krill"` object that invoke `hook agy`
/// are inspected, so third-party hooks (such as `"orca-status"`) that emit
/// `{"decision":"ask"}` intentionally never trigger an upgrade.
#[must_use]
pub fn agy_hooks_need_upgrade(content: &str) -> bool {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(content) else {
        return false;
    };
    let Some(krill_bundle) = val.as_object().and_then(|o| o.get("krill")) else {
        return true;
    };
    let Some(bundle_obj) = krill_bundle.as_object() else {
        return false;
    };
    let mut saw_krill_command = false;
    let mut needs_upgrade = false;
    for (event, value) in bundle_obj {
        visit_json_commands_value(value, &mut |cmd| {
            if cmd.contains("hook agy") {
                saw_krill_command = true;
                if agy_command_needs_upgrade(Some(event.as_str()), cmd) {
                    needs_upgrade = true;
                }
            }
        });
    }
    !saw_krill_command || needs_upgrade
}

fn visit_json_commands_value(value: &serde_json::Value, f: &mut impl FnMut(&str)) {
    if let Some(obj) = value.as_object() {
        for (key, child) in obj {
            if key == "command"
                && let Some(cmd) = child.as_str()
            {
                f(cmd);
            } else {
                visit_json_commands_value(child, f);
            }
        }
    } else if let Some(arr) = value.as_array() {
        for item in arr {
            visit_json_commands_value(item, f);
        }
    }
}

fn is_legacy_krill_agy_hook_entry(event: &str, entry: &serde_json::Value) -> bool {
    entry
        .get("command")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|cmd| agy_command_needs_upgrade(Some(event), cmd))
}

/// Wrap an Antigravity (`agy`) hook command in `/bin/sh -c` with immediate fail-open
/// output (`{"decision":"allow"}` pass-through on `PreToolUse`, `{"decision":""}` on `Stop`,
/// `{}` otherwise), platform-binary stdin draining, and asynchronous background delivery to
/// `krill hook` with `MK_HOOK_PPID` preserved for daemon session attribution.
#[must_use]
pub fn agy_event_command(command: &str, event: &str) -> String {
    let response = if event == "PreToolUse" {
        r#"{"decision":"allow"}"#
    } else if event == "Stop" {
        r#"{"decision":""}"#
    } else {
        "{}"
    };
    let event_q = shell_quote(event);
    let runner = command
        .strip_prefix("if [ -n \"${MK_PANE_ID:-}\" ]; then exec ")
        .and_then(|s| s.strip_suffix("; else printf '{}\\n'; fi"))
        .unwrap_or(command)
        .replace("hook agy", &format!("hook agy {event_q}"));
    let script = format!(
        "export MK_HOOK_EVENT={event_q} {AGY_ASYNC_HOOK_MARKER}=\"${{PPID:-}}\"; \
         printf '{response}\\n'; \
         exec 3<&0; \
         if [ -n \"${{MK_PANE_ID:-}}\" ]; then \
           ( payload=$(command -p head -c 262144 <&3 2>/dev/null); \
             {{ command -p cat <&3 || :; }} >/dev/null 2>&1; \
             exec 3<&-; \
             printf '%s' \"$payload\" | {runner} >/dev/null 2>&1 ) >/dev/null 2>&1 & \
         else \
           {{ {{ command -p cat 2>/dev/null || cat; }} <&3 || :; }} >/dev/null 2>&1 & \
         fi; \
         exec 3<&-"
    );
    format!("/bin/sh -c {}", shell_quote(&script))
}

/// Session-only overrides. Pass these to both app-server trust discovery and the TUI launcher.
/// A JSON string is also a valid TOML basic string (commands contain no control characters).
pub fn codex_args(command: &str) -> Vec<String> {
    let quoted = serde_json::Value::String(command.to_owned()).to_string();
    Agent::Codex
        .events()
        .iter()
        .flat_map(|event| {
            [
                "-c".to_owned(),
                format!("hooks.{event}=[{{hooks=[{{type=\"command\",command={quoted}}}]}}]"),
            ]
        })
        .collect()
}

/// Version marker present in `OpenCode` v1+v2 dual server/TUI plugins.
pub const OPENCODE_HOOK_MARKER: &str = "krill-opencode-hook-v3";

/// Version marker present in non-blocking, lifecycle-complete Pi extensions.
pub const PI_EXTENSION_MARKER: &str = "krill-pi-ext-v2";

fn opencode_plugin_body(exe_json: &str, tui_only: bool) -> String {
    let tui_only_flag = if tui_only { "true" } else { "false" };
    let exports = if tui_only {
        r#"export default {
  id: "krill-opencode-status",
  setup: setupOpenCode2,
};"#
    } else {
        r#"export const KrillHook = async () => {
  if (!process.env.MK_PANE_ID) return {};
  return {
    event: async ({ event }) => {
      if (!process.env.MK_PANE_ID || !event) return;
      const name = mapV1Event(event);
      if (!name) return;
      enqueue({
        hook_event_name: name,
        session_id: event.properties?.sessionID ?? event.properties?.info?.id,
      });
    },
  };
};

export default {
  id: "krill-opencode-status",
  server: KrillHook,
  setup: setupOpenCode2,
};"#
    };
    format!(
        r#"// Krill managed hook (MK-048) [{OPENCODE_HOOK_MARKER}].
import {{ spawn }} from "node:child_process";
import {{ existsSync }} from "node:fs";
import {{ dirname, join }} from "node:path";
import {{ fileURLToPath }} from "node:url";

const EXE = {exe_json};
const TUI_ONLY = {tui_only_flag};
const PERMISSION_SETTLE_MS = 500;
const TUI_TICK_MS = 200;
const MAX_TRACKED_ITEMS = 64;
const MAX_RESOLVED_IDS = 256;
const MAX_QUEUE = 32;
const NOOP = () => {{}};

let inFlight = false;
const queue = [];

function flushQueue() {{
  if (inFlight || queue.length === 0) return;
  const payload = queue.shift();
  inFlight = true;
  let settled = false;
  let timer = null;
  const done = () => {{
    if (settled) return;
    settled = true;
    if (timer) {{
      clearTimeout(timer);
      timer = null;
    }}
    inFlight = false;
    flushQueue();
  }};
  try {{
    if (typeof Bun !== "undefined" && typeof Bun.spawn === "function") {{
      const proc = Bun.spawn([EXE, "hook", "opencode"], {{
        stdin: new TextEncoder().encode(JSON.stringify(payload)),
        stdout: "ignore",
        stderr: "ignore",
      }});
      timer = setTimeout(() => {{
        try {{
          proc?.kill?.();
        }} catch {{}}
        done();
      }}, 1500);
      timer?.unref?.();
      Promise.resolve(proc?.exited).then(done, done);
      return;
    }}
    const child = spawn(EXE, ["hook", "opencode"], {{
      stdio: ["pipe", "ignore", "ignore"],
      timeout: 1500,
      killSignal: "SIGKILL",
      windowsHide: true,
    }});
    child.on("error", done);
    child.on("close", done);
    child.stdin.on("error", () => {{}});
    child.stdin.end(JSON.stringify(payload));
    child.unref?.();
  }} catch {{
    done();
  }}
}}

function enqueue(payload) {{
  if (!process.env.MK_PANE_ID) return;
  const clean = {{ hook_event_name: payload.hook_event_name }};
  if (typeof payload.session_id === "string" && payload.session_id) {{
    clean.session_id = payload.session_id;
  }}
  if (typeof payload.prompt === "string" && payload.prompt) {{
    clean.prompt = payload.prompt;
  }}
  if (typeof payload.terminationReason === "string" && payload.terminationReason) {{
    clean.terminationReason = payload.terminationReason;
  }}
  if (typeof payload.error === "string" && payload.error) {{
    clean.error = payload.error;
  }}
  if (queue.length > 0) {{
    const tail = queue[queue.length - 1];
    if (
      tail.hook_event_name === clean.hook_event_name &&
      tail.session_id === clean.session_id
    ) {{
      if (tail.prompt && !clean.prompt) clean.prompt = tail.prompt;
      if (tail.terminationReason && !clean.terminationReason) {{
        clean.terminationReason = tail.terminationReason;
      }}
      if (tail.error && !clean.error) clean.error = tail.error;
      queue[queue.length - 1] = clean;
      flushQueue();
      return;
    }}
  }}
  if (queue.length >= MAX_QUEUE) {{
    queue.shift();
  }}
  queue.push(clean);
  flushQueue();
}}

function boundedSetAdd(set, value, max) {{
  if (!value) return;
  set.delete(value);
  set.add(value);
  if (set.size > max) {{
    set.delete(set.values().next().value);
  }}
}}

function boundedMapSet(map, key, value, max) {{
  if (!key) return;
  map.delete(key);
  map.set(key, value);
  if (map.size > max) {{
    map.delete(map.keys().next().value);
  }}
}}

function eventData(details) {{
  if (details?.data && typeof details.data === "object") return details.data;
  if (details?.properties && typeof details.properties === "object") return details.properties;
  return details;
}}

function extractSessionId(details) {{
  const data = eventData(details);
  const sid =
    data?.sessionID ??
    data?.session_id ??
    data?.form?.sessionID ??
    data?.form?.session_id ??
    data?.info?.id ??
    data?.item?.sessionID ??
    details?.sessionID ??
    details?.session_id ??
    details?.form?.sessionID ??
    details?.info?.id ??
    details?.item?.sessionID ??
    details?.properties?.sessionID ??
    details?.properties?.info?.id;
  return typeof sid === "string" && sid && sid !== "global" ? sid : null;
}}

function isStatusBusy(st) {{
  if (typeof st === "string") {{
    return st === "running" || st === "busy" || st === "retry";
  }}
  const t = st?.type;
  return t === "running" || t === "busy" || t === "retry";
}}

function isStatusIdle(st) {{
  if (typeof st === "string") return st === "idle";
  return st?.type === "idle";
}}

function mapV1Event(event) {{
  const names = {{
    "session.created": "SessionStart",
    "session.idle": "Stop",
    "session.deleted": "SessionEnd",
    "permission.asked": "PermissionRequest",
    "permission.updated": "PermissionRequest",
    "permission.replied": "PostToolUse",
    "question.asked": "AskUserQuestion",
    "question.replied": "PostToolUse",
    "question.rejected": "PostToolUse",
  }};
  const data = eventData(event);
  if (event.type === "session.status") {{
    const st = data?.status ?? event.properties?.status;
    if (isStatusBusy(st)) return "UserPromptSubmit";
    if (isStatusIdle(st)) return "Stop";
  }}
  return names[event.type];
}}

function hasSiblingTuiPlugin() {{
  try {{
    const here = dirname(fileURLToPath(import.meta.url));
    return existsSync(join(here, "krill-tui", "tui.js"));
  }} catch {{
    return false;
  }}
}}

function extractError(details) {{
  const data = eventData(details);
  const err = data?.error ?? details?.error ?? details?.properties?.error;
  if (typeof err === "string" && err.trim()) return err.trim();
  if (err && typeof err.message === "string" && err.message.trim()) return err.message.trim();
  if (err && typeof err.type === "string" && err.type.trim()) return err.type.trim();
  if (typeof data?.message === "string" && data.message.trim()) return data.message.trim();
  if (typeof details?.message === "string" && details.message.trim()) return details.message.trim();
  return undefined;
}}

function setupOpenCode2(ctx) {{
  if (!process.env.MK_PANE_ID) return NOOP;
  const isTui =
    typeof ctx?.ui?.router?.current === "function" &&
    typeof ctx?.data?.listen === "function";
  if (isTui) {{
    return setupTui(ctx);
  }}
  if (TUI_ONLY) return NOOP;
  if ((process.argv.includes("serve") || process.argv.includes("service")) && hasSiblingTuiPlugin()) {{
    return NOOP;
  }}
  if (typeof ctx?.event?.subscribe === "function") {{
    return setupServer(ctx);
  }}
  return NOOP;
}}

function paneStatusMemory(ctx) {{
  const initial = {{ owned: [], lastKey: "", lastState: "", lastRoot: "", started: false, endings: [] }};
  try {{
    if (typeof ctx.storage?.memory === "function") {{
      const pair = ctx.storage.memory("krill-pane-status", {{ initial }});
      if (Array.isArray(pair) && pair[0] && typeof pair[1] === "function") return pair;
    }}
  }} catch {{}}
  const local = {{ ...initial }};
  return [local, (mutate) => mutate(local)];
}}

function setupTui(ctx) {{
  const sessionData = ctx.data?.session;
  const hasLiveData = typeof sessionData?.status === "function";
  const [memory, setMemory] = paneStatusMemory(ctx);
  const earlyPrompts = new Map();
  const pendingPrompts = new Map();
  const resolvedIds = new Set();
  const permSeenAt = new Map();
  const fallbackForms = new Map();
  let disposed = false;
  let permTimer = null;

  const clearPermTimer = () => {{
    if (permTimer !== null) {{
      clearTimeout(permTimer);
      permTimer = null;
    }}
  }};

  const rootOf = (sid) => {{
    if (!sid) return null;
    try {{
      const root = sessionData?.root?.(sid);
      if (typeof root === "string" && root) return root;
    }} catch {{}}
    return sid;
  }};

  const familyOf = (root) => {{
    if (!root) return [];
    const out = [root];
    try {{
      const ids = sessionData?.family?.(root);
      if (Array.isArray(ids)) {{
        for (const id of ids) {{
          if (typeof id === "string" && id && !out.includes(id)) out.push(id);
        }}
      }}
    }} catch {{}}
    return out;
  }};

  const currentRouteRoot = () => {{
    try {{
      const route = ctx.ui.router.current();
      if (route?.type === "session" && typeof route.sessionID === "string" && route.sessionID) {{
        return rootOf(route.sessionID);
      }}
    }} catch {{}}
    return null;
  }};

  const isFamilyBusy = (root) => {{
    if (!root || !hasLiveData) return false;
    try {{
      for (const id of familyOf(root)) {{
        if (isStatusBusy(sessionData.status(id))) return true;
      }}
    }} catch {{}}
    return false;
  }};

  const findBlocker = (root, seenPermIds) => {{
    let form = null;
    const hasFormList = typeof sessionData?.form?.list === "function";
    for (const member of familyOf(root)) {{
      try {{
        const perms = sessionData?.permission?.list?.(member);
        if (Array.isArray(perms)) {{
          for (const req of perms) {{
            const id = req?.id;
            if (id && resolvedIds.has(id)) continue;
            const key = id ?? `${{member}}:perm`;
            seenPermIds.add(key);
            if (!permSeenAt.has(key)) permSeenAt.set(key, Date.now());
            if (Date.now() - permSeenAt.get(key) >= PERMISSION_SETTLE_MS) {{
              return {{ kind: "permission", id: key, root }};
            }}
          }}
        }}
      }} catch {{}}
      if (!form && hasFormList) {{
        try {{
          const forms = sessionData.form.list(member);
          if (Array.isArray(forms)) {{
            for (const req of forms) {{
              if (req?.sessionID === "global") continue;
              const id = req?.id;
              if (id && resolvedIds.has(id)) continue;
              form = {{ kind: "form", id: id ?? `${{member}}:form`, root }};
              break;
            }}
          }}
        }} catch {{}}
      }}
    }}
    if (!form && !hasFormList && fallbackForms.has(root)) {{
      const id = fallbackForms.get(root);
      if (!resolvedIds.has(id)) {{
        form = {{ kind: "form", id, root }};
      }}
    }}
    return form;
  }};

  const setEnding = (root, entry) => {{
    setMemory((draft) => {{
      const list = (draft.endings || []).filter((item) => item[0] !== root);
      if (entry) list.push([root, entry]);
      draft.endings = list.slice(-MAX_TRACKED_ITEMS);
    }});
  }};

  const getEnding = (root) => {{
    if (!root) return null;
    const found = (memory.endings || []).find((item) => item[0] === root);
    return found ? found[1] : null;
  }};

  const derive = () => {{
    const routeRoot = currentRouteRoot();
    let owned = Array.isArray(memory.owned) ? [...memory.owned] : [];
    if (routeRoot && !owned.includes(routeRoot) && isFamilyBusy(routeRoot)) {{
      owned.push(routeRoot);
      const early = earlyPrompts.get(routeRoot);
      if (early) {{
        earlyPrompts.delete(routeRoot);
        boundedMapSet(pendingPrompts, routeRoot, early, MAX_TRACKED_ITEMS);
      }}
    }}
    owned = owned.filter((root) => root === routeRoot || isFamilyBusy(root));
    if (owned.join("\n") !== (memory.owned || []).join("\n")) {{
      setMemory((draft) => {{ draft.owned = owned; }});
    }}
    const active = owned.filter(isFamilyBusy);
    const seenPermIds = new Set();
    let waiting = null;
    for (const root of active) {{
      const hit = findBlocker(root, seenPermIds);
      if (hit && !waiting) waiting = hit;
    }}
    for (const key of permSeenAt.keys()) {{
      if (!seenPermIds.has(key)) permSeenAt.delete(key);
    }}
    for (const root of fallbackForms.keys()) {{
      if (!active.includes(root)) fallbackForms.delete(root);
    }}
    if (waiting) {{
      return {{
        state: "waiting",
        kind: waiting.kind,
        root: waiting.root,
        key: `waiting:${{waiting.kind}}:${{waiting.id}}:${{waiting.root}}`,
      }};
    }}
    if (active.length > 0) {{
      const root = active[active.length - 1];
      return {{
        state: "working",
        root,
        key: `working:${{root}}`,
      }};
    }}
    const idleRoot = memory.lastRoot || "";
    return {{
      state: "idle",
      root: idleRoot || null,
      key: `idle:${{idleRoot}}`,
    }};
  }};

  const publish = () => {{
    if (disposed || !hasLiveData) return;
    let level;
    try {{
      level = derive();
    }} catch {{
      return;
    }}
    const isInitial = !memory.started;
    if (!isInitial && level.key === memory.lastKey) return;
    const prevState = memory.lastState;
    setMemory((draft) => {{
      draft.started = true;
      draft.lastKey = level.key;
      draft.lastState = level.state;
      if (level.state !== "idle" && level.root) {{
        draft.lastRoot = level.root;
      }}
    }});
    if (level.state === "waiting") {{
      enqueue({{
        hook_event_name: level.kind === "permission" ? "PermissionRequest" : "AskUserQuestion",
        session_id: level.root,
      }});
      return;
    }}
    if (level.state === "working") {{
      setEnding(level.root, null);
      const prompt = pendingPrompts.get(level.root);
      if (prompt) pendingPrompts.delete(level.root);
      if (prevState === "waiting" && !prompt) {{
        enqueue({{ hook_event_name: "PostToolUse", session_id: level.root }});
      }} else {{
        enqueue({{
          hook_event_name: "UserPromptSubmit",
          session_id: level.root,
          ...(prompt ? {{ prompt }} : {{}}),
        }});
      }}
      return;
    }}
    if (isInitial) {{
      enqueue({{ hook_event_name: "SessionStart", session_id: currentRouteRoot() }});
      return;
    }}
    const root = level.root;
    const ending = getEnding(root);
    const session = root ? sessionData.get?.(root) : null;
    const idleAt = session?.time?.idle;
    const sameTurn = !Number.isFinite(idleAt) || !Number.isFinite(ending?.idleAt) || ending.idleAt === idleAt;
    if (ending?.kind === "interrupted" && sameTurn) {{
      enqueue({{ hook_event_name: "Interrupt", session_id: root }});
      return;
    }}
    if ((ending?.kind === "failed" && sameTurn) || session?.outcome === "failed") {{
      enqueue({{
        hook_event_name: "Stop",
        session_id: root,
        terminationReason: "ERROR",
        error: (sameTurn && ending?.error) || "Turn failed",
      }});
      return;
    }}
    enqueue({{ hook_event_name: "Stop", session_id: root }});
  }};

  const observeEvent = (details) => {{
    const type = details?.type;
    if (typeof type !== "string" || !type) return;
    const data = eventData(details);

    if (type === "server.connected") {{
      if (hasLiveData) {{
        const roots = new Set(memory.owned || []);
        const routeRoot = currentRouteRoot();
        if (routeRoot) roots.add(routeRoot);
        for (const root of roots) {{
          for (const member of familyOf(root)) {{
            try {{ sessionData.permission?.sync?.(member)?.catch?.(NOOP); }} catch {{}}
            try {{ sessionData.form?.sync?.(member)?.catch?.(NOOP); }} catch {{}}
          }}
        }}
      }}
      return;
    }}

    if (type === "permission.replied") {{
      const reqId = data?.requestID ?? data?.id ?? details?.requestID ?? details?.id;
      boundedSetAdd(resolvedIds, reqId, MAX_RESOLVED_IDS);
    }} else if (type === "form.replied" || type === "form.cancelled" || type === "question.replied" || type === "question.rejected") {{
      const reqId = data?.id ?? data?.requestID ?? details?.id ?? details?.requestID;
      boundedSetAdd(resolvedIds, reqId, MAX_RESOLVED_IDS);
    }}

    const sid = extractSessionId(details);
    if (!sid) return;
    const root = rootOf(sid);

    if (type === "session.deleted") {{
      earlyPrompts.delete(root);
      pendingPrompts.delete(root);
      fallbackForms.delete(root);
      if ((memory.owned || []).includes(root)) {{
        setMemory((draft) => {{
          draft.owned = (draft.owned || []).filter((id) => id !== root);
        }});
      }}
      return;
    }}

    const routeRoot = currentRouteRoot();
    const isOwned = (memory.owned || []).includes(root);
    const isThisPane = isOwned || (routeRoot !== null && root === routeRoot);

    if (type === "session.inbox.enqueued") {{
      const item = data?.item ?? details?.item;
      const prompt = item?.payload?.text;
      if (
        sid === root &&
        (!item?.type || item.type === "user") &&
        typeof prompt === "string" &&
        prompt.trim()
      ) {{
        if (isOwned && memory.lastState !== "waiting") {{
          if (hasLiveData && memory.lastState === "working") {{
            enqueue({{ hook_event_name: "UserPromptSubmit", session_id: root, prompt }});
          }} else {{
            boundedMapSet(pendingPrompts, root, prompt, MAX_TRACKED_ITEMS);
          }}
        }} else if (routeRoot !== null && root === routeRoot) {{
          boundedMapSet(pendingPrompts, root, prompt, MAX_TRACKED_ITEMS);
        }} else {{
          boundedMapSet(earlyPrompts, root, prompt, MAX_TRACKED_ITEMS);
        }}
      }}
      if (!hasLiveData && isThisPane) {{
        clearPermTimer();
        enqueue({{
          hook_event_name: "UserPromptSubmit",
          session_id: root,
          ...(typeof prompt === "string" && prompt.trim() ? {{ prompt }} : {{}}),
        }});
      }}
      return;
    }}

    if (type === "form.created" || type === "question.asked" || type === "question.v2.asked") {{
      if (isThisPane) {{
        const reqId = data?.form?.id ?? data?.id ?? details?.form?.id ?? details?.id ?? `${{sid}}:form`;
        boundedMapSet(fallbackForms, root, reqId, MAX_TRACKED_ITEMS);
        if (!hasLiveData) {{
          clearPermTimer();
          enqueue({{ hook_event_name: "AskUserQuestion", session_id: root }});
        }}
      }}
      return;
    }}

    if (sid === root && isThisPane) {{
      if (type === "session.execution.started") {{
        setEnding(root, null);
        if (!hasLiveData) {{
          clearPermTimer();
          enqueue({{ hook_event_name: "UserPromptSubmit", session_id: root }});
        }}
        return;
      }}
      if (type === "session.execution.succeeded") {{
        setEnding(root, null);
        if (!hasLiveData) {{
          clearPermTimer();
          enqueue({{ hook_event_name: "Stop", session_id: root }});
        }}
        return;
      }}
      if (type === "session.execution.failed") {{
        const error = extractError(details) ?? "Turn failed";
        setEnding(root, {{ kind: "failed", error, idleAt: sessionData?.get?.(root)?.time?.idle }});
        if (!hasLiveData) {{
          clearPermTimer();
          enqueue({{ hook_event_name: "Stop", session_id: root, terminationReason: "ERROR", error }});
        }}
        return;
      }}
      if (type === "session.execution.interrupted") {{
        setEnding(root, {{ kind: "interrupted", idleAt: sessionData?.get?.(root)?.time?.idle }});
        if (!hasLiveData) {{
          clearPermTimer();
          enqueue({{ hook_event_name: "Interrupt", session_id: root }});
        }}
        return;
      }}
    }}

    if (hasLiveData || !isThisPane) return;

    if (type === "session.status") {{
      const st = data?.status ?? details?.properties?.status;
      if (isStatusBusy(st)) {{
        clearPermTimer();
        enqueue({{ hook_event_name: "UserPromptSubmit", session_id: root }});
      }} else if (isStatusIdle(st)) {{
        clearPermTimer();
        enqueue({{ hook_event_name: "Stop", session_id: root }});
      }}
      return;
    }}
    if (type === "session.idle") {{
      clearPermTimer();
      enqueue({{ hook_event_name: "Stop", session_id: root }});
      return;
    }}
    if (type === "permission.asked" || type === "permission.v2.asked" || type === "permission.updated") {{
      clearPermTimer();
      permTimer = setTimeout(() => {{
        permTimer = null;
        enqueue({{ hook_event_name: "PermissionRequest", session_id: root }});
      }}, PERMISSION_SETTLE_MS);
      permTimer.unref?.();
      return;
    }}
    if (
      type === "permission.replied" ||
      type === "form.replied" ||
      type === "form.cancelled" ||
      type === "question.replied" ||
      type === "question.rejected"
    ) {{
      clearPermTimer();
      enqueue({{ hook_event_name: "PostToolUse", session_id: root }});
    }}
  }};

  const unsub = ctx.data.listen((ev) => {{
    if (disposed) return;
    try {{
      const details = ev?.details ?? ev;
      if (!details || typeof details.type !== "string") return;
      observeEvent(details);
      publish();
    }} catch {{}}
  }});

  let tick = null;
  if (hasLiveData) {{
    tick = setInterval(() => {{
      try {{ publish(); }} catch {{}}
    }}, TUI_TICK_MS);
    tick.unref?.();
    publish();
  }} else if (!memory.started) {{
    setMemory((draft) => {{ draft.started = true; }});
    enqueue({{ hook_event_name: "SessionStart", session_id: currentRouteRoot() }});
  }}

  return () => {{
    disposed = true;
    clearPermTimer();
    if (tick !== null) {{
      clearInterval(tick);
      tick = null;
    }}
    try {{
      if (typeof unsub === "function") unsub();
    }} catch {{}}
  }};
}}

function setupServer(ctx) {{
  let disposed = false;
  let permTimer = null;
  const controller = typeof AbortController === "function" ? new AbortController() : null;
  const clearPermTimer = () => {{
    if (permTimer !== null) {{
      clearTimeout(permTimer);
      permTimer = null;
    }}
  }};

  const handleEvent = (ev) => {{
    if (disposed) return;
    try {{
      const details = ev?.details ?? ev;
      const type = details?.type;
      if (typeof type !== "string" || !type) return;
      const data = eventData(details);
      const sid = extractSessionId(details);
      if (type === "session.created") {{
        if (!data?.parentID && !data?.info?.parentID && !details?.info?.parentID && !details?.parentID) {{
          enqueue({{ hook_event_name: "SessionStart", session_id: sid }});
        }}
        return;
      }}
      if (type === "session.deleted") {{
        clearPermTimer();
        enqueue({{ hook_event_name: "SessionEnd", session_id: sid }});
        return;
      }}
      if (type === "session.execution.started") {{
        clearPermTimer();
        enqueue({{ hook_event_name: "UserPromptSubmit", session_id: sid }});
        return;
      }}
      if (type === "session.execution.succeeded") {{
        clearPermTimer();
        enqueue({{ hook_event_name: "Stop", session_id: sid }});
        return;
      }}
      if (type === "session.execution.failed") {{
        clearPermTimer();
        enqueue({{
          hook_event_name: "Stop",
          session_id: sid,
          terminationReason: "ERROR",
          error: extractError(details) ?? "Turn failed",
        }});
        return;
      }}
      if (type === "session.execution.interrupted") {{
        clearPermTimer();
        enqueue({{ hook_event_name: "Interrupt", session_id: sid }});
        return;
      }}
      if (
        type === "permission.asked" ||
        type === "permission.v2.asked" ||
        type === "permission.updated"
      ) {{
        clearPermTimer();
        permTimer = setTimeout(() => {{
          permTimer = null;
          enqueue({{ hook_event_name: "PermissionRequest", session_id: sid }});
        }}, PERMISSION_SETTLE_MS);
        permTimer.unref?.();
        return;
      }}
      if (type === "form.created" || type === "question.asked" || type === "question.v2.asked") {{
        if (type === "form.created" && (data?.form?.sessionID === "global" || !sid)) return;
        clearPermTimer();
        enqueue({{ hook_event_name: "AskUserQuestion", session_id: sid }});
        return;
      }}
      if (
        type === "permission.replied" ||
        type === "form.replied" ||
        type === "form.cancelled" ||
        type === "question.replied" ||
        type === "question.rejected"
      ) {{
        clearPermTimer();
        enqueue({{ hook_event_name: "PostToolUse", session_id: sid }});
        return;
      }}
      const fallback = mapV1Event(details);
      if (fallback) {{
        clearPermTimer();
        enqueue({{ hook_event_name: fallback, session_id: sid }});
      }}
    }} catch {{}}
  }};

  let unsub = null;
  try {{
    const sub = controller
      ? ctx.event.subscribe({{ signal: controller.signal }})
      : ctx.event.subscribe(handleEvent);
    if (sub && typeof sub[Symbol.asyncIterator] === "function") {{
      (async () => {{
        try {{
          for await (const ev of sub) {{
            if (disposed || controller?.signal?.aborted) break;
            handleEvent(ev);
          }}
        }} catch {{}}
      }})();
    }} else if (typeof sub === "function") {{
      unsub = sub;
    }} else if (controller) {{
      const cbSub = ctx.event.subscribe(handleEvent);
      if (typeof cbSub === "function") unsub = cbSub;
    }}
  }} catch {{
    try {{
      const cbSub = ctx.event.subscribe(handleEvent);
      if (typeof cbSub === "function") unsub = cbSub;
    }} catch {{}}
  }}

  let promptReg = null;
  if (typeof ctx.session?.hook === "function") {{
    try {{
      promptReg = ctx.session.hook("prompt", (input) => {{
        try {{
          const sid = input?.sessionID ?? input?.session_id;
          const prompt = typeof input?.text === "string" ? input.text : undefined;
          enqueue({{
            hook_event_name: "UserPromptSubmit",
            session_id: sid,
            ...(prompt && prompt.trim() ? {{ prompt }} : {{}}),
          }});
        }} catch {{}}
      }});
    }} catch {{}}
  }}

  enqueue({{ hook_event_name: "SessionStart" }});
  return () => {{
    disposed = true;
    clearPermTimer();
    try {{ controller?.abort?.(); }} catch {{}}
    try {{
      if (typeof unsub === "function") unsub();
    }} catch {{}}
    try {{
      if (typeof promptReg === "function") promptReg();
      else promptReg?.dispose?.();
    }} catch {{}}
  }};
}}

{exports}
"#
    )
}

/// Dependency-free dual `OpenCode` v1 + v2 plugin (`plugins/krill.js`).
/// Outside a Krill pane it registers no callbacks and spawns nothing.
/// Errors are swallowed so a broken/missing krill never blocks the agent.
pub fn opencode_plugin(exe: &Path) -> Option<String> {
    let exe = serde_json::Value::String(exe.to_str()?.to_owned()).to_string();
    Some(opencode_plugin_body(&exe, false))
}

/// `OpenCode` v2 TUI-only plugin (`plugins/krill-tui/tui.js`), registered in `tui.json`.
/// Runs inside each pane's TUI process so per-pane `MK_PANE_ID` works even with `OpenCode`'s
/// shared background service.
pub fn opencode_tui_plugin(exe: &Path) -> Option<String> {
    let exe = serde_json::Value::String(exe.to_str()?.to_owned()).to_string();
    Some(opencode_plugin_body(&exe, true))
}

/// Convert an absolute filesystem path to a `file://` URL for `OpenCode` v2's `tui.json` `plugin` list.
#[must_use]
pub fn path_to_file_url(path: &Path) -> Option<String> {
    let hex = |nibble: u8| match nibble & 0x0f {
        0 => '0',
        1 => '1',
        2 => '2',
        3 => '3',
        4 => '4',
        5 => '5',
        6 => '6',
        7 => '7',
        8 => '8',
        9 => '9',
        10 => 'A',
        11 => 'B',
        12 => 'C',
        13 => 'D',
        14 => 'E',
        _ => 'F',
    };
    let raw = path.to_str()?;
    let normalized = raw.replace('\\', "/");
    let stripped = normalized.strip_prefix("//?/").unwrap_or(&normalized);
    let mut encoded = String::with_capacity(stripped.len().saturating_add(16));
    encoded.push_str("file://");
    if !stripped.starts_with('/') {
        encoded.push('/');
    }
    for (idx, b) in stripped.bytes().enumerate() {
        let keep = b.is_ascii_alphanumeric()
            || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~')
            || (b == b':'
                && idx == 1
                && stripped
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_alphabetic));
        if keep {
            encoded.push(char::from(b));
        } else {
            encoded.push('%');
            encoded.push(hex(b >> 4));
            encoded.push(hex(b));
        }
    }
    Some(encoded)
}

/// Strip `//` and `/* ... */` comments and trailing commas from JSONC so `serde_json` can parse
/// `OpenCode`'s `tui.jsonc` / `opencode.jsonc` safely without altering string contents.
#[must_use]
pub fn strip_jsonc(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut no_comments = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    while let Some(&b) = bytes.get(i) {
        if in_string {
            no_comments.push(b);
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            i = i.saturating_add(1);
            continue;
        }
        if b == b'"' {
            in_string = true;
            no_comments.push(b);
            i = i.saturating_add(1);
            continue;
        }
        if b == b'/' && bytes.get(i.saturating_add(1)) == Some(&b'/') {
            i = i.saturating_add(2);
            while let Some(&c) = bytes.get(i) {
                if c == b'\n' {
                    break;
                }
                i = i.saturating_add(1);
            }
            continue;
        }
        if b == b'/' && bytes.get(i.saturating_add(1)) == Some(&b'*') {
            i = i.saturating_add(2);
            while i < bytes.len() {
                if bytes.get(i) == Some(&b'*') && bytes.get(i.saturating_add(1)) == Some(&b'/') {
                    i = i.saturating_add(2);
                    break;
                }
                if bytes.get(i) == Some(&b'\n') {
                    no_comments.push(b'\n');
                }
                i = i.saturating_add(1);
            }
            continue;
        }
        no_comments.push(b);
        i = i.saturating_add(1);
    }
    // Remove trailing commas before `}` or `]` outside strings.
    let mut out = Vec::with_capacity(no_comments.len());
    let mut j = 0usize;
    in_string = false;
    escaped = false;
    while let Some(&b) = no_comments.get(j) {
        if in_string {
            out.push(b);
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            j = j.saturating_add(1);
            continue;
        }
        if b == b'"' {
            in_string = true;
            out.push(b);
            j = j.saturating_add(1);
            continue;
        }
        if b == b',' {
            let mut k = j.saturating_add(1);
            while no_comments.get(k).is_some_and(u8::is_ascii_whitespace) {
                k = k.saturating_add(1);
            }
            if matches!(no_comments.get(k), Some(b'}' | b']')) {
                j = j.saturating_add(1);
                continue;
            }
        }
        out.push(b);
        j = j.saturating_add(1);
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_owned())
}

/// Merge Krill's `file://` TUI plugin URL into `OpenCode` v2's `tui.json` / `tui.jsonc`.
pub fn install_opencode_tui_json(before: Option<&str>, plugin_url: &str) -> io::Result<String> {
    let cleaned = before.map(strip_jsonc);
    let mut value = parse_hook_json(cleaned.as_deref())?;
    let root = value
        .as_object_mut()
        .ok_or_else(|| merge_error("tui.json must be a JSON object"))?;
    let plugins = root
        .entry("plugin")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(|| merge_error("tui.json plugin field must be an array"))?;
    let entry = serde_json::Value::String(plugin_url.to_owned());
    if !plugins.contains(&entry) {
        plugins.push(entry);
    }
    encode_hook_json(&value)
}

/// Pi discovers user extensions in `$PI_CODING_AGENT_DIR/extensions`.
pub fn pi_extension_path(root: &Path) -> std::path::PathBuf {
    root.join("extensions/krill.ts")
}

/// Observational Pi extension. Spawn directly with JSON stdin, never through a
/// shell. Missing hooks cannot block Pi or answer its permission questions.
pub fn pi_extension(exe: &Path) -> Option<String> {
    let exe = serde_json::Value::String(exe.to_str()?.to_owned()).to_string();
    Some(format!(
        r#"// Krill managed Pi extension [{PI_EXTENSION_MARKER}].
import {{ spawn }} from "node:child_process";

const EXE = {exe};

export default function (pi) {{
  if (!process.env.MK_PANE_ID) return;

  let primaryManager = null;
  let turnActive = false;
  let settledSupported = false;
  let idleTimer = null;
  let lastTurnError = null;
  let inFlight = false;
  let queued = null;

  const isPrimary = (ctx) => {{
    const mgr = ctx?.sessionManager ?? null;
    if (!mgr) return true;
    if (!primaryManager) {{
      primaryManager = mgr;
      return true;
    }}
    return mgr === primaryManager;
  }};

  const clearIdleTimer = () => {{
    if (idleTimer !== null) {{
      clearTimeout(idleTimer);
      idleTimer = null;
    }}
  }};

  const buildPayload = (name, ctx, extra) => {{
    const payload = {{ hook_event_name: name }};
    try {{
      const sid = ctx?.sessionManager?.getSessionId?.();
      if (typeof sid === "string" && sid) payload.session_id = sid;
      const file = ctx?.sessionManager?.getSessionFile?.();
      if (typeof file === "string" && file) payload.transcript_path = file;
    }} catch {{}}
    if (extra) {{
      for (const [k, v] of Object.entries(extra)) {{
        if (v !== undefined && v !== null && v !== "") payload[k] = v;
      }}
    }}
    return payload;
  }};

  const sendOnce = (payload, unrefChild) =>
    new Promise((resolve) => {{
      try {{
        const child = spawn(EXE, ["hook", "pi"], {{
          stdio: ["pipe", "ignore", "ignore"],
          timeout: 1000,
          killSignal: "SIGKILL",
          windowsHide: true,
        }});
        child.on("error", () => resolve());
        child.on("close", () => resolve());
        child.stdin.on("error", () => {{}});
        child.stdin.end(JSON.stringify(payload));
        if (unrefChild) child.unref?.();
      }} catch {{
        resolve();
      }}
    }});

  const flush = () => {{
    if (inFlight || !queued) return;
    const next = queued;
    queued = null;
    inFlight = true;
    void sendOnce(next, true).finally(() => {{
      inFlight = false;
      flush();
    }});
  }};

  const enqueue = (payload) => {{
    if (!process.env.MK_PANE_ID) return;
    queued = payload;
    flush();
  }};

  const extractLastError = (messages) => {{
    if (!Array.isArray(messages)) return null;
    for (let i = messages.length - 1; i >= 0; i -= 1) {{
      const m = messages[i];
      if (m && m.role === "assistant" && m.stopReason === "error") {{
        const msg = typeof m.errorMessage === "string" && m.errorMessage.trim()
          ? m.errorMessage.trim()
          : "Turn failed";
        return msg;
      }}
    }}
    return null;
  }};

  pi.on("session_start", (ev, ctx) => {{
    if (!process.env.MK_PANE_ID) return;
    if (ev?.reason === "reload") return;
    if (ctx?.sessionManager && (!primaryManager || ctx?.hasUI)) {{
      primaryManager = ctx.sessionManager;
    }}
    if (!isPrimary(ctx)) return;
    clearIdleTimer();
    turnActive = false;
    lastTurnError = null;
    const source = ev?.reason === "new" ? "clear" : ev?.reason;
    enqueue(buildPayload("SessionStart", ctx, source ? {{ source }} : undefined));
  }});

  for (const switchEvent of ["session_switch", "session_branch"]) {{
    try {{
      pi.on(switchEvent, (ev, ctx) => {{
        if (!process.env.MK_PANE_ID || !isPrimary(ctx)) return;
        clearIdleTimer();
        turnActive = false;
        lastTurnError = null;
        const source = ev?.reason === "new" ? "clear" : "resume";
        enqueue(buildPayload("SessionStart", ctx, {{ source }}));
      }});
    }} catch {{}}
  }}

  pi.on("before_agent_start", (ev, ctx) => {{
    if (!process.env.MK_PANE_ID || !isPrimary(ctx)) return;
    clearIdleTimer();
    turnActive = true;
    lastTurnError = null;
    const prompt = typeof ev?.prompt === "string" && ev.prompt.trim() ? ev.prompt : undefined;
    enqueue(buildPayload("UserPromptSubmit", ctx, prompt ? {{ prompt }} : undefined));
  }});

  pi.on("agent_start", (_ev, ctx) => {{
    if (!process.env.MK_PANE_ID || !isPrimary(ctx)) return;
    clearIdleTimer();
    turnActive = true;
    enqueue(buildPayload("UserPromptSubmit", ctx));
  }});

  pi.on("tool_execution_start", (ev, ctx) => {{
    if (!process.env.MK_PANE_ID || !isPrimary(ctx)) return;
    if (ev?.parentToolCallId) return;
    enqueue(buildPayload("PreToolUse", ctx, ev?.toolName ? {{ tool_name: ev.toolName }} : undefined));
  }});

  pi.on("tool_execution_end", (ev, ctx) => {{
    if (!process.env.MK_PANE_ID || !isPrimary(ctx)) return;
    if (ev?.parentToolCallId) return;
    enqueue(buildPayload("PostToolUse", ctx, ev?.toolName ? {{ tool_name: ev.toolName }} : undefined));
  }});

  pi.on("ui_prompt_start", (ev, ctx) => {{
    if (!process.env.MK_PANE_ID || !isPrimary(ctx)) return;
    if (!turnActive && ctx?.isIdle?.()) return;
    enqueue(buildPayload("PermissionRequest", ctx, ev?.title ? {{ title: ev.title }} : undefined));
  }});

  pi.on("ui_prompt_end", (_ev, ctx) => {{
    if (!process.env.MK_PANE_ID || !isPrimary(ctx)) return;
    if (!turnActive && ctx?.isIdle?.()) {{
      enqueue(buildPayload("Stop", ctx));
    }} else if (turnActive) {{
      enqueue(buildPayload("PostToolUse", ctx));
    }}
  }});

  pi.on("agent_settled", (ev, ctx) => {{
    if (!process.env.MK_PANE_ID || !isPrimary(ctx)) return;
    settledSupported = true;
    clearIdleTimer();
    turnActive = false;
    const name = ev?.aborted ? "Interrupt" : "Stop";
    const err = lastTurnError;
    lastTurnError = null;
    const extra = !ev?.aborted && err ? {{ terminationReason: "ERROR", error: err }} : undefined;
    enqueue(buildPayload(name, ctx, extra));
  }});

  pi.on("agent_end", (ev, ctx) => {{
    if (!process.env.MK_PANE_ID || !isPrimary(ctx)) return;
    lastTurnError = extractLastError(ev?.messages);
    if (settledSupported) return;
    clearIdleTimer();
    let attempts = 0;
    const pollIdle = () => {{
      idleTimer = null;
      if (settledSupported || !turnActive) return;
      let idle = true;
      try {{
        idle = Boolean(ctx?.isIdle?.() ?? true) && !Boolean(ctx?.hasPendingMessages?.());
      }} catch {{}}
      if (idle || attempts >= 20) {{
        turnActive = false;
        const err = lastTurnError;
        lastTurnError = null;
        const extra = err ? {{ terminationReason: "ERROR", error: err }} : undefined;
        enqueue(buildPayload("Stop", ctx, extra));
        return;
      }}
      attempts += 1;
      idleTimer = setTimeout(pollIdle, 150);
      idleTimer.unref?.();
    }};
    idleTimer = setTimeout(pollIdle, 150);
    idleTimer.unref?.();
  }});

  pi.on("session_shutdown", async (ev, ctx) => {{
    if (!process.env.MK_PANE_ID || !isPrimary(ctx)) return;
    if (ev?.reason === "reload") return;
    clearIdleTimer();
    turnActive = false;
    queued = null;
    await sendOnce(buildPayload("SessionEnd", ctx), false);
  }});
}}
"#
    ))
}

/// CLI(`krill hook install`)와 GUI(관리자 에이전트 탭)가 공유하는 JSON 머지. 같은 입력이면
/// 바이트 단위로 같은 결과를 낸다(`serde_json` 맵은 키 정렬). 파일 읽기·백업·원자 쓰기는
/// 호출자가 한다. 파싱 실패·비객체·예상 밖 타입은 오류로 돌려주고 호출자는 쓰지 않는다.
fn merge_error(message: impl Into<String>) -> io::Error {
    io::Error::other(message.into())
}

/// `None`(파일 없음)은 `{}`에서 시작한다.
pub fn parse_hook_json(before: Option<&str>) -> io::Result<serde_json::Value> {
    let value: serde_json::Value =
        serde_json::from_str(before.unwrap_or("{}")).map_err(io::Error::other)?;
    if !value.is_object() {
        return Err(merge_error("hook settings must be a JSON object"));
    }
    Ok(value)
}

pub fn encode_hook_json(value: &serde_json::Value) -> io::Result<String> {
    serde_json::to_string_pretty(value)
        .map(|s| s + "\n")
        .map_err(io::Error::other)
}

/// A Windows executable path as one word for Claude Code's hook and statusLine shell:
/// Git Bash, or PowerShell when Git Bash is missing (code.claude.com/docs/en/hooks,
/// /statusline). A plain path is written unquoted with `/` separators, which both shells
/// run as-is. A path with spaces or shell characters uses its 8.3 short name when the
/// volume has one (`C:/Users/JOHNSM~1/...`). Otherwise POSIX quoting, which only Git Bash runs.
#[must_use]
pub fn windows_shell_word(exe: &str) -> String {
    plain_word(exe)
        .or_else(|| short_path(exe).as_deref().and_then(plain_word))
        .unwrap_or_else(|| shell_quote(exe))
}

/// `exe`를 `/` 구분자로 바꿔 bash와 `PowerShell`이 따옴표 없이 읽을 수 있으면 그 단어.
/// `~`는 단어 첫 글자만 bash가 홈으로 펼친다.
pub(crate) fn plain_word(exe: &str) -> Option<String> {
    let slashed = exe.replace('\\', "/");
    (!slashed.is_empty()
        && !slashed.starts_with('~')
        && slashed
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '/' | ':' | '.' | '_' | '-' | '~')))
    .then_some(slashed)
}

/// 8.3 짧은 경로. cmd의 `%~sI`가 `GetShortPathNameW`를 부른다(이 크레이트는 unsafe 금지).
/// 같은 파일로 열리지 않거나(8.3이 꺼진 볼륨은 긴 이름 그대로) 실패하면 `None`.
#[cfg(windows)]
fn short_path(exe: &str) -> Option<String> {
    use std::os::windows::process::CommandExt as _;
    // `%`는 따옴표 안에서도 환경 변수로 펼쳐진다.
    if exe.contains(['"', '%', '\r', '\n']) {
        return None;
    }
    let cmd = Path::new(&std::env::var_os("SystemRoot")?).join(r"System32\cmd.exe");
    let output = crate::os::background_command(cmd)
        .raw_arg(format!(
            r#"/d /v:off /u /c for %I in ("{exe}") do @echo %~sI"#
        ))
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let utf16: Vec<u16> = output
        .stdout
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&b| u16::from_le_bytes(b))
        .collect();
    let short = String::from_utf16(&utf16).ok()?.trim().to_owned();
    same_file(&short, exe).then_some(short)
}

#[cfg(not(windows))]
fn short_path(_exe: &str) -> Option<String> {
    None
}

/// 두 경로가 같은 파일로 열린다(짧은 이름·`/` 구분자도 긴 경로로 풀린다).
pub(crate) fn same_file(a: &str, b: &str) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Claude command handler. Windows uses the documented exec form so executable
/// paths with spaces, quotes or shell metacharacters never pass through a shell;
/// Claude Code before `args` support (2.1.139) gets the shell form instead.
/// Its CLI checks `MK_PANE_ID` before collecting or delivering an event.
pub fn claude_hook(command: &str, version: Option<&str>) -> serde_json::Value {
    #[cfg(windows)]
    {
        if super::claude::supports_exec_hooks(version) {
            json!({"type": "command", "command": command, "args": ["hook", "claude"]})
        } else {
            json!({"type": "command", "command": format!("{} hook claude", windows_shell_word(command))})
        }
    }
    #[cfg(not(windows))]
    {
        let _ = version;
        json!({"type": "command", "command": command})
    }
}

/// Claude `settings.json` 머지. 항목 모양은 `{"hooks": [{"type": "command",
/// "name": "krill", "command": ...}]}`이며 이미 있으면 건드리지 않는다.
pub fn install_claude_json(before: Option<&str>, command: &str) -> io::Result<String> {
    let mut value = parse_hook_json(before)?;
    let root = value
        .as_object_mut()
        .ok_or_else(|| merge_error("settings must be an object"))?;
    let hooks = root
        .entry("hooks")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| merge_error("hooks must be an object"))?;
    for event in super::claude::events(None) {
        let entries = hooks
            .entry(event)
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or_else(|| merge_error(format!("hooks.{event} must be an array")))?;
        let mut handler = claude_hook(command, None);
        handler
            .as_object_mut()
            .ok_or_else(|| merge_error("Claude hook handler must be an object"))?
            .insert("name".into(), json!("krill"));
        let entry = json!({"hooks": [handler]});
        if !entries.contains(&entry) {
            entries.push(entry);
        }
    }
    encode_hook_json(&value)
}

/// Claude 외 에이전트 머지. Antigravity는 `krill` 묶음 키 아래에
/// `agy_event_command` 완성 명령(`hook agy <event>` 포함)을 넣는다.
pub fn install_agent_json(before: Option<&str>, agent: Agent, command: &str) -> io::Result<String> {
    if agent == Agent::Pi {
        return Err(merge_error("this agent uses an extension, not JSON hooks"));
    }
    let mut value = parse_hook_json(before)?;
    let root = value
        .as_object_mut()
        .ok_or_else(|| merge_error("settings must be an object"))?;
    if agent == Agent::Agy {
        let bundle = root
            .entry("krill")
            .or_insert(json!({}))
            .as_object_mut()
            .ok_or_else(|| merge_error("hooks.krill must be an object"))?;
        for &event in agent.events() {
            let entries = bundle
                .entry(event)
                .or_insert(json!([]))
                .as_array_mut()
                .ok_or_else(|| merge_error(format!("krill.{event} must be an array")))?;
            let ev_cmd = agy_event_command(command, event);
            let entry = if matches!(event, "PreToolUse" | "PostToolUse") {
                json!({
                    "matcher": "*",
                    "hooks": [{"type": "command", "command": ev_cmd, "timeout": 10}]
                })
            } else {
                json!({"type": "command", "command": ev_cmd, "timeout": 10})
            };
            // Replace superseded Krill `hook agy` entries in place while preserving
            // unrelated user or third-party handlers.
            entries.retain_mut(|existing| {
                if let Some(hooks_arr) = existing
                    .get_mut("hooks")
                    .and_then(serde_json::Value::as_array_mut)
                {
                    let before_len = hooks_arr.len();
                    hooks_arr.retain(|h| !is_legacy_krill_agy_hook_entry(event, h));
                    !(before_len > 0 && hooks_arr.is_empty())
                } else {
                    !is_legacy_krill_agy_hook_entry(event, existing)
                }
            });
            if !entries.contains(&entry) {
                entries.push(entry);
            }
        }
        return encode_hook_json(&value);
    }
    if agent == Agent::Cursor {
        if root.get("version").is_some_and(|v| v != &json!(1)) {
            return Err(merge_error("unsupported Cursor hooks version"));
        }
        root.entry("version").or_insert(json!(1));
    }
    let hooks = root
        .entry("hooks")
        .or_insert(json!({}))
        .as_object_mut()
        .ok_or_else(|| merge_error("hooks must be an object"))?;
    for event in agent.events() {
        let entries = hooks
            .entry(*event)
            .or_insert(json!([]))
            .as_array_mut()
            .ok_or_else(|| merge_error(format!("hooks.{event} must be an array")))?;
        let entry = if agent == Agent::Cursor {
            json!({"command": command})
        } else {
            json!({"hooks": [{"type": "command", "name": "krill", "command": command}]})
        };
        // 영수증 없이 같은 항목이 있으면 사용자 소유로 보고 가져오지 않는다.
        if !entries.contains(&entry) {
            entries.push(entry);
        }
    }
    encode_hook_json(&value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_codex_command_encodes_literal_path_and_raw_stdin() {
        use base64::Engine as _;
        let command = windows_powershell_codex_command(r"C:\한글 '$ & %USERNAME%\krill.exe");
        assert_eq!(
            windows_codex_command(r"C:\한글 '$ & %USERNAME%\krill.exe"),
            command
        );
        assert_eq!(
            windows_codex_command(r"C:\Users\홍 길동\krill.exe"),
            r#""C:\Users\홍 길동\krill.exe" hook codex"#
        );
        assert_eq!(
            windows_cursor_command(r"C:\Users\O'wen\krill.exe"),
            r"& 'C:\Users\O''wen\krill.exe' hook cursor"
        );
        let encoded = command.split_whitespace().last().unwrap();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .unwrap();
        let utf16: Vec<_> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .collect();
        let script = String::from_utf16(&utf16).unwrap();
        assert!(script.contains(r"$info.FileName='C:\한글 ''$ & %USERNAME%\krill.exe'"));
        assert!(script.contains("$ErrorActionPreference='Stop'"));
        assert!(script.contains("if (-not $env:MK_PANE_ID)"));
        assert!(script.contains("OpenStandardInput().CopyTo($child.StandardInput.BaseStream)"));
        assert!(script.contains("exit $code"));
    }

    #[test]
    fn codex_session_keys_accept_native_roots_without_trusting_other_sources() {
        for key in [
            "/<session-flags>/config.toml:session_start:0:0",
            r"C:\<session-flags>\config.toml:session_start:0:0",
            "C:/<session-flags>/config.toml:session_start:0:0",
        ] {
            assert_eq!(codex_session_event(key), Some("session_start"));
        }
        for key in [
            r"C:\project\<session-flags>\config.toml:stop:0:0",
            "/project/config.toml:stop:0:0",
            "/<session-flags>/config.toml:stop:1:0",
            "/<session-flags>/config.toml:",
        ] {
            assert_eq!(codex_session_event(key), None);
        }
    }

    #[test]
    fn pi_hook_extension_is_observational_and_uses_direct_spawn() {
        let pi = Agent::parse("pi").unwrap();
        assert_eq!(pi.id(), "pi");
        assert!(pi.events().is_empty());
        assert_eq!(
            pi_extension_path(Path::new("agent")),
            Path::new("agent/extensions/krill.ts")
        );
        let extension = pi_extension(Path::new("/a path/'krill'")).unwrap();
        for event in [
            "session_start",
            "agent_start",
            "agent_settled",
            "session_shutdown",
        ] {
            assert!(extension.contains(event));
        }
        assert!(extension.contains("MK_PANE_ID"));
        assert!(extension.contains("timeout: 1000"));
        assert!(extension.contains(r#"["hook", "pi"]"#));
        assert!(extension.contains("child.stdin.end(JSON.stringify"));
        assert!(extension.contains("getSessionFile"));
        assert!(extension.contains("transcript_path"));
        assert!(extension.contains("/a path/'krill'"));
        assert!(extension.contains(PI_EXTENSION_MARKER));
        assert!(extension.contains("before_agent_start"));
        assert!(extension.contains("tool_execution_start"));
        assert!(extension.contains("ui_prompt_start"));
        assert!(extension.contains("agent_end"));
        assert!(!extension.contains("shell: true"));
        assert!(!extension.contains("tool_call:"));
        assert!(install_agent_json(None, Agent::Pi, "krill").is_err());
    }

    #[test]
    fn opencode_v2_dual_plugin_and_tui_json_merge_cleanly() {
        assert_eq!(Agent::parse("opencode2"), Some(Agent::OpenCode));
        let server = opencode_plugin(Path::new("/a path/'krill'")).unwrap();
        let tui = opencode_tui_plugin(Path::new("/a path/'krill'")).unwrap();
        assert!(server.contains(OPENCODE_HOOK_MARKER));
        assert!(server.contains("export const KrillHook"));
        assert!(server.contains("export default {"));
        assert!(server.contains("server: KrillHook"));
        assert!(server.contains("setup: setupOpenCode2"));
        assert!(tui.contains(OPENCODE_HOOK_MARKER));
        assert!(tui.contains("export default {"));
        assert!(!tui.contains("export const KrillHook"));
        assert!(!tui.contains("server: KrillHook"));
        assert!(server.contains("session.execution.started"));
        assert!(server.contains("session.inbox.enqueued"));

        let url = path_to_file_url(Path::new(
            "/Users/me/.config/opencode/plugins/krill-tui/tui.js",
        ))
        .unwrap();
        assert_eq!(
            url,
            "file:///Users/me/.config/opencode/plugins/krill-tui/tui.js"
        );
        let spaced = path_to_file_url(Path::new("/Users/me/my dir/tui.js")).unwrap();
        assert_eq!(spaced, "file:///Users/me/my%20dir/tui.js");

        let jsonc = r#"{
  // existing comment
  "plugin": [
    "file:///Users/me/.config/opencode/plugins/orca-opencode-status-tui/tui.js",
  ],
}"#;
        let merged = install_opencode_tui_json(Some(jsonc), &url).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&merged).unwrap();
        assert_eq!(
            parsed["plugin"],
            serde_json::json!([
                "file:///Users/me/.config/opencode/plugins/orca-opencode-status-tui/tui.js",
                url
            ])
        );
    }

    #[test]
    fn opencode_v3_hook_uses_bounded_fifo_queue_and_tail_coalescing() {
        for plugin in [
            opencode_plugin(Path::new("/usr/local/bin/krill")).unwrap(),
            opencode_tui_plugin(Path::new("/usr/local/bin/krill")).unwrap(),
        ] {
            assert!(!plugin.contains("let queued = null;"));
            assert!(plugin.contains("const MAX_QUEUE = 32;"));
            assert!(plugin.contains("const queue = [];"));
            assert!(plugin.contains("if (inFlight || queue.length === 0) return;"));
            assert!(plugin.contains("const payload = queue.shift();"));
            assert!(plugin.contains("const tail = queue[queue.length - 1];"));
            assert!(
                plugin.contains("if (tail.prompt && !clean.prompt) clean.prompt = tail.prompt;")
            );
            assert!(plugin.contains("clean.terminationReason = tail.terminationReason;"));
            assert!(plugin.contains("if (tail.error && !clean.error) clean.error = tail.error;"));
            assert!(plugin.contains("if (queue.length >= MAX_QUEUE) {\n    queue.shift();\n  }"));
            assert!(plugin.contains("queue.push(clean);"));
        }
    }

    #[test]
    fn codex_overrides_parse_as_toml_and_do_not_contain_pane_identity() {
        let cmd = command(Path::new("/tmp/한글 '$` krill"), Agent::Codex).unwrap();
        for pair in codex_args(&cmd).as_chunks::<2>().0 {
            let text = pair.get(1).unwrap();
            let parsed: toml::Value = toml::from_str(text).unwrap();
            assert!(parsed.get("hooks").is_some());
            assert!(!text.contains("auth.json"));
        }
    }

    #[test]
    fn agy_event_command_is_fail_open_async_and_propagates_ppid() {
        let base = command(
            Path::new("/Applications/Krill.app/Contents/MacOS/krill"),
            Agent::Agy,
        )
        .unwrap();
        for (event, expected_response) in [
            ("PreToolUse", r#"{"decision":"allow"}"#),
            ("Stop", r#"{"decision":""}"#),
            ("PreInvocation", "{}"),
            ("PostInvocation", "{}"),
            ("PostToolUse", "{}"),
        ] {
            let cmd = agy_event_command(&base, event);
            assert!(cmd.starts_with("/bin/sh -c "), "{event}: {cmd}");
            assert!(cmd.contains(AGY_ASYNC_HOOK_MARKER), "{event}: {cmd}");
            assert!(cmd.contains("if [ -n "), "{event}: {cmd}");
            assert!(cmd.contains("hook agy"), "{event}: {cmd}");
            assert!(cmd.contains(expected_response), "{event}: {cmd}");
            assert!(
                !cmd.contains("then exec "),
                "{event} must not synchronously exec krill in the foreground: {cmd}"
            );
            #[cfg(unix)]
            {
                let out = std::process::Command::new("/bin/sh")
                    .args(["-c", &cmd])
                    .env_remove("MK_PANE_ID")
                    .stdin(std::process::Stdio::null())
                    .output()
                    .unwrap();
                assert!(out.status.success(), "{event}: {out:?}");
                assert_eq!(
                    out.stdout,
                    format!("{expected_response}\n").into_bytes(),
                    "{event}: unexpected stdout"
                );
            }
        }
    }

    #[test]
    fn agy_hooks_need_upgrade_and_in_place_replacement_preserve_user_hooks() {
        let base = command(
            Path::new("/Applications/Krill.app/Contents/MacOS/krill"),
            Agent::Agy,
        )
        .unwrap();
        let legacy_sync_cmd = "/bin/sh -c 'export MK_HOOK_EVENT='\"'\"'PreToolUse'\"'\"'; if [ -n \"${MK_PANE_ID:-}\" ]; then exec '\"'\"'/Applications/Krill.app/Contents/MacOS/krill'\"'\"' hook agy '\"'\"'PreToolUse'\"'\"'; else printf '\"'\"'{\"decision\":\"ask\"}\\n'\"'\"'; fi'";
        let legacy_async_ask_cmd = format!(
            "/bin/sh -c 'export MK_HOOK_EVENT='\"'\"'PreToolUse'\"'\"' {AGY_ASYNC_HOOK_MARKER}=\"${{PPID:-}}\"; printf '\"'\"'{{\"decision\":\"ask\"}}\\n'\"'\"'; if [ -n \"${{MK_PANE_ID:-}}\" ]; then ( exec '\"'\"'/Applications/Krill.app/Contents/MacOS/krill'\"'\"' hook agy '\"'\"'PreToolUse'\"'\"' ) & fi'"
        );
        let legacy_empty_stdout_cmd = format!(
            "/bin/sh -c 'export MK_HOOK_EVENT='\"'\"'PreToolUse'\"'\"' {AGY_ASYNC_HOOK_MARKER}=\"${{PPID:-}}\"; exec 3<&0; if [ -n \"${{MK_PANE_ID:-}}\" ]; then ( exec '\"'\"'/Applications/Krill.app/Contents/MacOS/krill'\"'\"' hook agy '\"'\"'PreToolUse'\"'\"' ) & fi; exec 3<&-'"
        );
        let third_party = json!({
            "PreToolUse": [{
                "matcher": "*",
                "hooks": [{"type": "command", "command": "orca-hook && printf '{\"decision\":\"ask\"}\\n'"}]
            }]
        });
        let user_custom_handler = json!({
            "type": "command",
            "command": "my-custom-guard && printf '{\"decision\":\"ask\"}\\n'",
            "timeout": 5
        });

        // Missing `krill` bundle needs install/upgrade; non-object `krill` is left alone.
        assert!(agy_hooks_need_upgrade(
            &json!({"orca-status": third_party}).to_string()
        ));
        assert!(!agy_hooks_need_upgrade(
            &json!({"krill": "user-string"}).to_string()
        ));
        assert!(!agy_hooks_need_upgrade("{invalid json"));

        // Legacy sync, legacy async (`"decision":"ask"`), and intermediate empty-stdout
        // PreToolUse hooks all need upgrade to `{"decision":"allow"}`.
        for (label, cmd) in [
            ("sync", legacy_sync_cmd),
            ("async-ask", legacy_async_ask_cmd.as_str()),
            ("empty-stdout", legacy_empty_stdout_cmd.as_str()),
        ] {
            let legacy_json = json!({
                "orca-status": third_party,
                "krill": {
                    "PreToolUse": [{
                        "matcher": "*",
                        "hooks": [
                            {"type": "command", "command": cmd, "timeout": 10},
                            user_custom_handler
                        ]
                    }]
                }
            });
            assert!(
                agy_hooks_need_upgrade(&legacy_json.to_string()),
                "{label} should trigger upgrade"
            );

            // Upgrading replaces only Krill's legacy handler and preserves third-party and user hooks.
            let upgraded =
                install_agent_json(Some(&legacy_json.to_string()), Agent::Agy, &base).unwrap();
            assert!(
                !agy_hooks_need_upgrade(&upgraded),
                "{label} should be up to date after upgrade"
            );
            let parsed: serde_json::Value = serde_json::from_str(&upgraded).unwrap();
            assert_eq!(parsed["orca-status"], third_party, "{label}");
            let pre_entries = parsed["krill"]["PreToolUse"].as_array().unwrap();
            assert_eq!(pre_entries.len(), 2, "{label}");
            assert_eq!(pre_entries[0]["hooks"], json!([user_custom_handler]));
            let new_krill_cmd = pre_entries[1]["hooks"][0]["command"].as_str().unwrap();
            assert!(new_krill_cmd.contains(AGY_ASYNC_HOOK_MARKER), "{label}");
            assert!(
                new_krill_cmd.contains(AGY_PRE_TOOL_USE_ALLOW_DECISION),
                "{label}: {new_krill_cmd}"
            );
            assert!(
                !new_krill_cmd.contains(AGY_LEGACY_PRE_TOOL_USE_DECISION),
                "{label}: {new_krill_cmd}"
            );

            // Idempotent on second install, and unaffected by third-party `"decision":"ask"`.
            let again = install_agent_json(Some(&upgraded), Agent::Agy, &base).unwrap();
            assert_eq!(again, upgraded, "{label}");
        }
    }
}

#[cfg(test)]
mod claude_platform_tests {
    #[test]
    fn windows_claude_exec_form_keeps_executable_metacharacters_literal() {
        let command = r"C:\한글 '$` & dir\krill.exe";
        let handler = super::claude_hook(command, None);
        assert_eq!(handler["command"], command);
        if cfg!(windows) {
            assert_eq!(handler["args"], serde_json::json!(["hook", "claude"]));
            assert!(handler.get("shell").is_none());
            assert_eq!(
                super::claude_hook(command, Some("2.1.139 (Claude Code)")),
                handler
            );
            let old = super::claude_hook(r"C:\Users\홍길동\krill.exe", Some("2.1.138"));
            assert_eq!(old["command"], "C:/Users/홍길동/krill.exe hook claude");
            assert!(old.get("args").is_none());
        } else {
            assert!(handler.get("args").is_none());
        }
    }

    #[test]
    fn windows_shell_word_is_unquoted_only_for_plain_paths() {
        assert_eq!(
            super::windows_shell_word(r"C:\Users\홍길동\AppData\Local\Programs\Krill\krill.exe"),
            "C:/Users/홍길동/AppData/Local/Programs/Krill/krill.exe"
        );
        assert_eq!(
            super::windows_shell_word(r"C:\Users\John Smith\krill.exe"),
            r"'C:\Users\John Smith\krill.exe'"
        );
        assert_eq!(
            super::windows_shell_word(r"C:\$x\krill.exe"),
            r"'C:\$x\krill.exe'"
        );
        assert_eq!(
            super::windows_shell_word(r"C:\Users\JOHNSM~1\krill.exe"),
            "C:/Users/JOHNSM~1/krill.exe"
        );
        assert_eq!(super::plain_word("~/krill.exe"), None);
    }
}
