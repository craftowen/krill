// Krill Bots mobile screens: #/bots and #/bots/:id (safe DOM helpers only).
(() => {
const M = (globalThis.KrillMobile ||= {});
M.screens ||= {};
const isVertOnlyScroll = (p) =>
/(?:^|\s)(?:bot-panel-body|bots-list|sheet)(?:\s|$)/.test(p.className || "") || p.id === "sheet-content";
const sync = (parent, nodes) => {
const active = document.activeElement;
const scroll = [];
for (let p = parent; p; p = p.parentElement) scroll.push([p, p.scrollTop, p.scrollLeft]);
const wanted = new Set(nodes);
let mutated = false;
for (const n of [...parent.children]) {
if (!wanted.has(n)) {
n.remove();
mutated = true;
}
}
let before = null;
for (const n of [...nodes].reverse()) {
if (n.parentElement !== parent || (n.nextSibling !== before && n !== active && !n.contains(active))) {
parent.insertBefore(n, before);
mutated = true;
}
before = n;
}
if (active && parent.contains(active) && document.activeElement !== active) {
active.focus({ preventScroll: true });
}
for (const [p, top, left] of scroll) {
if (mutated && p.scrollTop !== top) p.scrollTop = top;
const nextLeft = isVertOnlyScroll(p) ? 0 : left;
if (p.scrollLeft !== nextLeft) p.scrollLeft = nextLeft;
}
};
const text = (n, v) => {
const s = String(v ?? "");
if (n.textContent !== s) n.textContent = s;
};
function captureAnchor(port, selector) {
if (!(port.clientHeight > 0)) return null;
const nodes = Array.from(port.querySelectorAll(selector));
const focused = nodes.filter((n) => n.contains(document.activeElement)).at(-1);
if (!focused && !(port.scrollTop > 0)) return null;
const top = port.getBoundingClientRect().top;
const node = focused || nodes.find((n) => n.getBoundingClientRect().bottom > top);
return node ? { node, top: node.getBoundingClientRect().top } : null;
}
function restoreAnchor(port, anchor) {
if (anchor && anchor.node.isConnected !== false && port.contains(anchor.node)) {
const delta = anchor.node.getBoundingClientRect().top - anchor.top;
if (Math.abs(delta) >= 0.5) port.scrollTop += delta;
}
}
const formatText = (ctx) => (s, ...v) =>
v.reduce((out, val, i) => out.replaceAll(`{${i}}`, String(val)), ctx.t?.(s, ...v) ?? s);
const BOT_EFFORT_LABEL = {
"": "Default",
none: "None",
off: "Off",
minimal: "Minimal",
low: "Low",
medium: "Medium",
high: "High",
xhigh: "Extra high",
max: "Max",
ultra: "Ultra",
};
const AGY_EFFORT_SUFFIXES = ["none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra"];
const stripAgyEffortSuffix = (modelId) => {
const raw = String(modelId || "").trim();
const lower = raw.toLowerCase();
for (const eff of AGY_EFFORT_SUFFIXES) {
const suffix = `-${eff}`;
if (lower.endsWith(suffix) && raw.length > suffix.length) {
return { family: raw.slice(0, raw.length - suffix.length), effort: eff };
}
}
return { family: raw, effort: "" };
};
const stripEffortLabelSuffix = (label) =>
String(label || "")
.trim()
.replace(/\s+\((?:none|off|minimal|low|medium|high|xhigh|extra\s+high|max|ultra)\)$/i, "")
.trim();
const BOT_EFFORT_OPTIONS = {
agy: ["", "low", "medium", "high", "xhigh", "max"],
claude: ["", "low", "medium", "high", "xhigh", "max"],
openclaude: ["", "low", "medium", "high", "xhigh", "max"],
codex: ["", "minimal", "low", "medium", "high", "xhigh"],
pi: ["", "minimal", "low", "medium", "high", "xhigh", "max"],
omp: ["", "minimal", "low", "medium", "high", "xhigh"],
grok: ["", "low", "medium", "high", "xhigh"],
};
const canonicalBotAgent = (aid) => {
const k = String(aid || "").trim().toLowerCase();
if (k === "antigravity") return "agy";
if (k === "claude-code" || k === "claudecode") return "claude";
return k;
};
const allowedEffortsForAgent = (aid) => BOT_EFFORT_OPTIONS[canonicalBotAgent(aid)] || null;
const agyFamilyEfforts = (modelVal, listItems) => {
const fam = stripAgyEffortSuffix(modelVal).family;
if (!fam || !Array.isArray(listItems) || !listItems.length) return null;
const allowed = new Set(BOT_EFFORT_OPTIONS.agy.filter(Boolean));
const found = new Set();
for (const m of listItems) {
if (!m?.id) continue;
const parsed = stripAgyEffortSuffix(m.id);
if (parsed.family !== fam) continue;
if (parsed.effort && allowed.has(parsed.effort)) found.add(parsed.effort);
if (Array.isArray(m.efforts)) {
for (const e of m.efforts) {
const low = String(e || "").toLowerCase();
if (allowed.has(low)) found.add(low);
}
}
}
if (!found.size) return null;
return ["", ...BOT_EFFORT_OPTIONS.agy.filter((e) => e && found.has(e))];
};
const resolveBotModelChoiceId = (agentId, selectedModel, selectedEffort, listItems) => {
const model = String(selectedModel || "").trim();
if (!model) return "";
const items = Array.isArray(listItems) ? listItems : [];
if (items.some((m) => m?.id === model)) return model;
const canon = String(agentId || "").trim().toLowerCase();
if (canon === "agy" || canon === "antigravity") {
const eff = String(selectedEffort || "").trim().toLowerCase();
if (eff) {
const combined = `${model}-${eff}`;
const byPair = items.find((m) => m?.id === combined);
if (byPair) return byPair.id;
const byStrip = items.find((m) => {
const parsed = stripAgyEffortSuffix(m?.id);
return parsed.family === model && parsed.effort === eff;
});
if (byStrip) return byStrip.id;
}
}
return model;
};
const formatBotModelSlug = (modelId) => {
const raw = String(modelId || "").trim();
if (!raw) return "";
if (/[A-Z]/.test(raw) || raw.includes(" ")) return raw;
const claude = /^claude-(.+?)-(\d+)(?:-(\d+))?(?:-\d{8})?$/i.exec(raw);
if (claude) {
const fam = claude[1].charAt(0).toUpperCase() + claude[1].slice(1).toLowerCase();
return `${fam} ${claude[2]}${claude[3] ? `.${claude[3]}` : ""}`;
}
const orch = /^gemini-pro-orchestrator(?:-([a-z0-9]+))?$/i.exec(raw);
if (orch) {
const variant = orch[1]
? orch[1].charAt(0).toUpperCase() + orch[1].slice(1).toLowerCase()
: "Carbon";
return `Orchestrator (${variant})`;
}
if (/^gemini-/i.test(raw)) {
return raw
.split("-")
.filter(Boolean)
.map((part) => (/^\d/.test(part) ? part : part.charAt(0).toUpperCase() + part.slice(1)))
.join(" ");
}
if (/^gpt-oss-/i.test(raw)) {
return raw
.split("-")
.filter(Boolean)
.map((part) => part.toUpperCase())
.join("-")
.replace(/^GPT-OSS-/, "GPT-OSS ");
}
return M.chat?.shortModel?.(raw) || raw;
};
const formatBotProviderSummary = (botObj, catalogModels, t) => {
const agentId = botObj?.agent_id || "";
const canon = String(agentId).trim().toLowerCase();
const isAgy = canon === "agy" || canon === "antigravity";
const rawModel = String(botObj?.model || "").trim();
let eff = String(botObj?.effort || "").trim().toLowerCase();
let modelText = "";
if (!rawModel) {
modelText = t("Default");
} else {
const items = Array.isArray(catalogModels) ? catalogModels : [];
const matchedId = resolveBotModelChoiceId(agentId, rawModel, eff, items);
const matched = items.find((m) => m?.id === matchedId);
if (matched?.label) {
modelText = eff ? stripEffortLabelSuffix(matched.label) : matched.label;
if (!eff && isAgy) {
const parsed = stripAgyEffortSuffix(matched.id);
if (parsed.effort) {
modelText = stripEffortLabelSuffix(matched.label);
eff = parsed.effort;
}
}
} else if (isAgy) {
const parsed = stripAgyEffortSuffix(rawModel);
if (parsed.effort) {
modelText = formatBotModelSlug(parsed.family);
if (!eff) eff = parsed.effort;
} else {
modelText = formatBotModelSlug(rawModel);
}
} else {
modelText = formatBotModelSlug(rawModel);
}
}
const effortText = eff ? t(BOT_EFFORT_LABEL[eff] || eff) : null;
return [refusalAgentLabel(agentId, t), modelText, effortText].filter(Boolean).join(" · ");
};
const LINK_KIND_LABEL = {
file: "File",
url: "URL",
pr: "PR",
issue: "Issue",
commit: "Commit",
branch: "Branch",
thread: "Thread",
channel: "Channel",
message: "Message",
session: "Session",
external: "External",
};
const refusalAgentLabel = (agent, t) => {
const id = String(agent || "").trim().toLowerCase();
if (id === "agy" || id === "antigravity") return "Antigravity";
if (id === "claude") return "Claude Code";
if (id === "codex") return "Codex";
if (id === "opencode" || id === "opencode2") return "OpenCode";
if (id === "cursor") return "Cursor";
if (id === "hermes") return "Hermes";
if (id === "gemini") return "Gemini";
return M.agentName?.(id) || agent || (t ? t("Agent") : "Agent");
};
/** Reads a structured bot chat refusal carried on an RPC error (`e1779f39`, `5fba3d89`). */
const readBotRefusal = (err) => {
const candidate = err?.data?.refusal || err?.response?.error?.data?.refusal || err?.refusal;
return candidate && typeof candidate === "object" && typeof candidate.code === "string"
? candidate
: null;
};
/** Formats a bot chat refusal in phone-side words (never calling a paired desktop "this computer"). */
const mobileBotRefusalText = (refusal, t) => {
if (!refusal || typeof refusal !== "object") return t("Couldn’t start the chat");
const agent = refusalAgentLabel(refusal.agent, t);
const detail = typeof refusal.detail === "string" ? refusal.detail.trim() : "";
switch (refusal.code) {
case "cli_too_old":
if (refusal.installed_version && refusal.minimum_version) {
return t(
"Your {0} CLI is {1}. Chats need {2} or newer.",
agent,
refusal.installed_version,
refusal.minimum_version,
);
}
if (refusal.minimum_version) {
return t("Your {0} CLI is too old. Chats need {1} or newer.", agent, refusal.minimum_version);
}
return t("Your {0} CLI is older than chats support.", agent);
case "cli_not_installed":
return t("{0} CLI is not installed on desktop.", agent);
case "bot_paused":
return detail
? t("Bot '{0}' is paused. Resume it to start a chat.", detail)
: t("This bot is paused. Resume it to start a chat.");
case "unknown_agent":
return t("Agent '{0}' is not available on desktop.", agent);
case "invalid_launch_config":
return detail
? t("Couldn’t start {0} chat: {1}", agent, detail)
: t("{0} launch configuration is invalid.", agent);
case "host_unsupported":
return detail ? t(detail) : t("Chats are not supported on desktop.");
case "auth_required":
return t("Sign in to {0} on desktop to start a chat.", agent);
case "quota_exceeded":
return detail
? t("{0} quota reached: {1}", agent, detail)
: t("{0} usage quota has been reached.", agent);
case "spawn_failed":
return detail
? t("Couldn’t start {0} chat: {1}", agent, detail)
: t("Couldn’t start {0} chat.", agent);
default:
return detail ? t(detail) : t("Couldn’t start the chat");
}
};
M.botRefusal = { read: readBotRefusal, format: mobileBotRefusalText };
const hostBotSnapSig = (hostId, snap, known) => {
const b = snap?.bots;
const s = known?.size
? (snap?.sessions || [])
.filter((x) => known.has(Number(x.id)))
.map((x) => `${x.id}:${x.exited ? 1 : 0}:${x.state || ""}`)
.join(".")
: "";
return `${hostId ?? "local"}|${b?.count ?? ""}:${b?.needs_you ?? ""}:${b?.pending_access ?? ""}:${b?.live_sessions ?? ""}:${b?.rev ?? ""}|${s}`;
};
const EXTERNAL_SOURCE_LABEL = {
telegram: "Telegram",
slack: "Slack",
discord: "Discord",
google: "Google",
github: "GitHub",
linear: "Linear",
composio: "Composio",
email: "Email",
gmail: "Gmail",
};
const formatSource = (source, t) => {
const raw = String(source || "").trim();
if (!raw) return "";
const mapped = EXTERNAL_SOURCE_LABEL[raw.toLowerCase()];
return mapped ? t(mapped) : t(raw);
};
const setBotDraft = (ctx, key, value) => {
if (!key) return;
if (value) ctx.state.drafts?.set?.(key, value);
else ctx.state.drafts?.delete?.(key);
(ctx.saveDrafts || M.persistDrafts)?.();
};
const deleteBotDraft = (ctx, key) => {
if (!key) return;
ctx.state.drafts?.delete?.(key);
(ctx.saveDrafts || M.persistDrafts)?.();
};
const hasHostWithTwoOrMoreBots = (botList) => {
if (!Array.isArray(botList) || botList.length < 2) return false;
const counts = new Map();
for (const b of botList) {
const hid = b?._hostId ?? null;
const next = (counts.get(hid) || 0) + 1;
if (next >= 2) return true;
counts.set(hid, next);
}
return false;
};
const REC_TAG_RE = /추천|권장|recommend(?:ed)?|\brec\b/i;
const TRAILING_REC_RE = /(?:\(|\[)\s*(?:추천|권장|recommended)\s*(?:\)|\])/i;
function detectFallbackChoices(rawText) {
const cleaned = String(rawText || "").replace(/```[\s\S]*?```/g, "").trim();
if (!cleaned) return null;
const parsePart = (part, expectedNum) => {
const m = /^\s*(?:\((\d+)(?:\s*,\s*([^)]+))?\)|(\d+)[.)])\s+(.+?)\s*$/.exec(part);
if (!m) return null;
const num = Number(m[1] || m[3]);
if (num !== expectedNum) return null;
const tag = m[2] || "";
const label = m[4].replace(/[?]+$/, "").trim();
if (!label || label.length > 140) return null;
return { label, recommended: Boolean((tag && REC_TAG_RE.test(tag)) || TRAILING_REC_RE.test(label)) };
};
const lines = cleaned.split(/\r?\n/);
for (const line of lines) {
if (!/\s+(?:vs\.?|또는)\s+/i.test(line)) continue;
const startIdx = line.search(/(?:^|[\s:;—–-])(?:\(1(?:\s*,|\))|1[.)]\s)/);
if (startIdx < 0) continue;
const tail = line.slice(startIdx).replace(/^[\s:;—–-]+/, "");
const parts = tail.split(/\s+(?:vs\.?|또는)\s+/i);
if (parts.length < 2 || parts.length > 5) continue;
const parsed = parts.map((p, idx) => parsePart(p, idx + 1));
if (parsed.every(Boolean)) return parsed;
}
let run = [];
let best = null;
for (const line of lines) {
const trimmed = line.trim();
if (!trimmed) {
if (run.length >= 2 && run.length <= 5 && !best) best = run;
run = [];
continue;
}
const item = parsePart(trimmed, run.length + 1);
if (item) {
run.push(item);
} else {
if (run.length >= 2 && run.length <= 5 && !best) best = run;
const restart = parsePart(trimmed, 1);
run = restart ? [restart] : [];
}
}
if (!best && run.length >= 2 && run.length <= 5) best = run;
return best;
}
const safeMsg = (e, t) => {
const refusal = readBotRefusal(e);
if (refusal) return mobileBotRefusalText(refusal, t);
const raw = String(e?.message || e || "").trim();
if (!raw) return t("Request failed. Check the desktop connection and try again.");
if (/invalid mobile authentication or frame|unexpected (?:daemon|control)|bad request|os error|sqlite|rusqlite|secrets\.enc|vault|dpapi|keychain|\.sock\b|\\\\/i.test(raw)) {
return t("Request failed. Check the desktop connection and try again.");
}
const cleaned = raw.replace(/(?:\/(?:Users|home|var|tmp|Volumes)\/|[A-Za-z]:\\)[^\s'"`),;\]]+/gi, "[path]");
if (/^group not found(?::|$)/i.test(cleaned)) return t("Group not found");
if (/^group thread not found(?::|$)/i.test(cleaned)) return t("Group thread not found");
if (/group message text must be between 1 and 32768 bytes/i.test(cleaned)) return t("Message must be between 1 and 32,768 bytes.");
if (/^permission denied(?::|$)/i.test(cleaned)) return t("Permission denied");
const botNotFound = /^bot not found:\s*(.+)$/i.exec(cleaned);
if (botNotFound) return t("Bot not found: {0}", botNotFound[1]);
const itemNotFound = /^bot item not found:\s*(.+)$/i.exec(cleaned);
if (itemNotFound) return t("Bot item not found: {0}", itemNotFound[1]);
const schedNotFound = /^schedule not found:\s*(.+)$/i.exec(cleaned);
if (schedNotFound) return t("Schedule not found: {0}", schedNotFound[1]);
const linkNotFound = /^link not found:\s*(.+)$/i.exec(cleaned);
if (linkNotFound) return t("Link not found: {0}", linkNotFound[1]);
const alreadyRunning = /^(.+) is already running$/i.exec(cleaned);
if (alreadyRunning) return t("{0} is already running", alreadyRunning[1]);
return t(cleaned);
};
const normEngineMode = (v) => {
const s = String(v || "").trim().toLowerCase();
return s === "structured" ? "structured" : s === "pty" ? "pty" : "";
};
const normLifecycle = (v) => {
const s = String(v || "").trim().toLowerCase().replace(/[^a-z]/g, "");
if (s === "atrest") return "at_rest";
if (s === "ptytakeover") return "pty_takeover";
if (s === "live") return "live";
if (s === "closed") return "closed";
return "";
};
const isAtRestBotSession = (s, chatState) => {
const lc = normLifecycle(chatState?.lifecycle || s?.lifecycle);
if (lc === "at_rest") return true;
if (lc === "closed") return false;
const em = normEngineMode(chatState?.engine_mode || s?.engine_mode);
return Boolean(s && s.pid === 0 && (em === "structured" || (lc === "" && s.live === true && !s.last_error)));
};
const isStructuredBotSession = (s, chatState) =>
normEngineMode(chatState?.engine_mode || s?.engine_mode) === "structured";
const isReadyBotSession = (s, chatState) => {
if (!s) return false;
const lc = normLifecycle(chatState?.lifecycle || s.lifecycle);
if (lc === "closed") return false;
if (lc === "at_rest" || lc === "live" || lc === "pty_takeover") return true;
if (isAtRestBotSession(s, chatState)) return true;
return Boolean(s.live);
};
const isUnsupportedStructuredAction = (err) => {
const msg = String(err?.message || err || "");
return /invalid mobile authentication or frame|unknown (?:variant|action)|unsupported|not (?:yet )?(?:implemented|supported)|invalid request/i.test(msg);
};
const isTakeoverBusyError = (err) => {
if (err?.data?.busy === true || err?.code === "busy") return true;
const msg = String(err?.message || err || "");
return /active[- ]?turn|turn\s+(?:is\s+)?(?:in progress|running|active|busy)|mid-?flight|busy|use force|force.*true/i.test(msg);
};
const botSessionStatusLabel = (s, isReady) =>
!isReady ? "Exited" : s?.working ? "Working" : isAtRestBotSession(s) ? "Ready" : "Active";
const isUserBotChat = (s) =>
!!s && !s.link_id && !/\(group:/i.test(String(s.label || "")) &&
(!s.kind || s.kind === "home" || s.kind === "chat");
const isHomeBotSession = (s) =>
isUserBotChat(s) && (s.kind ? s.kind === "home" : /^home$/i.test(String(s.label || "").trim()));
const botSessionRank = (s) => (isHomeBotSession(s) ? 0 : isUserBotChat(s) ? 1 : 2);
const sortBotSessions = (arr) =>
(Array.isArray(arr) ? arr : []).slice().sort((a, b) => botSessionRank(a) - botSessionRank(b));
function pickDefaultBotSession(sessions, preferredSid, selectedSid = null) {
const chats = sortBotSessions(sessions).filter((s) =>
isUserBotChat(s) && Number.isSafeInteger(Number(s.session_id)) && Number(s.session_id) > 0);
const byId = (sid) => chats.find((s) => Number(s.session_id) === Number(sid));
// A deliberate history selection stays put while mounted. On entry, a cached
// secondary chat must never displace Home, even if Home is asleep.
const preferred = byId(preferredSid);
const home = chats.filter(isHomeBotSession);
const picked = byId(selectedSid) ||
(isReadyBotSession(preferred) && isHomeBotSession(preferred) && preferred) ||
home.find((s) => isReadyBotSession(s)) || home[0] || preferred || chats.find((s) => isReadyBotSession(s)) || chats[0];
return picked ? Number(picked.session_id) : null;
}
function guardedAction(fn, getNodes, isDisabled) {
let busy = false;
const syncNodes = () => {
const nodes = typeof getNodes === "function" ? getNodes() : getNodes || [];
const dis = busy || Boolean(isDisabled?.());
for (const n of nodes) if (n) n.disabled = dis;
};
const run = async (...args) => {
if (busy) return;
busy = true;
syncNodes();
try {
return await fn(...args);
} finally {
busy = false;
syncNodes();
}
};
run.isBusy = () => busy;
return run;
}
function bindTextareaImeSubmit(textarea, onSubmit, signal) {
let composing = false;
let compEnd = 0;
const opt = signal ? { signal } : undefined;
textarea.addEventListener("compositionstart", () => { composing = true; }, opt);
textarea.addEventListener("compositionend", () => { composing = false; compEnd = Date.now(); }, opt);
textarea.addEventListener(
"keydown",
(ev) => {
if (composing || ev.isComposing || ev.keyCode === 229) return;
if (ev.key === "Enter" && Date.now() - compEnd < 80) return;
if (ev.key === "Enter" && (ev.metaKey || ev.ctrlKey)) {
ev.preventDefault();
onSubmit();
}
},
opt,
);
return () => composing || Date.now() - compEnd < 80;
}
const safeHref = (url) => (/^https?:\/\//i.test(String(url || "").trim()) ? String(url).trim() : null);
const isValidColor = (color) => /^#[0-9a-f]{3,8}$/i.test(String(color || "").trim());
const isSafeAvatarSrc = (mime, b64) =>
/^image\/(?:png|jpeg|webp|svg\+xml)$/i.test(String(mime || "").trim()) &&
typeof b64 === "string" &&
b64.length > 0 &&
/^[A-Za-z0-9+/=]+$/.test(b64);
const avatarStamp = (b) => `${b?.avatar || ""}|${b?.avatar_color || ""}|${b?.updated_at_ms || 0}`;
const BOTS_ITEM_WAITING_CAPABILITY = "bots.item-waiting.v1";
const resolveHostConn = (ctx, hostId) => {
const conns = Array.isArray(ctx.connections) ? ctx.connections : ctx.getConnections?.() || [];
return hostId ? conns.find((c) => c.id === hostId) : conns.find((c) => c.active) || conns[0] || null;
};
const hostSupportsItemWaiting = (ctx, hostId) => {
const conn = resolveHostConn(ctx, hostId);
return Boolean(conn?.snapshot?.capabilities?.bots_item_waiting || (!hostId && ctx.state?.snapshot?.capabilities?.bots_item_waiting));
};
const hostSupportsBotsBundle = (ctx, hostId) => {
const conn = resolveHostConn(ctx, hostId);
return Boolean(conn?.snapshot?.capabilities?.bots_bundle || (!hostId && ctx.state?.snapshot?.capabilities?.bots_bundle));
};
const hostSupportsBotsStructured = (ctx, hostId) => {
const conn = resolveHostConn(ctx, hostId);
const caps = conn?.snapshot?.capabilities || (!hostId ? ctx.state?.snapshot?.capabilities : null);
return Boolean(caps?.bots_structured || caps?.["bots.structured.v1"]);
};
const hostSupportsBotsWorkroom = (ctx, hostId) => {
const conn = resolveHostConn(ctx, hostId);
const caps = conn?.snapshot?.capabilities || (!hostId ? ctx.state?.snapshot?.capabilities : null);
return caps?.bots_workroom === true;
};
let wrReqSeq = 0;
function newWrRequestId() {
const c = globalThis.crypto;
if (c?.getRandomValues) {
const b = new Uint8Array(8);
c.getRandomValues(b);
return `wr_${Array.from(b, (x) => x.toString(16).padStart(2, "0")).join("")}`;
}
return `wr_${Date.now().toString(36)}_${++wrReqSeq}`;
}
const withWaitingCap = (ctx, hostId, req) =>
hostSupportsItemWaiting(ctx, hostId)
? { ...req, capabilities: [BOTS_ITEM_WAITING_CAPABILITY] }
: req;
// Credential-scoped SWR cache + bounded localStorage cold-boot seed for #/bots and #/bots/:id.
const BOTS_SEED_PREFIX = "krill-mobile-bots-seed-v1:";
const BOTS_SEED_TTL_MS = 24 * 60 * 60 * 1000;
const BOTS_SEED_MAX_AVATAR_B64 = 180 * 1024;
const BOTS_SEED_MAX_JSON = 180 * 1024;
const botsCacheBuckets = new Map();
const safeStorageGet = (key) => {
try {
return globalThis.localStorage?.getItem?.(key) ?? null;
} catch {
return null;
}
};
const safeStorageSet = (key, value) => {
try {
globalThis.localStorage?.setItem?.(key, value);
} catch {}
};
const safeStorageRemove = (key) => {
try {
globalThis.localStorage?.removeItem?.(key);
} catch {}
};
function loadBotsSeed(bucket) {
if (!bucket.persistable || bucket.seeded) return;
bucket.seeded = true;
const raw = safeStorageGet(`${BOTS_SEED_PREFIX}${bucket.hostId}`);
if (!raw) return;
try {
const parsed = JSON.parse(raw);
if (!parsed || typeof parsed !== "object" || parsed.scope !== bucket.scope) return;
if (!Number.isFinite(parsed.savedAt) || Date.now() - parsed.savedAt > BOTS_SEED_TTL_MS) {
safeStorageRemove(`${BOTS_SEED_PREFIX}${bucket.hostId}`);
return;
}
if (parsed.hub && typeof parsed.hub === "object") {
bucket.hub = {
bots: Array.isArray(parsed.hub.bots) ? parsed.hub.bots : [],
cursor: parsed.hub.cursor || null,
items: Array.isArray(parsed.hub.items) ? parsed.hub.items : [],
requests: Array.isArray(parsed.hub.requests) ? parsed.hub.requests : [],
statuses: Array.isArray(parsed.hub.statuses) ? parsed.hub.statuses : [],
groups: Array.isArray(parsed.hub.groups) ? parsed.hub.groups : [],
folders: Array.isArray(parsed.hub.folders) ? parsed.hub.folders : [],
sessions: Array.isArray(parsed.hub.sessions) ? parsed.hub.sessions : [],
etag: typeof parsed.hub.etag === "string" ? parsed.hub.etag : null,
at: Number(parsed.hub.at) || parsed.savedAt,
};
}
if (parsed.avatars && typeof parsed.avatars === "object") {
for (const [bid, av] of Object.entries(parsed.avatars)) {
if (av && isSafeAvatarSrc(av.mime, av.data_base64)) bucket.avatars.set(bid, av);
}
}
if (parsed.activeSessions && typeof parsed.activeSessions === "object") {
for (const [bid, sid] of Object.entries(parsed.activeSessions)) {
const n = Number(sid);
if (Number.isSafeInteger(n) && n > 0) bucket.activeSessions.set(bid, n);
}
}
} catch {}
}
function saveBotsSeed(bucket) {
if (!bucket?.persistable) return;
const avatarsObj = {};
let avatarBytes = 0;
let avatarCount = 0;
for (const [bid, av] of bucket.avatars.entries()) {
if (!av || !isSafeAvatarSrc(av.mime, av.data_base64)) continue;
if (avatarCount >= 16 || avatarBytes + av.data_base64.length > BOTS_SEED_MAX_AVATAR_B64) break;
avatarsObj[bid] = { bot_id: av.bot_id || bid, mime: av.mime, data_base64: av.data_base64, stamp: av.stamp };
avatarBytes += av.data_base64.length;
avatarCount++;
}
const activeSessionsObj = {};
let sessCount = 0;
for (const [bid, sid] of bucket.activeSessions.entries()) {
if (sessCount >= 50) break;
if (Number.isSafeInteger(sid) && sid > 0) {
activeSessionsObj[bid] = sid;
sessCount++;
}
}
const hubSeed = bucket.hub
? {
bots: (bucket.hub.bots || []).slice(0, 50),
cursor: bucket.hub.cursor || null,
items: (bucket.hub.items || []).slice(0, 40),
requests: (bucket.hub.requests || []).slice(0, 30),
statuses: (bucket.hub.statuses || []).slice(0, 50),
groups: (bucket.hub.groups || []).slice(0, 50),
folders: (bucket.hub.folders || []).slice(0, 64),
sessions: (bucket.hub.sessions || []).slice(0, 100),
etag: bucket.hub.etag || null,
at: bucket.hub.at || Date.now(),
}
: null;
const buildPayload = (withAvatars, withItems) =>
JSON.stringify({
scope: bucket.scope,
savedAt: Date.now(),
hub: hubSeed ? { ...hubSeed, ...(withItems ? {} : { items: [] }) } : null,
avatars: withAvatars ? avatarsObj : {},
activeSessions: activeSessionsObj,
});
const wantAvatars = avatarCount > 0 && avatarBytes + 16384 <= BOTS_SEED_MAX_JSON;
let serialized = buildPayload(wantAvatars, true);
if (serialized.length > BOTS_SEED_MAX_JSON && wantAvatars) serialized = buildPayload(false, true);
if (serialized.length > BOTS_SEED_MAX_JSON) serialized = buildPayload(false, false);
if (serialized.length <= BOTS_SEED_MAX_JSON) {
safeStorageSet(`${BOTS_SEED_PREFIX}${bucket.hostId}`, serialized);
}
}
function botsCacheBucket(ctx, hostId) {
const conn = resolveHostConn(ctx, hostId);
const hid = hostId ?? conn?.id ?? "local";
const realScope = typeof conn?.cacheScope === "string" && conn.cacheScope ? conn.cacheScope : null;
const scope = realScope || (conn?.id ? `id:${conn.id}` : "local");
const key = `${hid}\0${scope}`;
let bucket = botsCacheBuckets.get(key);
if (!bucket) {
// Evict any prior scope for the same hostId when credentials rotate.
for (const [existingKey, existing] of botsCacheBuckets.entries()) {
if (existing.hostId === hid) botsCacheBuckets.delete(existingKey);
}
bucket = {
hostId: hid,
scope,
persistable: Boolean(realScope),
seeded: false,
hub: null,
details: new Map(),
groups: new Map(),
avatars: new Map(),
avatarInFlight: new Set(),
activeSessions: new Map(),
prefetchedAt: 0,
prefetching: false,
};
botsCacheBuckets.set(key, bucket);
loadBotsSeed(bucket);
if (bucket.persistable && M.localDb) {
const dbHub = !bucket.hub ? M.localDb.get(bucket.hostId, bucket.scope, "hub", "main") : null;
if (dbHub && Array.isArray(dbHub.bots)) {
bucket.hub = dbHub;
rememberActiveSessions(bucket, dbHub.sessions);
}
M.localDb.warm(bucket.hostId, bucket.scope);
}
}
return bucket;
}
function compactGroupForDb(gv) {
if (!gv || typeof gv !== "object") return null;
const msgs = Array.isArray(gv.messages) ? gv.messages.slice(-40) : [];
return { ...gv, messages: msgs };
}
function savePrefetchedChatToDb(ctx, bucket, sid, res, reqOffset = 0, prevChatOverride = null, fromDisk = false) {
if (!res || !res.bound) return;
const cacheOn = ctx.state?.preferences?.chatLocalCache !== false;
const prev = prevChatOverride || (bucket.persistable && cacheOn ? M.localDb?.get?.(bucket.hostId, bucket.scope, "chat", String(sid)) : null);
const cleared = typeof res.cleared_at_ms === "number" && res.cleared_at_ms > (prev?.clearedAtMs || 0);
const start = typeof res.page_start === "number" ? res.page_start : (res.reset || cleared ? 0 : (Number.isSafeInteger(reqOffset) && reqOffset >= 0 ? reqOffset : 0));
const rawItems = Array.isArray(res.items) ? res.items : [];
const incoming = rawItems.map((item, idx) => ({
...item,
id: item.id || `${start}:${idx}`,
_pageStart: start,
}));
let merged = incoming;
if (!res.reset && !cleared && prev && Array.isArray(prev.items) && (!prev.generation || !res.generation || prev.generation === res.generation)) {
const seen = new Set(prev.items.map((x) => x.id));
merged = [...prev.items, ...incoming.filter((x) => !seen.has(x.id))];
}
let trunc = 0;
const prev40 = merged.at(-41);
const tail = merged.slice(-40).map((it, i) => {
let c = it;
for (const k of ["text", "translated_text"]) if (typeof c[k] === "string" && c[k].length > 12000) { c = { ...c, [k]: c[k].slice(0, 12000) }; trunc = 1; }
if (!i && prev40 && prev40._pageStart === c._pageStart && !c._clipped) c = { ...c, _clipped: true };
return c;
});
const prevPages = !res.reset && !cleared && Array.isArray(prev?.pages)
? prev.pages.filter((p) => p && typeof p === "object" && !Array.isArray(p) && Number.isSafeInteger(p.start) && Number.isSafeInteger(p.next))
: [];
const pages = typeof res.next_offset === "number" && Number.isSafeInteger(start) && start >= 0 && res.next_offset >= 0 && start !== res.next_offset
? [...prevPages.filter((p) => p.start !== start), { start, next: res.next_offset }].slice(-4)
: prevPages.slice(-4);
const now = Date.now();
const snap = {
items: tail,
offset: typeof res.next_offset === "number" ? res.next_offset : (prev?.offset || 0),
generation: res.generation || prev?.generation || "",
agent: res.agent || prev?.agent || "",
bound: true,
clearedAtMs: typeof res.cleared_at_ms === "number" ? res.cleared_at_ms : prev?.clearedAtMs,
botNotes: Array.isArray(res.bot_notes) ? res.bot_notes.slice(-20) : (prev?.botNotes || []),
pages: pages.slice(-2),
lastSuccess: now,
...(trunc ? { truncated: 1 } : {}),
at: now,
};
const unchanged = !incoming.length && !res.reset && !cleared && prev?.bound && prev.offset === snap.offset && (!res.generation || !prev.generation || prev.generation === res.generation);
if (bucket.persistable && cacheOn && !(unchanged && fromDisk)) {
M.localDb?.set?.(bucket.hostId, bucket.scope, "chat", String(sid), snap);
M.chatStorage?.write?.({
scope: bucket.scope,
host: bucket.hostId,
sessionId: sid,
at: now,
agent: snap.agent,
bound: true,
offset: snap.offset,
generation: snap.generation,
...(typeof snap.clearedAtMs === "number" ? { clearedAtMs: snap.clearedAtMs } : {}),
pages,
items: merged.slice(-1000).map((it) => { const c = { ...it }; delete c._retainedBytes; return c; }),
});
}
const activeHost = (ctx.getConnections?.() || []).find((h) => h.active)?.id ?? null;
if ((bucket.hostId === activeHost || bucket.hostId === "local") && ctx.state) {
const cm = ctx.state.chatCache || (ctx.state.chatCache = new Map());
const cur = cm.get(sid);
if (!cur || (!cur.mounts && !cur.progress && !cur.sending && !cur.loaded && !cur.items?.length)) {
cm.set(sid, {
offset: snap.offset,
items: snap.items.map((it) => ({ ...it, _retainedBytes: JSON.stringify(it).length * 2 })),
agent: snap.agent,
bound: true,
initialized: true,
loaded: true,
lastSuccess: now,
...(trunc ? { truncated: 1 } : {}),
generation: snap.generation,
clearedAtMs: snap.clearedAtMs,
botNotes: snap.botNotes,
pages: snap.pages,
});
}
}
}
function isHostConnReady(ctx, hostId) {
const conns = typeof ctx.getConnections === "function" ? ctx.getConnections() : [];
if (!conns.length) return !ctx.state?.cached && ctx.state?.connection?.phase === "ready";
const match = hostId ? conns.find((h) => h?.id === hostId) : (conns.find((h) => h?.active) || conns[0]);
return Boolean(match && match.connection?.phase === "ready" && !match.cached);
}
function scheduleBotsPrefetch(ctx, hostOutcomes) {
const cacheOn = () => ctx.state?.preferences?.chatLocalCache !== false;
if (ctx.signal?.aborted || globalThis.document?.hidden || typeof setTimeout !== "function" || !cacheOn()) return;
const timer = setTimeout(async () => {
if (ctx.signal?.aborted || globalThis.document?.hidden || !cacheOn()) return;
const now = Date.now();
for (const outcome of hostOutcomes || []) {
if (ctx.signal?.aborted || globalThis.document?.hidden || !cacheOn()) break;
const hid = outcome?.host?.id ?? null;
if (!isHostConnReady(ctx, hid)) continue;
const bucket = botsCacheBucket(ctx, hid);
if (!bucket?.hub || bucket.prefetching || now - (bucket.prefetchedAt || 0) < 30000) continue;
bucket.prefetching = true;
let completed = true;
const canRun = () => !ctx.signal?.aborted && !globalThis.document?.hidden && isHostConnReady(ctx, hid) && cacheOn();
try {
const hBots = (bucket.hub.bots || []).filter((b) => b && !b.paused);
const hSessions = bucket.hub.sessions || [];
const hItems = bucket.hub.items || [];
const scoreBot = (b) => {
const needs = hItems.some((i) => i.owner_bot_id === b.id && i.status === "needs_you") ? 2e13 : 0;
const work = hSessions.some((s) => s.bot_id === b.id && s.live && s.working) ? 1e13 : 0;
let ts = Number(b.updated_at_ms || b.created_at_ms || 0);
for (const s of hSessions) {
if (s.bot_id === b.id) ts = Math.max(ts, Number(s.last_activity_at_ms || s.created_at_ms || 0));
}
return needs + work + ts;
};
const topBots = [...hBots].sort((a, b) => scoreBot(b) - scoreBot(a)).slice(0, 3);
for (const b of topBots) {
if (!canRun()) { completed = false; break; }
const bSess = hSessions.filter((s) => s.bot_id === b.id);
const homeSid = pickDefaultBotSession(bSess, bucket.activeSessions.get(b.id));
if (!Number.isSafeInteger(homeSid) || homeSid <= 0) continue;
const memEntry = ctx.state?.chatCache?.get?.(homeSid) || null;
const diskHit = bucket.persistable && M.chatStorage?.read
? await M.chatStorage.read(bucket.scope, homeSid).catch(() => null)
: null;
if (!canRun()) { completed = false; break; }
const prevLocal = bucket.persistable ? M.localDb?.get?.(bucket.hostId, bucket.scope, "chat", String(homeSid)) : null;
const prevChat = (memEntry?.loaded && memEntry.items?.length ? memEntry : null) || diskHit || prevLocal;
const cachedAt = Number(prevChat?.lastSuccess || prevChat?.at || 0);
if (prevChat && cachedAt > 0 && now - cachedAt < 30000) continue;
const prevOff = prevChat?.bound && typeof prevChat.offset === "number" && prevChat.offset > 0 ? prevChat.offset : 0;
try {
let res = await rpcHost(ctx, hid, {
action: "chat_poll",
session: homeSid,
offset: prevOff,
...(prevOff ? {} : { latest: true }),
}, { priority: "low" });
if (!canRun()) { completed = false; break; }
const genChanged = Boolean(prevChat?.generation && res?.generation && prevChat.generation !== res.generation);
const clearedChanged = typeof res?.cleared_at_ms === "number" && res.cleared_at_ms > (prevChat?.clearedAtMs || 0);
if (prevOff > 0 && res && (res.reset || genChanged || clearedChanged || !res.bound)) {
res = await rpcHost(ctx, hid, {
action: "chat_poll",
session: homeSid,
offset: 0,
latest: true,
}, { priority: "low" });
if (!canRun()) { completed = false; break; }
if (clearedChanged && res && !res.bound && !(res.items || []).length && bucket.persistable) {
M.chatStorage?.remove?.(bucket.scope, homeSid);
M.localDb?.del?.(bucket.hostId, bucket.scope, "chat", String(homeSid));
} else {
savePrefetchedChatToDb(ctx, bucket, homeSid, res, 0, null, false);
}
} else {
savePrefetchedChatToDb(ctx, bucket, homeSid, res, prevOff, prevChat, prevChat === diskHit && !!diskHit);
}
} catch {
if (ctx.signal?.aborted) { completed = false; break; }
}
}
if (completed) bucket.prefetchedAt = Date.now();
} finally {
bucket.prefetching = false;
}
}
}, 800);
ctx.signal?.addEventListener?.("abort", () => clearTimeout(timer), { once: true });
timer.unref?.();
}
function invalidateBotsCache(ctx, hostId, botId) {
const bucket = botsCacheBucket(ctx, hostId);
if (bucket.hub) bucket.hub.etag = null;
for (const [k, d] of bucket.details.entries()) {
if (!botId || k.startsWith(`${botId}:`)) d.etag = null;
}
}
function rememberActiveSessions(bucket, sessions) {
if (!bucket || !Array.isArray(sessions)) return;
const byBot = new Map();
for (const s of sessions) {
if (!s?.bot_id) continue;
let list = byBot.get(s.bot_id);
if (!list) {
list = [];
byBot.set(s.bot_id, list);
}
list.push(s);
}
for (const [bid, list] of byBot.entries()) {
const picked = pickDefaultBotSession(list, bucket.activeSessions.get(bid));
if (picked) bucket.activeSessions.set(bid, picked);
}
}
function fetchMissingAvatars(ctx, hostId, botList, onLoaded) {
const bucket = botsCacheBucket(ctx, hostId);
const missing = [];
const stamps = new Map();
let cleared = false;
for (const b of botList || []) {
if (!b?.id || stamps.has(b.id)) continue;
const st = avatarStamp(b);
stamps.set(b.id, st);
if (!b.avatar) {
if (bucket.avatars.get(b.id)?.data_base64) cleared = true;
bucket.avatars.delete(b.id);
continue;
}
if (bucket.avatarInFlight.has(b.id) || bucket.avatars.get(b.id)?.stamp === st) continue;
missing.push(b.id);
}
const notify = () => {
saveBotsSeed(bucket);
if (!ctx.signal.aborted) onLoaded();
};
if (cleared) notify();
if (!missing.length) return;
const finishAvatar = (id, av) => {
const stamp = stamps.get(id), ok = av && isSafeAvatarSrc(av.mime, av.data_base64), had = bucket.avatars.get(id)?.data_base64;
bucket.avatars.set(id, ok ? { ...av, stamp } : { stamp });
return Boolean(ok || had);
};
if (hostSupportsBotsBundle(ctx, hostId)) {
const runBatch = (ids) => {
const batch = ids.slice(0, 32);
const rest = ids.slice(32);
for (const id of batch) bucket.avatarInFlight.add(id);
rpcHost(ctx, hostId, { action: "bots.avatars.read", bot_ids: batch }, { priority: "low" })
.then((res) => {
let changed = false;
const map = res?.avatars && typeof res.avatars === "object" ? res.avatars : {};
const remaining = Array.isArray(res?.remaining) ? res.remaining.filter((x) => typeof x === "string") : [];
const remSet = new Set(remaining);
for (const id of batch) {
bucket.avatarInFlight.delete(id);
if (!remSet.has(id) && finishAvatar(id, map[id])) changed = true;
}
if (changed) notify();
const nextIds = [...remaining, ...rest].filter((id) => !bucket.avatarInFlight.has(id) && bucket.avatars.get(id)?.stamp !== stamps.get(id));
if (!ctx.signal.aborted && nextIds.length) runBatch(nextIds);
})
.catch(() => {
for (const id of batch) bucket.avatarInFlight.delete(id);
});
};
runBatch(missing);
return;
}
for (const id of missing) {
bucket.avatarInFlight.add(id);
rpcHost(ctx, hostId, { action: "bots.avatar.read", bot_id: id }, { priority: "low" })
.then((av) => {
bucket.avatarInFlight.delete(id);
if (finishAvatar(id, av)) notify();
})
.catch(() => {
bucket.avatarInFlight.delete(id);
});
}
}
M.botsCache = {
clearHost(hostId) {
if (hostId === undefined || hostId === null) {
for (const bucket of botsCacheBuckets.values()) {
safeStorageRemove(`${BOTS_SEED_PREFIX}${bucket.hostId}`);
}
botsCacheBuckets.clear();
multiPicks.clear();
M.localDb?.clear?.();
M.chatStorage?.clear?.();
return;
}
for (const [k, bucket] of botsCacheBuckets.entries()) {
if (bucket.hostId === hostId) botsCacheBuckets.delete(k);
}
pruneMultiPicks(null, hostId);
safeStorageRemove(`${BOTS_SEED_PREFIX}${hostId}`);
M.localDb?.purgeHost?.(hostId);
M.chatStorage?.purgeHost?.(hostId);
},
invalidate: invalidateBotsCache,
findHost(botId) {
for (const b of botsCacheBuckets.values()) {
if ((b.hub?.bots || []).some((x) => x.id === botId || x.slug === botId)) return b.hostId;
}
return null;
},
};
const statusTone = (status) => {
if (status === "needs_you") return "waiting";
if (status === "waiting") return "item-waiting";
if (status === "working" || status === "running") return "working";
if (status === "done" || status === "connected" || status === "active") return "connected";
if (status === "error" || status === "blocked") return "blocked";
return "unknown";
};
const statusLabel = (status, t) => {
if (status === "needs_you") return t("Needs you");
if (status === "working") return t("Working");
if (status === "waiting") return t("Waiting");
if (status === "running") return t("Running");
if (status === "planned") return t("Planned");
if (status === "done") return t("Done");
if (status === "canceled") return t("Canceled");
if (status === "connected") return t("Connected");
if (status === "connecting") return t("Connecting…");
if (status === "disconnected") return t("Disconnected");
if (status === "disabled") return t("Disabled");
if (status === "paused") return t("Paused");
if (status === "active") return t("Active");
if (status === "error") return t("Error");
return t(String(status || "Unknown"));
};
const errorCategoryLabel = (category, t) => {
if (!category) return null;
if (category === "signed_out") return t("Signed out");
if (category === "usage_limit") return t("Usage limit reached");
if (category === "not_set_up") return t("Not set up");
if (category === "folder_missing") return t("Folder missing");
if (category === "agent_error") return t("Agent error");
return t(String(category));
};
const formatTimestamp = (ms, t) => {
const n = Number(ms);
if (!Number.isFinite(n) || n <= 0) return t("Never");
try {
const d = new Date(n);
const now = new Date();
const sameDay =
d.getFullYear() === now.getFullYear() &&
d.getMonth() === now.getMonth() &&
d.getDate() === now.getDate();
return sameDay
? (M.i18n?.formatTime
? M.i18n.formatTime(d, { hour: "2-digit", minute: "2-digit" })
: d.toLocaleTimeString(M.i18n?.language || undefined, { hour: "2-digit", minute: "2-digit" }))
: (M.i18n?.formatDate
? M.i18n.formatDate(d, { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" })
: d.toLocaleString(M.i18n?.language || undefined, { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" }));
} catch {
return t("Never");
}
};
const rawQuestionLine = (q) =>
String(q || "")
.split("\n")
.map((l) => l.trim())
.find(Boolean) || "";
const questionLine = (q) => {
const first = rawQuestionLine(q);
return first
.replace(/^[#>\-*+\s]+/, "")
.replace(/\*\*|__|`/g, "")
.trim();
};
const isOwnerActor = (actor) => Boolean(actor && (actor === "owner" || Object.hasOwn(actor, "owner")));
const eventActorName = (ev, bots, t, hostId) => {
const a = ev?.actor;
if (isOwnerActor(a)) return t("You");
if (a?.bot?.bot_id) return botDisplayName(bots, a.bot.bot_id, hostId);
return t("Auto");
};
const eventStatusTarget = (ev) => {
const raw = String(ev?.text || "");
const parts = raw.split("-> ");
return parts.length > 1 ? parts[parts.length - 1].split(":")[0].trim() : null;
};
const activeWaitEventId = (item) => {
if (!item || item.status !== "waiting" || !String(item.waiting_reason || "").trim()) return null;
const events = Array.isArray(item.events) ? item.events : [];
for (let i = events.length - 1; i >= 0; i--) {
const ev = events[i];
if (ev?.kind === "status" && eventStatusTarget(ev) === "waiting") return ev.id;
}
return null;
};
const answeredDecisionLines = (item, askEv) => {
const decs = Array.isArray(askEv?.decisions) ? askEv.decisions : [];
const answered = decs.map(() => null);
const headPairs = decs.map((d) => {
const norm = questionLine(d.question);
const raw = rawQuestionLine(d.question);
const list = [];
if (norm) list.push(`${norm} →`);
if (raw && raw !== norm) list.push(`${raw} →`);
return list;
});
const events = Array.isArray(item?.events) ? item.events : [];
for (const ev of events) {
if (Number(ev?.id || 0) <= Number(askEv?.id || 0)) continue;
if (ev?.kind !== "commented" || !isOwnerActor(ev?.actor)) continue;
const txt = String(ev.text || "").trim();
if (!txt) continue;
if (decs.length === 1) {
if (!answered[0]) answered[0] = txt;
continue;
}
for (const line of txt.split("\n").map((l) => l.trim())) {
let bestLen = -1;
let bestMatches = [];
headPairs.forEach((cands, i) => {
let decBest = null;
for (const hd of cands) {
if (hd.length > 2 && line.startsWith(hd) && (!decBest || hd.length > decBest.length)) {
decBest = hd;
}
}
if (!decBest) return;
if (decBest.length > bestLen) {
bestLen = decBest.length;
bestMatches = [{ i, hd: decBest }];
} else if (decBest.length === bestLen) {
bestMatches.push({ i, hd: decBest });
}
});
const target = bestMatches.find((m) => !answered[m.i]);
if (target) {
const val = line.slice(target.hd.length).trim();
if (val) answered[target.i] = val;
}
}
}
return answered;
};
const waitingQuestion = (item) => {
if (!item || item.status === "done" || item.status === "canceled") return null;
const events = Array.isArray(item.events) ? item.events : [];
let current = null;
for (let i = 0; i < events.length; i++) {
const ev = events[i];
if (!ev) continue;
if (ev.kind === "status") {
const to = eventStatusTarget(ev);
if (to === "done" || to === "canceled" || (to === "working" && /skipped/i.test(String(ev.text || "")))) {
current = null;
} else if (to === "needs_you") {
if (Array.isArray(ev.decisions) && ev.decisions.length) {
current = ev;
} else {
let sameWrite = false;
for (let j = i - 1; j >= 0; j--) {
if (events[j]?.kind === "commented") {
sameWrite = Boolean(current && events[j].id === current.id && events[j].created_at_ms === ev.created_at_ms);
break;
}
}
if (!sameWrite) current = null;
}
}
continue;
}
if (Array.isArray(ev.decisions) && ev.decisions.length) {
current = ev;
}
}
if (!current) return null;
const answered = answeredDecisionLines(item, current);
const openIndices = [];
answered.forEach((a, i) => {
if (!a) openIndices.push(i);
});
if (!openIndices.length) return null;
if (item.status !== "needs_you" && !answered.some(Boolean)) return null;
return { event: current, decisions: current.decisions, answered, openIndices };
};
// The daemon logs settled and stopped workers as raw lines; read them back for display.
const workerReport = (ev) => {
const raw = String(ev?.text || "").trim();
const s = /^\[dispatch:(\S+) settled\] worker=(.*?) status=(\S+)(?: cwd=.*?)?(?: branch=.*?)?(?: summary=([\s\S]*))?$/.exec(raw);
if (s) return { id: s[1], name: s[2], state: s[3], text: s[4] || "" };
const x = /^Stopped worker (.+) \(([^()\s]+)\)$/.exec(raw);
return x ? { id: x[2], name: x[1], state: "stopped", text: "" } : null;
};
const latestBotContext = (item) => {
const events = Array.isArray(item?.events) ? item.events : [];
let fallback = null;
for (let i = events.length - 1; i >= 0; i--) {
const ev = events[i];
if (!ev || ev.kind !== "commented" || workerReport(ev)) continue;
const txt = String(ev.text || "").trim();
if (!txt) continue;
if (!isOwnerActor(ev.actor)) return { event: ev, text: txt };
if (!fallback) fallback = { event: ev, text: txt };
}
return fallback;
};
const formatItemLinkNode = (ctx, t, link, hideTask, openImage) => {
const { el } = ctx;
const [kind, val] = Object.entries(link || {})[0] || [];
if (!val) return null;
const raw = String(val);
if (kind === "dispatch") {
if (hideTask) return null;
const chip = el("span", t("Linked task"), "bot-link-chip muted");
chip.setAttribute("aria-label", `${t("Linked task")}: ${raw}`);
return chip;
}
const href = kind === "url" || kind === "pr" ? safeHref(raw) : null;
if (href) {
let label = raw;
const prMatch = kind === "pr" ? raw.match(/\/pull\/(\d+)/) : null;
if (prMatch) {
label = `PR #${prMatch[1]}`;
} else {
let path = raw.replace(/^https?:\/\//i, "").replace(/\/$/, "");
try {
const u = new URL(raw);
path = `${u.hostname}${u.pathname === "/" ? "" : u.pathname}`;
} catch {}
label = path.length > 42 ? `${path.slice(0, 41)}…` : path;
}
const a = el("a", label, "bot-link-chip");
a.href = href;
a.title = raw;
a.target = "_blank";
a.rel = "noopener noreferrer";
return a;
}
const base = kind === "file" ? raw.split(/[\\/]/).filter(Boolean).pop() || raw : raw;
const label = `${LINK_KIND_LABEL[kind] ? t(LINK_KIND_LABEL[kind]) : t(kind)}: ${base}`;
if (kind !== "file") return el("span", label, "bot-link-chip muted");
const isImg = M.isImagePath ? M.isImagePath(raw) : /\.(?:png|jpe?g|gif|webp|bmp|svg|avif|heic|heif|ico)(?:[?#].*)?$/i.test(raw.trim());
const btn = el("button", label, `bot-link-chip${isImg ? " bot-link-image" : ""}`);
btn.type = "button";
btn.title = raw;
btn.setAttribute("aria-label", `${t(isImg ? "View image" : "Copy path")}: ${base}`);
btn.addEventListener("click", () => ctx.act(async () => {
if (isImg) return openImage(raw, base);
await M.writeClipboardText(raw);
ctx.toast?.(t("Path copied"));
}));
return btn;
};
// A path, PR or URL someone can open. Worker ids and branch names are not.
const outputLink = (raw) => {
const s = String(raw || "").trim();
if (/^https?:\/\//i.test(s)) return { [/\/pull\/\d+/.test(s) ? "pr" : "url"]: s };
return /^(?:[~/]|file:|[a-z]:[\\/])|\.[a-z]\w{0,4}$/i.test(s) ? { file: M.stripFileUri?.(s) || s } : null;
};
function cardBody(el, tile, title, line) {
tile.setAttribute("aria-hidden", "true");
const copy = el("span", undefined, "bot-card-copy");
copy.append(el("strong", title), el("small", line));
return [tile, copy];
}
// One output as its own card. It opens the way its link chip does.
function outputCard(ctx, t, link, from, openImage) {
const card = formatItemLinkNode(ctx, t, link || {}, true, openImage);
if (!card?.title) return null;
const { el } = ctx;
const [kind, raw] = Object.entries(link)[0];
const type = (kind === "file" && /\.(\w{1,5})$/.exec(raw)?.[1] || t(LINK_KIND_LABEL[kind])).toUpperCase();
const path = raw.replace(/^https?:\/\/[^/]+/i, "").split(/[\\/]/).filter(Boolean);
const name = kind === "file" ? path.pop() : card.textContent;
from ||= kind === "file" ? path.pop() : path.slice(0, 2).join("/");
card.className = "bot-card bot-output";
card.replaceChildren(...cardBody(el, el("span", type, "bot-tile"), name, [type, from].filter(Boolean).join(" · ")));
return card;
}
const itemLabel = (item) => [item.number && `#${item.number}`, cleanLegacyWorkerTitle(item.title)].filter(Boolean).join(" ");
const MOVES = { merge_into: "Merge into chat", split_parallel: "Split into its own work" };
const TASK_ICON = { needs_you: "info", working: "activity", done: "check", canceled: "close" };
// One item on one card: state, number, title, age, and a tap to its detail.
function taskCard(ctx, t, item, onOpen, title = itemLabel(item)) {
const { el } = ctx;
const state = item.status === "working" ? t("In Progress") : item.status && statusLabel(item.status, t);
const line = [state, M.formatAge?.(Number(item.at), t), item.line].filter(Boolean).join(" · ");
const card = ctx.button("", () => onOpen(item), "bot-card bot-task");
const tile = el("span", undefined, `bot-tile ${statusTone(item.status)}`);
tile.append(ctx.icon(TASK_ICON[item.status] || "listChecks"));
card.append(...cardBody(el, tile, title, line), ctx.icon("chevronRight"));
card.setAttribute("aria-label", `${title}, ${line}`);
return card;
}
const formatEventText = (ev, t) => {
const raw = String(ev?.text || "").trim();
if (ev?.kind === "status") {
const target = eventStatusTarget(ev);
const why = /-> waiting: *(.+)/.exec(raw)?.[1];
if (target) return t("Status changed to {0}", statusLabel(target, t)) + (why ? `: ${why}` : "");
}
if (ev?.kind === "snoozed") {
const m = /^snoozed until (\d+)$/i.exec(raw);
if (m) return t("Snoozed until {0}", formatTimestamp(Number(m[1]), t));
}
if (ev?.kind === "unsnoozed" || raw.toLowerCase() === "unsnoozed") {
return t("Unsnoozed");
}
if (ev?.kind === "edited") {
// {"fields":{"title":{"from","to"}}}
let fields = [];
try { fields = Object.keys(JSON.parse(raw).fields); } catch {}
return fields.length ? t("Updated {0}", fields.map((f) => t(f === "doneMeans" ? "done means" : f)).join(", ")) : t("Updated item");
}
if (ev?.kind === "linked") {
const colon = raw.indexOf(":");
if (colon > 0) {
const kind = raw.slice(0, colon).trim().toLowerCase();
const target = raw.slice(colon + 1).trim();
if (kind === "dispatch") return t("Linked {0}", t("Linked task"));
const base = kind === "file" ? target.split(/[\\/]/).filter(Boolean).pop() || target : target;
const kindLabel = LINK_KIND_LABEL[kind] ? t(LINK_KIND_LABEL[kind]) : t(kind);
return t("Linked {0}", `${kindLabel}: ${base}`);
}
}
if (ev?.kind === "made") return t("Created item");
return raw;
};
const botDisplayName = (bots, botId, hostId) => {
if (hostId !== undefined) {
const want = hostId ?? null;
const exact = bots.find((b) => b.id === botId && (b._hostId ?? null) === want);
if (exact?.name) return exact.name;
}
return bots.find((b) => b.id === botId)?.name || botId;
};
function avatarContrastColor(hex) {
const clean = String(hex || "").trim().replace(/^#/, "");
let r, g, b;
if (clean.length === 3 || clean.length === 4) {
r = parseInt(clean[0] + clean[0], 16);
g = parseInt(clean[1] + clean[1], 16);
b = parseInt(clean[2] + clean[2], 16);
} else if (clean.length === 6 || clean.length === 8) {
r = parseInt(clean.slice(0, 2), 16);
g = parseInt(clean.slice(2, 4), 16);
b = parseInt(clean.slice(4, 6), 16);
} else {
return "#ffffff";
}
const lin = (v) => {
const c = v / 255;
return c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
};
const lum = 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b);
return lum > 0.36 ? "#0a0a0a" : "#ffffff";
}
function renderAvatar(el, bot, avatarInfo) {
const hasColor = isValidColor(bot?.avatar_color);
const badge = el("span", undefined, `bot-avatar${hasColor ? " has-color" : ""}`);
if (hasColor) {
badge.style.backgroundColor = bot.avatar_color;
badge.style.color = avatarContrastColor(bot.avatar_color);
}
if (avatarInfo && isSafeAvatarSrc(avatarInfo.mime, avatarInfo.data_base64)) {
const img = el("img", undefined, "bot-avatar-img");
img.alt = "";
img.src = `data:${avatarInfo.mime};base64,${avatarInfo.data_base64}`;
badge.append(img);
return badge;
}
const s = String(bot?.avatar || "").trim();
badge.textContent = (s && !/^(?:upload:|(?:mascot:)?[a-z]\d$)|\./i.test(s) && [...s].length <= 4 ? s : "") || bot?.emoji || String(bot?.name || "B").slice(0, 1).toUpperCase();
return badge;
}
const rpcHost = (ctx, hostId, req, opts) => {
try {
return Promise.resolve(hostId && ctx.rpcForHost ? ctx.rpcForHost(hostId, req, opts) : ctx.rpc(req, opts));
} catch (e) {
return Promise.reject(e);
}
};
const refreshHost = (ctx, hostId) => {
try {
return Promise.resolve(hostId && ctx.refreshHost ? ctx.refreshHost(hostId) : ctx.refresh?.());
} catch (e) {
return Promise.reject(e);
}
};
const isActivelySnoozed = (item, now = Date.now()) => Number(item?.snoozed_until_ms || 0) > now;
async function fetchBotItemsWithStatus(ctx, hostId, req, noStatusHosts) {
const hKey = hostId ?? "local";
const nextReq = withWaitingCap(ctx, hostId, req);
if (nextReq.status && noStatusHosts?.has(hKey)) delete nextReq.status;
try {
return await rpcHost(ctx, hostId, nextReq);
} catch (err) {
if (nextReq.status && err?.definitive) {
noStatusHosts?.add(hKey);
const fallbackReq = { ...nextReq };
delete fallbackReq.status;
return await rpcHost(ctx, hostId, fallbackReq);
}
throw err;
}
}
async function fetchAttentionBotItems(ctx, hostId, noStatusHosts) {
const hKey = hostId ?? "local";
const needsRes = await fetchBotItemsWithStatus(
ctx,
hostId,
{ action: "bots.items", include_closed: false, status: "needs_you", limit: 100 },
noStatusHosts,
);
const baseItems = Array.isArray(needsRes?.items) ? needsRes.items : [];
if (noStatusHosts?.has(hKey)) return { items: baseItems };
const workRes = await fetchBotItemsWithStatus(
ctx,
hostId,
{ action: "bots.items", include_closed: false, status: "working", limit: 100 },
noStatusHosts,
).catch(() => null);
const seen = new Set(baseItems.map((x) => x?.uid).filter(Boolean));
const merged = [...baseItems];
for (const it of workRes?.items || []) {
if (it && it.status === "working" && (!it.uid || !seen.has(it.uid))) {
if (it.uid) seen.add(it.uid);
merged.push(it);
}
}
return { items: merged };
}
const openBotDetail = (ctx, botId, hostId, tab) => {
const targetHostId = hostId || resolveHostConn(ctx, null)?.id || null;
if (ctx.state?.ui) {
ctx.state.ui.botPendingTab = tab || "chat";
ctx.state.ui.activeBotGroup = null;
}
if (targetHostId && ctx.activateHost) ctx.activateHost(targetHostId);
const route = targetHostId
? `/host/${encodeURIComponent(targetHostId)}/bots/${encodeURIComponent(botId)}`
: `/bots/${encodeURIComponent(botId)}`;
ctx.go(route, Boolean(ctx.route?.botId));
};
async function openBotTerminalSession(ctx, t, sessionId, hostId, takeoverOpts = null) {
const sid = Number(sessionId);
if (!Number.isSafeInteger(sid) || sid <= 0) throw Error(t("Could not open bot chat"));
if (hostId && ctx.activateHost) ctx.activateHost(hostId);
const targetBotId = takeoverOpts?.botId || takeoverOpts?.botSess?.bot_id || null;
const botSess = takeoverOpts?.botSess || null;
const cachedState = ctx.state?.chatCache?.get?.(sid)?.botChatState || null;
const snapSess = ctx.state?.sessions?.get?.(sid) || null;
const lc = normLifecycle(cachedState?.lifecycle || botSess?.lifecycle || snapSess?.lifecycle);
const em = normEngineMode(cachedState?.engine_mode || botSess?.engine_mode || snapSess?.engine_mode);
const needsTakeover = Boolean(
targetBotId &&
lc !== "pty_takeover" &&
lc !== "closed" &&
(lc === "at_rest" || em === "structured" || isAtRestBotSession(botSess, cachedState)),
);
const navigateToTerm = async () => {
const cur = ctx.state.sessions?.get?.(sid);
if (!cur || cur._synthetic) {
if (cur?._synthetic) ctx.state.sessions?.delete?.(sid);
try {
await refreshHost(ctx, hostId);
} catch {}
}
if (ctx.signal.aborted) return;
const rawSess = ctx.state.sessions?.get?.(sid);
const session = rawSess && !rawSess._synthetic ? rawSess : null;
const group =
(session && ctx.state.groups?.get?.(session.groupKey)) ||
(session ? { key: session.groupKey, sessions: [session] } : null);
if (group) {
const key = ctx.sessionKey?.(sid);
if (key) {
ctx.savePreferences?.({
sessionViewModes: { ...ctx.state.preferences?.sessionViewModes, [key]: "term" },
});
}
ctx.go(ctx.groupRoute(group, sid));
} else {
ctx.go("/projects");
}
};
const finalizeTakeover = async (res) => {
if (botSess) {
botSess.lifecycle = "pty_takeover";
botSess.engine_mode = "pty";
botSess.live = true;
if (Number(res?.pid) > 0) botSess.pid = Number(res.pid);
}
if (cachedState) {
cachedState.lifecycle = "pty_takeover";
cachedState.engine_mode = "pty";
}
if (ctx.state.sessions?.get?.(sid)?._synthetic) ctx.state.sessions.delete(sid);
try {
await refreshHost(ctx, hostId);
} catch {}
takeoverOpts?.onTakeover?.();
await navigateToTerm();
};
if (needsTakeover) {
let res;
try {
res = await rpcHost(ctx, hostId, {
action: "bots.chat.takeover_terminal",
bot_id: targetBotId,
session_id: sid,
force: false,
});
} catch (err) {
if (isUnsupportedStructuredAction(err)) {
await navigateToTerm();
return;
}
if (isTakeoverBusyError(err)) {
ctx.sheet?.(
t("Agent is still working"),
[
{
label: t("Interrupt and open terminal"),
danger: true,
action: async () => {
const forced = await rpcHost(ctx, hostId, {
action: "bots.chat.takeover_terminal",
bot_id: targetBotId,
session_id: sid,
force: true,
});
await finalizeTakeover(forced);
},
},
],
t("Interrupt the active turn and switch to terminal?"),
);
return;
}
throw err;
}
if (res?.busy === true) {
ctx.sheet?.(
t("Agent is still working"),
[
{
label: t("Interrupt and open terminal"),
danger: true,
action: async () => {
const forced = await rpcHost(ctx, hostId, {
action: "bots.chat.takeover_terminal",
bot_id: targetBotId,
session_id: sid,
force: true,
});
await finalizeTakeover(forced);
},
},
],
t("Interrupt the active turn and switch to terminal?"),
);
return;
}
await finalizeTakeover(res);
return;
}
await navigateToTerm();
}
function sortBotsForDisplay(bots, items, botSessions) {
const now = Date.now();
const liveWork = new Set();
for (const s of botSessions || []) {
if (s?.live && s.working) liveWork.add(`${s._hostId ?? ""}:${s.bot_id}`);
}
const needsSet = new Set();
for (const it of items || []) {
if (!it?.owner_bot_id || isActivelySnoozed(it, now)) continue;
const k = `${it._hostId ?? ""}:${it.owner_bot_id}`;
if (it.status === "needs_you") needsSet.add(k);
else if (it.status === "working") liveWork.add(k);
}
return bots.slice().sort((a, b) => {
const ak = `${a._hostId ?? ""}:${a.id}`;
const bk = `${b._hostId ?? ""}:${b.id}`;
const aNeeds = needsSet.has(ak) ? 0 : 1;
const bNeeds = needsSet.has(bk) ? 0 : 1;
if (aNeeds !== bNeeds) return aNeeds - bNeeds;
const aWork = liveWork.has(ak) ? 0 : 1;
const bWork = liveWork.has(bk) ? 0 : 1;
if (aWork !== bWork) return aWork - bWork;
return Number(!!a.paused) - Number(!!b.paused);
});
}
function createAccessSection(ctx, t) {
const { el, button } = ctx;
const section = el("section", undefined, "bots-section");
const head = el("div", undefined, "home-section-heading");
const titleEl = el("h2", t("Access & pairing"), "section-title");
const countEl = el("small", "", "muted");
head.append(titleEl, countEl);
const box = el("div", undefined, "inset-group bots-access-card");
const redeemForm = el("form", undefined, "bots-redeem-form");
const hostSelect = el("select");
hostSelect.setAttribute("aria-label", t("Desktop"));
const codeInput = el("input");
codeInput.type = "text";
codeInput.placeholder = t("Enter pairing code");
codeInput.setAttribute("aria-label", t("Enter pairing code"));
codeInput.dataset.autofocus = "false";
let curReady = () => false;
let curReload = async () => {};
let curHosts = [];
let selectedHostId = null;
const busyTokens = new Set();
hostSelect.addEventListener("change", () => {
selectedHostId = hostSelect.value || null;
});
const submitRedeem = guardedAction(
async () => {
if (!curReady()) return;
const code = codeInput.value.trim();
if (!code) throw Error(t("Enter pairing code"));
const targetId = curHosts.length > 1 ? selectedHostId : (curHosts[0]?.id ?? null);
await rpcHost(ctx, targetId, { action: "bots.access.redeem", code });
if (ctx.signal.aborted) return;
codeInput.value = "";
ctx.toast?.(t("Pairing code redeemed"));
await curReload();
},
() => [redeemBtn, codeInput],
() => !curReady(),
);
const redeemBtn = button(t("Redeem"), submitRedeem, "secondary small");
redeemForm.addEventListener("submit", (e) => {
e.preventDefault();
ctx.act(submitRedeem);
});
redeemForm.append(codeInput, redeemBtn);
section.append(head, box);
return {
update({ requests, bots, ready, reload, multiHost, targetHosts = [] }) {
curReady = ready;
curReload = reload;
curHosts = targetHosts;
const pending = requests.filter((r) => r.status === "pending");
countEl.hidden = !pending.length;
countEl.textContent = pending.length ? String(pending.length) : "";
const boxNodes = [];
for (const req of pending) {
const row = el("div", undefined, "bots-row");
const copy = el("div", undefined, "bots-row-main");
const meta = [formatSource(req.source, t), botDisplayName(bots, req.bot_id, req._hostId), multiHost && req._hostName ? req._hostName : null]
.filter(Boolean)
.join(" · ");
copy.append(
el("strong", req.sender_name || req.sender_id || t("Sender")),
el("small", meta, "muted"),
);
const actions = el("div", undefined, "bots-row-actions");
const tokKey = `${req._hostId || "local"}:${req.token}`;
const allow = button(t("Approve"), () => decide(true), "primary small");
const deny = button(t("Deny"), () => decide(false), "ghost small");
const decide = async (approve) => {
if (busyTokens.has(tokKey) || !ready()) return;
busyTokens.add(tokKey);
allow.disabled = deny.disabled = true;
try {
await rpcHost(ctx, req._hostId, { action: "bots.access.decide", token: req.token, approve });
const accessBucket = botsCacheBucket(ctx, req._hostId);
if (accessBucket.hub && Array.isArray(accessBucket.hub.requests)) {
accessBucket.hub.requests = accessBucket.hub.requests.filter((r) => r.token !== req.token);
accessBucket.hub.etag = null;
saveBotsSeed(accessBucket);
}
invalidateBotsCache(ctx, req._hostId, req.bot_id);
ctx.toast?.(approve ? t("Access approved") : t("Access declined"));
await refreshHost(ctx, req._hostId).catch(() => {});
ctx.syncTabBar?.();
await reload();
} finally {
busyTokens.delete(tokKey);
allow.disabled = deny.disabled = !ready();
}
};
allow.disabled = deny.disabled = !ready() || busyTokens.has(tokKey);
actions.append(allow, deny);
row.append(copy, actions);
boxNodes.push(row);
}
if (targetHosts.length > 1) {
if (!targetHosts.some((h) => (h.id ?? null) === selectedHostId)) {
selectedHostId = targetHosts[0]?.id ?? null;
}
const sig = targetHosts.map((h) => `${h.id ?? ""}:${h.name || ""}`).join("\0");
if (hostSelect.dataset.hostSig !== sig) {
hostSelect.dataset.hostSig = sig;
hostSelect.replaceChildren();
for (const h of targetHosts) {
const opt = el("option", h.name || t("Desktop"));
opt.value = h.id ?? "";
hostSelect.append(opt);
}
}
if (hostSelect.value !== (selectedHostId ?? "")) hostSelect.value = selectedHostId ?? "";
sync(redeemForm, [hostSelect, codeInput, redeemBtn]);
} else {
selectedHostId = targetHosts[0]?.id ?? null;
sync(redeemForm, [codeInput, redeemBtn]);
}
const off = !ready() || submitRedeem.isBusy();
hostSelect.disabled = codeInput.disabled = redeemBtn.disabled = off;
boxNodes.push(redeemForm);
sync(box, boxNodes);
return section;
},
};
}
const multiPicks = new Map();
function pruneMultiPicks(liveNeedsPrefixes, hostId) {
if (hostId !== undefined && hostId !== null) {
const prefix = `${hostId || "local"}:`;
for (const k of multiPicks.keys()) {
if (k.startsWith(prefix)) multiPicks.delete(k);
}
return;
}
if (liveNeedsPrefixes instanceof Set) {
for (const k of multiPicks.keys()) {
const parts = k.split(":");
const itemPrefix = parts.length >= 2 ? `${parts[0]}:${parts[1]}:` : "";
if (itemPrefix && !liveNeedsPrefixes.has(itemPrefix)) multiPicks.delete(k);
}
}
while (multiPicks.size > 128) {
const oldest = multiPicks.keys().next().value;
if (oldest === undefined) break;
multiPicks.delete(oldest);
}
}
function avatarSig(bot, avInfo) {
const b64 = avInfo?.data_base64 || "";
return `${bot?.avatar || ""}\0${bot?.avatar_color || ""}\0${avInfo?.mime || ""}\0${avInfo?.stamp || ""}\0${b64.length}\0${b64.slice(0, 24)}\0${bot?.emoji || ""}\0${String(bot?.name || "B").slice(0, 1).toUpperCase()}`;
}
function bodySig(text) {
const s = String(text || "");
if (s.length <= 96) return s;
let h = 2166136261;
const step = Math.max(1, (s.length / 64) | 0);
for (let i = 0; i < s.length; i += step) {
h ^= s.charCodeAt(i);
h = Math.imul(h, 16777619);
}
return `${s.length}:${h >>> 0}:${s.slice(0, 24)}:${s.slice(-24)}`;
}
function formatGroupMsgBody(raw, t) {
const s = String(raw || "");
if (!s.includes("[dispatch failed:")) return s;
return s.replace(/\[dispatch failed:\s*([^\]]+)\]/gi, (_m, detail) => {
const trimmed = String(detail || "").trim();
const cm = /^Couldn['’]t start (.+?) chat(?::\s*([\s\S]+))?$/i.exec(trimmed);
let localized;
if (cm) {
const agent = cm[1].trim();
const reason = cm[2] ? safeMsg(cm[2].trim(), t) : "";
localized = reason ? t("Couldn’t start {0} chat: {1}", agent, reason) : t("Couldn’t start {0} chat.", agent);
} else {
localized = safeMsg(trimmed, t);
}
return `[${t("Dispatch failed")}: ${localized}]`;
});
}
const ITEM_STATUS_RANK = { needs_you: 0, working: 1, waiting: 2, planned: 3, done: 4, canceled: 5 };
function buildFreeTextAnswerPayload(item, rawText) {
const w = waitingQuestion(item);
if (w && w.decisions.length > 1 && w.openIndices.length > 0) {
const openEndedIdx = w.openIndices.find(
(i) => !Array.isArray(w.decisions[i]?.options) || w.decisions[i].options.length === 0,
);
const targetIdx = openEndedIdx !== undefined ? openEndedIdx : w.openIndices[0];
const targetDec = w.decisions[targetIdx];
return {
decision_id: `${w.event.id}:${targetIdx}`,
answer_text: targetDec ? `${questionLine(targetDec.question)} → ${rawText}` : rawText,
};
}
return { answer_text: rawText };
}
function buildDecisionNodes(ctx, t, opts) {
const { el, button } = ctx;
const { item, disabled, ready, onSubmitAnswer, onRerender, titled, picked: sent } = opts;
const optLabel = (b, text, answer) => {
if (sent === answer) b.classList.add("is-picked");
b.append(el("span", `${sent === answer ? "✓ " : ""}${text}`));
};
const waiting = waitingQuestion(item);
if (!waiting) {
if (item?.status !== "needs_you") return [];
const lc = latestBotContext(item);
const fbSource = lc && !isOwnerActor(lc.event?.actor) ? lc.text : item.description || "";
const fallbackChoices = detectFallbackChoices(fbSource);
if (!fallbackChoices || fallbackChoices.length < 2) return [];
const group = el("div", undefined, "bot-decision-box bot-fallback-choices");
const btns = el("div", undefined, "bot-decision-options");
fallbackChoices.forEach((ch) => {
const b = button(
"",
async () => {
if (disabled || !ready()) return;
b.disabled = true;
b.setAttribute("aria-busy", "true");
try { await onSubmitAnswer({ answer_text: ch.label }); }
finally { if (!disabled) { b.disabled = false; b.setAttribute("aria-busy", "false"); } }
},
`${ch.recommended ? "primary is-rec" : "secondary"} small bot-opt-btn`,
);
b.setAttribute("aria-label", ch.label);
optLabel(b, ch.label, ch.label);
if (ch.recommended) b.append(el("span", t("Recommended"), "bot-rec-badge"));
b.disabled = disabled;
btns.append(b);
});
group.append(btns);
return [group];
}
const { event, decisions, answered } = waiting;
const multiQ = decisions.length > 1;
const nodes = [];
decisions.forEach((d, dIdx) => {
const group = el("div", undefined, "bot-decision-box");
if (answered[dIdx]) {
group.append(el("p", `${questionLine(d.question)} → ${answered[dIdx]}`, "bot-decision-answered"));
nodes.push(group);
return;
}
const qHead = el("div", undefined, "bot-item-head");
if (!titled || dIdx !== waiting.openIndices[0]) qHead.append(el("p", d.question, "bot-decision-q"));
if (d.multi) qHead.append(el("span", t("Multi-select"), "bot-status-pill"));
group.append(qHead);
const optsList = Array.isArray(d.options) ? d.options : [];
const pickKey = `${item._hostId || "local"}:${item.uid}:${event.id}:${dIdx}`;
if (!optsList.length) {
const openDraftKey = `bot-dec:${pickKey}`;
const openForm = el("form", undefined, "bot-decision-open-form");
const openInput = el("input");
openInput.type = "text";
openInput.dataset.autofocus = "false";
openInput.placeholder = t("Type your answer…");
openInput.setAttribute("aria-label", d.question || t("Send answer"));
openInput.value = ctx.state.drafts?.get?.(openDraftKey) || "";
openInput.disabled = disabled;
openInput.addEventListener("input", () => setBotDraft(ctx, openDraftKey, openInput.value));
const sendOpen = async () => {
if (disabled || !ready()) return;
const val = openInput.value.trim();
if (!val) throw Error(t("Comment cannot be empty"));
await onSubmitAnswer({
decision_id: `${event.id}:${dIdx}`,
answer_text: multiQ ? `${questionLine(d.question)} → ${val}` : val,
});
openInput.value = "";
deleteBotDraft(ctx, openDraftKey);
};
openForm.addEventListener("submit", (ev) => {
ev.preventDefault();
if (ev.isComposing) return;
ctx.act(sendOpen);
});
const openBtn = button(t("Send"), sendOpen, "primary small");
openBtn.disabled = disabled;
openForm.append(openInput, openBtn);
group.append(openForm);
nodes.push(group);
return;
}
const btns = el("div", undefined, "bot-decision-options");
if (d.multi) {
let picked = multiPicks.get(pickKey);
if (!picked) {
picked = new Set();
multiPicks.set(pickKey, picked);
}
optsList.forEach((opt, idx) => {
const isRec = d.recommended === idx;
const isChecked = picked.has(idx);
const b = button(
"",
() => {
if (disabled || !ready()) return;
if (picked.has(idx)) picked.delete(idx);
else picked.add(idx);
onRerender();
},
`secondary small bot-opt-btn is-multi${isChecked ? " active" : ""}`,
);
b.setAttribute("aria-label", opt);
b.setAttribute("aria-pressed", String(isChecked));
b.append(el("span", `${isChecked ? "✓ " : ""}${opt}`));
if (isRec) b.append(el("span", t("Recommended"), "bot-rec-badge"));
b.disabled = disabled;
btns.append(b);
});
group.append(btns);
const submitLbl = t("Submit ({0})", picked.size);
const submitBtn = button(
submitLbl,
async () => {
if (disabled || !ready()) return;
if (!picked.size) {
ctx.toast?.(t("Select at least one option"));
return;
}
const chosen = [...picked].sort((a, b) => a - b).map((i) => optsList[i]).filter(Boolean);
const joined = chosen.join(", ");
await onSubmitAnswer({
decision_id: `${event.id}:${dIdx}`,
answer_text: multiQ ? `${questionLine(d.question)} → ${joined}` : joined,
});
multiPicks.delete(pickKey);
},
"primary small",
);
submitBtn.disabled = disabled || picked.size === 0;
group.append(submitBtn);
} else {
optsList.forEach((opt, idx) => {
const isRec = d.recommended === idx;
const answer = multiQ ? `${questionLine(d.question)} → ${opt}` : opt;
const b = button(
"",
async () => {
if (disabled || !ready()) return;
b.disabled = true;
b.setAttribute("aria-busy", "true");
try {
await onSubmitAnswer({
option_index: idx,
decision_id: `${event.id}:${dIdx}`,
answer_text: answer,
});
} finally {
if (!disabled) { b.disabled = false; b.setAttribute("aria-busy", "false"); }
}
},
`${isRec ? "primary is-rec" : "secondary"} small bot-opt-btn`,
);
b.setAttribute("aria-label", opt);
optLabel(b, opt, answer);
if (isRec) b.append(el("span", t("Recommended"), "bot-rec-badge"));
b.disabled = disabled;
btns.append(b);
});
group.append(btns);
}
nodes.push(group);
});
if (multiQ) {
const answeredCount = answered.filter(Boolean).length;
const openCount = decisions.length - answeredCount;
if (answeredCount > 0 && openCount > 0) {
const bar = el("div", undefined, "bot-decision-send-anyway");
bar.append(el("small", t("{0} of {1} answered", answeredCount, decisions.length), "muted"));
const sendAnywayBtn = button(
t("Send anyway"),
async () => {
if (disabled || !ready()) return;
const answeredLines = decisions
.map((dec, i) => (answered[i] ? `${questionLine(dec.question)} → ${answered[i]}` : null))
.filter(Boolean)
.join("\n");
if (!answeredLines) return;
await onSubmitAnswer({
answer_text: answeredLines,
skip_remaining: true,
});
},
"secondary small bot-send-anyway-btn",
);
sendAnywayBtn.disabled = disabled;
bar.append(sendAnywayBtn);
nodes.push(bar);
}
}
return nodes;
}
function cleanLegacyWorkerContext(raw, t) {
const text = String(raw || "").trim();
if (!text) return "";
const m = /^Worker\s+'[^']+'\s+(finished|failed):\s*(.+)$/is.exec(text);
if (!m) return text;
const body = m[2].trim();
if (!body) return text;
return m[1].toLowerCase() === "failed" ? `${t("failed")}: ${body}` : body;
}
function cleanLegacyWorkerTitle(raw) {
const text = String(raw || "").trim();
if (!text) return "";
if (!/(?:^|\s)(?:worktree|cwd|repo)\s+[~./\\]|(?:^|\s)\/(?:Users|Volumes|private|var)\//i.test(text)) {
return text;
}
let out = text.replace(/^[a-z0-9][a-z0-9_-]{2,}:\s*/i, "");
out = out
.replace(/(?:^|\s)(?:worktree|cwd|repo|repository|dir|path)\s+[^\s]+/gi, " ")
.replace(/(?:^|\s)(?:\/|~\/|\.\.?\/|[A-Za-z]:\\)[^\s]+/g, " ")
.replace(/\s+/g, " ")
.replace(/[\s.:,;…-]+$/g, "")
.trim();
return out || text;
}
// Groups for the list headings and filter chips.
const ITEM_GROUPS = [
["needs_you", "Needs you", ["needs_you"]],
["working", "In progress", ["working"]],
["waiting", "Waiting", ["waiting", "planned"]],
["done", "Done", ["done", "canceled"]],
];
const itemGroup = (status) => (ITEM_GROUPS.find((g) => g[2].includes(status)) || ITEM_GROUPS[2])[0];
const isClosedItem = (it) => it?.status === "done" || it?.status === "canceled";
const itemWorkerIds = (item) =>
(item?.links || [])
.map((l) => String(l?.dispatch || "").replace(/^dispatch:/, ""))
.filter((id) => id && !id.startsWith("group:"));
// The latest linked worker from the phone's own snapshot, so list rows need no request.
const itemWorker = (ctx, item) => {
const id = itemWorkerIds(item).pop();
const d = id && (ctx.state?.snapshot?.orchestration?.dispatches || []).find((x) => String(x.id) === id);
return d ? { ...d, live: d.status === "active" ? ctx.state.sessions?.get?.(Number(d.session_id)) || null : null } : null;
};
const workerStep = (ctx, t, item, room = null) => {
const w = itemWorker(ctx, item);
const state = String(w?.live?.state || room?.live_status || "").toLowerCase();
const title = M.cleanTitle?.(w?.live?.title) || room?.live_status_title || "";
return [
state === "waiting" ? t("Waiting for you") : state === "blocked" ? t("Blocked") : "",
title === w?.worker_name ? "" : title,
].filter(Boolean).join(" · ");
};
const workerStateLabel = (state, t) =>
state === "active" ? t("Working") : state === "failed" ? t("failed") : state === "stopped" || state === "abandoned" ? t("Stopped") : t("Done");
const itemSummary = (ctx, t, item) => {
if (item.status === "needs_you") {
const w = waitingQuestion(item);
if (w) return questionLine(w.decisions[w.openIndices[0]]?.question);
}
if (item.status === "waiting" && item.waiting_reason) return String(item.waiting_reason).trim();
if (isClosedItem(item) && item.close_note) return questionLine(item.close_note);
const step = item.status === "working" ? workerStep(ctx, t, item) : "";
if (step) return step;
// Newest report or bot message. The snapshot knows when a worker ended, its event only when that was logged.
const w = itemWorker(ctx, item);
const said = [];
const say = (at, text, state) => {
const line = [/failed|stopped/.test(state) && workerStateLabel(state, t), questionLine(text)].filter(Boolean).join(" · ");
if (line) said.push([Number(at || 0), line]);
};
for (const ev of item.events || []) {
const report = workerReport(ev);
if (report) report.id === w?.id || say(ev.created_at_ms, report.text, report.state);
else if (ev?.kind === "commented" && !isOwnerActor(ev.actor)) say(ev.created_at_ms, cleanLegacyWorkerContext(ev.text, t));
}
if (w && w.status !== "active") say(w.ended_at_ms, w.summary, w.status);
return said.sort((a, b) => a[0] - b[0]).pop()?.[1] || questionLine(item.description);
};
// `onReply` fires after a left swipe past 48px.
function bindSwipeReply(card, onReply) {
let sx = null, sy = 0, dx = 0, lk = false;
const cancel = () => {
if (sx === null) return;
sx = null; dx = 0; lk = false;
if (card.style) card.style.transform = "";
card.classList?.remove?.("swiping");
};
const opt = { passive: true };
card.addEventListener("touchstart", (e) => {
const p = e.touches?.[0];
if (p && e.touches.length === 1) { sx = p.clientX; sy = p.clientY; dx = 0; lk = false; }
else cancel();
}, opt);
card.addEventListener("touchmove", (e) => {
const p = e.touches?.[0];
if (sx === null || !p || e.touches.length !== 1) return;
const d = p.clientX - sx, dy = p.clientY - sy;
if (!lk) {
if ((Math.abs(dy) > 10 && Math.abs(dy) > Math.abs(d)) || d > 12) { sx = null; return; }
if (!(d < -10 && Math.abs(d) > Math.abs(dy) * 1.4)) return;
lk = true;
}
dx = Math.max(-72, Math.min(0, d));
if (card.style) card.style.transform = `translateX(${Math.round(dx)}px)`;
card.classList?.toggle?.("swiping", dx < -20);
}, opt);
card.addEventListener("touchend", () => {
const hit = sx !== null && lk && dx <= -48;
cancel();
if (hit) onReply();
}, opt);
card.addEventListener("touchcancel", cancel, opt);
}
const busySuggestions = new Set();
function renderSuggestionsSection(ctx, t, suggestions, bots, ready, reload, showBot, multiHost, headerAction, onOpenSession) {
const { el, button } = ctx;
if (!suggestions.length && !headerAction) return null;
const sec = el("section", undefined, "bots-section");
const head = el("div", undefined, "home-section-heading");
head.append(el("h2", t("Suggestions"), "section-title"));
if (suggestions.length) head.append(el("small", String(suggestions.length), "muted"));
if (headerAction) head.append(headerAction);
const group = el("div", undefined, "inset-group");
if (!suggestions.length) {
group.append(el("p", t("No suggestions yet."), "empty"));
}
const localizeSugTitle = (raw) => {
const s = String(raw || "");
const m = s.match(/^Personalize (.+)'s SOUL\.md$/);
if (m) return t("Personalize {0}'s SOUL.md", m[1]);
return t(s);
};
for (const s of suggestions) {
const row = el("div", undefined, "bots-row");
const main = el("div", undefined, "bots-row-main");
const whyText = s.why ? t(s.why) : "";
const askText = s.ask ? t(s.ask) : "";
main.append(
el("strong", localizeSugTitle(s.title)),
el("small", [showBot ? botDisplayName(bots, s.bot_id, s._hostId) : null, multiHost && s._hostName ? s._hostName : null, whyText].filter(Boolean).join(" · "), "muted"),
);
if (askText) main.append(el("small", askText, "muted"));
const actions = el("div", undefined, "bots-row-actions");
const sugKey = `${s._hostId || "local"}:${s.bot_id}:${s.id}`;
const setSugBusy = (v) => {
if (v) busySuggestions.add(sugKey);
else busySuggestions.delete(sugKey);
startBtn.disabled = dismissBtn.disabled = v || !ready();
};
const startBtn = button(
t("Start"),
async () => {
if (busySuggestions.has(sugKey) || !ready()) return;
setSugBusy(true);
try {
const res = await rpcHost(ctx, s._hostId, {
action: "bots.suggestions.start",
bot_id: s.bot_id,
suggestion_id: s.id,
});
if (ctx.signal.aborted) return;
if (Number.isSafeInteger(Number(res?.session_id)) && Number(res.session_id) > 0) {
const sid = Number(res.session_id);
const targetHostId = s._hostId || resolveHostConn(ctx, null)?.id || null;
const bucket = botsCacheBucket(ctx, targetHostId);
bucket.activeSessions.set(s.bot_id, sid);
saveBotsSeed(bucket);
if (s._hostId && ctx.activateHost) ctx.activateHost(s._hostId);
ctx.closeSheet?.();
await refreshHost(ctx, s._hostId).catch(() => {});
if (ctx.route?.botId === s.bot_id && typeof onOpenSession === "function") {
onOpenSession(sid);
return;
}
openBotDetail(ctx, s.bot_id, s._hostId, "chat");
return;
}
ctx.toast?.(t("Suggestion started"));
await reload();
} finally {
setSugBusy(false);
}
},
"primary small",
);
const dismissBtn = button(
t("Dismiss"),
async () => {
if (busySuggestions.has(sugKey) || !ready()) return;
setSugBusy(true);
try {
await rpcHost(ctx, s._hostId, {
action: "bots.suggestions.dismiss",
bot_id: s.bot_id,
suggestion_id: s.id,
});
await reload();
} finally {
setSugBusy(false);
}
},
"ghost small",
);
startBtn.disabled = dismissBtn.disabled = !ready() || busySuggestions.has(sugKey);
actions.append(startBtn, dismissBtn);
row.append(main, actions);
group.append(row);
}
sec.append(head, group);
return sec;
}
function openCreateBotSheet(ctx, t, reload, targetHosts = [], opts = {}) {
const { el, button } = ctx;
let pickedHostId = targetHosts[0]?.id || null;
const agentsFor = (hid) => (targetHosts.find((h) => h.id === hid)?.snapshot?.agents || ctx.state.snapshot?.agents || []);
const reposFor = (hid) => (targetHosts.find((h) => h.id === hid)?.snapshot?.repositories || ctx.state.snapshot?.repositories || []).filter((r) => r && !r.removed && r.path);
ctx.sheet(t("New Bot"), [], t("Create an autonomous bot with its own workspace and soul."), (body, sheetSignal) => {
const hostSelect = el("select");
hostSelect.setAttribute("aria-label", t("Desktop"));
const agentSelect = el("select");
agentSelect.setAttribute("aria-label", t("Agent"));
const projectSelect = el("select");
projectSelect.setAttribute("aria-label", t("Linked project"));
const fillProjects = (hid) => {
const repos = reposFor(hid);
const prev = projectSelect.value;
projectSelect.replaceChildren();
const noneOpt = el("option", t("None (own folder)"));
noneOpt.value = "";
projectSelect.append(noneOpt);
const seen = new Set([""]);
for (const r of repos) {
if (!r.path || seen.has(r.path)) continue;
seen.add(r.path);
const opt = el("option", r.label || r.path.split(/[\\/]/).filter(Boolean).pop() || r.path);
opt.value = r.path;
projectSelect.append(opt);
}
projectSelect.value = seen.has(prev) ? prev : "";
};
const fillAgents = (hid) => {
const rawAgents = agentsFor(hid);
const agentChoices = rawAgents.length
? rawAgents
: [
{ id: "claude", name: "Claude Code" },
{ id: "codex", name: "Codex" },
{ id: "agy", name: "Antigravity" },
];
const prev = agentSelect.value;
agentSelect.replaceChildren();
for (const a of agentChoices) {
const baseLabel = a.name || a.id;
const opt = el("option", a.installed === false ? `${baseLabel} (${t("Not installed")})` : baseLabel);
opt.value = a.id;
agentSelect.append(opt);
}
const defaultChoice = agentChoices.find((a) => a.installed !== false) || agentChoices[0];
agentSelect.value = agentChoices.some((a) => a.id === prev) ? prev : defaultChoice.id;
};
fillAgents(pickedHostId);
fillProjects(pickedHostId);
if (targetHosts.length > 1) {
for (const h of targetHosts) {
const opt = el("option", h.name);
opt.value = h.id;
hostSelect.append(opt);
}
hostSelect.value = pickedHostId;
hostSelect.addEventListener("change", () => {
pickedHostId = hostSelect.value || null;
fillAgents(pickedHostId);
fillProjects(pickedHostId);
});
}
const nameInput = el("input");
nameInput.type = "text";
nameInput.placeholder = t("Bot name");
nameInput.setAttribute("aria-label", t("Bot name"));
if (opts.prefill?.name) nameInput.value = String(opts.prefill.name);
const tplSelect = el("select");
tplSelect.setAttribute("aria-label", t("Template"));
const blankOpt = el("option", t("Blank bot"));
blankOpt.value = "";
tplSelect.append(blankOpt);
tplSelect.value = "";
const descInput = el("input");
descInput.type = "text";
descInput.placeholder = t("Description (optional)");
descInput.setAttribute("aria-label", t("Description"));
if (opts.prefill?.description) descInput.value = String(opts.prefill.description);
const emojiInput = el("input");
emojiInput.type = "text";
emojiInput.placeholder = t("Emoji (optional)");
emojiInput.setAttribute("aria-label", t("Emoji"));
const modelSelect = el("select");
modelSelect.setAttribute("aria-label", t("Model"));
const effortLabel = el("label", t("Effort"), "sheet-field-label");
const effortSelect = el("select");
effortSelect.setAttribute("aria-label", t("Effort"));
let createModelItems = [];
const ensureCreateModelOption = (val, label) => {
if (!val) return;
if (![...(modelSelect.children || [])].some((o) => o.value === val)) {
const opt = el("option", label || formatBotModelSlug(val));
opt.value = val;
modelSelect.append(opt);
}
};
const fillCreateEfforts = (aid, selected = "", modelVal = "", listItems = createModelItems) => {
const canon = canonicalBotAgent(aid);
const allowed = allowedEffortsForAgent(canon);
effortSelect.replaceChildren();
if (!allowed) {
effortLabel.hidden = effortSelect.hidden = effortSelect.disabled = true;
effortSelect.value = "";
return;
}
effortLabel.hidden = effortSelect.hidden = effortSelect.disabled = false;
const lvls = (canon === "agy" && agyFamilyEfforts(modelVal, listItems)) || allowed;
for (const lvl of lvls) {
const opt = el("option", t(BOT_EFFORT_LABEL[lvl] || lvl));
opt.value = lvl;
effortSelect.append(opt);
}
effortSelect.value = lvls.includes(selected) ? selected : "";
};
let createModelSeq = 0;
const fillCreateModels = (hid, aid) => {
const seq = ++createModelSeq;
const canon = canonicalBotAgent(aid);
createModelItems = [];
modelSelect.replaceChildren();
const defOpt = el("option", t("Default"));
defOpt.value = "";
modelSelect.append(defOpt);
fillCreateEfforts(canon, "", "", []);
rpcHost(ctx, hid, { action: "bots.models", agent_id: canon })
.then((res) => {
if (ctx.signal.aborted || sheetSignal?.aborted || seq !== createModelSeq) return;
createModelItems = Array.isArray(res?.models) ? res.models : [];
const seenIds = new Set([""]);
for (const m of createModelItems) {
if (!m?.id || seenIds.has(m.id)) continue;
seenIds.add(m.id);
const opt = el("option", m.label || m.id);
opt.value = m.id;
modelSelect.append(opt);
}
if (canon === "agy" && modelSelect.value) {
const parsed = stripAgyEffortSuffix(modelSelect.value);
fillCreateEfforts(canon, effortSelect.value || parsed.effort || "", modelSelect.value, createModelItems);
}
})
.catch(() => {});
};
fillCreateModels(pickedHostId, agentSelect.value || "claude");
agentSelect.addEventListener("change", () => fillCreateModels(pickedHostId, agentSelect.value || "claude"));
modelSelect.addEventListener("change", () => {
if (canonicalBotAgent(agentSelect.value || "claude") === "agy") {
const parsed = stripAgyEffortSuffix(modelSelect.value || "");
fillCreateEfforts("agy", parsed.effort || "", modelSelect.value || "", createModelItems);
}
});
effortSelect.addEventListener("change", () => {
if (canonicalBotAgent(agentSelect.value || "claude") === "agy") {
const nextEff = effortSelect.value || "";
const curVal = modelSelect.value || "";
if (curVal) {
const baseFamily = stripAgyEffortSuffix(curVal).family;
if (!nextEff) {
ensureCreateModelOption(baseFamily, formatBotModelSlug(baseFamily));
modelSelect.value = baseFamily;
} else if (createModelItems.length) {
const matched = resolveBotModelChoiceId("agy", baseFamily, nextEff, createModelItems);
if (matched && createModelItems.some((m) => m?.id === matched)) {
modelSelect.value = matched;
} else {
ensureCreateModelOption(baseFamily, formatBotModelSlug(baseFamily));
modelSelect.value = baseFamily;
}
}
}
}
});
let pickedColor = "";
let canOrchestrate = false;
const orchWrap = el("label", undefined, "bots-row bot-orch-toggle-row");
const orchMain = el("div", undefined, "bots-row-main");
orchMain.append(
el("strong", t("Orchestrator bot")),
el("small", t("Allow delegating tasks to other bots and reading their chats."), "muted"),
);
const orchChk = el("input", undefined, "ios-switch");
orchChk.type = "checkbox";
orchChk.checked = false;
orchChk.setAttribute("aria-label", t("Orchestrator bot"));
orchChk.addEventListener("change", () => {
canOrchestrate = Boolean(orchChk.checked);
});
orchWrap.append(orchMain, orchChk);
const colorSwatches = ["", "#2563eb", "#7c3aed", "#059669", "#d97706", "#dc2626", "#db2777"];
const colorRow = el("div", undefined, "bot-decision-options bot-color-swatches");
const syncColorSwatches = () => {
colorRow.replaceChildren();
for (const hex of colorSwatches) {
const label = hex ? hex : t("Default");
const chip = button(hex ? "" : t("Default"), () => {
pickedColor = hex;
syncColorSwatches();
}, pickedColor === hex ? "filter-chip active bot-color-chip" : "filter-chip bot-color-chip");
chip.setAttribute("aria-label", `${t("Avatar color")}: ${label}`);
chip.setAttribute("aria-pressed", String(pickedColor === hex));
if (hex) {
const dot = el("span", "", "bot-color-dot");
dot.style.backgroundColor = hex;
chip.append(dot);
}
colorRow.append(chip);
}
};
syncColorSwatches();
let templates = [];
let tplSeq = 0;
const loadTemplates = (hid) => {
const seq = ++tplSeq;
templates = [];
tplSelect.replaceChildren(blankOpt);
tplSelect.value = "";
rpcHost(ctx, hid, { action: "bots.templates" })
.then((res) => {
if (ctx.signal.aborted || sheetSignal?.aborted || seq !== tplSeq) return;
templates = res?.templates || [];
for (const tpl of templates) {
const opt = el("option", t(tpl.name));
opt.value = tpl.id;
tplSelect.append(opt);
}
})
.catch(() => {});
};
if (targetHosts.length > 1) {
hostSelect.addEventListener("change", () => {
loadTemplates(pickedHostId);
fillCreateModels(pickedHostId, agentSelect.value || "claude");
});
}
loadTemplates(pickedHostId);
tplSelect.addEventListener("change", () => {
const chosen = templates.find((x) => x.id === tplSelect.value);
if (!chosen) return;
if (!nameInput.value.trim()) nameInput.value = t(chosen.name);
if (!descInput.value.trim()) descInput.value = chosen.description || "";
});
const create = guardedAction(
async () => {
const name = nameInput.value.trim();
if (!name) throw Error(t("Bot name is required"));
const pickedAgent = agentSelect.value || "claude";
const pickedEffort = allowedEffortsForAgent(pickedAgent) ? effortSelect.value : "";
const createdRes = await rpcHost(ctx, pickedHostId, {
action: "bots.create",
name,
agent_id: pickedAgent,
description: descInput.value.trim(),
...(emojiInput.value.trim() ? { emoji: emojiInput.value.trim() } : {}),
...(pickedColor ? { avatar_color: pickedColor } : {}),
...(modelSelect.value ? { model: modelSelect.value } : {}),
...(pickedEffort ? { effort: pickedEffort } : {}),
...(tplSelect.value ? { template_id: tplSelect.value } : {}),
...(projectSelect.value ? { workspace: projectSelect.value } : {}),
...(canOrchestrate ? { can_orchestrate_bots: true } : {}),
});
if (typeof opts.onCreated === "function") {
await opts.onCreated(createdRes?.bot || null, pickedHostId);
}
if (!sheetSignal?.aborted) ctx.closeSheet?.();
ctx.toast?.(t("Bot created"));
try {
await refreshHost(ctx, pickedHostId);
} catch {}
await reload();
},
() => [createBtn],
);
const createBtn = button(t("Create Bot"), create, "primary");
const form = el("form", undefined, "bot-item-form");
form.addEventListener("submit", (e) => {
e.preventDefault();
ctx.act(create);
});
if (targetHosts.length > 1) {
form.append(el("label", t("Desktop"), "sheet-field-label"), hostSelect);
}
form.append(
el("label", t("Template"), "sheet-field-label"),
tplSelect,
el("label", t("Name"), "sheet-field-label"),
nameInput,
el("label", t("Agent"), "sheet-field-label"),
agentSelect,
el("label", t("Model"), "sheet-field-label"),
modelSelect,
effortLabel,
effortSelect,
el("label", t("Linked project"), "sheet-field-label"),
projectSelect,
el("label", t("Description"), "sheet-field-label"),
descInput,
el("label", t("Emoji"), "sheet-field-label"),
emojiInput,
el("label", t("Avatar color"), "sheet-field-label"),
colorRow,
orchWrap,
createBtn,
);
const quickRow = el("div", undefined, "bot-create-quick");
if (hasHostWithTwoOrMoreBots(opts.bots)) {
quickRow.append(
button(
t("New Group Chat"),
() => openCreateGroupSheet(ctx, t, opts.bots, reload, targetHosts),
"secondary small",
),
);
}
if (typeof opts.onNewFolder === "function") {
quickRow.append(button(t("New folder"), () => opts.onNewFolder(), "secondary small"));
}
if (quickRow.children.length) body.append(quickRow);
body.append(form);
});
}
function openCreateGroupSheet(ctx, t, bots, reload, targetHosts = []) {
const { el, button } = ctx;
const botsFor = (hid) => bots.filter((b) => (b._hostId ?? null) === (hid ?? null));
const hostIdsWithBots = new Set(bots.map((b) => b._hostId ?? null));
let pickedHostId =
targetHosts.find((h) => botsFor(h.id ?? null).length >= 2)?.id ??
targetHosts.find((h) => hostIdsWithBots.has(h.id ?? null))?.id ??
targetHosts[0]?.id ??
null;
const selected = new Set();
const resetSelection = () => {
selected.clear();
for (const b of botsFor(pickedHostId).slice(0, 2)) selected.add(b.id);
};
resetSelection();
ctx.sheet(t("New Group Chat"), [], t("Coordinate multiple bots in shared threads."), (body, sheetSignal) => {
const hostSelect = el("select");
hostSelect.setAttribute("aria-label", t("Desktop"));
const nameInput = el("input");
nameInput.type = "text";
nameInput.placeholder = t("Group name");
nameInput.setAttribute("aria-label", t("Group name"));
const descInput = el("input");
descInput.type = "text";
descInput.placeholder = t("Description (optional)");
descInput.setAttribute("aria-label", t("Description"));
const picks = el("div", undefined, "bot-decision-options");
const renderPicks = () => {
const hostBots = botsFor(pickedHostId);
picks.replaceChildren();
if (!hostBots.length) {
picks.append(el("p", t("No bots configured yet."), "muted"));
return;
}
for (const b of hostBots) {
const chip = button(b.name, () => {
if (selected.has(b.id)) selected.delete(b.id);
else selected.add(b.id);
chip.setAttribute("aria-pressed", String(selected.has(b.id)));
chip.className = selected.has(b.id) ? "filter-chip active" : "filter-chip";
}, selected.has(b.id) ? "filter-chip active" : "filter-chip");
chip.setAttribute("aria-pressed", String(selected.has(b.id)));
picks.append(chip);
}
};
if (targetHosts.length > 1) {
for (const h of targetHosts) {
const opt = el("option", h.name || t("Desktop"));
opt.value = h.id ?? "";
hostSelect.append(opt);
}
hostSelect.value = pickedHostId ?? "";
hostSelect.addEventListener("change", () => {
pickedHostId = hostSelect.value || null;
resetSelection();
renderPicks();
});
}
renderPicks();
const submit = guardedAction(
async () => {
const name = nameInput.value.trim();
if (!name) throw Error(t("Group name is required"));
if (!selected.size) throw Error(t("Select at least one bot"));
await rpcHost(ctx, pickedHostId, {
action: "bots.groups.create",
name,
bot_ids: [...selected],
description: descInput.value.trim(),
});
if (!sheetSignal?.aborted) ctx.closeSheet?.();
ctx.toast?.(t("Group created"));
await reload();
},
() => [createGroupBtn],
);
const createGroupBtn = button(t("Create Group"), submit, "primary");
const form = el("form", undefined, "bot-item-form");
form.addEventListener("submit", (e) => {
e.preventDefault();
ctx.act(submit);
});
if (targetHosts.length > 1) {
form.append(el("label", t("Desktop"), "sheet-field-label"), hostSelect);
}
form.append(
nameInput,
descInput,
el("label", t("Bots"), "sheet-field-label"),
picks,
createGroupBtn,
);
body.append(form);
});
}
M.screens.bots = (root, ctx) => {
const { el, button } = ctx;
const t = formatText(ctx);
const botId = ctx.route?.botId || null;
const allHosts = () => ctx.getConnections?.() || [];
const filteredHosts = () => (ctx.filteredConnections ? ctx.filteredConnections() : allHosts());
const botHosts = () => {
const f = filteredHosts();
if (!f.length) {
return ctx.state.connection?.phase === "ready" && !ctx.state.cached && !!ctx.state.snapshot?.capabilities?.bots
? [{ id: null, name: ctx.state.snapshot?.host?.display_name || "", active: true, connection: ctx.state.connection, snapshot: ctx.state.snapshot, cached: false }]
: [];
}
return f.filter((h) => h.connection?.phase === "ready" && !h.cached && h.snapshot?.capabilities?.bots);
};
const ready = () => botHosts().length > 0;
const multiHost = () => allHosts().length > 1;
if (botId) {
return mountBotDetail(root, ctx, t, botId, () => ctx.state.connection?.phase === "ready" && !ctx.state.cached);
}
const screen = el("section", undefined, "details bots screen");
const header = ctx.header("Bots", "/");
header.classList.add("title-header");
const filterPill = ctx.deviceFilterPill ? ctx.deviceFilterPill() : null;
const newBtn = button(t("New Bot"), () => openCreateBotSheet(ctx, t, () => load(true), botHosts(), { bots, onNewFolder: () => openFolderSheet(null) }), "icon-button new-bot-btn", "plus");
const refreshBtn = button(t("Refresh"), () => load(true), "icon-button refresh-button", "activity");
if (filterPill) header.append(filterPill);
header.append(newBtn, refreshBtn);
const list = el("div", undefined, "detail-list bots-list");
screen.append(header, list);
root.append(screen);
let bots = [];
const botsCursors = new Map();
const noStatusFilterHosts = new Set();
let items = [];
let requests = [];
let statuses = [];
let groups = [];
let folders = [];
let botSessions = [];
let activeGroupId = ctx.route?.groupId || ctx.state?.ui?.activeBotGroup?.id || null;
let activeGroupHost =
ctx.route?.groupHostId ??
ctx.state?.ui?.activeBotGroup?.hostId ??
(ctx.route?.groupId ? resolveHostConn(ctx, null)?.id ?? null : null);
let activeThreadId = null;
let groupView = null;
let groupFailure = null;
let loadingEarlierGroup = false;
const stoppingGroupMembers = new Set();
if (ctx.state?.ui?.activeBotGroup) {
ctx.state.ui.activeBotGroup = null;
}
const openGroupChat = (gid, hid) => {
const targetHost = hid ?? null;
if (ctx.state?.ui) ctx.state.ui.activeBotGroup = { id: gid, hostId: targetHost };
const path = targetHost
? `/host/${encodeURIComponent(targetHost)}/bots/group/${encodeURIComponent(gid)}`
: `/bots/group/${encodeURIComponent(gid)}`;
ctx.go(path);
if (typeof location !== "undefined" && typeof location.hash === "string") return;
return loadGroup(gid, null, targetHost);
};
const avatars = new Map();
// Persistent promoted group chat panel so background draw() preserves focus, draft, and reply mode.
const groupPanel = el("section", undefined, `bot-group-panel bot-group-promoted${ctx.route?.groupId ? " is-group-route" : ""}`);
const groupPromotedHead = el("div", undefined, "bot-group-promoted-head");
const groupBackBtn = button(
t("Back to bots"),
() => {
clearActiveGroup();
if (ctx.route?.groupId) {
if (ctx.backTo) ctx.backTo("/bots");
else ctx.go("/bots");
return;
}
draw();
},
"icon-button bot-group-back",
"back",
);
const groupPromotedTitleWrap = el("div", undefined, "bots-row-main");
const groupPromotedTitle = el("strong", t("Group chats"));
const groupPromotedMembers = el("small", "", "muted");
groupPromotedTitleWrap.append(groupPromotedTitle, groupPromotedMembers);
const openManageGroupSheet = () => {
const grp = groupView?.group;
if (!grp || !activeGroupId) return;
const gid = activeGroupId;
const hid = activeGroupHost;
const hostBots = bots.filter((b) => (b._hostId ?? null) === (hid ?? null));
const selected = new Set(grp.bot_ids || []);
ctx.sheet(t("Edit Group"), [], t("Update this group's name, description, or members."), (body, sheetSignal) => {
const nameInput = el("input");
nameInput.type = "text";
nameInput.value = grp.name || "";
nameInput.placeholder = t("Group name");
nameInput.setAttribute("aria-label", t("Group name"));
const descInput = el("input");
descInput.type = "text";
descInput.value = grp.description || "";
descInput.placeholder = t("Description (optional)");
descInput.setAttribute("aria-label", t("Description"));
const picks = el("div", undefined, "bot-decision-options");
const renderPicks = () => {
picks.replaceChildren();
for (const b of hostBots) {
const chip = button(b.name, () => {
if (selected.has(b.id)) selected.delete(b.id);
else selected.add(b.id);
chip.setAttribute("aria-pressed", String(selected.has(b.id)));
chip.className = selected.has(b.id) ? "filter-chip active" : "filter-chip";
}, selected.has(b.id) ? "filter-chip active" : "filter-chip");
chip.setAttribute("aria-pressed", String(selected.has(b.id)));
picks.append(chip);
}
};
renderPicks();
const save = guardedAction(
async () => {
const name = nameInput.value.trim();
if (!name) throw Error(t("Group name is required"));
if (!selected.size) throw Error(t("Select at least one bot"));
await rpcHost(ctx, hid, {
action: "bots.groups.update",
group_id: gid,
name,
description: descInput.value.trim(),
bot_ids: [...selected],
});
if (!sheetSignal?.aborted) ctx.closeSheet?.();
ctx.toast?.(t("Group updated"));
await load(true);
await loadGroup(gid, activeThreadId, hid);
},
() => [saveBtn, delBtn],
() => !ready(),
);
const remove = guardedAction(
async () => {
await rpcHost(ctx, hid, { action: "bots.groups.delete", group_id: gid });
if (!sheetSignal?.aborted) ctx.closeSheet?.();
ctx.toast?.(t("Group deleted"));
clearActiveGroup();
await load(true);
if (ctx.route?.groupId) {
if (ctx.backTo) ctx.backTo("/bots");
else ctx.go("/bots");
} else {
draw();
}
},
() => [saveBtn, delBtn],
() => !ready(),
);
const saveBtn = button(t("Save"), save, "primary");
const delBtn = button(t("Delete Group"), () => {
ctx.sheet(t("Delete Group"), [], t("Delete '{0}'?", grp.name || gid), (cBody, cSig) => {
const confirmDel = button(t("Delete Group"), async () => {
await remove();
if (!cSig?.aborted) ctx.closeSheet?.();
}, "primary danger");
confirmDel.disabled = !ready();
const cBox = el("div", undefined, "bot-item-form");
cBox.append(confirmDel);
cBody.append(cBox);
});
}, "secondary danger");
saveBtn.disabled = delBtn.disabled = !ready();
const form = el("form", undefined, "bot-item-form");
form.addEventListener("submit", (e) => {
e.preventDefault();
ctx.act(save);
});
form.append(
el("label", t("Group name"), "sheet-field-label"),
nameInput,
el("label", t("Description"), "sheet-field-label"),
descInput,
el("label", t("Bots"), "sheet-field-label"),
picks,
saveBtn,
delBtn,
);
body.append(form);
});
};
const groupManageBtn = button(t("Group settings"), openManageGroupSheet, "icon-button", "more");
groupManageBtn.setAttribute("aria-label", t("Group settings"));
groupPromotedHead.append(groupBackBtn, groupPromotedTitleWrap, groupManageBtn);
const groupTop = el("div", undefined, "bot-group-toolbar");
const threadBar = el("div", undefined, "bot-decision-options bot-group-threads");
const groupFeedWrap = el("div", undefined, "bot-group-feed-wrap");
const groupMsgBox = el("div", undefined, `bot-group-messages promoted${ctx.route?.groupId ? " is-group-route" : ""}`);
let groupJumpUnread = false;
const groupJumpBtn = button(
t("Jump to bottom"),
() => {
groupJumpUnread = false;
groupFollowPaused = false;
delete groupJumpBtn.dataset.unread;
groupJumpBtn.hidden = true;
setGroupMsgScrollTop(groupMsgBox.scrollHeight);
},
"icon-button chat-jump-bottom bot-group-jump-bottom",
"chevronDown",
);
groupJumpBtn.hidden = true;
groupFeedWrap.append(groupMsgBox, groupJumpBtn);
const groupMsgNodes = new Map();
let optimisticGroupMsg = null;
let lastGroupMsgTop = 0;
let groupUserTouching = false;
let groupFollowPaused = false;
let programmaticGroupScroll = false;
let programmaticGroupScrollTarget = null;
let programmaticGroupScrollUntil = 0;
let groupMsgTouchX = null, groupMsgTouchY = null, groupMsgTouchHistory = false, groupMsgWheelAt = -Infinity;
function isGroupNearBottom() {
return (groupMsgBox.scrollHeight || 0) - (groupMsgBox.scrollTop || 0) - (groupMsgBox.clientHeight || 0) <= 48;
}
function syncGroupJumpBtn() {
const scrollable = (groupMsgBox.scrollHeight || 0) > (groupMsgBox.clientHeight || 0) + 24;
const scrolledUp = scrollable && !isGroupNearBottom();
if (!scrolledUp) {
groupJumpUnread = false;
delete groupJumpBtn.dataset.unread;
} else if (groupJumpUnread) {
groupJumpBtn.dataset.unread = "true";
}
groupJumpBtn.hidden = !scrolledUp;
}
function setGroupMsgScrollTop(next) {
if (!Number.isFinite(next)) return;
const prev = groupMsgBox.scrollTop || 0;
programmaticGroupScroll = true;
try {
groupMsgBox.scrollTop = next;
const applied = groupMsgBox.scrollTop || 0;
lastGroupMsgTop = applied;
if (Math.abs(applied - prev) > 0.01) {
programmaticGroupScrollTarget = applied;
programmaticGroupScrollUntil = Date.now() + 120;
}
} finally {
programmaticGroupScroll = false;
}
syncGroupJumpBtn();
}
function groupEarlierThreshold() {
return Math.max(300, Math.round((groupMsgBox.clientHeight || 0) * 0.8));
}
function triggerGroupEarlier() {
if (!ready() || !activeGroupId || !groupView?.has_earlier || loadingEarlierGroup) return;
loadEarlierGroupMessages().catch(() => {});
}
groupMsgBox.addEventListener("scroll", () => {
const top = groupMsgBox.scrollTop || 0;
if (
programmaticGroupScroll ||
(programmaticGroupScrollTarget !== null &&
Date.now() <= programmaticGroupScrollUntil &&
Math.abs(top - programmaticGroupScrollTarget) <= 2)
) {
programmaticGroupScrollTarget = null;
programmaticGroupScrollUntil = 0;
lastGroupMsgTop = top;
syncGroupJumpBtn();
return;
}
programmaticGroupScrollTarget = null;
programmaticGroupScrollUntil = 0;
const upward = top < lastGroupMsgTop - 1;
lastGroupMsgTop = top;
if (isGroupNearBottom()) {
groupFollowPaused = false;
} else if (upward) {
groupFollowPaused = true;
}
syncGroupJumpBtn();
if (upward && top <= groupEarlierThreshold()) triggerGroupEarlier();
});
groupMsgBox.addEventListener("touchstart", (e) => {
groupUserTouching = true;
if (e.touches && e.touches.length !== 1) { groupMsgTouchX = groupMsgTouchY = null; return; }
groupMsgTouchX = e.touches?.[0]?.clientX ?? null;
groupMsgTouchY = e.touches?.[0]?.clientY ?? null;
groupMsgTouchHistory = false;
}, { passive: true });
groupMsgBox.addEventListener("touchmove", (e) => {
if (e.touches && e.touches.length !== 1) { groupMsgTouchX = groupMsgTouchY = null; return; }
if (groupMsgTouchY !== null && !groupMsgTouchHistory) {
const dy = (e.touches?.[0]?.clientY ?? groupMsgTouchY) - groupMsgTouchY;
const dx = groupMsgTouchX !== null ? Math.abs((e.touches?.[0]?.clientX ?? groupMsgTouchX) - groupMsgTouchX) : 0;
if (dy > 12 && dy > dx && (groupMsgBox.scrollTop || 0) <= 2) {
groupMsgTouchHistory = true;
triggerGroupEarlier();
}
}
}, { passive: true });
const resetGroupUserTouching = () => {
groupUserTouching = false;
groupMsgTouchX = null;
groupMsgTouchY = null;
};
const onGroupTouchEnd = (e) => {
if (!e?.touches || e.touches.length === 0) resetGroupUserTouching();
else { groupMsgTouchX = null; groupMsgTouchY = null; }
};
groupMsgBox.addEventListener("touchend", onGroupTouchEnd, { passive: true });
groupMsgBox.addEventListener("touchcancel", onGroupTouchEnd, { passive: true });
groupMsgBox.addEventListener("wheel", (e) => {
const now = Date.now(), continuing = now - groupMsgWheelAt < 250;
groupMsgWheelAt = now;
if (e.deltaY < 0 && !continuing && (groupMsgBox.scrollTop || 0) <= 2) triggerGroupEarlier();
}, { passive: true });
const groupOutboxStrip = el("div", undefined, "bot-group-outbox-strip");
groupOutboxStrip.hidden = true;
const groupSendForm = el("form", undefined, "bot-item-form bot-group-composer");
const groupMentionPopup = el("div", undefined, "bot-group-mention-popup");
groupMentionPopup.setAttribute("role", "listbox");
groupMentionPopup.setAttribute("aria-label", t("Mention a bot"));
groupMentionPopup.hidden = true;
const groupMentions = el("div", undefined, "bot-decision-options bot-group-mentions");
const groupComposerBox = el("div", undefined, "chat-composer-box bot-group-composer-box");
const groupTextarea = el("textarea", undefined, "chat-input bot-group-input");
groupTextarea.rows = 1;
groupTextarea.placeholder = t("Message group (@mention bots)…");
groupTextarea.setAttribute("aria-label", t("Group message"));
let groupMentionMatches = [];
let groupMentionIdx = 0;
let groupMentionSpan = null;
function sizeGroupInput() {
if (!groupTextarea.style) return;
const kbOpen = typeof document !== "undefined" && document.documentElement?.classList?.contains?.("keyboard-open");
const vvH = globalThis.MkKeyboard?.vvHeight?.() || globalThis.visualViewport?.height || 0;
const cap = kbOpen ? (vvH > 0 ? Math.min(80, Math.max(44, Math.floor(vvH * 0.18))) : 80) : 120;
groupTextarea.style.height = "auto";
const h = groupTextarea.scrollHeight || 0;
groupTextarea.style.height = h > 0 ? `${Math.min(cap, Math.max(36, h))}px` : "";
}
function groupMemberHandle(bid) {
const b = resolveGroupMember(bid);
const rawName = String(b?.name || "").trim();
const hasUnsafePunct = rawName && !/\s/.test(rawName) && /[^\p{L}\p{N}_-]/u.test(rawName);
return {
id: bid,
name: rawName || b?.slug || bid,
handle: hasUnsafePunct && b?.slug ? b.slug : rawName || b?.slug || bid,
};
}
function closeGroupMentionPopup() {
groupMentionMatches = [];
groupMentionSpan = null;
groupMentionIdx = 0;
groupMentionPopup.hidden = true;
groupMentionPopup.replaceChildren();
}
function applyGroupMention(entry) {
if (!entry || !groupMentionSpan) return;
const val = groupTextarea.value || "";
const before = val.slice(0, groupMentionSpan.start);
const after = val.slice(groupMentionSpan.end);
const inserted = `@${entry.handle} `;
groupTextarea.value = `${before}${inserted}${after}`;
const caret = before.length + inserted.length;
try { groupTextarea.selectionStart = groupTextarea.selectionEnd = caret; } catch {}
const dk = currentGroupDraftKey();
if (dk) setBotDraft(ctx, dk, groupTextarea.value);
closeGroupMentionPopup();
sizeGroupInput();
groupTextarea.focus();
}
function updateGroupMentionPopup() {
const val = groupTextarea.value || "";
const pos = typeof groupTextarea.selectionStart === "number" ? groupTextarea.selectionStart : val.length;
const prefix = val.slice(0, pos);
const m = /(?:^|\s)@([^\s@]*)$/.exec(prefix);
if (!m || !activeGroupId) {
closeGroupMentionPopup();
return;
}
const q = m[1].toLocaleLowerCase();
const start = pos - m[1].length - 1;
const members = (groupView?.group?.bot_ids || []).map((bid) => groupMemberHandle(bid));
const pre = [], sub = [];
for (const mem of members) {
const h = mem.handle.toLocaleLowerCase();
const n = mem.name.toLocaleLowerCase();
if (!q || h.startsWith(q) || n.startsWith(q)) pre.push(mem);
else if (h.includes(q) || n.includes(q)) sub.push(mem);
}
const hits = [...pre, ...sub];
if (!hits.length) {
closeGroupMentionPopup();
return;
}
groupMentionMatches = hits;
groupMentionSpan = { start, end: pos };
groupMentionIdx = Math.min(groupMentionIdx, hits.length - 1);
const items = hits.map((mem, idx) => {
const btn = button(`@${mem.handle}`, () => applyGroupMention(mem), idx === groupMentionIdx ? "bot-group-mention-opt is-active" : "bot-group-mention-opt");
btn.setAttribute("role", "option");
btn.setAttribute("aria-selected", String(idx === groupMentionIdx));
if (mem.name !== mem.handle) btn.append(el("small", mem.name, "muted"));
return btn;
});
groupMentionPopup.replaceChildren(...items);
groupMentionPopup.hidden = false;
}
const encodeReplyAudience = (aud) => {
if (aud === "all") return "all";
if (aud && typeof aud === "object" && aud.bot?.bot_id) return `bot:${aud.bot.bot_id}`;
return "mentions";
};
const decodeReplyAudience = (val) => {
if (val === "all") return "all";
if (typeof val === "string" && val.startsWith("bot:") && val.length > 4) {
return { bot: { bot_id: val.slice(4) } };
}
return "mentions";
};
const resolveGroupMember = (bid, view = groupView) =>
(Array.isArray(view?.members) ? view.members.find((m) => m?.id === bid) : null) ||
bots.find((x) => x.id === bid && (x._hostId ?? null) === (activeGroupHost ?? null)) ||
bots.find((x) => x.id === bid) ||
null;
const resolveGroupMemberName = (bid, view = groupView) =>
resolveGroupMember(bid, view)?.name || botDisplayName(bots, bid, activeGroupHost);
let groupReplyMode = "mentions";
let serverGroupAudience = null;
let groupReplyUserSet = false;
let lastGroupDraftKey = null;
const currentGroupDraftKey = () => (activeGroupId ? `bot-group:${activeGroupHost || ""}:${activeGroupId}` : null);
groupTextarea.addEventListener("input", () => {
const k = currentGroupDraftKey();
if (k) setBotDraft(ctx, k, groupTextarea.value);
sizeGroupInput();
updateGroupMentionPopup();
});
groupTextarea.addEventListener("focus", () => {
globalThis.MkKeyboard?.sync?.();
sizeGroupInput();
});
groupTextarea.addEventListener("click", () => {
globalThis.MkKeyboard?.sync?.();
updateGroupMentionPopup();
});
groupTextarea.addEventListener("compositionend", () => {
const k = currentGroupDraftKey();
if (k) setBotDraft(ctx, k, groupTextarea.value);
sizeGroupInput();
updateGroupMentionPopup();
});
groupTextarea.addEventListener("keydown", (e) => {
if (groupMentionPopup.hidden || !groupMentionMatches.length) return;
if (e.key === "ArrowDown") {
e.preventDefault();
groupMentionIdx = (groupMentionIdx + 1) % groupMentionMatches.length;
updateGroupMentionPopup();
} else if (e.key === "ArrowUp") {
e.preventDefault();
groupMentionIdx = (groupMentionIdx - 1 + groupMentionMatches.length) % groupMentionMatches.length;
updateGroupMentionPopup();
} else if ((e.key === "Enter" || e.key === "Tab") && !e.shiftKey && !e.isComposing) {
e.preventDefault();
e.stopImmediatePropagation?.();
applyGroupMention(groupMentionMatches[groupMentionIdx]);
} else if (e.key === "Escape") {
e.preventDefault();
closeGroupMentionPopup();
}
});
const groupModeSelect = el("select");
groupModeSelect.setAttribute("aria-label", t("Reply mode"));
const syncGroupModeOptions = () => {
const opts = [
["mentions", t("Mentioned bots")],
["all", t("All bots")],
];
for (const bid of groupView?.group?.bot_ids || []) {
const m = resolveGroupMember(bid);
const lbl = m?.paused ? `${m.name || bid} (${t("Paused")})` : (m?.name || botDisplayName(bots, bid, activeGroupHost));
opts.push([`bot:${bid}`, lbl]);
}
const sig = JSON.stringify(opts);
if (groupModeSelect.dataset.optSig !== sig) {
groupModeSelect.dataset.optSig = sig;
groupModeSelect.replaceChildren();
for (const [val, lbl] of opts) {
const opt = el("option", lbl);
opt.value = val;
groupModeSelect.append(opt);
}
}
if (!opts.some(([v]) => v === groupReplyMode)) groupReplyMode = "mentions";
groupModeSelect.value = groupReplyMode;
};
syncGroupModeOptions();
groupModeSelect.addEventListener("change", () => {
groupReplyMode = groupModeSelect.value || "mentions";
groupReplyUserSet = true;
if (activeGroupId && ready()) {
const gid = activeGroupId;
const hid = activeGroupHost;
const audVal = groupReplyMode;
rpcHost(ctx, hid, {
action: "bots.groups.set_audience",
group_id: gid,
reply_audience: decodeReplyAudience(audVal),
})
.then(() => {
if (activeGroupId === gid) serverGroupAudience = audVal;
})
.catch(() => {});
}
});
const syncAudienceFromView = (view, isSwitch) => {
if (!view || view.reply_audience === undefined) return;
const nextAud = encodeReplyAudience(view.reply_audience);
const prevServer = serverGroupAudience;
serverGroupAudience = nextAud;
if (isSwitch || prevServer === null || !groupReplyUserSet || groupReplyMode === prevServer) {
groupReplyMode = nextAud;
groupReplyUserSet = false;
}
};
let groupSending = false;
let groupSendSeq = 0;
const groupOutboxTargetKey = () => activeGroupId ? `group:${activeGroupId}:${activeThreadId || ""}` : "";
const renderGroupOutbox = () => {
const scope = ctx.outboxScope?.(activeGroupHost);
const tk = groupOutboxTargetKey();
const rows = M.outbox && scope && tk ? M.outbox.list(scope, tk) : [];
groupOutboxStrip.replaceChildren();
groupOutboxStrip.hidden = !rows.length;
for (const ob of rows) {
const r = el("div", undefined, `chat-queued-item outbox-item is-${ob.status}`);
const copy = el("div", undefined, "outbox-copy");
const top = el("div", undefined, "outbox-top");
top.append(el("span", t(ob.status === "sending" ? "Sending…" : ob.status === "failed" ? "Failed" : "Queued offline"), `bot-status-pill ${ob.status === "failed" ? "blocked" : ob.status === "sending" ? "working" : "unknown"}`), el("span", ob.text, "chat-queued-label"));
copy.append(top);
if (ob.status === "failed" && ob.error) copy.append(el("small", ob.error, "account-error"));
const acts = el("div", undefined, "chat-queued-actions");
if (ob.status === "failed") acts.append(button(t("Retry"), () => M.outbox.retry(ob.id), "ghost small"));
if (ob.status !== "sending") acts.append(button(t("Cancel"), () => M.outbox.remove(ob.id), "ghost small"));
r.append(copy, acts);
groupOutboxStrip.append(r);
}
};
const unsubGroupOutbox = M.outbox?.onChange?.(() => { if (!ctx.signal.aborted) renderGroupOutbox(); });
ctx.signal.addEventListener?.("abort", () => unsubGroupOutbox?.(), { once: true });
const submitGroup = async () => {
if (!activeGroupId || groupSending) return;
const text = groupTextarea.value.trim();
if (!text) throw Error(t("Enter a message"));
const rGen = groupRoomGen;
const gid = activeGroupId;
const tid = activeThreadId;
const hid = activeGroupHost;
const dk = currentGroupDraftKey();
if (!ready()) {
if (text.toLowerCase() === "/clear") throw Error(t("Reconnect to manage bots."));
const scope = ctx.outboxScope?.(hid);
if (!M.outbox || !scope) throw Error(t("Reconnect to manage bots."));
const usedMode = groupModeSelect.value || groupReplyMode;
const isBotAud = usedMode.startsWith("bot:");
M.outbox.enqueue({
scopeKey: scope,
hostId: hid || ctx.activeHostId?.() || "",
deviceId: ctx.activeDeviceId?.() || "",
kind: "group_send",
targetKey: groupOutboxTargetKey(),
groupId: gid,
threadId: tid || null,
text,
...(isBotAud ? { replyAudience: decodeReplyAudience(usedMode) } : { replyMode: usedMode }),
});
if (dk) deleteBotDraft(ctx, dk);
groupTextarea.value = "";
renderGroupOutbox();
ctx.toast?.(t("Queued offline — will send when reconnected."));
return;
}
const sendSeq = ++groupSendSeq;
groupSending = true;
syncGroupControls();
try {
if (text.toLowerCase() === "/clear") {
const prevIds = new Set((groupView?.threads || []).map((th) => th.thread_id));
let res;
try {
res = await rpcHost(ctx, hid, { action: "bots.groups.clear", group_id: gid, ...(tid ? { thread_id: tid } : {}) });
} catch (e) {
if (!/invalid|unknown|unsupported/i.test(String(e?.message || e))) throw e;
res = await rpcHost(ctx, hid, { action: "bots.groups.new_thread", group_id: gid });
}
if (ctx.signal.aborted) return;
if (dk) deleteBotDraft(ctx, dk);
if (rGen !== groupRoomGen) return;
groupTextarea.value = "";
if (res?.group) {
groupView = res.group;
syncAudienceFromView(groupView, false);
const created = (groupView.threads || []).find((th) => !prevIds.has(th.thread_id));
activeThreadId = groupView.active_thread_id || created?.thread_id || groupView.threads?.[0]?.thread_id || null;
draw();
syncGroupPolling();
groupFollowPaused = false;
groupJumpUnread = false;
setGroupMsgScrollTop(groupMsgBox.scrollHeight);
syncGroupJumpBtn();
} else {
groupFollowPaused = false;
groupJumpUnread = false;
syncGroupJumpBtn();
await loadGroup(gid, null, hid);
}
return;
}
groupVoice?.onSend?.(text);
const usedMode = groupModeSelect.value || groupReplyMode;
const isBotAud = usedMode.startsWith("bot:");
const matchesServer = serverGroupAudience !== null && usedMode === serverGroupAudience;
const sendReq = {
action: "bots.groups.send",
group_id: gid,
...(tid ? { thread_id: tid } : {}),
text,
...(isBotAud
? { reply_audience: decodeReplyAudience(usedMode) }
: matchesServer
? {}
: { reply_mode: usedMode }),
};
closeGroupMentionPopup();
optimisticGroupMsg = {
message_id: `opt-${sendSeq}`,
sender_id: "owner",
sender_name: "owner",
body: text,
created_at_ms: Date.now(),
_optimistic: true,
};
if (groupView) {
renderGroupPanel();
groupFollowPaused = false;
groupJumpUnread = false;
setGroupMsgScrollTop(groupMsgBox.scrollHeight);
syncGroupJumpBtn();
}
let sendRes;
try {
sendRes = await rpcHost(ctx, hid, sendReq);
} finally {
if (optimisticGroupMsg?.message_id === `opt-${sendSeq}`) optimisticGroupMsg = null;
}
if (ctx.signal.aborted) return;
if (Array.isArray(sendRes?.dispatched_bots) && sendRes.dispatched_bots.length === 0) {
const hasMentions = Array.isArray(sendRes?.message?.mentions) && sendRes.message.mentions.length > 0;
if (hasMentions || usedMode !== "mentions") {
ctx.toast?.(t("No bots could reply. Targeted bots may be paused or unavailable."));
} else {
ctx.toast?.(t("No bots were notified. Use @mention or switch to All bots."));
}
}
if (dk) deleteBotDraft(ctx, dk);
if (rGen !== groupRoomGen) return;
groupTextarea.value = "";
sizeGroupInput();
groupFollowPaused = false;
groupJumpUnread = false;
await loadGroup(gid, tid, hid);
groupFollowPaused = false;
groupJumpUnread = false;
setGroupMsgScrollTop(groupMsgBox.scrollHeight);
syncGroupJumpBtn();
} finally {
if (sendSeq === groupSendSeq) {
groupSending = false;
if (!ctx.signal.aborted) syncGroupControls();
}
}
};
const groupSendBtn = button(t("Send"), submitGroup, "icon-button primary composer-send-btn bot-group-send-btn", "arrowUp");
const groupControls = el("div", undefined, "chat-status-row bot-group-controls");
const groupTrailing = el("div", undefined, "composer-trailing");
groupTrailing.append(groupSendBtn);
groupControls.append(groupModeSelect, groupTrailing);
const groupVoice = M.voice?.attach?.(groupTextarea, groupTrailing, {
ctx,
targetKind: "group_chat",
targetId: () => activeGroupId,
hostId: () => activeGroupHost || ctx.activeHostId?.(),
rpc: (req) => rpcHost(ctx, activeGroupHost, req),
beforeNode: groupSendBtn,
});
globalThis.MkKeyboard?.keepFocus?.(groupMentions, ctx.signal);
globalThis.MkKeyboard?.keepFocus?.(groupMentionPopup, ctx.signal);
const unsubGroupKb = globalThis.MkKeyboard?.subscribe?.(() => sizeGroupInput());
ctx.signal.addEventListener?.("abort", () => unsubGroupKb?.(), { once: true });
const syncGroupControls = () => {
const busy = groupSending;
groupTextarea.disabled = groupSendBtn.disabled = busy;
groupModeSelect.disabled = !ready() || groupSending;
groupVoice?.setDisabled?.(!ready() || groupSending);
renderGroupOutbox();
};
const isGroupComposing = bindTextareaImeSubmit(groupTextarea, () => ctx.act(submitGroup), ctx.signal);
groupSendForm.addEventListener("submit", (e) => {
e.preventDefault();
if (e.isComposing || isGroupComposing()) return;
ctx.act(submitGroup);
});
groupComposerBox.append(groupTextarea, groupControls);
groupSendForm.append(groupOutboxStrip, groupMentionPopup, groupMentions, groupComposerBox);
groupPanel.append(groupPromotedHead, groupTop, groupFeedWrap, groupSendForm);
let loading = false;
let loaded = false;
let failure = null;
let loadSeq = 0;
let groupRoomGen = 0;
let groupReadSeq = 0;
let lastHostSig = "";
let groupPollTimer = null;
let groupStopping = false;
let groupThreadBusy = false;
const stopGroupPolling = () => {
clearTimeout(groupPollTimer);
groupPollTimer = null;
};
const syncGroupPolling = () => {
const visible = typeof document === "undefined" || document.visibilityState !== "hidden";
const activeRun = Boolean(
groupView?.active_run ||
(groupView?.active_turns || []).length > 0 ||
(groupView?.messages || []).some((m) => m.in_progress),
);
if (ctx.signal.aborted || !ready() || !activeGroupId || !activeRun || !visible) {
stopGroupPolling();
return;
}
if (groupPollTimer) return;
groupPollTimer = setTimeout(() => {
groupPollTimer = null;
if (ctx.signal.aborted || !activeGroupId) return;
loadGroup(activeGroupId, activeThreadId, activeGroupHost, { silent: true }).catch(() => {
if (!ctx.signal.aborted) syncGroupPolling();
});
}, 2000);
groupPollTimer?.unref?.();
};
ctx.signal.addEventListener("abort", stopGroupPolling, { once: true });
if (typeof document !== "undefined" && typeof document.addEventListener === "function") {
const onGroupVis = () => {
if (document.hidden || document.visibilityState === "hidden") resetGroupUserTouching();
syncGroupPolling();
};
document.addEventListener("visibilitychange", onGroupVis);
ctx.signal.addEventListener("abort", () => document.removeEventListener("visibilitychange", onGroupVis), { once: true });
}
if (typeof globalThis.window !== "undefined" && typeof globalThis.window.addEventListener === "function") {
const onGroupBlur = () => resetGroupUserTouching();
globalThis.window.addEventListener("blur", onGroupBlur);
ctx.signal.addEventListener("abort", () => globalThis.window.removeEventListener("blur", onGroupBlur), { once: true });
}
const clearActiveGroup = () => {
stopGroupPolling();
resetGroupUserTouching();
groupStopping = false;
loadingEarlierGroup = false;
stoppingGroupMembers.clear();
groupSendSeq++;
groupSending = false;
groupRoomGen++;
groupReadSeq++;
activeGroupId = null;
activeGroupHost = null;
activeThreadId = null;
groupView = null;
groupFailure = null;
groupReplyMode = "mentions";
serverGroupAudience = null;
groupReplyUserSet = false;
lastGroupDraftKey = null;
optimisticGroupMsg = null;
groupMsgNodes.clear();
groupJumpUnread = false;
delete groupJumpBtn.dataset.unread;
groupJumpBtn.hidden = true;
closeGroupMentionPopup();
};
const hostSig = () => botHosts().map((h) => h.id ?? "local").sort().join(",");
const botSnapSig = () => {
const byHost = new Map();
for (const s of botSessions) {
const hid = s._hostId ?? null, sid = Number(s.session_id);
if (!Number.isSafeInteger(sid) || sid <= 0) continue;
(byHost.get(hid) || byHost.set(hid, new Set()).get(hid)).add(sid);
}
return botHosts()
.map((h) => hostBotSnapSig(h.id, h.snapshot, byHost.get(h.id ?? null)))
.sort()
.join(";");
};
let lastSnapSig = "";
let snapRefreshTimer = null;
const scheduleSnapRefresh = () => {
if (ctx.signal.aborted || snapRefreshTimer) return;
snapRefreshTimer = setTimeout(() => {
snapRefreshTimer = null;
if (!ctx.signal.aborted && !loading) load(false, { fromSnap: true });
}, 300);
snapRefreshTimer?.unref?.();
};
ctx.signal.addEventListener(
"abort",
() => {
clearTimeout(snapRefreshTimer);
snapRefreshTimer = null;
},
{ once: true },
);
const syncAvatarsFromCache = (hosts) => {
for (const h of hosts) {
const bucket = botsCacheBucket(ctx, h.id);
const prefix = h.id ? `${h.id}:` : null;
for (const key of Array.from(avatars.keys())) {
const match = prefix ? key.startsWith(prefix) : !key.includes(":");
if (!match) continue;
const bid = prefix ? key.slice(prefix.length) : key;
if (!bucket.avatars.has(bid)) avatars.delete(key);
}
for (const [bid, av] of bucket.avatars.entries()) {
const avKey = h.id ? `${h.id}:${bid}` : bid;
if (av?.data_base64) avatars.set(avKey, av);
else avatars.delete(avKey);
}
}
};
const fetchAvatars = (listItems) => {
const byHost = new Map();
for (const b of listItems) {
const hid = b._hostId ?? null;
let arr = byHost.get(hid);
if (!arr) {
arr = [];
byHost.set(hid, arr);
}
arr.push(b);
}
for (const [hid, hostBots] of byHost.entries()) {
fetchMissingAvatars(ctx, hid, hostBots, () => {
syncAvatarsFromCache([{ id: hid }]);
draw();
});
}
};
const hydrateHubFromCache = () => {
const f = filteredHosts();
const hosts = f.length ? f.filter((h) => !h.connection?.blocked) : [{ id: null, name: ctx.state.snapshot?.host?.display_name || "" }];
const tag = (h, arr) => (h.id ? (arr || []).map((x) => ({ ...x, _hostId: h.id, _hostName: h.name })) : (arr || []));
const hydratedBots = [];
const hydratedItems = [];
const hydratedReqs = [];
const hydratedStats = [];
const hydratedGroups = [];
const hydratedFolders = [];
const hydratedSessions = [];
let anyCached = false;
botsCursors.clear();
for (const h of hosts) {
const bucket = botsCacheBucket(ctx, h.id);
syncAvatarsFromCache([h]);
if (!bucket.hub) continue;
anyCached = true;
hydratedBots.push(...tag(h, bucket.hub.bots));
if (bucket.hub.cursor) {
botsCursors.set(h.id ?? null, { hostId: h.id ?? null, hostName: h.name || "", cursor: bucket.hub.cursor });
}
hydratedItems.push(...tag(h, bucket.hub.items));
hydratedReqs.push(...tag(h, bucket.hub.requests));
hydratedStats.push(...tag(h, bucket.hub.statuses));
hydratedGroups.push(...tag(h, bucket.hub.groups));
hydratedFolders.push(...tag(h, bucket.hub.folders));
hydratedSessions.push(...tag(h, bucket.hub.sessions));
}
if (!anyCached) return false;
bots = hydratedBots;
items = hydratedItems;
requests = hydratedReqs;
statuses = hydratedStats;
groups = hydratedGroups;
folders = hydratedFolders;
botSessions = hydratedSessions;
loaded = true;
return true;
};
async function loadGroup(groupId, threadId, hostId = activeGroupHost, opts = {}) {
if (!ready() || !groupId) return;
if (opts.silent && loadingEarlierGroup) {
syncGroupPolling();
return;
}
const isSwitch = groupId !== activeGroupId || (hostId ?? null) !== (activeGroupHost ?? null);
if (isSwitch) {
groupSendSeq++;
groupSending = false;
groupRoomGen++;
groupFailure = null;
groupReplyMode = "mentions";
serverGroupAudience = null;
groupReplyUserSet = false;
}
const rGen = groupRoomGen;
const readSeq = ++groupReadSeq;
const grpBucket = botsCacheBucket(ctx, hostId);
if (isSwitch) {
groupFollowPaused = false;
}
if (isSwitch && !threadId && grpBucket) {
const cachedGrp = grpBucket.groups.get(groupId) || (grpBucket.persistable ? M.localDb?.get?.(grpBucket.hostId, grpBucket.scope, "group", groupId) : null);
if (cachedGrp) {
groupView = cachedGrp;
activeGroupId = cachedGrp.group?.id || groupId;
activeGroupHost = hostId ?? null;
syncAudienceFromView(groupView, true);
activeThreadId = cachedGrp.active_thread_id || cachedGrp.threads?.[0]?.thread_id || cachedGrp.messages?.at?.(-1)?.thread_id || null;
draw();
setGroupMsgScrollTop(groupMsgBox.scrollHeight);
}
}
const prevMsgCount = groupView?.messages?.length || 0;
const prevLastId = groupView?.messages?.at?.(-1)?.message_id || null;
try {
const res = await rpcHost(ctx, hostId, {
action: "bots.groups.read",
group_id: groupId,
...(threadId ? { thread_id: threadId } : {}),
limit: 60,
});
if (ctx.signal.aborted || rGen !== groupRoomGen || readSeq !== groupReadSeq) return;
if (hostId && !filteredHosts().some((h) => (h.id ?? null) === (hostId ?? null))) return;
const nearBottom =
!opts.silent ||
(groupMsgBox.scrollHeight || 0) - (groupMsgBox.scrollTop || 0) - (groupMsgBox.clientHeight || 0) <= 24;
const prevTop = groupMsgBox.scrollTop || 0;
let anchorId = null,
anchorRel = 0;
if (!nearBottom) {
const boxRect = groupMsgBox.getBoundingClientRect?.(),
boxTop = boxRect?.top ?? 0;
const vis = Array.from(groupMsgBox.children || []).find((n) =>
n.dataset?.msgId &&
(boxRect && n.getBoundingClientRect
? n.getBoundingClientRect().bottom > boxTop
: (n.offsetTop || 0) + (n.clientHeight || 0) > prevTop),
);
if (vis) {
anchorId = vis.dataset.msgId;
anchorRel =
boxRect && vis.getBoundingClientRect
? vis.getBoundingClientRect().top - boxTop
: (vis.offsetTop || 0) - prevTop;
}
}
groupFailure = null;
const curView = !isSwitch ? groupView : null;
const nextRaw = res?.group || null;
const nextTid =
threadId ||
nextRaw?.active_thread_id ||
nextRaw?.threads?.[0]?.thread_id ||
nextRaw?.messages?.at?.(-1)?.thread_id ||
null;
const sameRoom = Boolean(
curView &&
nextRaw &&
(curView.group?.id || activeGroupId) === (nextRaw.group?.id || groupId) &&
(activeThreadId || curView.active_thread_id || null) === nextTid,
);
if (sameRoom && Array.isArray(curView.messages) && curView.messages.length && Array.isArray(nextRaw.messages)) {
const incoming = nextRaw.messages;
const inIds = new Set(incoming.map((m) => m.message_id));
const overlap = curView.messages.findIndex((m) => inIds.has(m.message_id));
if (overlap > 0) {
groupView = {
...nextRaw,
messages: [...curView.messages.slice(0, overlap), ...incoming],
has_earlier: Boolean(curView.has_earlier),
};
} else if (overlap < 0 && opts.silent && !nearBottom) {
groupView = {
...nextRaw,
messages: curView.messages,
has_earlier: Boolean(curView.has_earlier),
};
} else {
groupView = nextRaw;
}
} else {
groupView = nextRaw;
}
activeGroupId = groupView?.group?.id || groupId;
activeGroupHost = hostId ?? null;
if (groupView && grpBucket && !threadId) {
const compact = { ...compactGroupForDb(groupView), _at: Date.now() };
grpBucket.groups.set(activeGroupId, compact);
if (grpBucket.persistable) M.localDb?.set?.(grpBucket.hostId, grpBucket.scope, "group", activeGroupId, compact);
}
syncAudienceFromView(groupView, isSwitch);
activeThreadId = nextTid;
const nextMsgCount = groupView?.messages?.length || 0;
const nextLastId = groupView?.messages?.at?.(-1)?.message_id || null;
const changed = !opts.silent || nextLastId !== prevLastId || nextMsgCount !== prevMsgCount;
draw();
if (nearBottom && changed && !groupFollowPaused && !groupUserTouching) {
groupJumpUnread = false;
setGroupMsgScrollTop(groupMsgBox.scrollHeight);
} else if (!nearBottom && changed) {
groupJumpUnread = true;
const boxRect = groupMsgBox.getBoundingClientRect?.();
const target = anchorId && Array.from(groupMsgBox.children || []).find((n) => n.dataset?.msgId === anchorId);
if (target && boxRect && target.getBoundingClientRect) {
const delta = target.getBoundingClientRect().top - (boxRect.top ?? 0) - anchorRel;
if (Math.abs(delta) >= 0.5) setGroupMsgScrollTop((groupMsgBox.scrollTop || 0) + delta);
}
syncGroupJumpBtn();
} else if (!nearBottom) {
syncGroupJumpBtn();
}
} finally {
if (!ctx.signal.aborted && activeGroupId) syncGroupPolling();
}
}
async function loadEarlierGroupMessages() {
if (!ready() || !activeGroupId || !groupView?.has_earlier || loadingEarlierGroup) return;
const oldestId = groupView?.messages?.[0]?.message_id;
if (!oldestId) return;
const rGen = groupRoomGen;
const gid = activeGroupId;
const tid = activeThreadId;
const hid = activeGroupHost;
loadingEarlierGroup = true;
draw();
let drawnAfter = false;
try {
const res = await rpcHost(ctx, hid, {
action: "bots.groups.read",
group_id: gid,
...(tid ? { thread_id: tid } : {}),
before_message_id: oldestId,
limit: 60,
});
if (ctx.signal.aborted || rGen !== groupRoomGen) return;
const prevHeight = groupMsgBox.scrollHeight || 0;
const prevTop = groupMsgBox.scrollTop || 0;
const boxRectBefore = groupMsgBox.getBoundingClientRect?.();
const boxTopBefore = boxRectBefore?.top ?? 0;
let anchorId = null,
anchorRel = 0;
const visBefore = Array.from(groupMsgBox.children || []).find((n) =>
n.dataset?.msgId &&
(boxRectBefore && n.getBoundingClientRect
? n.getBoundingClientRect().bottom > boxTopBefore
: (n.offsetTop || 0) + (n.clientHeight || 0) > prevTop),
);
if (visBefore) {
anchorId = visBefore.dataset.msgId;
anchorRel =
boxRectBefore && visBefore.getBoundingClientRect
? visBefore.getBoundingClientRect().top - boxTopBefore
: (visBefore.offsetTop || 0) - prevTop;
}
const older = res?.group?.messages || [];
const existing = groupView?.messages || [];
const seen = new Set(existing.map((m) => m.message_id));
const merged = [...older.filter((m) => !seen.has(m.message_id)), ...existing];
groupView = {
...groupView,
messages: merged,
has_earlier: Boolean(res?.group?.has_earlier),
};
loadingEarlierGroup = false;
groupFollowPaused = true;
draw();
drawnAfter = true;
const boxRectAfter = groupMsgBox.getBoundingClientRect?.();
const targetAfter = anchorId && Array.from(groupMsgBox.children || []).find((n) => n.dataset?.msgId === anchorId);
if (targetAfter && boxRectAfter && targetAfter.getBoundingClientRect) {
const anchorDelta = targetAfter.getBoundingClientRect().top - (boxRectAfter.top ?? 0) - anchorRel;
if (Math.abs(anchorDelta) >= 0.5) {
setGroupMsgScrollTop((groupMsgBox.scrollTop || 0) + anchorDelta);
}
} else {
const heightDelta = (groupMsgBox.scrollHeight || 0) - prevHeight;
if (Math.abs(heightDelta) >= 0.5) setGroupMsgScrollTop(prevTop + heightDelta);
}
} finally {
loadingEarlierGroup = false;
if (!drawnAfter && !ctx.signal.aborted) draw();
}
}
async function load(reset = false, loadOpts = {}) {
const fromSnap = Boolean(loadOpts?.fromSnap);
const targets = botHosts();
const prevHostSig = lastHostSig;
lastHostSig = hostSig();
const hostChanged = Boolean(prevHostSig && prevHostSig !== lastHostSig);
const reconnected = Boolean(!prevHostSig && lastHostSig);
if (!targets.length) {
++loadSeq;
loading = false;
failure = null;
const hasRecoverableHost = filteredHosts().some((h) => !h.connection?.blocked);
const keepGroup = Boolean(
activeGroupId &&
(ctx.route?.groupId ||
(hasRecoverableHost &&
(!activeGroupHost ||
filteredHosts().some((h) => (h.id ?? null) === (activeGroupHost ?? null) && !h.connection?.blocked)))),
);
if (keepGroup) stopGroupPolling();
else clearActiveGroup();
if (!hasRecoverableHost || !hydrateHubFromCache()) {
bots = [];
items = [];
requests = [];
statuses = [];
groups = [];
botSessions = [];
botsCursors.clear();
loaded = true;
}
draw();
return;
}
if (hostChanged) {
stopGroupPolling();
groupReadSeq++;
if (
activeGroupId &&
activeGroupHost &&
!filteredHosts().some((h) => (h.id ?? null) === (activeGroupHost ?? null))
) {
clearActiveGroup();
}
if (!hydrateHubFromCache()) {
bots = [];
items = [];
requests = [];
statuses = [];
groups = [];
botSessions = [];
botsCursors.clear();
}
}
if (reset) {
for (const h of targets) invalidateBotsCache(ctx, h.id);
}
const seq = ++loadSeq;
loading = true;
failure = null;
draw();
try {
const settled = await Promise.allSettled(
targets.map(async (h) => {
const bucket = botsCacheBucket(ctx, h.id);
const tag = (arr) => (h.id ? (arr || []).map((x) => ({ ...x, _hostId: h.id, _hostName: h.name })) : (arr || []));
if (hostSupportsBotsBundle(ctx, h.id)) {
const prevHub = bucket.hub;
const req = withWaitingCap(ctx, h.id, {
action: "bots.hub",
limit: 50,
...(!reset && prevHub?.etag ? { since: prevHub.etag } : {}),
});
const res = await rpcHost(ctx, h.id, req);
if (res?.unchanged && prevHub) {
prevHub.at = Date.now();
return {
host: h,
unchanged: true,
bots: tag(prevHub.bots),
cursor: prevHub.cursor || null,
items: tag(prevHub.items),
requests: tag(prevHub.requests),
statuses: tag(prevHub.statuses),
groups: tag(prevHub.groups),
folders: tag(prevHub.folders),
sessions: tag(prevHub.sessions),
};
}
const nextHub = {
bots: res?.bots || [],
cursor: res?.bots_next_cursor || null,
items: res?.items || [],
requests: res?.requests || [],
statuses: res?.statuses || [],
groups: res?.groups || [],
folders: res?.folders || [],
sessions: res?.sessions || [],
etag: typeof res?.etag === "string" ? res.etag : null,
at: Date.now(),
};
bucket.hub = nextHub;
rememberActiveSessions(bucket, nextHub.sessions);
saveBotsSeed(bucket);
if (bucket.persistable) M.localDb?.set?.(bucket.hostId, bucket.scope, "hub", "main", nextHub);
return {
host: h,
bots: tag(nextHub.bots),
cursor: nextHub.cursor,
items: tag(nextHub.items),
requests: tag(nextHub.requests),
statuses: tag(nextHub.statuses),
groups: tag(nextHub.groups),
folders: tag(nextHub.folders),
sessions: tag(nextHub.sessions),
};
}
const [botsRes, itemsRes, accessRes, statusRes, groupRes, sessRes, foldersRes] = await Promise.all([
rpcHost(ctx, h.id, { action: "bots.list", limit: 50 }),
fetchAttentionBotItems(ctx, h.id, noStatusFilterHosts),
rpcHost(ctx, h.id, { action: "bots.access.list", limit: 50 }),
rpcHost(ctx, h.id, { action: "bots.connectors.status" }),
rpcHost(ctx, h.id, { action: "bots.groups.list", limit: 50 }),
rpcHost(ctx, h.id, { action: "bots.sessions.list" }).catch(() => ({ sessions: [] })),
rpcHost(ctx, h.id, { action: "bots.folders.list" }).catch(() => ({ folders: [] })),
]);
const nextHub = {
bots: botsRes?.bots || [],
cursor: botsRes?.next_cursor || null,
items: itemsRes?.items || [],
requests: accessRes?.requests || [],
statuses: statusRes?.statuses || [],
groups: groupRes?.groups || [],
folders: foldersRes?.folders || [],
sessions: sessRes?.sessions || [],
etag: null,
at: Date.now(),
};
bucket.hub = nextHub;
rememberActiveSessions(bucket, nextHub.sessions);
saveBotsSeed(bucket);
if (bucket.persistable) M.localDb?.set?.(bucket.hostId, bucket.scope, "hub", "main", nextHub);
return {
host: h,
bots: tag(nextHub.bots),
cursor: nextHub.cursor,
items: tag(nextHub.items),
requests: tag(nextHub.requests),
statuses: tag(nextHub.statuses),
groups: tag(nextHub.groups),
folders: tag(nextHub.folders),
sessions: tag(nextHub.sessions),
};
}),
);
if (ctx.signal.aborted || seq !== loadSeq) return;
const perHost = [];
const failedHosts = [];
settled.forEach((outcome, i) => {
if (outcome.status === "fulfilled") {
perHost.push(outcome.value);
} else {
failedHosts.push({ name: targets[i]?.name || "", message: safeMsg(outcome.reason, t) });
}
});
if (perHost.length) {
bots = perHost.flatMap((r) => r.bots);
botsCursors.clear();
for (const r of perHost) {
if (r.cursor) {
botsCursors.set(r.host.id ?? null, {
hostId: r.host.id ?? null,
hostName: r.host.name || "",
cursor: r.cursor,
});
}
}
items = perHost.flatMap((r) => r.items);
requests = perHost.flatMap((r) => r.requests);
statuses = perHost.flatMap((r) => r.statuses);
groups = perHost.flatMap((r) => r.groups);
folders = perHost.flatMap((r) => r.folders || []);
botSessions = perHost.flatMap((r) => r.sessions);
lastSnapSig = botSnapSig();
syncAvatarsFromCache(perHost.map((r) => r.host));
loaded = true;
scheduleBotsPrefetch(ctx, perHost);
const matchedGroup = activeGroupId
? groups.find((g) => g.id === activeGroupId && (!activeGroupHost || (g._hostId ?? null) === (activeGroupHost ?? null)))
: null;
if (activeGroupId) {
if (matchedGroup) {
activeGroupHost = matchedGroup._hostId ?? null;
}
const hostOutcome = perHost.find((r) => (r.host.id ?? null) === (activeGroupHost ?? null));
const hostGroupsCapped = Boolean(hostOutcome && Array.isArray(hostOutcome.groups) && hostOutcome.groups.length >= 50);
if (!matchedGroup && hostOutcome && !hostGroupsCapped && !ctx.route?.groupId) {
clearActiveGroup();
} else {
const targetHostId = hostOutcome ? (hostOutcome.host.id ?? null) : (activeGroupHost ?? perHost[0]?.host?.id ?? null);
const hostReady = Boolean(hostOutcome) || (!activeGroupHost && perHost.length > 0);
if (hostReady && (reset || !groupView || !hostOutcome?.unchanged || fromSnap || reconnected)) {
try {
await loadGroup(activeGroupId, activeThreadId, targetHostId, {
silent: !reset && Boolean(groupView),
});
} catch (grpErr) {
if (ctx.signal.aborted) return;
const rawErr = String(grpErr?.message || grpErr || "");
if (/^group not found/i.test(rawErr) && !ctx.route?.groupId) {
clearActiveGroup();
} else {
groupFailure = safeMsg(grpErr, t);
}
}
}
}
}
} else if (hostChanged) {
bots = [];
items = [];
requests = [];
statuses = [];
groups = [];
folders = [];
botSessions = [];
botsCursors.clear();
stopGroupPolling();
}
if (failedHosts.length) {
failure = failedHosts
.map((f) => (multiHost() && f.name ? `${f.name}: ${f.message}` : f.message))
.join(" · ");
}
} catch (e) {
if (ctx.signal.aborted || seq !== loadSeq) return;
failure = safeMsg(e, t);
} finally {
if (!ctx.signal.aborted && seq === loadSeq) {
loading = false;
draw();
if (bots.length && ready()) Promise.resolve().then(() => !ctx.signal.aborted && fetchAvatars(bots));
}
}
}
async function loadMoreBots() {
const nextEntry = botsCursors.values().next().value;
if (!nextEntry || !ready()) return;
const seq = loadSeq;
const { hostId, hostName, cursor } = nextEntry;
const res = await rpcHost(ctx, hostId, { action: "bots.list", limit: 50, cursor });
if (ctx.signal.aborted || seq !== loadSeq) return;
const resolvedName = botHosts().find((h) => (h.id ?? null) === hostId)?.name || hostName;
const seen = new Set(bots.map((b) => `${b._hostId ?? ""}:${b.id}`));
const added = [];
for (const b of res?.bots || []) {
const k = `${hostId ?? ""}:${b.id}`;
if (!seen.has(k)) {
const entry = hostId ? { ...b, _hostId: hostId, _hostName: resolvedName } : { ...b };
bots.push(entry);
added.push(entry);
}
}
if (res?.next_cursor) {
botsCursors.set(hostId, { hostId, hostName: resolvedName, cursor: res.next_cursor });
} else {
botsCursors.delete(hostId);
}
fetchAvatars(added);
draw();
}
function renderGroupPanel() {
groupPromotedTitle.textContent = groupView.group?.name || t("Group chats");
groupPromotedMembers.textContent = (groupView.group?.bot_ids || []).map((id) => resolveGroupMemberName(id)).join(", ");
const threadList = groupView.threads || [];
const threadBarSig = `${activeGroupId || ""}\0${activeThreadId || ""}\0${ready() ? 1 : 0}\0${groupThreadBusy ? 1 : 0}\0${threadList.map((th) => `${th.thread_id}:${th.title || ""}`).join("\x1f")}`;
if (threadBar._sig !== threadBarSig) {
threadBar._sig = threadBarSig;
const threadNodes = [];
for (const th of threadList) {
const rawTitle = th.title || "";
const thTitle = rawTitle === "Main thread" || rawTitle === "New thread" ? t(rawTitle) : rawTitle || t("Thread");
const tb = button(
thTitle,
() => loadGroup(activeGroupId, th.thread_id, activeGroupHost),
th.thread_id === activeThreadId ? "filter-chip active" : "filter-chip",
);
tb.disabled = !ready();
threadNodes.push(tb);
}
const newThread = button(
`+ ${t("Thread")}`,
async () => {
if (groupThreadBusy || !ready()) return;
const rGen = groupRoomGen;
const gid = activeGroupId;
const hid = activeGroupHost;
const prevIds = new Set((groupView?.threads || []).map((th) => th.thread_id));
groupThreadBusy = true;
newThread.disabled = true;
try {
const res = await rpcHost(ctx, hid, { action: "bots.groups.new_thread", group_id: gid });
if (ctx.signal.aborted || rGen !== groupRoomGen) return;
if (res?.group) {
groupView = res.group;
syncAudienceFromView(groupView, false);
const created = (groupView.threads || []).find((th) => !prevIds.has(th.thread_id));
activeThreadId = groupView.active_thread_id || created?.thread_id || groupView.threads?.[0]?.thread_id || null;
draw();
syncGroupPolling();
} else {
await loadGroup(gid, null, hid);
}
} finally {
groupThreadBusy = false;
if (!ctx.signal.aborted) {
threadBar._sig = null;
newThread.disabled = !ready();
}
}
},
"filter-chip",
);
newThread.disabled = !ready() || groupThreadBusy;
threadNodes.push(newThread);
sync(threadBar, threadNodes);
}
const topNodes = [threadBar];
const activeTurns = Array.isArray(groupView.active_turns) ? groupView.active_turns : [];
const activeRun = Boolean(
groupView.active_run ||
activeTurns.length > 0 ||
(groupView.messages || []).some((m) => m.in_progress),
);
if (activeTurns.length > 0) {
const memberStops = el("div", undefined, "bot-decision-options bot-group-member-stops");
const seenTurnBots = new Set();
for (const turn of activeTurns) {
const bid = turn?.bot_id;
if (!bid || seenTurnBots.has(bid)) continue;
seenTurnBots.add(bid);
const stopKey = `${activeGroupHost || "local"}:${activeGroupId}:${bid}`;
const memberName = resolveGroupMemberName(bid);
const mBtn = button(
t(stoppingGroupMembers.has(stopKey) ? "Stopping…" : "Stop {0}", memberName),
async () => {
if (stoppingGroupMembers.has(stopKey) || !ready()) return;
const rGen = groupRoomGen;
const gid = activeGroupId;
const tid = activeThreadId;
const hid = activeGroupHost;
stoppingGroupMembers.add(stopKey);
draw();
try {
await rpcHost(ctx, hid, {
action: "bots.groups.stop_member",
group_id: gid,
...(tid ? { thread_id: tid } : {}),
bot_id: bid,
});
if (ctx.signal.aborted || rGen !== groupRoomGen) return;
await loadGroup(gid, tid, hid);
} finally {
stoppingGroupMembers.delete(stopKey);
if (!ctx.signal.aborted) draw();
}
},
"ghost small bot-group-stop-member",
);
mBtn.disabled = !ready() || stoppingGroupMembers.has(stopKey);
memberStops.append(mBtn);
}
if (memberStops.children.length) topNodes.push(memberStops);
}
if (activeRun) {
const stopBtn = button(
t(groupStopping ? "Stopping…" : "Stop"),
async () => {
if (groupStopping) return;
const rGen = groupRoomGen;
const gid = activeGroupId;
const tid = activeThreadId;
const hid = activeGroupHost;
groupStopping = true;
draw();
try {
await rpcHost(ctx, hid, {
action: "bots.groups.stop",
group_id: gid,
...(tid ? { thread_id: tid } : {}),
});
if (ctx.signal.aborted || rGen !== groupRoomGen) return;
await loadGroup(gid, tid, hid);
} finally {
groupStopping = false;
if (!ctx.signal.aborted) draw();
}
},
"ghost small",
);
stopBtn.disabled = !ready() || groupStopping;
topNodes.push(stopBtn);
}
sync(groupTop, topNodes);
const msgs = groupView.messages || [];
const displayMsgs = optimisticGroupMsg ? [...msgs, optimisticGroupMsg] : msgs;
const groupMsgSig = `${activeGroupId || ""}\0${activeThreadId || ""}\0${displayMsgs.map((m) => `${m.message_id || ""}|${m.sender_id || ""}|${m.sender_name || ""}|${m.in_progress ? 1 : 0}|${m._optimistic ? 1 : 0}|${m.created_at_ms || 0}|${bodySig(m.body)}`).join("\x1e")}`;
if (groupMsgBox._msgSig !== groupMsgSig || !groupMsgBox.children.length) {
groupMsgBox._msgSig = groupMsgSig;
const copyGroupText = (txt) => {
if (typeof M.writeClipboardText === "function") {
return Promise.resolve().then(() => M.writeClipboardText(txt)).then(() => true, (e) => { ctx.error?.(e); return false; });
}
if (globalThis.navigator?.clipboard?.writeText) {
return globalThis.navigator.clipboard.writeText(txt).then(() => true, (e) => { ctx.error?.(e); return false; });
}
return Promise.resolve(false);
};
const groupRichOpts = {
t,
preserveLineBreaks: true,
renderCodeWrap: (_block, pre) => {
let wrapped = false;
const wrapBtn = button("", () => {
wrapped = !wrapped;
const lbl = t(wrapped ? "Disable line wrap" : "Wrap lines");
wrapBtn.setAttribute("aria-pressed", String(wrapped));
wrapBtn.setAttribute("aria-label", lbl);
wrapBtn.title = lbl;
if (pre) {
if (wrapped) pre.dataset.wrapped = "true";
else delete pre.dataset.wrapped;
}
}, "chat-code-wrap-btn");
const g = ctx.icon?.("textWrap");
if (g) wrapBtn.append(g);
const initLbl = t("Wrap lines");
wrapBtn.setAttribute("aria-pressed", "false");
wrapBtn.setAttribute("aria-label", initLbl);
wrapBtn.title = initLbl;
return wrapBtn;
},
renderCodeCopy: (block) => {
const copyBtn = button(t("Copy"), () => {
copyGroupText(block.code || "").then((ok) => {
if (!ok) return;
copyBtn.dataset.copied = "true";
copyBtn.textContent = t("Copied");
setTimeout(() => {
delete copyBtn.dataset.copied;
copyBtn.textContent = t("Copy");
}, 1500);
});
}, "chat-code-copy");
return copyBtn;
},
onImageChip: (imgPath, imgName) => {
if (typeof M.openImageViewer === "function") {
M.openImageViewer({ path: imgPath, title: imgName || imgPath, ctx, hostId: activeGroupHost });
} else {
copyGroupText(imgPath || imgName || "");
}
},
onFileChip: (label, filePath) => {
const target = filePath || label || "";
copyGroupText(target).then((ok) => { if (ok) ctx.toast?.(t("Copied")); });
},
};
const msgNodes = [];
const liveKeys = new Set();
if (!displayMsgs.length) {
groupMsgNodes.clear();
msgNodes.push(el("p", t("No messages yet."), "muted"));
} else {
for (const msg of displayMsgs) {
const isOwner = msg.sender_id === "owner" || msg.sender_name === "owner";
const msgKey = String(msg.message_id || `${msg.sender_id}:${msg.created_at_ms}`);
const itemSig = `${msg.sender_id || ""}|${msg.sender_name || ""}|${msg.in_progress ? 1 : 0}|${msg._optimistic ? 1 : 0}|${msg.created_at_ms || 0}|${bodySig(msg.body)}`;
liveKeys.add(msgKey);
const cached = groupMsgNodes.get(msgKey);
if (cached && cached.sig === itemSig) {
msgNodes.push(cached.node);
continue;
}
const cls = `bot-group-msg${isOwner ? " is-owner" : ""}${msg._optimistic ? " is-optimistic" : ""}`;
const item = el("div", undefined, cls);
if (msg.message_id) item.dataset.msgId = String(msg.message_id);
if (msg.in_progress) item.dataset.inProgress = "true";
const senderName = isOwner
? t("You")
: msg.sender_name || resolveGroupMemberName(msg.sender_id);
const head = el("div", undefined, "bot-group-msg-head");
head.append(el("strong", `${senderName}${msg.in_progress ? ` · ${t("Working")}` : msg._optimistic ? ` · ${t("Sending…")}` : ""}`));
if (msg.in_progress) {
const dots = el("span", undefined, "bot-group-working-dots");
dots.setAttribute("aria-hidden", "true");
dots.append(el("span"), el("span"), el("span"));
head.append(dots);
}
if (Number(msg.created_at_ms) > 0 && !msg._optimistic) {
head.append(el("span", formatTimestamp(msg.created_at_ms, t), "bot-group-msg-time muted"));
}
if (msg.body && !msg.in_progress && !msg._optimistic) {
const cp = button(t("Copy"), () => {
copyGroupText(msg.body || "").then((ok) => { if (ok) ctx.toast?.(t("Copied")); });
}, "icon-button bot-group-msg-copy", "copy");
head.append(cp);
}
const formattedBody = formatGroupMsgBody(msg.body || "", t);
const bodyNode =
typeof M.chat?.renderRichText === "function"
? M.chat.renderRichText(
el,
formattedBody,
msg.in_progress ? { ...groupRichOpts, streaming: true } : groupRichOpts,
)
: el("p", formattedBody.length > 65536 ? `${formattedBody.slice(0, 65536)} …` : formattedBody);
item.append(head, bodyNode);
groupMsgNodes.set(msgKey, { sig: itemSig, node: item });
msgNodes.push(item);
}
for (const k of [...groupMsgNodes.keys()]) {
if (!liveKeys.has(k)) groupMsgNodes.delete(k);
}
}
sync(groupMsgBox, msgNodes);
syncGroupJumpBtn();
}
syncGroupPolling();
const draftKey = currentGroupDraftKey();
if (draftKey !== lastGroupDraftKey) {
lastGroupDraftKey = draftKey;
groupTextarea.value = ctx.state.drafts?.get?.(draftKey) || "";
sizeGroupInput();
}
const mentionIds = groupView.group?.bot_ids || [];
const mentionSig = `${activeGroupId || ""}\0${mentionIds.map((bid) => `${bid}:${groupMemberHandle(bid).handle}`).join("\x1f")}`;
if (groupMentions._sig !== mentionSig) {
groupMentions._sig = mentionSig;
const mentionNodes = [];
for (const bid of mentionIds) {
const mem = groupMemberHandle(bid);
const chip = button(`@${mem.handle}`, () => {
groupTextarea.value = `${groupTextarea.value ? `${groupTextarea.value.trimEnd()} ` : ""}@${mem.handle} `;
const dk = currentGroupDraftKey();
if (dk) setBotDraft(ctx, dk, groupTextarea.value);
sizeGroupInput();
groupTextarea.focus();
}, "filter-chip");
mentionNodes.push(chip);
}
sync(groupMentions, mentionNodes);
}
syncGroupModeOptions();
syncGroupControls();
return groupPanel;
}
const hubGroupBox = el("div", undefined, "inset-group orca-bots-list");
const hubBotRows = new Map();
const hubGroupRows = new Map();
const hubFolderSections = new Map();
const collapsedFolderPrefs = () => ctx.state.preferences?.collapsedBotFolders && typeof ctx.state.preferences.collapsedBotFolders === "object" ? ctx.state.preferences.collapsedBotFolders : {};
const folderKey = (f) => `${f._hostId ?? ""}:${f.id}`;
const isFolderCollapsed = (f) => {
const prefs = collapsedFolderPrefs();
const k = folderKey(f);
return Object.hasOwn(prefs, k) ? !!prefs[k] : !!f.collapsed;
};
const toggleFolderCollapsed = (f) => {
const prefs = { ...collapsedFolderPrefs() };
prefs[folderKey(f)] = !isFolderCollapsed(f);
ctx.savePreferences?.({ collapsedBotFolders: prefs });
draw();
};
const openFolderSheet = (existing = null) => {
const hostOptions = botHosts();
if (!hostOptions.length) {
ctx.toast?.(t("Reconnect to manage bots."));
return;
}
const hid = existing ? (existing._hostId ?? null) : (hostOptions[0].id ?? null);
const hostBots = bots.filter((b) => (b._hostId ?? null) === hid);
const hostGroups = groups.filter((g) => (g._hostId ?? null) === hid);
const selBots = new Set(existing?.bot_ids || []);
const selGroups = new Set(existing?.group_ids || []);
ctx.sheet(t(existing ? "Edit folder" : "New folder"), [], t("Organize bots and groups into collapsible folders."), (body, sheetSignal) => {
const form = el("form", undefined, "bot-create-form");
const nameIn = el("input");
nameIn.type = "text";
nameIn.required = true;
nameIn.maxLength = 80;
nameIn.value = existing?.name || "";
nameIn.placeholder = t("Folder name");
nameIn.setAttribute("aria-label", t("Folder name"));
form.append(el("label", t("Folder name"), "sheet-field-label"), nameIn);
if (hostBots.length) {
form.append(el("label", t("Bots"), "sheet-field-label"));
const wrap = el("div", undefined, "bot-decision-options");
for (const b of hostBots) {
const chk = el("input");
chk.type = "checkbox";
chk.checked = selBots.has(b.id);
chk.addEventListener("change", () => (chk.checked ? selBots.add(b.id) : selBots.delete(b.id)));
const lbl = el("label", undefined, "filter-chip");
lbl.append(chk, el("span", ` ${b.name}`));
wrap.append(lbl);
}
form.append(wrap);
}
if (hostGroups.length) {
form.append(el("label", t("Group chats"), "sheet-field-label"));
const wrap = el("div", undefined, "bot-decision-options");
for (const g of hostGroups) {
const chk = el("input");
chk.type = "checkbox";
chk.checked = selGroups.has(g.id);
chk.addEventListener("change", () => (chk.checked ? selGroups.add(g.id) : selGroups.delete(g.id)));
const lbl = el("label", undefined, "filter-chip");
lbl.append(chk, el("span", ` ${g.name}`));
wrap.append(lbl);
}
form.append(wrap);
}
const saveBtn = button(t(existing ? "Save" : "Create folder"), () => {}, "primary");
saveBtn.type = "submit";
form.append(saveBtn);
form.addEventListener("submit", (e) => {
e.preventDefault();
const nm = nameIn.value.trim();
if (!nm) return;
saveBtn.disabled = true;
ctx.act(async () => {
try {
if (existing) {
await rpcHost(ctx, hid, { action: "bots.folders.update", folder_id: existing.id, name: nm, bot_ids: [...selBots], group_ids: [...selGroups] });
ctx.toast?.(t("Folder updated"));
} else {
await rpcHost(ctx, hid, { action: "bots.folders.create", name: nm, bot_ids: [...selBots], group_ids: [...selGroups] });
ctx.toast?.(t("Folder created"));
}
if (!sheetSignal?.aborted) ctx.closeSheet?.();
await load(true);
} finally {
saveBtn.disabled = false;
}
});
});
body.append(form);
});
};
const openFolderMenu = (f) => {
ctx.sheet(f.name, [
{ label: t("Rename / edit folder"), action: () => openFolderSheet(f) },
{
label: t("Delete folder"),
danger: true,
action: async () => {
await rpcHost(ctx, f._hostId ?? null, { action: "bots.folders.delete", folder_id: f.id });
ctx.toast?.(t("Folder deleted"));
await load(true);
},
},
], t("Deleting a folder keeps all bots and groups."));
};
const openMoveToFolderSheet = (kind, targetId, hid, label) => {
const hostFolders = folders.filter((f) => (f._hostId ?? null) === (hid ?? null));
if (!hostFolders.length) {
ctx.sheet(t("Move to folder"), [{ label: t("New folder"), primary: true, action: () => openFolderSheet(null) }], label);
return;
}
const moveTo = async (destFolderId) => {
const field = kind === "group" ? "group_ids" : "bot_ids";
for (const f of hostFolders) {
const cur = Array.isArray(f[field]) ? f[field] : [];
const has = cur.includes(targetId);
if (f.id === destFolderId && !has) {
await rpcHost(ctx, hid, { action: "bots.folders.update", folder_id: f.id, [field]: [...cur, targetId] });
} else if (f.id !== destFolderId && has) {
await rpcHost(ctx, hid, { action: "bots.folders.update", folder_id: f.id, [field]: cur.filter((x) => x !== targetId) });
}
}
ctx.toast?.(t("Moved"));
await load(true);
};
ctx.sheet(t("Move to folder"), [
...hostFolders.map((f) => ({ label: f.name, action: () => moveTo(f.id) })),
{ label: t("Remove from folder"), action: () => moveTo(null) },
], label);
};
function draw() {
if (ctx.signal.aborted) return;
const anchor = captureAnchor(list, ".orca-bot-row,.bots-section");
const hosts = filteredHosts();
const isLegacyOnly = hosts.length > 0 && !!M.legacyNoBots?.(hosts);
newBtn.disabled = !ready();
refreshBtn.disabled = loading || !ready();
const nodes = [];
const groupOpen = !!(activeGroupId && groupView);
const isGroupView = groupOpen || Boolean(activeGroupId && !groupView && groupFailure) || Boolean(ctx.route?.groupId && activeGroupId);
header.hidden = isGroupView;
screen.classList.toggle("is-group-open", isGroupView);
list.classList.toggle("is-group-open", isGroupView);
if (!ready() && !isLegacyOnly && !isGroupView) nodes.push(el("p", t("Reconnect to manage bots."), "muted bots-offline-hint"));
if (failure) nodes.push(el("p", failure, "account-error"));
if (groupOpen) {
nodes.push(renderGroupPanel());
} else if (activeGroupId && !groupView && groupFailure) {
const errCard = el("section", undefined, `bot-group-panel bot-group-promoted${ctx.route?.groupId ? " is-group-route" : ""}`);
const errHead = el("div", undefined, "bot-group-promoted-head");
const errBack = button(
t("Back to bots"),
() => {
clearActiveGroup();
if (ctx.route?.groupId) {
if (ctx.backTo) ctx.backTo("/bots");
else ctx.go("/bots");
return;
}
draw();
},
"icon-button bot-group-back",
"back",
);
errHead.append(errBack, el("strong", t("Group chats")));
const retryBtn = button(
t("Retry"),
async () => {
groupFailure = null;
draw();
try {
await loadGroup(activeGroupId, activeThreadId, activeGroupHost);
} catch (err) {
if (!ctx.signal.aborted) {
groupFailure = safeMsg(err, t);
draw();
}
}
},
"primary small",
);
retryBtn.disabled = !ready();
const errBody = el("div", undefined, "bots-empty-card inset-group");
errBody.append(el("p", groupFailure, "account-error"), retryBtn);
errCard.append(errHead, errBody);
nodes.push(errCard);
} else if (loading && ((activeGroupId && !groupView) || (!bots.length && !groups.length)) && !isLegacyOnly) {
const loadingBox = el("div", undefined, "account-placeholder");
loadingBox.append(el("span", undefined, "spinner"), el("p", t("Loading bots…")));
nodes.push(loadingBox);
} else if (isLegacyOnly) {
const legacyBox = el("div", undefined, "bots-empty-card inset-group");
legacyBox.append(el("p", t("Update Krill desktop to use Bots."), "empty"));
nodes.push(legacyBox);
} else if (!bots.length && !groups.length) {
const emptyBox = el("div", undefined, "bots-empty-card inset-group");
const createBtn = button(t("Create Bot"), () => openCreateBotSheet(ctx, t, () => load(true), botHosts(), { bots }), "primary");
createBtn.disabled = !ready();
emptyBox.append(el("p", t("No bots yet."), "empty"), createBtn);
nodes.push(emptyBox);
} else {
const now = Date.now();
const sortedBots = sortBotsForDisplay(bots, items, botSessions);
const showDev = multiHost();
const openItemsByBot = new Map();
const workingItemsByBot = new Map();
for (const it of items) {
if (!it?.owner_bot_id || isActivelySnoozed(it, now)) continue;
const k = `${it._hostId ?? ""}\0${it.owner_bot_id}`;
if (it.status === "needs_you") openItemsByBot.set(k, (openItemsByBot.get(k) || 0) + 1);
else if (it.status === "working") workingItemsByBot.set(k, (workingItemsByBot.get(k) || 0) + 1);
}
const pendingAccessByBot = new Map();
for (const r of requests) {
if (r?.status !== "pending" || !r.bot_id) continue;
const k = `${r._hostId ?? ""}\0${r.bot_id}`;
let arr = pendingAccessByBot.get(k);
if (!arr) { arr = []; pendingAccessByBot.set(k, arr); }
arr.push(r);
}
const botErrorsByBot = new Map();
for (const s of statuses) {
if (!s?.bot_id || !s.enabled || s.state !== "error") continue;
const k = `${s._hostId ?? ""}\0${s.bot_id}`;
botErrorsByBot.set(k, (botErrorsByBot.get(k) || 0) + 1);
}
const sessionsByBot = new Map();
for (const s of botSessions) {
if (!s?.bot_id) continue;
const k = `${s._hostId ?? ""}\0${s.bot_id}`;
let arr = sessionsByBot.get(k);
if (!arr) { arr = []; sessionsByBot.set(k, arr); }
arr.push(s);
}
const rowNodes = [];
const liveBotKeys = new Set();
const liveGroupKeys = new Set();
const botNeedsByKey = new Map();
for (const bot of sortedBots) {
const botHost = bot._hostId ?? null;
const rowKey = `${botHost ?? ""}\0${bot.id}`;
liveBotKeys.add(rowKey);
const openItems = openItemsByBot.get(rowKey) || 0;
const pendingAccess = pendingAccessByBot.get(rowKey) || [];
const needsCount = openItems + pendingAccess.length;
botNeedsByKey.set(rowKey, needsCount);
const botErrors = botErrorsByBot.get(rowKey) || 0;
const botAllSessions = sessionsByBot.get(rowKey) || [];
const sessionErrors = botAllSessions.filter((s) => Boolean(s.last_error));
const liveSessions = botAllSessions.filter((s) => isReadyBotSession(s));
const workingSessions = liveSessions.filter((s) => s.working).length;
const workingItems = workingItemsByBot.get(rowKey) || 0;
const workingCount = Math.max(workingSessions, workingItems);
const avKey = bot._hostId ? `${bot._hostId}:${bot.id}` : bot.id;
const avInfo = avatars.get(avKey);
const avSig = avatarSig(bot, avInfo);
let entry = hubBotRows.get(rowKey);
if (!entry) {
const row = button("", () => openBotDetail(ctx, entry.bot.id, entry.bot._hostId, "chat"), "orca-bot-row");
ctx.longPress?.(row, () => openMoveToFolderSheet("bot", entry.bot.id, entry.bot._hostId ?? null, entry.bot.name));
row.addEventListener("contextmenu", (e) => { e.preventDefault(); openMoveToFolderSheet("bot", entry.bot.id, entry.bot._hostId ?? null, entry.bot.name); });
const avWrap = el("span", undefined, "orca-bot-avatar-wrap");
const dotEl = el("span", undefined, "orca-bot-dot");
const main = el("span", undefined, "orca-bot-main");
const titleRow = el("span", undefined, "orca-bot-title-row");
const nameEl = el("span", "", "orca-bot-name");
const trailing = el("span", undefined, "orca-bot-trailing");
const needsInd = el("span", undefined, "orca-bot-needs");
needsInd.setAttribute("aria-hidden", "true");
const needsCountEl = el("span", "", "orca-bot-needs-count");
needsInd.append(el("span", undefined, "orca-bot-needs-dot"), needsCountEl);
const devBadge = el("span", "", "device-badge");
const chevron = ctx.icon("chevronRight");
titleRow.append(nameEl, trailing);
const subRow = el("span", undefined, "orca-bot-sub-row");
const previewEl = el("span", "", "orca-bot-preview");
const hintEl = el("span", "", "orca-bot-hint");
main.append(titleRow, subRow);
row.append(avWrap, main);
entry = { bot, row, avWrap, avatarNode: null, avatarSig: null, dotEl, nameEl, trailing, needsInd, needsCountEl, devBadge, chevron, subRow, previewEl, hintEl };
hubBotRows.set(rowKey, entry);
}
entry.bot = bot;
const rowCls = `orca-bot-row${bot.paused ? " dimmed" : ""}`;
if (entry.row.className !== rowCls) entry.row.className = rowCls;
if (entry.row.dataset.botId !== bot.id) entry.row.dataset.botId = bot.id;
if (bot._hostId) {
if (entry.row.dataset.host !== bot._hostId) entry.row.dataset.host = bot._hostId;
} else if (entry.row.dataset.host !== undefined) {
delete entry.row.dataset.host;
}
if (entry.avatarSig !== avSig) {
const avatar = renderAvatar(el, bot, avInfo);
avatar.classList.add("orca-bot-avatar");
entry.avatarNode = avatar;
entry.avatarSig = avSig;
}
const dotKind = !bot.paused
? (botErrors > 0 || sessionErrors.length > 0 ? "blocked" : needsCount > 0 ? "waiting" : workingCount > 0 ? "working" : null)
: null;
if (dotKind) {
const dotCls = `orca-bot-dot ${dotKind}`;
if (entry.dotEl.className !== dotCls) entry.dotEl.className = dotCls;
sync(entry.avWrap, [entry.avatarNode, entry.dotEl]);
} else {
sync(entry.avWrap, [entry.avatarNode]);
}
text(entry.nameEl, bot.name);
const nameCls = `orca-bot-name${needsCount > 0 ? " has-needs" : ""}`;
if (entry.nameEl.className !== nameCls) entry.nameEl.className = nameCls;
const trailingNodes = [];
if (needsCount > 0) {
text(entry.needsCountEl, needsCount > 99 ? "99+" : String(needsCount));
trailingNodes.push(entry.needsInd);
}
if (showDev && bot._hostName) {
text(entry.devBadge, bot._hostName);
trailingNodes.push(entry.devBadge);
}
trailingNodes.push(entry.chevron);
sync(entry.trailing, trailingNodes);
let previewText;
let previewTone = "";
if (bot.paused) {
previewText = t("Paused");
} else if (botErrors > 0) {
previewText = t("Connector error");
previewTone = " is-error";
} else if (sessionErrors.length > 0) {
previewText = sessionErrors[0].last_error ? safeMsg(sessionErrors[0].last_error, t) : t("Error");
previewTone = " is-error";
} else if (pendingAccess.length > 0) {
const sender = pendingAccess[0].sender_name || pendingAccess[0].sender_id || t("Someone");
previewText = t("{0} asked for access", sender);
previewTone = " is-waiting";
} else if (openItems > 0) {
previewText = openItems === 1 ? t("1 needs you") : t("{0} needs you", openItems);
previewTone = " is-waiting";
} else if (workingCount > 0) {
previewText = workingCount === 1 ? t("Working") : t("{0} working", workingCount);
} else {
const latestMsg = botAllSessions.reduce((best, s) => {
const msg = String(s.last_message || "").trim();
if (!msg) return best;
const ts = Number(s.last_activity_at_ms || s.created_at_ms || 0);
return !best || ts > best.ts ? { msg, ts } : best;
}, null)?.msg;
previewText = latestMsg || bot.description || t("Idle");
}
text(entry.previewEl, previewText);
const prevCls = `orca-bot-preview${previewTone}`;
if (entry.previewEl.className !== prevCls) entry.previewEl.className = prevCls;
const showHint = !bot.paused && workingCount === 0 && liveSessions.length > 0;
if (showHint) {
text(entry.hintEl, liveSessions.length === 1 ? t("1 chat") : t("{0} chats", liveSessions.length));
sync(entry.subRow, [entry.previewEl, entry.hintEl]);
} else {
sync(entry.subRow, [entry.previewEl]);
}
const aria = [bot.name, previewText, showDev && bot._hostName ? bot._hostName : null].filter(Boolean).join(" · ");
if (entry.row.getAttribute("aria-label") !== aria) entry.row.setAttribute("aria-label", aria);
rowNodes.push(entry.row);
}
for (const g of groups) {
const gKey = `${g._hostId ?? ""}\0${g.id}`;
liveGroupKeys.add(gKey);
let entry = hubGroupRows.get(gKey);
if (!entry) {
const row = button("", () => openGroupChat(entry.group.id, entry.group._hostId ?? null), "orca-bot-row orca-group-row");
ctx.longPress?.(row, () => openMoveToFolderSheet("group", entry.group.id, entry.group._hostId ?? null, entry.group.name));
row.addEventListener("contextmenu", (e) => { e.preventDefault(); openMoveToFolderSheet("group", entry.group.id, entry.group._hostId ?? null, entry.group.name); });
const avWrap = el("span", undefined, "orca-bot-avatar-wrap");
const av = el("span", undefined, "bot-avatar orca-bot-avatar bot-group-avatar");
av.append(ctx.icon("chat"));
avWrap.append(av);
const main = el("span", undefined, "orca-bot-main");
const titleRow = el("span", undefined, "orca-bot-title-row");
const nameEl = el("span", "", "orca-bot-name");
const trailing = el("span", undefined, "orca-bot-trailing");
const devBadge = el("span", "", "device-badge");
const chevron = ctx.icon("chevronRight");
titleRow.append(nameEl, trailing);
const subRow = el("span", undefined, "orca-bot-sub-row");
const previewEl = el("span", "", "orca-bot-preview");
subRow.append(previewEl);
main.append(titleRow, subRow);
row.append(avWrap, main);
entry = { group: g, row, nameEl, trailing, devBadge, chevron, previewEl };
hubGroupRows.set(gKey, entry);
}
entry.group = g;
if (entry.row.dataset.groupId !== g.id) entry.row.dataset.groupId = g.id;
if (g._hostId) {
if (entry.row.dataset.host !== g._hostId) entry.row.dataset.host = g._hostId;
} else if (entry.row.dataset.host !== undefined) {
delete entry.row.dataset.host;
}
text(entry.nameEl, g.name);
const gTrailing = [];
if (showDev && g._hostName) {
text(entry.devBadge, g._hostName);
gTrailing.push(entry.devBadge);
}
gTrailing.push(entry.chevron);
sync(entry.trailing, gTrailing);
const sub = (g.bot_ids || []).map((id) => botDisplayName(bots, id, g._hostId)).join(", ") || g.description || t("Group chats");
text(entry.previewEl, sub);
const aria = [g.name, sub, showDev && g._hostName ? g._hostName : null].filter(Boolean).join(" · ");
if (entry.row.getAttribute("aria-label") !== aria) entry.row.setAttribute("aria-label", aria);
rowNodes.push(entry.row);
}
const botRowByKey = new Map();
for (const b of sortedBots) {
const bh = b._hostId ?? null;
const rk = `${bh ?? ""}\0${b.id}`;
const e = hubBotRows.get(rk);
if (e) botRowByKey.set(rk, e.row);
}
const groupRowByKey = new Map();
for (const g of groups) {
const rk = `${g._hostId ?? ""}\0${g.id}`;
const e = hubGroupRows.get(rk);
if (e) groupRowByKey.set(rk, e.row);
}
const claimedBots = new Set();
const claimedGroups = new Set();
const liveFolderKeys = new Set();
if (folders.length > 0) {
for (const f of folders) {
const fh = f._hostId ?? null;
const fk = folderKey(f);
liveFolderKeys.add(fk);
const fRows = [];
let fNeeds = 0;
for (const bid of f.bot_ids || []) {
const rk = `${fh ?? ""}\0${bid}`;
const r = botRowByKey.get(rk);
if (r && !claimedBots.has(rk)) {
claimedBots.add(rk);
fRows.push(r);
fNeeds += botNeedsByKey.get(rk) || 0;
}
}
for (const gid of f.group_ids || []) {
const rk = `${fh ?? ""}\0${gid}`;
const r = groupRowByKey.get(rk);
if (r && !claimedGroups.has(rk)) {
claimedGroups.add(rk);
fRows.push(r);
}
}
const collapsed = isFolderCollapsed(f);
let fe = hubFolderSections.get(fk);
if (!fe) {
const sec = el("section", undefined, "bot-folder-section");
const head = el("div", undefined, "bot-folder-header");
const toggle = button("", () => toggleFolderCollapsed(fe.folder), "bot-folder-toggle");
const chevOpen = ctx.icon("chevronDown");
const chevClosed = ctx.icon("chevronRight");
const folderIcon = ctx.icon("folder");
const nameEl = el("strong", "", "bot-folder-name");
const countEl = el("small", "", "muted bot-folder-count");
const needsEl = el("span", undefined, "orca-bot-needs");
const needsCountEl = el("span", "", "orca-bot-needs-count");
needsEl.append(el("span", undefined, "orca-bot-needs-dot"), needsCountEl);
const fMenu = button(t("Folder actions"), () => openFolderMenu(fe.folder), "icon-button bot-folder-menu", "more");
head.append(toggle, fMenu);
const body = el("div", undefined, "inset-group orca-bots-list bot-folder-body");
const emptyEl = el("p", t("Empty folder"), "muted bot-folder-empty");
fe = { folder: f, sec, head, toggle, chevOpen, chevClosed, folderIcon, nameEl, countEl, needsEl, needsCountEl, body, emptyEl };
hubFolderSections.set(fk, fe);
}
fe.folder = f;
const secCls = `bot-folder-section${collapsed ? " is-collapsed" : ""}`;
if (fe.sec.className !== secCls) fe.sec.className = secCls;
if (fe.sec.dataset.folderId !== f.id) fe.sec.dataset.folderId = f.id;
fe.toggle.setAttribute("aria-expanded", String(!collapsed));
fe.toggle.setAttribute("aria-label", `${f.name} (${fRows.length})`);
text(fe.nameEl, f.name);
text(fe.countEl, String(fRows.length));
const toggleNodes = [collapsed ? fe.chevClosed : fe.chevOpen, fe.folderIcon, fe.nameEl, fe.countEl];
if (fNeeds > 0) {
text(fe.needsCountEl, fNeeds > 99 ? "99+" : String(fNeeds));
toggleNodes.push(fe.needsEl);
}
sync(fe.toggle, toggleNodes);
if (!collapsed) {
sync(fe.body, fRows.length ? fRows : [fe.emptyEl]);
sync(fe.sec, [fe.head, fe.body]);
} else {
sync(fe.sec, [fe.head]);
}
nodes.push(fe.sec);
}
}
for (const [fk, fe] of hubFolderSections) {
if (!liveFolderKeys.has(fk)) {
fe.sec.remove();
hubFolderSections.delete(fk);
}
}
const unfolderedRows = [];
for (const b of sortedBots) {
const rk = `${b._hostId ?? ""}\0${b.id}`;
if (!claimedBots.has(rk) && botRowByKey.get(rk)) unfolderedRows.push(botRowByKey.get(rk));
}
for (const g of groups) {
const rk = `${g._hostId ?? ""}\0${g.id}`;
if (!claimedGroups.has(rk) && groupRowByKey.get(rk)) unfolderedRows.push(groupRowByKey.get(rk));
}
sync(hubGroupBox, unfolderedRows);
for (const [k, entry] of hubBotRows) {
if (!liveBotKeys.has(k)) {
entry.row.remove();
hubBotRows.delete(k);
}
}
for (const [k, entry] of hubGroupRows) {
if (!liveGroupKeys.has(k)) {
entry.row.remove();
hubGroupRows.delete(k);
}
}
if (unfolderedRows.length || !folders.length) nodes.push(hubGroupBox);
if (botsCursors.size > 0) {
const more = button(t("Load more"), loadMoreBots, "secondary");
more.disabled = !ready();
nodes.push(more);
}
}
sync(list, nodes);
restoreAnchor(list, anchor);
}
hydrateHubFromCache();
lastSnapSig = botSnapSig();
load();
return {
update() {
const nextSig = hostSig();
const nextSnap = botSnapSig();
if (nextSig !== lastHostSig) {
lastSnapSig = nextSnap;
load(false);
} else {
if (nextSnap !== lastSnapSig) {
lastSnapSig = nextSnap;
scheduleSnapRefresh();
}
draw();
}
},
};
};
function mountBotDetail(root, ctx, t, botId, ready) {
const { el, button } = ctx;
const screen = el("section", undefined, "details bots bot-detail bot-workspace screen");
const header = ctx.header(
botId,
"/bots",
() => (ctx.backTo ? ctx.backTo("/bots") : ctx.go("/bots")),
{ raw: true },
);
header.classList.add("bot-session-header");
const h1 = header.querySelector("h1");
const headerCopy = header.querySelector(".header-copy");
const headerAvatarSlot = el("span", undefined, "bot-header-avatar");
const headerCopyStack = el("div", undefined, "bot-header-copy-stack");
const headerTitleRow = el("span", undefined, "bot-header-title-row");
if (h1) headerTitleRow.append(headerAvatarSlot, h1);
const headerTitleBtn = button("", () => openBotSwitcherSheet(), "bot-header-title-btn");
headerTitleBtn.setAttribute("aria-label", `${botId} · ${t("Switch bot")}`);
headerTitleBtn.append(headerTitleRow);
let headerHasActiveWork = false;
const headerMetaBtn = button("", () => {
if (headerHasActiveWork) openBotPanelSheet("items");
}, "bot-header-meta-btn");
const headerMetaRow = el("span", undefined, "bot-header-meta-row");
const headerMetaDot = el("span", undefined, "status-dot unknown bot-header-meta-dot");
headerMetaDot.setAttribute("aria-hidden", "true");
const headerSub = el("small", "", "header-sub");
const headerMetaChevron = el("span", "›", "bot-header-meta-chevron");
headerMetaChevron.setAttribute("aria-hidden", "true");
headerMetaChevron.hidden = true;
headerMetaRow.append(headerMetaDot, headerSub, headerMetaChevron);
headerMetaBtn.append(headerMetaRow);
headerCopyStack.append(headerTitleBtn, headerMetaBtn);
headerCopy?.replaceChildren(headerCopyStack);
const moreBtn = button(t("More actions"), () => openBotMoreSheet(), "icon-button bot-more-btn", "more");
moreBtn.dataset.botMoreTrigger = "true";
header.append(moreBtn);
// One tap between chat, work, automations and settings. The open sheet is modal, so it carries its own bar.
const [mainNav, panelNav] = [openBotPanelSheet, openBotTab].map((open, inSheet) => {
const bar = el("nav", undefined, "bot-nav"), tabs = {};
bar.setAttribute("aria-label", t("Bot menu"));
for (const [id, label, glyph] of [["chat", "Chat", "chat"], ["items", "Work", "listChecks"], ["automations", "Automations", "zap"], ["settings", "Settings", "settings"]]) {
const b = (tabs[id] = button(t(label), () => (id === "chat" ? ctx.closeSheet?.() : open(id)), "bot-nav-btn"));
const wrap = el("span", undefined, "tab-icon-wrap");
wrap.append(ctx.icon(glyph));
b.replaceChildren(wrap, el("span", t(label), "tab-label"));
b.dataset.botTab = id;
bar.append(b);
}
const badge = el("span", "", "tab-badge bot-nav-badge");
badge.setAttribute("aria-hidden", "true");
tabs.items.children[0].append(badge);
const autoBadge = el("span", "", "tab-badge bot-nav-badge");
autoBadge.setAttribute("aria-hidden", "true");
autoBadge.hidden = true;
tabs.automations.children[0].append(autoBadge);
if (!inSheet) {
tabs.items.classList.add("bot-panel-btn");
tabs.items.dataset.botPanelTrigger = "true";
}
return { bar, tabs, badge, autoBadge };
});
const offerStrip = el("div", undefined, "bot-offer-strip");
// Orca 1.4.274 MobileSessionTabBar (single 44px bar, shown only when >=1 live session)
const sessionTabBar = el("nav", undefined, "bot-session-tabbar");
sessionTabBar.setAttribute("aria-label", t("Sessions"));
const tabCell = el("div", undefined, "bot-tab-cell");
let swipeEndedAt = 0;
const tabPressBtn = button(
"",
() => {
if (Date.now() - swipeEndedAt < 400) return;
const cur = currentDisplayedSession()?.sess;
if (cur) openSessionActionSheet(cur);
},
"bot-tab-press",
);
const tabContent = el("span", undefined, "bot-tab-content");
const tabStatusDot = el("span", undefined, "status-dot connected");
tabStatusDot.setAttribute("aria-hidden", "true");
const tabTitleEl = el("span", "", "bot-tab-title");
tabContent.append(tabStatusDot, tabTitleEl);
tabPressBtn.append(tabContent);
tabCell.append(tabPressBtn);
let swipeStartX = 0;
let swipeStartY = 0;
let swipeStartTime = 0;
let swipeDx = 0;
let swipeLocked = false;
let swipeDragging = false;
const resetSwipeStyle = () => {
tabContent.style.transform = "";
tabContent.style.opacity = "";
};
tabCell.addEventListener(
"touchstart",
(e) => {
const touch = e.touches?.[0];
if (!touch || e.touches.length !== 1) return;
swipeStartX = touch.clientX;
swipeStartY = touch.clientY;
swipeStartTime = Date.now();
swipeDx = 0;
swipeLocked = false;
swipeDragging = false;
},
{ passive: true, signal: ctx.signal },
);
tabCell.addEventListener(
"touchmove",
(e) => {
const touch = e.touches?.[0];
if (!touch || e.touches.length !== 1) {
if (swipeDragging) finishSwipe(false);
return;
}
const live = liveBotSessions();
if (live.length <= 1) return;
const dx = touch.clientX - swipeStartX;
const dy = touch.clientY - swipeStartY;
if (!swipeLocked) {
if (Math.abs(dy) > 10 && Math.abs(dy) > Math.abs(dx)) {
swipeLocked = true;
swipeDragging = false;
return;
}
if (Math.abs(dx) > 16 && Math.abs(dx) > Math.abs(dy) * 1.5) {
swipeLocked = true;
swipeDragging = true;
}
}
if (!swipeDragging) return;
swipeDx = dx;
const idx = currentLiveSessionIndex(live);
const hasTarget = (dx > 0 && idx > 0) || (dx < 0 && idx >= 0 && idx < live.length - 1);
const width = Math.max(tabCell.clientWidth || 240, 1);
const rawOffset = hasTarget ? dx : dx * 0.25;
const offset = Math.max(-width, Math.min(width, rawOffset));
tabContent.style.transform = `translateX(${Math.round(offset)}px)`;
tabContent.style.opacity = String(Math.max(0.4, 1 - Math.min(Math.abs(offset) / width, 1) * 0.6));
},
{ passive: true, signal: ctx.signal },
);
const finishSwipe = (commit) => {
const wasDragging = swipeDragging;
const dx = swipeDx;
const dt = Math.max(1, Date.now() - swipeStartTime);
swipeDragging = false;
swipeLocked = false;
swipeDx = 0;
resetSwipeStyle();
if (!wasDragging) return;
swipeEndedAt = Date.now();
if (!commit) return;
const live = liveBotSessions();
if (live.length <= 1) return;
const idx = currentLiveSessionIndex(live);
const width = Math.max(tabCell.clientWidth || 240, 1);
const velocity = Math.abs(dx) / dt;
if (Math.abs(dx) > Math.max(48, width * 0.35) || velocity > 0.45) {
const nextIdx = dx > 0 ? idx - 1 : idx + 1;
if (nextIdx >= 0 && nextIdx < live.length) {
setActiveSession(live[nextIdx].session_id);
draw();
}
}
};
tabCell.addEventListener("touchend", () => finishSwipe(true), { passive: true, signal: ctx.signal });
tabCell.addEventListener("touchcancel", () => finishSwipe(false), { passive: true, signal: ctx.signal });
const tabCountBtn = button("", () => openSessionsListSheet(), "bot-tab-side-cell bot-tab-count-cell");
const tabCountBox = el("span", "1", "tab-count-box");
const tabCountAlert = el("span", undefined, "bot-tab-count-alert");
tabCountAlert.hidden = true;
tabCountAlert.setAttribute("aria-hidden", "true");
tabCountBtn.append(tabCountBox, tabCountAlert);
sessionTabBar.append(tabCell, tabCountBtn);
const statusNotice = el("div", undefined, "bot-chat-notices");
const chatStage = el("div", undefined, "bot-chat-stage");
screen.append(header, chatStage);
root.append(screen);
const routeSessionId = Number.isSafeInteger(Number(ctx.route?.sessionId)) && Number(ctx.route?.sessionId) > 0
? Number(ctx.route.sessionId)
: null;
const routeItemUid = ctx.route?.itemUid ? String(ctx.route.itemUid) : null;
let pendingRouteSid = routeSessionId;
let pendingScrollItemUid = routeItemUid;
let triedClosedForRouteItem = false;
const probedHosts = new Set();
const pendingTab = ctx.state?.ui?.botPendingTab || (routeItemUid ? "work" : ctx.route?.tab || null);
if (ctx.state?.ui) ctx.state.ui.botPendingTab = null;
let panelOpen = false;
let panelTab = "items";
const sending = new Map();
let answeredAt = 0;
let archivedChatView = false;
let workroomItemId = null;
let workroomItemSnapshot = null;
let workroomTab = "chat";
let workroomData = null;
let workroomStatus = "idle";
let workroomStopConfirm = false;
let workroomDeliveryNote = null;
let workroomFetchSeq = 0;
let wrFetchKey = "";
let wrFetchedAt = 0;
let wrPending = null;
let wrChoices = null;
let wrShowAll = false;
let wrMode = "";
let wrVoice = null;
const itemBusy = new Set();
const openFolds = new Set();
const wrFiles = new Map();
const wrSigs = new Map();
let bot = null;
let allBots = [];
let allItems = [];
let allGroups = [];
let allBotSessions = [];
let allRequests = [];
let allStatuses = [];
let items = [];
let itemsCursor = null;
let statuses = [];
let suggestions = [];
let offers = [];
let requests = [];
let upcoming = null;
let events = [];
let topics = [];
let tidyStatus = null;
let tidyBusy = false;
let toolsData = null;
let toolsLoaded = false;
let toolsLoading = false;
let botSessions = [];
let activeSessionId = routeSessionId;
let chatHandle = null, chatMountedSid = null, chatSig = "";
let chatStarting = false;
let chatRefusal = null;
let includeClosed = false;
let includeSnoozed = false;
let soulLoaded = false;
let soulLoading = false;
let soulText = "";
let memoryText = "";
let soulTruncated = false;
let memoryTruncated = false;
let docsError = null;
let allowMemoryDelete = false;
let loading = false;
let failure = null;
let loadSeq = 0, moreBusy = 0, moreSeq = 0;
let savedPanelScrollTop = 0;
let lastMarkedOpenedEventId = null;
const avatars = new Map();
const cardMap = new Map();
const busyOffers = new Set();
const busyConnectors = new Set();
let connectorsReloadBusy = false;
// Persistent Bot Panel Bottom Sheet containers so background load()/draw() preserves focus, drafts, and scroll.
const panelWrap = el("div", undefined, "bot-panel-sheet");
const panelBody = el("div", undefined, "bot-panel-body");
panelBody.addEventListener(
"scroll",
() => {
if (panelOpen) savedPanelScrollTop = panelBody.scrollTop || 0;
},
{ passive: true, signal: ctx.signal },
);
panelWrap.append(panelBody);
// Persistent, so background updates never recreate the inputs or break Korean IME composition.
const wrWrap = el("div", undefined, "bot-wr-view");
wrWrap.hidden = true;
const wrHdr = el("div", undefined, "bot-wr-hdr");
const wrBackBtn = button(t("List"), () => { closeWorkroomView(); renderBotPanel(); }, "text-button bot-wr-back", "back");
const wrTitleEl = el("strong", "", "bot-wr-title");
wrTitleEl.tabIndex = -1;
const wrCloseBtn = button(t("Close"), () => ctx.closeSheet?.(), "icon-button bot-wr-close", "close");
wrHdr.append(wrBackBtn, wrTitleEl, wrCloseBtn);
const wrGate = el("section", undefined, "bot-wr-gate");
const wrHero = el("section", undefined, "bot-wr-hero");
const wrTabs = el("div", undefined, "bot-seg-tabs bot-wr-tabs");
wrTabs.setAttribute("role", "tablist");
const wrTabButtons = new Map();
for (const [id, lbl] of [["chat", "Activity"], ["diff", "Changes & session"]]) {
const tb = button(t(lbl), () => {
workroomTab = id;
workroomStopConfirm = false;
wrScroll.scrollTop = Math.min(wrScroll.scrollTop, wrHero.offsetTop + wrHero.offsetHeight) || 0;
syncWorkroom();
}, "bot-seg-tab");
tb.dataset.workroomTab = id;
tb.setAttribute("role", "tab");
wrTabButtons.set(id, tb);
wrTabs.append(tb);
}
const wrTimeline = el("div", undefined, "bot-timeline");
const wrChanges = el("div", undefined, "bot-wr-changes");
const wrScroll = el("div", undefined, "bot-wr-content");
wrScroll.append(wrGate, wrHero, wrTabs, wrTimeline, wrChanges);
const wrNote = el("p", "", "bot-wr-note");
wrNote.setAttribute("role", "status");
const relabel = (b, text) => {
b.textContent = text;
b.setAttribute("aria-label", text);
};
const wrAct = (label, fn, cls, glyph) => button(t(label), () => fn(currentWorkroomItem()), cls || "secondary small", glyph);
const wrDoneBtn = wrAct("Done", (cur) => finishItem(cur, wrInput.value.trim()));
const wrReopenBtn = wrAct("Reopen", (cur) => updateItem(cur, { status: "working" }, "Item reopened"), "primary small");
const wrWaitBtn = wrAct("Mark waiting", () => setWrMode("wait"));
const wrQuoteBtn = wrAct("Quote in chat", (cur) => replyToItem(cur));
const wrMoreBtn = wrAct("More options", () => setWrMode("more"), "icon-button bot-wr-more", "more");
const wrActions = el("div", undefined, "bot-wr-actions");
wrActions.append(wrDoneBtn, wrReopenBtn, wrWaitBtn, wrQuoteBtn, wrMoreBtn);
const wrSnoozeBtn = wrAct("Snooze 4h", (cur) => {
const on = isActivelySnoozed(cur);
return updateItem(cur, { snoozed_until_ms: on ? "clear" : { set: Date.now() + 4 * 3600 * 1000 } }, on ? "Unsnooze" : "Snooze 4h");
});
const wrLinkBtn = wrAct("Add link", () => setWrMode("link"));
const wrMoveBtn = wrAct("Merge into chat", (cur) => rerouteItem(cur, wrMove(cur)), "text-button bot-fold-btn");
const wrCancelBtn = wrAct("Cancel item", (cur) => updateItem(cur, { status: "canceled" }, "Canceled"), "secondary small danger");
const wrMore = el("div", undefined, "bot-wr-actions");
wrMore.append(wrSnoozeBtn, wrLinkBtn, wrCancelBtn, wrAct("Back", () => setWrMode(""), "icon-button bot-wr-more", "close"));
const wrAux = el("form", undefined, "bot-wr-actions bot-wr-aux");
wrAux.noValidate = true;
const wrAuxInput = el("input");
wrAuxInput.type = "text";
wrAuxInput.dataset.autofocus = "false";
const wrAuxSave = button("", () => saveWrAux(), "primary small");
wrAux.append(wrAuxInput, wrAuxSave, wrAct("Back", () => setWrMode(""), "icon-button bot-wr-more", "close"));
wrAux.addEventListener("submit", (ev) => {
ev.preventDefault();
if (!ev.isComposing) ctx.act(saveWrAux);
});
const wrForm = el("form", undefined, "bot-item-form bot-wr-form");
const wrInput = el("textarea");
wrInput.rows = 1;
wrInput.dataset.autofocus = "false";
wrInput.addEventListener("input", () => {
const cur = currentWorkroomItem();
if (cur) setBotDraft(ctx, itemDraftKey(cur), wrInput.value);
sizeWrInput();
});
wrInput.addEventListener("focus", () => globalThis.MkKeyboard?.sync?.());
const wrSend = () => submitWorkroomFollowup();
const isWrComp = bindTextareaImeSubmit(wrInput, () => ctx.act(wrSend), ctx.signal);
wrForm.addEventListener("submit", (ev) => {
ev.preventDefault();
if (ev.isComposing || isWrComp()) return;
ctx.act(wrSend);
});
const wrSendBtn = button(t("Send"), wrSend, "icon-button primary bot-wr-send", "arrowUp");
wrForm.append(wrInput, wrSendBtn);
const wrDock = el("div", undefined, "bot-wr-dock");
wrDock.append(wrNote, wrActions, wrMore, wrAux, wrForm);
wrWrap.append(wrHdr, wrScroll, wrDock);
panelWrap.append(wrWrap, panelNav.bar);
// Persistent sections/inputs in Bot Panel so background draw() preserves focus, cursor, scroll, and drafts.
const accessCtrl = createAccessSection(ctx, t);
const itemSec = el("section", undefined, "bots-section");
itemSec.setAttribute("aria-label", t("Items"));
const addItemBtn = button("", openCreateItemSheet, "icon-button bot-item-add", "plus");
addItemBtn.setAttribute("aria-label", t("New Item"));
addItemBtn.title = t("New Item");
let itemStatusFilter = "all";
const itemFilterBar = el("div", undefined, "bot-item-filter-bar");
const itemStatusTabs = el("div", undefined, "bot-decision-options bot-item-status-tabs");
const statusFilterBtns = new Map();
for (const [key, label] of [["all", "All"], ...ITEM_GROUPS]) {
const b = button(t(label), () => {
itemStatusFilter = key;
userCollapsedExpanded = false;
expandedItemUid = null;
if (key === "done" && !includeClosed) {
includeClosed = true;
return load(true);
}
draw();
}, key === "all" ? "filter-chip active" : "filter-chip");
b.dataset.statusFilter = key;
b.setAttribute("aria-pressed", String(key === "all"));
statusFilterBtns.set(key, b);
itemStatusTabs.append(b);
}
const closedBtn = button(t("Include closed"), () => {
includeClosed = !includeClosed;
return load(true);
}, "filter-chip");
const snoozeBtn = button(t("Include snoozed"), () => {
includeSnoozed = !includeSnoozed;
return load(true);
}, "filter-chip");
itemStatusTabs.append(snoozeBtn, closedBtn);
itemFilterBar.append(itemStatusTabs, addItemBtn);
const itemsWrap = el("div", undefined, "bots-items-list");
const moreItemsBtn = button(t("Load more"), loadMoreItems, "secondary");
itemSec.append(itemFilterBar, itemsWrap);
const replyDetails = el("details", undefined, "bot-reply-fold");
replyDetails.append(el("summary", t("External reply"), "bot-reply-fold-summary"));
const replyBox = el("div", undefined, "inset-group bot-reply-card");
const activeHostId = () => resolveHostConn(ctx, null)?.id ?? null;
const detailHostDraftScope = () => activeHostId() || "local";
const replyDraftKey = () => `bot-reply:${detailHostDraftScope()}:${botId}`;
const replyForm = el("form", undefined, "bot-item-form");
const replyInput = el("textarea");
replyInput.rows = 2;
replyInput.placeholder = t("Send reply to latest linked external thread…");
replyInput.setAttribute("aria-label", t("External reply"));
replyInput.dataset.autofocus = "false";
let lastReplyDraftKey = replyDraftKey();
replyInput.value = ctx.state.drafts?.get?.(lastReplyDraftKey) || "";
replyInput.addEventListener("input", () => {
lastReplyDraftKey = replyDraftKey();
setBotDraft(ctx, lastReplyDraftKey, replyInput.value);
});
const submitReply = guardedAction(
async () => {
if (!ready()) return;
const text = replyInput.value.trim();
if (!text) throw Error(t("Enter a reply"));
replyVoice?.onSend?.(text);
await ctx.rpc({ action: "bots.reply", bot_id: botId, text });
if (ctx.signal.aborted) return;
replyInput.value = "";
deleteBotDraft(ctx, replyDraftKey());
ctx.toast?.(t("Reply posted"));
},
() => [replyBtn, replyInput],
() => !ready(),
);
const isReplyComposing = bindTextareaImeSubmit(replyInput, () => ctx.act(submitReply), ctx.signal);
const replyBtn = button(t("Send reply"), submitReply, "secondary small");
const replyControls = el("div", undefined, "bot-item-controls");
replyControls.append(replyBtn);
const replyVoice = M.voice?.attach?.(replyInput, replyControls, {
ctx,
targetKind: "bot_chat",
targetId: () => botId,
beforeNode: replyBtn,
});
replyForm.addEventListener("submit", (e) => {
e.preventDefault();
if (e.isComposing || isReplyComposing()) return;
ctx.act(submitReply);
});
replyForm.append(replyInput, replyControls);
replyBox.append(replyForm);
replyDetails.append(replyBox);
const docSec = el("section", undefined, "bots-section");
const docHead = el("div", undefined, "home-section-heading");
docHead.append(el("h2", t("Soul & Memory"), "section-title"));
const docErrBox = el("div", undefined, "inset-group bot-docs-error");
const docErrMsg = el("p", "", "account-error");
const docRetryBtn = button(t("Retry"), () => loadDocs(), "secondary small");
docErrBox.append(docErrMsg, docRetryBtn);
const docCard = el("div", undefined, "inset-group bot-docs-card");
const soulTruncBanner = el(
"p",
t("SOUL.md is too large to edit on mobile. Open Krill desktop to edit the full file."),
"account-error bot-doc-trunc-banner",
);
soulTruncBanner.hidden = true;
const soulArea = el("textarea");
soulArea.rows = 4;
soulArea.setAttribute("aria-label", t("Soul"));
soulArea.dataset.autofocus = "false";
soulArea.addEventListener("input", () => (soulText = soulArea.value));
const BOT_DOC_MAX_BYTES = 256 * 1024;
const utf8ByteLen = (s) => {
const str = String(s || "");
if (typeof TextEncoder !== "undefined") return new TextEncoder().encode(str).length;
try { return encodeURIComponent(str).replace(/%[0-9A-Fa-f]{2}/g, "x").length; } catch { return str.length * 3; }
};
const saveSoulAction = guardedAction(
async () => {
if (soulTruncated || utf8ByteLen(soulArea.value) > BOT_DOC_MAX_BYTES) {
throw Error(t("SOUL.md is too large to edit on mobile. Open Krill desktop to edit the full file."));
}
await ctx.rpc({ action: "bots.soul.set", bot_id: botId, content: soulArea.value });
ctx.toast?.(t("Soul saved"));
},
() => [saveSoul],
() => !ready() || soulTruncated,
);
const saveSoul = button(t("Save Soul"), saveSoulAction, "secondary small");
const memTruncBanner = el(
"p",
t("MEMORY.md is too large to edit on mobile. Open Krill desktop to edit the full file."),
"account-error bot-doc-trunc-banner",
);
memTruncBanner.hidden = true;
const memArea = el("textarea");
memArea.rows = 4;
memArea.setAttribute("aria-label", t("Memory"));
memArea.dataset.autofocus = "false";
memArea.addEventListener("input", () => (memoryText = memArea.value));
const delToggle = button(
t("Protect facts"),
() => {
allowMemoryDelete = !allowMemoryDelete;
draw();
},
"filter-chip",
);
const saveMemAction = guardedAction(
async () => {
if (memoryTruncated || utf8ByteLen(memArea.value) > BOT_DOC_MAX_BYTES) {
throw Error(t("MEMORY.md is too large to edit on mobile. Open Krill desktop to edit the full file."));
}
const res = await ctx.rpc({
action: "bots.memory.update",
bot_id: botId,
content: memArea.value,
allow_deletions: allowMemoryDelete,
});
if (ctx.signal.aborted) return;
memoryText = res?.content ?? memoryText;
if (memArea.value !== memoryText) memArea.value = memoryText;
const restored = (res?.restored_facts || []).length;
ctx.toast?.(restored ? t("Memory saved ({0} facts protected)", restored) : t("Memory saved"));
draw();
},
() => [saveMem],
() => !ready() || memoryTruncated,
);
const saveMem = button(t("Save Memory"), saveMemAction, "secondary small");
let docsSheetOpen = false;
let docsSheetBody = null;
let docsSheetScrollTop = 0;
let docsChildOpen = false;
let docsChildSeq = 0;
let docsReturnTab = "settings";
let docsReturnPanelScroll = 0;
let lastDocsExtrasSig = null;
const attachDocsReturn = (sheetSignal, opts) => {
if (!sheetSignal?.addEventListener) return;
const seq = ++docsChildSeq;
docsChildOpen = true;
const savedDocsTop = typeof opts?.docsScrollTop === "number" ? opts.docsScrollTop : docsSheetScrollTop;
const rTab = opts?.returnTab ?? docsReturnTab;
const rPanelTop = typeof opts?.returnPanelScroll === "number" ? opts.returnPanelScroll : docsReturnPanelScroll;
sheetSignal.addEventListener(
"abort",
() => {
if (seq === docsChildSeq) docsChildOpen = false;
Promise.resolve().then(() => {
if (ctx.signal.aborted || seq !== docsChildSeq || docsSheetOpen || docsChildOpen) return;
const dlg = globalThis.document?.querySelector?.("dialog.sheet");
if (dlg?.open) return;
openSoulMemorySheet({ preserveScroll: true, scrollTop: savedDocsTop, returnTab: rTab, returnPanelScroll: rPanelTop });
});
},
{ once: true },
);
};
const captureDocsReturn = () => {
if (!docsSheetOpen) return null;
docsSheetScrollTop = docsSheetBody?.scrollTop || 0;
return { docsScrollTop: docsSheetScrollTop, returnTab: docsReturnTab, returnPanelScroll: docsReturnPanelScroll };
};
const openMemoryHistorySheet = () => {
const fromDocs = captureDocsReturn();
const returnTab = fromDocs ? null : (panelOpen ? panelTab : null);
if (!fromDocs) snapshotPanelScroll();
const restoreScroll = savedPanelScrollTop;
if (fromDocs) docsChildOpen = true;
ctx.sheet(t("Memory history"), [], "MEMORY.md", (body, sheetSignal) => {
if (fromDocs) attachDocsReturn(sheetSignal, fromDocs);
else attachPanelReturn(sheetSignal, returnTab, () => true, restoreScroll);
const listBox = el("div", undefined, "inset-group bot-memory-history-list");
const loadHistory = async () => {
listBox.replaceChildren(el("p", t("Loading…"), "muted"));
try {
const res = await ctx.rpc({ action: "bots.memory.history", bot_id: botId, limit: 30 });
if (ctx.signal.aborted || sheetSignal?.aborted) return;
const entries = Array.isArray(res?.entries) ? res.entries : [];
if (!entries.length) {
listBox.replaceChildren(el("p", t("No memory history yet."), "empty"));
return;
}
listBox.replaceChildren();
for (const h of entries) {
const row = el("div", undefined, "bots-row");
const main = el("div", undefined, "bots-row-main");
const added = Array.isArray(h.added) ? h.added : [];
const removed = Array.isArray(h.removed) ? h.removed : [];
const summary = [added.length ? `+${added.length}` : "", removed.length ? `-${removed.length}` : "", h.action || ""].filter(Boolean).join(" · ");
main.append(
el("strong", `${formatTimestamp(h.timestamp_ms, t)} · ${h.actor || ""}`),
el("small", summary, "muted"),
);
for (const a of added.slice(0, 3)) main.append(el("small", `+ ${a}`, "chat-memory-line added"));
for (const r of removed.slice(0, 3)) main.append(el("small", `- ${r}`, "chat-memory-line removed"));
row.append(main);
if (h.undoable && !h.undone) {
const undoBtn = button(t("Undo"), async () => {
undoBtn.disabled = true;
try {
const uRes = await ctx.rpc({ action: "bots.memory.undo", bot_id: botId, entry_id: h.entry_id });
if (ctx.signal.aborted) return;
if (typeof uRes?.content === "string") {
memoryText = uRes.content;
memArea.value = memoryText;
}
ctx.toast?.(t("Memory restored"));
await loadHistory();
} finally {
if (!ctx.signal.aborted) undoBtn.disabled = false;
}
}, "secondary small");
row.append(undoBtn);
} else if (h.undone) {
row.append(el("span", t("Undone"), "muted"));
}
listBox.append(row);
}
} catch (err) {
if (!ctx.signal.aborted && !sheetSignal?.aborted) {
listBox.replaceChildren(el("p", safeMsg(err, t), "account-error"));
}
}
};
body.append(listBox);
loadHistory();
});
};
const openForgetFactSheet = () => {
const fromDocs = captureDocsReturn();
const returnTab = fromDocs ? null : (panelOpen ? panelTab : null);
if (!fromDocs) snapshotPanelScroll();
const restoreScroll = savedPanelScrollTop;
if (fromDocs) docsChildOpen = true;
ctx.sheet(t("Forget fact"), [], "MEMORY.md", (body, sheetSignal) => {
if (fromDocs) attachDocsReturn(sheetSignal, fromDocs);
else attachPanelReturn(sheetSignal, returnTab, () => true, restoreScroll);
const listBox = el("div", undefined, "inset-group bot-memory-facts-list");
const renderFacts = () => {
const facts = String(memoryText || "")
.split(/\r?\n/)
.map((l) => l.trim())
.filter((l) => /^[-*]\s+/.test(l))
.map((l) => l.replace(/^[-*]\s+/, "").trim())
.filter(Boolean);
listBox.replaceChildren();
if (!facts.length) {
listBox.append(el("p", t("No saved facts yet."), "empty"));
return;
}
for (const fact of facts) {
const row = el("div", undefined, "bots-row");
const main = el("div", undefined, "bots-row-main");
main.append(el("span", fact));
const forgetBtn = button(t("Forget"), async () => {
forgetBtn.disabled = true;
try {
const res = await ctx.rpc({ action: "bots.memory.forget", bot_id: botId, fact });
if (ctx.signal.aborted) return;
if (typeof res?.content === "string") {
memoryText = res.content;
memArea.value = memoryText;
}
ctx.toast?.(t("Fact forgotten"));
renderFacts();
} finally {
if (!ctx.signal.aborted) forgetBtn.disabled = false;
}
}, "secondary small danger");
row.append(main, forgetBtn);
listBox.append(row);
}
};
const customInput = el("input");
customInput.type = "text";
customInput.placeholder = t("Enter a fact to forget…");
customInput.setAttribute("aria-label", t("Forget fact"));
const customBtn = button(t("Forget"), async () => {
const val = customInput.value.trim();
if (!val) return;
customBtn.disabled = true;
try {
const res = await ctx.rpc({ action: "bots.memory.forget", bot_id: botId, fact: val });
if (ctx.signal.aborted) return;
if (typeof res?.content === "string") {
memoryText = res.content;
memArea.value = memoryText;
}
customInput.value = "";
ctx.toast?.(t("Fact forgotten"));
renderFacts();
} finally {
if (!ctx.signal.aborted) customBtn.disabled = false;
}
}, "secondary small danger");
const customForm = el("form", undefined, "bot-item-form");
customForm.addEventListener("submit", (e) => { e.preventDefault(); ctx.act(() => customBtn.click()); });
customForm.append(customInput, customBtn);
renderFacts();
body.append(listBox, customForm);
});
};
const extrasCard = el("div", undefined, "inset-group bot-memory-extras");
const openTopicSheet = async (topicName) => {
const fromDocs = captureDocsReturn();
const returnTab = fromDocs ? null : (panelOpen ? panelTab : null);
if (!fromDocs) snapshotPanelScroll();
const restoreScroll = savedPanelScrollTop;
let initial = "";
if (topicName) {
try {
const r = await ctx.rpc({ action: "bots.memory.topics.get", bot_id: botId, topic: topicName });
if (ctx.signal.aborted) return;
initial = r?.content || "";
} catch (err) {
if (!ctx.signal.aborted) ctx.toast?.(safeMsg(err, t));
return;
}
}
if (ctx.signal.aborted) return;
if (fromDocs) docsChildOpen = true;
ctx.sheet(t(topicName ? "Edit topic" : "New topic"), [], topicName ? `memory/${topicName}.md` : "memory/<topic>.md", (body, sheetSignal) => {
if (fromDocs) attachDocsReturn(sheetSignal, fromDocs);
else attachPanelReturn(sheetSignal, returnTab, () => true, restoreScroll);
const form = el("form", undefined, "bot-create-form");
const slugIn = el("input");
slugIn.type = "text";
slugIn.required = true;
slugIn.readOnly = Boolean(topicName);
slugIn.placeholder = "deploy-notes";
slugIn.value = topicName || "";
slugIn.setAttribute("aria-label", t("Topic name"));
const contentIn = el("textarea");
contentIn.rows = 6;
contentIn.value = initial;
contentIn.setAttribute("aria-label", t("Topic content"));
const saveBtn = button(t("Save"), () => {}, "primary");
saveBtn.type = "submit";
form.append(el("label", t("Topic name"), "sheet-field-label"), slugIn, el("label", t("Topic content"), "sheet-field-label"), contentIn, saveBtn);
form.addEventListener("submit", (e) => {
e.preventDefault();
const nm = slugIn.value.trim();
if (!nm) return;
saveBtn.disabled = true;
ctx.act(async () => {
try {
await ctx.rpc({ action: "bots.memory.topics.set", bot_id: botId, topic: nm, content: contentIn.value });
const listRes = await ctx.rpc({ action: "bots.memory.topics.list", bot_id: botId }).catch(() => null);
if (Array.isArray(listRes?.topics)) topics = listRes.topics;
ctx.toast?.(t("Topic saved"));
if (!sheetSignal?.aborted) ctx.closeSheet?.();
if (docsSheetOpen) renderDocsSheet();
} finally {
saveBtn.disabled = false;
}
});
});
body.append(form);
});
};
const memHistoryBtn = button(t("Memory history"), openMemoryHistorySheet, "ghost small");
const memForgetBtn = button(t("Forget fact"), openForgetFactSheet, "ghost small");
const memActionsRow = el("div", undefined, "bot-decision-options");
memActionsRow.append(delToggle, saveMem, memHistoryBtn, memForgetBtn);
const loadDocsBtn = button(t("Load"), () => loadDocs(), "filter-chip");
docHead.append(loadDocsBtn);
docCard.append(
el("label", "SOUL.md", "sheet-field-label"),
soulTruncBanner,
soulArea,
saveSoul,
el("label", "MEMORY.md", "sheet-field-label"),
memTruncBanner,
memArea,
memActionsRow,
);
docSec.append(docHead);
function liveBotSessions() {
return sortBotSessions(botSessions).filter((s) => isReadyBotSession(s) && isUserBotChat(s));
}
function dormantUserChats() {
return sortBotSessions(botSessions)
.filter((s) => !isReadyBotSession(s) && Number(s.session_id) > 0 && isUserBotChat(s))
.slice(0, 12);
}
function currentLiveSessionIndex(live = liveBotSessions()) {
const idx = live.findIndex((s) => Number(s.session_id) === Number(activeSessionId));
return idx >= 0 ? idx : live.length ? 0 : -1;
}
function currentDisplayedSession(live = liveBotSessions()) {
const curSid = Number(activeSessionId);
const hasCur = Number.isSafeInteger(curSid) && curSid > 0;
if (hasCur) {
const liveIdx = live.findIndex((s) => Number(s.session_id) === curSid);
if (liveIdx >= 0) return { sess: live[liveIdx], live: true, idx: liveIdx };
const dormant = botSessions.find((s) => Number(s.session_id) === curSid);
if (dormant || isBotSessionExited(curSid)) {
return {
sess: dormant || { session_id: curSid, bot_id: botId, live: false, working: false, kind: "chat" },
live: false,
idx: -1,
};
}
}
if (live.length) return { sess: live[0], live: true, idx: 0 };
return null;
}
function pendingOffers() {
return (offers || []).filter((o) => o && !o.dismissed && !o.created);
}
function maxItemEventId() {
let maxId = 0;
for (const it of items || []) {
for (const ev of it?.events || []) {
const n = Number(ev?.id || 0);
if (Number.isSafeInteger(n) && n > maxId) maxId = n;
}
}
return maxId > 0 ? String(maxId) : null;
}
function markItemsOpenedIfNeeded() {
if (!ready() || !bot || !items.length) return;
const maxEv = maxItemEventId();
const marker = maxEv || `items:${items.length}`;
if (lastMarkedOpenedEventId === marker) return;
lastMarkedOpenedEventId = marker;
rpcHost(ctx, activeHostId(), {
action: "bots.items.mark_opened",
bot_id: botId,
...(maxEv ? { up_to_event_id: maxEv } : {}),
}).catch(() => {});
}
function setActiveSession(sid) {
const num = Number(sid);
if (!Number.isSafeInteger(num) || num <= 0) return;
activeSessionId = num;
const bucket = botsCacheBucket(ctx, activeHostId());
bucket.activeSessions.set(botId, num);
saveBotsSeed(bucket);
}
function goHomeChat() {
const liveHome = liveBotSessions().find(isHomeBotSession);
if (liveHome) {
setActiveSession(liveHome.session_id);
draw();
return;
}
return startOrOpenBotChat(undefined);
}
function sessionTabLabel(sess, idx, live = liveBotSessions()) {
const homeCount = (Array.isArray(live) ? live : []).filter((s) => isHomeBotSession(s)).length;
const formatHome = () => {
if (homeCount <= 1) return t("Home Chat");
const rawLbl = String(sess?.label || "").trim();
if (rawLbl && !/^home$/i.test(rawLbl) && rawLbl !== t("Home Chat")) {
return `${t("Home Chat")} · ${rawLbl}`;
}
return `${t("Home Chat")} #${Number(sess?.session_id)}`;
};
if (sess?.kind) {
return sess.kind === "home" ? formatHome() : sess.label || `#${Number(sess.session_id)}`;
}
if (isHomeBotSession(sess) || (idx === 0 && isUserBotChat(sess))) {
return formatHome();
}
return sess?.label || `#${Number(sess?.session_id)}`;
}
const liveItems = (group) => items.filter((i) => itemGroup(i.status) === group && !isActivelySnoozed(i));
const currentNeedsCount = () => liveItems("needs_you").length + requests.filter((r) => r.status === "pending").length;
let firstChatVoice = null;
let firstChatControls = null;
function cleanupFirstChatVoice() {
if (firstChatVoice) {
firstChatVoice.cleanup?.();
firstChatVoice = null;
}
firstChatControls = null;
}
function syncFirstChatBusy() {
if (!firstChatControls) return;
const dis = !ready() || chatStarting;
const lbl = t(chatStarting ? "Starting chat…" : "Start chat");
firstChatControls.startBtn.setAttribute("aria-label", lbl);
firstChatControls.startBtn.title = lbl;
firstChatControls.startBtn.dataset.busy = chatStarting ? "true" : "false";
firstChatControls.startBtn.disabled = dis;
firstChatControls.input.disabled = dis;
if (firstChatControls.pill) firstChatControls.pill.disabled = dis;
firstChatControls.voice?.setDisabled?.(dis);
}
function unmountChat(keepFirstChat = false) {
if (!keepFirstChat) cleanupFirstChatVoice();
if (chatHandle) {
chatHandle.unmount?.();
chatHandle = null;
}
chatMountedSid = null;
chatSig = "";
}
let detailSnapRefreshTimer = null;
function scheduleDetailSnapRefresh() {
if (ctx.signal.aborted || detailSnapRefreshTimer) return;
detailSnapRefreshTimer = setTimeout(() => {
detailSnapRefreshTimer = null;
if (!ctx.signal.aborted && !loading && ready()) load(false);
}, 300);
detailSnapRefreshTimer?.unref?.();
}
function isBotSessionExited(wantSid) {
if (!Number.isSafeInteger(wantSid) || wantSid <= 0) return false;
const s = botSessions.find((x) => Number(x.session_id) === wantSid);
const cachedState = ctx.state.chatCache?.get?.(wantSid)?.botChatState || null;
if (isAtRestBotSession(s, cachedState)) return false;
const existing = ctx.state.sessions?.get?.(wantSid);
if (s && isReadyBotSession(s, cachedState)) {
if (existing && (existing.exited || existing.agent_exited) && !isStructuredBotSession(s, cachedState)) return true;
return false;
}
if (s && !isReadyBotSession(s, cachedState)) return true;
if (existing) {
if (existing.exited || existing.agent_exited) return true;
if (!existing._synthetic) return false;
}
const nonTruncSnap = Boolean(
ctx.state.snapshot && ctx.state.snapshot.truncated !== true,
);
if (nonTruncSnap && (!s || !isReadyBotSession(s, cachedState)) && (!existing || existing._synthetic)) {
return true;
}
return false;
}
function ensureBotSessionEntry(wantSid) {
if (!Number.isSafeInteger(wantSid) || wantSid <= 0) return;
const s = botSessions.find((x) => Number(x.session_id) === wantSid);
const cachedState = ctx.state.chatCache?.get?.(wantSid)?.botChatState || null;
const readySess = Boolean(s && isReadyBotSession(s, cachedState));
const atRest = isAtRestBotSession(s, cachedState);
const effEngine = normEngineMode(cachedState?.engine_mode || s?.engine_mode);
const effLifecycle = normLifecycle(cachedState?.lifecycle || s?.lifecycle);
const effAgent = M.agentKey?.(s?.active_agent_id || bot?.agent_id) || s?.active_agent_id || bot?.agent_id || "";
const syncStructuredFields = (target) => {
if (!target || !s) return;
if (effEngine) target.engine_mode = effEngine;
if (effLifecycle) target.lifecycle = effLifecycle;
if (s.pid !== undefined) target.pid = s.pid;
if (s.active_agent_id && effAgent) target.agent = effAgent;
};
const existing = ctx.state.sessions?.get?.(wantSid);
if (existing && !existing._synthetic) {
if (s) existing.last_error = s.last_error || null;
syncStructuredFields(existing);
const botDead = !atRest && Boolean((s && !readySess) || existing.agent_exited);
if (botDead) {
if (!existing.exited && s && !readySess && !existing.agent_exited) {
existing._botDead = true;
}
existing.exited = true;
existing.state = "Exited";
} else if (s && readySess) {
if (existing._botDead || (atRest && existing.exited)) {
delete existing._botDead;
existing.exited = false;
existing.state = s.working ? "Working" : "Done";
} else if (
!existing.exited &&
s.working &&
(existing.state === "Done" || existing.state === "Unknown")
) {
existing.state = "Working";
} else if (!existing.exited && !s.working && existing.state === "Working") {
existing.state = "Done";
}
}
lastKnownBotSessions.set(wantSid, existing);
return;
}
const lastKnown = lastKnownBotSessions.get(wantSid) || null;
const droppedFromSnapshot = Boolean(
!atRest &&
!isStructuredBotSession(s, cachedState) &&
ctx.state.snapshot &&
ctx.state.snapshot.truncated !== true &&
lastKnown &&
Number(lastKnown.id) === wantSid &&
!existing,
);
if (lastKnown && Number(lastKnown.id) === wantSid) {
const wasAlreadyExited = Boolean(lastKnown.exited) || Boolean(s && !readySess);
const exited = !atRest && (
droppedFromSnapshot ||
Boolean(lastKnown.agent_exited) ||
(s ? !readySess : !!lastKnown.exited)
);
const nextSnap = {
...lastKnown,
...(effAgent ? { agent: effAgent } : {}),
...(effEngine ? { engine_mode: effEngine } : {}),
...(effLifecycle ? { lifecycle: effLifecycle } : {}),
...(s?.pid !== undefined ? { pid: s.pid } : {}),
state: exited ? "Exited" : s ? (s.working ? "Working" : "Done") : lastKnown.state,
exited,
last_error: s ? (s.last_error || null) : (lastKnown.last_error || null),
};
ctx.state.sessions?.set?.(wantSid, nextSnap);
if (exited && !lastKnown.exited) lastKnownBotSessions.set(wantSid, nextSnap);
if (droppedFromSnapshot && !wasAlreadyExited && ready()) scheduleDetailSnapRefresh();
return;
}
const nonTruncSnapMissing = Boolean(
!atRest &&
ctx.state.snapshot &&
ctx.state.snapshot.truncated !== true &&
(!existing || existing._synthetic),
);
const isExited = atRest ? false : s ? !readySess : nonTruncSnapMissing;
if (!existing) {
const key = `bot:${botId}`;
const synth = {
id: wantSid,
agent: effAgent,
title: s?.label || bot?.name || botId,
state: isExited ? "Exited" : s?.working ? "Working" : "Done",
exited: isExited,
...(effEngine ? { engine_mode: effEngine } : {}),
...(effLifecycle ? { lifecycle: effLifecycle } : {}),
...(s?.pid !== undefined ? { pid: s.pid } : {}),
last_error: s?.last_error || null,
groupKey: key,
_synthetic: true,
};
ctx.state.sessions?.set?.(wantSid, synth);
} else if (existing._synthetic) {
existing.state = isExited ? "Exited" : s?.working ? "Working" : "Done";
existing.exited = isExited;
syncStructuredFields(existing);
if (s) existing.last_error = s.last_error || null;
if (effAgent && (!existing.agent || s?.active_agent_id)) existing.agent = effAgent;
}
}
function activeBotAgentId() {
const curSid = Number(activeSessionId);
const curSess = Number.isSafeInteger(curSid) && curSid > 0
? botSessions.find((s) => Number(s.session_id) === curSid)
: null;
const raw = curSess?.active_agent_id || bot?.agent_id || "";
return raw === "antigravity" ? "agy" : raw;
}
function getBotModelMeta() {
if (!bot) return null;
const canon = activeBotAgentId();
const rawModel = String(bot.model || "").trim();
let eff = String(bot.effort || "").trim().toLowerCase();
const cachedEntry = getBotModelCatalogEntry(canon);
const cached = cachedEntry?.items || [];
if (canon && rawModel && (!cachedEntry || !cachedEntry.fresh) && !botModelCatalogPending.has(canon) && ready()) {
botModelCatalogPending.add(canon);
rpcHost(ctx, null, { action: "bots.models", agent_id: canon })
.then((res) => {
const listItems = Array.isArray(res?.models) ? res.models : [];
if (listItems.length) {
setBotModelCatalog(canon, listItems);
if (!ctx.signal.aborted) chatHandle?.update?.();
}
})
.catch(() => {})
.finally(() => botModelCatalogPending.delete(canon));
}
if (!rawModel) return { agent: canon, model: "", label: "", effort: eff || null };
const matchedId = resolveBotModelChoiceId(canon, rawModel, eff, cached);
const matched = cached.find((m) => m?.id === matchedId);
let label = "";
if (matched?.label) {
label = eff ? stripEffortLabelSuffix(matched.label) : matched.label;
if (!eff && canon === "agy") {
const parsed = stripAgyEffortSuffix(matched.id);
if (parsed.effort) {
label = stripEffortLabelSuffix(matched.label);
eff = parsed.effort;
}
}
} else if (canon === "agy") {
const parsed = stripAgyEffortSuffix(rawModel);
label = formatBotModelSlug(parsed.family);
if (!eff && parsed.effort) eff = parsed.effort;
} else {
label = formatBotModelSlug(rawModel);
}
return { agent: canon, model: rawModel, label, effort: eff || null };
}
async function loadBotModels() {
if (!bot) return { supported: false, items: [] };
const canon = activeBotAgentId();
if (!canon) return { supported: false, items: [] };
const res = await rpcHost(ctx, null, { action: "bots.models", agent_id: canon });
const rawList = Array.isArray(res?.models) ? res.models : [];
if (rawList.length) setBotModelCatalog(canon, rawList);
const defaultEfforts =
canon === "claude"
? ["low", "medium", "high", "xhigh", "max"]
: ["codex", "grok", "pi", "omp"].includes(canon)
? ["low", "medium", "high", "xhigh"]
: [];
const rawModel = String(bot.model || "").trim();
const rawEff = String(bot.effort || "").trim().toLowerCase();
let items = [];
let currentId = rawModel || null;
let currentEff = rawEff || null;
if (canon === "agy") {
const byFamily = new Map();
for (const m of rawList) {
if (!m?.id) continue;
const parsed = stripAgyEffortSuffix(m.id);
const fam = parsed.family || m.id;
let entry = byFamily.get(fam);
if (!entry) {
entry = {
id: fam,
label: stripEffortLabelSuffix(m.label || formatBotModelSlug(fam)),
efforts: Array.isArray(m.efforts) ? [...m.efforts] : [],
};
byFamily.set(fam, entry);
}
if (parsed.effort && !entry.efforts.includes(parsed.effort)) {
entry.efforts.push(parsed.effort);
}
}
items = [...byFamily.values()];
if (rawModel) {
const parsedCur = stripAgyEffortSuffix(rawModel);
currentId = parsedCur.family || rawModel;
if (!currentEff && parsedCur.effort) currentEff = parsedCur.effort;
}
} else {
items = rawList
.filter((m) => typeof m?.id === "string" && m.id)
.map((m) => ({
id: m.id,
label: m.label || formatBotModelSlug(m.id),
efforts: Array.isArray(m.efforts) && m.efforts.length ? m.efforts : defaultEfforts,
}));
}
return {
agent: canon,
supported: items.length > 0,
current: currentId,
effort: currentEff,
items,
};
}
async function restartBotSession({ sessionId = null, model = null, toastMessage = null } = {}) {
if (!bot || bot.paused) return null;
const sid = Number(sessionId);
const hasSid = Number.isSafeInteger(sid) && sid > 0;
if (model) {
const canon = canonicalBotAgent(bot.agent_id || "");
const up = await ctx.rpc({
action: "bots.update",
bot_id: botId,
agent_id: canon || bot.agent_id,
model,
});
if (up?.bot) bot = up.bot;
invalidateBotsCache(ctx, activeHostId(), botId);
}
const res = await ctx.rpc({
action: "bots.chat.restart",
bot_id: botId,
...(hasSid ? { session_id: sid } : {}),
});
const nextSid = Number(res?.session_id);
if (Number.isSafeInteger(nextSid) && nextSid > 0) {
if (!hasSid || Number(activeSessionId) === sid) {
activeSessionId = nextSid;
const bucket = botsCacheBucket(ctx, activeHostId());
bucket.activeSessions.set(botId, nextSid);
saveBotsSeed(bucket);
}
chatRefusal = null;
}
ctx.toast?.(toastMessage || t("Session restarted"));
await refreshHost(ctx, null).catch(() => {});
ctx.syncTabBar?.();
await load(true);
if (!ctx.signal.aborted) draw();
return res;
}
async function onPickBotModel({ model, effort, silentSync = false }) {
if (!bot) return { applied: false, reason: t("Bot not found") };
const canon = canonicalBotAgent(bot.agent_id || "");
const cached = getBotModelCatalogEntry(canon)?.items || [];
const allowedEffs = allowedEffortsForAgent(canon);
let nextModel = String(model ?? bot.model ?? "").trim();
let nextEffort =
allowedEffs
? effort !== undefined
? String(effort || "").trim().toLowerCase()
: String(bot.effort || "").trim().toLowerCase()
: "";
if (nextEffort && allowedEffs && !allowedEffs.includes(nextEffort)) nextEffort = "";
if (canon === "agy" && nextModel) {
const fam = stripAgyEffortSuffix(nextModel).family;
if (nextEffort) {
const resolved = resolveBotModelChoiceId("agy", fam, nextEffort, cached);
if (cached.length) {
nextModel = cached.some((m) => m?.id === resolved) ? resolved : fam;
} else if (resolved) {
nextModel = resolved;
}
} else {
nextModel = fam;
}
}
const res = await ctx.rpc({
action: "bots.update",
bot_id: botId,
agent_id: canon || bot.agent_id,
...(nextModel ? { model: nextModel } : { clear_model: true }),
...(nextEffort ? { effort: nextEffort } : { clear_effort: true }),
});
if (res?.bot) bot = res.bot;
invalidateBotsCache(ctx, activeHostId(), botId);
const meta = getBotModelMeta();
if (!silentSync) {
refreshHost(ctx, null).catch(() => {});
load(true).catch(() => {});
}
return {
applied: true,
model: canon === "agy" ? stripAgyEffortSuffix(meta?.model || nextModel).family : meta?.model || nextModel,
label: meta?.label || formatBotModelSlug(nextModel),
effort: meta?.effort || nextEffort || null,
};
}
const lastKnownBotSessions = new Map();
const BOT_MODEL_CATALOG_TTL_MS = 15 * 60 * 1000;
const botModelCatalogs = new Map();
const getBotModelCatalogEntry = (canon) => {
const entry = botModelCatalogs.get(canon);
if (!entry || !Array.isArray(entry.items)) return null;
return {
items: entry.items,
fresh: Date.now() - Number(entry.fetchedAt || 0) < BOT_MODEL_CATALOG_TTL_MS,
};
};
const setBotModelCatalog = (canon, items) => {
botModelCatalogs.set(canon, { items, fetchedAt: Date.now() });
};
const botModelCatalogPending = new Set();
let loaded = false;
let wasReady = ready();
const detailNoStatusHosts = new Set();
const detailFilterKey = () => `${botId}:${includeClosed ? 1 : 0}:${includeSnoozed ? 1 : 0}`;
const syncAvatarsFromBucket = () => {
const bucket = botsCacheBucket(ctx, activeHostId());
for (const bid of Array.from(avatars.keys())) {
if (!bucket.avatars.has(bid)) avatars.delete(bid);
}
for (const [bid, av] of bucket.avatars.entries()) {
if (av?.data_base64) avatars.set(bid, av);
else avatars.delete(bid);
}
};
const hydrateDetailFromCache = () => {
const bucket = botsCacheBucket(ctx, activeHostId());
syncAvatarsFromBucket();
if (bucket.hub) {
allBots = bucket.hub.bots || [];
allItems = bucket.hub.items || [];
allGroups = bucket.hub.groups || [];
allBotSessions = bucket.hub.sessions || [];
allRequests = bucket.hub.requests || [];
allStatuses = bucket.hub.statuses || [];
}
const fKey = detailFilterKey();
let exact = bucket.details.get(fKey);
if (!exact && bucket.persistable && M.localDb) {
const dbExact = M.localDb.get(bucket.hostId, bucket.scope, "ws", fKey);
if (dbExact) {
exact = dbExact;
bucket.details.set(fKey, dbExact);
}
}
if (exact) {
bot = exact.bot || allBots.find((b) => b.id === botId) || null;
items = exact.items || [];
itemsCursor = exact.itemsCursor || null;
statuses = exact.statuses || [];
suggestions = exact.suggestions || [];
offers = exact.offers || [];
requests = exact.requests || [];
upcoming = exact.upcoming || null;
botSessions = exact.sessions || allBotSessions.filter((s) => s.bot_id === botId);
loaded = true;
} else {
bot = allBots.find((b) => b.id === botId) || null;
botSessions = allBotSessions.filter((s) => s.bot_id === botId);
}
if (h1 && bot?.name) h1.textContent = bot.name;
const wantRouteSid = pendingRouteSid;
const picked = (wantRouteSid && botSessions.some((s) => Number(s.session_id) === wantRouteSid))
? wantRouteSid
: (wantRouteSid || pickDefaultBotSession(botSessions, bucket.activeSessions.get(botId), activeSessionId));
if (picked) {
activeSessionId = picked;
chatRefusal = null;
}
return Boolean(exact || bot || activeSessionId);
};
function botLiveQuestion(wantSid) {
const cached = ctx.state.chatCache?.get?.(wantSid);
const lp = cached?.composerStatus?.live_prompt;
if (lp?.kind !== "numbered_menu" || !Array.isArray(lp.options) || !lp.options.length) return null;
return {
identity: `lp:${wantSid}:${lp.multi_select ? "m" : "s"}:${lp.prompt || ""}:${lp.options.map((o) => o?.label || "").join("\0")}`,
token: { prompt: lp.prompt || "", options: lp.options, multi_select: Boolean(lp.multi_select) },
title: lp.prompt || t("Choose an answer"),
multiple: Boolean(lp.multi_select),
enabled: ready(),
choices: lp.options.map((o) => ({ label: String(o?.label || ""), checked: false })),
_fromLivePrompt: true,
};
}
async function clearBotChatSession(sid) {
const targetSid = Number(sid);
if (!Number.isSafeInteger(targetSid) || targetSid <= 0) return;
try {
await ctx.rpc({
action: "bots.chat.clear",
bot_id: botId,
session_id: targetSid,
});
} catch (err) {
if (isUnsupportedStructuredAction(err)) {
await ctx.rpc({ action: "prompt", session: targetSid, text: "/clear" });
} else {
throw err;
}
}
ctx.toast?.(t("Context cleared"));
const cachedEntry = ctx.state.chatCache?.get?.(targetSid);
if (cachedEntry) {
cachedEntry.queuedPrompts = [];
cachedEntry.queuePaused = false;
}
if (chatMountedSid === targetSid) {
await chatHandle?.pollNow?.();
chatHandle?.refreshBotChatState?.(true)?.catch?.(() => {});
}
await load(true).catch(() => {});
}
function ensureChatMounted(syncChat = false) {
const wantSid = Number(activeSessionId);
const canMount = Number.isSafeInteger(wantSid) && wantSid > 0 && typeof M.chat?.mount === "function";
if (!canMount) {
if (loading && !loaded) {
unmountChat(false);
const box = el("div", undefined, "account-placeholder bot-chat-loading");
box.append(el("span", undefined, "spinner"), el("p", t("Loading…")));
chatStage.replaceChildren(box);
} else {
unmountChat(true);
renderChatEmptyState();
}
return;
}
if (!isBotSessionExited(wantSid)) chatRefusal = null;
ensureBotSessionEntry(wantSid);
const conn = ctx.state.connection, sig = [wantSid, activeHostId(), conn?.phase, conn?.generation, ctx.state.cached, isBotSessionExited(wantSid), bot?.agent_id, bot?.model, bot?.effort].join("|");
if (chatMountedSid === wantSid && chatHandle) {
const curSessNow = botSessions.find((s) => Number(s.session_id) === wantSid) || null;
const archRO = Boolean(archivedChatView && curSessNow && !isHomeBotSession(curSessNow));
chatHandle.setVisible?.(true);
chatHandle.setReadOnly?.(archRO);
chatHandle.setQuestion?.(botLiveQuestion(wantSid));
chatHandle.setBotItems?.(items);
if (syncChat || sig !== chatSig) { chatSig = sig; chatHandle.update?.(); }
return;
}
unmountChat();
lastEmptyKey = null;
chatStage.replaceChildren();
chatMountedSid = wantSid;
chatSig = sig;
const mountSessNow = botSessions.find((s) => Number(s.session_id) === wantSid) || null;
const mountArchRO = Boolean(archivedChatView && mountSessNow && !isHomeBotSession(mountSessNow));
chatHandle = M.chat.mount(chatStage, {
ctx,
sessionId: wantSid,
botId,
agentIcon: M.agentIcon,
visible: true,
botSession: true,
readOnly: mountArchRO,
isHomeSession: () => {
const target = botSessions.find((s) => Number(s.session_id) === Number(wantSid));
if (!target) return true;
return !target.link_id && (!target.kind || target.kind === "home");
},
getBotItems: () => items,
getBot: () => bot,
getBots: () => allBots,
onOpenTargetBot: (toBotId, targetSessionId) => {
if (!toBotId) return;
const tid = String(toBotId);
const targetBot = allBots.find((b) => String(b?.id || "") === tid);
if (!targetBot) {
ctx.toast?.(t("Target bot not found"));
return;
}
const rawSid = Number(targetSessionId);
const hasValidSid = Number.isSafeInteger(rawSid) && rawSid > 0;
const ownsSession = hasValidSid && allBotSessions.some(
(s) => Number(s?.session_id) === rawSid && String(s?.bot_id || "") === tid,
);
if (tid === String(botId)) {
if (ownsSession) {
activeSessionId = rawSid;
chatRefusal = null;
const bucket = botsCacheBucket(ctx, activeHostId());
bucket.activeSessions.set(botId, rawSid);
saveBotsSeed(bucket);
draw();
load(true).catch(() => {});
}
return;
}
if (ownsSession) {
const bucket = botsCacheBucket(ctx, activeHostId());
bucket.activeSessions.set(tid, rawSid);
saveBotsSeed(bucket);
}
openBotDetail(ctx, tid, activeHostId(), "chat");
},
askCards,
onOpenBotItem: openFromChat,
onRerouteBotItem: rerouteItem,
belowComposer: () => (mainNav.bar.offsetHeight ? screen.getBoundingClientRect().bottom - mainNav.bar.getBoundingClientRect().top : 0),
onBotItemUpdated: (updated) => {
if (!updated?.uid) return;
const idx = items.findIndex((it) => it.uid === updated.uid);
if (idx >= 0) items[idx] = updated;
else items.unshift(updated);
const bucket = botsCacheBucket(ctx, activeHostId());
const fKey = detailFilterKey();
const cached = bucket.details.get(fKey);
if (cached) {
cached.items = items;
if (bucket.persistable) M.localDb?.set?.(bucket.hostId, bucket.scope, "ws", fKey, cached);
}
if (!ctx.signal.aborted) {
draw();
load(true).catch(() => {});
}
},
isSessionExited: () => isBotSessionExited(wantSid),
getBotModel: () => getBotModelMeta(),
loadBotModels: () => loadBotModels(),
onPickBotModel: (picked) => onPickBotModel(picked),
onRestartBotSession: (info) => restartBotSession({ sessionId: wantSid, model: info?.requestedModel || null }),
onSessionState: (sid, nextState) => {
const target = botSessions.find((s) => Number(s.session_id) === Number(sid));
const nextWorking = nextState === "Working";
if (target && Boolean(target.working) !== nextWorking) {
target.working = nextWorking;
if (nextState === "Exited") target.live = false;
if (!ctx.signal.aborted) draw();
}
},
onSessionSwitch: (newSid) => {
const next = Number(newSid);
if (!Number.isSafeInteger(next) || next <= 0 || next === Number(activeSessionId)) return;
activeSessionId = next;
chatRefusal = null;
const bucket = botsCacheBucket(ctx, activeHostId());
bucket.activeSessions.set(botId, next);
saveBotsSeed(bucket);
refreshHost(ctx, null).catch(() => {});
if (!ctx.signal.aborted) {
draw();
load(true).catch(() => {});
}
},
getQuestion: () => botLiveQuestion(wantSid),
onAnswerQuestion: async (token, selected) => {
const isMulti = Boolean(token?.multi_select) && Array.isArray(selected);
await ctx.rpc({
action: "live_prompt_reply",
session: wantSid,
expected_prompt: token?.prompt || "",
...(isMulti
? { multi_selected: selected.map(Number) }
: { choice: Array.isArray(selected) ? Number(selected[0]) : Number(selected) }),
});
const cached = ctx.state.chatCache?.get?.(wantSid);
if (cached) {
if (cached.composerStatus) cached.composerStatus.live_prompt = null;
cached.composerStatusAt = 0;
}
if (!ctx.signal.aborted && chatMountedSid === wantSid) {
chatHandle?.setQuestion?.(null, { settled: true });
chatHandle?.update?.();
chatHandle?.pollNow?.();
chatHandle?.refreshStatus?.(true)?.catch?.(() => {});
}
},
onSendExited: async (text) => startOrOpenBotChat(text, { sessionId: wantSid }),
handlesTakeover: true,
getBotSession: () => botSessions.find((s) => Number(s.session_id) === Number(wantSid)) || null,
getBotAgents: () => ctx.state.snapshot?.agents || [],
onBotAgentSwitched: ({ agentId, staged, res }) => {
const target = botSessions.find((s) => Number(s.session_id) === Number(wantSid));
if (target) {
if (staged) {
target.staged_agent_id = agentId;
} else {
target.active_agent_id = agentId;
target.staged_agent_id = null;
if (res?.engine_mode) target.engine_mode = res.engine_mode;
if (res?.lifecycle) target.lifecycle = res.lifecycle;
}
}
if (!staged && bot && (!target || isHomeBotSession(target))) {
bot = { ...bot, agent_id: agentId };
}
invalidateBotsCache(ctx, activeHostId(), botId);
if (!ctx.signal.aborted) {
draw();
load(true).catch(() => {});
}
},
onBotChatState: (snap) => {
const target = botSessions.find((s) => Number(s.session_id) === Number(wantSid));
if (!target || !snap) return;
let changed = false;
const nextWorking = Boolean(snap.working);
if (Boolean(target.working) !== nextWorking) {
target.working = nextWorking;
changed = true;
}
if (snap.engine_mode && target.engine_mode !== snap.engine_mode) {
target.engine_mode = snap.engine_mode;
changed = true;
}
if (snap.lifecycle && target.lifecycle !== snap.lifecycle) {
target.lifecycle = snap.lifecycle;
changed = true;
}
if (snap.active_agent_id && target.active_agent_id !== snap.active_agent_id) {
target.active_agent_id = snap.active_agent_id;
changed = true;
}
const nextStaged = snap.staged_switch?.agent_id || null;
if ((target.staged_agent_id || null) !== nextStaged) {
target.staged_agent_id = nextStaged;
changed = true;
}
if (changed && !ctx.signal.aborted) draw();
},
onSwitchTerm: () =>
openBotTerminalSession(ctx, t, wantSid, null, {
botId,
botSess: botSessions.find((s) => Number(s.session_id) === Number(wantSid)) || null,
onTakeover: () => load(true).catch(() => {}),
}),
});
chatHandle?.setQuestion?.(botLiveQuestion(wantSid));
chatHandle?.setBotItems?.(items);
}
async function startOrOpenBotChat(promptText, startOpts = {}) {
if (!ready()) {
throw Object.assign(Error(t("Reconnect to desktop first")), {
definitive: true,
});
}
if (chatStarting) {
throw Object.assign(Error(t("Starting chat…")), {
definitive: true,
});
}
const resumeSid = Number(startOpts?.sessionId);
const hasResumeSid =
Number.isSafeInteger(resumeSid) &&
resumeSid > 0;
const forceNew = Boolean(startOpts?.forceNew);
const newChat = Boolean(startOpts?.newChat);
const resumeSess = hasResumeSid
? botSessions.find((s) => Number(s.session_id) === resumeSid) ||
allBotSessions.find((s) => Number(s.session_id) === resumeSid) ||
null
: null;
const resumeIsHome = resumeSess ? isHomeBotSession(resumeSess) : false;
const hasPrompt = Boolean(promptText && String(promptText).trim());
chatStarting = true;
chatRefusal = null;
draw();
try {
let res;
try {
res = await ctx.rpc({
action: "bots.chat.open",
bot_id: botId,
...(!newChat && hasResumeSid ? { session_id: resumeSid } : {}),
...(forceNew ? { force_new: true } : {}),
...(newChat ? { new_chat: true } : {}),
...(promptText ? { prompt: promptText } : {}),
});
} catch (openErr) {
if (
hasResumeSid &&
/not resumable|is not bound to bot/i.test(String(openErr?.message || openErr || ""))
) {
const retryForceNew = forceNew || (!resumeIsHome && hasPrompt);
res = await ctx.rpc({
action: "bots.chat.open",
bot_id: botId,
...(retryForceNew ? { force_new: true } : {}),
...(promptText ? { prompt: promptText } : {}),
});
} else {
throw openErr;
}
}
if (ctx.signal.aborted) return;
const sid = Number(res?.session_id);
if (!Number.isSafeInteger(sid) || sid <= 0) {
throw Object.assign(Error(t("Could not open bot chat")), { definitive: true });
}
if (promptText && ctx.state) {
ctx.state.chatCache ||= new Map();
let ce = ctx.state.chatCache.get(sid);
if (!ce) {
ce = {
items: [],
offset: 0,
generation: "",
agent: M.agentKey?.(bot?.agent_id) || bot?.agent_id || "",
bound: false,
initialized: false,
loaded: false,
lastSuccess: 0,
retainedBytes: 0,
pages: [],
live: null,
progress: null,
sending: false,
disclosures: new Map(),
mounts: 0,
lastUsed: Date.now(),
};
ctx.state.chatCache.set(sid, ce);
}
ce.progress = {
phase: "accepted",
text: promptText,
photo: false,
at: Date.now(),
canConfirm: false,
generation: ce.generation || "",
ids: new Set((ce.items || []).map((i) => i.id)),
};
}
activeSessionId = sid;
chatRefusal = null;
if (
(res?.pid === 0 || normLifecycle(res?.lifecycle) === "at_rest" || normEngineMode(res?.engine_mode) === "structured") &&
!botSessions.some((s) => Number(s.session_id) === sid)
) {
botSessions = [
...botSessions,
{
session_id: sid,
bot_id: botId,
live: normLifecycle(res?.lifecycle) !== "closed",
working: Boolean(promptText),
kind: newChat ? "chat" : "home",
label: newChat ? `#${sid}` : "Home",
pid: res?.pid ?? 0,
engine_mode: res?.engine_mode || "structured",
lifecycle: res?.lifecycle || (res?.pid === 0 ? "at_rest" : "live"),
active_agent_id: res?.active_agent_id || bot?.agent_id || null,
},
];
}
const bucket = botsCacheBucket(ctx, activeHostId());
bucket.activeSessions.set(botId, sid);
saveBotsSeed(bucket);
await refreshHost(ctx, null).catch(() => {});
await load(true);
return sid;
} catch (error) {
if (ctx.signal.aborted) return;
const refusal = readBotRefusal(error);
const msg = refusal ? mobileBotRefusalText(refusal, t) : safeMsg(error, t);
chatRefusal = msg;
throw Object.assign(Error(msg), {
...(error?.definitive || refusal ? { definitive: true } : {}),
...(error?.transport ? { transport: true } : {}),
...(error?.code !== undefined ? { code: error.code } : {}),
...(error?.data !== undefined ? { data: error.data } : {}),
});
} finally {
chatStarting = false;
if (!ctx.signal.aborted) draw();
}
}
let lastEmptyKey = null;
function renderChatEmptyState() {
const notFound = loaded && !bot;
const emptyKey = JSON.stringify([notFound, Boolean(bot?.paused), chatRefusal || "", Boolean(ready()), bot?.model || "", bot?.effort || "", bot?.agent_id || "", bot?.name || ""]);
if (lastEmptyKey === emptyKey && chatStage.querySelector(".bot-chat-empty")) {
syncFirstChatBusy();
return;
}
lastEmptyKey = emptyKey;
cleanupFirstChatVoice();
const box = el("div", undefined, "bot-chat-empty");
if (notFound) {
box.append(
el("p", t("Bot not found"), "account-error"),
button(t("Back to Bots"), () => ctx.go("/bots"), "primary small"),
);
chatStage.replaceChildren(box);
return;
}
if (bot?.paused) {
const hero = el("div", undefined, "bot-chat-empty-hero");
if (chatRefusal) hero.append(el("p", chatRefusal, "account-error"));
const resumeBot = guardedAction(
async () => {
await ctx.rpc({ action: "bots.update", bot_id: botId, paused: false });
ctx.toast?.(t("Bot resumed"));
await refreshHost(ctx, null).catch(() => {});
await load(true);
},
() => [resumeBtn],
() => !ready(),
);
const resumeBtn = button(t("Resume"), resumeBot, "primary");
resumeBtn.disabled = !ready();
hero.append(
el("p", t("This bot is paused. Resume it to start a chat."), "muted"),
resumeBtn,
);
box.append(hero);
} else {
const hero = el("div", undefined, "bot-chat-empty-hero");
if (bot?.name) hero.append(el("strong", bot.name, "bot-chat-empty-title"));
if (bot?.description) hero.append(el("p", bot.description, "muted bot-chat-empty-desc"));
hero.append(el("p", t("Send a message to start chatting with this bot."), "muted"));
if (chatRefusal) hero.append(el("p", chatRefusal, "account-error"));
const draftKey = `bot-first-chat:${detailHostDraftScope()}:${botId}`;
const form = el("form", undefined, "bot-first-chat-form");
const composerBox = el("div", undefined, "chat-composer-box");
const input = el("textarea", undefined, "chat-input");
input.rows = 1;
input.placeholder = t("Message this bot…");
input.setAttribute("aria-label", t("Message this bot…"));
input.value = ctx.state.drafts?.get?.(draftKey) || "";
const sizeFirstInput = () => {
if (!input.style) return;
const kbOpen = typeof document !== "undefined" && document.documentElement?.classList?.contains?.("keyboard-open");
const vvH = globalThis.MkKeyboard?.vvHeight?.() || globalThis.visualViewport?.height || 0;
const cap = kbOpen ? (vvH > 0 ? Math.min(96, Math.max(56, Math.floor(vvH * 0.22))) : 96) : 140;
input.style.height = "auto";
const h = input.scrollHeight || 0;
input.style.height = h > 0 ? `${Math.min(cap, Math.max(38, h))}px` : "";
};
input.addEventListener("input", () => {
setBotDraft(ctx, draftKey, input.value);
sizeFirstInput();
});
input.addEventListener("focus", () => {
globalThis.MkKeyboard?.sync?.();
sizeFirstInput();
});
input.addEventListener("click", () => globalThis.MkKeyboard?.sync?.());
input.addEventListener("compositionend", () => {
setBotDraft(ctx, draftKey, input.value);
sizeFirstInput();
});
const sendPrompt = async () => {
const text = input.value.trim();
if (text) firstChatVoice?.onSend?.(text);
const nextSid = Number(await startOrOpenBotChat(text || undefined));
if (!ctx.signal.aborted && Number.isSafeInteger(nextSid) && nextSid > 0) {
input.value = "";
deleteBotDraft(ctx, draftKey);
sizeFirstInput();
}
};
const isFirstComposing = bindTextareaImeSubmit(input, () => ctx.act(sendPrompt), ctx.signal);
form.addEventListener("submit", (e) => {
e.preventDefault();
if (e.isComposing || isFirstComposing()) return;
ctx.act(sendPrompt);
});
const row = el("div", undefined, "chat-status-row");
const leading = el("div", undefined, "composer-leading");
const trailing = el("div", undefined, "composer-trailing");
const meta = getBotModelMeta();
const agentKey = M.agentKey?.(bot?.agent_id) || bot?.agent_id || "";
const agentText = M.agentName?.(agentKey) || agentKey;
const modelLabel = meta?.label || "";
const effRaw = String(meta?.effort || "").trim().toLowerCase();
const effortShortMap = { none: "None", minimal: "Min", low: "Low", medium: "Med", high: "High", xhigh: "XHigh", max: "Max", ultra: "Ultra" };
const effortLabel = effRaw ? t(effortShortMap[effRaw] || effRaw) : "";
const primaryText = modelLabel || agentText;
let unifiedChip = null;
if (primaryText) {
unifiedChip = button(
"",
() => { if (ready()) openEditAgentSheet(); },
"composer-pill bot-first-chat-pill",
);
unifiedChip.type = "button";
const iconNode = M.agentIcon?.(agentKey, ctx);
if (iconNode) {
const iconWrap = el("span", undefined, "composer-pill-agent-icon");
iconWrap.append(iconNode);
unifiedChip.append(iconWrap);
}
unifiedChip.append(el("span", primaryText, "composer-model-name"));
if (modelLabel && effortLabel) {
unifiedChip.append(el("span", effortLabel, "composer-model-effort"));
}
const aria = [agentText, modelLabel, effortLabel].filter(Boolean).join(" · ");
unifiedChip.setAttribute("aria-label", aria);
unifiedChip.title = aria;
leading.append(unifiedChip);
}
const startBtn = button(
t(chatStarting ? "Starting chat…" : "Start chat"),
sendPrompt,
"icon-button primary composer-send-btn bot-first-chat-send",
"arrowUp",
);
trailing.append(startBtn);
firstChatVoice = M.voice?.attach?.(input, trailing, {
ctx,
targetKind: "bot_chat",
targetId: () => botId,
beforeNode: startBtn,
});
globalThis.MkKeyboard?.keepFocus?.(leading, ctx.signal);
row.append(leading, trailing);
firstChatControls = { input, startBtn, pill: unifiedChip, voice: firstChatVoice };
syncFirstChatBusy();
composerBox.append(input, row);
form.append(composerBox);
box.append(hero, form);
sizeFirstInput();
}
chatStage.replaceChildren(box);
}
async function loadDocs() {
if (!ready() || soulLoading) return;
soulLoading = true;
docsError = null;
if (docsSheetOpen) renderDocsSheet();
try {
const [sRes, mRes] = await Promise.all([
ctx.rpc({ action: "bots.soul.get", bot_id: botId }),
ctx.rpc({ action: "bots.memory.get", bot_id: botId }),
]);
if (ctx.signal.aborted) return;
soulText = sRes?.content || "";
memoryText = mRes?.content || "";
soulTruncated = Boolean(sRes?.truncated || sRes?.readonly_too_large);
memoryTruncated = Boolean(mRes?.truncated || mRes?.readonly_too_large);
soulArea.value = soulText;
soulArea.readOnly = soulTruncated;
memArea.value = memoryText;
Promise.all([
ctx.rpc({ action: "bots.memory.topics.list", bot_id: botId }).then((r) => { if (Array.isArray(r?.topics)) topics = r.topics; }).catch(() => {}),
ctx.rpc({ action: "bots.memory.tidy.status", bot_id: botId }).then((r) => { if (r?.status) tidyStatus = r.status; }).catch(() => {}),
]).then(() => { if (!ctx.signal.aborted && docsSheetOpen) renderDocsSheet(); });
memArea.readOnly = memoryTruncated;
soulLoaded = true;
docsError = null;
} catch (err) {
if (ctx.signal.aborted) return;
docsError = safeMsg(err, t);
} finally {
soulLoading = false;
if (!ctx.signal.aborted) draw();
}
}
const botSubpath = (id) =>
routeSessionId
? `/bots/${encodeURIComponent(id)}/chat/${routeSessionId}`
: routeItemUid
? `/bots/${encodeURIComponent(id)}/item/${encodeURIComponent(routeItemUid)}`
: `/bots/${encodeURIComponent(id)}`;
async function findBotOnOtherHost(curHid) {
if (ctx.route?.groupHostId) return false;
const others = (ctx.getConnections?.() || []).filter(
(h) => h.id && h.id !== curHid && !probedHosts.has(h.id) && h.connection?.phase === "ready" && !h.cached && h.snapshot?.capabilities?.bots,
);
for (const h of others) {
probedHosts.add(h.id);
const bkt = botsCacheBucket(ctx, h.id);
let hit = (bkt.hub?.bots || []).find((b) => b.id === botId || b.slug === botId);
if (!hit) {
const r = await rpcHost(ctx, h.id, { action: "bots.list", limit: 100 }).catch(() => null);
if (ctx.signal.aborted) return false;
hit = (r?.bots || []).find((b) => b.id === botId || b.slug === botId);
}
if (hit?.id) {
ctx.activateHost?.(h.id);
ctx.go(`/host/${encodeURIComponent(h.id)}${botSubpath(hit.id)}`, true);
return true;
}
}
return false;
}
async function load(force = false) {
if (!ready()) {
failure = null;
if (!bot) findBotOnOtherHost(activeHostId()).catch(() => {});
draw();
return;
}
const hid = activeHostId();
const bucket = botsCacheBucket(ctx, hid);
if (force) invalidateBotsCache(ctx, hid, botId);
const seq = ++loadSeq;
moreBusy = 0;
loading = true;
failure = null;
draw();
try {
const fKey = detailFilterKey();
if (hostSupportsBotsBundle(ctx, hid)) {
const cachedDetail = bucket.details.get(fKey);
const needRail = !bucket.hub || force || Date.now() - (bucket.hub.at || 0) > 60000;
const etagKey = `${fKey}:${needRail ? 1 : 0}`;
const wsReq = withWaitingCap(ctx, null, {
action: "bots.workspace",
bot_id: botId,
include_closed: includeClosed,
include_snoozed: includeSnoozed,
include_rail: needRail,
...(!force && cachedDetail?.etagKey === etagKey && cachedDetail?.etag ? { since: cachedDetail.etag } : {}),
});
const res = await ctx.rpc(wsReq);
if (ctx.signal.aborted || seq !== loadSeq) return;
if (!res?.unchanged) {
bot = res?.bot || null;
if (h1 && bot?.name) h1.textContent = bot.name;
items = res?.items || [];
itemsCursor = res?.items_next_cursor || null;
statuses = res?.statuses || [];
suggestions = res?.suggestions || [];
offers = Array.isArray(res?.offers) ? res.offers : [];
requests = res?.requests || [];
upcoming = res?.upcoming && typeof res.upcoming === "object" ? res.upcoming : null;
if (Array.isArray(res?.events)) events = res.events;
const respSessions = res?.sessions || [];
const mergedRequests = Array.isArray(res?.all_requests)
? res.all_requests
: [...(bucket.hub?.requests || allRequests).filter((r) => r.bot_id !== botId), ...requests];
const mergedStatuses = Array.isArray(res?.all_statuses)
? res.all_statuses
: [...(bucket.hub?.statuses || allStatuses).filter((s) => s.bot_id !== botId), ...statuses];
allRequests = mergedRequests;
allStatuses = mergedStatuses;
if (Array.isArray(res?.bots)) {
allBots = res.bots;
allItems = Array.isArray(res.all_items) ? res.all_items : items;
allGroups = Array.isArray(res.groups) ? res.groups : allGroups;
allBotSessions = respSessions;
botSessions = allBotSessions.filter((s) => s.bot_id === botId);
bucket.hub = {
...(bucket.hub || {}),
bots: allBots,
items: allItems,
requests: mergedRequests,
statuses: mergedStatuses,
groups: allGroups,
sessions: allBotSessions,
at: Date.now(),
};
rememberActiveSessions(bucket, allBotSessions);
} else {
botSessions = respSessions.filter((s) => s.bot_id === botId);
allBotSessions = [...allBotSessions.filter((s) => s.bot_id !== botId), ...botSessions];
const activeBotItems = items.filter(
(i) => (i.status === "needs_you" || i.status === "working") && !isActivelySnoozed(i),
);
allItems = [...allItems.filter((i) => i.owner_bot_id !== botId), ...activeBotItems];
if (bot && allBots.length) {
allBots = allBots.map((b) => (b.id === bot.id ? bot : b));
}
if (bucket.hub) {
bucket.hub.bots = allBots.length ? allBots : bucket.hub.bots;
bucket.hub.items = allItems;
bucket.hub.requests = mergedRequests;
bucket.hub.statuses = mergedStatuses;
bucket.hub.sessions = allBotSessions;
}
}
if (!bot) {
let slugMatch = allBots.find((b) => b.slug === botId);
if (!slugMatch && !Array.isArray(res?.bots)) {
const listRes = await ctx.rpc({ action: "bots.list", limit: 100 }).catch(() => null);
if (ctx.signal.aborted || seq !== loadSeq) return;
if (Array.isArray(listRes?.bots)) {
allBots = listRes.bots;
slugMatch = allBots.find((b) => b.slug === botId);
}
}
if (slugMatch && slugMatch.id && slugMatch.id !== botId) {
const slugRoute = hid
? `/host/${encodeURIComponent(hid)}${botSubpath(slugMatch.id)}`
: botSubpath(slugMatch.id);
ctx.go(slugRoute, true);
return;
}
if (await findBotOnOtherHost(hid)) return;
}
const routeHit = pendingRouteSid && botSessions.some((s) => Number(s.session_id) === pendingRouteSid) ? pendingRouteSid : null;
activeSessionId = routeHit || pickDefaultBotSession(botSessions, bucket.activeSessions.get(botId), pendingRouteSid || activeSessionId);
pendingRouteSid = null;
if (activeSessionId) {
chatRefusal = null;
bucket.activeSessions.set(botId, Number(activeSessionId));
} else {
bucket.activeSessions.delete(botId);
}
const detailRec = {
bot,
items,
itemsCursor,
statuses,
suggestions,
offers,
requests,
upcoming,
sessions: botSessions,
etag: typeof res?.etag === "string" ? res.etag : null,
etagKey,
at: Date.now(),
};
bucket.details.set(fKey, detailRec);
if (bucket.persistable) M.localDb?.set?.(bucket.hostId, bucket.scope, "ws", fKey, detailRec);
saveBotsSeed(bucket);
}
lastDetailSnapSig = detailSnapSig();
loaded = true;
} else {
const [botsRes, itemsRes, allItemsRes, statusRes, sugRes, accRes, upRes, sessRes, grpRes, offersRes] = await Promise.all([
ctx.rpc({ action: "bots.list", limit: 100 }),
ctx.rpc(withWaitingCap(ctx, null, {
action: "bots.items",
bot_id: botId,
include_closed: includeClosed,
include_snoozed: includeSnoozed,
limit: 25,
})),
fetchAttentionBotItems(ctx, null, detailNoStatusHosts).catch(() => null),
ctx.rpc({ action: "bots.connectors.status", bot_id: botId }),
ctx.rpc({ action: "bots.suggestions.list", bot_id: botId, include_dismissed: false }),
ctx.rpc({ action: "bots.access.list", bot_id: botId, limit: 50 }),
rpcHost(ctx, null, { action: "bots.upcoming", bot_id: botId }).catch(() => null),
rpcHost(ctx, null, { action: "bots.sessions.list" }).catch(() => ({ sessions: [] })),
rpcHost(ctx, null, { action: "bots.groups.list", limit: 50 }).catch(() => ({ groups: [] })),
rpcHost(ctx, null, { action: "bots.offers.list", bot_id: botId }).catch(() => ({ offers: [] })),
]);
if (ctx.signal.aborted || seq !== loadSeq) return;
allBots = botsRes?.bots || [];
bot = allBots.find((b) => b.id === botId) || null;
if (!bot) {
const slugMatch = allBots.find((b) => b.slug === botId);
if (slugMatch && slugMatch.id && slugMatch.id !== botId) {
const slugRoute = hid
? `/host/${encodeURIComponent(hid)}${botSubpath(slugMatch.id)}`
: botSubpath(slugMatch.id);
ctx.go(slugRoute, true);
return;
}
if (await findBotOnOtherHost(hid)) return;
}
if (h1 && bot?.name) h1.textContent = bot.name;
items = itemsRes?.items || [];
itemsCursor = itemsRes?.next_cursor || null;
allItems = Array.isArray(allItemsRes?.items) ? allItemsRes.items : items;
statuses = statusRes?.statuses || [];
suggestions = sugRes?.suggestions || [];
offers = Array.isArray(offersRes?.offers) ? offersRes.offers : [];
requests = accRes?.requests || [];
upcoming = upRes && typeof upRes === "object" ? upRes : null;
allBotSessions = sessRes?.sessions || [];
botSessions = allBotSessions.filter((s) => s.bot_id === botId);
allGroups = grpRes?.groups || [];
allRequests = [...(bucket.hub?.requests || allRequests).filter((r) => r.bot_id !== botId), ...requests];
allStatuses = [...(bucket.hub?.statuses || allStatuses).filter((s) => s.bot_id !== botId), ...statuses];
const routeHit2 = pendingRouteSid && botSessions.some((s) => Number(s.session_id) === pendingRouteSid) ? pendingRouteSid : null;
activeSessionId = routeHit2 || pickDefaultBotSession(botSessions, bucket.activeSessions.get(botId), pendingRouteSid || activeSessionId);
pendingRouteSid = null;
if (activeSessionId) {
chatRefusal = null;
bucket.activeSessions.set(botId, Number(activeSessionId));
} else {
bucket.activeSessions.delete(botId);
}
bucket.hub = {
...(bucket.hub || {}),
bots: allBots,
items: allItems,
requests: allRequests,
statuses: allStatuses,
groups: allGroups,
sessions: allBotSessions,
at: Date.now(),
};
rememberActiveSessions(bucket, allBotSessions);
bucket.details.set(fKey, {
bot,
items,
itemsCursor,
statuses,
suggestions,
offers,
requests,
upcoming,
sessions: botSessions,
etag: null,
etagKey: null,
at: Date.now(),
});
saveBotsSeed(bucket);
lastDetailSnapSig = detailSnapSig();
loaded = true;
}
syncAvatarsFromBucket();
} catch (e) {
if (ctx.signal.aborted || seq !== loadSeq) return;
failure = safeMsg(e, t);
} finally {
if (!ctx.signal.aborted && seq === loadSeq) {
loading = false;
draw();
// Schedule avatar batch fetch strictly AFTER draw()/ensureChatMounted() so chat_poll always runs first on the serial RPC queue.
const avatarBots = allBots.length ? allBots : bot ? [bot] : [];
if (avatarBots.length && ready()) {
Promise.resolve().then(() => {
if (ctx.signal.aborted || !ready()) return;
fetchMissingAvatars(ctx, activeHostId(), avatarBots, () => {
syncAvatarsFromBucket();
draw();
});
});
}
}
}
}
async function loadMoreItems() {
if (moreBusy || !itemsCursor || !ready()) return;
const seq = loadSeq, tok = ++moreSeq, c = includeClosed, sn = includeSnoozed;
moreBusy = tok;
moreItemsBtn.disabled = true;
try {
const res = await ctx.rpc(withWaitingCap(ctx, null, {
action: "bots.items",
bot_id: botId,
include_closed: c,
include_snoozed: sn,
limit: 25,
cursor: itemsCursor,
}));
if (ctx.signal.aborted || seq !== loadSeq || c !== includeClosed || sn !== includeSnoozed) return;
const seen = new Set(items.map((x) => x.uid));
for (const item of res?.items || []) if (!seen.has(item.uid)) items.push(item);
itemsCursor = res?.next_cursor || null;
draw();
} finally {
if (moreBusy === tok) moreBusy = 0;
moreItemsBtn.disabled = Boolean(moreBusy) || !ready();
}
}
const snapshotPanelScroll = () => {
if (panelOpen) savedPanelScrollTop = panelBody.scrollTop || 0;
};
function attachPanelReturn(sheetSignal, returnTab, shouldReturn = () => true, scrollTop = savedPanelScrollTop) {
if (!returnTab || !sheetSignal?.addEventListener) return;
const restoreScroll = typeof scrollTop === "number" ? scrollTop : savedPanelScrollTop;
sheetSignal.addEventListener(
"abort",
() => {
Promise.resolve().then(() => {
if (ctx.signal.aborted || panelOpen || !shouldReturn()) return;
const dlg = globalThis.document?.querySelector?.("dialog.sheet");
if (dlg?.open) return;
openBotPanelSheet(returnTab, { preserveScroll: true, scrollTop: restoreScroll });
});
},
{ once: true },
);
}
function openCreateItemSheet() {
const returnTab = panelOpen ? panelTab : null;
snapshotPanelScroll();
const restoreScroll = savedPanelScrollTop;
ctx.sheet(t("New Item"), [], t("Track a task or decision for this bot."), (body, sheetSignal) => {
attachPanelReturn(sheetSignal, returnTab, () => true, restoreScroll);
const form = el("form", undefined, "bot-item-form");
const titleInput = el("input");
titleInput.type = "text";
titleInput.placeholder = t("Item title");
titleInput.setAttribute("aria-label", t("Item title"));
const descInput = el("textarea");
descInput.rows = 3;
descInput.placeholder = t("Details (optional)");
descInput.setAttribute("aria-label", t("Details"));
const create = guardedAction(
async () => {
const title = titleInput.value.trim();
if (!title) throw Error(t("Title is required"));
await ctx.rpc({
action: "bots.item.create",
bot_id: botId,
title,
...(descInput.value.trim() ? { description: descInput.value.trim() } : {}),
status: "planned",
});
if (!sheetSignal?.aborted) ctx.closeSheet?.();
ctx.toast?.(t("Item created"));
await load(true);
},
() => [createItemBtn],
() => !ready(),
);
const createItemBtn = button(t("Create Item"), create, "primary");
createItemBtn.disabled = !ready();
form.addEventListener("submit", (e) => {
e.preventDefault();
ctx.act(create);
});
form.append(titleInput, descInput, createItemBtn);
body.append(form);
});
}
function openEditAgentSheet() {
if (!bot) return;
const returnTab = panelOpen ? panelTab : null;
snapshotPanelScroll();
const restoreScroll = savedPanelScrollTop;
ctx.sheet(t("Agent"), [], t("Change this bot's provider, model, or effort."), (body, sheetSignal) => {
attachPanelReturn(sheetSignal, returnTab, () => true, restoreScroll);
const snapshotAgents = ctx.state.snapshot?.agents || [];
const baseChoices = [
{ id: "claude", name: "Claude Code" },
{ id: "codex", name: "Codex" },
{ id: "agy", name: "Antigravity" },
{ id: "opencode", name: "OpenCode" },
{ id: "cursor", name: "Cursor CLI" },
{ id: "pi", name: "Pi" },
{ id: "grok", name: "Grok" },
{ id: "omp", name: "OMP" },
];
const choices = [];
const seen = new Set();
for (const a of [...snapshotAgents, ...baseChoices]) {
if (a?.id && !seen.has(a.id)) {
seen.add(a.id);
choices.push({ id: a.id, name: a.name || M.agentName?.(a.id) || a.id });
}
}
let curAgent = bot.agent_id === "antigravity" ? "agy" : bot.agent_id || "claude";
if (!seen.has(curAgent)) choices.unshift({ id: curAgent, name: M.agentName?.(curAgent) || curAgent });
const agentSelect = el("select");
agentSelect.setAttribute("aria-label", t("Agent"));
for (const a of choices) {
const opt = el("option", a.name);
opt.value = a.id;
agentSelect.append(opt);
}
agentSelect.value = curAgent;
const modelSelect = el("select");
modelSelect.setAttribute("aria-label", t("Model"));
const effortLabel = el("label", t("Effort"), "sheet-field-label");
const effortSelect = el("select");
effortSelect.setAttribute("aria-label", t("Effort"));
const EFFORT_LABEL = BOT_EFFORT_LABEL;
const fillEfforts = (agentId, selected, modelVal = "", listItems = []) => {
const canon = canonicalBotAgent(agentId);
const allowed = allowedEffortsForAgent(canon);
effortSelect.replaceChildren();
if (!allowed) {
effortLabel.hidden = effortSelect.hidden = effortSelect.disabled = true;
effortSelect.value = "";
return;
}
effortLabel.hidden = effortSelect.hidden = effortSelect.disabled = false;
const agyConstrained = canon === "agy" ? agyFamilyEfforts(modelVal, listItems) : null;
const levels = agyConstrained || allowed;
for (const lvl of levels) {
const opt = el("option", t(EFFORT_LABEL[lvl] || lvl));
opt.value = lvl;
effortSelect.append(opt);
}
effortSelect.value = levels.includes(selected) ? selected : "";
};
const ensureModelOption = (val, label) => {
if (!val) return;
const exists = [...(modelSelect.children || [])].some((o) => o.value === val);
if (!exists) {
const opt = el("option", label || formatBotModelSlug(val));
opt.value = val;
modelSelect.append(opt);
}
};
let modelSeq = 0;
let currentModelItems = [];
let userTouchedModel = false;
const fillModels = (agentId, selectedModel, selectedEffort = "") => {
const seq = ++modelSeq;
const canon = agentId === "antigravity" ? "agy" : agentId;
const applyList = (listItems, wantModel, wantEffort) => {
currentModelItems = listItems;
modelSelect.replaceChildren();
const d = el("option", t("Default"));
d.value = "";
modelSelect.append(d);
const ids = new Set([""]);
for (const m of listItems) {
if (!m?.id || ids.has(m.id)) continue;
ids.add(m.id);
const opt = el("option", m.label || m.id);
opt.value = m.id;
modelSelect.append(opt);
}
const resolved = resolveBotModelChoiceId(canon, wantModel, wantEffort, listItems);
if (resolved && !ids.has(resolved)) {
const curOpt = el("option", formatBotModelSlug(resolved));
curOpt.value = resolved;
modelSelect.append(curOpt);
}
modelSelect.value = resolved || "";
if (canon === "agy") {
const parsed = stripAgyEffortSuffix(modelSelect.value || "");
const effTarget = wantEffort || parsed.effort || "";
fillEfforts(canon, effTarget, modelSelect.value, listItems);
}
};
const cachedList = getBotModelCatalogEntry(canon)?.items;
if (cachedList?.length) {
applyList(cachedList, selectedModel, selectedEffort);
} else {
currentModelItems = [];
modelSelect.replaceChildren();
const defOpt = el("option", t("Default"));
defOpt.value = "";
modelSelect.append(defOpt);
if (selectedModel) {
const placeholderLabel =
canon === "agy" && selectedEffort
? `${formatBotModelSlug(selectedModel)} (${t(EFFORT_LABEL[selectedEffort] || selectedEffort)})`
: formatBotModelSlug(selectedModel);
const curOpt = el("option", placeholderLabel);
curOpt.value = selectedModel;
modelSelect.append(curOpt);
modelSelect.value = selectedModel;
} else {
modelSelect.value = "";
}
}
rpcHost(ctx, null, { action: "bots.models", agent_id: agentId })
.then((res) => {
if (ctx.signal.aborted || sheetSignal?.aborted || seq !== modelSeq) return;
const listItems = Array.isArray(res?.models) ? res.models : [];
if (!listItems.length && currentModelItems.length) return;
if (listItems.length) setBotModelCatalog(canon, listItems);
applyList(
listItems,
userTouchedModel ? modelSelect.value : selectedModel,
userTouchedModel ? effortSelect.value : selectedEffort,
);
})
.catch(() => {});
};
fillModels(curAgent, bot.model || "", bot.effort || "");
fillEfforts(curAgent, bot.effort || "", modelSelect.value, currentModelItems);
agentSelect.addEventListener("change", () => {
userTouchedModel = false;
const next = agentSelect.value || "claude";
fillModels(next, "", "");
fillEfforts(next, "");
});
modelSelect.addEventListener("change", () => {
userTouchedModel = true;
const activeAgent = agentSelect.value || "claude";
if (activeAgent === "agy" || activeAgent === "antigravity") {
const parsed = stripAgyEffortSuffix(modelSelect.value || "");
fillEfforts("agy", parsed.effort || "", modelSelect.value || "", currentModelItems);
}
});
effortSelect.addEventListener("change", () => {
userTouchedModel = true;
const activeAgent = agentSelect.value || "claude";
if (activeAgent === "agy" || activeAgent === "antigravity") {
const nextEff = effortSelect.value || "";
const curVal = modelSelect.value || "";
if (curVal) {
const baseFamily = stripAgyEffortSuffix(curVal).family;
if (!nextEff) {
ensureModelOption(baseFamily, formatBotModelSlug(baseFamily));
modelSelect.value = baseFamily;
} else if (currentModelItems.length) {
const matched = resolveBotModelChoiceId("agy", baseFamily, nextEff, currentModelItems);
if (matched && currentModelItems.some((m) => m?.id === matched)) {
modelSelect.value = matched;
} else {
ensureModelOption(baseFamily, formatBotModelSlug(baseFamily));
modelSelect.value = baseFamily;
}
}
}
}
});
const save = guardedAction(
async () => {
const nextAgent = agentSelect.value || "claude";
const nextModel = modelSelect.value || "";
const nextEffort = allowedEffortsForAgent(nextAgent) ? effortSelect.value || "" : "";
const agentChanged = nextAgent !== curAgent;
const modelChanged = nextModel !== (bot.model || "");
const effortChanged = nextEffort !== (bot.effort || "");
const liveHome = liveBotSessions().find((s) => isHomeBotSession(s));
const res = await ctx.rpc({
action: "bots.update",
bot_id: botId,
agent_id: nextAgent,
...(nextModel ? { model: nextModel } : { clear_model: true }),
...(nextEffort ? { effort: nextEffort } : { clear_effort: true }),
});
if (res?.bot) bot = res.bot;
invalidateBotsCache(ctx, activeHostId(), botId);
if (agentChanged) {
curAgent = nextAgent;
ctx.toast?.(t(liveHome?.working ? "Applied on next turn" : "Saved"));
chatHandle?.refreshBotChatState?.(true)?.catch?.(() => {});
} else {
if (!sheetSignal?.aborted) ctx.closeSheet?.();
const liveHomeStructured = Boolean(
liveHome &&
(isStructuredBotSession(liveHome) ||
isAtRestBotSession(liveHome) ||
hostSupportsBotsStructured(ctx, activeHostId())),
);
if ((modelChanged || effortChanged) && !bot?.paused && liveHome) {
if (liveHomeStructured) {
ctx.toast?.(t(liveHome.working ? "Applied on next turn" : "Saved"));
chatHandle?.refreshBotChatState?.(true)?.catch?.(() => {});
} else if (!liveHome.working) {
await restartBotSession({
sessionId: Number(liveHome.session_id),
toastMessage: t("Session restarted with updated model/effort"),
});
return;
} else {
ctx.toast?.(t("Saved. Restart session after it finishes to apply."), 3500);
}
} else {
ctx.toast?.(t("Saved"));
}
}
await refreshHost(ctx, null).catch(() => {});
await load(true);
},
() => [saveBtn],
() => !ready(),
);
const saveBtn = button(t("Save"), save, "primary");
saveBtn.disabled = !ready();
const hasLive = liveBotSessions().length > 0;
const restartAction = guardedAction(
async () => {
const liveHome = liveBotSessions().find((s) => isHomeBotSession(s));
if (!sheetSignal?.aborted) ctx.closeSheet?.();
await restartBotSession({ sessionId: liveHome ? Number(liveHome.session_id) : null });
},
() => (restartBtn ? [restartBtn] : []),
() => !ready() || Boolean(bot?.paused),
);
const restartBtn =
hasLive && !bot?.paused
? button(t("Restart session"), restartAction, "secondary")
: null;
const form = el("form", undefined, "bot-item-form");
form.addEventListener("submit", (e) => {
e.preventDefault();
ctx.act(save);
});
form.append(
el("label", t("Agent"), "sheet-field-label"),
agentSelect,
el("label", t("Model"), "sheet-field-label"),
modelSelect,
effortLabel,
effortSelect,
saveBtn,
...(restartBtn ? [restartBtn] : []),
);
body.append(form);
});
}
function linkedProjectLabel(ws, repos, t) {
const clean = String(ws || "").trim();
if (!clean) return t("None");
const norm = (p) => String(p || "").trim().replace(/[\\/]+$/, "");
const match = repos.find((r) => r?.path && norm(r.path) === norm(clean));
if (match?.label) return match.label;
return clean.split(/[\\/]/).filter(Boolean).pop() || clean;
}
function openEditProjectSheet() {
if (!bot) return;
const returnTab = panelOpen ? panelTab : null;
snapshotPanelScroll();
const restoreScroll = savedPanelScrollTop;
const repos = (ctx.state.snapshot?.repositories || []).filter((r) => r && !r.removed && r.path);
const curWs = String(bot.workspace || "").trim();
const norm = (p) => String(p || "").trim().replace(/[\\/]+$/, "");
ctx.sheet(
t("Linked project"),
[],
t("Optional. Without one, the bot runs in its own folder."),
(body, sheetSignal) => {
attachPanelReturn(sheetSignal, returnTab, () => true, restoreScroll);
const projSelect = el("select");
projSelect.setAttribute("aria-label", t("Linked project"));
const noneOpt = el("option", t("None (own folder)"));
noneOpt.value = "";
projSelect.append(noneOpt);
const seen = new Set([""]);
let matchedVal = "";
for (const r of repos) {
if (!r.path || seen.has(r.path)) continue;
seen.add(r.path);
const opt = el("option", r.label || r.path.split(/[\\/]/).filter(Boolean).pop() || r.path);
opt.value = r.path;
projSelect.append(opt);
if (curWs && !matchedVal && norm(r.path) === norm(curWs)) matchedVal = r.path;
}
if (curWs && !matchedVal) {
const curOpt = el("option", linkedProjectLabel(curWs, repos, t));
curOpt.value = curWs;
projSelect.append(curOpt);
matchedVal = curWs;
}
projSelect.value = matchedVal;
const save = guardedAction(
async () => {
const nextWs = projSelect.value || "";
const res = await ctx.rpc({
action: "bots.update",
bot_id: botId,
...(nextWs ? { workspace: nextWs } : { clear_workspace: true }),
});
if (res?.bot) bot = res.bot;
if (!sheetSignal?.aborted) ctx.closeSheet?.();
ctx.toast?.(t("Saved"));
await refreshHost(ctx, null).catch(() => {});
await load(true);
},
() => [saveBtn],
() => !ready(),
);
const saveBtn = button(t("Save"), save, "primary");
saveBtn.disabled = !ready();
const form = el("form", undefined, "bot-item-form");
form.addEventListener("submit", (e) => {
e.preventDefault();
ctx.act(save);
});
form.append(
el("label", t("Linked project"), "sheet-field-label"),
projSelect,
saveBtn,
);
body.append(form);
},
);
}
function openEditBotSheet() {
if (!bot) return;
const returnTab = panelOpen ? panelTab : null;
snapshotPanelScroll();
const restoreScroll = savedPanelScrollTop;
ctx.sheet(t("Edit bot"), [], t("Update this bot's name, description, or permission mode."), (body, sheetSignal) => {
attachPanelReturn(sheetSignal, returnTab, () => true, restoreScroll);
const nameInput = el("input");
nameInput.type = "text";
nameInput.value = bot.name || "";
nameInput.placeholder = t("Bot name");
nameInput.setAttribute("aria-label", t("Bot name"));
const descInput = el("textarea");
descInput.rows = 3;
descInput.value = bot.description || "";
descInput.placeholder = t("Description (optional)");
descInput.setAttribute("aria-label", t("Description"));
const permSelect = el("select");
permSelect.setAttribute("aria-label", t("Permission mode"));
for (const [val, lbl] of [
["yolo", t("Autonomous (YOLO)")],
["manual", t("Ask before acting (Manual)")],
]) {
const opt = el("option", lbl);
opt.value = val;
permSelect.append(opt);
}
permSelect.value = bot.permission_mode === "manual" ? "manual" : "yolo";
const save = guardedAction(
async () => {
const nextName = nameInput.value.trim();
if (!nextName) throw Error(t("Bot name is required"));
const res = await ctx.rpc({
action: "bots.update",
bot_id: botId,
name: nextName,
description: descInput.value.trim(),
permission_mode: permSelect.value || "yolo",
});
if (res?.bot) bot = res.bot;
if (!sheetSignal?.aborted) ctx.closeSheet?.();
ctx.toast?.(t("Saved"));
await refreshHost(ctx, null).catch(() => {});
await load(true);
},
() => [saveBtn],
() => !ready(),
);
const saveBtn = button(t("Save"), save, "primary");
saveBtn.disabled = !ready();
const form = el("form", undefined, "bot-item-form");
form.addEventListener("submit", (e) => {
e.preventDefault();
ctx.act(save);
});
form.append(
el("label", t("Name"), "sheet-field-label"),
nameInput,
el("label", t("Description"), "sheet-field-label"),
descInput,
el("label", t("Permission mode"), "sheet-field-label"),
permSelect,
saveBtn,
);
body.append(form);
});
}
function openDeleteBotSheet() {
if (!bot) return;
const returnTab = panelOpen ? panelTab : null;
snapshotPanelScroll();
const restoreScroll = savedPanelScrollTop;
let deleted = false;
ctx.sheet(
t("Delete Bot"),
[],
t("Remove '{0}' from Krill?", bot.name || botId),
(body, sheetSignal) => {
attachPanelReturn(sheetSignal, returnTab, () => !deleted, restoreScroll);
let deleteHome = false;
const homeToggle = button(
t("Also delete bot folder on desktop"),
() => {
deleteHome = !deleteHome;
homeToggle.className = deleteHome ? "filter-chip active" : "filter-chip";
homeToggle.setAttribute("aria-pressed", String(deleteHome));
},
"filter-chip",
);
homeToggle.setAttribute("aria-pressed", "false");
const confirmDelete = guardedAction(
async () => {
await ctx.rpc({
action: "bots.delete",
bot_id: botId,
delete_home: deleteHome,
});
deleted = true;
const hid = activeHostId();
const bucket = botsCacheBucket(ctx, hid);
if (bucket.hub) {
bucket.hub.bots = (bucket.hub.bots || []).filter((b) => b.id !== botId);
bucket.hub.etag = null;
}
for (const k of Array.from(bucket.details.keys())) {
if (k.startsWith(`${botId}:`)) bucket.details.delete(k);
}
bucket.activeSessions.delete(botId);
saveBotsSeed(bucket);
if (!sheetSignal?.aborted) ctx.closeSheet?.();
ctx.toast?.(t("Bot deleted"));
await refreshHost(ctx, null).catch(() => {});
ctx.syncTabBar?.();
ctx.go("/bots", true);
},
() => [delBtn, homeToggle],
() => !ready(),
);
const delBtn = button(t("Delete Bot"), confirmDelete, "primary danger");
delBtn.disabled = !ready();
const box = el("div", undefined, "bot-item-form");
box.append(homeToggle, delBtn);
body.append(box);
},
);
}
function openRenameChatSheet(sess) {
const sid = Number(sess?.session_id);
if (!Number.isSafeInteger(sid) || sid <= 0) return;
ctx.sheet(t("Rename chat"), [], t("Choose a new title for this chat."), (body, sheetSignal) => {
const form = el("form", undefined, "bot-item-form");
const titleInput = el("input");
titleInput.type = "text";
titleInput.value = String(sess?.label || "");
titleInput.placeholder = t("Chat title");
titleInput.setAttribute("aria-label", t("Chat title"));
const save = guardedAction(
async () => {
const nextTitle = titleInput.value.trim();
if (!nextTitle) throw Error(t("Title is required"));
await ctx.rpc({
action: "bots.chat.rename",
bot_id: botId,
session_id: sid,
title: nextTitle,
});
if (!sheetSignal?.aborted) ctx.closeSheet?.();
ctx.toast?.(t("Chat renamed"));
await load(true);
},
() => [saveBtn],
() => !ready(),
);
const saveBtn = button(t("Save"), save, "primary");
saveBtn.disabled = !ready();
form.addEventListener("submit", (e) => {
e.preventDefault();
ctx.act(save);
});
form.append(titleInput, saveBtn);
body.append(form);
});
}
function renderOffersCards() {
const pending = pendingOffers();
if (!pending.length) return [];
return pending.map((offer) => {
const offerKey = `${activeHostId() || "local"}:${offer.offer_id}`;
const card = el("div", undefined, "bots-row bot-offer-row");
const main = el("div", undefined, "bots-row-main");
main.append(el("strong", offer.name || t("New Bot")));
if (offer.purpose) main.append(el("small", offer.purpose, "muted"));
const actions = el("div", undefined, "bots-row-actions");
const createBtn = button(
t("Create bot"),
() => {
if (busyOffers.has(offerKey) || !ready()) return;
const host = resolveHostConn(ctx, null);
openCreateBotSheet(ctx, t, () => load(true), host ? [host] : [], {
prefill: { name: offer.name || "", description: offer.purpose || "" },
onCreated: async (createdBot, hid) => {
await rpcHost(ctx, hid ?? activeHostId(), {
action: "bots.offers.resolve",
offer_id: offer.offer_id,
...(createdBot?.id ? { created: createdBot.id } : {}),
}).catch(() => {});
},
});
},
"primary small",
);
const dismissBtn = button(
t("Not now"),
async () => {
if (busyOffers.has(offerKey) || !ready()) return;
busyOffers.add(offerKey);
createBtn.disabled = dismissBtn.disabled = true;
try {
await rpcHost(ctx, activeHostId(), {
action: "bots.offers.resolve",
offer_id: offer.offer_id,
});
offers = offers.filter((o) => o.offer_id !== offer.offer_id);
ctx.toast?.(t("Offer dismissed"));
await load(true);
} finally {
busyOffers.delete(offerKey);
if (!ctx.signal.aborted) draw();
}
},
"ghost small",
);
createBtn.disabled = dismissBtn.disabled = !ready() || busyOffers.has(offerKey);
actions.append(createBtn, dismissBtn);
card.append(main, actions);
return card;
});
}
function openBotSwitcherSheet() {
const now = Date.now();
const botsList = sortBotsForDisplay(
allBots.length ? allBots : bot ? [bot] : [],
allItems,
allBotSessions,
);
ctx.sheet(t("Switch bot"), [], "", (body) => {
const grp = el("div", undefined, "sheet-group");
if (!botsList.length) {
grp.append(el("p", t("No other bots"), "empty"));
} else {
for (const b of botsList) {
const isCurrent = b.id === botId;
const bPendingAccess = allRequests.filter((r) => r.bot_id === b.id && r.status === "pending").length;
const needs = isCurrent
? currentNeedsCount()
: allItems.filter(
(i) => i.owner_bot_id === b.id && i.status === "needs_you" && !isActivelySnoozed(i, now),
).length + bPendingAccess;
const bWorkingItems = (isCurrent ? items : allItems).filter(
(i) => i.owner_bot_id === b.id && i.status === "working" && !isActivelySnoozed(i, now),
).length;
const bSessions = allBotSessions.filter((s) => s.bot_id === b.id);
const bLive = bSessions.filter((s) => isReadyBotSession(s));
const bWorkingCount = Math.max(bLive.filter((s) => s.working).length, bWorkingItems);
const working = bWorkingCount > 0;
const bConnErr = isCurrent
? statuses.some((st) => st.enabled && st.state === "error")
: allStatuses.some((st) => st.bot_id === b.id && st.enabled && st.state === "error");
const hasErr =
!b.paused &&
(bSessions.some((s) => Boolean(s.last_error)) || bConnErr);
const row = button(
"",
() => {
ctx.closeSheet?.();
if (!isCurrent) openBotDetail(ctx, b.id, b._hostId ?? activeHostId(), "chat");
},
"sheet-action device-sheet-row bot-switcher-row",
);
row.dataset.switchBotId = b.id;
row.setAttribute("aria-label", b.name);
const av = renderAvatar(el, b, avatars.get(b.id));
av.classList.add("bot-avatar-sm");
const copy = el("span", undefined, "device-sheet-copy");
copy.append(el("strong", b.name));
const subStatusText = b.paused
? t("Paused")
: hasErr
? t("Error")
: working
? (bWorkingCount > 1 ? t("{0} working", bWorkingCount) : t("Working"))
: bLive.length > 0
? t(bLive.every((s) => isAtRestBotSession(s)) ? "Ready" : "Active")
: t("Inactive");
const sub = [
refusalAgentLabel(b.agent_id, t),
subStatusText,
needs > 0 ? t("{0} needs you", needs) : null,
]
.filter(Boolean)
.join(" · ");
copy.append(el("small", sub, "muted"));
row.append(av, copy);
if (needs > 0) {
row.append(el("span", needs > 99 ? "99+" : String(needs), "bot-seg-badge"));
}
if (isCurrent) {
const chk = el("span", undefined, "device-sheet-check");
chk.append(ctx.icon("check"));
row.append(chk);
}
grp.append(row);
}
}
body.append(grp);
if (allGroups.length) {
body.append(el("p", t("Group chats"), "sheet-section-label eyebrow"));
const gWrap = el("div", undefined, "sheet-group");
for (const g of allGroups) {
const row = button(
"",
() => {
ctx.closeSheet?.();
const gHostId = g._hostId ?? activeHostId();
if (ctx.state?.ui) ctx.state.ui.activeBotGroup = { id: g.id, hostId: gHostId };
const gRoute = gHostId
? `/host/${encodeURIComponent(gHostId)}/bots/group/${encodeURIComponent(g.id)}`
: `/bots/group/${encodeURIComponent(g.id)}`;
ctx.go(gRoute);
},
"sheet-action device-sheet-row",
);
row.setAttribute("aria-label", g.name);
const av = el("span", undefined, "bot-avatar bot-avatar-sm bot-group-avatar");
av.append(ctx.icon("chat"));
const copy = el("span", undefined, "device-sheet-copy");
copy.append(el("strong", g.name));
gWrap.append(row);
row.append(av, copy, ctx.icon("chevronRight"));
}
body.append(gWrap);
}
const actionsGrp = el("div", undefined, "sheet-group");
const newBotRow = button(
t("New Bot"),
() => {
ctx.closeSheet?.();
openCreateBotSheet(ctx, t, () => load(true), [resolveHostConn(ctx, null)].filter(Boolean), {
bots: allBots.length ? allBots : bot ? [bot] : [],
});
},
"sheet-action provider",
"plus",
);
newBotRow.disabled = !ready();
actionsGrp.append(newBotRow);
body.append(actionsGrp);
});
}
function openSessionActionSheet(sess) {
const live = liveBotSessions();
const dormant = dormantUserChats();
const isLive = isReadyBotSession(sess);
const idx = live.findIndex((s) => Number(s.session_id) === Number(sess.session_id));
const sid = Number(sess.session_id);
const lbl = sessionTabLabel(sess, idx >= 0 ? idx : 0, isLive ? live : botSessions);
const actions = [];
if (!isLive && !bot?.paused) {
actions.push({
label: t("Resume chat"),
primary: true,
action: () => startOrOpenBotChat(undefined, { sessionId: sid }),
});
}
actions.push({
label: t("Open in terminal"),
action: () =>
openBotTerminalSession(ctx, t, sid, null, {
botId,
botSess: sess,
onTakeover: () => load(true).catch(() => {}),
}),
});
if (
isLive &&
!bot?.paused &&
(isStructuredBotSession(sess) || isAtRestBotSession(sess) || hostSupportsBotsStructured(ctx, activeHostId()))
) {
actions.push({
label: t("Clear context"),
action: guardedAction(() => clearBotChatSession(sid)),
});
}
if (!isHomeBotSession(sess)) {
if (!bot?.paused) {
actions.push({
label: t("Home Chat"),
action: () => goHomeChat(),
});
}
actions.push(
{
label: t("Rename chat"),
action: () => openRenameChatSheet(sess),
},
{
label: t("Regenerate title"),
action: guardedAction(async () => {
await ctx.rpc({ action: "bots.chat.regenerate_title", bot_id: botId, session_id: sid });
ctx.toast?.(t("Title updated"));
await load(true);
}),
},
);
}
if (live.length + dormant.length > 1 || !isHomeBotSession(sess)) {
actions.push({
label: t("Switch chat"),
action: () => openSessionsListSheet(),
});
}
if (isLive && !bot?.paused) {
actions.push({
label: t("Restart session"),
action: guardedAction(async () => {
await restartBotSession({ sessionId: sid });
}),
});
}
if (isLive) {
const stopSessionAction = guardedAction(async () => {
await ctx.rpc({ action: "bots.sessions.stop", bot_id: botId, session_id: sid });
ctx.toast?.(t("Session stopped"));
await refreshHost(ctx, null).catch(() => {});
ctx.syncTabBar?.();
await load(true);
});
actions.push({
label: t("Stop"),
danger: true,
action: stopSessionAction,
});
}
ctx.sheet(lbl, actions, t(botSessionStatusLabel(sess, isLive)));
}
function openSessionsListSheet() {
const live = liveBotSessions();
const dormant = dormantUserChats();
const orch = ctx.state.snapshot?.orchestration;
const runs = Array.isArray(orch?.runs) ? orch.runs : [];
const dispatches = Array.isArray(orch?.dispatches) ? orch.dispatches : [];
const appendWorkerRows = (container, sid) => {
const runIds = new Set(runs.filter((r) => Number(r.coordinator_session_id) === sid).map((r) => r.id));
if (!runIds.size) return;
for (const d of dispatches.filter((d) => runIds.has(d.run_id))) {
const wRow = el("div", undefined, "bots-row bot-worker-tree-row");
wRow.style.paddingLeft = "28px";
const wMain = el("div", undefined, "bots-row-main");
wMain.append(el("span", d.worker_name || d.id), el("small", `${d.agent || "worker"} · ${d.status || ""}`, "muted"));
wRow.append(ctx.dot(d.status === "active" ? "working" : "unknown"), wMain);
container.append(wRow);
}
};
const sheetTitle = t("Chats ({0})", live.length + dormant.length);
ctx.sheet(sheetTitle, [], "", (body, sheetSignal) => {
const grp = el("div", undefined, "sheet-group");
if (!live.length) {
grp.append(el("p", t("No active chats"), "empty"));
} else {
live.forEach((s, idx) => {
const sid = Number(s.session_id);
const isActive = Number(activeSessionId) === sid;
const lbl = sessionTabLabel(s, idx, live);
const row = el("div", undefined, "tab-sheet-row");
const mainBtn = button(
"",
() => {
archivedChatView = !isHomeBotSession(s);
setActiveSession(sid);
ctx.closeSheet?.();
draw();
},
"tab-sheet-main",
);
mainBtn.dataset.sessionTabId = String(sid);
mainBtn.setAttribute("aria-label", lbl);
const copy = el("span", undefined, "tab-sheet-copy");
copy.append(
el("strong", lbl),
el("small", t(botSessionStatusLabel(s, true)), "muted"),
);
mainBtn.append(ctx.dot(s.working ? "working" : "connected"), copy);
if (isActive) {
const chk = el("span", undefined, "tab-sheet-check");
chk.append(ctx.icon("check"));
mainBtn.append(chk);
}
const stopRow = guardedAction(
async () => {
await ctx.rpc({ action: "bots.sessions.stop", bot_id: botId, session_id: sid });
ctx.toast?.(t("Session stopped"));
if (!sheetSignal?.aborted) ctx.closeSheet?.();
await refreshHost(ctx, null).catch(() => {});
ctx.syncTabBar?.();
await load(true);
},
() => [stopBtn],
() => !ready(),
);
const stopBtn = button(
t("Stop"),
stopRow,
"icon-button tab-sheet-close",
"close",
);
stopBtn.disabled = !ready();
row.append(mainBtn, stopBtn);
grp.append(row);
appendWorkerRows(grp, sid);
});
}
body.append(grp);
if (dormant.length) {
body.append(el("p", t("Past chat archive"), "sheet-section-label eyebrow"));
const dormGrp = el("div", undefined, "sheet-group");
dormant.forEach((s, idx) => {
const sid = Number(s.session_id);
const isActive = Number(activeSessionId) === sid;
const lbl = sessionTabLabel(s, idx, botSessions);
const row = el("div", undefined, "tab-sheet-row");
const mainBtn = button(
"",
() => {
archivedChatView = !isHomeBotSession(s);
setActiveSession(sid);
ctx.closeSheet?.();
draw();
},
"tab-sheet-main",
);
mainBtn.dataset.sessionTabId = String(sid);
mainBtn.dataset.dormantSession = "true";
mainBtn.setAttribute("aria-label", lbl);
const copy = el("span", undefined, "tab-sheet-copy");
copy.append(
el("strong", lbl),
el("small", t("Exited"), "muted"),
);
mainBtn.append(ctx.dot("unknown"), copy);
if (isActive) {
const chk = el("span", undefined, "tab-sheet-check");
chk.append(ctx.icon("check"));
mainBtn.append(chk);
}
row.append(mainBtn);
dormGrp.append(row);
appendWorkerRows(dormGrp, sid);
});
body.append(dormGrp);
}
const actionsGrp = el("div", undefined, "sheet-group");
if (!bot?.paused && !live.some(isHomeBotSession)) {
actionsGrp.append(
button(
t("Home Chat"),
() => {
ctx.closeSheet?.();
return goHomeChat();
},
"sheet-action provider",
"chat",
),
);
}
if (Number.isSafeInteger(Number(activeSessionId)) && Number(activeSessionId) > 0) {
const curSessObj = botSessions.find((s) => Number(s.session_id) === Number(activeSessionId)) || null;
actionsGrp.append(
button(
t("Open in terminal"),
() => {
ctx.closeSheet?.();
return openBotTerminalSession(ctx, t, activeSessionId, null, {
botId,
botSess: curSessObj,
onTakeover: () => load(true).catch(() => {}),
});
},
"sheet-action provider",
"terminal",
),
);
}
body.append(actionsGrp);
});
}
function openBotMoreSheet() {
const live = liveBotSessions();
const dormant = dormantUserChats();
const activeSess = live.find((s) => Number(s.session_id) === Number(activeSessionId));
const curSid = Number(activeSessionId);
const hasActiveSid = Number.isSafeInteger(curSid) && curSid > 0;
const activeExited = hasActiveSid && isBotSessionExited(curSid);
const curDisp = currentDisplayedSession(live)?.sess;
const onSecondary = Boolean(curDisp && !isHomeBotSession(curDisp));
const workingTarget = activeSess?.working ? activeSess : null;
const actions = [];
if (activeExited && !bot?.paused) {
actions.push({
label: t("Resume chat"),
action: () => startOrOpenBotChat(undefined, { sessionId: curSid }),
});
}
if (onSecondary && !bot?.paused) {
actions.push({
label: t("Home Chat"),
action: () => { archivedChatView = false; return goHomeChat(); },
});
}
const orchForMore = ctx.state.snapshot?.orchestration;
const runsForMore = Array.isArray(orchForMore?.runs) ? orchForMore.runs : [];
const dispatchesForMore = Array.isArray(orchForMore?.dispatches) ? orchForMore.dispatches : [];
const moreSids = new Set([...live, ...dormant].map((s) => Number(s.session_id)));
const moreRunIds = new Set(runsForMore.filter((r) => moreSids.has(Number(r.coordinator_session_id))).map((r) => r.id));
const hasOrchWorkers = moreRunIds.size > 0 && dispatchesForMore.some((d) => moreRunIds.has(d.run_id));
if (live.length + dormant.length > 1 || onSecondary || hasOrchWorkers) {
actions.push({
label: t("Switch chat"),
action: () => openSessionsListSheet(),
});
}
if (hasActiveSid) {
if (typeof chatHandle?.openSearch === "function") {
actions.push({
label: t("Search messages"),
action: () => chatHandle.openSearch(),
});
}
actions.push({
label: t("Open in terminal"),
action: () =>
openBotTerminalSession(ctx, t, curSid, null, {
botId,
botSess: curDisp || null,
onTakeover: () => load(true).catch(() => {}),
}),
});
}
if (
!bot?.paused &&
hasActiveSid &&
!activeExited &&
(isStructuredBotSession(curDisp) || isAtRestBotSession(curDisp) || hostSupportsBotsStructured(ctx, activeHostId()))
) {
actions.push({
label: t("Clear context"),
action: guardedAction(() => clearBotChatSession(curSid)),
});
}
if (!bot?.paused && hasActiveSid && !activeExited) {
actions.push({
label: t("Restart session"),
action: guardedAction(async () => {
await restartBotSession({ sessionId: curSid });
}),
});
}
if (workingTarget) {
actions.push({
label: t("Stop active work"),
danger: true,
action: guardedAction(async () => {
await ctx.rpc({
action: "bots.sessions.stop",
bot_id: botId,
session_id: Number(workingTarget.session_id),
});
ctx.toast?.(t("Session stopped"));
await refreshHost(ctx, null).catch(() => {});
ctx.syncTabBar?.();
await load(true);
}),
});
}
actions.push(
{
label: t("Switch bot"),
action: () => openBotSwitcherSheet(),
},
{
label: t("Refresh"),
action: () => load(true),
},
);
if (bot) {
actions.push({
label: t(bot.paused ? "Resume" : "Pause"),
action: guardedAction(async () => {
const nextPaused = !bot.paused;
const res = await ctx.rpc({ action: "bots.update", bot_id: botId, paused: nextPaused });
if (res?.bot) bot = res.bot;
ctx.toast?.(t(nextPaused ? "Bot paused" : "Bot resumed"));
await refreshHost(ctx, null).catch(() => {});
await load(true);
}),
});
}
actions.push({
label: t("Bot settings"),
action: () => openBotPanelSheet("settings"),
});
ctx.sheet(bot?.name || botId, actions, headerSub.textContent || "");
}
function panelDataSig(tab) {
if (tab === "automations") {
return JSON.stringify([
"automations",
ready(),
failure || "",
Boolean(bot?.paused),
bot?.schedules || [],
upcoming,
events,
lookAroundBusy,
[...busyAutomations],
[...busyEventRules],
]);
}
if (tab === "settings") {
const activeRepos = (ctx.state.snapshot?.repositories || []).filter((r) => r && !r.removed && r.path);
return JSON.stringify([
"settings",
ready(),
failure || "",
bot
? [
bot.id,
bot.name,
bot.paused,
bot.permission_mode,
bot.agent_id,
bot.model,
bot.effort,
bot.workspace,
bot.connectors,
bot.mcp_tools,
]
: null,
getBotModelCatalogEntry(canonicalBotAgent(bot?.agent_id || ""))?.items?.length || 0,
activeRepos.map((r) => [r.path, r.label]),
statuses,
toolsLoaded,
toolsLoading,
toolsData,
requests.filter((r) => r.status === "pending").map((r) => [r.token, r.status, r.sender_name]),
pauseBusy,
permissionBusy,
modelChipBusy,
connectorsReloadBusy,
soulLoaded,
soulLoading,
topics.length,
tidyStatus?.last_run_ms || 0,
[...busyConnectors],
[...busyMcpTools],
]);
}
return JSON.stringify([
"items",
ready(),
loading,
failure || "",
itemStatusFilter,
includeClosed,
includeSnoozed,
itemsCursor || "",
expandedItemUid || "",
userCollapsedExpanded,
inlineRoomRev,
Boolean(bot?.paused),
[...itemBusy],
Math.floor(Date.now() / 60000),
items.map((it) => [
it.uid,
workerSig(it),
workerStep(ctx, t, it),
it.status,
it.title,
it.description,
it.done_means,
it.waiting_reason,
it.snoozed_until_ms,
it.updated_at_ms,
it.links?.length || 0,
it.events?.length || 0,
it.events?.length ? it.events[it.events.length - 1]?.id : null,
]),
pendingOffers().map((o) => [o.offer_id, o.name, o.purpose]),
[...busyOffers],
suggestions.map((s) => [s.id, s.title, s.why, s.ask]),
requests.filter((r) => r.status === "pending").map((r) => [r.token, r.status]),
submitReply.isBusy(),
replyDraftKey(),
]);
}
const itemDraftKey = (item) => `bot-item:${item._hostId ? `${item._hostId}:` : ""}${item.uid}`;
function currentWorkroomItem() {
if (!workroomItemId) return null;
const liveCur = items.find((it) => it.uid === workroomItemId);
if (liveCur) workroomItemSnapshot = liveCur;
return workroomItemSnapshot;
}
function applyWorkroomItemUpdate(updated) {
if (!updated?.uid) return;
const isOpen = workroomItemId === updated.uid;
const old = items.find((it) => it.uid === updated.uid) || (isOpen ? workroomItemSnapshot : null);
// The daemon leaves these two out once the wait is over.
const merged = { ...old, waiting_reason: null, waiting_since_ms: null, ...updated };
if (isOpen) workroomItemSnapshot = merged;
items = isClosedItem(merged) && !includeClosed
? items.filter((it) => it.uid !== merged.uid)
: items.map((it) => (it.uid === merged.uid ? merged : it));
}
// Every item change: show the returned item at once, then refresh.
async function runItemAction(cur, fn, toastMsg) {
if (!cur || itemBusy.has(cur.uid) || !ready()) return;
const release = () => {
if (itemBusy.delete(cur.uid) && !ctx.signal.aborted) draw();
};
itemBusy.add(cur.uid);
workroomDeliveryNote = null;
if (panelOpen) renderBotPanel();
try {
const res = await fn();
if (ctx.signal.aborted) return;
if (toastMsg) ctx.toast?.(t(toastMsg));
wrFetchKey = "";
if (res?.item) {
applyWorkroomItemUpdate(res.item);
release();
}
await refreshHost(ctx, cur._hostId).catch(() => {});
ctx.syncTabBar?.();
await load(true);
} finally {
release();
}
}
const updateItem = (cur, patch, toastMsg) =>
runItemAction(cur, async () => {
const res = await rpcHost(ctx, cur._hostId, { action: "bots.item.update", item_id: cur.uid, ...patch });
wrMode = "";
return res;
}, toastMsg);
const finishItem = (cur, note) =>
runItemAction(cur, async () => {
const res = await rpcHost(ctx, cur._hostId, { action: "bots.item.update", item_id: cur.uid, status: "done", ...(note ? { comment: note } : {}) });
if (note) clearItemDraft(cur, note);
return res;
}, "Done");
// Drops the sent text only; anything typed meanwhile stays.
function clearItemDraft(cur, sent) {
const open = workroomItemId === cur.uid;
if (open && wrInput.value.trim() === sent) wrInput.value = "";
setBotDraft(ctx, itemDraftKey(cur), open ? wrInput.value : "");
sizeWrInput();
}
function replyToItem(it) {
if (!chatHandle?.setReplyTarget) return openWorkroom(it);
ctx.closeSheet?.();
chatHandle.setReplyTarget({ itemId: it.uid, isBotItem: true, excerpt: it.title || it.description || "" });
}
function sizeWrInput() {
if (!wrInput.style) return;
wrInput.style.height = "auto";
const h = wrInput.scrollHeight || 0;
wrInput.style.height = h > 0 ? `${Math.min(120, Math.max(44, h))}px` : "";
}
function setWrMode(mode) {
const cur = currentWorkroomItem();
wrMode = mode;
const waiting = mode === "wait";
if (waiting || mode === "link") {
wrAuxInput.value = waiting ? String(cur?.waiting_reason || "") : "";
wrAuxInput.placeholder = waiting ? t("What is it waiting on?") : "https://...";
wrAuxInput.setAttribute("aria-label", t(waiting ? "Waiting on" : "Link URL"));
relabel(wrAuxSave, t(waiting ? "Mark waiting" : "Add link"));
}
syncWorkroom();
if (!wrAux.hidden) wrAuxInput.focus?.({ preventScroll: true });
}
function saveWrAux() {
const cur = currentWorkroomItem();
const raw = wrAuxInput.value.trim();
if (wrMode === "link") {
if (!raw) throw Error(t("Enter a link"));
return runItemAction(cur, async () => {
const res = await rpcHost(ctx, cur._hostId, { action: "bots.item.link", item_id: cur.uid, link: /^https?:\/\//i.test(raw) ? { url: raw } : { file: raw } });
wrMode = "";
return res;
}, "Link added");
}
if (!raw || /[\r\n]/.test(raw) || [...raw].length > 200) throw Error(t("Waiting reason must be a single line (max 200 chars)"));
return updateItem(cur, { status: "waiting", waiting_reason: raw }, "Marked waiting");
}
function resetWorkroom(item) {
wrVoice?.cleanup?.();
wrVoice?.el?.remove?.();
wrVoice = null;
workroomItemId = item?.uid || null;
workroomItemSnapshot = item || null;
workroomTab = "chat";
workroomData = workroomDeliveryNote = wrPending = wrChoices = null;
workroomStatus = "idle";
workroomStopConfirm = wrShowAll = false;
wrFetchKey = wrMode = "";
openFolds.clear();
wrFiles.clear();
wrSigs.clear();
}
function closeWorkroomView() {
const from = workroomItemId;
resetWorkroom(null);
wrWrap.hidden = true;
panelBody.hidden = panelNav.bar.hidden = false;
lastPanelSig = null;
if (!from || !panelOpen) return;
panelBody.scrollTop = savedPanelScrollTop;
const target = [...cardMap.values()].find((c) => c.current.uid === from);
(target?.head || target?.open)?.focus?.({ preventScroll: true });
}
function openWorkroom(item) {
if (!item?.uid) return;
resetWorkroom(item);
wrInput.value = ctx.state.drafts?.get?.(itemDraftKey(item)) || "";
wrVoice = M.voice?.attach?.(wrInput, wrForm, {
ctx,
targetKind: "item",
targetId: () => item.uid,
hostId: () => item._hostId || ctx.activeHostId?.(),
rpc: (req) => rpcHost(ctx, item._hostId, req),
beforeNode: wrSendBtn,
}) || null;
renderBotPanel();
wrScroll.scrollTop = 0;
sizeWrInput();
wrTitleEl.focus?.({ preventScroll: true });
}
const workerSig = (cur) => {
const w = itemWorker(ctx, cur);
return w ? `${w.id}:${w.status}:${w.live?.state || ""}` : "";
};
const roomKey = (cur, worker) => `${cur.uid}|${cur.updated_at_ms || ""}|${cur.status}|${worker}`;
function loadWorkroom(cur) {
const worker = workerSig(cur);
const seq = ++workroomFetchSeq;
wrFetchKey = roomKey(cur, worker);
wrFetchedAt = Date.now();
if (!hostSupportsBotsWorkroom(ctx, cur._hostId)) {
workroomStatus = "fallback";
return;
}
workroomStatus = "loading";
const settle = (status, res) => {
if (ctx.signal.aborted || seq !== workroomFetchSeq || workroomItemId !== cur.uid) return;
workroomStatus = status;
if (status === "ok") {
workroomData = res?.workroom || null;
applyWorkroomItemUpdate(res?.item);
wrFetchKey = roomKey(currentWorkroomItem(), worker);
}
syncWorkroom();
};
rpcHost(ctx, cur._hostId, { action: "bots.item.workroom", item_id: cur.uid }).then((res) => settle("ok", res), () => settle("error"));
}
async function submitWorkroomFollowup() {
const cur = currentWorkroomItem();
const text = wrInput.value.trim();
if (!cur || !text || itemBusy.has(cur.uid) || !ready()) return;
const asking = cur.status === "needs_you";
const answer = asking ? buildFreeTextAnswerPayload(cur, text) : null;
const modern = hostSupportsBotsWorkroom(ctx, cur._hostId);
// Only an answer can say which of several open questions it is for.
const req = asking && (answer.decision_id || !modern)
? { action: "bots.item.answer", ...answer }
: modern
? { action: "bots.item.followup", text, request_id: newWrRequestId() }
: { action: "bots.item.update", comment: text };
const giveBack = () => {
wrPending = null;
if (workroomItemId !== cur.uid) return;
wrInput.value = [text, wrInput.value.trim()].filter(Boolean).join("\n");
setBotDraft(ctx, itemDraftKey(cur), wrInput.value);
sizeWrInput();
syncWorkroom();
};
wrVoice?.onSend?.(text);
wrPending = text;
wrInput.value = "";
sizeWrInput();
try {
await runItemAction(cur, async () => {
const res = await rpcHost(ctx, cur._hostId, { ...req, item_id: cur.uid });
if (res?.delivery === "rejected") giveBack();
else {
wrPending = null;
clearItemDraft(cur, text);
}
workroomDeliveryNote = deliveryNote(req.action, res);
return res;
});
} catch (e) {
giveBack();
throw e;
}
}
const WORKROOM_REASONS = [
[/paused/i, "The bot is paused. Resume it, then send again."],
[/waiting for approval/i, "The worker is waiting for approval and will read this afterwards."],
[/multiple worker/i, "Several workers are linked, so the bot will pass this on."],
[/already settled/i, "The worker has finished, so the bot will pick this up."],
[/borrowed/i, "This worker runs in your own session. Open the session to stop it."],
[/not active|no (?:active )?worker|not found/i, "The worker is no longer running."],
];
const workroomReason = (raw) => {
const hit = raw && WORKROOM_REASONS.find(([re]) => re.test(raw));
return hit ? t(hit[1]) : raw ? safeMsg(raw, t) : "";
};
function deliveryNote(action, res) {
if (action !== "bots.item.followup") return { tone: "delivered", text: t(action === "bots.item.answer" ? "Answer sent" : "Delivered") };
const tone = ["queued", "rejected"].includes(res?.delivery) ? res.delivery : "delivered";
const why = workroomReason(res?.reason);
if (tone === "rejected") return { tone, text: why || t("Rejected") };
const to = res?.routed_to === "worker_session" ? workroomData?.worker_name || t("Worker") : bot?.name;
const queued = tone === "queued";
const head = to ? t(queued ? "Queued for {0}" : "Delivered to {0}", to) : t(queued ? "Queued" : "Delivered");
return { tone, text: [head, why].filter(Boolean).join(". ") };
}
// One tap corrects where the bot put a message. Resolves to whether anything moved.
async function rerouteItem(cur, mode) {
if (!ready()) throw Error(t("Reconnect to desktop first"));
let moved;
await runItemAction(cur, async () => {
const res = await rpcHost(ctx, cur._hostId, { action: "bots.item.reroute", item_id: cur.uid, mode, request_id: newWrRequestId() });
moved = res?.rerouted;
ctx.toast?.(moved ? t(mode === "merge_into" ? "Merged into the main chat" : MOVES[mode]) : /paused/.test(res?.reason) ? workroomReason(res.reason) : t("This work can't be moved now."));
return res;
});
return moved;
}
const stopWorkroomWorker = (cur) =>
runItemAction(cur, async () => {
const res = await rpcHost(ctx, cur._hostId, { action: "bots.item.stop_worker", item_id: cur.uid, request_id: newWrRequestId() });
workroomStopConfirm = false;
workroomDeliveryNote = res?.stopped === true
? { tone: "delivered", text: t("Session stopped") }
: { tone: "rejected", text: workroomReason(res?.reason) || t("Could not stop worker") };
return res;
});
// Rebuilds only what changed, so focus, open folds and scroll survive refreshes.
function repaint(node, sigParts, build) {
const sig = JSON.stringify(sigParts);
if (wrSigs.get(node) === sig) return;
wrSigs.set(node, sig);
sync(node, build());
}
const openItemImage = (cur) => (path, name) =>
M.openImageViewer?.({ path, name, hostId: cur._hostId, rpc: (req) => rpcHost(ctx, cur._hostId, req) });
function foldText(cur, key, text, cls, rich, whole) {
const box = el("div", rich ? undefined : text, `${cls} bot-fold`);
if (rich) box.append(typeof M.chat?.renderRichText === "function"
? M.chat.renderRichText(el, text, { t, preserveLineBreaks: true, onImageChip: openItemImage(cur) })
: el("p", text));
if (whole || (text.length <= 160 && text.split("\n").length <= 3)) return [box];
const more = button("", () => {
if (!openFolds.delete(key)) openFolds.add(key);
paint();
}, "text-button bot-fold-btn");
const paint = () => {
const open = openFolds.has(key);
box.classList.toggle("is-folded", !open);
relabel(more, t(open ? "Show less" : "Show more"));
more.setAttribute("aria-expanded", String(open));
};
paint();
return [box, more];
}
function decisionSig(cur) {
const w = waitingQuestion(cur);
if (!w) return bodySig(latestBotContext(cur)?.text || cur.description);
return [w.event.id, w.answered, w.decisions.map((d, i) => [
d.question, d.multi, d.recommended, d.options,
[...(multiPicks.get(`${cur._hostId || "local"}:${cur.uid}:${w.event.id}:${i}`) || [])],
])];
}
// What the bot said with its question, unless it only repeats the question.
const gateText = (cur) => {
const said = latestBotContext(cur);
const text = said && !isOwnerActor(said.event?.actor) ? cleanLegacyWorkerContext(said.text, t) : "";
return waitingQuestion(cur)?.decisions.some((d) => String(d.question).trim() === text) ? "" : text;
};
function renderGate(cur, off, text) {
// Kept while the question is the same, so a new bot message never interrupts typing.
const sig = JSON.stringify([off, decisionSig(cur)]);
if (wrChoices?.sig !== sig) wrChoices = { sig, nodes: buildDecisionNodes(ctx, t, {
item: cur, disabled: off, ready, onRerender: syncWorkroom,
onSubmitAnswer: (payload) => runItemAction(cur, () => rpcHost(ctx, cur._hostId, { action: "bots.item.answer", item_id: cur.uid, ...payload }), "Answer sent"),
}) };
const choices = wrChoices.nodes;
return [
el("strong", t("Needs you")),
...(text ? foldText(cur, "gate", text, "bot-item-context-text", true, !choices.length) : []),
...(choices.length ? choices : [el("p", t("Review this update, then mark it done or reply with what to change."), "bot-plain-confirm-hint")]),
];
}
// The snapshot fills this in at once; the workroom reply adds the rest.
function roomWorker(cur) {
const d = itemWorker(ctx, cur);
return d || workroomData
? { ...(d && { dispatch_id: d.id, worker_name: d.worker_name, worker_state: d.status, started_at_ms: d.started_at_ms, ended_at_ms: d.ended_at_ms, worker_summary: d.summary, session_id: d.live && d.session_id }), ...workroomData }
: null;
}
const spanText = (from, to) => (from ? M.formatAge?.(to ? Date.now() - Math.max(60000, to - from) : Number(from), t) || "" : "");
function heroRows(cur, w, step) {
const count = itemWorkerIds(cur).length;
return [
[cur.status === "canceled" ? "Canceled" : "Done", isClosedItem(cur) && cur.close_note],
["Done means", cur.done_means],
["Waiting on", [cur.waiting_reason, cur.waiting_reason && spanText(cur.waiting_since_ms)].filter(Boolean).join(" · ")],
["Worker", w?.worker_name && [w.worker_name, workerStateLabel(w.worker_state, t), spanText(w.started_at_ms, w.ended_at_ms), count > 1 && t("Workers {0}", count)].filter(Boolean).join(" · ")],
["Current step", step],
["Branch", w?.branch],
].filter(([, v]) => v);
}
function rowList(rows) {
const dl = el("dl");
for (const [label, value] of rows) {
const row = el("div");
row.append(el("dt", t(label)), el("dd", value));
dl.append(row);
}
return dl;
}
// The newest open questions, answerable in the chat through the same path as the item view.
function askCards() {
if (archivedChatView) return [];
const asked = (it) => Number(waitingQuestion(it)?.event.created_at_ms || it.last_activity_at_ms || it.updated_at_ms || 0);
return liveItems("needs_you").sort((a, b) => asked(b) - asked(a)).slice(0, 3).map((cur) => {
const picked = sending.get(cur.uid);
const off = Boolean(picked) || itemBusy.has(cur.uid) || !ready();
const at = asked(cur);
const open = waitingQuestion(cur);
const said = gateText(cur);
const rows = [["Task", open && itemLabel(cur)], ["Done means", cur.done_means], ["Worker", itemWorker(ctx, cur)?.worker_name]].filter(([, v]) => v);
return {
uid: cur.uid,
at,
picked,
sig: JSON.stringify([picked, off, decisionSig(cur), cur.title, said, rows, M.formatAge?.(at, t)]),
build: () => {
const card = el("article", undefined, "chat-card chat-bot-note chat-ask");
const choices = buildDecisionNodes(ctx, t, { item: cur, disabled: off, ready, titled: true, picked, onRerender: showAnswer, onSubmitAnswer: (payload) => answerInChat(cur, payload) });
card.append(
taskCard(ctx, t, { ...cur, at }, openFromChat, open ? String(open.decisions[open.openIndices[0]].question) : itemLabel(cur)),
...(said ? foldText(cur, `ask:${cur.uid}`, said, "bot-item-context-text", true) : []),
...(rows.length ? [rowList(rows)] : []),
...(choices.length ? choices : [button(t("Reply"), () => openFromChat(cur), "secondary small bot-opt-btn")]),
);
return card;
},
};
});
}
const openFromChat = (item) => openBotPanelSheet("items", { item: item.uid && item });
const showAnswer = () => chatHandle?.setBotItems?.(items);
async function answerInChat(cur, payload) {
// A card that just folded away moves the next one under the same finger.
if (itemBusy.has(cur.uid) || !ready() || Date.now() - answeredAt < 400) return;
let sent = false;
sending.set(cur.uid, payload.answer_text);
const takeBack = chatHandle?.echoAnswer?.({ item_num: cur.number, title: cur.title, text: payload.answer_text });
showAnswer();
try {
await runItemAction(cur, async () => {
const res = await rpcHost(ctx, cur._hostId, { action: "bots.item.answer", item_id: cur.uid, ...payload });
sent = true;
answeredAt = Date.now();
sending.delete(cur.uid);
return res;
});
} catch (e) {
if (!sent) takeBack?.();
throw e;
} finally {
sending.delete(cur.uid);
showAnswer();
}
}
function renderHero(cur, rows, age) {
const head = el("div", undefined, "bot-title-line");
head.append(el("span", statusLabel(cur.status, t), `bot-status-pill ${statusTone(cur.status)}`));
if (bot?.paused) head.append(el("span", t("Paused"), "bot-status-pill"));
if (isActivelySnoozed(cur)) head.append(el("span", t("Snoozed"), "bot-status-pill"));
head.append(el("small", age, "muted"));
const nodes = [head, el("h3", cleanLegacyWorkerTitle(cur.title || ""), "bot-wr-name")];
if (cur.description) nodes.push(...foldText(cur, "goal", cur.description, "bot-item-desc", true));
if (rows.length) nodes.push(rowList(rows));
const chips = (cur.links || []).map((l) => formatItemLinkNode(ctx, t, l, rows.some(([label]) => label === "Worker"), openItemImage(cur))).filter(Boolean);
if (chips.length) {
const box = el("div", undefined, "bot-item-links");
box.append(...chips);
nodes.push(box);
}
return nodes;
}
function itemStory(cur, w, step) {
const story = [];
const workers = new Map();
const hiddenWait = activeWaitEventId(cur);
for (const ev of cur.events || []) {
if (hiddenWait !== null && ev.id === hiddenWait) continue;
const at = Number(ev.created_at_ms || 0);
const report = workerReport(ev);
if (report) {
// Settling is logged when the item is next opened, so an earlier line keeps its time.
const known = workers.get(report.id);
if (known) Object.assign(known, { state: report.state, text: report.text || known.text });
else {
const entry = { kind: "worker", key: `w${report.id}`, at, ...report };
workers.set(report.id, entry);
story.push(entry);
}
} else if (!ev.kind || ev.kind === "commented") {
story.push({ kind: isOwnerActor(ev.actor) ? "mine" : "bot", key: `e${ev.id}`, at, name: eventActorName(ev, bot ? [bot] : [], t, cur._hostId), text: formatEventText(ev, t) });
} else story.push({ kind: "note", at, text: formatEventText(ev, t) });
}
const latest = w?.dispatch_id && workers.get(w.dispatch_id);
if (latest) Object.assign(latest, { at: w.ended_at_ms || latest.at, text: w.worker_summary || latest.text });
else if (w?.worker_summary && w.worker_state !== "active") story.push({ kind: "worker", key: "last", at: w.ended_at_ms || 0, name: w.worker_name, state: w.worker_state, text: w.worker_summary });
story.sort((a, b) => a.at - b.at);
if (w?.worker_state === "active") story.push({ kind: "worker", key: "now", name: w.worker_name, state: "active", text: step });
if (wrPending) story.push({ kind: "mine", key: "pending", name: t("You"), pending: true, text: wrPending });
return story;
}
function storyNode(cur, e) {
const time = e.pending ? t("Sending…") : e.at ? formatTimestamp(e.at, t) : "";
if (e.kind === "note") {
const row = el("p", undefined, "bot-story-note");
row.append(el("span", e.text), el("span", time));
return row;
}
const card = el("article", undefined, `bot-timeline-item${e.kind === "mine" ? " mine" : ""}`);
const head = el("div", undefined, "bot-timeline-head");
head.append(el("strong", e.kind === "worker" ? `${t("Worker")} ${e.name}` : e.name));
if (e.kind === "worker") head.append(el("span", workerStateLabel(e.state, t), `bot-status-pill ${statusTone(e.state === "active" ? "working" : e.state === "failed" ? "error" : "done")}`));
head.append(el("span", time));
card.append(head);
if (e.text) card.append(...foldText(cur, e.key, e.text, "bot-timeline-body", e.kind !== "mine"));
return card;
}
function renderStory(cur, story) {
const from = wrShowAll ? 0 : Math.max(0, story.length - 8);
const nodes = story.slice(from).map((e) => storyNode(cur, e));
if (from) nodes.unshift(button(t("Show {0} earlier", from), () => { wrShowAll = true; syncWorkroom(); }, "text-button"));
return nodes.length ? nodes : [el("p", t("No activity yet."), "muted")];
}
async function loadFileDiff(cur, row) {
const { file, body } = row;
const say = (text, cls = "muted") => el("p", t(text), cls);
const stale = () => ctx.signal.aborted || wrFiles.get(file.path) !== row;
row.sig = `${file.added}:${file.removed}`;
if (!body.children.length) body.append(say("Loading…", "muted bot-late"));
try {
const res = await rpcHost(ctx, cur._hostId, { action: "bots.item.workroom.diff", item_id: cur.uid, path: file.path });
if (stale()) return;
const patch = String(res?.patch || "").replace(/\n$/, "");
if (!patch) {
body.replaceChildren(say(res?.diff_status ? "No current diff for this file." : res?.truncated ? "Diff is too large to display on mobile (128 KB limit). Open this file on desktop to view the full diff." : "No textual diff."));
return;
}
const pre = el("pre", undefined, "git-patch");
const box = el("div", undefined, "bot-wr-patch");
box.append(pre);
body.replaceChildren(box, ...(res.truncated ? [say("This diff is long, so only the first part is shown.")] : []));
// The row names the file, so start at the first change.
M.renderDiffLines(pre, patch.replace(/^(?!@@)[\s\S]*?\n(?=@@)/, ""), { el, signal: ctx.signal, isCurrent: () => !stale() });
} catch {
if (!stale()) body.replaceChildren(say("Diff could not be loaded."), button(t("Retry"), () => loadFileDiff(cur, row), "secondary small"));
}
}
function deltaNode(added, removed) {
const box = el("span", undefined, "bot-wr-delta");
box.append(el("span", `+${Number(added || 0)} `, "diff-add"), el("span", `-${Number(removed || 0)}`, "diff-del"));
return box;
}
function fileNode(cur, file) {
const isNew = file.status === "??";
let row = wrFiles.get(file.path);
if (!row) {
const canOpen = roomCaps(cur).bots_workroom_diff === true;
const root = el(canOpen ? "details" : "div", undefined, "bot-wr-file");
row = { root, head: el(canOpen ? "summary" : "div", undefined, "bot-wr-file-head"), body: el("div") };
root.append(row.head, row.body);
if (canOpen) root.addEventListener("toggle", () => root.open && loadFileDiff(cur, row));
wrFiles.set(file.path, row);
}
row.file = file;
const cut = String(file.path || "").lastIndexOf("/") + 1;
const name = el("span", undefined, "bot-wr-file-name");
name.append(el("strong", file.path.slice(cut)), el("small", file.path.slice(0, cut)));
row.head.replaceChildren(name, isNew ? el("span", t("New file"), "muted") : deltaNode(file.added, file.removed), ...(row.root.open === undefined ? [] : [ctx.icon("chevronDown")]));
if (row.root.open && row.sig !== `${file.added}:${file.removed}`) loadFileDiff(cur, row);
return row.root;
}
const roomCaps = (cur) => resolveHostConn(ctx, cur._hostId)?.snapshot?.capabilities || (!cur._hostId && ctx.state?.snapshot?.capabilities) || {};
// A work with a chat of its own can go back to the main one, any other can get its own. A worker's cannot move.
const wrMove = (cur) => {
const w = roomWorker(cur);
return roomCaps(cur).bots_parallel === true && isStructuredBotSession(botSessions.find(isHomeBotSession)) && !itemWorkerIds(cur).length && (w?.can_stop ? "merge_into" : "split_parallel");
};
function renderChanges(cur, w, off) {
const nodes = [];
const say = (text, cls = "muted") => nodes.push(el("p", t(text), cls));
if (workroomStatus === "error") {
say("Diff could not be loaded.");
nodes.push(button(t("Retry"), () => { loadWorkroom(cur); syncWorkroom(); }, "secondary small"));
} else if (workroomStatus === "fallback") say("Update the desktop for mobile workflows");
else if (!workroomData) say(workroomStatus === "ok" ? "No active workroom session" : "Loading…", workroomStatus === "ok" ? "muted" : "muted bot-late");
if (workroomData) {
const files = workroomData.changed_files || [];
const sum = el("div", undefined, "bot-title-line");
sum.append(el("strong", t("Changed {0} files", files.length)), deltaNode(workroomData.total_added, workroomData.total_removed));
nodes.push(sum, ...files.map((f) => fileNode(cur, f)));
if (files.length >= 50) say("Some changed files are omitted. Open Krill desktop to see all changes.");
if (workroomData.cwd) nodes.push(el("p", workroomData.cwd, "bot-wr-path muted"));
}
const row = el("div", undefined, "bot-item-controls");
const act = (label, fn, cls, glyph) => {
const b = button(t(label), fn, cls, glyph);
b.disabled = off;
row.append(b);
};
// The question pushes the buttons down: keep them above the dock, and keyboard focus on the safe one.
const confirmStop = (on) => () => {
const focused = wrChanges.contains(document.activeElement);
workroomStopConfirm = on;
syncWorkroom();
wrScroll.scrollTop = wrScroll.scrollHeight || 0;
if (focused) wrChanges.querySelector(on ? ".bot-wr-stop-cancel-btn" : ".bot-wr-stop")?.focus?.({ preventScroll: true });
};
if (workroomData?.can_stop && workroomStopConfirm) {
nodes.push(el("p", t("Stop this running worker?"), "bot-wr-stop-ask"));
act("Confirm stop", () => stopWorkroomWorker(cur), "primary small danger bot-wr-stop-confirm-btn");
act("Cancel", confirmStop(false), "secondary small bot-wr-stop-cancel-btn");
} else {
if (w?.session_id) act("Open session", () => openBotTerminalSession(ctx, t, w.session_id, cur._hostId), "secondary small", "terminal");
if (workroomData?.can_stop) act("Stop work", confirmStop(true), "secondary small danger bot-wr-stop");
}
if (row.children.length) nodes.push(row);
return nodes;
}
function syncWorkroom() {
const cur = currentWorkroomItem();
if (!cur) {
closeWorkroomView();
return;
}
if (ready() && workroomStatus !== "loading" && roomKey(cur, workerSig(cur)) !== wrFetchKey && (!wrFetchKey || Date.now() - wrFetchedAt > 3000)) loadWorkroom(cur);
panelNav.bar.hidden = panelBody.hidden = true;
wrWrap.hidden = false;
const off = itemBusy.has(cur.uid) || !ready();
const asking = cur.status === "needs_you";
const closed = isClosedItem(cur);
const w = roomWorker(cur);
const step = workerStep(ctx, t, cur, workroomData);
wrTitleEl.textContent = cur.number ? t("Item #{0}", cur.number) : t("Item details");
wrGate.hidden = !asking;
const said = asking && gateText(cur);
repaint(wrGate, [asking, off, asking && decisionSig(cur), said], () => (asking ? renderGate(cur, off, said) : []));
const rows = heroRows(cur, w, step);
const age = M.formatAge?.(Number(cur.closed_at_ms || cur.last_activity_at_ms || cur.updated_at_ms), t) || "";
repaint(wrHero, [cur.status, cur.title, cur.description, cur.links, rows, age, bot?.paused, isActivelySnoozed(cur)], () => [...renderHero(cur, rows, age), wrMoveBtn]);
const changed = workroomData?.changed_files?.length;
for (const [id, tb] of wrTabButtons) {
const on = workroomTab === id;
tb.className = `bot-seg-tab${on ? " active" : ""}`;
tb.setAttribute("aria-selected", String(on));
if (id === "diff") tb.replaceChildren(el("span", t("Changes & session")), ...(changed ? [el("small", ` ${changed}`, "muted")] : []));
}
wrTimeline.hidden = workroomTab !== "chat";
wrChanges.hidden = workroomTab !== "diff";
if (workroomTab === "chat") {
const story = itemStory(cur, w, step);
repaint(wrTimeline, [story, wrShowAll], () => renderStory(cur, story));
} else repaint(wrChanges, [workroomStatus, workroomData, w?.session_id, workroomStopConfirm, off], () => renderChanges(cur, w, off));
wrNote.hidden = !workroomDeliveryNote;
wrNote.textContent = workroomDeliveryNote?.text || "";
wrNote.className = `bot-wr-note is-${workroomDeliveryNote?.tone || "none"}`;
wrActions.hidden = Boolean(wrMode);
wrMore.hidden = wrMode !== "more";
wrAux.hidden = wrMode !== "wait" && wrMode !== "link";
wrDoneBtn.hidden = closed;
wrDoneBtn.className = `${asking && !wrGate.querySelector(".bot-decision-box") ? "primary" : "secondary"} small`;
wrReopenBtn.hidden = !closed;
wrWaitBtn.hidden = closed || asking;
wrSnoozeBtn.hidden = wrCancelBtn.hidden = closed;
const move = !closed && wrMove(cur);
wrMoveBtn.hidden = !move;
relabel(wrMoveBtn, t(MOVES[move] || ""));
relabel(wrSnoozeBtn, t(isActivelySnoozed(cur) ? "Unsnooze" : "Snooze 4h"));
relabel(wrWaitBtn, t(cur.status === "waiting" ? "Waiting on" : "Mark waiting"));
for (const b of [wrDoneBtn, wrReopenBtn, wrWaitBtn, wrMoveBtn, wrSnoozeBtn, wrLinkBtn, wrCancelBtn, wrAuxSave, wrSendBtn]) b.disabled = off;
const hint = t(asking ? "Type your answer…" : "Follow up in this workroom…");
wrInput.placeholder = hint;
wrInput.setAttribute("aria-label", hint);
wrInput.disabled = !ready();
wrVoice?.setDisabled?.(off);
}
function renderBotPanel() {
if (!panelOpen) return;
if (workroomItemId) {
syncWorkroom();
return;
}
panelNav.bar.hidden = panelBody.hidden = false;
wrWrap.hidden = true;
syncNav();
const titleEl = panelWrap.parentElement?.querySelector?.("#sheet-title");
if (titleEl && bot?.name && titleEl.textContent !== bot.name) {
titleEl.textContent = bot.name;
}
const nextSig = panelDataSig(panelTab);
if (panelTab === lastPanelTab && nextSig === lastPanelSig && panelBody.children.length > 0) {
focusPendingRouteItem();
return;
}
lastPanelTab = panelTab;
lastPanelSig = nextSig;
const paneNodes =
panelTab === "items"
? renderWorkNodes()
: panelTab === "automations"
? renderAutomationsTabNodes()
: renderSettingsNodes();
sync(panelBody, paneNodes);
focusPendingRouteItem();
}
function focusPendingRouteItem() {
if (!pendingScrollItemUid || !panelOpen || panelTab !== "items") return false;
const hit = items.find((it) => it.uid === pendingScrollItemUid);
if (hit) {
pendingScrollItemUid = null;
openWorkroom(hit);
return true;
}
if (loaded && !loading && !includeClosed && !triedClosedForRouteItem && ready()) {
triedClosedForRouteItem = true;
includeClosed = true;
load(true).catch(() => {});
}
return false;
}
function syncNav() {
const needs = currentNeedsCount();
const running = liveItems("working").length;
const count = needs || running;
const total = needs + running + liveItems("waiting").length;
const label = needs ? t("Work {0}, {1} need you", total, needs) : total ? t("Work {0}", total) : t("Work");
const scheds = Array.isArray(upcoming?.schedules) ? upcoming.schedules : [];
const autoFailed = scheds.filter((s) => s && (s.last_refusal || s.last_error)).length;
const autoRunning = scheds.filter((s) => s && s.running).length;
const autoCount = autoFailed || autoRunning;
const autoLabel = autoFailed
? t("Automations, {0} failed", autoFailed)
: autoRunning
? t("Automations, {0} running", autoRunning)
: t("Automations");
for (const { tabs, badge, autoBadge } of [mainNav, panelNav]) {
for (const [id, b] of Object.entries(tabs)) {
b.setAttribute("aria-current", id === (panelOpen ? panelTab : "chat") ? "page" : "false");
b.disabled = loaded && !bot;
}
tabs.items.setAttribute("aria-label", label);
tabs.items.classList.toggle("is-ask", needs > 0);
badge.hidden = !count;
badge.textContent = count > 99 ? "99+" : String(count);
tabs.automations.setAttribute("aria-label", autoLabel);
tabs.automations.classList.toggle("is-ask", autoFailed > 0);
autoBadge.hidden = !autoCount;
autoBadge.textContent = autoCount > 99 ? "99+" : String(autoCount);
}
}
function enterTab(id) {
panelTab = id;
if (id === "items") {
markItemsOpenedIfNeeded();
if (!userCollapsedExpanded && !expandedItemUid) {
const topAsk = items.find((it) => it.status === "needs_you");
if (topAsk) expandedItemUid = topAsk.uid;
}
}
}
function openBotTab(id) {
savedPanelScrollTop = panelBody.scrollTop = panelBody.scrollLeft = 0;
enterTab(id);
renderBotPanel();
}
function openBotPanelSheet(initialTab = "items", opts = {}) {
panelOpen = true;
lastPanelSig = null;
if (!opts.preserveScroll) {
itemStatusFilter = opts.filter || "all";
userCollapsedExpanded = false;
expandedItemUid = opts.expandUid || null;
}
const mappedTab = initialTab === "docs" ? "settings" : initialTab;
enterTab(["automations", "settings"].includes(mappedTab) ? mappedTab : "items");
const savedTop = opts.preserveScroll
? (typeof opts.scrollTop === "number" ? opts.scrollTop : savedPanelScrollTop || panelBody.scrollTop || 0)
: 0;
if (!opts.preserveScroll) savedPanelScrollTop = 0;
ctx.sheet(bot?.name || botId, [], "", (body, sheetSignal) => {
body.append(panelWrap);
const hadPendingScroll = Boolean(pendingScrollItemUid && panelTab === "items");
if (opts.item) openWorkroom(items.find((it) => it.uid === opts.item.uid) || opts.item);
else renderBotPanel();
if (!hadPendingScroll) {
panelBody.scrollTop = savedTop;
panelBody.scrollLeft = 0;
if (typeof requestAnimationFrame === "function") {
requestAnimationFrame(() => {
if (!sheetSignal?.aborted && !pendingScrollItemUid) {
panelBody.scrollTop = savedTop;
panelBody.scrollLeft = 0;
}
});
}
}
// Ages keep moving while nothing else changes.
const tick = setInterval(() => { if (!globalThis.document?.hidden) renderBotPanel(); }, 30000);
sheetSignal?.addEventListener?.(
"abort",
() => {
clearInterval(tick);
panelOpen = false;
closeWorkroomView();
syncNav();
},
{ once: true },
);
}, { closeLabel: t("Close") });
if (workroomItemId) wrTitleEl.focus?.({ preventScroll: true });
syncNav();
}
let lookAroundBusy = false;
const busyAutomations = new Set();
const busyEventRules = new Set();
const busyMcpTools = new Set();
let lastPanelTab = null;
let lastPanelSig = null;
let pauseBusy = false;
let permissionBusy = false;
let modelChipBusy = false;
let expandedItemUid = null;
let userCollapsedExpanded = false;
const inlineRoomCache = new Map();
const inlineRoomPending = new Set();
let inlineRoomRev = 0;
const makeSwitch = (checked, label, onToggle, disabled = false) => {
const b = button("", onToggle, "agents-opt-switch bot-switch");
b.setAttribute("role", "switch");
b.setAttribute("aria-checked", String(Boolean(checked)));
b.setAttribute("aria-label", label);
b.disabled = Boolean(disabled);
b.append(el("span", undefined, "ios-switch-track"));
return b;
};
const itemStage = (item) => {
if (isClosedItem(item)) return 4;
if (item.status === "needs_you") return 3;
if (item.status === "waiting" || item.status === "planned") return 2;
const hasOut = (item.links || []).some((l) => !l?.dispatch);
const evLen = (item.events || []).length;
if (hasOut || evLen >= 3) return 3;
if (itemWorker(ctx, item) || evLen > 0) return 2;
return 1;
};
function loadInlineWorkroom(item) {
if (!item?.uid || !ready() || !hostSupportsBotsWorkroom(ctx, item._hostId)) return;
const key = roomKey(item, workerSig(item));
const cached = inlineRoomCache.get(item.uid);
if (cached?.key === key || inlineRoomPending.has(item.uid)) return;
inlineRoomPending.add(item.uid);
rpcHost(ctx, item._hostId, { action: "bots.item.workroom", item_id: item.uid })
.then((res) => {
if (ctx.signal.aborted) return;
inlineRoomCache.set(item.uid, { key, item: res?.item || null, workroom: res?.workroom || null });
inlineRoomRev += 1;
if (panelOpen && panelTab === "items" && expandedItemUid === item.uid) renderBotPanel();
})
.catch(() => {
inlineRoomCache.set(item.uid, { key, item: null, workroom: null });
})
.finally(() => inlineRoomPending.delete(item.uid));
}
async function submitInlineAnswer(item, payload) {
if (!item?.uid || !ready() || itemBusy.has(item.uid)) return;
await runItemAction(item, () => rpcHost(ctx, item._hostId, { action: "bots.item.answer", item_id: item.uid, ...payload }), "Answer sent");
}
function itemTimelineNodes(item) {
const cached = inlineRoomCache.get(item.uid);
const merged = cached?.item ? { ...item, ...cached.item, events: cached.item.events?.length ? cached.item.events : item.events } : item;
const w = itemWorker(ctx, merged);
const step = workerStep(ctx, t, merged, cached?.workroom || null);
const story = itemStory(merged, w, step).slice(-4);
const tl = el("div", undefined, "bot-crow-tl");
const entries = story.length
? story.map((e) => ({
tone: e.kind === "worker" ? (e.state === "active" ? "cur" : e.state === "failed" ? "ask" : "done") : e.kind === "mine" ? "done" : merged.status === "needs_you" ? "ask" : "cur",
at: e.at ? (M.formatAge?.(Number(e.at), t) || formatTimestamp(e.at, t)) : "",
text: e.text || (e.kind === "worker" ? workerStateLabel(e.state, t) : e.name || ""),
}))
: [{
tone: merged.status === "needs_you" ? "ask" : isClosedItem(merged) ? "done" : "cur",
at: M.formatAge?.(Number(merged.last_activity_at_ms || merged.updated_at_ms), t) || "",
text: itemSummary(ctx, t, merged) || statusLabel(merged.status, t),
}];
for (const ev of entries) {
const row = el("div", undefined, "bot-crow-tl-row");
const rail = el("span", undefined, "bot-crow-tl-rail");
rail.append(el("span", undefined, `bot-crow-tl-node is-${ev.tone}`), el("span", undefined, "bot-crow-tl-stem"));
const txt = el("span", undefined, "bot-crow-tl-txt");
if (ev.at) txt.append(el("span", `${ev.at} `, "bot-crow-tl-at"));
txt.append(el("span", ev.text));
row.append(rail, txt);
tl.append(row);
}
return tl;
}
// E-variant high-density 1-row scan with inline expand & instant decisions.
function itemCard(key, item) {
let c = cardMap.get(key);
if (!c) {
c = {
card: el("article"),
dot: el("span"),
title: el("strong", undefined, "bot-crow-t bot-item-title"),
line: el("span", undefined, "bot-crow-s bot-item-line"),
prog: el("span", undefined, "bot-crow-prog"),
age: el("span", undefined, "bot-crow-age"),
exp: el("div", undefined, "bot-crow-exp"),
};
const self = c;
c.card.dataset.item = item.uid;
const main = el("div", undefined, "bot-crow-main");
main.append(c.title, c.line);
c.head = button("", () => {
if (expandedItemUid === self.current.uid) {
expandedItemUid = null;
userCollapsedExpanded = true;
} else {
expandedItemUid = self.current.uid;
userCollapsedExpanded = false;
loadInlineWorkroom(self.current);
}
renderBotPanel();
}, "bot-crow-head");
c.head.append(c.dot, main, c.prog, c.age);
c.card.append(c.head, c.exp);
bindSwipeReply(c.card, () => replyToItem(self.current));
cardMap.set(key, c);
}
c.current = item;
const isExp = expandedItemUid === item.uid;
const worker = itemWorker(ctx, item);
const title = itemLabel(item);
const line = itemSummary(ctx, t, item);
const status = statusLabel(item.status, t);
const stage = itemStage(item);
const since = worker?.live && item.status === "working" ? worker.started_at_ms : item.status === "waiting" && item.waiting_since_ms || item.closed_at_ms || item.last_activity_at_ms || item.updated_at_ms;
const ageText = M.formatAge?.(Number(since), t) || "";
c.card.className = `bot-item-card bot-crow${item.status === "needs_you" ? " waiting" : item.status === "waiting" ? " item-waiting" : ""}${isExp ? " is-expanded" : ""}`;
c.dot.className = `bot-crow-dot is-${statusTone(item.status)}`;
c.dot.setAttribute("aria-hidden", "true");
c.title.textContent = title;
c.line.textContent = line;
c.line.hidden = !line || line === title;
c.prog.textContent = `${stage}/4`;
c.age.textContent = ageText;
c.age.hidden = !ageText;
c.head.setAttribute("aria-expanded", String(isExp));
c.head.setAttribute("aria-label", [title, status, line].filter(Boolean).join(", "));
c.exp.hidden = !isExp;
if (isExp) {
const off = itemBusy.has(item.uid) || !ready();
const expNodes = [];
if (item.status === "needs_you") {
expNodes.push(...buildDecisionNodes(ctx, t, {
item,
disabled: off,
ready,
onSubmitAnswer: (payload) => submitInlineAnswer(item, payload),
onRerender: () => renderBotPanel(),
titled: false,
}));
}
expNodes.push(itemTimelineNodes(item));
loadInlineWorkroom(item);
const acts = el("div", undefined, "bot-crow-actions");
if (item.status === "waiting") {
const resumeBtn = button(t("Resume work"), () => updateItem(item, { status: "working" }, "Item reopened"), "primary small");
resumeBtn.disabled = off;
acts.append(resumeBtn);
}
if (!isClosedItem(item)) {
const doneBtn = button(t("Mark done"), () => finishItem(item), "secondary small");
doneBtn.disabled = off;
acts.append(doneBtn);
}
const replyBtn = button(t("Chat reply"), () => replyToItem(item), "ghost small bot-item-reply-btn");
replyBtn.disabled = off;
acts.append(replyBtn);
for (const l of (item.links || []).filter((x) => !x?.dispatch).slice(0, 2)) {
const chip = formatItemLinkNode(ctx, t, l, false, openItemImage(item));
if (chip) acts.append(chip);
}
const detailBtn = button(t("Full details"), () => openWorkroom(item), "ghost small bot-workroom-open-btn");
acts.append(detailBtn);
c.exp.replaceChildren(...expNodes, acts);
} else {
c.exp.replaceChildren();
}
return c.card;
}
function renderItems() {
const grouped = itemStatusFilter === "all";
const shown = items
.filter((it) => grouped || itemGroup(it.status) === itemStatusFilter)
.sort((a, b) => (ITEM_STATUS_RANK[a?.status] ?? 3) - (ITEM_STATUS_RANK[b?.status] ?? 3));
if (expandedItemUid && !shown.some((it) => it.uid === expandedItemUid)) expandedItemUid = null;
if (!expandedItemUid && !userCollapsedExpanded) {
const firstAsk = shown.find((it) => it.status === "needs_you");
if (firstAsk) expandedItemUid = firstAsk.uid;
}
const nodes = [];
const keys = new Set();
for (const it of shown) {
const key = it._hostId ? `${it._hostId}:${it.uid}` : it.uid;
keys.add(key);
nodes.push(itemCard(key, it));
}
for (const k of [...cardMap.keys()]) if (!keys.has(k)) cardMap.delete(k);
sync(itemsWrap, nodes.length ? nodes : [el("p", t("No items match this filter."), "empty")]);
}
function renderWorkNodes() {
const nodes = [];
if (!ready()) nodes.push(el("p", t("Reconnect to manage bots."), "muted bots-offline-hint"));
if (failure) nodes.push(el("p", failure, "account-error"));
addItemBtn.disabled = !ready();
closedBtn.className = includeClosed ? "filter-chip active" : "filter-chip";
closedBtn.setAttribute("aria-pressed", String(includeClosed));
snoozeBtn.className = includeSnoozed ? "filter-chip active" : "filter-chip";
snoozeBtn.setAttribute("aria-pressed", String(includeSnoozed));
closedBtn.disabled = snoozeBtn.disabled = !ready() || loading;
const suffix = itemsCursor ? "+" : "";
const countLabel = (key, label) => {
const n = key === "all" ? items.length : items.filter((it) => itemGroup(it.status) === key).length;
return t(`${label} {0}`, `${n}${suffix}`);
};
for (const [key, b] of statusFilterBtns) {
const activeFilter = itemStatusFilter === key;
const rawLbl = key === "all" ? "All" : (ITEM_GROUPS.find((g) => g[0] === key)?.[1] || key);
b.textContent = countLabel(key, rawLbl);
b.className = activeFilter ? "filter-chip active" : "filter-chip";
b.setAttribute("aria-pressed", String(activeFilter));
b.disabled = !ready() || loading;
}
renderItems();
moreItemsBtn.disabled = Boolean(moreBusy) || !ready();
sync(itemSec, [itemFilterBar, itemsWrap, ...(itemsCursor ? [moreItemsBtn] : [])]);
nodes.push(itemSec);
const offerCards = renderOffersCards();
if (offerCards.length) {
const offerSec = el("section", undefined, "bots-section bot-offers-section");
const offerHead = el("div", undefined, "home-section-heading");
const offerMain = el("span", undefined, "bot-panel-heading-main");
offerMain.append(el("h2", t("Bot offers"), "section-title"), el("small", String(offerCards.length), "muted"));
offerHead.append(offerMain);
const offerBox = el("div", undefined, "inset-group");
offerBox.append(...offerCards);
offerSec.append(offerHead, offerBox);
nodes.push(offerSec);
}
const sugNode = renderSuggestionsSection(
ctx,
t,
suggestions,
bot ? [bot] : [],
ready,
() => load(true),
false,
false,
null,
(sid) => {
setActiveSession(sid);
draw();
load(true);
},
);
if (sugNode) nodes.push(sugNode);
if (requests.some((r) => r.status === "pending")) {
nodes.push(accessCtrl.update({ requests, bots: bot ? [bot] : [], ready, reload: () => load(true), multiHost: false }));
}
// Persistent collapsible External Reply (keeps textarea identity, focus, and draft across draw)
const curReplyDraftKey = replyDraftKey();
if (curReplyDraftKey !== lastReplyDraftKey) {
lastReplyDraftKey = curReplyDraftKey;
replyInput.value = ctx.state.drafts?.get?.(curReplyDraftKey) || "";
}
const replyOff = !ready() || submitReply.isBusy();
replyInput.disabled = replyBtn.disabled = replyOff;
replyVoice?.setDisabled?.(replyOff);
nodes.push(replyDetails);
return nodes;
}
function renderAutomationsNodes() {
const nodes = [];
const laSec = el("section", undefined, "bots-section");
const autoSecHead = el("h2", t("Automations & schedules"), "section-title");
laSec.append(autoSecHead);
const laBox = el("div", undefined, "inset-group");
const laRow = el("div", undefined, "bots-row");
const laMain = el("div", undefined, "bots-row-main");
laMain.append(
el("strong", t("Look Around")),
el(
"small",
`${t("Last run")}: ${formatTimestamp(upcoming?.look_around_last_ms, t)} · ${t("Next run")}: ${formatTimestamp(upcoming?.look_around_next_ms, t)}`,
"muted",
),
);
const laBtn = button(
t("Run now"),
async () => {
if (lookAroundBusy || !ready() || bot?.paused) return;
lookAroundBusy = true;
laBtn.disabled = true;
try {
const res = await ctx.rpc({ action: "bots.look_around", bot_id: botId });
ctx.toast?.(t("{0} suggestions ready", (res?.suggestions || []).length));
await load(true);
} finally {
lookAroundBusy = false;
if (!ctx.signal.aborted) {
laBtn.disabled = !ready() || !!bot?.paused;
if (panelOpen) renderBotPanel();
}
}
},
"secondary small",
);
laBtn.disabled = !ready() || !!bot?.paused || lookAroundBusy;
laRow.append(laMain, laBtn);
laBox.append(laRow);
laSec.append(laBox);
nodes.push(laSec);
const autoSec = el("section", undefined, "bots-section");
const cfgSchedules = Array.isArray(bot?.schedules) ? bot.schedules : [];
const upMap = new Map((upcoming?.schedules || []).map((u) => [u.id, u]));
const merged = [];
const seenIds = new Set();
for (const cfg of cfgSchedules) {
seenIds.add(cfg.id);
merged.push({ cfg, run: upMap.get(cfg.id) || null });
}
for (const run of upcoming?.schedules || []) {
if (!seenIds.has(run.id)) merged.push({ cfg: null, run });
}
merged.sort((a, b) => {
const aFail = a.run?.last_refusal || a.run?.last_error ? 0 : 1;
const bFail = b.run?.last_refusal || b.run?.last_error ? 0 : 1;
if (aFail !== bFail) return aFail - bFail;
const aRun = a.run?.running ? 0 : 1;
const bRun = b.run?.running ? 0 : 1;
if (aRun !== bRun) return aRun - bRun;
return Number(a.cfg?.enabled === false) - Number(b.cfg?.enabled === false);
});
const autoHead = el("div", undefined, "home-section-heading");
const addSchedBtn = button(`+ ${t("New schedule")}`, () => openScheduleSheet(null), "filter-chip");
addSchedBtn.disabled = !ready();
const autoMain = el("span", undefined, "bot-panel-heading-main");
autoMain.append(el("h2", t("Automations"), "section-title"), el("small", String(merged.length), "muted"));
autoHead.append(autoMain, addSchedBtn);
autoSec.append(autoHead);
const toLocalDatetimeInput = (ms) => {
const d = new Date(Number(ms) || Date.now() + 3600000);
const pad = (n) => String(n).padStart(2, "0");
return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`;
};
const openScheduleSheet = (existingCfg, existingRun = null) => {
const returnTab = panelOpen ? panelTab : null;
snapshotPanelScroll();
const restoreScroll = savedPanelScrollTop;
ctx.sheet(t(existingCfg ? "Edit schedule" : "New schedule"), [], t("Create a recurring cron or one-shot reminder schedule."), (body, sheetSignal) => {
attachPanelReturn(sheetSignal, returnTab, () => true, restoreScroll);
const form = el("form", undefined, "bot-create-form");
const nameIn = el("input");
nameIn.type = "text";
nameIn.required = true;
nameIn.maxLength = 120;
nameIn.value = existingCfg?.name || "";
nameIn.setAttribute("aria-label", t("Schedule name"));
const onceChk = el("input", undefined, "ios-switch");
onceChk.type = "checkbox";
onceChk.checked = Boolean(existingCfg?.once);
onceChk.setAttribute("aria-label", t("One-shot schedule"));
const onceRow = el("label", undefined, "setting-row");
onceRow.append(el("span", t("One-shot (run once)")), onceChk);
const cronLabel = el("label", t("Cron expression"), "sheet-field-label");
const cronIn = el("input");
cronIn.type = "text";
cronIn.placeholder = "0 9 * * *";
cronIn.value = existingCfg?.cron || "";
cronIn.setAttribute("aria-label", t("Cron expression"));
const runAtLabel = el("label", t("Run at"), "sheet-field-label");
const runAtIn = el("input");
runAtIn.type = "datetime-local";
runAtIn.value = toLocalDatetimeInput(existingCfg?.run_at_ms);
runAtIn.setAttribute("aria-label", t("Run at"));
const tzIn = el("input");
tzIn.type = "text";
tzIn.placeholder = "UTC";
tzIn.value = existingCfg?.timezone || "";
tzIn.setAttribute("aria-label", t("Timezone"));
const promptIn = el("textarea");
promptIn.rows = 3;
promptIn.required = true;
promptIn.value = existingCfg?.prompt || "";
promptIn.setAttribute("aria-label", t("Prompt"));
const syncMode = () => {
const one = onceChk.checked;
cronLabel.hidden = cronIn.hidden = one;
runAtLabel.hidden = runAtIn.hidden = !one;
};
onceChk.addEventListener("change", syncMode);
syncMode();
const saveBtn = button(t(existingCfg ? "Save" : "Create"), () => {}, "primary");
saveBtn.type = "submit";
form.append(el("label", t("Schedule name"), "sheet-field-label"), nameIn, onceRow, cronLabel, cronIn, runAtLabel, runAtIn, el("label", t("Timezone"), "sheet-field-label"), tzIn, el("label", t("Prompt"), "sheet-field-label"), promptIn, saveBtn);
if (existingCfg) {
const sid = existingCfg.id;
const runKey = `run:${sid}`;
const sheetActs = el("div", undefined, "bot-sheet-extra-actions");
const runBtn = button(t("Run now"), async () => {
if (busyAutomations.has(runKey) || !ready() || existingRun?.running || bot?.paused) return;
busyAutomations.add(runKey);
runBtn.disabled = true;
try {
await ctx.rpc({ action: "bots.schedule.run", bot_id: botId, schedule_id: sid });
ctx.toast?.(t("Schedule started"));
if (!sheetSignal?.aborted) ctx.closeSheet?.();
await load(true);
} catch (err) {
ctx.toast?.(safeMsg(err, t));
} finally {
busyAutomations.delete(runKey);
if (!ctx.signal.aborted && panelOpen) renderBotPanel();
}
}, "secondary small");
runBtn.disabled = !ready() || !!bot?.paused || !!existingRun?.running || busyAutomations.has(runKey);
const delBtn = button(t("Delete"), async () => {
if (!ready()) return;
const res = await ctx.rpc({ action: "bots.schedules.delete", bot_id: botId, schedule_id: sid });
if (res?.bot) bot = res.bot;
ctx.toast?.(t("Schedule deleted"));
if (!sheetSignal?.aborted) ctx.closeSheet?.();
await load(true);
}, "ghost small danger");
delBtn.disabled = !ready();
sheetActs.append(runBtn, delBtn);
form.append(sheetActs);
}
form.addEventListener("submit", (e) => {
e.preventDefault();
const one = onceChk.checked;
const ms = one ? Date.parse(runAtIn.value) : null;
if (one && (!Number.isFinite(ms) || ms <= 0)) { ctx.toast?.(t("Pick a valid run time")); return; }
saveBtn.disabled = true;
ctx.act(async () => {
try {
if (existingCfg) {
const res = await ctx.rpc({
action: "bots.schedules.update",
bot_id: botId,
schedule_id: existingCfg.id,
name: nameIn.value.trim(),
cron: one ? "" : cronIn.value.trim(),
prompt: promptIn.value,
...(tzIn.value.trim() ? { timezone: tzIn.value.trim() } : { clear_timezone: true }),
once: one,
...(one ? { run_at_ms: Math.floor(ms) } : { clear_run_at: true }),
});
if (res?.bot) bot = res.bot;
ctx.toast?.(t("Schedule updated"));
} else {
const res = await ctx.rpc({
action: "bots.schedules.add",
bot_id: botId,
name: nameIn.value.trim(),
cron: one ? "" : cronIn.value.trim(),
prompt: promptIn.value,
enabled: true,
...(tzIn.value.trim() ? { timezone: tzIn.value.trim() } : {}),
once: one,
...(one ? { run_at_ms: Math.floor(ms) } : {}),
});
if (res?.bot) bot = res.bot;
ctx.toast?.(t("Schedule created"));
}
if (!sheetSignal?.aborted) ctx.closeSheet?.();
await load(true);
} finally {
saveBtn.disabled = false;
}
});
});
body.append(form);
});
};
const openEventRuleSheet = (existingRule, idx) => {
const returnTab = panelOpen ? panelTab : null;
snapshotPanelScroll();
const restoreScroll = savedPanelScrollTop;
ctx.sheet(t(existingRule ? "Edit event rule" : "Add event rule"), [], t("Run this bot automatically when a connector event fires."), (body, sheetSignal) => {
attachPanelReturn(sheetSignal, returnTab, () => true, restoreScroll);
const form = el("form", undefined, "bot-create-form");
const srcSel = el("select");
srcSel.setAttribute("aria-label", t("Source"));
for (const s of ["github", "linear", "slack", "discord", "telegram", "google", "composio"]) {
const o = el("option", formatSource(s, t));
o.value = s;
srcSel.append(o);
}
srcSel.value = existingRule?.source || "github";
const evIn = el("input");
evIn.type = "text";
evIn.required = true;
evIn.placeholder = "pull_request.opened";
evIn.value = existingRule?.event || "";
evIn.setAttribute("aria-label", t("Event"));
const promptIn = el("textarea");
promptIn.rows = 3;
promptIn.required = true;
promptIn.value = existingRule?.prompt || "";
promptIn.setAttribute("aria-label", t("Prompt"));
const enChk = el("input", undefined, "ios-switch");
enChk.type = "checkbox";
enChk.checked = existingRule ? existingRule.enabled !== false : true;
const enRow = el("label", undefined, "setting-row");
enRow.append(el("span", t("Enabled")), enChk);
const saveBtn = button(t("Save"), () => {}, "primary");
saveBtn.type = "submit";
form.append(el("label", t("Source"), "sheet-field-label"), srcSel, el("label", t("Event"), "sheet-field-label"), evIn, el("label", t("Prompt"), "sheet-field-label"), promptIn, enRow, saveBtn);
if (existingRule) {
const ruleMatch = (ev, i) => (existingRule.id ? ev?.id === existingRule.id : i === idx);
const delBtn = button(t("Delete"), async () => {
if (!ready()) return;
const nextList = events.filter((ev, i) => !ruleMatch(ev, i));
const res = await ctx.rpc({ action: "bots.events.set", bot_id: botId, events: nextList });
if (ctx.signal.aborted) return;
if (Array.isArray(res?.events)) events = res.events;
ctx.toast?.(t("Event rule deleted"));
if (!sheetSignal?.aborted) ctx.closeSheet?.();
if (panelOpen) renderBotPanel();
}, "ghost small danger");
delBtn.disabled = !ready();
form.append(delBtn);
}
form.addEventListener("submit", (e) => {
e.preventDefault();
const ruleId = existingRule?.id || `ev-${Date.now().toString(36)}`;
const nextRule = { id: ruleId, source: srcSel.value, event: evIn.value.trim(), prompt: promptIn.value, enabled: enChk.checked };
const nextList = [...events];
const targetIdx = existingRule?.id ? nextList.findIndex((ev) => ev?.id === existingRule.id) : idx;
if (existingRule && targetIdx >= 0) nextList[targetIdx] = nextRule;
else nextList.push(nextRule);
saveBtn.disabled = true;
ctx.act(async () => {
try {
const res = await ctx.rpc({ action: "bots.events.set", bot_id: botId, events: nextList });
if (ctx.signal.aborted) return;
if (Array.isArray(res?.events)) events = res.events;
ctx.toast?.(t("Event rules saved"));
if (!sheetSignal?.aborted) ctx.closeSheet?.();
if (panelOpen) renderBotPanel();
} finally {
saveBtn.disabled = false;
}
});
});
body.append(form);
});
};
const group = el("div", undefined, "inset-group");
if (!merged.length) {
group.append(el("p", t("No scheduled automations configured."), "empty"));
} else {
for (const entry of merged) {
const { cfg, run } = entry;
const sid = cfg?.id || run?.id || "";
const failed = !!(run?.last_refusal || run?.last_error);
const running = !!run?.running;
const enabled = cfg ? cfg.enabled !== false : true;
const row = el("div", undefined, `bots-row bot-automation-row${failed ? " bot-automation-run-row" : ""}`);
const main = el("div", undefined, "bots-row-main");
const titleLine = el("div", undefined, "bot-title-line");
titleLine.append(
el("strong", cfg?.name || sid),
el(
"span",
t(failed ? "Error" : running ? "Running" : enabled ? "Active" : "Paused"),
`bot-status-pill ${failed ? "blocked" : running ? "working" : enabled ? "connected" : "unknown"}`,
),
);
main.append(titleLine);
const cronMeta = cfg?.once && cfg?.run_at_ms
? `${t("One-shot")} · ${formatTimestamp(cfg.run_at_ms, t)}`
: cfg?.cron
? (cfg.timezone ? `${cfg.cron} (${cfg.timezone})` : cfg.cron)
: (cfg?.timezone || null);
const metaParts = [
cronMeta,
run?.next_ms ? `${t("Next run")}: ${formatTimestamp(run.next_ms, t)}` : null,
run?.last_ms ? `${t("Last run")}: ${formatTimestamp(run.last_ms, t)}` : null,
].filter(Boolean);
if (metaParts.length) main.append(el("small", metaParts.join(" · "), "muted"));
if (failed) {
const errText = run.last_refusal
? mobileBotRefusalText(run.last_refusal, t)
: run.last_error
? safeMsg(run.last_error, t)
: "";
main.append(el("small", errText, "account-error"));
}
const actions = el("div", undefined, "bots-row-actions");
const toggleKey = `toggle:${sid}`;
if (cfg) {
const editBtn = button(t("Edit"), () => openScheduleSheet(cfg, run), "ghost small");
editBtn.disabled = !ready();
const sw = makeSwitch(
enabled,
t(enabled ? "Pause {0}" : "Enable {0}", cfg?.name || sid),
async () => {
if (busyAutomations.has(toggleKey) || !ready()) return;
busyAutomations.add(toggleKey);
sw.disabled = true;
try {
const res = await ctx.rpc({
action: "bots.schedule.toggle",
bot_id: botId,
schedule_id: sid,
enabled: !enabled,
});
if (res?.bot) bot = res.bot;
ctx.toast?.(t("Schedule updated"));
await load(true);
} finally {
busyAutomations.delete(toggleKey);
if (!ctx.signal.aborted) {
sw.disabled = !ready();
if (panelOpen) renderBotPanel();
}
}
},
!ready() || busyAutomations.has(toggleKey),
);
actions.append(editBtn, sw);
} else {
const runKey = `run:${sid}`;
const runBtn = button(
t("Run now"),
async () => {
if (busyAutomations.has(runKey) || !ready() || running || bot?.paused) return;
busyAutomations.add(runKey);
runBtn.disabled = true;
try {
await ctx.rpc({ action: "bots.schedule.run", bot_id: botId, schedule_id: sid });
ctx.toast?.(t("Schedule started"));
await load(true);
} catch (err) {
ctx.toast?.(safeMsg(err, t));
} finally {
busyAutomations.delete(runKey);
if (!ctx.signal.aborted && panelOpen) renderBotPanel();
}
},
"secondary small",
);
runBtn.disabled = !ready() || !!bot?.paused || running || busyAutomations.has(runKey);
actions.append(runBtn);
}
row.append(main, actions);
group.append(row);
}
}
autoSec.append(group);
nodes.push(autoSec);
const evSec = el("section", undefined, "bots-section");
const evHead = el("div", undefined, "home-section-heading");
const addEvBtn = button(`+ ${t("Add rule")}`, () => openEventRuleSheet(null, -1), "filter-chip");
addEvBtn.disabled = !ready();
const evMain = el("span", undefined, "bot-panel-heading-main");
evMain.append(el("h2", t("Event Rules"), "section-title"), el("small", String(events.length), "muted"));
evHead.append(evMain, addEvBtn);
evSec.append(evHead);
const evGroup = el("div", undefined, "inset-group");
if (!events.length) {
evGroup.append(el("p", t("No event rules configured."), "empty"));
} else {
events.forEach((rule, idx) => {
const ruleKey = rule.id || `idx:${idx}`;
const row = el("div", undefined, "bots-row bot-event-row");
const main = el("div", undefined, "bots-row-main");
const title = el("div", undefined, "bot-title-line");
title.append(el("strong", `${formatSource(rule.source, t)}: ${rule.event}`), el("span", t(rule.enabled !== false ? "Active" : "Paused"), `bot-status-pill ${rule.enabled !== false ? "connected" : "unknown"}`));
main.append(title, el("small", rule.prompt || "", "muted"));
const acts = el("div", undefined, "bots-row-actions");
const ruleMatch = (ev, i) => (rule.id ? ev?.id === rule.id : i === idx);
const editEvBtn = button(t("Edit"), () => openEventRuleSheet(rule, idx), "ghost small");
editEvBtn.disabled = !ready() || busyEventRules.has(ruleKey);
const evSw = makeSwitch(
rule.enabled !== false,
t(rule.enabled !== false ? "Pause {0}" : "Enable {0}", rule.event || ruleKey),
async () => {
if (busyEventRules.has(ruleKey) || !ready()) return;
busyEventRules.add(ruleKey);
evSw.disabled = editEvBtn.disabled = true;
try {
const nextList = events.map((ev, i) => (ruleMatch(ev, i) ? { ...ev, enabled: !(ev.enabled !== false) } : ev));
const res = await ctx.rpc({ action: "bots.events.set", bot_id: botId, events: nextList });
if (ctx.signal.aborted) return;
if (Array.isArray(res?.events)) events = res.events;
} finally {
busyEventRules.delete(ruleKey);
if (!ctx.signal.aborted && panelOpen) renderBotPanel();
}
},
!ready() || busyEventRules.has(ruleKey),
);
acts.append(editEvBtn, evSw);
row.append(main, acts);
evGroup.append(row);
});
}
evSec.append(evGroup);
nodes.push(evSec);
return nodes;
}
function renderSettingsNodes() {
const nodes = [];
if (!ready()) nodes.push(el("p", t("Reconnect to manage bots."), "muted bots-offline-hint"));
if (failure) nodes.push(el("p", failure, "account-error"));
if (bot) {
const cfgSec = el("section", undefined, "bots-section");
cfgSec.append(el("h2", t("Settings"), "section-title"));
const heroCard = el("div", undefined, "inset-group bot-settings-hero");
// 1. Bot activation toggle switch
const statusRow = el("div", undefined, "bots-row");
const statusMain = el("div", undefined, "bots-row-main");
statusMain.append(
el("strong", t("Bot status")),
el("small", t(bot.paused ? "Paused" : "Active"), "muted"),
);
const pauseSw = makeSwitch(
!bot.paused,
t(bot.paused ? "Resume" : "Pause"),
async () => {
if (pauseBusy || !ready()) return;
pauseBusy = true;
pauseSw.disabled = true;
try {
const nextPaused = !bot.paused;
const res = await ctx.rpc({ action: "bots.update", bot_id: botId, paused: nextPaused });
if (res?.bot) bot = res.bot;
ctx.toast?.(t(nextPaused ? "Bot paused" : "Bot resumed"));
await refreshHost(ctx, null).catch(() => {});
await load(true);
} finally {
pauseBusy = false;
if (!ctx.signal.aborted) {
pauseSw.disabled = !ready();
if (panelOpen) renderBotPanel();
}
}
},
!ready() || pauseBusy,
);
statusRow.append(statusMain, pauseSw);
heroCard.append(statusRow);
// 2. AI Model 1-tap chips + Change (openEditAgentSheet)
const modelBlock = el("div", undefined, "bot-settings-block");
const modelHead = el("div", undefined, "bot-settings-block-head");
const modelMain = el("div", undefined, "bots-row-main");
const canonAgent = canonicalBotAgent(bot.agent_id || "");
const cachedEntry = getBotModelCatalogEntry(canonAgent);
const cachedModels = cachedEntry?.items || null;
const agentSummary = el(
"small",
formatBotProviderSummary(bot, cachedModels, t),
"muted",
);
if (canonAgent && (!cachedEntry || !cachedEntry.fresh) && !botModelCatalogPending.has(canonAgent) && ready()) {
botModelCatalogPending.add(canonAgent);
rpcHost(ctx, null, { action: "bots.models", agent_id: canonAgent })
.then((res) => {
const listItems = Array.isArray(res?.models) ? res.models : [];
if (listItems.length) {
setBotModelCatalog(canonAgent, listItems);
if (!ctx.signal.aborted && bot && canonicalBotAgent(bot.agent_id || "") === canonAgent) {
agentSummary.textContent = formatBotProviderSummary(bot, listItems, t);
if (panelOpen && panelTab === "settings") renderBotPanel();
}
}
})
.catch(() => {})
.finally(() => botModelCatalogPending.delete(canonAgent));
}
modelMain.append(el("strong", t("Provider & model")), agentSummary);
const agentBtn = button(t("Change"), openEditAgentSheet, "ghost small");
agentBtn.setAttribute("aria-label", t("Agent"));
agentBtn.disabled = !ready();
modelHead.append(modelMain, agentBtn);
modelBlock.append(modelHead);
const rawModelList = Array.isArray(cachedModels) ? cachedModels : [];
const chipModels = [];
const seenFam = new Set();
for (const m of rawModelList) {
if (!m?.id) continue;
const parsed = canonAgent === "agy" ? stripAgyEffortSuffix(m.id) : { family: m.id };
const id = parsed.family || m.id;
if (seenFam.has(id)) continue;
seenFam.add(id);
chipModels.push({ id, label: canonAgent === "agy" ? stripEffortLabelSuffix(m.label || formatBotModelSlug(id)) : (m.label || formatBotModelSlug(id)) });
if (chipModels.length >= 4) break;
}
if (chipModels.length) {
const curModelKey = canonAgent === "agy" ? stripAgyEffortSuffix(bot.model || "").family : String(bot.model || "").trim();
const modelChips = el("div", undefined, "bot-choice-chips");
for (const cm of chipModels) {
const active = curModelKey === cm.id;
const chip = button(
cm.label,
async () => {
if (modelChipBusy || !ready() || active) return;
modelChipBusy = true;
if (panelOpen) renderBotPanel();
try {
const res = await onPickBotModel({ model: cm.id });
if (res?.applied) ctx.toast?.(t("Saved"));
} finally {
modelChipBusy = false;
if (!ctx.signal.aborted && panelOpen) renderBotPanel();
}
},
`bot-choice-chip${active ? " active" : ""}`,
);
chip.setAttribute("aria-pressed", String(active));
chip.disabled = !ready() || modelChipBusy;
modelChips.append(chip);
}
modelBlock.append(modelChips);
}
heroCard.append(modelBlock);
// 3. Execution permission 1-tap chips
const permBlock = el("div", undefined, "bot-settings-block");
permBlock.append(el("strong", t("Permission mode"), "bot-settings-label"));
const permChips = el("div", undefined, "bot-choice-chips");
const curPerm = bot.permission_mode === "manual" ? "manual" : "yolo";
for (const [val, lbl] of [["yolo", "Autonomous"], ["manual", "Ask before acting"]]) {
const active = curPerm === val;
const pChip = button(
t(lbl),
async () => {
if (permissionBusy || !ready() || curPerm === val) return;
permissionBusy = true;
if (panelOpen) renderBotPanel();
try {
const res = await ctx.rpc({ action: "bots.update", bot_id: botId, permission_mode: val });
if (res?.bot) bot = res.bot;
ctx.toast?.(t("Permission updated"));
await refreshHost(ctx, null).catch(() => {});
await load(true);
} finally {
permissionBusy = false;
if (!ctx.signal.aborted && panelOpen) renderBotPanel();
}
},
`bot-choice-chip${active ? " active" : ""}`,
);
pChip.dataset.permMode = val;
pChip.setAttribute("aria-pressed", String(active));
pChip.disabled = !ready() || permissionBusy;
permChips.append(pChip);
}
permBlock.append(permChips);
heroCard.append(permBlock);
// 4. Orchestrator bot delegation toggle
let orchestrateBusy = false;
const orchRow = el("div", undefined, "bots-row");
const orchMain = el("div", undefined, "bots-row-main");
orchMain.append(
el("strong", t("Orchestrator bot")),
el("small", t("Allow delegating tasks to other bots and reading their chats."), "muted"),
);
const orchSw = makeSwitch(
Boolean(bot.can_orchestrate_bots),
t("Orchestrator bot"),
async () => {
if (orchestrateBusy || !ready()) return;
orchestrateBusy = true;
orchSw.disabled = true;
try {
const nextOrch = !bot.can_orchestrate_bots;
if (nextOrch === Boolean(bot.can_orchestrate_bots)) return;
const res = await ctx.rpc({ action: "bots.update", bot_id: botId, can_orchestrate_bots: nextOrch });
if (res?.bot) bot = res.bot;
ctx.toast?.(t("Orchestrator permission updated"));
await refreshHost(ctx, null).catch(() => {});
await load(true);
} finally {
orchestrateBusy = false;
if (!ctx.signal.aborted) {
orchSw.disabled = !ready();
if (panelOpen) renderBotPanel();
}
}
},
!ready() || orchestrateBusy,
);
orchRow.append(orchMain, orchSw);
heroCard.append(orchRow);
cfgSec.append(heroCard);
// Profile & Linked project 1-line rows
const metaGroup = el("div", undefined, "inset-group");
const profileRow = el("div", undefined, "bots-row");
const profileMain = el("div", undefined, "bots-row-main");
const permLbl = curPerm === "manual" ? t("Ask before acting (Manual)") : t("Autonomous (YOLO)");
profileMain.append(
el("strong", t("Bot profile")),
el("small", [bot.name, permLbl].filter(Boolean).join(" · "), "muted"),
);
const editBotBtn = button(t("Edit"), openEditBotSheet, "secondary small");
editBotBtn.disabled = !ready();
profileRow.append(profileMain, editBotBtn);
metaGroup.append(profileRow);
const projRow = el("div", undefined, "bots-row");
const projMain = el("div", undefined, "bots-row-main");
const activeRepos = (ctx.state.snapshot?.repositories || []).filter((r) => r && !r.removed && r.path);
projMain.append(
el("strong", t("Linked project")),
el("small", linkedProjectLabel(bot.workspace, activeRepos, t), "muted"),
);
const projBtn = button(t("Project"), openEditProjectSheet, "secondary small");
projBtn.disabled = !ready();
projRow.append(projMain, projBtn);
metaGroup.append(projRow);
const docsRow = el("div", undefined, "bots-row");
const docsMain = el("div", undefined, "bots-row-main");
const docsSub = soulLoaded
? [
topics.length ? `${t("Topics")} ${topics.length}` : "",
tidyStatus?.last_run_ms ? `${t("Last tidy")}: ${formatTimestamp(tidyStatus.last_run_ms, t)}` : "",
].filter(Boolean).join(" · ") || t("SOUL.md, MEMORY.md, topics & tidy")
: t("SOUL.md, MEMORY.md, topics & tidy");
docsMain.append(el("strong", t("Soul & Memory")), el("small", docsSub, "muted"));
const docsBtn = button(t("Open"), () => openSoulMemorySheet(), "secondary small");
docsBtn.setAttribute("aria-label", t("Soul & Memory"));
docsBtn.disabled = !ready() && !soulLoaded;
docsRow.append(docsMain, docsBtn);
metaGroup.append(docsRow);
cfgSec.append(metaGroup);
nodes.push(cfgSec);
}
// Connectors health summary (switch + Configure with Test inside sheet)
const connSec = el("section", undefined, "bots-section");
const connHead = el("div", undefined, "home-section-heading");
connHead.append(el("h2", t("Connectors"), "section-title"));
const reloadConnBtn = button(
t("Reload"),
async () => {
if (connectorsReloadBusy || !ready()) return;
connectorsReloadBusy = true;
reloadConnBtn.disabled = true;
try {
await ctx.rpc({ action: "bots.connectors.reload", bot_id: botId });
ctx.toast?.(t("Connectors reloaded"));
await load(true);
} finally {
connectorsReloadBusy = false;
if (!ctx.signal.aborted && panelOpen) renderBotPanel();
}
},
"filter-chip",
);
reloadConnBtn.disabled = !ready() || connectorsReloadBusy;
connHead.append(reloadConnBtn);
connSec.append(connHead);
const connGroup = el("div", undefined, "inset-group");
if (!statuses.length) {
connGroup.append(el("p", t("No connectors configured."), "empty"));
} else {
for (const st of statuses) {
const row = el("div", undefined, "bots-row");
const main = el("div", undefined, "bots-row-main");
const titleLine = el("div", undefined, "bot-title-line");
titleLine.append(ctx.dot(statusTone(st.state)), el("strong", formatSource(st.source, t)));
main.append(
titleLine,
el(
"small",
[statusLabel(st.state, t), st.account_label, errorCategoryLabel(st.error_category, t)].filter(Boolean).join(" · "),
"muted",
),
);
const connActions = el("div", undefined, "bots-row-actions");
const openConnectorConfigSheet = (source) => {
if (!bot) return;
const curConns = JSON.parse(JSON.stringify(bot.connectors || {}));
const cfg = curConns[source] || (curConns[source] = { enabled: false });
const secretFieldBySource = {
telegram: ["secret_ref", `${botId}:telegram_token`, "Bot token"],
slack: ["bot_token_secret_ref", `${botId}:slack_bot_token`, "Bot token (xoxb-…)"],
discord: ["bot_token_secret_ref", `${botId}:discord_bot_token`, "Bot token"],
google: ["token_secret_ref", `${botId}:google_token`, "Token"],
github: ["token_secret_ref", `${botId}:github_token`, "GitHub token"],
linear: ["api_key_secret_ref", `${botId}:linear_api_key`, "API key"],
composio: ["api_key_secret_ref", `${botId}:composio_api_key`, "API key"],
};
const listFieldBySource = {
github: ["repos", "Repositories (comma-separated)"],
linear: ["team_keys", "Team keys (comma-separated)"],
slack: ["allowed_channel_ids", "Allowed channel IDs (comma-separated)"],
discord: ["allowed_channel_ids", "Allowed channel IDs (comma-separated)"],
telegram: ["allowed_user_ids", "Allowed user IDs (comma-separated)"],
composio: ["enabled_apps", "Enabled apps (comma-separated)"],
};
const sf = secretFieldBySource[source];
const lf = listFieldBySource[source];
const returnTab = panelOpen ? panelTab : null;
snapshotPanelScroll();
const restoreScroll = savedPanelScrollTop;
ctx.sheet(t("Configure {0}", formatSource(source, t)), [], t("Secrets are stored encrypted in Krill desktop and never echoed back."), (body, sheetSignal) => {
attachPanelReturn(sheetSignal, returnTab, () => true, restoreScroll);
const form = el("form", undefined, "bot-create-form");
const enChk = el("input", undefined, "ios-switch");
enChk.type = "checkbox";
enChk.checked = Boolean(cfg.enabled);
const enRow = el("label", undefined, "setting-row");
enRow.append(el("span", t("Enabled")), enChk);
form.append(enRow);
let listIn = null;
if (lf) {
listIn = el("input");
listIn.type = "text";
listIn.value = (cfg[lf[0]] || []).join(", ");
listIn.setAttribute("aria-label", t(lf[1]));
form.append(el("label", t(lf[1]), "sheet-field-label"), listIn);
}
let secretIn = null;
let secRef = sf ? (cfg[sf[0]] || sf[1]) : null;
if (sf) {
secretIn = el("input");
secretIn.type = "password";
secretIn.autocomplete = "off";
secretIn.placeholder = t("Leave blank to keep existing secret");
secretIn.setAttribute("aria-label", t(sf[2]));
form.append(el("label", t(sf[2]), "sheet-field-label"), secretIn);
if (cfg[sf[0]]) {
form.append(button(t("Delete saved secret"), async () => {
await ctx.rpc({ action: "bots.secrets.delete", bot_id: botId, secret_ref: cfg[sf[0]] });
ctx.toast?.(t("Secret deleted"));
}, "ghost small danger"));
}
}
const saveBtn = button(t("Save"), () => {}, "primary");
saveBtn.type = "submit";
form.append(saveBtn);
const testKey = `${botId}:${source}`;
const testBtn = button(t("Test"), async () => {
if (busyConnectors.has(testKey) || !ready()) return;
busyConnectors.add(testKey);
testBtn.disabled = true;
try {
const res = await ctx.rpc({ action: "bots.connectors.test", bot_id: botId, source });
if (ctx.signal.aborted) return;
const ok = res?.ok !== false;
const msg = res?.message || res?.detail || res?.error;
ctx.toast?.(ok ? (msg ? t(msg) : t("Connector OK")) : safeMsg(msg || t("Connector test failed"), t));
await load(true);
} finally {
busyConnectors.delete(testKey);
testBtn.disabled = !ready();
}
}, "secondary small");
testBtn.disabled = !ready() || busyConnectors.has(testKey);
form.append(testBtn);
form.addEventListener("submit", (e) => {
e.preventDefault();
cfg.enabled = enChk.checked;
if (lf && listIn) {
const rawParts = listIn.value.split(",").map((s) => s.trim()).filter(Boolean);
cfg[lf[0]] = source === "telegram" ? rawParts.map((n) => Number(n)).filter((n) => Number.isFinite(n)) : rawParts;
}
const secretVal = secretIn?.value || "";
if (sf && secretVal.trim()) cfg[sf[0]] = secRef;
saveBtn.disabled = true;
ctx.act(async () => {
try {
if (sf && secretVal.trim()) {
await ctx.rpc({ action: "bots.secrets.set", bot_id: botId, secret_ref: secRef, value: secretVal });
}
const res = await ctx.rpc({ action: "bots.connectors.configure", bot_id: botId, connectors: curConns });
if (res?.bot) bot = res.bot;
ctx.toast?.(t("Connector saved"));
if (!sheetSignal?.aborted) ctx.closeSheet?.();
await load(true);
} finally {
saveBtn.disabled = false;
}
});
});
body.append(form);
});
};
const connKey = `${botId}:${st.source}`;
const isConnOn = Boolean(bot?.connectors?.[st.source]?.enabled ?? st.enabled);
const cfgConnBtn = button(t("Configure"), () => openConnectorConfigSheet(st.source), "ghost small");
cfgConnBtn.disabled = !ready() || !bot;
const connSw = makeSwitch(
isConnOn,
t(isConnOn ? "Pause {0}" : "Enable {0}", formatSource(st.source, t)),
async () => {
if (busyConnectors.has(connKey) || !ready() || !bot) return;
busyConnectors.add(connKey);
connSw.disabled = true;
try {
const curConns = JSON.parse(JSON.stringify(bot.connectors || {}));
const target = curConns[st.source] || (curConns[st.source] = {});
target.enabled = !isConnOn;
const res = await ctx.rpc({ action: "bots.connectors.configure", bot_id: botId, connectors: curConns });
if (res?.bot) bot = res.bot;
ctx.toast?.(t("Connector saved"));
await load(true);
} finally {
busyConnectors.delete(connKey);
if (!ctx.signal.aborted && panelOpen) renderBotPanel();
}
},
!ready() || !bot || busyConnectors.has(connKey),
);
connActions.append(cfgConnBtn, connSw);
row.append(main, connActions);
connGroup.append(row);
}
}
connSec.append(connGroup);
nodes.push(connSec);
const loadToolsList = async () => {
if (!ready() || toolsLoading) return;
toolsLoading = true;
try {
const res = await ctx.rpc({ action: "bots.tools.list", bot_id: botId });
if (ctx.signal.aborted) return;
toolsData = res || { mcp_tools: [], composio_connections: [] };
toolsLoaded = true;
if (panelOpen) renderBotPanel();
} catch {
toolsLoaded = true;
} finally {
toolsLoading = false;
}
};
if (!toolsLoaded && !toolsLoading && ready() && bot) loadToolsList();
const openMcpToolSheet = (existingTool, idx) => {
const toolsList = Array.isArray(toolsData?.mcp_tools) ? toolsData.mcp_tools : (Array.isArray(bot?.mcp_tools) ? bot.mcp_tools : []);
const returnTab = panelOpen ? panelTab : null;
snapshotPanelScroll();
const restoreScroll = savedPanelScrollTop;
ctx.sheet(t(existingTool ? "Edit MCP tool" : "Add MCP tool"), [], t("Configure an MCP server attached to this bot."), (body, sheetSignal) => {
attachPanelReturn(sheetSignal, returnTab, () => true, restoreScroll);
const form = el("form", undefined, "bot-create-form");
const nameIn = el("input");
nameIn.type = "text";
nameIn.required = true;
nameIn.value = existingTool?.name || "";
nameIn.setAttribute("aria-label", t("Tool name"));
const urlIn = el("input");
urlIn.type = "url";
urlIn.placeholder = "https://example.com/mcp";
urlIn.value = existingTool?.endpoint_url || "";
urlIn.setAttribute("aria-label", t("Endpoint URL"));
const cmdIn = el("input");
cmdIn.type = "text";
cmdIn.placeholder = "npx -y @org/mcp-server";
cmdIn.value = (existingTool?.command || []).join(" ");
cmdIn.setAttribute("aria-label", t("Command (optional)"));
const enChk = el("input", undefined, "ios-switch");
enChk.type = "checkbox";
enChk.checked = existingTool ? existingTool.enabled !== false : true;
const enRow = el("label", undefined, "setting-row");
enRow.append(el("span", t("Enabled")), enChk);
const saveBtn = button(t("Save"), () => {}, "primary");
saveBtn.type = "submit";
form.append(el("label", t("Tool name"), "sheet-field-label"), nameIn, el("label", t("Endpoint URL"), "sheet-field-label"), urlIn, el("label", t("Command (optional)"), "sheet-field-label"), cmdIn, enRow, saveBtn);
if (existingTool) {
const toolMatch = (x, i) => (existingTool.id ? x?.id === existingTool.id : i === idx);
const delBtn = button(t("Delete"), async () => {
if (!ready()) return;
const nextList = toolsList.filter((x, i) => !toolMatch(x, i));
const res = await ctx.rpc({ action: "bots.tools.set", bot_id: botId, mcp_tools: nextList });
if (ctx.signal.aborted) return;
if (res?.bot) bot = res.bot;
toolsData = { ...(toolsData || {}), mcp_tools: res?.mcp_tools || nextList };
ctx.toast?.(t("MCP tools updated"));
if (!sheetSignal?.aborted) ctx.closeSheet?.();
if (panelOpen) renderBotPanel();
}, "ghost small danger");
delBtn.disabled = !ready();
form.append(delBtn);
}
form.addEventListener("submit", (e) => {
e.preventDefault();
const idSlug = existingTool?.id || nameIn.value.trim().toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "") || `tool-${Date.now().toString(36)}`;
const nextTool = {
id: idSlug,
name: nameIn.value.trim(),
endpoint_url: urlIn.value.trim() || null,
command: cmdIn.value.trim() ? cmdIn.value.trim().split(/\s+/) : [],
auth_kind: existingTool?.auth_kind || "none",
header_names: existingTool?.header_names || [],
secret_ref: existingTool?.secret_ref || null,
enabled: enChk.checked,
};
const nextList = [...toolsList];
const targetIdx = existingTool?.id ? nextList.findIndex((x) => x?.id === existingTool.id) : idx;
if (existingTool && targetIdx >= 0) nextList[targetIdx] = nextTool;
else nextList.push(nextTool);
saveBtn.disabled = true;
ctx.act(async () => {
try {
const res = await ctx.rpc({ action: "bots.tools.set", bot_id: botId, mcp_tools: nextList });
if (ctx.signal.aborted) return;
if (res?.bot) bot = res.bot;
toolsData = { ...(toolsData || {}), mcp_tools: res?.mcp_tools || nextList };
ctx.toast?.(t("MCP tools updated"));
if (!sheetSignal?.aborted) ctx.closeSheet?.();
if (panelOpen) renderBotPanel();
} finally {
saveBtn.disabled = false;
}
});
});
body.append(form);
});
};
const mcpSec = el("section", undefined, "bots-section");
const mcpHead = el("div", undefined, "home-section-heading");
const addToolBtn = button(`+ ${t("Add tool")}`, () => openMcpToolSheet(null, -1), "filter-chip");
addToolBtn.disabled = !ready();
mcpHead.append(el("h2", t("MCP Tools & Composio"), "section-title"), addToolBtn);
mcpSec.append(mcpHead);
const mcpGroup = el("div", undefined, "inset-group");
const mcpTools = Array.isArray(toolsData?.mcp_tools) ? toolsData.mcp_tools : (Array.isArray(bot?.mcp_tools) ? bot.mcp_tools : []);
if (!mcpTools.length) {
mcpGroup.append(el("p", t("No MCP tools configured."), "empty"));
} else {
mcpTools.forEach((tool, idx) => {
const toolKey = tool.id || `idx:${idx}`;
const row = el("div", undefined, "bots-row");
const main = el("div", undefined, "bots-row-main");
main.append(el("strong", tool.name || tool.id), el("small", tool.endpoint_url || (tool.command || []).join(" ") || t("Enabled"), "muted"));
const acts = el("div", undefined, "bots-row-actions");
const toolMatch = (x, i) => (tool.id ? x?.id === tool.id : i === idx);
const currentTools = () => (Array.isArray(toolsData?.mcp_tools) ? toolsData.mcp_tools : (Array.isArray(bot?.mcp_tools) ? bot.mcp_tools : []));
const tEdit = button(t("Edit"), () => openMcpToolSheet(tool, idx), "ghost small");
tEdit.disabled = !ready() || busyMcpTools.has(toolKey);
const tSw = makeSwitch(
tool.enabled !== false,
t(tool.enabled !== false ? "Pause {0}" : "Enable {0}", tool.name || tool.id),
async () => {
if (busyMcpTools.has(toolKey) || !ready()) return;
busyMcpTools.add(toolKey);
tSw.disabled = tEdit.disabled = true;
try {
const nextList = currentTools().map((x, i) => (toolMatch(x, i) ? { ...x, enabled: !(x.enabled !== false) } : x));
const res = await ctx.rpc({ action: "bots.tools.set", bot_id: botId, mcp_tools: nextList });
if (ctx.signal.aborted) return;
if (res?.bot) bot = res.bot;
toolsData = { ...(toolsData || {}), mcp_tools: res?.mcp_tools || nextList };
} finally {
busyMcpTools.delete(toolKey);
if (!ctx.signal.aborted && panelOpen) renderBotPanel();
}
},
!ready() || busyMcpTools.has(toolKey),
);
acts.append(tEdit, tSw);
row.append(main, acts);
mcpGroup.append(row);
});
}
const composioConns = Array.isArray(toolsData?.composio_connections) ? toolsData.composio_connections : [];
for (const c of composioConns) {
const cRow = el("div", undefined, "bots-row");
const cMain = el("div", undefined, "bots-row-main");
cMain.append(el("strong", c.app_name || c.toolkit || c.id || "Composio"), el("small", c.status || "", "muted"));
const discBtn = button(t("Disconnect"), async () => {
await ctx.rpc({ action: "bots.composio.disconnect", bot_id: botId, connection_id: c.id || c.connection_id });
ctx.toast?.(t("Disconnected"));
await loadToolsList();
}, "ghost small danger");
discBtn.disabled = !ready();
cRow.append(cMain, discBtn);
mcpGroup.append(cRow);
}
mcpGroup.append(el("p", t("New OAuth sign-ins are completed on Krill desktop."), "muted bot-oauth-note"));
mcpSec.append(mcpGroup);
nodes.push(mcpSec);
nodes.push(accessCtrl.update({ requests, bots: bot ? [bot] : [], ready, reload: () => load(true), multiHost: false }));
if (bot) {
const delRow = el("div", undefined, "bots-row");
const delMain = el("div", undefined, "bots-row-main");
delMain.append(
el("strong", t("Delete Bot")),
el("small", t("Remove this bot from Krill"), "muted"),
);
const delBotBtn = button(t("Delete"), openDeleteBotSheet, "secondary small danger");
delBotBtn.disabled = !ready();
delRow.append(delMain, delBotBtn);
const dangerSec = el("section", undefined, "bots-section");
const dangerGroup = el("div", undefined, "inset-group");
dangerGroup.append(delRow);
dangerSec.append(dangerGroup);
nodes.push(dangerSec);
}
return nodes;
}
function renderAutomationsTabNodes() {
const nodes = [];
if (!ready()) nodes.push(el("p", t("Reconnect to manage bots."), "muted bots-offline-hint"));
if (failure) nodes.push(el("p", failure, "account-error"));
nodes.push(...renderAutomationsNodes());
return nodes;
}
function renderDocsSheet() {
if (!docsSheetOpen || !docsSheetBody) return;
// Persistent Soul & Memory (keeps textarea identity, focus, cursor, and draft across draw, M-12)
const docsBtnLabel = t(soulLoaded ? "Reload" : "Load");
if (loadDocsBtn.textContent !== docsBtnLabel) loadDocsBtn.textContent = docsBtnLabel;
loadDocsBtn.setAttribute("aria-label", docsBtnLabel);
loadDocsBtn.disabled = !ready() || soulLoading;
docRetryBtn.disabled = !ready() || soulLoading;
const docNodes = [docHead];
if (docsError) {
docErrMsg.textContent = docsError;
docNodes.push(docErrBox);
}
if (soulLoaded) {
const delLabel = t(allowMemoryDelete ? "Deletions allowed" : "Protect facts");
if (delToggle.textContent !== delLabel) delToggle.textContent = delLabel;
delToggle.setAttribute("aria-label", delLabel);
delToggle.setAttribute("aria-pressed", String(allowMemoryDelete));
delToggle.className = allowMemoryDelete ? "filter-chip active" : "filter-chip";
soulTruncBanner.hidden = !soulTruncated;
memTruncBanner.hidden = !memoryTruncated;
soulArea.readOnly = soulTruncated;
memArea.readOnly = memoryTruncated;
soulArea.disabled = memArea.disabled = !ready();
delToggle.disabled = !ready() || memoryTruncated;
saveSoul.disabled = !ready() || soulTruncated || saveSoulAction.isBusy();
saveMem.disabled = !ready() || memoryTruncated || saveMemAction.isBusy();
memHistoryBtn.disabled = !ready();
memForgetBtn.disabled = !ready() || memoryTruncated;
docNodes.push(docCard);
const extrasSig = JSON.stringify([ready(), topics, tidyStatus, tidyBusy]);
if (extrasSig !== lastDocsExtrasSig) {
lastDocsExtrasSig = extrasSig;
const nextExtras = [];
const topicHead = el("div", undefined, "home-section-heading");
const addTopicBtn = button(`+ ${t("New topic")}`, () => openTopicSheet(null), "filter-chip");
addTopicBtn.disabled = !ready();
topicHead.append(el("strong", t("Topics")), addTopicBtn);
nextExtras.push(topicHead);
if (!topics.length) {
nextExtras.push(el("small", t("No topic memory files yet."), "muted"));
} else {
for (const tp of topics) {
const tRow = el("div", undefined, "bots-row");
const tMain = el("div", undefined, "bots-row-main");
tMain.append(el("strong", `memory/${tp.topic}.md`), el("small", `${tp.bytes || 0} B`, "muted"));
const tEdit = button(t("Edit"), () => openTopicSheet(tp.topic), "secondary small");
tEdit.disabled = !ready();
tRow.append(tMain, tEdit);
nextExtras.push(tRow);
}
}
const tidyRow = el("div", undefined, "bots-row bot-tidy-row");
const tidyMain = el("div", undefined, "bots-row-main");
const tidyMeta = tidyStatus?.last_run_ms
? `${t("Last tidy")}: ${formatTimestamp(tidyStatus.last_run_ms, t)}${tidyStatus.auto_disabled ? ` · ${t("Auto-disabled")}` : ""}`
: t("Deduplicate and organize MEMORY.md");
tidyMain.append(el("strong", t("Memory Tidy")), el("small", tidyMeta, "muted"));
const tidyActs = el("div", undefined, "bots-row-actions");
const runTidyBtn = button(t(tidyBusy ? "Tidying…" : "Run tidy"), async () => {
if (tidyBusy || !ready()) return;
tidyBusy = true;
runTidyBtn.disabled = true;
try {
const res = await ctx.rpc({ action: "bots.memory.tidy", bot_id: botId });
const stRes = await ctx.rpc({ action: "bots.memory.tidy.status", bot_id: botId }).catch(() => null);
if (stRes?.status) tidyStatus = stRes.status;
const mRes = await ctx.rpc({ action: "bots.memory.get", bot_id: botId }).catch(() => null);
if (typeof mRes?.content === "string") { memoryText = mRes.content; memArea.value = memoryText; }
ctx.toast?.(res?.summary || t("Memory tidied"));
} finally {
tidyBusy = false;
if (!ctx.signal.aborted && docsSheetOpen) renderDocsSheet();
}
}, "secondary small");
runTidyBtn.disabled = !ready() || tidyBusy;
tidyActs.append(runTidyBtn);
if (tidyStatus?.undoable) {
const undoTidyBtn = button(t("Undo tidy"), async () => {
const res = await ctx.rpc({ action: "bots.memory.tidy.undo", bot_id: botId, ...(tidyStatus.last_tidy_id ? { tidy_id: tidyStatus.last_tidy_id } : {}) });
if (typeof res?.content === "string") { memoryText = res.content; memArea.value = memoryText; }
const stRes = await ctx.rpc({ action: "bots.memory.tidy.status", bot_id: botId }).catch(() => null);
if (stRes?.status) tidyStatus = stRes.status;
ctx.toast?.(t("Memory restored"));
if (docsSheetOpen) renderDocsSheet();
}, "ghost small");
undoTidyBtn.disabled = !ready() || tidyBusy;
tidyActs.append(undoTidyBtn);
}
tidyRow.append(tidyMain, tidyActs);
nextExtras.push(tidyRow);
extrasCard.replaceChildren(...nextExtras);
}
docNodes.push(extrasCard);
}
sync(docSec, docNodes);
sync(docsSheetBody, [docSec]);
}
function openSoulMemorySheet(opts = {}) {
const returnTab = opts.returnTab !== undefined ? opts.returnTab : (panelOpen ? panelTab : "settings");
if (!opts.preserveScroll) snapshotPanelScroll();
const restorePanelScroll = typeof opts.returnPanelScroll === "number" ? opts.returnPanelScroll : savedPanelScrollTop;
const restoreDocsScroll = opts.preserveScroll
? (typeof opts.scrollTop === "number" ? opts.scrollTop : docsSheetScrollTop)
: 0;
docsReturnTab = returnTab;
docsReturnPanelScroll = restorePanelScroll;
docsSheetScrollTop = restoreDocsScroll;
docsChildOpen = false;
ctx.sheet(t("Soul & Memory"), [], "SOUL.md · MEMORY.md", (body, sheetSignal) => {
docsSheetOpen = true;
docsSheetBody = body;
attachPanelReturn(sheetSignal, returnTab, () => !docsChildOpen, restorePanelScroll);
renderDocsSheet();
body.scrollTop = restoreDocsScroll;
body.scrollLeft = 0;
if (!soulLoaded && !soulLoading && ready()) loadDocs();
sheetSignal?.addEventListener?.(
"abort",
() => {
if (docsSheetBody === body) {
docsSheetScrollTop = body.scrollTop || 0;
docsSheetOpen = false;
docsSheetBody = null;
}
},
{ once: true },
);
}, { closeLabel: t("Close") });
}
function draw(syncChat = false) {
if (ctx.signal.aborted) return;
const live = liveBotSessions();
const curSid = Number(activeSessionId);
const hasCurSid = Number.isSafeInteger(curSid) && curSid > 0;
if (hasCurSid) ensureBotSessionEntry(curSid);
const curBotSess =
(hasCurSid && live.find((s) => Number(s.session_id) === curSid)) ||
(hasCurSid && botSessions.find((s) => Number(s.session_id) === curSid)) ||
null;
const curSnapSess = hasCurSid ? ctx.state.sessions?.get?.(curSid) || null : null;
const workingItems = items.filter((item) =>
item.owner_bot_id === botId && item.status === "working" && !isActivelySnoozed(item)).length;
const workingSessions = botSessions.filter((s) => isReadyBotSession(s) && s.working).length;
const workingCount = Math.max(workingSessions, workingItems);
const working = workingCount > 0;
if (loaded && !loading && multiPicks.size > 0) {
const hostPrefix = activeHostId() || "local";
const liveNeeds = new Set(
items.filter((it) => it?.status === "needs_you").map((it) => `${it._hostId || "local"}:${it.uid}:`),
);
for (const k of multiPicks.keys()) {
if (!k.startsWith(`${hostPrefix}:`)) continue;
const parts = k.split(":");
const itemPrefix = parts.length >= 2 ? `${parts[0]}:${parts[1]}:` : "";
if (itemPrefix && !liveNeeds.has(itemPrefix)) multiPicks.delete(k);
}
}
// Header: avatar (20px) + bot name + 1-line sub meta + 2 icon buttons
const avTarget = bot || { id: botId, name: botId };
const hAvInfo = avatars.get(botId);
const hAvSig = avatarSig(avTarget, hAvInfo);
if (headerAvatarSlot._avSig !== hAvSig) {
headerAvatarSlot._avSig = hAvSig;
const avatarNode = renderAvatar(el, avTarget, hAvInfo);
avatarNode.classList.add("bot-avatar-xs");
headerAvatarSlot.replaceChildren(avatarNode);
}
if (h1) h1.textContent = bot?.name || botId;
headerTitleBtn.setAttribute("aria-label", `${bot?.name || botId} · ${t("Switch bot")}`);
const hasConnectorErr = statuses.some((st) => st.enabled && st.state === "error");
const hasSessionErr = Boolean(
curBotSess?.last_error || curSnapSess?.last_error || curSnapSess?.turn_error,
);
const hasErr = Boolean(bot && !bot.paused && (hasSessionErr || hasConnectorErr));
const metaTone =
!ready() || !bot || bot.paused
? "unknown"
: hasErr
? "blocked"
: working
? "working"
: live.length > 0
? "connected"
: "unknown";
const statusWord = bot?.paused
? "Paused"
: hasErr
? "Error"
: working
? "Working"
: live.length > 0
? (live.every((s) => isAtRestBotSession(s)) ? "Ready" : "Active")
: "Inactive";
const needsCount = currentNeedsCount();
const workingItemCount = liveItems("working").length;
const waitingCount = liveItems("waiting").length;
const hasActiveWork = Boolean(bot && (needsCount > 0 || workingItemCount > 0 || waitingCount > 0));
headerHasActiveWork = hasActiveWork;
headerMetaDot.className = `status-dot ${metaTone} bot-header-meta-dot`;
headerMetaChevron.hidden = !hasActiveWork;
headerMetaBtn.classList.toggle("is-link", hasActiveWork);
headerMetaBtn.disabled = !hasActiveWork;
if (!ready()) {
headerSub.textContent = t("Not connected");
} else if (!bot) {
headerSub.textContent = loaded ? t("Bot not found") : "";
} else if (hasActiveWork) {
const cursorMark = itemsCursor ? "+" : "";
const rawModel = String(bot.model || "").trim();
const agentLabel = refusalAgentLabel(curBotSess?.active_agent_id || bot.agent_id, t);
const modelLabel = rawModel
? formatBotModelSlug(canonicalBotAgent(curBotSess?.active_agent_id || bot.agent_id) === "agy" ? stripAgyEffortSuffix(rawModel).family : rawModel)
: agentLabel;
const metaParts = [modelLabel || agentLabel];
if (bot.paused) metaParts.push(t("Paused"));
else if (hasErr) metaParts.push(t("Error"));
if (workingItemCount > 0) metaParts.push(t("Running {0}", `${workingItemCount}${cursorMark}`));
if (needsCount > 0) metaParts.push(t("Decisions {0}", `${needsCount}${cursorMark}`));
if (waitingCount > 0) metaParts.push(t("On hold {0}", `${waitingCount}${cursorMark}`));
headerSub.textContent = metaParts.filter(Boolean).join(" · ");
} else {
headerSub.textContent = [
refusalAgentLabel(curBotSess?.active_agent_id || bot.agent_id, t),
statusWord === "Working"
? (workingCount > 1 ? t("{0} working", workingCount) : t("Working"))
: t(statusWord),
]
.filter(Boolean)
.join(" · ");
}
headerMetaBtn.setAttribute("aria-label", hasActiveWork ? `${headerSub.textContent} · ${t("View work")}` : headerSub.textContent);
moreBtn.disabled = loaded && !bot;
syncNav();
// Variant E: bot-strip removed completely; headerMetaBtn opens Work tab with zero extra height.
const screenNodes = [header];
const curOffers = pendingOffers();
const offerStripSig = curOffers.length
? `${ready() ? 1 : 0}|${[...busyOffers].join(",")}|${curOffers.map((o) => `${o.offer_id}:${o.name || ""}:${o.purpose || ""}`).join("\x1f")}`
: "";
if (curOffers.length) {
if (offerStrip._sig !== offerStripSig || !offerStrip.children.length) {
offerStrip._sig = offerStripSig;
sync(offerStrip, renderOffersCards());
}
screenNodes.push(offerStrip);
} else {
offerStrip._sig = "";
}
// Keep returning owners on a single conversation. Historical sessions remain
// available through More and show their title while explicitly selected.
const historyCount = live.length + dormantUserChats().length;
const onSecondaryChat = Boolean(curBotSess && !isHomeBotSession(curBotSess));
if ((onSecondaryChat && historyCount >= 1) || (historyCount > 1 && live.filter(isHomeBotSession).length > 1)) {
const displayed = currentDisplayedSession(live);
const activeSess =
displayed?.sess ||
live[0] ||
{ session_id: curSid, bot_id: botId, live: false, working: false, kind: "chat" };
const activeIsLive = Boolean(displayed?.live);
const activeLbl = sessionTabLabel(activeSess, activeIsLive ? displayed.idx : 0, activeIsLive ? live : botSessions);
const statusText = botSessionStatusLabel(activeSess, activeIsLive);
tabStatusDot.className = `status-dot ${!activeIsLive ? "unknown" : activeSess.working ? "working" : "connected"}`;
tabTitleEl.textContent = activeLbl;
tabPressBtn.setAttribute(
"aria-label",
`${activeLbl}, ${t(statusText)}`,
);
const tabCount = historyCount;
tabCountBox.textContent = String(tabCount);
const otherAlert = live.some(
(s) => Number(s.session_id) !== Number(activeSess.session_id) && (s.working || s.needs_you || s.state === "Waiting"),
);
tabCountAlert.hidden = !otherAlert;
const countLbl = tabCount === 1 ? t("1 chat") : t("{0} chats", tabCount);
tabCountBtn.setAttribute(
"aria-label",
otherAlert ? `${countLbl}, ${t("another chat is active")}` : countLbl,
);
screenNodes.push(sessionTabBar);
}
const noticeNodes = [];
if (failure) noticeNodes.push(el("p", failure, "account-error"));
if (chatRefusal && hasCurSid) noticeNodes.push(el("p", chatRefusal, "account-error"));
if (noticeNodes.length) {
sync(statusNotice, noticeNodes);
screenNodes.push(statusNotice);
}
if (archivedChatView && onSecondaryChat) {
const archBar = el("div", undefined, "bot-archive-banner");
archBar.append(
el("span", t("Read-only archive")),
button(t("Home Chat"), () => { archivedChatView = false; return goHomeChat(); }, "secondary small"),
);
screenNodes.push(archBar);
}
screenNodes.push(chatStage, mainNav.bar);
sync(screen, screenNodes);
ensureChatMounted(syncChat);
M.syncBodyFlags?.();
if (panelOpen) renderBotPanel();
if (docsSheetOpen) renderDocsSheet();
}
const detailSnapSig = () => {
const known = new Set(botSessions.map((bs) => Number(bs.session_id)).filter((n) => Number.isSafeInteger(n) && n > 0));
if (Number.isSafeInteger(Number(activeSessionId)) && Number(activeSessionId) > 0) known.add(Number(activeSessionId));
return hostBotSnapSig(activeHostId(), ctx.state.snapshot, known);
};
let lastDetailSnapSig = detailSnapSig();
ctx.signal.addEventListener(
"abort",
() => {
clearTimeout(detailSnapRefreshTimer);
detailSnapRefreshTimer = null;
},
{ once: true },
);
hydrateDetailFromCache();
if (ready()) loading = true;
draw();
load();
if (["work", "automations", "settings", "docs"].includes(pendingTab)) {
Promise.resolve().then(() => {
if (!ctx.signal.aborted && !panelOpen) openBotPanelSheet(pendingTab);
});
}
return {
update() {
const nowReady = ready();
const nextSnapSig = detailSnapSig();
if (nowReady && (!wasReady || (!loaded && !loading && !failure))) {
wasReady = nowReady;
lastDetailSnapSig = nextSnapSig;
load();
return;
}
wasReady = nowReady;
if (nowReady && nextSnapSig !== lastDetailSnapSig) {
lastDetailSnapSig = nextSnapSig;
scheduleDetailSnapRefresh();
}
if (!bot && loaded && !loading) findBotOnOtherHost(activeHostId()).catch(() => {});
draw(true);
},
cleanup() {
clearTimeout(detailSnapRefreshTimer);
detailSnapRefreshTimer = null;
panelOpen = false;
docsSheetOpen = false;
docsSheetBody = null;
docsChildOpen = false;
resetWorkroom(null);
cardMap.clear();
unmountChat();
},
};
}
M.botsUi = { waitingQuestion, buildDecisionNodes, outputLink, outputCard, taskCard, itemLabel, MOVES };
})();
