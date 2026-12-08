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
for (const n of [...parent.children]) if (!wanted.has(n)) n.remove();
let before = null;
for (const n of [...nodes].reverse()) {
if (n.parentElement !== parent || (n.nextSibling !== before && n !== active && !n.contains(active))) {
parent.insertBefore(n, before);
}
before = n;
}
if (active && parent.contains(active) && document.activeElement !== active) {
active.focus({ preventScroll: true });
}
for (const [p, top, left] of scroll) {
p.scrollTop = top;
p.scrollLeft = isVertOnlyScroll(p) ? 0 : left;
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
port.scrollTop += anchor.node.getBoundingClientRect().top - anchor.top;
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
return `${hostId ?? "local"}|${b?.count ?? ""}:${b?.needs_you ?? ""}:${b?.pending_access ?? ""}:${b?.live_sessions ?? ""}|${s}`;
};
const formatSource = (source, t) => {
const raw = String(source || "").trim();
if (!raw) return "";
return raw.toLowerCase() === "email" ? t("Email") : t(raw);
};
const safeMsg = (e, t) => {
const refusal = readBotRefusal(e);
if (refusal) return mobileBotRefusalText(refusal, t);
const raw = String(e?.message || e || "").trim();
if (!raw) return t("Request failed. Check the desktop connection and try again.");
if (/invalid mobile authentication or frame|unexpected (?:daemon|control)|bad request|os error|sqlite|rusqlite|secrets\.enc|vault|dpapi|\/Users\/|\/home\/|\/var\/|\/tmp\/|\\\\/i.test(raw)) {
return t("Request failed. Check the desktop connection and try again.");
}
if (/^group not found(?::|$)/i.test(raw)) return t("Group not found");
if (/^group thread not found(?::|$)/i.test(raw)) return t("Group thread not found");
if (/group message text must be between 1 and 32768 bytes/i.test(raw)) return t("Message must be between 1 and 32,768 bytes.");
if (/^permission denied(?::|$)/i.test(raw)) return t("Permission denied");
const botNotFound = /^bot not found:\s*(.+)$/i.exec(raw);
if (botNotFound) return t("Bot not found: {0}", botNotFound[1]);
const itemNotFound = /^bot item not found:\s*(.+)$/i.exec(raw);
if (itemNotFound) return t("Bot item not found: {0}", itemNotFound[1]);
const schedNotFound = /^schedule not found:\s*(.+)$/i.exec(raw);
if (schedNotFound) return t("Schedule not found: {0}", schedNotFound[1]);
const linkNotFound = /^link not found:\s*(.+)$/i.exec(raw);
if (linkNotFound) return t("Link not found: {0}", linkNotFound[1]);
const alreadyRunning = /^(.+) is already running$/i.exec(raw);
if (alreadyRunning) return t("{0} is already running", alreadyRunning[1]);
return t(raw);
};
const isHomeBotSession = (s) =>
s?.kind
? s.kind === "home"
: !s?.link_id && /^home$/i.test(String(s?.label || "").trim());
const isUserBotChat = (s) =>
s?.kind
? s.kind === "home" || s.kind === "chat"
: !s?.link_id && !/\(group:/i.test(String(s?.label || ""));
const botSessionRank = (s) => (isHomeBotSession(s) ? 0 : isUserBotChat(s) ? 1 : 2);
const sortBotSessions = (arr) =>
(Array.isArray(arr) ? arr : []).slice().sort((a, b) => botSessionRank(a) - botSessionRank(b));
function pickDefaultBotSession(sessions, preferredSid) {
const sorted = sortBotSessions(sessions);
const live = sorted.filter((s) => s?.live && Number(s.session_id) > 0);
const pref = Number(preferredSid);
if (Number.isSafeInteger(pref) && pref > 0 && live.some((s) => Number(s.session_id) === pref)) {
return pref;
}
if (live.length) return Number(live[0].session_id);
const exitedPref =
Number.isSafeInteger(pref) && pref > 0
? sorted.find((s) => !s?.live && Number(s.session_id) === pref && isUserBotChat(s))
: null;
if (exitedPref) return Number(exitedPref.session_id);
const exitedHome = sorted.find(
(s) => !s?.live && Number(s.session_id) > 0 && (isHomeBotSession(s) || isUserBotChat(s)),
);
return exitedHome ? Number(exitedHome.session_id) : null;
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
let serialized = buildPayload(true, true);
if (serialized.length > BOTS_SEED_MAX_JSON) serialized = buildPayload(false, true);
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
avatars: new Map(),
avatarInFlight: new Set(),
activeSessions: new Map(),
};
botsCacheBuckets.set(key, bucket);
loadBotsSeed(bucket);
}
return bucket;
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
rpcHost(ctx, hostId, { action: "bots.avatars.read", bot_ids: batch })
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
rpcHost(ctx, hostId, { action: "bots.avatar.read", bot_id: id })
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
return;
}
for (const [k, bucket] of botsCacheBuckets.entries()) {
if (bucket.hostId === hostId) botsCacheBuckets.delete(k);
}
safeStorageRemove(`${BOTS_SEED_PREFIX}${hostId}`);
},
invalidate: invalidateBotsCache,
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
if (status === "needs_you") return t("Needs You");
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
const eventActorName = (ev, bots, t) => {
const a = ev?.actor;
if (isOwnerActor(a)) return t("You");
if (a?.bot?.bot_id) return botDisplayName(bots, a.bot.bot_id);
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
if (to === "done" || to === "canceled") {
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
const latestDecisions = waitingQuestion;
const latestBotContext = (item) => {
const events = Array.isArray(item?.events) ? item.events : [];
let fallback = null;
for (let i = events.length - 1; i >= 0; i--) {
const ev = events[i];
if (!ev || ev.kind !== "commented") continue;
const txt = String(ev.text || "").trim();
if (!txt) continue;
if (!isOwnerActor(ev.actor)) return { event: ev, text: txt };
if (!fallback) fallback = { event: ev, text: txt };
}
return fallback;
};
const formatItemLinkNode = (el, link, t, compact = false) => {
const [kind, val] = Object.entries(link || {})[0] || [];
if (!val) return null;
const raw = String(val);
if (kind === "dispatch") {
if (compact) return null;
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
const kindLabel = LINK_KIND_LABEL[kind] ? t(LINK_KIND_LABEL[kind]) : t(kind);
return el("span", `${kindLabel}: ${base}`, "bot-link-chip muted");
};
const formatEventText = (ev, t) => {
const raw = String(ev?.text || "").trim();
if (ev?.kind === "status") {
const target = eventStatusTarget(ev);
if (target) return t("Status changed to {0}", statusLabel(target, t));
}
if (ev?.kind === "snoozed") {
const m = /^snoozed until (\d+)$/i.exec(raw);
if (m) return t("Snoozed until {0}", formatTimestamp(Number(m[1]), t));
}
if (ev?.kind === "unsnoozed" || raw.toLowerCase() === "unsnoozed") {
return t("Unsnoozed");
}
if (ev?.kind === "edited") {
if (!raw || raw === "updated item") return t("Updated item");
if (raw.startsWith("{")) {
try {
const parsed = JSON.parse(raw);
if (Array.isArray(parsed?.fields) && parsed.fields.length) {
return t("Updated {0}", parsed.fields.map((f) => t(String(f))).join(", "));
}
} catch {}
}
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
if (ev?.kind === "made" && (!raw || raw === "created item")) {
return t("Created item");
}
return raw;
};
const botDisplayName = (bots, botId) => bots.find((b) => b.id === botId)?.name || botId;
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
const rpcHost = (ctx, hostId, req) => {
try {
return Promise.resolve(hostId && ctx.rpcForHost ? ctx.rpcForHost(hostId, req) : ctx.rpc(req));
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
/** Ensures a bot's Home Chat starts after an agent switch; resolves with the worded refusal, or null (`5fba3d89`). */
async function ensureBotHomeChat(ctx, t, botId, hostId) {
try {
await rpcHost(ctx, hostId, {
action: "bots.chat.open",
bot_id: botId,
});
return null;
} catch (error) {
const refusal = readBotRefusal(error);
return refusal ? mobileBotRefusalText(refusal, t) : null;
}
}
async function openBotTerminalSession(ctx, t, sessionId, hostId) {
const sid = Number(sessionId);
if (!Number.isSafeInteger(sid) || sid <= 0) throw Error(t("Could not open bot chat"));
if (hostId && ctx.activateHost) ctx.activateHost(hostId);
try {
await refreshHost(ctx, hostId);
} catch {}
if (ctx.signal.aborted) return;
const session = ctx.state.sessions?.get?.(sid);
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
}
function sortBotsForDisplay(bots, items, botSessions) {
const now = Date.now();
const liveWork = new Set(
(botSessions || [])
.filter((s) => s.live && s.working)
.map((s) => `${s._hostId ?? ""}:${s.bot_id}`),
);
return bots.slice().sort((a, b) => {
const aNeeds = items.some((i) => i.owner_bot_id === a.id && (i._hostId ?? null) === (a._hostId ?? null) && i.status === "needs_you" && !isActivelySnoozed(i, now)) ? 0 : 1;
const bNeeds = items.some((i) => i.owner_bot_id === b.id && (i._hostId ?? null) === (b._hostId ?? null) && i.status === "needs_you" && !isActivelySnoozed(i, now)) ? 0 : 1;
if (aNeeds !== bNeeds) return aNeeds - bNeeds;
const aWork = liveWork.has(`${a._hostId ?? ""}:${a.id}`) ? 0 : 1;
const bWork = liveWork.has(`${b._hostId ?? ""}:${b.id}`) ? 0 : 1;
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
const meta = [formatSource(req.source, t), botDisplayName(bots, req.bot_id), multiHost && req._hostName ? req._hostName : null]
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
function buildDecisionNodes(ctx, t, opts) {
const { el, button } = ctx;
const { item, disabled, ready, onSubmitAnswer, onRerender } = opts;
const waiting = waitingQuestion(item);
if (!waiting) return [];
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
qHead.append(el("p", d.question, "bot-decision-q"));
if (d.multi) qHead.append(el("span", t("Multi-select"), "bot-status-pill"));
group.append(qHead);
const optsList = Array.isArray(d.options) ? d.options : [];
if (!optsList.length) {
nodes.push(group);
return;
}
const btns = el("div", undefined, "bot-decision-options");
const pickKey = `${item._hostId || "local"}:${item.uid}:${event.id}:${dIdx}`;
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
const b = button(
"",
async () => {
if (disabled || !ready()) return;
await onSubmitAnswer({
option_index: idx,
decision_id: `${event.id}:${dIdx}`,
answer_text: multiQ ? `${questionLine(d.question)} → ${opt}` : opt,
});
},
`${isRec ? "primary" : "secondary"} small bot-opt-btn`,
);
b.setAttribute("aria-label", opt);
b.append(el("span", opt));
if (isRec) b.append(el("span", t("Recommended"), "bot-rec-badge"));
b.disabled = disabled;
btns.append(b);
});
group.append(btns);
}
nodes.push(group);
});
return nodes;
}
function openItemDetailSheet(ctx, t, opts) {
const { el, button } = ctx;
const { item, bots, multiHost, ready, onReload, draftKey, onMountSheet } = opts;
let curItem = item;
let suppressReturn = false;
ctx.sheet(curItem.title || t("Item details"), [], "", (body, sheetSignal) => {
onMountSheet?.(sheetSignal, () => !suppressReturn);
let busy = false;
const runMutation = async (fn, toastMsg, closeAfter = true) => {
if (busy || !ready()) return;
busy = true;
drawSheet();
try {
const res = await fn();
if (ctx.signal.aborted) return;
if (toastMsg) ctx.toast?.(toastMsg);
const shouldClose = typeof closeAfter === "function" ? closeAfter(res) : closeAfter;
if (shouldClose && !sheetSignal?.aborted) ctx.closeSheet?.();
await refreshHost(ctx, curItem._hostId).catch(() => {});
ctx.syncTabBar?.();
await onReload();
} finally {
busy = false;
if (!ctx.signal.aborted && !sheetSignal?.aborted) drawSheet();
}
};
const metaRow = el("div", undefined, "bot-sheet-meta");
const statusPill = el("span", statusLabel(curItem.status, t), `bot-status-pill ${statusTone(curItem.status)}`);
metaRow.append(statusPill);
if (multiHost && curItem._hostName) metaRow.append(el("span", curItem._hostName, "device-badge"));
const ownerBtn = button(
botDisplayName(bots, curItem.owner_bot_id),
() => {
suppressReturn = true;
ctx.closeSheet?.();
openBotDetail(ctx, curItem.owner_bot_id, curItem._hostId, "chat");
},
"text-button bot-owner-chip",
);
metaRow.append(ownerBtn);
const decisionsBox = el("div", undefined, "bot-item-decisions");
const form = el("form", undefined, "bot-item-form");
const input = el("textarea");
input.rows = 2;
const needsAnswer = () => curItem.status === "needs_you";
input.placeholder = t(needsAnswer() ? "Type your answer…" : "Add a comment…");
input.setAttribute("aria-label", t(needsAnswer() ? "Send answer" : "Comment"));
input.value = ctx.state.drafts?.get?.(draftKey) || "";
input.addEventListener("input", () => ctx.state.drafts?.set?.(draftKey, input.value));
const isSheetComposing = bindTextareaImeSubmit(input, () => ctx.act(submitText), sheetSignal);
const submitBtn = button(
t(needsAnswer() ? "Send answer" : "Comment"),
() => submitText(),
needsAnswer() ? "primary small" : "secondary small",
);
const sheetVoice = M.voice?.attach?.(input, form, {
ctx,
targetKind: "item",
targetId: () => curItem.uid,
rpc: (req) => rpcHost(ctx, curItem._hostId, req),
signal: sheetSignal,
});
const submitText = () => {
const text = input.value.trim();
if (!text) throw Error(t("Comment cannot be empty"));
sheetVoice?.onSend?.(text);
const answering = needsAnswer();
return runMutation(
async () => {
if (answering) {
const res = await rpcHost(ctx, curItem._hostId, {
action: "bots.item.answer",
item_id: curItem.uid,
answer_text: text,
});
if (res?.item) curItem = { ...res.item, _hostId: curItem._hostId, _hostName: curItem._hostName };
} else {
const res = await rpcHost(ctx, curItem._hostId, {
action: "bots.item.update",
item_id: curItem.uid,
comment: text,
});
if (res?.item) curItem = { ...res.item, _hostId: curItem._hostId, _hostName: curItem._hostName };
}
input.value = "";
ctx.state.drafts?.delete?.(draftKey);
},
t(answering ? "Answer sent" : "Comment"),
true,
);
};
form.addEventListener("submit", (ev) => {
ev.preventDefault();
if (ev.isComposing || isSheetComposing()) return;
ctx.act(submitText);
});
form.append(input, submitBtn);
const isClosed = () => curItem.status === "done" || curItem.status === "canceled";
const isSnoozed = () => Number(curItem.snoozed_until_ms || 0) > Date.now();
const actionsGrid = el("div", undefined, "bot-sheet-actions");
const chatBtn = button(
t("Open chat"),
() => {
suppressReturn = true;
ctx.closeSheet?.();
openBotDetail(ctx, curItem.owner_bot_id, curItem._hostId, "chat");
},
"secondary small",
);
const doneBtn = button(
t("Done"),
() => {
const comment = input.value.trim();
return runMutation(
async () => {
await rpcHost(ctx, curItem._hostId, {
action: "bots.item.update",
item_id: curItem.uid,
status: "done",
...(comment ? { comment } : {}),
});
if (comment) {
input.value = "";
ctx.state.drafts?.delete?.(draftKey);
}
},
t("Done"),
true,
);
},
"secondary small",
);
const snoozeBtn = button(
t(isSnoozed() ? "Unsnooze" : "Snooze 4h"),
() => {
const wasSnoozed = isSnoozed();
return runMutation(
() =>
rpcHost(ctx, curItem._hostId, {
action: "bots.item.update",
item_id: curItem.uid,
snoozed_until_ms: wasSnoozed ? "clear" : { set: Date.now() + 4 * 3600 * 1000 },
}),
t(wasSnoozed ? "Unsnooze" : "Snooze 4h"),
true,
);
},
"secondary small",
);
const linkForm = el("form", undefined, "bot-item-form");
linkForm.hidden = true;
linkForm.noValidate = true;
const linkInput = el("input");
linkInput.type = "text";
linkInput.placeholder = "https://...";
linkInput.setAttribute("aria-label", t("Link URL"));
const saveLink = () => {
const raw = linkInput.value.trim();
if (!raw) throw Error(t("Enter a link"));
const link = /^https?:\/\//i.test(raw) ? { url: raw } : { file: raw };
return runMutation(
() => rpcHost(ctx, curItem._hostId, { action: "bots.item.link", item_id: curItem.uid, link }),
t("Link added"),
true,
);
};
linkForm.addEventListener("submit", (ev) => {
ev.preventDefault();
ctx.act(saveLink);
});
const saveLinkBtn = button(t("Add link"), saveLink, "primary small");
linkForm.append(linkInput, saveLinkBtn);
const linkBtn = button(
t("Add link"),
() => {
const show = linkForm.hidden;
waitForm.hidden = true;
linkForm.hidden = !show;
if (show) {
linkForm.scrollIntoView?.({ block: "nearest", inline: "nearest" });
linkInput.focus({ preventScroll: true });
}
},
"secondary small",
);
const waitForm = el("form", undefined, "bot-item-form");
waitForm.hidden = true;
const waitInput = el("input");
waitInput.type = "text";
waitInput.maxLength = 200;
waitInput.value = String(curItem.waiting_reason || "");
waitInput.placeholder = t("What is it waiting on?");
waitInput.setAttribute("aria-label", t("Waiting on"));
const saveWait = () => {
const reason = waitInput.value.trim();
if (!reason || /[\r\n]/.test(reason) || [...reason].length > 200) {
throw Error(t("Waiting reason must be a single line (max 200 chars)"));
}
return runMutation(
() =>
rpcHost(ctx, curItem._hostId, {
action: "bots.item.update",
item_id: curItem.uid,
status: "waiting",
waiting_reason: reason,
}),
t("Marked waiting"),
true,
);
};
waitForm.addEventListener("submit", (ev) => {
ev.preventDefault();
ctx.act(saveWait);
});
const saveWaitBtn = button(t("Mark waiting"), saveWait, "primary small");
waitForm.append(waitInput, saveWaitBtn);
const waitBtn = button(
t("Waiting"),
() => {
const show = waitForm.hidden;
linkForm.hidden = true;
waitForm.hidden = !show;
if (show) {
waitForm.scrollIntoView?.({ block: "nearest", inline: "nearest" });
waitInput.focus({ preventScroll: true });
}
},
"secondary small",
);
const cancelBtn = button(
t("Cancel item"),
() =>
runMutation(
() => rpcHost(ctx, curItem._hostId, { action: "bots.item.update", item_id: curItem.uid, status: "canceled" }),
t("Canceled"),
true,
),
"secondary small danger",
);
actionsGrid.append(chatBtn, doneBtn, waitBtn, snoozeBtn, linkBtn, cancelBtn);
const timeline = el("div", undefined, "bot-timeline");
function drawTimeline() {
const events = Array.isArray(curItem.events) ? curItem.events : [];
const hiddenWaitId = activeWaitEventId(curItem);
const waitReason = curItem.status === "waiting" ? String(curItem.waiting_reason || "").trim() : "";
const shownEvents = events.filter((ev) => !(hiddenWaitId !== null && ev?.id === hiddenWaitId));
if (!shownEvents.length && !waitReason) {
timeline.replaceChildren(el("p", t("No activity yet."), "muted"));
return;
}
const rows = shownEvents.map((ev) => {
const mine = isOwnerActor(ev.actor);
const row = el("div", undefined, `bot-timeline-item${mine ? " mine" : ""}`);
const head = el("div", undefined, "bot-timeline-head");
head.append(el("strong", eventActorName(ev, bots, t)), el("span", formatTimestamp(ev.created_at_ms, t)));
row.append(head);
const bodyText = formatEventText(ev, t);
if (bodyText) row.append(el("p", bodyText, "bot-timeline-body"));
return row;
});
if (waitReason) {
const waitCard = el("div", undefined, "bot-wait-card");
const waitHead = el("div", undefined, "bot-wait-card-head");
const waitSince =
curItem.waiting_since_ms ||
events.find((ev) => ev?.id === hiddenWaitId)?.created_at_ms ||
curItem.updated_at_ms;
waitHead.append(el("strong", t("Waiting on")), el("span", formatTimestamp(waitSince, t)));
waitCard.append(waitHead, el("p", waitReason, "bot-wait-card-body"));
rows.push(waitCard);
}
timeline.replaceChildren(...rows);
}
const linksWrap = el("div", undefined, "bot-item-links");
function drawSheet() {
const off = busy || !ready();
statusPill.textContent = statusLabel(curItem.status, t);
statusPill.className = `bot-status-pill ${statusTone(curItem.status)}`;
const linkChips = (curItem.links || []).map((l) => formatItemLinkNode(el, l, t, false)).filter(Boolean);
linksWrap.replaceChildren(...linkChips);
linksWrap.hidden = !linkChips.length;
const decNodes = buildDecisionNodes(ctx, t, {
item: curItem,
disabled: off,
ready,
onRerender: drawSheet,
onSubmitAnswer: (payload) => {
const waitingBefore = waitingQuestion(curItem);
const hadMore = Boolean(waitingBefore && waitingBefore.openIndices.length > 1);
return runMutation(
async () => {
const res = await rpcHost(ctx, curItem._hostId, {
action: "bots.item.answer",
item_id: curItem.uid,
...payload,
});
if (res?.item) {
curItem = { ...res.item, _hostId: curItem._hostId, _hostName: curItem._hostName };
} else if (hadMore && payload?.answer_text) {
const prevEvents = Array.isArray(curItem.events) ? curItem.events : [];
const nextId = prevEvents.reduce((m, e) => Math.max(m, Number(e?.id || 0)), 0) + 1;
curItem = {
...curItem,
events: [
...prevEvents,
{
id: nextId,
kind: "commented",
actor: { owner: { device: "mobile" } },
text: payload.answer_text,
decisions: [],
created_at_ms: Date.now(),
},
],
};
}
return res;
},
t("Answer sent"),
(res) => {
if (res?.item) {
const remaining = waitingQuestion(curItem);
return !(curItem.status === "needs_you" && remaining && remaining.openIndices.length > 0);
}
return !hadMore;
},
);
},
});
decisionsBox.replaceChildren(...decNodes);
decisionsBox.hidden = !decNodes.length;
drawTimeline();
const curSnoozeLbl = t(isSnoozed() ? "Unsnooze" : "Snooze 4h");
snoozeBtn.textContent = curSnoozeLbl;
snoozeBtn.setAttribute("aria-label", curSnoozeLbl);
input.disabled = submitBtn.disabled = off;
sheetVoice?.setDisabled?.(off);
doneBtn.disabled = snoozeBtn.disabled = cancelBtn.disabled = off || isClosed();
waitBtn.disabled = waitInput.disabled = saveWaitBtn.disabled = off || isClosed() || curItem.status === "needs_you";
linkBtn.disabled = linkInput.disabled = saveLinkBtn.disabled = off;
}
const nodes = [metaRow];
if (curItem.description) nodes.push(el("p", curItem.description, "bot-item-desc muted"));
if (curItem.done_means) nodes.push(el("p", `${t("Done means")}: ${curItem.done_means}`, "bot-item-done muted"));
nodes.push(linksWrap, decisionsBox, form, actionsGrid, linkForm, waitForm);
nodes.push(el("p", t("Activity"), "sheet-field-label"));
nodes.push(timeline);
body.append(...nodes);
drawSheet();
}, { closeLabel: t("Close") });
}
function renderItemsList(ctx, t, opts) {
const { el, button } = ctx;
const { items, bots, showBot, ready, onReload, cardMap, multiHost, hideEmpty, container, collapsible, expandedIds, onToggleExpand, sheetDetail, onSubSheet } = opts;
const wrap = container || el("div", undefined, "bots-items-list");
if (!items.length) {
for (const [k, stale] of cardMap) {
stale.cardVoice?.cleanup?.();
cardMap.delete(k);
}
sync(wrap, hideEmpty ? [] : [el("p", t("No items match this filter."), "empty")]);
return wrap;
}
const liveKeys = new Set();
const nodes = [];
for (const item of items) {
const cardKey = item._hostId ? `${item._hostId}:${item.uid}` : item.uid;
liveKeys.add(cardKey);
let entry = cardMap.get(cardKey);
const draftKey = `bot-item:${cardKey}`;
if (!entry) {
const card = el("article", undefined, `bot-item-card${collapsible ? " is-collapsible" : ""}`);
card.dataset.item = item.uid;
const header = el("div", undefined, "bot-item-head");
const headLeft = el("div", undefined, "bot-title-line");
const badge = el("span", undefined, "bot-status-pill");
const hostBadge = el("span", undefined, "device-badge");
headLeft.append(badge, hostBadge);
const headRight = el("div", undefined, "bot-item-head-right");
const botBtn = button(
"",
() => openBotDetail(ctx, entry.current.owner_bot_id, entry.current._hostId, "work"),
"text-button bot-owner-chip",
);
const toggleBtn = button(
t("Details"),
() => entry.onToggle?.(),
"ghost small bot-item-toggle",
);
headRight.append(botBtn);
if (collapsible) headRight.append(toggleBtn);
header.append(headLeft, headRight);
const title = el("strong", undefined, "bot-item-title");
const waitLine = el("p", undefined, "bot-item-wait-line");
waitLine.hidden = true;
const contextBox = el("div", undefined, "bot-item-context");
const contextHead = el("div", undefined, "bot-item-context-head");
const contextWho = el("strong");
const contextTime = el("span");
contextHead.append(contextWho, contextTime);
const contextText = el("p", undefined, "bot-item-context-text");
contextBox.append(contextHead, contextText);
const decisionsBox = el("div", undefined, "bot-item-decisions");
const detailsWrap = el("div", undefined, "bot-item-details");
const desc = el("p", undefined, "bot-item-desc muted");
const doneMeans = el("p", undefined, "bot-item-done muted");
const links = el("div", undefined, "bot-item-links");
const form = el("form", undefined, "bot-item-form");
const input = el("textarea");
input.rows = 2;
input.placeholder = t("Add a comment or answer…");
input.setAttribute("aria-label", t("Comment"));
input.dataset.autofocus = "false";
input.value = ctx.state.drafts?.get?.(draftKey) || "";
input.addEventListener("input", () => ctx.state.drafts?.set?.(draftKey, input.value));
const isCardComposing = bindTextareaImeSubmit(input, () => ctx.act(entry.onComment), ctx.signal);
const controls = el("div", undefined, "bot-item-controls");
const submit = button(t("Comment"), () => entry.onComment(), "secondary small");
const cardVoice = M.voice?.attach?.(input, controls, {
ctx,
targetKind: "item",
targetId: () => entry.current?.uid,
rpc: (req) => rpcHost(ctx, entry.current?._hostId, req),
});
const doneBtn = button(t("Done"), () => entry.onDone(), "primary small");
const snoozeBtn = button(t("Snooze 4h"), () => entry.onSnooze(), "ghost small");
const cancelBtn = button(t("Cancel item"), () => entry.onCancel(), "ghost small");
const linkBtn = button(t("Add link"), () => entry.onLink(), "ghost small");
const activityBtn = button(t("Activity"), () => entry.onOpenSheet?.(), "ghost small");
controls.append(submit, doneBtn, snoozeBtn, linkBtn, activityBtn, cancelBtn);
form.append(input, controls);
const foot = el("div", undefined, "bot-item-foot");
const sheetDetailBtn = button(t("Details"), () => entry.onOpenSheet?.(), "secondary small bot-item-sheet-btn");
const chatJumpBtn = button(t("Open chat"), () => openBotDetail(ctx, entry.current.owner_bot_id, entry.current._hostId, "chat"), "ghost small");
foot.append(sheetDetailBtn, chatJumpBtn);
detailsWrap.append(desc, doneMeans, form);
card.append(header, title, waitLine, contextBox, links, decisionsBox, detailsWrap);
if (sheetDetail) card.append(foot);
entry = {
card,
badge,
hostBadge,
botBtn,
toggleBtn,
title,
waitLine,
contextBox,
contextWho,
contextTime,
contextText,
detailsWrap,
desc,
doneMeans,
links,
decisionsBox,
form,
input,
controls,
submit,
doneBtn,
snoozeBtn,
cancelBtn,
linkBtn,
activityBtn,
foot,
sheetDetailBtn,
chatJumpBtn,
cardVoice,
busy: false,
current: item,
onToggle: null,
onOpenSheet: null,
};
cardMap.set(cardKey, entry);
const finishReload = async () => {
await refreshHost(ctx, entry.current._hostId).catch(() => {});
ctx.syncTabBar?.();
await entry.onReload?.();
};
const mutate = async (patch) => {
if (entry.busy || !ready()) return;
entry.busy = true;
entry.sync?.();
try {
await rpcHost(ctx, entry.current._hostId, {
action: "bots.item.update",
item_id: entry.current.uid,
...patch,
});
if (ctx.signal.aborted) return;
if (patch.comment) {
input.value = "";
ctx.state.drafts?.delete?.(draftKey);
}
await finishReload();
} finally {
entry.busy = false;
entry.sync?.();
}
};
const submitAnswer = async (payload, clearInput = false) => {
if (entry.busy || !ready()) return;
entry.busy = true;
entry.sync?.();
try {
await rpcHost(ctx, entry.current._hostId, {
action: "bots.item.answer",
item_id: entry.current.uid,
...payload,
});
if (ctx.signal.aborted) return;
if (clearInput) {
input.value = "";
ctx.state.drafts?.delete?.(draftKey);
}
ctx.toast?.(t("Answer sent"));
await finishReload();
} finally {
entry.busy = false;
entry.sync?.();
}
};
entry.submitAnswer = submitAnswer;
entry.onComment = () => {
const text = input.value.trim();
if (!text) throw Error(t("Comment cannot be empty"));
cardVoice?.onSend?.(text);
if (entry.current.status === "needs_you") {
return submitAnswer({ answer_text: text }, true);
}
return mutate({ comment: text });
};
form.addEventListener("submit", (e) => {
e.preventDefault();
if (e.isComposing || isCardComposing()) return;
ctx.act(entry.onComment);
});
entry.onDone = () => mutate({ status: "done", ...(input.value.trim() ? { comment: input.value.trim() } : {}) });
entry.onSnooze = () => {
const snoozed = Number(entry.current.snoozed_until_ms || 0) > Date.now();
return mutate({
snoozed_until_ms: snoozed ? "clear" : { set: Date.now() + 4 * 3600 * 1000 },
});
};
entry.onCancel = () => mutate({ status: "canceled" });
entry.onLink = () => {
ctx.sheet(t("Add link"), [], t("Attach a URL or reference to this item."), (body, sheetSignal) => {
entry.onSubSheet?.(sheetSignal);
const lf = el("form", undefined, "bot-item-form");
const urlInput = el("input");
urlInput.type = "text";
urlInput.placeholder = "https://...";
urlInput.setAttribute("aria-label", t("Link URL"));
const add = guardedAction(
async () => {
const raw = urlInput.value.trim();
if (!raw) throw Error(t("Enter a link"));
const link = /^https?:\/\//i.test(raw) ? { url: raw } : { file: raw };
await rpcHost(ctx, entry.current._hostId, {
action: "bots.item.link",
item_id: entry.current.uid,
link,
});
if (!sheetSignal?.aborted) ctx.closeSheet?.();
ctx.toast?.(t("Link added"));
await entry.onReload?.();
},
() => [addBtn],
() => !ready(),
);
const addBtn = button(t("Add link"), add, "primary");
addBtn.disabled = !ready();
lf.addEventListener("submit", (ev) => {
ev.preventDefault();
ctx.act(add);
});
urlInput.addEventListener("keydown", (ev) => {
if (ev.key === "Enter") {
if (ev.isComposing || ev.keyCode === 229) return;
ev.preventDefault();
ctx.act(add);
}
});
lf.append(urlInput, addBtn);
body.append(lf);
});
};
}
entry.current = item;
entry.sync = syncItem;
entry.onReload = onReload;
entry.onSubSheet = onSubSheet;
entry.onToggle = collapsible ? () => onToggleExpand?.(cardKey) : null;
entry.onOpenSheet = () => openItemDetailSheet(ctx, t, { item: entry.current, bots, multiHost, ready, onReload, draftKey, onMountSheet: entry.onSubSheet });
function syncItem() {
const cur = entry.current;
const disabled = entry.busy || !ready();
const waiting = waitingQuestion(cur);
const hasDecisions = Boolean(waiting && waiting.openIndices.length);
const isNeedsTextOnly = cur.status === "needs_you" && !hasDecisions;
const isExpanded = sheetDetail ? isNeedsTextOnly : (!collapsible || !!expandedIds?.has(cardKey));
entry.card.className = `bot-item-card${collapsible ? " is-collapsible" : ""}${cur.status === "needs_you" ? " waiting" : cur.status === "waiting" ? " item-waiting" : ""}`;
entry.badge.textContent = statusLabel(cur.status, t);
entry.badge.className = `bot-status-pill ${statusTone(cur.status)}`;
entry.hostBadge.hidden = !multiHost || !cur._hostName;
if (!entry.hostBadge.hidden) entry.hostBadge.textContent = cur._hostName;
entry.botBtn.hidden = !showBot;
if (showBot) entry.botBtn.textContent = botDisplayName(bots, cur.owner_bot_id);
entry.toggleBtn.hidden = !collapsible;
if (collapsible) {
const lbl = t(isExpanded ? "Hide" : "Details");
entry.toggleBtn.textContent = lbl;
entry.toggleBtn.setAttribute("aria-label", lbl);
entry.toggleBtn.setAttribute("aria-expanded", String(isExpanded));
}
entry.title.textContent = cur.title || "";
const waitSnoozed = Number(cur.snoozed_until_ms || 0) > Date.now();
const waitReason = cur.status === "waiting" && !waitSnoozed ? String(cur.waiting_reason || "").trim() : "";
entry.waitLine.hidden = !waitReason;
entry.waitLine.textContent = waitReason ? `${t("Waiting on")}: ${waitReason}` : "";
const latestCtx = latestBotContext(cur);
const fallbackCtx = sheetDetail ? (cur.description || cur.done_means || "") : "";
if (latestCtx) {
entry.contextWho.textContent = `${eventActorName(latestCtx.event, bots, t)} · ${t("Latest update")}`;
entry.contextTime.textContent = formatTimestamp(latestCtx.event.created_at_ms, t);
entry.contextText.textContent = latestCtx.text;
entry.contextBox.hidden = false;
} else if (fallbackCtx) {
entry.contextWho.textContent = cur.description ? botDisplayName(bots, cur.owner_bot_id) : t("Done means");
entry.contextTime.textContent = "";
entry.contextText.textContent = fallbackCtx;
entry.contextBox.hidden = false;
} else {
entry.contextBox.hidden = true;
}
const decisionNodes = buildDecisionNodes(ctx, t, {
item: cur,
disabled,
ready,
onRerender: syncItem,
onSubmitAnswer: (payload) => entry.submitAnswer(payload, false),
});
entry.decisionsBox.replaceChildren(...decisionNodes);
entry.decisionsBox.hidden = !decisionNodes.length;
entry.detailsWrap.hidden = !isExpanded;
entry.desc.hidden = sheetDetail || !cur.description;
entry.desc.textContent = cur.description || "";
entry.doneMeans.hidden = sheetDetail || !cur.done_means;
entry.doneMeans.textContent = cur.done_means ? `${t("Done means")}: ${cur.done_means}` : "";
const linkNodes = (cur.links || [])
.map((link) => formatItemLinkNode(el, link, t, Boolean(sheetDetail)))
.filter(Boolean);
entry.links.replaceChildren(...linkNodes);
entry.links.hidden = !linkNodes.length;
const isClosed = cur.status === "done" || cur.status === "canceled";
const isSnoozed = Number(cur.snoozed_until_ms || 0) > Date.now();
const snoozeLabel = t(isSnoozed ? "Unsnooze" : "Snooze 4h");
const submitLbl = t(cur.status === "needs_you" ? "Send answer" : "Comment");
entry.submit.textContent = submitLbl;
entry.submit.setAttribute("aria-label", submitLbl);
entry.submit.className = cur.status === "needs_you" ? "primary small" : "secondary small";
entry.input.placeholder = t(cur.status === "needs_you" ? "Type your answer…" : "Add a comment or answer…");
entry.snoozeBtn.textContent = snoozeLabel;
entry.snoozeBtn.setAttribute("aria-label", snoozeLabel);
entry.doneBtn.hidden = entry.snoozeBtn.hidden = entry.cancelBtn.hidden = entry.linkBtn.hidden = entry.activityBtn.hidden = Boolean(sheetDetail);
entry.submit.disabled = disabled;
entry.doneBtn.disabled = disabled || isClosed;
entry.snoozeBtn.disabled = disabled || isClosed;
entry.cancelBtn.disabled = disabled || isClosed;
entry.linkBtn.disabled = disabled;
entry.activityBtn.disabled = disabled;
entry.input.disabled = disabled;
entry.cardVoice?.setDisabled?.(disabled);
entry.foot.hidden = !sheetDetail;
if (sheetDetail) {
const evCount = Array.isArray(cur.events) ? cur.events.length : 0;
entry.sheetDetailBtn.textContent = evCount ? t("Details ({0})", evCount) : t("Details");
entry.sheetDetailBtn.setAttribute("aria-label", t("Details"));
entry.sheetDetailBtn.disabled = disabled;
entry.chatJumpBtn.disabled = !ready();
}
}
syncItem();
nodes.push(entry.card);
}
sync(wrap, nodes);
for (const [k, stale] of cardMap) {
if (!liveKeys.has(k)) {
stale.cardVoice?.cleanup?.();
cardMap.delete(k);
}
}
return wrap;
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
group.append(el("p", t("No items match this filter."), "empty"));
}
for (const s of suggestions) {
const row = el("div", undefined, "bots-row");
const main = el("div", undefined, "bots-row-main");
main.append(
el("strong", s.title),
el("small", [showBot ? botDisplayName(bots, s.bot_id) : null, multiHost && s._hostName ? s._hostName : null, s.why].filter(Boolean).join(" · "), "muted"),
);
if (s.ask) main.append(el("small", s.ask, "muted"));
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
const emojiInput = el("input");
emojiInput.type = "text";
emojiInput.placeholder = t("Emoji (optional)");
emojiInput.setAttribute("aria-label", t("Emoji"));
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
const opt = el("option", tpl.name);
opt.value = tpl.id;
tplSelect.append(opt);
}
})
.catch(() => {});
};
if (targetHosts.length > 1) {
hostSelect.addEventListener("change", () => {
loadTemplates(pickedHostId);
});
}
loadTemplates(pickedHostId);
tplSelect.addEventListener("change", () => {
const chosen = templates.find((x) => x.id === tplSelect.value);
if (!chosen) return;
if (!nameInput.value.trim()) nameInput.value = chosen.name;
if (!descInput.value.trim()) descInput.value = chosen.description || "";
});
const create = guardedAction(
async () => {
const name = nameInput.value.trim();
if (!name) throw Error(t("Bot name is required"));
await rpcHost(ctx, pickedHostId, {
action: "bots.create",
name,
agent_id: agentSelect.value || "claude",
description: descInput.value.trim(),
...(emojiInput.value.trim() ? { emoji: emojiInput.value.trim() } : {}),
...(tplSelect.value ? { template_id: tplSelect.value } : {}),
...(projectSelect.value ? { workspace: projectSelect.value } : {}),
});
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
el("label", t("Linked project"), "sheet-field-label"),
projectSelect,
el("label", t("Description"), "sheet-field-label"),
descInput,
el("label", t("Emoji"), "sheet-field-label"),
emojiInput,
createBtn,
);
body.append(form);
if (Array.isArray(opts.bots) && opts.bots.length >= 2) {
body.append(
button(
t("New Group Chat"),
() => openCreateGroupSheet(ctx, t, opts.bots, reload, targetHosts),
"secondary",
),
);
}
});
}
function openCreateGroupSheet(ctx, t, bots, reload, targetHosts = []) {
const { el, button } = ctx;
const hostIdsWithBots = new Set(bots.map((b) => b._hostId ?? null));
let pickedHostId =
targetHosts.find((h) => hostIdsWithBots.has(h.id ?? null))?.id ??
targetHosts[0]?.id ??
null;
const botsFor = (hid) => bots.filter((b) => (b._hostId ?? null) === (hid ?? null));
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
const newBtn = button(t("New Bot"), () => openCreateBotSheet(ctx, t, () => load(true), botHosts(), { bots }), "icon-button new-bot-btn", "plus");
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
let botSessions = [];
let activeGroupId = ctx.state?.ui?.activeBotGroup?.id || null;
let activeGroupHost = ctx.state?.ui?.activeBotGroup?.hostId ?? null;
let activeThreadId = null;
let groupView = null;
if (ctx.state?.ui?.activeBotGroup) {
ctx.state.ui.activeBotGroup = null;
}
const avatars = new Map();
// Persistent promoted group chat panel so background draw() preserves focus, draft, and reply mode.
const groupPanel = el("section", undefined, "bot-group-panel bot-group-promoted");
const groupPromotedHead = el("div", undefined, "bot-group-promoted-head");
const groupBackBtn = button(
t("Back to bots"),
() => {
clearActiveGroup();
draw();
},
"ghost small",
"back",
);
const groupPromotedTitleWrap = el("div", undefined, "bots-row-main");
const groupPromotedTitle = el("strong", t("Group chats"));
const groupPromotedMembers = el("small", "", "muted");
groupPromotedTitleWrap.append(groupPromotedTitle, groupPromotedMembers);
groupPromotedHead.append(groupBackBtn, groupPromotedTitleWrap);
const groupTop = el("div", undefined, "bot-group-toolbar");
const threadBar = el("div", undefined, "bot-decision-options");
const groupMsgBox = el("div", undefined, "bot-group-messages promoted");
const groupSendForm = el("form", undefined, "bot-item-form");
const groupMentions = el("div", undefined, "bot-decision-options");
const groupTextarea = el("textarea");
groupTextarea.rows = 2;
groupTextarea.placeholder = t("Message group (@mention bots)…");
groupTextarea.setAttribute("aria-label", t("Group message"));
let groupReplyMode = "mentions";
let lastGroupDraftKey = null;
const currentGroupDraftKey = () => (activeGroupId ? `bot-group:${activeGroupHost || ""}:${activeGroupId}` : null);
groupTextarea.addEventListener("input", () => {
const k = currentGroupDraftKey();
if (k) ctx.state.drafts?.set?.(k, groupTextarea.value);
});
const groupModeSelect = el("select");
groupModeSelect.setAttribute("aria-label", t("Reply mode"));
for (const [val, lbl] of [
["mentions", t("Mentioned bots")],
["all", t("All bots")],
]) {
const opt = el("option", lbl);
opt.value = val;
groupModeSelect.append(opt);
}
groupModeSelect.value = groupReplyMode;
groupModeSelect.addEventListener("change", () => {
groupReplyMode = groupModeSelect.value || "mentions";
});
let groupSending = false;
let groupSendSeq = 0;
const submitGroup = async () => {
if (!ready() || !activeGroupId || groupSending) return;
const text = groupTextarea.value.trim();
if (!text) throw Error(t("Enter a message"));
const gSeq = groupLoadSeq;
const lSeq = loadSeq;
const gid = activeGroupId;
const tid = activeThreadId;
const hid = activeGroupHost;
const dk = currentGroupDraftKey();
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
if (dk) ctx.state.drafts?.delete?.(dk);
if (gSeq !== groupLoadSeq || lSeq !== loadSeq) return;
groupTextarea.value = "";
if (res?.group) {
groupView = res.group;
const created = (groupView.threads || []).find((th) => !prevIds.has(th.thread_id));
activeThreadId = groupView.active_thread_id || created?.thread_id || groupView.threads?.[0]?.thread_id || null;
draw();
syncGroupPolling();
groupMsgBox.scrollTop = groupMsgBox.scrollHeight;
} else {
await loadGroup(gid, null, hid);
}
return;
}
groupVoice?.onSend?.(text);
await rpcHost(ctx, hid, {
action: "bots.groups.send",
group_id: gid,
...(tid ? { thread_id: tid } : {}),
text,
reply_mode: groupModeSelect.value || groupReplyMode,
});
if (ctx.signal.aborted) return;
if (dk) ctx.state.drafts?.delete?.(dk);
if (gSeq !== groupLoadSeq || lSeq !== loadSeq) return;
groupTextarea.value = "";
await loadGroup(gid, tid, hid);
groupMsgBox.scrollTop = groupMsgBox.scrollHeight;
} finally {
if (sendSeq === groupSendSeq) {
groupSending = false;
if (!ctx.signal.aborted) syncGroupControls();
}
}
};
const groupSendBtn = button(t("Send"), submitGroup, "primary small");
const groupControls = el("div", undefined, "bot-item-controls");
groupControls.append(groupModeSelect, groupSendBtn);
const groupVoice = M.voice?.attach?.(groupTextarea, groupControls, {
ctx,
targetKind: "group_chat",
targetId: () => activeGroupId,
rpc: (req) => rpcHost(ctx, activeGroupHost, req),
beforeNode: groupSendBtn,
});
const syncGroupControls = () => {
const busy = !ready() || groupSending;
groupTextarea.disabled = groupSendBtn.disabled = groupModeSelect.disabled = busy;
groupVoice?.setDisabled?.(busy);
};
const isGroupComposing = bindTextareaImeSubmit(groupTextarea, () => ctx.act(submitGroup), ctx.signal);
groupSendForm.addEventListener("submit", (e) => {
e.preventDefault();
if (e.isComposing || isGroupComposing()) return;
ctx.act(submitGroup);
});
groupSendForm.append(groupMentions, groupTextarea, groupControls);
groupPanel.append(groupPromotedHead, groupTop, groupMsgBox, groupSendForm);
let loading = false;
let loaded = false;
let failure = null;
let loadSeq = 0;
let groupLoadSeq = 0;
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
const onGroupVis = () => syncGroupPolling();
document.addEventListener("visibilitychange", onGroupVis);
ctx.signal.addEventListener("abort", () => document.removeEventListener("visibilitychange", onGroupVis), { once: true });
}
const clearActiveGroup = () => {
stopGroupPolling();
groupStopping = false;
groupSendSeq++;
groupSending = false;
groupLoadSeq++;
activeGroupId = null;
activeGroupHost = null;
activeThreadId = null;
groupView = null;
lastGroupDraftKey = null;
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
if (!ctx.signal.aborted && !loading) load(false);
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
hydratedSessions.push(...tag(h, bucket.hub.sessions));
}
if (!anyCached) return false;
bots = hydratedBots;
items = hydratedItems;
requests = hydratedReqs;
statuses = hydratedStats;
groups = hydratedGroups;
botSessions = hydratedSessions;
loaded = true;
return true;
};
async function loadGroup(groupId, threadId, hostId = activeGroupHost, opts = {}) {
if (!ready() || !groupId) return;
if (groupId !== activeGroupId || (hostId ?? null) !== (activeGroupHost ?? null)) {
groupSendSeq++;
groupSending = false;
}
const gSeq = ++groupLoadSeq;
const lSeq = loadSeq;
const nearBottom =
!opts.silent ||
(groupMsgBox.scrollHeight || 0) - (groupMsgBox.scrollTop || 0) - (groupMsgBox.clientHeight || 0) <= 64;
const res = await rpcHost(ctx, hostId, {
action: "bots.groups.read",
group_id: groupId,
...(threadId ? { thread_id: threadId } : {}),
limit: 60,
});
if (ctx.signal.aborted || gSeq !== groupLoadSeq || lSeq !== loadSeq) return;
groupView = res?.group || null;
activeGroupId = groupView?.group?.id || groupId;
activeGroupHost = hostId ?? null;
activeThreadId =
threadId ||
groupView?.threads?.[0]?.thread_id ||
groupView?.messages?.at?.(-1)?.thread_id ||
null;
draw();
if (nearBottom) groupMsgBox.scrollTop = groupMsgBox.scrollHeight;
syncGroupPolling();
}
async function load(reset = false) {
const targets = botHosts();
const prevHostSig = lastHostSig;
lastHostSig = hostSig();
const hostChanged = Boolean(prevHostSig && prevHostSig !== lastHostSig);
if (!targets.length) {
++loadSeq;
loading = false;
failure = null;
clearActiveGroup();
const hasRecoverableHost = filteredHosts().some((h) => !h.connection?.blocked);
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
clearActiveGroup();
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
sessions: res?.sessions || [],
etag: typeof res?.etag === "string" ? res.etag : null,
at: Date.now(),
};
bucket.hub = nextHub;
rememberActiveSessions(bucket, nextHub.sessions);
saveBotsSeed(bucket);
return {
host: h,
bots: tag(nextHub.bots),
cursor: nextHub.cursor,
items: tag(nextHub.items),
requests: tag(nextHub.requests),
statuses: tag(nextHub.statuses),
groups: tag(nextHub.groups),
sessions: tag(nextHub.sessions),
};
}
const [botsRes, itemsRes, accessRes, statusRes, groupRes, sessRes] = await Promise.all([
rpcHost(ctx, h.id, { action: "bots.list", limit: 50 }),
fetchBotItemsWithStatus(
ctx,
h.id,
{ action: "bots.items", include_closed: false, status: "needs_you", limit: 100 },
noStatusFilterHosts,
),
rpcHost(ctx, h.id, { action: "bots.access.list", limit: 50 }),
rpcHost(ctx, h.id, { action: "bots.connectors.status" }),
rpcHost(ctx, h.id, { action: "bots.groups.list", limit: 50 }),
rpcHost(ctx, h.id, { action: "bots.sessions.list" }).catch(() => ({ sessions: [] })),
]);
const nextHub = {
bots: botsRes?.bots || [],
cursor: botsRes?.next_cursor || null,
items: itemsRes?.items || [],
requests: accessRes?.requests || [],
statuses: statusRes?.statuses || [],
groups: groupRes?.groups || [],
sessions: sessRes?.sessions || [],
etag: null,
at: Date.now(),
};
bucket.hub = nextHub;
rememberActiveSessions(bucket, nextHub.sessions);
saveBotsSeed(bucket);
return {
host: h,
bots: tag(nextHub.bots),
cursor: nextHub.cursor,
items: tag(nextHub.items),
requests: tag(nextHub.requests),
statuses: tag(nextHub.statuses),
groups: tag(nextHub.groups),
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
botSessions = perHost.flatMap((r) => r.sessions);
lastSnapSig = botSnapSig();
syncAvatarsFromCache(perHost.map((r) => r.host));
loaded = true;
const matchedGroup = activeGroupId
? groups.find((g) => g.id === activeGroupId && (!activeGroupHost || (g._hostId ?? null) === (activeGroupHost ?? null)))
: null;
if (matchedGroup) {
activeGroupHost = matchedGroup._hostId ?? null;
const hostOutcome = perHost.find((r) => (r.host.id ?? null) === (activeGroupHost ?? null));
if (reset || !groupView || !hostOutcome?.unchanged) {
await loadGroup(matchedGroup.id, activeThreadId, activeGroupHost).catch(() => {});
}
} else if (activeGroupId) {
clearActiveGroup();
}
} else if (hostChanged) {
bots = [];
items = [];
requests = [];
statuses = [];
groups = [];
botSessions = [];
botsCursors.clear();
clearActiveGroup();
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
groupPromotedMembers.textContent = (groupView.group?.bot_ids || []).map((id) => botDisplayName(bots, id)).join(", ");
const threadNodes = [];
for (const th of groupView.threads || []) {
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
const gSeq = groupLoadSeq;
const lSeq = loadSeq;
const gid = activeGroupId;
const hid = activeGroupHost;
const prevIds = new Set((groupView?.threads || []).map((th) => th.thread_id));
groupThreadBusy = true;
newThread.disabled = true;
try {
const res = await rpcHost(ctx, hid, { action: "bots.groups.new_thread", group_id: gid });
if (ctx.signal.aborted || gSeq !== groupLoadSeq || lSeq !== loadSeq) return;
if (res?.group) {
groupView = res.group;
const created = (groupView.threads || []).find((th) => !prevIds.has(th.thread_id));
activeThreadId = created?.thread_id || groupView.threads?.[0]?.thread_id || null;
draw();
} else {
await loadGroup(gid, null, hid);
}
} finally {
groupThreadBusy = false;
if (!ctx.signal.aborted) newThread.disabled = !ready();
}
},
"filter-chip",
);
newThread.disabled = !ready() || groupThreadBusy;
threadNodes.push(newThread);
sync(threadBar, threadNodes);
const topNodes = [threadBar];
if (groupView.active_run) {
const stopBtn = button(
t(groupStopping ? "Stopping…" : "Stop"),
async () => {
if (groupStopping) return;
const gSeq = groupLoadSeq;
const lSeq = loadSeq;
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
if (ctx.signal.aborted || gSeq !== groupLoadSeq || lSeq !== loadSeq) return;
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
const msgNodes = [];
const msgs = groupView.messages || [];
if (!msgs.length) {
msgNodes.push(el("p", t("No messages yet."), "muted"));
} else {
for (const msg of msgs) {
const item = el("div", undefined, "bot-group-msg");
const senderName =
msg.sender_id === "owner" || msg.sender_name === "owner"
? t("You")
: msg.sender_name || msg.sender_id;
item.append(
el("strong", `${senderName}${msg.in_progress ? ` · ${t("Working")}` : ""}`),
el("p", msg.body || ""),
);
msgNodes.push(item);
}
}
sync(groupMsgBox, msgNodes);
syncGroupPolling();
const draftKey = currentGroupDraftKey();
if (draftKey !== lastGroupDraftKey) {
lastGroupDraftKey = draftKey;
groupTextarea.value = ctx.state.drafts?.get?.(draftKey) || "";
}
const mentionNodes = [];
for (const bid of groupView.group?.bot_ids || []) {
const b = bots.find((x) => x.id === bid && (x._hostId ?? null) === (activeGroupHost ?? null)) || bots.find((x) => x.id === bid);
const slug = b?.slug || bid;
const chip = button(`@${slug}`, () => {
groupTextarea.value = `${groupTextarea.value ? `${groupTextarea.value.trimEnd()} ` : ""}@${slug} `;
const dk = currentGroupDraftKey();
if (dk) ctx.state.drafts?.set?.(dk, groupTextarea.value);
groupTextarea.focus();
}, "filter-chip");
mentionNodes.push(chip);
}
sync(groupMentions, mentionNodes);
if (groupModeSelect.value !== groupReplyMode) groupModeSelect.value = groupReplyMode;
syncGroupControls();
return groupPanel;
}
const hubGroupBox = el("div", undefined, "inset-group orca-bots-list");
const hubBotRows = new Map();
const hubGroupRows = new Map();
function draw() {
if (ctx.signal.aborted) return;
const anchor = captureAnchor(list, ".orca-bot-row,.bots-section");
const hosts = filteredHosts();
const isLegacyOnly = hosts.length > 0 && !!M.legacyNoBots?.(hosts);
newBtn.disabled = !ready();
refreshBtn.disabled = loading || !ready();
const nodes = [];
if (!ready() && !isLegacyOnly) nodes.push(el("p", t("Reconnect to manage bots."), "muted bots-offline-hint"));
if (failure) nodes.push(el("p", failure, "account-error"));
const groupOpen = !!(activeGroupId && groupView);
if (groupOpen) {
nodes.push(renderGroupPanel());
} else if (loading && !bots.length && !groups.length && !isLegacyOnly) {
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
const rowNodes = [];
const liveBotKeys = new Set();
const liveGroupKeys = new Set();
for (const bot of sortedBots) {
const botHost = bot._hostId ?? null;
const rowKey = `${botHost ?? ""}\0${bot.id}`;
liveBotKeys.add(rowKey);
const openItems = items.filter((i) => i.owner_bot_id === bot.id && (i._hostId ?? null) === botHost && i.status === "needs_you" && !isActivelySnoozed(i, now)).length;
const pendingAccess = requests.filter((r) => r.bot_id === bot.id && (r._hostId ?? null) === botHost && r.status === "pending");
const needsCount = openItems + pendingAccess.length;
const botErrors = statuses.filter((s) => s.bot_id === bot.id && (s._hostId ?? null) === botHost && s.enabled && s.state === "error").length;
const botAllSessions = botSessions.filter((s) => s.bot_id === bot.id && (s._hostId ?? null) === botHost);
const sessionErrors = botAllSessions.filter((s) => Boolean(s.last_error));
const liveSessions = botAllSessions.filter((s) => s.live);
const workingCount = liveSessions.filter((s) => s.working).length;
const avKey = bot._hostId ? `${bot._hostId}:${bot.id}` : bot.id;
const avInfo = avatars.get(avKey);
const avSig = JSON.stringify([
bot.avatar || "",
bot.avatar_color || "",
avInfo?.mime || "",
avInfo?.data_base64 || "",
bot.emoji || "",
String(bot.name || "B").slice(0, 1).toUpperCase(),
]);
let entry = hubBotRows.get(rowKey);
if (!entry) {
const row = button("", () => openBotDetail(ctx, entry.bot.id, entry.bot._hostId, "chat"), "orca-bot-row");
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
previewText = sessionErrors[0].last_error || t("Error");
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
previewText = bot.description || t("Idle");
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
const row = button("", () => loadGroup(entry.group.id, null, entry.group._hostId ?? null), "orca-bot-row orca-group-row");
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
const sub = (g.bot_ids || []).map((id) => botDisplayName(bots, id)).join(", ") || g.description || t("Group chats");
text(entry.previewEl, sub);
const aria = [g.name, sub, showDev && g._hostName ? g._hostName : null].filter(Boolean).join(" · ");
if (entry.row.getAttribute("aria-label") !== aria) entry.row.setAttribute("aria-label", aria);
rowNodes.push(entry.row);
}
sync(hubGroupBox, rowNodes);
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
nodes.push(hubGroupBox);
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
const headerTitleRow = el("span", undefined, "bot-header-title-row");
if (h1) headerTitleRow.append(headerAvatarSlot, h1);
const headerMetaRow = el("span", undefined, "bot-header-meta-row");
const headerMetaDot = el("span", undefined, "status-dot unknown bot-header-meta-dot");
headerMetaDot.setAttribute("aria-hidden", "true");
const headerSub = el("small", "", "header-sub");
headerMetaRow.append(headerMetaDot, headerSub);
const headerTitleBtn = button("", () => openBotSwitcherSheet(), "bot-header-title-btn");
headerTitleBtn.setAttribute("aria-label", `${botId} · ${t("Switch bot")}`);
headerTitleBtn.append(headerTitleRow, headerMetaRow);
headerCopy?.replaceChildren(headerTitleBtn);
const panelBtn = button(t("Items"), () => openBotPanelSheet("work"), "icon-button bot-panel-btn", "tasks");
panelBtn.dataset.botPanelTrigger = "true";
const panelBtnBadge = el("span", "", "bot-header-badge");
panelBtnBadge.hidden = true;
panelBtnBadge.setAttribute("aria-hidden", "true");
panelBtn.append(panelBtnBadge);
const moreBtn = button(t("More actions"), () => openBotMoreSheet(), "icon-button bot-more-btn", "more");
moreBtn.dataset.botMoreTrigger = "true";
header.append(panelBtn, moreBtn);
// Conditional 1-line needs strip (Orca Nz — omitted from DOM when needsCount === 0)
const needsStrip = el("div", undefined, "bot-needs-strip");
const needsDot = el("span", undefined, "bot-needs-dot");
needsDot.setAttribute("aria-hidden", "true");
const needsMsg = el("span", "", "bot-needs-msg");
const needsViewBtn = button(t("View"), () => openBotPanelSheet("work"), "bot-needs-view");
needsStrip.append(needsDot, needsMsg, needsViewBtn);
// Orca 1.4.274 MobileSessionTabBar (single 44px bar, shown only when >=1 live session)
const sessionTabBar = el("nav", undefined, "bot-session-tabbar");
sessionTabBar.setAttribute("aria-label", t("Sessions"));
const tabCell = el("div", undefined, "bot-tab-cell");
let swipeEndedAt = 0;
const tabPressBtn = button(
"",
() => {
if (Date.now() - swipeEndedAt < 400) return;
const cur = currentLiveSession();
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
const tabAddBtn = button("", () => startOrOpenBotChat(), "bot-tab-side-cell bot-tab-add-cell");
tabAddBtn.setAttribute("aria-label", t("New Chat"));
tabAddBtn.append(ctx.icon("plus"));
sessionTabBar.append(tabCell, tabCountBtn, tabAddBtn);
const statusNotice = el("div", undefined, "bot-chat-notices");
const chatStage = el("div", undefined, "bot-chat-stage");
screen.append(header, chatStage);
root.append(screen);
const pendingTab = ctx.state?.ui?.botPendingTab || null;
if (ctx.state?.ui) ctx.state.ui.botPendingTab = null;
let panelOpen = false;
let panelTab = ["work", "automations", "settings"].includes(pendingTab) ? pendingTab : "work";
let bot = null;
let allBots = [];
let allItems = [];
let allGroups = [];
let allBotSessions = [];
let items = [];
let itemsCursor = null;
let statuses = [];
let suggestions = [];
let requests = [];
let upcoming = null;
let botSessions = [];
let activeSessionId = null;
let chatHandle = null;
let chatMountedSid = null;
let chatStarting = false;
let chatRefusal = null;
let includeClosed = false;
let includeSnoozed = false;
let soulLoaded = false;
let soulLoading = false;
let soulText = "";
let memoryText = "";
let allowMemoryDelete = false;
let loading = false;
let failure = null;
let loadSeq = 0;
const avatars = new Map();
const cardMap = new Map();
const expandedItems = new Set();
// Persistent Bot Panel Bottom Sheet containers so background load()/draw() preserves focus, drafts, and scroll.
const panelWrap = el("div", undefined, "bot-panel-sheet");
const panelTabsEl = el("div", undefined, "bot-seg-tabs bot-panel-tabs");
panelTabsEl.setAttribute("role", "tablist");
const panelTabButtons = new Map();
for (const [id, lbl, isErr] of [
["work", t("Work"), false],
["automations", t("Automations"), true],
["settings", t("Settings"), false],
]) {
const b = button(
"",
() => {
if (panelTab !== id) {
panelTab = id;
panelBody.scrollTop = 0;
panelBody.scrollLeft = 0;
}
if (id === "settings" && !soulLoaded && !soulLoading) loadDocs().catch(() => {});
renderBotPanel();
},
"bot-seg-tab",
);
b.setAttribute("role", "tab");
b.setAttribute("aria-label", lbl);
b.dataset.botTab = id;
const labelSpan = el("span", lbl);
const badgeSpan = el("span", "", `bot-seg-badge${isErr ? " blocked" : ""}`);
badgeSpan.hidden = true;
b.append(labelSpan, badgeSpan);
panelTabButtons.set(id, { btn: b, badge: badgeSpan });
panelTabsEl.append(b);
}
const panelBody = el("div", undefined, "bot-panel-body");
panelWrap.append(panelTabsEl, panelBody);
// Persistent sections/inputs in Bot Panel so background draw() preserves focus, cursor, scroll, and drafts.
const accessCtrl = createAccessSection(ctx, t);
const itemSec = el("section", undefined, "bots-section");
const itemHead = el("div", undefined, "home-section-heading");
itemHead.append(el("h2", t("Items"), "section-title"));
const addItemBtn = button(`+ ${t("New Item")}`, openCreateItemSheet, "filter-chip");
itemHead.append(addItemBtn);
const itemFilters = el("div", undefined, "bot-decision-options");
const closedBtn = button(t("Include closed"), () => {
includeClosed = !includeClosed;
return load(true);
}, "filter-chip");
const snoozeBtn = button(t("Include snoozed"), () => {
includeSnoozed = !includeSnoozed;
return load(true);
}, "filter-chip");
itemFilters.append(closedBtn, snoozeBtn);
const itemsWrap = el("div", undefined, "bots-items-list");
const moreItemsBtn = button(t("Load more"), loadMoreItems, "secondary");
itemSec.append(itemHead, itemFilters, itemsWrap);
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
ctx.state.drafts?.set?.(lastReplyDraftKey, replyInput.value);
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
ctx.state.drafts?.delete?.(replyDraftKey());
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
const docCard = el("div", undefined, "inset-group bot-docs-card");
const soulArea = el("textarea");
soulArea.rows = 4;
soulArea.setAttribute("aria-label", t("Soul"));
soulArea.dataset.autofocus = "false";
soulArea.addEventListener("input", () => (soulText = soulArea.value));
const saveSoulAction = guardedAction(
async () => {
await ctx.rpc({ action: "bots.soul.set", bot_id: botId, content: soulArea.value });
ctx.toast?.(t("Soul saved"));
},
() => [saveSoul],
() => !ready(),
);
const saveSoul = button(t("Save Soul"), saveSoulAction, "secondary small");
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
() => !ready(),
);
const saveMem = button(t("Save Memory"), saveMemAction, "secondary small");
const loadDocsBtn = button(t("Load"), () => loadDocs(), "filter-chip");
docHead.append(loadDocsBtn);
docCard.append(
el("label", "SOUL.md", "sheet-field-label"),
soulArea,
saveSoul,
el("label", "MEMORY.md", "sheet-field-label"),
memArea,
delToggle,
saveMem,
);
docSec.append(docHead);
function liveBotSessions() {
return sortBotSessions(botSessions).filter((s) => s.live);
}
function currentLiveSessionIndex(live = liveBotSessions()) {
const idx = live.findIndex((s) => Number(s.session_id) === Number(activeSessionId));
return idx >= 0 ? idx : live.length ? 0 : -1;
}
function currentLiveSession(live = liveBotSessions()) {
const idx = currentLiveSessionIndex(live);
return idx >= 0 ? live[idx] : null;
}
function setActiveSession(sid) {
const num = Number(sid);
if (!Number.isSafeInteger(num) || num <= 0) return;
activeSessionId = num;
const bucket = botsCacheBucket(ctx, activeHostId());
bucket.activeSessions.set(botId, num);
saveBotsSeed(bucket);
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
function currentNeedsCount() {
const now = Date.now();
return (
items.filter((i) => i.status === "needs_you" && !isActivelySnoozed(i, now)).length +
requests.filter((r) => r.status === "pending").length
);
}
function currentAutoErrCount() {
return (upcoming?.schedules || []).filter((s) => s?.last_refusal || s?.last_error).length;
}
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
firstChatControls.startBtn.textContent = lbl;
firstChatControls.startBtn.setAttribute("aria-label", lbl);
firstChatControls.startBtn.disabled = dis;
firstChatControls.input.disabled = dis;
firstChatControls.voice?.setDisabled?.(dis);
}
function unmountChat(keepFirstChat = false) {
if (!keepFirstChat) cleanupFirstChatVoice();
if (chatHandle) {
chatHandle.unmount?.();
chatHandle = null;
}
chatMountedSid = null;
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
if (s && !s.live) return true;
const existing = ctx.state.sessions?.get?.(wantSid);
if (existing) {
if (existing.exited || existing.agent_exited) return true;
if (!existing._synthetic) return false;
}
const nonTruncSnap = Boolean(
ctx.state.snapshot && ctx.state.snapshot.truncated !== true,
);
if (nonTruncSnap && (!s || !s.live) && (!existing || existing._synthetic)) {
return true;
}
return false;
}
function ensureBotSessionEntry(wantSid) {
if (!Number.isSafeInteger(wantSid) || wantSid <= 0) return;
const s = botSessions.find((x) => Number(x.session_id) === wantSid);
const existing = ctx.state.sessions?.get?.(wantSid);
if (existing && !existing._synthetic) {
if (s) existing.last_error = s.last_error || null;
const botDead = Boolean((s && !s.live) || existing.agent_exited);
if (botDead) {
if (!existing.exited && s && !s.live && !existing.agent_exited) {
existing._botDead = true;
}
existing.exited = true;
existing.state = "Exited";
} else if (s && s.live) {
if (existing._botDead) {
delete existing._botDead;
existing.exited = false;
existing.state = s.working ? "Working" : "Done";
} else if (
!existing.exited &&
s.working &&
(existing.state === "Done" || existing.state === "Unknown")
) {
existing.state = "Working";
}
}
lastKnownBotSessions.set(wantSid, existing);
return;
}
const lastKnown = lastKnownBotSessions.get(wantSid) || null;
const droppedFromSnapshot = Boolean(
ctx.state.snapshot &&
ctx.state.snapshot.truncated !== true &&
lastKnown &&
Number(lastKnown.id) === wantSid &&
!existing,
);
if (lastKnown && Number(lastKnown.id) === wantSid) {
const exited =
droppedFromSnapshot ||
Boolean(lastKnown.agent_exited) ||
(s ? !s.live : !!lastKnown.exited);
ctx.state.sessions?.set?.(wantSid, {
...lastKnown,
state: exited ? "Exited" : s ? (s.working ? "Working" : "Done") : lastKnown.state,
exited,
last_error: s ? (s.last_error || null) : (lastKnown.last_error || null),
});
if (droppedFromSnapshot && ready()) scheduleDetailSnapRefresh();
return;
}
const normAgent = M.agentKey?.(bot?.agent_id) || bot?.agent_id || "";
const nonTruncSnapMissing = Boolean(
ctx.state.snapshot &&
ctx.state.snapshot.truncated !== true &&
(!existing || existing._synthetic),
);
const isExited = s ? !s.live : nonTruncSnapMissing;
if (!existing) {
const key = `bot:${botId}`;
const synth = {
id: wantSid,
agent: normAgent,
title: s?.label || bot?.name || botId,
state: isExited ? "Exited" : s?.working ? "Working" : "Done",
exited: isExited,
last_error: s?.last_error || null,
groupKey: key,
_synthetic: true,
};
ctx.state.sessions?.set?.(wantSid, synth);
} else if (existing._synthetic) {
existing.state = isExited ? "Exited" : s?.working ? "Working" : "Done";
existing.exited = isExited;
if (s) existing.last_error = s.last_error || null;
if (normAgent && !existing.agent) existing.agent = normAgent;
}
}
function getBotModelMeta() {
if (!bot) return null;
const canon = bot.agent_id === "antigravity" ? "agy" : bot.agent_id || "";
const rawModel = String(bot.model || "").trim();
let eff = String(bot.effort || "").trim().toLowerCase();
const cached = botModelCatalogs.get(canon) || [];
if (canon && rawModel && !cached.length && !botModelCatalogPending.has(canon) && ready()) {
botModelCatalogPending.add(canon);
rpcHost(ctx, null, { action: "bots.models", agent_id: canon })
.then((res) => {
const listItems = Array.isArray(res?.models) ? res.models : [];
if (listItems.length) {
botModelCatalogs.set(canon, listItems);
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
const canon = bot.agent_id === "antigravity" ? "agy" : bot.agent_id || "";
if (!canon) return { supported: false, items: [] };
const res = await rpcHost(ctx, null, { action: "bots.models", agent_id: canon });
const rawList = Array.isArray(res?.models) ? res.models : [];
if (rawList.length) botModelCatalogs.set(canon, rawList);
const defaultEfforts =
canon === "claude"
? ["low", "medium", "high", "max"]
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
async function onPickBotModel({ model, effort }) {
if (!bot) return { applied: false, reason: t("Bot not found") };
const canon = bot.agent_id === "antigravity" ? "agy" : bot.agent_id || "";
const cached = botModelCatalogs.get(canon) || [];
let nextModel = String(model ?? bot.model ?? "").trim();
let nextEffort =
effort !== undefined
? String(effort || "").trim().toLowerCase()
: String(bot.effort || "").trim().toLowerCase();
if (canon === "agy" && nextModel && nextEffort) {
const fam = stripAgyEffortSuffix(nextModel).family;
const resolved = resolveBotModelChoiceId("agy", fam, nextEffort, cached);
if (resolved) nextModel = resolved;
}
const res = await ctx.rpc({
action: "bots.update",
bot_id: botId,
agent_id: canon || bot.agent_id,
...(nextModel ? { model: nextModel } : { clear_model: true }),
...(nextEffort ? { effort: nextEffort } : { clear_effort: true }),
});
if (res?.bot) bot = res.bot;
const meta = getBotModelMeta();
refreshHost(ctx, null).catch(() => {});
load(true).catch(() => {});
return {
applied: true,
model: canon === "agy" ? stripAgyEffortSuffix(meta?.model || nextModel).family : meta?.model || nextModel,
label: meta?.label || formatBotModelSlug(nextModel),
effort: meta?.effort || nextEffort || null,
};
}
const lastKnownBotSessions = new Map();
const botModelCatalogs = new Map();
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
}
const exact = bucket.details.get(detailFilterKey());
if (exact) {
bot = exact.bot || allBots.find((b) => b.id === botId) || null;
items = exact.items || [];
itemsCursor = exact.itemsCursor || null;
statuses = exact.statuses || [];
suggestions = exact.suggestions || [];
requests = exact.requests || [];
upcoming = exact.upcoming || null;
botSessions = exact.sessions || allBotSessions.filter((s) => s.bot_id === botId);
loaded = true;
} else {
bot = allBots.find((b) => b.id === botId) || null;
botSessions = allBotSessions.filter((s) => s.bot_id === botId);
}
if (h1 && bot?.name) h1.textContent = bot.name;
const picked = pickDefaultBotSession(botSessions, activeSessionId || bucket.activeSessions.get(botId));
if (picked) {
activeSessionId = picked;
chatRefusal = null;
} else if (!activeSessionId && bucket.activeSessions.has(botId)) {
activeSessionId = bucket.activeSessions.get(botId);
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
function ensureChatMounted() {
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
if (chatMountedSid === wantSid && chatHandle) {
chatHandle.setVisible?.(true);
chatHandle.setQuestion?.(botLiveQuestion(wantSid));
chatHandle.update?.();
return;
}
unmountChat();
lastEmptyKey = null;
chatStage.replaceChildren();
chatMountedSid = wantSid;
chatHandle = M.chat.mount(chatStage, {
ctx,
sessionId: wantSid,
agentIcon: M.agentIcon,
visible: true,
botSession: true,
isSessionExited: () => isBotSessionExited(wantSid),
getBotModel: () => getBotModelMeta(),
loadBotModels: () => loadBotModels(),
onPickBotModel: (picked) => onPickBotModel(picked),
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
onSwitchTerm: () => openBotTerminalSession(ctx, t, wantSid, null),
});
chatHandle?.setQuestion?.(botLiveQuestion(wantSid));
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
!startOpts?.forceNew &&
Number.isSafeInteger(resumeSid) &&
resumeSid > 0;
chatStarting = true;
chatRefusal = null;
draw();
try {
const res = await ctx.rpc({
action: "bots.chat.open",
bot_id: botId,
...(hasResumeSid ? { session_id: resumeSid } : {}),
...(promptText ? { prompt: promptText } : {}),
});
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
const emptyKey = JSON.stringify([notFound, Boolean(bot?.paused), chatRefusal || "", Boolean(ready())]);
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
if (chatRefusal) {
box.append(el("p", chatRefusal, "account-error"));
}
if (bot?.paused) {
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
box.append(
el("p", t("This bot is paused. Resume it to start a chat."), "muted"),
resumeBtn,
);
} else {
box.append(el("p", t("Send a message to start chatting with this bot."), "muted"));
const draftKey = `bot-first-chat:${detailHostDraftScope()}:${botId}`;
const form = el("form", undefined, "bot-first-chat-form");
const input = el("textarea");
input.rows = 2;
input.placeholder = t("Message this bot…");
input.setAttribute("aria-label", t("Message this bot…"));
input.value = ctx.state.drafts?.get?.(draftKey) || "";
input.addEventListener("input", () => ctx.state.drafts?.set?.(draftKey, input.value));
const sendPrompt = async () => {
const text = input.value.trim();
if (text) firstChatVoice?.onSend?.(text);
const nextSid = Number(await startOrOpenBotChat(text || undefined));
if (!ctx.signal.aborted && Number.isSafeInteger(nextSid) && nextSid > 0) {
input.value = "";
ctx.state.drafts?.delete?.(draftKey);
}
};
const isFirstComposing = bindTextareaImeSubmit(input, () => ctx.act(sendPrompt), ctx.signal);
form.addEventListener("submit", (e) => {
e.preventDefault();
if (e.isComposing || isFirstComposing()) return;
ctx.act(sendPrompt);
});
const row = el("div", undefined, "bot-item-controls");
const startBtn = button(
t(chatStarting ? "Starting chat…" : "Start chat"),
sendPrompt,
"primary small",
);
row.append(startBtn);
firstChatVoice = M.voice?.attach?.(input, row, {
ctx,
targetKind: "bot_chat",
targetId: () => botId,
beforeNode: startBtn,
});
firstChatControls = { input, startBtn, voice: firstChatVoice };
syncFirstChatBusy();
form.append(input, row);
box.append(form);
}
chatStage.replaceChildren(box);
}
async function loadDocs() {
if (!ready() || soulLoading) return;
soulLoading = true;
try {
const [sRes, mRes] = await Promise.all([
ctx.rpc({ action: "bots.soul.get", bot_id: botId }),
ctx.rpc({ action: "bots.memory.get", bot_id: botId }),
]);
if (ctx.signal.aborted) return;
soulText = sRes?.content || "";
memoryText = mRes?.content || "";
soulArea.value = soulText;
memArea.value = memoryText;
soulLoaded = true;
} finally {
soulLoading = false;
if (!ctx.signal.aborted) draw();
}
}
async function load(force = false) {
if (!ready()) {
failure = null;
draw();
return;
}
const hid = activeHostId();
const bucket = botsCacheBucket(ctx, hid);
if (force) invalidateBotsCache(ctx, hid, botId);
const seq = ++loadSeq;
loading = true;
failure = null;
draw();
try {
const fKey = detailFilterKey();
if (hostSupportsBotsBundle(ctx, hid)) {
const cachedDetail = bucket.details.get(fKey);
const needRail = !bucket.hub || force || Date.now() - (bucket.hub.at || 0) > 15000;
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
requests = res?.requests || [];
upcoming = res?.upcoming && typeof res.upcoming === "object" ? res.upcoming : null;
const respSessions = res?.sessions || [];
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
groups: allGroups,
sessions: allBotSessions,
at: Date.now(),
};
rememberActiveSessions(bucket, allBotSessions);
} else {
botSessions = respSessions.filter((s) => s.bot_id === botId);
allBotSessions = [...allBotSessions.filter((s) => s.bot_id !== botId), ...botSessions];
if (bot && allBots.length) {
allBots = allBots.map((b) => (b.id === bot.id ? bot : b));
}
if (bucket.hub) {
bucket.hub.bots = allBots.length ? allBots : bucket.hub.bots;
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
? `/host/${encodeURIComponent(hid)}/bots/${encodeURIComponent(slugMatch.id)}`
: `/bots/${encodeURIComponent(slugMatch.id)}`;
ctx.go(slugRoute, true);
return;
}
}
activeSessionId = pickDefaultBotSession(botSessions, activeSessionId || bucket.activeSessions.get(botId));
if (activeSessionId) {
chatRefusal = null;
bucket.activeSessions.set(botId, Number(activeSessionId));
} else {
bucket.activeSessions.delete(botId);
}
bucket.details.set(fKey, {
bot,
items,
itemsCursor,
statuses,
suggestions,
requests,
upcoming,
sessions: botSessions,
etag: typeof res?.etag === "string" ? res.etag : null,
etagKey,
at: Date.now(),
});
saveBotsSeed(bucket);
}
lastDetailSnapSig = detailSnapSig();
loaded = true;
} else {
const [botsRes, itemsRes, allItemsRes, statusRes, sugRes, accRes, upRes, sessRes, grpRes] = await Promise.all([
ctx.rpc({ action: "bots.list", limit: 100 }),
ctx.rpc(withWaitingCap(ctx, null, {
action: "bots.items",
bot_id: botId,
include_closed: includeClosed,
include_snoozed: includeSnoozed,
limit: 25,
})),
fetchBotItemsWithStatus(
ctx,
null,
{ action: "bots.items", include_closed: false, status: "needs_you", limit: 100 },
detailNoStatusHosts,
).catch(() => null),
ctx.rpc({ action: "bots.connectors.status", bot_id: botId }),
ctx.rpc({ action: "bots.suggestions.list", bot_id: botId, include_dismissed: false }),
ctx.rpc({ action: "bots.access.list", bot_id: botId, limit: 50 }),
rpcHost(ctx, null, { action: "bots.upcoming", bot_id: botId }).catch(() => null),
rpcHost(ctx, null, { action: "bots.sessions.list" }).catch(() => ({ sessions: [] })),
rpcHost(ctx, null, { action: "bots.groups.list", limit: 50 }).catch(() => ({ groups: [] })),
]);
if (ctx.signal.aborted || seq !== loadSeq) return;
allBots = botsRes?.bots || [];
bot = allBots.find((b) => b.id === botId) || null;
if (!bot) {
const slugMatch = allBots.find((b) => b.slug === botId);
if (slugMatch && slugMatch.id && slugMatch.id !== botId) {
const slugRoute = hid
? `/host/${encodeURIComponent(hid)}/bots/${encodeURIComponent(slugMatch.id)}`
: `/bots/${encodeURIComponent(slugMatch.id)}`;
ctx.go(slugRoute, true);
return;
}
}
if (h1 && bot?.name) h1.textContent = bot.name;
items = itemsRes?.items || [];
itemsCursor = itemsRes?.next_cursor || null;
allItems = Array.isArray(allItemsRes?.items) ? allItemsRes.items : items;
statuses = statusRes?.statuses || [];
suggestions = sugRes?.suggestions || [];
requests = accRes?.requests || [];
upcoming = upRes && typeof upRes === "object" ? upRes : null;
allBotSessions = sessRes?.sessions || [];
botSessions = allBotSessions.filter((s) => s.bot_id === botId);
allGroups = grpRes?.groups || [];
activeSessionId = pickDefaultBotSession(botSessions, activeSessionId || bucket.activeSessions.get(botId));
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
if (!itemsCursor || !ready()) return;
const res = await ctx.rpc(withWaitingCap(ctx, null, {
action: "bots.items",
bot_id: botId,
include_closed: includeClosed,
include_snoozed: includeSnoozed,
limit: 25,
cursor: itemsCursor,
}));
if (ctx.signal.aborted) return;
const seen = new Set(items.map((x) => x.uid));
for (const item of res?.items || []) if (!seen.has(item.uid)) items.push(item);
itemsCursor = res?.next_cursor || null;
draw();
}
function attachPanelReturn(sheetSignal, returnTab, shouldReturn = () => true) {
if (!returnTab || !sheetSignal?.addEventListener) return;
sheetSignal.addEventListener(
"abort",
() => {
Promise.resolve().then(() => {
if (ctx.signal.aborted || panelOpen || !shouldReturn()) return;
const dlg = globalThis.document?.querySelector?.("dialog.sheet");
if (dlg?.open) return;
openBotPanelSheet(returnTab, { preserveScroll: true });
});
},
{ once: true },
);
}
function openCreateItemSheet() {
const returnTab = panelOpen ? panelTab : null;
ctx.sheet(t("New Item"), [], t("Track a task or decision for this bot."), (body, sheetSignal) => {
attachPanelReturn(sheetSignal, returnTab);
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
ctx.sheet(t("Agent"), [], t("Change this bot's provider, model, or effort."), (body, sheetSignal) => {
attachPanelReturn(sheetSignal, returnTab);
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
const curAgent = bot.agent_id === "antigravity" ? "agy" : bot.agent_id || "claude";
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
const effortSelect = el("select");
effortSelect.setAttribute("aria-label", t("Effort"));
const EFFORT_LABEL = BOT_EFFORT_LABEL;
const fillEfforts = (agentId, selected) => {
const canon = agentId === "antigravity" ? "agy" : agentId;
const levels =
canon === "claude"
? ["", "low", "medium", "high", "max"]
: canon === "agy"
? ["", "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra"]
: ["codex", "grok", "pi", "omp"].includes(canon)
? ["", "low", "medium", "high", "xhigh"]
: ["", "low", "medium", "high", "xhigh", "max"];
effortSelect.replaceChildren();
for (const lvl of levels) {
const opt = el("option", t(EFFORT_LABEL[lvl] || lvl));
opt.value = lvl;
effortSelect.append(opt);
}
effortSelect.value = levels.includes(selected) ? selected : "";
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
};
const cachedList = botModelCatalogs.get(canon);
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
if (listItems.length) botModelCatalogs.set(canon, listItems);
applyList(
listItems,
userTouchedModel ? modelSelect.value : selectedModel,
userTouchedModel ? effortSelect.value : selectedEffort,
);
})
.catch(() => {});
};
fillModels(curAgent, bot.model || "", bot.effort || "");
fillEfforts(curAgent, bot.effort || "");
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
if (parsed.effort) {
effortSelect.value = parsed.effort;
} else {
effortSelect.value = "";
}
}
});
effortSelect.addEventListener("change", () => {
userTouchedModel = true;
const activeAgent = agentSelect.value || "claude";
if (activeAgent === "agy" || activeAgent === "antigravity") {
const nextEff = effortSelect.value || "";
const curVal = modelSelect.value || "";
if (curVal && nextEff && currentModelItems.length) {
const baseFamily = stripAgyEffortSuffix(curVal).family;
const matched = resolveBotModelChoiceId("agy", baseFamily, nextEff, currentModelItems);
if (matched && currentModelItems.some((m) => m?.id === matched)) {
modelSelect.value = matched;
}
}
}
});
const save = guardedAction(
async () => {
const nextAgent = agentSelect.value || "claude";
const nextModel = modelSelect.value || "";
const nextEffort = effortSelect.value || "";
const agentChanged = nextAgent !== curAgent;
const res = await ctx.rpc({
action: "bots.update",
bot_id: botId,
agent_id: nextAgent,
...(nextModel ? { model: nextModel } : { clear_model: true }),
...(nextEffort ? { effort: nextEffort } : { clear_effort: true }),
});
if (res?.bot) bot = res.bot;
if (!sheetSignal?.aborted) ctx.closeSheet?.();
if (agentChanged && !bot?.paused) {
const refusal = await ensureBotHomeChat(ctx, t, botId);
ctx.toast?.(refusal || t("Saved"), refusal ? 3000 : undefined);
} else {
ctx.toast?.(t("Saved"));
}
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
el("label", t("Agent"), "sheet-field-label"),
agentSelect,
el("label", t("Model"), "sheet-field-label"),
modelSelect,
el("label", t("Effort"), "sheet-field-label"),
effortSelect,
saveBtn,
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
const repos = (ctx.state.snapshot?.repositories || []).filter((r) => r && !r.removed && r.path);
const curWs = String(bot.workspace || "").trim();
const norm = (p) => String(p || "").trim().replace(/[\\/]+$/, "");
ctx.sheet(
t("Linked project"),
[],
t("Optional. Without one, the bot runs in its own folder."),
(body, sheetSignal) => {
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
const needs = isCurrent
? currentNeedsCount()
: allItems.filter(
(i) => i.owner_bot_id === b.id && i.status === "needs_you" && !isActivelySnoozed(i, now),
).length;
const bSessions = allBotSessions.filter((s) => s.bot_id === b.id);
const bLive = bSessions.filter((s) => s.live);
const working = bLive.some((s) => s.working);
const hasErr =
!b.paused &&
(bSessions.some((s) => Boolean(s.last_error)) ||
(isCurrent && statuses.some((st) => st.enabled && st.state === "error")));
const row = button(
"",
() => {
ctx.closeSheet?.();
if (!isCurrent) openBotDetail(ctx, b.id, b._hostId, "chat");
},
"sheet-action device-sheet-row bot-switcher-row",
);
row.dataset.switchBotId = b.id;
row.setAttribute("aria-label", b.name);
const av = renderAvatar(el, b, avatars.get(b.id));
av.classList.add("bot-avatar-sm");
const copy = el("span", undefined, "device-sheet-copy");
copy.append(el("strong", b.name));
const subStatus = b.paused
? "Paused"
: hasErr
? "Error"
: working
? "Working"
: bLive.length > 0
? "Active"
: "Inactive";
const sub = [
refusalAgentLabel(b.agent_id, t),
t(subStatus),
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
if (ctx.state?.ui) ctx.state.ui.activeBotGroup = { id: g.id, hostId: g._hostId ?? null };
ctx.go("/bots");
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
openCreateBotSheet(ctx, t, () => load(true), [resolveHostConn(ctx, null)].filter(Boolean));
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
const idx = live.findIndex((s) => Number(s.session_id) === Number(sess.session_id));
const sid = Number(sess.session_id);
const lbl = sessionTabLabel(sess, idx >= 0 ? idx : 0, live);
const actions = [
{
label: t("Open in terminal"),
action: () => openBotTerminalSession(ctx, t, sid, null),
},
];
if (live.length > 1) {
actions.push({
label: t("Switch chat"),
action: () => openSessionsListSheet(),
});
}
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
ctx.sheet(lbl, actions, t(sess.working ? "Working" : "Active"));
}
function openSessionsListSheet() {
const live = liveBotSessions();
ctx.sheet(t("Chats ({0})", live.length), [], "", (body, sheetSignal) => {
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
el("small", t(s.working ? "Working" : "Active"), "muted"),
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
});
}
body.append(grp);
const actionsGrp = el("div", undefined, "sheet-group");
const newChatRow = button(
t("New Chat"),
() => {
ctx.closeSheet?.();
return startOrOpenBotChat();
},
"sheet-action provider",
"plus",
);
newChatRow.disabled = !ready() || !!bot?.paused || chatStarting;
actionsGrp.append(newChatRow);
if (Number.isSafeInteger(Number(activeSessionId)) && Number(activeSessionId) > 0) {
actionsGrp.append(
button(
t("Open in terminal"),
() => {
ctx.closeSheet?.();
return openBotTerminalSession(ctx, t, activeSessionId, null);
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
const activeSess = currentLiveSession(live);
const curSid = Number(activeSessionId);
const hasActiveSid = Number.isSafeInteger(curSid) && curSid > 0;
const activeExited = hasActiveSid && isBotSessionExited(curSid);
const workingTarget =
(activeSess?.working ? activeSess : null) || live.find((s) => s.working) || null;
const actions = [];
if (bot && !bot.paused) {
actions.push({
label: t("New Chat"),
action: () => startOrOpenBotChat(undefined, { forceNew: true }),
});
}
if (activeExited && !bot?.paused) {
actions.push({
label: t("Resume chat"),
action: () => startOrOpenBotChat(undefined, { sessionId: curSid }),
});
}
if (hasActiveSid) {
actions.push({
label: t("Open in terminal"),
action: () => openBotTerminalSession(ctx, t, curSid, null),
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
function renderBotPanel() {
if (!panelOpen) return;
const needsCount = currentNeedsCount();
const autoErrCount = currentAutoErrCount();
const badgeMap = { work: needsCount, automations: autoErrCount, settings: 0 };
for (const [id, refs] of panelTabButtons) {
const isActive = panelTab === id;
refs.btn.className = `bot-seg-tab${isActive ? " active" : ""}`;
refs.btn.setAttribute("aria-selected", String(isActive));
const count = badgeMap[id] || 0;
refs.badge.hidden = !(count > 0);
if (count > 0) refs.badge.textContent = count > 99 ? "99+" : String(count);
}
const titleEl = panelWrap.parentElement?.querySelector?.("#sheet-title");
if (titleEl && bot?.name && titleEl.textContent !== bot.name) {
titleEl.textContent = bot.name;
}
const paneNodes =
panelTab === "work"
? renderWorkNodes()
: panelTab === "automations"
? renderAutomationsNodes()
: renderSettingsNodes();
sync(panelBody, paneNodes);
}
function openBotPanelSheet(initialTab = "work", opts = {}) {
panelTab = ["work", "automations", "settings"].includes(initialTab) ? initialTab : "work";
panelOpen = true;
if (panelTab === "settings" && !soulLoaded && !soulLoading) loadDocs().catch(() => {});
const savedTop = opts.preserveScroll ? panelBody.scrollTop : 0;
ctx.sheet(bot?.name || botId, [], "", (body, sheetSignal) => {
body.append(panelWrap);
renderBotPanel();
panelBody.scrollTop = savedTop;
panelBody.scrollLeft = 0;
sheetSignal?.addEventListener?.(
"abort",
() => {
panelOpen = false;
panelBtn.classList.toggle("active", false);
},
{ once: true },
);
}, { closeLabel: t("Close") });
panelBtn.classList.toggle("active", true);
}
let lookAroundBusy = false;
const busyAutomations = new Set();
let pauseBusy = false;
function renderWorkNodes() {
const nodes = [];
if (!ready()) nodes.push(el("p", t("Reconnect to manage bots."), "muted bots-offline-hint"));
if (failure) nodes.push(el("p", failure, "account-error"));
// Persistent Items section with collapsible summary cards
addItemBtn.disabled = !ready();
closedBtn.className = includeClosed ? "filter-chip active" : "filter-chip";
closedBtn.setAttribute("aria-pressed", String(includeClosed));
snoozeBtn.className = includeSnoozed ? "filter-chip active" : "filter-chip";
snoozeBtn.setAttribute("aria-pressed", String(includeSnoozed));
closedBtn.disabled = snoozeBtn.disabled = !ready() || loading;
renderItemsList(ctx, t, {
items,
bots: bot ? [bot] : [],
showBot: false,
ready,
onReload: () => load(true),
cardMap,
container: itemsWrap,
collapsible: true,
expandedIds: expandedItems,
onSubSheet: (sig, shouldReturn) => attachPanelReturn(sig, panelTab, shouldReturn),
onToggleExpand: (key) => {
if (expandedItems.has(key)) expandedItems.delete(key);
else expandedItems.add(key);
draw();
},
});
moreItemsBtn.disabled = !ready();
sync(itemSec, itemsCursor ? [itemHead, itemFilters, itemsWrap, moreItemsBtn] : [itemHead, itemFilters, itemsWrap]);
nodes.push(itemSec);
// Suggestions section with Look Around trigger
const lookBtn = button(
t("Look Around"),
async () => {
if (lookAroundBusy || !ready() || bot?.paused) return;
lookAroundBusy = true;
lookBtn.disabled = true;
try {
const res = await ctx.rpc({ action: "bots.look_around", bot_id: botId });
ctx.toast?.(t("{0} suggestions ready", (res?.suggestions || []).length));
await load(true);
} finally {
lookAroundBusy = false;
if (!ctx.signal.aborted) {
lookBtn.disabled = !ready() || !!bot?.paused;
if (panelOpen) renderBotPanel();
}
}
},
"secondary small",
);
lookBtn.disabled = !ready() || !!bot?.paused || lookAroundBusy;
const sugNode = renderSuggestionsSection(
ctx,
t,
suggestions,
bot ? [bot] : [],
ready,
() => load(true),
false,
false,
lookBtn,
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
if (!ready()) nodes.push(el("p", t("Reconnect to manage bots."), "muted bots-offline-hint"));
if (failure) nodes.push(el("p", failure, "account-error"));
// Proactive Look Around card
const laSec = el("section", undefined, "bots-section");
laSec.append(el("h2", t("Look Around"), "section-title"));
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
// Full Scheduled Automations list (failed + running + active + paused)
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
autoHead.append(el("h2", t("Automations"), "section-title"), el("small", String(merged.length), "muted"));
autoSec.append(autoHead);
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
const metaParts = [
cfg?.cron || null,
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
const runKey = `run:${sid}`;
const toggleKey = `toggle:${sid}`;
const runBtn = button(
t("Run now"),
async () => {
if (busyAutomations.has(runKey) || !ready() || running) return;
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
if (!ctx.signal.aborted) {
const stillRunning = Boolean(
(upcoming?.schedules || []).find((u) => u.id === sid)?.running,
);
runBtn.disabled = !ready() || stillRunning;
if (panelOpen) renderBotPanel();
}
}
},
"primary small",
);
runBtn.disabled = !ready() || running || busyAutomations.has(runKey);
actions.append(runBtn);
if (cfg) {
const toggleBtn = button(
t(enabled ? "Pause" : "Enable"),
async () => {
if (busyAutomations.has(toggleKey) || !ready()) return;
busyAutomations.add(toggleKey);
toggleBtn.disabled = true;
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
toggleBtn.disabled = !ready();
if (panelOpen) renderBotPanel();
}
}
},
"secondary small",
);
toggleBtn.disabled = !ready() || busyAutomations.has(toggleKey);
actions.append(toggleBtn);
}
row.append(main, actions);
group.append(row);
}
}
autoSec.append(group);
nodes.push(autoSec);
return nodes;
}
function renderSettingsNodes() {
const nodes = [];
if (!ready()) nodes.push(el("p", t("Reconnect to manage bots."), "muted bots-offline-hint"));
if (failure) nodes.push(el("p", failure, "account-error"));
if (bot) {
const cfgSec = el("section", undefined, "bots-section");
cfgSec.append(el("h2", t("Settings"), "section-title"));
const cfgGroup = el("div", undefined, "inset-group");
// Bot Status + Pause / Resume
const statusRow = el("div", undefined, "bots-row");
const statusMain = el("div", undefined, "bots-row-main");
statusMain.append(
el("strong", t("Bot status")),
el("small", t(bot.paused ? "Paused" : "Active"), "muted"),
);
const pauseBtn = button(
t(bot.paused ? "Resume" : "Pause"),
async () => {
if (pauseBusy || !ready()) return;
pauseBusy = true;
pauseBtn.disabled = true;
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
pauseBtn.disabled = !ready();
if (panelOpen) renderBotPanel();
}
}
},
bot.paused ? "primary small" : "secondary small",
);
pauseBtn.disabled = !ready() || pauseBusy;
statusRow.append(statusMain, pauseBtn);
cfgGroup.append(statusRow);
// Provider & Model (supports agy / Antigravity, claude, codex, etc.)
const agentRow = el("div", undefined, "bots-row");
const agentMain = el("div", undefined, "bots-row-main");
const canonAgent = bot.agent_id === "antigravity" ? "agy" : bot.agent_id || "";
const cachedModels = botModelCatalogs.get(canonAgent) || null;
const agentSummary = el(
"small",
formatBotProviderSummary(bot, cachedModels, t),
"muted",
);
if (canonAgent && bot.model && !cachedModels && !botModelCatalogPending.has(canonAgent) && ready()) {
botModelCatalogPending.add(canonAgent);
rpcHost(ctx, null, { action: "bots.models", agent_id: canonAgent })
.then((res) => {
const listItems = Array.isArray(res?.models) ? res.models : [];
if (listItems.length) {
botModelCatalogs.set(canonAgent, listItems);
if (!ctx.signal.aborted && bot && (bot.agent_id === "antigravity" ? "agy" : bot.agent_id) === canonAgent) {
agentSummary.textContent = formatBotProviderSummary(bot, listItems, t);
}
}
})
.catch(() => {})
.finally(() => botModelCatalogPending.delete(canonAgent));
}
agentMain.append(
el("strong", t("Provider & model")),
agentSummary,
);
const agentBtn = button(t("Agent"), openEditAgentSheet, "secondary small");
agentBtn.disabled = !ready();
agentRow.append(agentMain, agentBtn);
cfgGroup.append(agentRow);
// Linked Project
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
cfgGroup.append(projRow);
cfgSec.append(cfgGroup);
nodes.push(cfgSec);
}
// Connectors health summary (human-readable error category labels, M-15)
const connSec = el("section", undefined, "bots-section");
connSec.append(el("h2", t("Connectors"), "section-title"));
const connGroup = el("div", undefined, "inset-group");
if (!statuses.length) {
connGroup.append(el("p", t("No connectors configured."), "empty"));
} else {
for (const st of statuses) {
const row = el("div", undefined, "bots-row");
const main = el("div", undefined, "bots-row-main");
main.append(
el("strong", formatSource(st.source, t)),
el(
"small",
[statusLabel(st.state, t), st.account_label, errorCategoryLabel(st.error_category, t)].filter(Boolean).join(" · "),
"muted",
),
);
row.append(main, ctx.dot(statusTone(st.state)));
connGroup.append(row);
}
}
connSec.append(connGroup);
nodes.push(connSec);
nodes.push(accessCtrl.update({ requests, bots: bot ? [bot] : [], ready, reload: () => load(true), multiHost: false }));
// Persistent Soul & Memory (keeps textarea identity, focus, cursor, and draft across draw, M-12)
const docsBtnLabel = t(soulLoaded ? "Reload" : "Load");
if (loadDocsBtn.textContent !== docsBtnLabel) loadDocsBtn.textContent = docsBtnLabel;
loadDocsBtn.setAttribute("aria-label", docsBtnLabel);
loadDocsBtn.disabled = !ready() || soulLoading;
if (soulLoaded) {
const delLabel = t(allowMemoryDelete ? "Deletions allowed" : "Protect facts");
if (delToggle.textContent !== delLabel) delToggle.textContent = delLabel;
delToggle.setAttribute("aria-label", delLabel);
delToggle.setAttribute("aria-pressed", String(allowMemoryDelete));
delToggle.className = allowMemoryDelete ? "filter-chip active" : "filter-chip";
soulArea.disabled = memArea.disabled = !ready();
saveSoul.disabled = !ready() || saveSoulAction.isBusy();
saveMem.disabled = !ready() || saveMemAction.isBusy();
sync(docSec, [docHead, docCard]);
} else {
sync(docSec, [docHead]);
}
nodes.push(docSec);
return nodes;
}
function draw() {
if (ctx.signal.aborted) return;
const live = liveBotSessions();
const needsCount = currentNeedsCount();
const working = live.some((s) => s.working);
// Header: avatar (20px) + bot name + 1-line sub meta + 2 icon buttons
const avatarNode = renderAvatar(el, bot || { id: botId, name: botId }, avatars.get(botId));
avatarNode.classList.add("bot-avatar-xs");
headerAvatarSlot.replaceChildren(avatarNode);
if (h1) h1.textContent = bot?.name || botId;
headerTitleBtn.setAttribute("aria-label", `${bot?.name || botId} · ${t("Switch bot")}`);
const curSid = Number(activeSessionId);
const hasCurSid = Number.isSafeInteger(curSid) && curSid > 0;
if (hasCurSid) ensureBotSessionEntry(curSid);
const curBotSess =
(hasCurSid && live.find((s) => Number(s.session_id) === curSid)) ||
(hasCurSid && botSessions.find((s) => Number(s.session_id) === curSid)) ||
null;
const curSnapSess = hasCurSid ? ctx.state.sessions?.get?.(curSid) || null : null;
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
? "Active"
: "Inactive";
headerMetaDot.className = `status-dot ${metaTone} bot-header-meta-dot`;
headerSub.textContent = !ready()
? t("Not connected")
: bot
? [refusalAgentLabel(bot.agent_id, t), t(statusWord)]
.filter(Boolean)
.join(" · ")
: loaded
? t("Bot not found")
: "";
panelBtn.disabled = loaded && !bot;
moreBtn.disabled = loaded && !bot;
panelBtnBadge.hidden = !(needsCount > 0);
if (needsCount > 0) panelBtnBadge.textContent = needsCount > 99 ? "99+" : String(needsCount);
panelBtn.setAttribute(
"aria-label",
needsCount > 0 ? t("Items, {0} need you", needsCount) : t("Items"),
);
panelBtn.classList.toggle("active", panelOpen);
// Build top chrome stack: Header -> conditional 1-line needs strip (0px if 0) -> single 44px tab bar (>=1 live session) -> chatStage
const screenNodes = [header];
if (needsCount > 0) {
needsMsg.textContent =
needsCount === 1 ? t("1 item needs you") : t("{0} items need you", needsCount);
screenNodes.push(needsStrip);
}
if (live.length > 0) {
const activeIdx = currentLiveSessionIndex(live);
const activeSess = live[activeIdx];
const activeLbl = sessionTabLabel(activeSess, activeIdx, live);
tabStatusDot.className = `status-dot ${activeSess.working ? "working" : "connected"}`;
tabTitleEl.textContent = activeLbl;
tabPressBtn.setAttribute(
"aria-label",
`${activeLbl}, ${t(activeSess.working ? "Working" : "Active")}`,
);
tabCountBox.textContent = String(live.length);
const otherAlert = live.some(
(s) => Number(s.session_id) !== Number(activeSess.session_id) && (s.working || s.needs_you || s.state === "Waiting"),
);
tabCountAlert.hidden = !otherAlert;
const countLbl = live.length === 1 ? t("1 chat") : t("{0} chats", live.length);
tabCountBtn.setAttribute(
"aria-label",
otherAlert ? `${countLbl}, ${t("another chat is active")}` : countLbl,
);
tabAddBtn.disabled = !ready() || !!bot?.paused || chatStarting;
screenNodes.push(sessionTabBar);
}
const noticeNodes = [];
if (!ready()) noticeNodes.push(el("p", t("Reconnect to manage bots."), "muted bots-offline-hint"));
if (failure) noticeNodes.push(el("p", failure, "account-error"));
if (chatRefusal && hasCurSid) noticeNodes.push(el("p", chatRefusal, "account-error"));
if (noticeNodes.length) {
sync(statusNotice, noticeNodes);
screenNodes.push(statusNotice);
}
screenNodes.push(chatStage);
sync(screen, screenNodes);
ensureChatMounted();
if (panelOpen) renderBotPanel();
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
if (["work", "automations", "settings"].includes(pendingTab)) {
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
draw();
},
cleanup() {
clearTimeout(detailSnapRefreshTimer);
detailSnapRefreshTimer = null;
panelOpen = false;
for (const entry of cardMap.values()) entry.cardVoice?.cleanup?.();
cardMap.clear();
unmountChat();
},
};
}
})();
