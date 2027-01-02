// Orca mobile conversation/tool disclosure reference: MIT, Copyright (c) 2026 Lovecast Inc.
(() => {
const M = (globalThis.KrillMobile ||= {});
M.screens ||= {};
const pushHandlers = new Set();
let composerVarOwner = null;
function fmtT(t, s, ...v) {
const b = typeof t === "function" ? t(s, ...v) : s;
return v.reduce((o, val, i) => o.replaceAll(`{${i}}`, String(val)), String(b ?? s));
}
function cleanRpcError(err, t) {
const tr = (s, ...v) => fmtT(t, s, ...v);
const refusal =
M.botRefusal?.read?.(err) ||
(err?.data?.refusal && typeof err.data.refusal.code === "string"
? err.data.refusal
: null);
if (refusal) {
if (M.botRefusal?.format) return M.botRefusal.format(refusal, tr);
const detail = typeof refusal.detail === "string" ? refusal.detail.trim() : "";
return detail ? tr(detail) : tr("Couldn’t start the chat");
}
const raw = String(err?.message || err || "").trim();
if (!raw)
return tr("Request failed. Check the desktop connection and try again.");
if (
/os error|Broken pipe|Connection refused|Connection reset|unexpected control reply|unexpected daemon reply|unexpected daemon response|invalid mobile authentication or frame|\bbad request\b|Session \d+:|Usage API|\.sock\b|sqlite|rusqlite|secrets\.enc|vault|dpapi|keychain/i.test(
raw,
)
) {
return tr("Request failed. Check the desktop connection and try again.");
}
const redacted = raw.replace(
/(?:\/(?:Users|home|var|tmp|Volumes)\/|[A-Za-z]:\\)[^\s'"`),;\]]+/gi,
"[path]",
);
return tr(redacted);
}
const EFFORT_SHORT = new Map([
["none", "None"],
["off", "Off"],
["minimal", "Min"],
["low", "Low"],
["medium", "Med"],
["high", "High"],
["xhigh", "XHigh"],
["max", "Max"],
["ultra", "Ultra"],
]);
const EFFORT_ORDER = new Map([
["none", 0],
["off", 0],
["minimal", 1],
["low", 2],
["medium", 3],
["high", 4],
["xhigh", 5],
["max", 6],
["ultra", 7],
]);
function sortEfforts(efforts) {
const list = Array.isArray(efforts) ? efforts : [],
ranked = list
.filter((e) => EFFORT_ORDER.has(String(e || "").toLowerCase()))
.sort(
(a, b) =>
EFFORT_ORDER.get(String(a).toLowerCase()) -
EFFORT_ORDER.get(String(b).toLowerCase()),
);
let next = 0;
return list.map((e) =>
EFFORT_ORDER.has(String(e || "").toLowerCase()) ? ranked[next++] : e,
);
}
const EFFORT_LABELS = new Map([
["none", "None"],
["off", "Off"],
["minimal", "Minimal"],
["low", "Low"],
["medium", "Medium"],
["high", "High"],
["xhigh", "Extra high"],
["max", "Max"],
["ultra", "Ultra"],
]);
const titleWord = (word) =>
word ? word.charAt(0).toUpperCase() + word.slice(1) : "";
const STRIP_MODEL_TAG =
/^(?:none|off|minimal|low|medium|high|xhigh|extra\s+high|max|ultra|recommended|default|\d+(?:\.\d+)?\s*[km](?:\s+context)?)$/i;
function stripTrailingModelTags(text) {
let out = text.replace(/\s*\[[^\]]*\]\s*$/g, "").trim();
while (true) {
const m = out.match(/^(.*)\s+\(([^()]+)\)$/);
if (!m || !STRIP_MODEL_TAG.test(m[2].trim())) break;
out = m[1].trim();
}
return out;
}
const fullModel = (text) => shortModel(text);
function shortModel(text) {
const raw = String(text || "").trim();
if (!raw) return "";
const clean = stripTrailingModelTags(raw).replace(/-\d{8}$/, ""),
[, family, major, minor] =
/^claude-(.+?)-(\d+)(?:-(\d+))?$/i.exec(clean) || [];
if (family)
return `${titleWord(family.toLowerCase())} ${major}${minor ? `.${minor}` : ""}`;
const orch = /^gemini-pro-orchestrator(?:-([a-z0-9]+))?$/i.exec(clean);
if (orch) return `Orchestrator (${titleWord((orch[1] || "carbon").toLowerCase())})`;
if (/^gemini-/i.test(clean))
return clean
.split("-")
.filter(Boolean)
.map((p) => (/^\d/.test(p) ? p : titleWord(p.toLowerCase())))
.join(" ");
if (/^gpt-oss-/i.test(clean))
return clean
.split("-")
.filter(Boolean)
.map((p) => p.toUpperCase())
.join("-")
.replace(/^GPT-OSS-/, "GPT-OSS ");
const stripped = clean.replace(/^claude[- ]/i, "");
if (/[A-Z]/.test(stripped)) return stripped;
if (stripped.includes(" "))
return stripped.split(/\s+/).map(titleWord).join(" ");
if (["default", "opus", "sonnet", "haiku", "fable"].includes(stripped))
return titleWord(stripped);
return stripped;
}
const IMG_RE = /\.(?:png|jpe?g|gif|webp|bmp|svg|avif|heic|heif|ico)(?:[?#].*)?$/i;
const isImgRef = (p) => M.isImagePath ? M.isImagePath(p) : IMG_RE.test(String(p || ""));
const decUri = (h) => { const [r, f] = String(h || "").replace(/^file:\/\/(?:localhost)?/i, "").split("#"); let d = r; try { d = decodeURIComponent(r); } catch {} return [d, f && /^L\d+(?:-L?\d+)?/i.test(f) ? `#${f}` : "", d.split(/[\\/]/).filter(Boolean).pop() || d]; };
const imgAria = (o, l) => `${o?.t ? o.t("View image") : "View image"}: ${l}`;
function makeImageTrigger(el, src, alt, o) {
const [d, , base] = decUri(src), l = String(alt || "").trim() || base, b = el("button", undefined, "chat-md-image-trigger"), g = svgIcon("image");
b.type = "button"; b.setAttribute("title", d); b.setAttribute("aria-label", imgAria(o, l));
if (g) b.append(g); b.append(el("span", l));
b.addEventListener("click", () => o?.onImageChip ? o.onImageChip(d, base) : M.openImageViewer ? M.openImageViewer({ path: d, name: base }) : o?.onFileChip?.(d, d));
return b;
}
function makeFileChip(el, rawHref, label, richOpts) {
const [decoded, lineBadge, base] = decUri(rawHref), isImg = isImgRef(decoded),
cleanLabel = label && !/^file:\/\//i.test(label) ? (lineBadge && !label.includes("#") ? `${label}${lineBadge}` : label) : `${base}${lineBadge}`,
chip = el("span", cleanLabel, isImg ? "chat-file-chip chat-file-chip-image" : "chat-file-chip");
chip.setAttribute("role", "button"); chip.setAttribute("title", `${decoded}${lineBadge}`);
if (isImg) { chip.setAttribute("aria-label", imgAria(richOpts, cleanLabel)); const g = svgIcon("image"); if (g) chip.insertBefore(g, chip.children?.[0] || null); }
chip.tabIndex = 0;
const act = () => isImg && richOpts?.onImageChip ? richOpts.onImageChip(decoded, base) : richOpts?.onFileChip ? richOpts.onFileChip(`${decoded}${lineBadge}`, decoded) : isImg && M.openImageViewer ? M.openImageViewer({ path: decoded, name: base }) : (() => { try { globalThis.navigator?.clipboard?.writeText?.(`${decoded}${lineBadge}`); } catch {} })();
chip.addEventListener("click", act);
chip.addEventListener("keydown", (e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); act(); } });
return chip;
}
const isLocalImgSrc = (s) => /^file:\/\//i.test(s = String(s || "").trim()) || Boolean(s) && !(/^[a-z][a-z0-9+.-]*:/i.test(s) && !/^[a-z]:[\\/]/i.test(s));
const MAX_INLINE_PARSE_CHARS = 4096,
MAX_INLINE_TOKENS = 512,
MAX_RICH_TEXT_CHARS = 65536,
MAX_TABLE_ROWS = 100,
MAX_NESTING_DEPTH = 8,
MAX_HIGHLIGHT_BLOCK_CHARS = 20000,
MAX_HIGHLIGHT_LINE_CHARS = 2048,
MAX_DIFF_LINE_CHARS = 4096,
STREAM_MAX_TAIL_CHARS = 4096;
function isInlineWs(code) {
return code <= 32 || code === 160 || code === 0xfeff || (code >= 0x2000 && code <= 0x200b) || code === 0x3000;
}
function isAsciiAlnum(code) {
return (code >= 48 && code <= 57) || (code >= 65 && code <= 90) || (code >= 97 && code <= 122);
}
function isAsciiWord(code) {
return code === 95 || isAsciiAlnum(code);
}
function isUrlStopChar(code) {
return (
isInlineWs(code) ||
code === 60 ||
code === 62 ||
code === 34 ||
code === 39 ||
code === 96 ||
(code >= 0x1100 && code <= 0x11ff) ||
(code >= 0x3130 && code <= 0x318f) ||
(code >= 0xac00 && code <= 0xd7af) ||
(code >= 0x3000 && code <= 0x303f) ||
(code >= 0xff00 && code <= 0xffef)
);
}
function httpSchemeLen(text, i, limit) {
if (i + 7 > limit) return 0;
const c0 = text.charCodeAt(i) | 32;
if (c0 !== 104) return 0;
if ((text.charCodeAt(i + 1) | 32) !== 116 || (text.charCodeAt(i + 2) | 32) !== 116 || (text.charCodeAt(i + 3) | 32) !== 112)
return 0;
const c4 = text.charCodeAt(i + 4);
if (c4 === 58 && text.charCodeAt(i + 5) === 47 && text.charCodeAt(i + 6) === 47) return 7;
if ((c4 | 32) === 115 && i + 8 <= limit && text.charCodeAt(i + 5) === 58 && text.charCodeAt(i + 6) === 47 && text.charCodeAt(i + 7) === 47)
return 8;
return 0;
}
function scanLinkUrl(text, start, limit) {
let p = start,
parenDepth = 0;
while (p < limit) {
const c = text.charCodeAt(p);
if (isInlineWs(c)) return -1;
if (c === 40) {
if (parenDepth !== 0) return -1;
parenDepth = 1;
p++;
} else if (c === 41) {
if (parenDepth === 1) {
parenDepth = 0;
p++;
} else {
return p > start ? p : -1;
}
} else {
p++;
}
}
return -1;
}
function trimBalancedUrl(rawUrl) {
let openP = 0, closeP = 0, openB = 0, closeB = 0, openC = 0, closeC = 0, openA = 0, closeA = 0;
for (let k = 0; k < rawUrl.length; k++) {
const c = rawUrl.charCodeAt(k);
if (c === 40) openP++;
else if (c === 41) closeP++;
else if (c === 91) openB++;
else if (c === 93) closeB++;
else if (c === 123) openC++;
else if (c === 125) closeC++;
else if (c === 60) openA++;
else if (c === 62) closeA++;
}
let cut = rawUrl.length;
while (cut > 8) {
const c = rawUrl.charCodeAt(cut - 1);
if (c === 46 || c === 44 || c === 59 || c === 58 || c === 33 || c === 63) {
cut--;
continue;
}
if (c === 41 && closeP > openP) { closeP--; cut--; continue; }
if (c === 93 && closeB > openB) { closeB--; cut--; continue; }
if (c === 125 && closeC > openC) { closeC--; cut--; continue; }
if (c === 62 && closeA > openA) { closeA--; cut--; continue; }
break;
}
return [rawUrl.slice(0, cut), rawUrl.slice(cut)];
}
function buildBacktickIndex(text, limit) {
const runs = new Map();
let p = 0;
while (p < limit) {
if (text.charCodeAt(p) !== 96) {
p++;
continue;
}
const start = p;
while (p < text.length && text.charCodeAt(p) === 96) p++;
const len = p - start;
let entry = runs.get(len);
if (!entry) {
entry = { pos: [], cur: 0 };
runs.set(len, entry);
}
entry.pos.push(start);
}
return runs;
}
function appendText(el, parent, str) {
if (!str) return;
const doc = globalThis.document;
if (typeof doc?.createTextNode === "function")
parent.append(doc.createTextNode(str));
else parent.append(el("span", str));
}
// Build inline formatting with text nodes/elements only; transcript HTML never becomes markup.
// Linear-time bounded scanner: guarantees O(n) on unclosed delimiters and pathological inputs.
function renderInline(el, parent, text, depth = 0, richOpts = null) {
if (!text) return;
if (depth >= MAX_NESTING_DEPTH) {
appendText(el, parent, text);
return;
}
const scanLimit = Math.min(text.length, MAX_INLINE_PARSE_CHARS);
const noClose = Object.create(null);
let backtickIndex = null,
noLinkBefore = 0,
end = 0,
i = 0,
lineEnd = -1,
tokens = 0;
const nextLineEnd = (pos) => {
const nl = text.indexOf("\n", pos);
return nl < 0 || nl > scanLimit ? scanLimit : nl;
};
while (i < scanLimit && tokens < MAX_INLINE_TOKENS) {
if (i >= lineEnd) lineEnd = nextLineEnd(i);
const c = text.charCodeAt(i);
if (c === 10) {
i++;
continue;
}
// Work numbers (#79) open their item. A PR or issue number stays plain text.
if (c === 35 && richOpts?.itemTag) {
const num = /^#(\d{1,6})(?!\w)/.exec(text.slice(i, i + 8))?.[1],
tag = num && !/(?:[\w/&]|PR ?|MR ?|issue ?|이슈 ?)$/i.test(text.slice(Math.max(0, i - 6), i)) && richOpts.itemTag(num);
if (tag) {
if (i > end) appendText(el, parent, text.slice(end, i));
parent.append(tag);
i += num.length + 1;
end = i;
tokens++;
} else i++;
continue;
}
// Backslash escapes: \ ` * _ ~ [ ]
if (c === 92 && i + 1 < scanLimit) {
const nc = text.charCodeAt(i + 1);
if (nc === 92 || nc === 96 || nc === 42 || nc === 95 || nc === 126 || nc === 91 || nc === 93) {
if (i > end) appendText(el, parent, text.slice(end, i));
appendText(el, parent, text[i + 1]);
i += 2;
end = i;
tokens++;
continue;
}
i++;
continue;
}
// Inline code spans: exact matching contiguous backtick runs (O(1) amortized via index)
if (c === 96) {
let runEnd = i + 1;
while (runEnd < text.length && text.charCodeAt(runEnd) === 96) runEnd++;
const runLen = runEnd - i;
if (runEnd < lineEnd) {
if (!backtickIndex) backtickIndex = buildBacktickIndex(text, scanLimit);
const entry = backtickIndex.get(runLen);
if (entry) {
while (entry.cur < entry.pos.length && entry.pos[entry.cur] < runEnd) entry.cur++;
if (entry.cur < entry.pos.length && entry.pos[entry.cur] < lineEnd) {
const closePos = entry.pos[entry.cur];
entry.cur++;
if (i > end) appendText(el, parent, text.slice(end, i));
parent.append(el("code", text.slice(runEnd, closePos), "chat-inline-code"));
i = closePos + runLen;
end = i;
tokens++;
continue;
}
}
}
i = runEnd;
continue;
}
// Emphasis / Strong / Strikethrough: ***, ___, **, __, ~~, *, _
if (c === 42 || c === 95 || c === 126) {
let runEnd = i + 1;
while (runEnd < text.length && text.charCodeAt(runEnd) === c) runEnd++;
const runLen = runEnd - i;
if (runLen > 3 || (c === 126 && runLen !== 2)) {
i = runEnd;
continue;
}
let matched = false;
const tryLengths = c === 126 ? [2] : runLen === 3 ? [3, 2] : [runLen];
for (const d of tryLengths) {
if (i + d >= lineEnd || isInlineWs(text.charCodeAt(i + d))) continue;
if (d === 1) {
if (c === 42 && i > 0 && isAsciiAlnum(text.charCodeAt(i - 1))) continue;
if (c === 95 && i > 0 && isAsciiWord(text.charCodeAt(i - 1))) continue;
}
const mark = text.slice(i, i + d);
if ((noClose[mark] || 0) >= lineEnd) continue;
let closePos = -1,
searchFrom = i + d + 1;
while (searchFrom + d <= lineEnd) {
const p = text.indexOf(mark, searchFrom);
if (p < 0 || p + d > lineEnd) break;
if (!isInlineWs(text.charCodeAt(p - 1))) {
if (d > 1) {
closePos = p;
break;
}
const afterOk =
p + 1 >= text.length ||
(c === 42 ? !isAsciiAlnum(text.charCodeAt(p + 1)) : !isAsciiWord(text.charCodeAt(p + 1)));
if (afterOk) {
closePos = p;
break;
}
}
searchFrom = p + 1;
}
if (closePos < 0) {
noClose[mark] = lineEnd;
continue;
}
if (i > end) appendText(el, parent, text.slice(end, i));
const body = text.slice(i + d, closePos);
if (d === 3) {
const strong = el("strong"), em = el("em");
renderInline(el, em, body, depth + 1, richOpts);
strong.append(em);
parent.append(strong);
} else {
const tag = c === 126 ? "del" : d === 2 ? "strong" : "em",
node = el(tag);
renderInline(el, node, body, depth + 1, richOpts);
parent.append(node);
}
i = closePos + d;
end = i;
tokens++;
matched = true;
break;
}
if (!matched) i = runEnd;
continue;
}
// Images ![alt](src) and Links [label](href)
if ((c === 33 && i + 1 < lineEnd && text.charCodeAt(i + 1) === 91) || c === 91) {
const isImg = c === 33,
openPos = isImg ? i + 1 : i;
if (openPos >= noLinkBefore) {
const closeBracket = text.indexOf("]", openPos + 1);
if (closeBracket < 0 || closeBracket >= lineEnd) {
noLinkBefore = lineEnd;
} else if (closeBracket + 1 >= lineEnd || text.charCodeAt(closeBracket + 1) !== 40) {
noLinkBefore = closeBracket + 1;
} else {
const urlEnd = scanLinkUrl(text, closeBracket + 2, lineEnd);
if (urlEnd < 0) {
noLinkBefore = closeBracket + 1;
} else if (isImg || closeBracket > openPos + 1) {
const label = text.slice(openPos + 1, closeBracket),
href = text.slice(closeBracket + 2, urlEnd);
if (i > end) appendText(el, parent, text.slice(end, i));
if (isImg) {
if (isLocalImgSrc(href)) {
parent.append(makeImageTrigger(el, href, label, richOpts));
} else if (/^https?:\/\//i.test(href)) {
const node = el("a", undefined, "chat-link");
node.setAttribute("href", href);
node.setAttribute("target", "_blank");
node.setAttribute("rel", "noopener noreferrer");
appendText(el, node, label || href);
parent.append(node);
} else {
appendText(el, parent, text.slice(i, urlEnd + 1));
}
} else if (/^(https?:\/\/|mailto:)/i.test(href)) {
const node = el("a", undefined, "chat-link");
node.setAttribute("href", href);
node.setAttribute("target", "_blank");
node.setAttribute("rel", "noopener noreferrer");
renderInline(el, node, label, depth + 1, richOpts);
parent.append(node);
} else if (/^file:\/\//i.test(href)) {
parent.append(makeFileChip(el, href, label, richOpts));
} else {
appendText(el, parent, text.slice(i, urlEnd + 1));
}
i = urlEnd + 1;
end = i;
tokens++;
continue;
}
}
}
i = isImg ? i + 2 : i + 1;
continue;
}
// Angle autolink <https://...>
if (c === 60) {
const sLen = httpSchemeLen(text, i + 1, lineEnd);
if (sLen > 0) {
let p = i + 1 + sLen;
while (p < lineEnd) {
const uc = text.charCodeAt(p);
if (isInlineWs(uc) || uc === 60 || uc === 62) break;
p++;
}
if (p < lineEnd && text.charCodeAt(p) === 62) {
const cleanHref = text.slice(i + 1, p);
if (i > end) appendText(el, parent, text.slice(end, i));
const node = el("a", cleanHref, "chat-link");
node.setAttribute("href", cleanHref);
node.setAttribute("target", "_blank");
node.setAttribute("rel", "noopener noreferrer");
parent.append(node);
i = p + 1;
end = i;
tokens++;
continue;
}
}
i++;
continue;
}
// Bare file:// URL
if ((c === 102 || c === 70) && i + 7 < lineEnd && text.slice(i, i + 7).toLowerCase() === "file://") {
let p = i + 7;
while (p < lineEnd) {
const uc = text.charCodeAt(p);
if (isInlineWs(uc) || uc === 60 || uc === 62 || uc === 41 || uc === 93) break;
p++;
}
if (p > i + 7) {
let cut = p;
while (cut - i > 7) {
const lc = text.charCodeAt(cut - 1);
if (lc === 46 || lc === 44 || lc === 59 || lc === 58 || lc === 33 || lc === 63) cut--;
else break;
}
if (i > end) appendText(el, parent, text.slice(end, i));
parent.append(makeFileChip(el, text.slice(i, cut), "", richOpts));
if (cut < p) appendText(el, parent, text.slice(cut, p));
i = p;
end = i;
tokens++;
continue;
}
}
// Bare http(s):// URL
if (c === 104 || c === 72) {
const sLen = httpSchemeLen(text, i, lineEnd);
if (sLen > 0) {
let p = i + sLen;
while (p < lineEnd && !isUrlStopChar(text.charCodeAt(p))) p++;
if (p > i + sLen) {
const [cleanHref, trailing] = trimBalancedUrl(text.slice(i, p));
if (i > end) appendText(el, parent, text.slice(end, i));
if (httpSchemeLen(cleanHref, 0, cleanHref.length) > 0) {
const node = el("a", cleanHref, "chat-link");
node.setAttribute("href", cleanHref);
node.setAttribute("target", "_blank");
node.setAttribute("rel", "noopener noreferrer");
parent.append(node);
if (trailing) appendText(el, parent, trailing);
} else {
appendText(el, parent, text.slice(i, p));
}
i = p;
end = i;
tokens++;
continue;
}
}
}
i++;
}
if (end < text.length) appendText(el, parent, text.slice(end));
}
const SVG_NS = "http://www.w3.org/2000/svg";
const CHAT_ICON_ALIAS = {
"square-terminal": "squareTerminal",
"list-checks": "listChecks",
moreHorizontal: "more",
};
const CHAT_ICON_PATHS = {
image: "M3 5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2ZM9 10a1.5 1.5 0 1 0 0-3 1.5 1.5 0 0 0 0 3ZM21 15l-5-5L5 21",
stop: "M8 6h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H8a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2z",
textWrap: "m16 16-3 3 3 3M3 12h14.5a1 1 0 0 1 0 7H13M3 19h6M3 5h18",
brain: "M12 18V5M15 13a4.17 4.17 0 0 1-3-4 4.17 4.17 0 0 1-3 4M17.598 6.5A3 3 0 1 0 12 5a3 3 0 1 0-5.598 1.5M17.997 5.125a4 4 0 0 1 2.526 5.77M18 18a4 4 0 0 0 2-7.464M19.967 17.483A4 4 0 1 1 12 18a4 4 0 1 1-7.967-.517M6 18a4 4 0 0 1-2-7.464M6.003 5.125a4 4 0 0 0-2.526 5.77",
eye: "M2.062 12.348a1 1 0 0 1 0-.696 10.75 10.75 0 0 1 19.876 0 1 1 0 0 1 0 .696 10.75 10.75 0 0 1-19.876 0M15 12a3 3 0 1 1-6 0 3 3 0 0 1 6 0",
search: "m21 21-4.3-4.3M19 11a8 8 0 1 1-16 0 8 8 0 0 1 16 0",
folder: "M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z",
"square-terminal": "m7 11 2-2-2-2m4 6h4M5 3h14a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2z",
pencil: "M21.174 6.812a1 1 0 0 0-3.986-3.987L3.842 16.174a2 2 0 0 0-.5.83l-1.321 4.352a.5.5 0 0 0 .623.622l4.353-1.32a2 2 0 0 0 .83-.497zM15 5l4 4",
globe: "M12 2a10 10 0 1 0 0 20 10 10 0 1 0 0-20ZM12 2a14.5 14.5 0 0 0 0 20 14.5 14.5 0 0 0 0-20ZM2 12h20",
plug: "M12 22v-5M15 8V2M17 8a1 1 0 0 1 1 1v4a4 4 0 0 1-4 4h-4a4 4 0 0 1-4-4V9a1 1 0 0 1 1-1zM9 8V2",
bot: "M12 8V4H8M4 8h16v12a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V8Zm5 5v2m6-2v2M2 14h2m16 0h2",
"list-checks": "M13 5h8M13 12h8M13 19h8m-18-2 2 2 4-4M3 7l2 2 4-4",
wrench: "M14.7 6.3a1 1 0 0 0 0 1.4l1.6 1.6a1 1 0 0 0 1.4 0l3.77-3.77a6 6 0 0 1-7.94 7.94l-6.91 6.91a2.12 2.12 0 0 1-3-3l6.91-6.91a6 6 0 0 1 7.94-7.94z",
chevronRight: "m9 18 6-6-6-6",
chevronLeft: "m15 18-6-6 6-6",
chevronsDownUp: ["m7 20 5-5 5 5", "m7 4 5 5 5-5"],
chevronsUpDown: ["m7 15 5 5 5-5", "m7 9 5-5 5 5"],
arrowDown: "M12 5v14m-7-7 7 7 7-7",
check: "M20 6 9 17l-5-5",
moreHorizontal: "M5 12h.01M12 12h.01M19 12h.01",
};
function svgIcon(name, iconFn) {
if (typeof iconFn === "function") return iconFn(CHAT_ICON_ALIAS[name] || name);
const doc = globalThis.document,
svg = doc?.createElementNS?.(SVG_NS, "svg");
if (!svg) return null;
svg.setAttribute("viewBox", "0 0 24 24");
svg.setAttribute("aria-hidden", "true");
if (name === "stop") {
svg.setAttribute("fill", "currentColor");
} else {
svg.setAttribute("fill", "none");
svg.setAttribute("stroke", "currentColor");
svg.setAttribute("stroke-width", "1.8");
svg.setAttribute("stroke-linecap", "round");
svg.setAttribute("stroke-linejoin", "round");
}
const raw = CHAT_ICON_PATHS[name] || CHAT_ICON_PATHS.wrench;
for (const d of Array.isArray(raw) ? raw : [raw]) {
const node = doc.createElementNS(SVG_NS, "path");
node.setAttribute("d", d);
svg.append(node);
}
return svg;
}
const CODE_COPY_FEEDBACK_MS = 1500,
USER_FOLD_MAX_LINES = 8,
USER_FOLD_MAX_LENGTH = 600;
function userMessageFolds(text) {
const raw = String(text || "");
return (
raw.length > USER_FOLD_MAX_LENGTH ||
raw.split(/\r?\n/).length > USER_FOLD_MAX_LINES
);
}
const CODE_LANG_LABELS = new Map([
["ts", "TypeScript"],
["typescript", "TypeScript"],
["tsx", "TSX"],
["js", "JavaScript"],
["javascript", "JavaScript"],
["mjs", "JavaScript"],
["cjs", "JavaScript"],
["jsx", "JSX"],
["py", "Python"],
["python", "Python"],
["rs", "Rust"],
["rust", "Rust"],
["sh", "Bash"],
["bash", "Bash"],
["shell", "Shell"],
["zsh", "Zsh"],
["yml", "YAML"],
["yaml", "YAML"],
["md", "Markdown"],
["markdown", "Markdown"],
["json", "JSON"],
["jsonc", "JSONC"],
["toml", "TOML"],
["sql", "SQL"],
["css", "CSS"],
["scss", "SCSS"],
["html", "HTML"],
["xml", "XML"],
["go", "Go"],
["golang", "Go"],
["rb", "Ruby"],
["ruby", "Ruby"],
["c", "C"],
["cpp", "C++"],
["c++", "C++"],
["cxx", "C++"],
["cs", "C#"],
["csharp", "C#"],
["java", "Java"],
["kt", "Kotlin"],
["kotlin", "Kotlin"],
["swift", "Swift"],
["php", "PHP"],
["diff", "Diff"],
["graphql", "GraphQL"],
["gql", "GraphQL"],
["mermaid", "Mermaid"],
["ps1", "PowerShell"],
["powershell", "PowerShell"],
["dockerfile", "Dockerfile"],
["docker", "Dockerfile"],
["txt", "Plain text"],
["text", "Plain text"],
["plaintext", "Plain text"],
]);
function fenceLang(info) {
const token = String(info || "")
.replace(/[\u0000-\u001f\u007f-\u009f]/g, "")
.trim()
.split(/\s+/)[0];
if (!token) return "Code";
return CODE_LANG_LABELS.get(token.toLowerCase()) || token;
}
function fenceLine(line, allowIndented = false) {
const match = allowIndented
? /^(\s*)(`{3,}|~{3,})(.*)$/.exec(line)
: /^( {0,3})(`{3,}|~{3,})(.*)$/.exec(line);
return match
? { indent: match[1].replace(/\t/g, "  ").length, char: match[2][0], length: match[2].length, info: match[3] }
: null;
}
function isInsideBufferedList(buffer) {
for (let i = buffer.length - 1; i >= 0; i--) {
const l = buffer[i];
if (!l.trim()) return false;
if (/^\s*(?:[-*+]|[0-9]+[.)])\s+/.test(l)) return true;
if (!/^\s+/.test(l)) return false;
}
return false;
}
function parseRichBlocks(text) {
const raw = String(text || "").replace(/\r\n?/g, "\n"),
lines = raw.split("\n"),
out = [];
let buffer = [],
opening = null,
blockIndex = 0;
for (const line of lines) {
const fence = fenceLine(line);
if (fence) {
if (opening) {
if (
fence.char === opening.char &&
fence.length >= opening.length &&
!fence.info.trim()
) {
out.push({
kind: "code",
lang: opening.lang,
code: buffer.join("\n"),
blockIndex: blockIndex++,
});
buffer = [];
opening = null;
continue;
}
} else if (
(fence.char !== "`" || !fence.info.includes("`")) &&
!(fence.indent > 0 && isInsideBufferedList(buffer))
) {
if (buffer.length) {
out.push({ kind: "prose", text: buffer.join("\n") });
buffer = [];
}
opening = {
char: fence.char,
length: fence.length,
lang: fenceLang(fence.info),
};
continue;
}
}
buffer.push(line);
}
if (opening) {
out.push({
kind: "code",
lang: opening.lang,
code: buffer.join("\n"),
blockIndex: blockIndex++,
});
} else if (buffer.length) {
out.push({ kind: "prose", text: buffer.join("\n") });
}
return out;
}
async function writeClipboardText(el, t, text) {
// 클립보드 권한이 거부되면(일부 웹뷰) 선택 복사로 한 번 더 시도한다.
let copied = false;
if (globalThis.isSecureContext && globalThis.navigator?.clipboard)
copied = await globalThis.navigator.clipboard.writeText(text).then(
() => true,
() => false,
);
if (!copied) {
const doc = globalThis.document,
area = el("textarea");
area.value = text;
area.setAttribute("readonly", "");
area.className = "copy-buffer";
doc?.body?.append(area);
area.select?.();
const ok = !!doc?.execCommand?.("copy");
area.remove?.();
if (!ok) throw Error(t("Copy is not available in this browser"));
}
}
const HIGHLIGHT_KEYWORDS = new Set([
"as","async","await","break","case","catch","class","const","continue","crate",
"def","default","defer","delete","do","elif","else","enum","except","export",
"extends","false","finally","fn","for","from","func","function","go","guard",
"if","impl","import","in","interface","is","lambda","let","loop","match","mod",
"mut","new","nil","none","not","null","or","package","pass","priv","pub","raise",
"ref","return","self","Self","select","static","struct","super","switch","throw",
"trait","true","try","type","typeof","undefined","unsafe","use","var","void",
"where","while","with","yield","SELECT","FROM","WHERE","INSERT","INTO","UPDATE",
"DELETE","CREATE","TABLE","DROP","ALTER","JOIN","ON","AND","OR","NOT","NULL",
]);
const HIGHLIGHT_TYPES = new Set([
"bool","boolean","byte","char","f32","f64","float","i8","i16","i32","i64",
"i128","int","isize","number","object","str","string","u8","u16","u32","u64",
"u128","usize","void","Result","Option","Vec","String","Map","Set","Promise",
]);
const HL_HASH_LANG = /^(python|bash|shell|zsh|yaml|toml|ruby|dockerfile)$/i;
const HL_HASH_RE = /(\/\*[\s\S]*?\*\/|\/\/[^\n]*|#[^\n]*)|("(?:\\[\s\S]|[^"\\])*"|'(?:\\[\s\S]|[^'\\])*'|`(?:\\[\s\S]|[^`\\])*`)|(@[A-Za-z_]\w*)|(\b(?:0[xXbBoO][\da-fA-F_]+|\d+(?:\.\d+)?(?:[eE][+-]?\d+)?[a-zA-Z_]*)\b)|(\b[A-Za-z_$][\w$]*\b)|([+\-*/%=!<>&|^~?:]+)/g;
const HL_SQL_RE = /(\/\*[\s\S]*?\*\/|--[^\n]*)|("(?:\\[\s\S]|[^"\\])*"|'(?:\\[\s\S]|[^'\\])*')|(\b\d+(?:\.\d+)?\b)|(\b[A-Za-z_]\w*\b)|([+\-*/%=<>!|]+)/g;
const HL_DEF_RE = /(\/\*[\s\S]*?\*\/|\/\/[^\n]*|<!--[\s\S]*?-->)|("(?:\\[\s\S]|[^"\\])*"|'(?:\\[\s\S]|[^'\\])*'|`(?:\\[\s\S]|[^`\\])*`)|(@[A-Za-z_]\w*|#\[[^\]]*\])|(\b(?:0[xXbBoO][\da-fA-F_]+|\d+(?:\.\d+)?(?:[eE][+-]?\d+)?[a-zA-Z_]*)\b)|(\b[A-Za-z_$][\w$]*\b)|([+\-*/%=!<>&|^~?:]+)/g;
const HL_COLON_RE = /\s*:/y;
function hasLongLine(str, maxLen) {
let pos = 0;
while (pos < str.length) {
const nl = str.indexOf("\n", pos),
end = nl < 0 ? str.length : nl;
if (end - pos > maxLen) return true;
if (nl < 0) break;
pos = nl + 1;
}
return false;
}
function highlightSegment(el, codeEl, raw, pattern, sqlComment, lang) {
let last = 0;
for (const m of raw.matchAll(pattern)) {
if (m.index > last) appendText(el, codeEl, raw.slice(last, m.index));
const [full] = m;
let cls;
if (m[1]) cls = "tok-com";
else if (m[2]) cls = "tok-str";
else if (sqlComment ? false : m[3]) cls = "tok-meta";
else if (sqlComment ? m[3] : m[4]) cls = "tok-num";
else if (sqlComment ? m[4] : m[5]) {
const nextPos = m.index + full.length,
nextChar = raw[nextPos];
if (HIGHLIGHT_KEYWORDS.has(full)) cls = "tok-kw";
else if (HIGHLIGHT_TYPES.has(full) || (/^[A-Z]/.test(full) && /[a-z]/.test(full))) cls = "tok-ty";
else if (nextChar === "(") cls = "tok-fn";
else if (lang === "json") {
HL_COLON_RE.lastIndex = nextPos;
if (HL_COLON_RE.test(raw)) cls = "tok-var";
}
} else cls = "tok-op";
if (cls) codeEl.append(el("span", full, cls));
else appendText(el, codeEl, full);
last = m.index + full.length;
}
if (last < raw.length) appendText(el, codeEl, raw.slice(last));
}
function highlightCode(el, codeEl, code, langLabel) {
const raw = String(code ?? "");
if (!raw) return;
if (raw.length > MAX_HIGHLIGHT_BLOCK_CHARS) {
codeEl.textContent = raw;
return;
}
const lang = String(langLabel || "").toLowerCase();
if (lang === "diff") {
const lines = raw.split("\n");
lines.forEach((line, idx) => {
const suffix = idx < lines.length - 1 ? "\n" : "",
truncated = line.length > MAX_DIFF_LINE_CHARS,
display = truncated
? `${line.slice(0, MAX_DIFF_LINE_CHARS)} … (+${line.length - MAX_DIFF_LINE_CHARS} chars truncated)`
: line,
cls = (line.startsWith("+") && !line.startsWith("+++")
? "diff-line diff-added"
: line.startsWith("-") && !line.startsWith("---")
? "diff-line diff-deleted"
: line.startsWith("@@")
? "diff-line diff-hunk"
: "diff-line") + (truncated ? " diff-line-truncated" : ""),
span = el("span", display + suffix, cls);
if (truncated && span.dataset) span.dataset.truncated = "true";
codeEl.append(span);
});
return;
}
const hashComment = HL_HASH_LANG.test(lang),
sqlComment = lang === "sql",
pattern = hashComment ? HL_HASH_RE : sqlComment ? HL_SQL_RE : HL_DEF_RE;
if (!hasLongLine(raw, MAX_HIGHLIGHT_LINE_CHARS)) {
highlightSegment(el, codeEl, raw, pattern, sqlComment, lang);
return;
}
const lines = raw.split("\n");
for (let idx = 0; idx < lines.length; idx++) {
const line = lines[idx],
suffix = idx < lines.length - 1 ? "\n" : "";
if (line.length > MAX_HIGHLIGHT_LINE_CHARS) {
appendText(el, codeEl, line + suffix);
} else {
highlightSegment(el, codeEl, line, pattern, sqlComment, lang);
if (suffix) appendText(el, codeEl, suffix);
}
}
}
const KNOWN_CHAT_KINDS = new Set([
"user",
"assistant",
"reasoning",
"tool_call",
"tool_result",
"question",
"permission",
"bot_decision_answer",
]);
function renderRichText(el, text, richOpts, mdDepth = 0) {
const translate = richOpts?.t || ((s) => s),
wrap = el("div", undefined, "chat-md"),
rawInput = String(text ?? "");
let parseInput = rawInput,
plainTail = "";
if (mdDepth === 0 && rawInput.length > MAX_RICH_TEXT_CHARS) {
let cut = MAX_RICH_TEXT_CHARS;
const paraBreak = rawInput.lastIndexOf("\n\n", MAX_RICH_TEXT_CHARS);
if (paraBreak > MAX_RICH_TEXT_CHARS - 2048) cut = paraBreak + 2;
else {
const lineBreak = rawInput.lastIndexOf("\n", MAX_RICH_TEXT_CHARS);
if (lineBreak > MAX_RICH_TEXT_CHARS - 2048) cut = lineBreak + 1;
}
parseInput = rawInput.slice(0, cut);
plainTail = rawInput.slice(cut);
}
const blocks = parseRichBlocks(parseInput);
let nextBlockIndex = blocks.reduce((m, b) => Math.max(m, typeof b.blockIndex === "number" ? b.blockIndex + 1 : 0), 0);
const rich = (tag, value, cls) => {
const node = el(tag, undefined, cls);
renderInline(el, node, value, 0, richOpts);
return node;
};
const buildCodeBlock = (block) => {
const codeWrap = el("div", undefined, "chat-code-wrap"),
head = el("div", undefined, "chat-code-head"),
langEl = el(
"span",
block.lang === "Code" || block.lang === "Plain text"
? translate(block.lang)
: block.lang,
"chat-code-lang",
),
actions = el("div", undefined, "chat-code-actions"),
pre = el("pre", undefined, "chat-code"),
codeEl = el("code");
if (richOpts?.streaming) codeEl.textContent = String(block.code ?? "");
else highlightCode(el, codeEl, block.code, block.lang);
pre.append(codeEl);
if (richOpts?.renderCodeWrap) {
const wrapBtn = richOpts.renderCodeWrap(block, pre);
if (wrapBtn) actions.append(wrapBtn);
}
if (richOpts?.renderCodeCopy) {
const copyBtn = richOpts.renderCodeCopy(block);
if (copyBtn) actions.append(copyBtn);
}
head.append(langEl, actions);
codeWrap.append(head, pre);
return codeWrap;
};
const cells = (line) => {
const trimmed = line.trim().replace(/^\|/, "").replace(/(?<!\\)\|$/, "");
const out = [];
let cur = "", inCode = false;
for (let i = 0; i < trimmed.length; i++) {
const ch = trimmed[i];
if (ch === "\\" && !inCode && trimmed[i + 1] === "|") { cur += "|"; i++; continue; }
if (ch === "`") { inCode = !inCode; cur += ch; continue; }
if (ch === "|" && !inCode) { out.push(cur.trim()); cur = ""; continue; }
cur += ch;
}
out.push(cur.trim());
return out;
};
const hasUnescapedPipe = (line) => {
let inCode = false;
for (let i = 0; i < line.length; i++) {
const ch = line[i];
if (ch === "\\" && !inCode) { i++; continue; }
if (ch === "`") { inCode = !inCode; continue; }
if (ch === "|" && !inCode) return true;
}
return false;
};
const tableLine = (line) => Boolean(line && line.trim() && hasUnescapedPipe(line)),
separator = (line) => {
if (!tableLine(line)) return false;
const cs = cells(line);
return cs.length > 0 && cs.every((s) => /^:?-{1,}:?$/.test(s)) && (cs.length > 1 || /^\s*\|.*\|\s*$/.test(line));
},
hrLine = (line) =>
/^(?: {0,3}(?:-[ \t]*){3,}| {0,3}(?:\*[ \t]*){3,}| {0,3}(?:_[ \t]*){3,})$/.test(
line,
);
for (const block of blocks) {
if (block.kind === "code") {
wrap.append(buildCodeBlock(block));
continue;
}
const lines = block.text.split("\n"),
listStack = [];
let para = [];
const flushPara = () => {
if (!para.length) return;
if (richOpts?.preserveLineBreaks && para.length > 1) {
const p = el("p", undefined, "chat-p");
para.forEach((lineText, idx) => {
if (idx > 0) p.append(el("br"));
renderInline(el, p, lineText, 0, richOpts);
});
wrap.append(p);
} else {
wrap.append(rich("p", para.join(" "), "chat-p"));
}
para = [];
};
for (let n = 0; n < lines.length; n++) {
const line = lines[n].trimEnd(),
trimmed = line.trim();
if (!trimmed) {
flushPara();
listStack.length = 0;
continue;
}
if (tableLine(line) && n + 1 < lines.length && separator(lines[n + 1])) {
flushPara();
listStack.length = 0;
const table = el("table", undefined, "chat-table"),
thead = el("thead"),
tbody = el("tbody"),
scroll = el("div", undefined, "chat-table-wrap"),
headRow = el("tr"),
headCells = cells(line);
for (const value of headCells) headRow.append(rich("th", value));
thead.append(headRow);
n += 2;
let renderedRows = 0,
omittedRows = 0;
while (n < lines.length && tableLine(lines[n])) {
if (!separator(lines[n])) {
if (renderedRows < MAX_TABLE_ROWS) {
const row = el("tr");
for (const value of cells(lines[n])) row.append(rich("td", value));
tbody.append(row);
renderedRows++;
} else {
omittedRows++;
}
}
n++;
}
if (omittedRows > 0) {
const noticeRow = el("tr", undefined, "chat-table-truncated"),
noticeCell = el("td", `+${omittedRows} more rows`, "muted");
if (headCells.length > 1) noticeCell.setAttribute("colspan", String(headCells.length));
if (noticeRow.dataset) noticeRow.dataset.omittedRows = String(omittedRows);
noticeRow.append(noticeCell);
tbody.append(noticeRow);
}
n--;
table.append(thead);
if (tbody.children?.length) table.append(tbody);
scroll.append(table);
wrap.append(scroll);
continue;
}
if (hrLine(line)) {
flushPara();
listStack.length = 0;
wrap.append(el("hr", undefined, "chat-hr"));
continue;
}
const heading = trimmed.match(/^(#{1,6})\s+(.*)$/),
bullet = line.match(/^(\s*)(?:([-*+])|([0-9]+)[.)])\s+(.*)$/),
quoted = trimmed.match(/^>\s?(.*)$/);
if (heading) {
flushPara();
listStack.length = 0;
const level = Math.min(6, heading[1].length + 1);
wrap.append(rich("h" + level, heading[2], "chat-h"));
} else if (quoted) {
flushPara();
listStack.length = 0;
const quoteLines = [];
while (n < lines.length) {
const qm = lines[n].trim().match(/^>\s?(.*)$/);
if (!qm) break;
quoteLines.push(qm[1]);
n++;
}
n--;
const quote = el("blockquote", undefined, "chat-quote");
if (mdDepth + 1 < MAX_NESTING_DEPTH) {
const inner = renderRichText(el, quoteLines.join("\n"), richOpts, mdDepth + 1);
quote.append(...Array.from(inner.children || []));
} else {
for (const ql of quoteLines) quote.append(rich("p", ql, "chat-p"));
}
wrap.append(quote);
} else if (bullet) {
flushPara();
const indent = bullet[1].replace(/\t/g, "  ").length,
tag = bullet[3] ? "ol" : "ul";
while (listStack.length && listStack[listStack.length - 1].indent > indent)
listStack.pop();
if (
listStack.length &&
listStack[listStack.length - 1].indent === indent &&
listStack[listStack.length - 1].tag !== tag
)
listStack.pop();
let top = listStack[listStack.length - 1];
if (!top || (top.indent < indent && listStack.length < MAX_NESTING_DEPTH)) {
const listNode = el(tag, undefined, tag === "ol" ? "chat-ol" : "chat-ul");
listNode.dataset.listKind = tag;
if (bullet[3] && bullet[3] !== "1") listNode.setAttribute("start", bullet[3]);
(top?.lastLi || wrap).append(listNode);
top = { indent, tag, node: listNode, lastLi: null };
listStack.push(top);
}
const taskMatch =
tag === "ul" && /^\[([ xX])\]\s+(.*)$/.exec(bullet[4]);
let li;
if (taskMatch) {
const checked = taskMatch[1].toLowerCase() === "x",
box = el("span", checked ? "✓" : " ", "chat-task"),
copy = el("span");
box.dataset.checked = String(checked);
box.setAttribute("aria-hidden", "true");
li = el("li", undefined, "chat-li chat-task-li");
renderInline(el, copy, taskMatch[2], 0, richOpts);
li.append(box, copy);
} else {
li = rich("li", bullet[4], "chat-li");
}
top.node.append(li);
top.lastLi = li;
} else if (listStack.length && /^\s+/.test(line)) {
const top = listStack[listStack.length - 1],
targetLi = top?.lastLi;
const indFence = fenceLine(line, true);
if (targetLi && indFence && (indFence.char !== "`" || !indFence.info.includes("`"))) {
const codeLines = [];
n++;
while (n < lines.length) {
const closeF = fenceLine(lines[n], true);
if (closeF && closeF.char === indFence.char && closeF.length >= indFence.length && !closeF.info.trim()) break;
codeLines.push(lines[n].replace(new RegExp(`^ {0,${indFence.indent}}`), ""));
n++;
}
targetLi.append(
buildCodeBlock({
kind: "code",
lang: fenceLang(indFence.info),
code: codeLines.join("\n"),
blockIndex: nextBlockIndex++,
}),
);
} else if (targetLi) {
const target = targetLi.className?.includes("chat-task-li") ? targetLi.children?.[1] || targetLi : targetLi;
if (richOpts?.preserveLineBreaks) target.append(el("br"));
else target.append(el("span", " "));
renderInline(el, target, trimmed, 0, richOpts);
} else {
para.push(trimmed);
}
} else {
listStack.length = 0;
para.push(trimmed);
}
}
flushPara();
}
if (plainTail) {
const notice = el("p", `+${plainTail.length.toLocaleString()} chars (plain text)`, "chat-p muted chat-md-truncated"),
tailNode = el("p", plainTail, "chat-p chat-md-plain-tail");
if (notice.dataset) notice.dataset.truncated = "true";
wrap.append(notice, tailNode);
}
return wrap;
}
function streamSplitIndex(text) {
let fence = null,
splitAt = 0,
i = 0;
while (i < text.length) {
const nl = text.indexOf("\n", i),
end = nl < 0 ? text.length : nl,
line = text.slice(i, end).trimStart();
if (!fence) {
const m = line.match(/^(`{3,}|~{3,})/);
if (m) fence = m[1][0].repeat(m[1].length);
else if (!line && i > 0) splitAt = end + (nl >= 0 ? 1 : 0);
else if (nl >= 0 && end - i <= STREAM_MAX_TAIL_CHARS) {
if (nl + 1 - splitAt >= STREAM_MAX_TAIL_CHARS) splitAt = nl + 1;
} else {
if (i > splitAt && end - splitAt > STREAM_MAX_TAIL_CHARS) splitAt = i;
while (end - splitAt > STREAM_MAX_TAIL_CHARS) {
const cut = splitAt + STREAM_MAX_TAIL_CHARS;
let snap = cut;
for (let back = cut; back > Math.max(splitAt + 1, cut - 256); back--) {
const ch = text.charCodeAt(back - 1);
if (ch === 32 || ch === 9) {
snap = back;
break;
}
}
splitAt = snap;
}
}
} else if (line.startsWith(fence) && line.slice(fence.length).trim() === "") {
fence = null;
if (nl >= 0 && text[nl + 1] === "\n") splitAt = nl + 2;
}
if (nl < 0) break;
i = nl + 1;
}
return splitAt;
}
// Plain-language step names let non-developers skim what the agent did without opening tool payloads.
const TOOL_STEPS = {
read: ["Read 1 file", "Read {0} files"],
changed: ["Changed 1 file", "Changed {0} files"],
searched: ["Searched 1 time", "Searched {0} times"],
ran: ["Ran 1 command", "Ran {0} commands"],
other: ["Did 1 other step", "Did {0} other steps"],
};
function toolStep(name) {
const n = String(name || "");
return /^(read|view|notebookread|read_file)$/i.test(n)
? "read"
: /edit|write|patch/i.test(n)
? "changed"
: /grep|glob|search|find|^ls$/i.test(n)
? "searched"
: /bash|shell|exec|command/i.test(n)
? "ran"
: "other";
}
function formatToolStep(step, n, t) {
const pair = TOOL_STEPS[step];
if (!pair) return t(step, n);
return n === 1 ? t(pair[0]) : t(pair[1], n);
}
function firstNonEmptyLine(text) {
return (
String(text || "")
.split("\n")
.map((line) => line.trim())
.find(Boolean) || ""
);
}
function cleanToolTarget(text) {
const s = firstNonEmptyLine(text);
if (!s || !s.startsWith("{")) return s;
const pm = /"(?:Path|file_path|filePath|path|TargetFile|AbsolutePath|SearchPath)"\s*:\s*"([^"\\]+)"/.exec(s);
if (pm) return pm[1].split(/[\\/]/).filter(Boolean).pop() || pm[1];
const vm = /"(?:CommandLine|command|cmd|Query|query|Pattern|pattern|Url|url|description)"\s*:\s*"([^"\\]{1,80})"/.exec(s);
return vm ? vm[1] : "";
}
function toolDetail(item) {
return (
firstNonEmptyLine(item.title) ||
firstNonEmptyLine(item.file_path) ||
cleanToolTarget(item.text)
);
}
const TOOL_CATEGORY_ICONS = {
read: "eye",
search: "search",
listFiles: "folder",
unknown: "square-terminal",
fileChange: "pencil",
webSearch: "globe",
mcpToolCall: "plug",
subAgentActivity: "bot",
todoList: "list-checks",
other: "wrench",
};
function toolCategory(name) {
const n = String(name || "")
.trim()
.toLowerCase();
if (!n) return "other";
if (n.startsWith("mcp__")) return "mcpToolCall";
if (/^(read|view|notebookread|read_file)$/.test(n)) return "read";
if (
/^(bash|sh|shell|exec|local_shell|command|run_command)$/.test(n) ||
/command/.test(n)
)
return "unknown";
if (/edit|write|patch|diff/.test(n)) return "fileChange";
if (/webfetch|web_search|websearch/.test(n)) return "webSearch";
if (/^(grep|glob|search|find)$/.test(n) || /search/.test(n))
return /web/.test(n) ? "webSearch" : "search";
if (/^(ls|list|list_dir|list_files)$/.test(n)) return "listFiles";
if (/^(task|agent|subagent)$/.test(n)) return "subAgentActivity";
if (/^(todowrite|update_plan)$/.test(n)) return "todoList";
return "other";
}
function toolLineLabel(item) {
const cat = toolCategory(item.tool_name),
icon = TOOL_CATEGORY_ICONS[cat] || "wrench",
rawPath = String(item.file_path || "").trim(),
baseName = rawPath
? rawPath.split(/[\\/]/).filter(Boolean).pop() || rawPath
: "",
title = firstNonEmptyLine(item.title),
lineText = cleanToolTarget(item.text);
let verb = "",
target = "";
if (cat === "read") {
verb = "Read";
target = baseName || title || lineText;
} else if (cat === "fileChange") {
verb = "Edited";
target = baseName || title || lineText;
} else if (cat === "search") {
verb = "Searched";
target = title || rawPath || lineText;
} else if (cat === "listFiles") {
verb = "Listed";
target = title || rawPath || lineText;
} else if (cat === "unknown") {
verb = "Ran";
target = title || lineText;
} else if (cat === "webSearch") {
verb = /fetch/i.test(item.tool_name || "") ? "Fetched" : "Searched the web";
target = title || lineText;
} else if (cat === "subAgentActivity") {
verb = "Subagent";
target = title || lineText;
} else if (cat === "todoList") {
verb = "Updated the plan";
target = title || lineText;
} else if (cat === "mcpToolCall") {
verb = item.tool_name || "Used";
target = title || lineText;
} else {
verb = item.tool_name || "Used";
target = title || rawPath || lineText;
}
return { icon, verb, target };
}
const MAX_PREAMBLE_CHARS = 160;
const BOT_QUIET_MARKER = "[[KRILL_QUIET]]";
function stripQuietMarker(text) {
let rest = String(text ?? "").trimEnd();
if (!rest.endsWith(BOT_QUIET_MARKER)) return null;
while (rest.endsWith(BOT_QUIET_MARKER)) {
rest = rest.slice(0, -BOT_QUIET_MARKER.length).trimEnd();
}
return rest.trim() ? rest : "";
}
function stripChatSuggestions(raw) {
const lines = String(raw || "").split(/\r?\n/);
const kept = [];
let inBlock = false;
for (const line of lines) {
const trimmed = line.trim();
if (/^```suggestions\s*$/i.test(trimmed)) {
inBlock = true;
continue;
}
if (inBlock) {
if (/^```\s*$/.test(trimmed)) inBlock = false;
continue;
}
if (/^(?:<!--\s*suggestion\s*:\s*.+?\s*-->|\[suggestion\s*:\s*.+?\])$/i.test(trimmed)) continue;
kept.push(line);
}
return kept.join("\n").trimEnd();
}
// How a Home row belongs to a parallel work: parallel, steer, queue or result.
const workRow = (item) => /^krill:item:(\w+)$/.exec(item?.tool_name)?.[1];
function assistantDisplayText(item) {
// The card above a work's answer already names it.
const raw = String(item?.text ?? "").replace(workRow(item) === "result" ? /^\*\*#\d+ .*\*\*\s+/ : "", "");
if ((item?.kind || "assistant") !== "assistant") return raw;
const stripped = stripQuietMarker(raw);
const base = stripped === null ? raw : stripped;
return stripChatSuggestions(base);
}
const READ_ONLY_TOOLS = /^(?:read|view|read_file|notebookread|grep|glob|websearch|webfetch|web_search|web_fetch|search_files|find_by_name|list_dir|ls)$/i;
function isImeEnterEvent(e, endedAt = 0, composing = false) {
if (typeof M.isImeEnter === "function") return M.isImeEnter(e, endedAt, composing);
return Boolean(composing || e?.isComposing || e?.keyCode === 229 || (e?.key === "Enter" && endedAt > 0 && Date.now() - endedAt < 80));
}
function bindImeEnter(fieldEl, onEnter) {
let comp = false, endedAt = 0;
fieldEl.addEventListener("compositionstart", () => { comp = true; });
fieldEl.addEventListener("compositionend", () => { comp = false; endedAt = Date.now(); });
fieldEl.addEventListener("keydown", (ev) => {
if (ev.key !== "Enter") { endedAt = 0; return; }
if (isImeEnterEvent(ev, endedAt, comp)) return;
onEnter(ev);
});
}
function normEngineMode(v) {
const s = String(v || "").trim().toLowerCase();
return s === "structured" ? "structured" : s === "pty" ? "pty" : "";
}
function normLifecycle(v) {
const s = String(v || "").trim().toLowerCase().replace(/[^a-z]/g, "");
if (s === "atrest") return "at_rest";
if (s === "ptytakeover") return "pty_takeover";
if (s === "live") return "live";
if (s === "closed") return "closed";
return "";
}
function dividerKind(item) {
const tn = String(item?.tool_name || "");
if (tn === "krill:divider:context_clear") return "context_clear";
if (tn === "krill:divider:harness_switch") return "harness_switch";
if (tn === "krill:divider:context_rollover") return "context_rollover";
return "";
}
function isDividerItem(item) {
return Boolean(dividerKind(item));
}
function delegationEvent(item) {
const m = /^krill:delegation:(\w+)$/.exec(String(item?.tool_name || ""));
return m ? m[1] : "";
}
function isDelegationItem(item) {
return Boolean(delegationEvent(item));
}
function delegationStatusFromEvent(ev, isError) {
const s = String(ev || "").toLowerCase();
if (s === "needs_you") return "needs_you";
if (s === "completed") return "completed";
if (s === "failed") return "failed";
if (s === "canceled" || s === "cancelled") return "canceled";
return isError ? "failed" : "running";
}
function delegationStatusLabel(status) {
if (status === "needs_you") return "Needs you";
if (status === "completed") return "Completed";
if (status === "failed") return "Delegation failed";
if (status === "canceled") return "Canceled";
return "Delegation running";
}
function parseDelegationFallback(text) {
const raw = String(text || "").trim();
if (!raw.startsWith("Delegation ")) return { target: "", detail: raw };
const rest = raw.slice("Delegation ".length);
const closeIdx = rest.indexOf("): ");
if (closeIdx > 0) {
const head = rest.slice(0, closeIdx);
const openIdx = head.indexOf(" (");
if (openIdx >= 0) {
return { target: head.slice(openIdx + 2).trim(), detail: rest.slice(closeIdx + 3).trim() };
}
}
const colonIdx = rest.indexOf(": ");
if (colonIdx > 0) return { target: rest.slice(colonIdx + 2).trim(), detail: "" };
return { target: "", detail: "" };
}
function isUnsupportedStructuredAction(err) {
const msg = String(err?.message || err || "");
return /invalid mobile authentication or frame|unknown (?:variant|action)|unsupported|not (?:yet )?(?:implemented|supported)|invalid request/i.test(msg);
}
function isTakeoverBusyError(err) {
if (err?.data?.busy === true || err?.code === "busy") return true;
const msg = String(err?.message || err || "");
return /active[- ]?turn|turn\s+(?:is\s+)?(?:in progress|running|active|busy)|mid-?flight|busy|use force|force.*true/i.test(msg);
}
function isPureQuietAssistant(item) {
if (isDividerItem(item) || isDelegationItem(item)) return false;
return (
(item?.kind || "assistant") === "assistant" &&
stripQuietMarker(item?.text) === ""
);
}
function isWorkItemKind(kind) {
return (
kind === "tool_call" || kind === "tool_result" || kind === "reasoning"
);
}
function isTurnBoundaryKind(kind) {
return kind === "user" || kind === "question" || kind === "permission" || kind === "bot_decision_answer";
}
function isFoldablePreamble(text) {
const stripped = stripQuietMarker(text);
const trimmed = String(stripped === null ? (text || "") : stripped).trim();
if (
!trimmed ||
Array.from(trimmed).length > MAX_PREAMBLE_CHARS ||
trimmed.includes("\n") ||
trimmed.includes("\r") ||
trimmed.includes("```")
)
return false;
return !/^(?:#{1,6} |[-*>] |\d+\. )/.test(trimmed);
}
function isToolItemKind(kind) {
return kind === "tool_call" || kind === "tool_result";
}
function computeFoldableNotes(items) {
const foldable = new Array(items.length).fill(false);
let seenToolInTurn = false;
for (let idx = items.length - 1; idx >= 0; idx--) {
const kind = items[idx]?.kind || "assistant";
if (isTurnBoundaryKind(kind) || isDividerItem(items[idx]) || isDelegationItem(items[idx])) seenToolInTurn = false;
else if (isToolItemKind(kind)) seenToolInTurn = true;
else if (kind === "reasoning") {
} else if (kind === "assistant" && isPureQuietAssistant(items[idx])) {
} else if (
kind === "assistant" &&
seenToolInTurn &&
isFoldablePreamble(items[idx]?.text)
)
foldable[idx] = true;
else seenToolInTurn = false;
}
return foldable;
}
function workRunEnd(items, start, foldable) {
let tools = 0,
thoughts = 0,
idx = start;
while (idx < items.length) {
if (isWorkItemKind(items[idx]?.kind) || foldable?.[idx]) {
const kind = items[idx]?.kind;
if (kind === "reasoning") thoughts++;
else if (isWorkItemKind(kind)) tools++;
idx++;
continue;
}
if (isPureQuietAssistant(items[idx])) {
let probe = idx;
while (probe < items.length && isPureQuietAssistant(items[probe])) probe++;
if (
probe < items.length &&
(isWorkItemKind(items[probe]?.kind) || foldable?.[probe])
) {
idx = probe;
continue;
}
}
break;
}
return tools >= 1 || thoughts >= 2 ? idx : 0;
}
function parseItemAtMs(at) {
if (at === undefined || at === null || at === "") return null;
if (typeof at === "number")
return Number.isFinite(at) && at > 0 ? (at < 1e11 ? at * 1000 : at) : null;
const raw = String(at).trim();
if (!raw) return null;
const ms = /^\d+$/.test(raw)
? Number(raw) < 1e11
? Number(raw) * 1000
: Number(raw)
: Date.parse(raw);
return Number.isFinite(ms) && ms > 0 ? ms : null;
}
function formatElapsedSecs(secs, t) {
if (!Number.isFinite(secs) || secs < 1) return "";
const tr = (s, ...v) => fmtT(t, s, ...v);
const whole = Math.floor(secs);
if (whole < 60) return tr("{0}s", whole);
if (whole < 3600) {
return tr("{0}m {1}s", Math.floor(whole / 60), String(whole % 60).padStart(2, "0"));
}
const hrs = Math.floor(whole / 3600),
mins = Math.floor((whole % 3600) / 60);
return mins > 0 ? `${tr("{0}h", hrs)} ${tr("{0}m", mins)}` : tr("{0}h", hrs);
}
function setClass(node, cls, on) {
if (!node) return;
if (node.classList) {
if (on) node.classList.add(cls);
else node.classList.remove(cls);
return;
}
const parts = String(node.className || "")
.split(/\s+/)
.filter(Boolean);
const idx = parts.indexOf(cls);
if (on && idx < 0) parts.push(cls);
else if (!on && idx >= 0) parts.splice(idx, 1);
node.className = parts.join(" ");
}
const cacheLimit = 24,
cacheByteLimit = 24 * 1024 * 1024,
pageLimit = 2048,
itemByteLimit = 2 * 1024 * 1024,
MAX_PHOTOS = 4,
MAX_PROMPT_PHOTO_RAW_BYTES = 480 * 1024,
MAX_PROMPT_PHOTO_HARD_RAW_BYTES = 512 * 1024,
MAX_PROMPT_REQUEST_BYTES = 740000;
function estimatedPhotoBytes(prepared) {
const data = typeof prepared?.data === "string" ? prepared.data : "";
if (!data) return 0;
const pad = data.endsWith("==") ? 2 : data.endsWith("=") ? 1 : 0;
return Math.max(0, Math.floor((data.length * 3) / 4) - pad);
}
function isImageAttachmentFile(file) {
const type = String(file?.type || "").toLowerCase(),
name = String(file?.name || "");
return Boolean(
type.startsWith("image/") ||
((!type || type === "application/octet-stream") &&
(!name || /\.(?:jpe?g|png|gif|webp|heic|heif|avif|bmp)$/i.test(name))),
);
}
function isFileAttachment(att) {
return att?.kind === "file" || att?.prepared?.kind === "file";
}
const isEntryPinned = (e) =>
e.mounts > 0 ||
e.sending ||
e.stopping ||
e.modelPending ||
e.questionSending ||
e.questionDraft?.changed ||
e.questionDraft?.selected?.length ||
e.photo ||
(e.attachments?.length > 0) ||
(e.queuedPrompts?.length > 0) ||
e.live,
pinned = (state, id, e) => isEntryPinned(e) || !!state.drafts?.get(id);
function pruneCache(state) {
const cache = state.chatCache;
if (!cache) return;
let bytes = 0;
for (const e of cache.values()) bytes += e.retainedBytes || 0;
for (const [id, e] of cache) {
if (cache.size <= cacheLimit && bytes <= cacheByteLimit) break;
if (!pinned(state, id, e)) {
cache.delete(id);
bytes -= e.retainedBytes || 0;
}
}
}
function forgetSession(state, id) {
const e = state.chatCache?.get(id);
if (e && !pinned(state, id, e)) state.chatCache.delete(id);
}
function mountChat(root, opts) {
const { ctx, sessionId, onSwitchTerm, botSession } = opts,
agentIcon = opts.agentIcon || M.agentIcon,
owningTransport = ctx.transport,
agentName = (a) => M.agentName?.(a) || a;
let readOnly = Boolean(opts.readOnly);
const { el, button, state } = ctx,
drafts = state.drafts || (state.drafts = new Map()),
t = ctx.t || ((s) => s),
itemLimit = 1000;
const cacheMap = state.chatCache || (state.chatCache = new Map());
const entry = cacheMap.get(sessionId) || {
offset: 0,
items: [],
agent: "",
bound: false,
};
const resolveChatDbScope = () => {
const conns = typeof ctx.getConnections === "function" ? ctx.getConnections() : [];
const activeConn = conns.find((h) => h?.active) || conns[0];
const scope = typeof activeConn?.cacheScope === "string" && activeConn.cacheScope ? activeConn.cacheScope : null;
return scope && activeConn?.id ? { hostId: activeConn.id, scope } : null;
};
const chatCacheEnabled = () => state.preferences?.chatLocalCache !== false;
const hydrateEntryFromLocalDb = (snap, fromChatDb = false) => {
if (!snap || entry.loaded || entry.items.length || !Array.isArray(snap.items) || !snap.items.length) return false;
const slice = fromChatDb ? snap.items.slice(-itemLimit) : snap.items.slice(-40);
entry.items = slice.map((it) => ({
...it,
_retainedBytes: it._retainedBytes || JSON.stringify(it).length * 2,
}));
entry.retainedBytes = entry.items.reduce((sum, it) => sum + (it._retainedBytes || 0), 0);
entry.offset = typeof snap.offset === "number" ? snap.offset : 0;
entry.generation = snap.generation || "";
entry.agent = snap.agent || "";
entry.bound = Boolean(snap.bound);
entry.initialized = Boolean(snap.bound);
entry.loaded = true;
const ts = snap.lastSuccess || snap.at;
if (typeof ts === "number" && ts > 0) entry.lastSuccess = ts;
if (snap.truncated) entry.truncated = 1;
if (typeof snap.clearedAtMs === "number") entry.clearedAtMs = snap.clearedAtMs;
if (Array.isArray(snap.botNotes)) {
entry.botNotes = snap.botNotes;
entry.botNotesSig = JSON.stringify(snap.botNotes);
}
if (Array.isArray(snap.pages)) {
entry.pages = snap.pages
.filter((p) => p && typeof p === "object" && !Array.isArray(p) && Number.isSafeInteger(p.start) && Number.isSafeInteger(p.next) && p.start >= 0 && p.next >= 0 && p.start !== p.next)
.slice(fromChatDb ? -4 : -2);
}
return true;
};
let persistDbTimer = null,
persistDbDirty = false;
const flushEntryToLocalDb = () => {
clearTimeout(persistDbTimer);
persistDbTimer = null;
if (!persistDbDirty) return;
persistDbDirty = false;
const sc = resolveChatDbScope();
if (!sc || !entry.bound || !entry.loaded || !chatCacheEnabled()) return;
const now = Date.now();
if (M.localDb) {
let trunc = 0;
const prev = entry.items.at(-41);
const tail = entry.items.slice(-40).map((it, i) => {
const copy = { ...it };
delete copy._retainedBytes;
for (const k of ["text", "translated_text"]) if (typeof copy[k] === "string" && copy[k].length > 12000) { copy[k] = copy[k].slice(0, 12000); trunc = 1; }
if (!i && prev && prev._pageStart === copy._pageStart) copy._clipped = true;
return copy;
});
M.localDb.set(sc.hostId, sc.scope, "chat", String(sessionId), {
items: tail,
offset: entry.offset || 0,
generation: entry.generation || "",
agent: entry.agent || "",
bound: true,
clearedAtMs: entry.clearedAtMs,
botNotes: Array.isArray(entry.botNotes) ? entry.botNotes.slice(-20) : [],
pages: Array.isArray(entry.pages) ? entry.pages.slice(-2) : [],
lastSuccess: entry.lastSuccess || now,
...(trunc ? { truncated: 1 } : {}),
at: now,
});
}
if (chatCacheEnabled() && M.chatStorage?.write) {
const fullItems = entry.items.slice(-itemLimit).map((it) => {
const copy = { ...it };
delete copy._retainedBytes;
return copy;
});
M.chatStorage.write({
scope: sc.scope,
host: sc.hostId,
sessionId,
at: now,
agent: entry.agent || "",
bound: true,
offset: entry.offset || 0,
generation: entry.generation || "",
...(typeof entry.clearedAtMs === "number" ? { clearedAtMs: entry.clearedAtMs } : {}),
pages: Array.isArray(entry.pages) ? entry.pages.slice(-4) : [],
items: fullItems,
});
}
};
const persistEntryToLocalDb = (immediate = false) => {
persistDbDirty = true;
if (immediate || typeof setTimeout !== "function") {
flushEntryToLocalDb();
return;
}
if (persistDbTimer) return;
persistDbTimer = setTimeout(() => {
persistDbTimer = null;
flushEntryToLocalDb();
}, 200);
persistDbTimer?.unref?.();
};
const shortTimers = new Set();
const scheduleShortTimer = (fn, ms) => {
const id = setTimeout(() => {
shortTimers.delete(id);
fn();
}, ms);
id?.unref?.();
shortTimers.add(id);
return id;
};
const clearShortTimer = (id) => {
if (!id) return;
shortTimers.delete(id);
clearTimeout(id);
};
const chatIcon = (name) => svgIcon(name, ctx.icon);
const dbScope = resolveChatDbScope();
if (dbScope && chatCacheEnabled() && !entry.loaded && !entry.items.length) {
if (M.chatStorage?.peek) {
const chatHit = M.chatStorage.peek(dbScope.scope, sessionId);
if (chatHit) hydrateEntryFromLocalDb(chatHit, true);
}
if (!entry.loaded && !entry.items.length && M.localDb) {
const dbHit = M.localDb.get(dbScope.hostId, dbScope.scope, "chat", String(sessionId));
hydrateEntryFromLocalDb(dbHit);
}
}
entry.pages ||= [];
const origReasoning = (entry.origReasoning ||= new Set());
const hasTr = (s) => typeof s === "string" && s.trim().length > 0;
const reasoningText = (item, key) =>
!origReasoning.has(key) && hasTr(item?.translated_text)
? item.translated_text
: item?.text || "";
const syncOrigBtn = (btn, orig) => {
const lbl = t(orig ? "Show translation" : "Show original");
btn.textContent = lbl;
btn.setAttribute("aria-label", lbl);
btn.setAttribute("aria-pressed", String(orig));
};
entry.photoVersion ||= 0;
entry.attachments ||= entry.photo ? [entry.photo] : [];
entry.mounts = (entry.mounts || 0) + 1;
cacheMap.delete(sessionId);
cacheMap.set(sessionId, entry);
pruneCache(state);
const shell = el("div", undefined, "chat-view"),
feed = el("div", undefined, "chat-feed"),
composer = el("form", undefined, "chat-composer");
const statusRow = el("div", undefined, "chat-status-row"),
statusLine = el("div", undefined, "chat-status"),
statusBadge = el("span", t("Idle"), "badge"),
statusText = el("span", "", "chat-live-text"),
statusDismissBtn = button(
t("Dismiss"),
(e) => {
e?.stopPropagation?.();
entry.progress = null;
entry.dismissedErr = statusText.textContent || "";
delete statusLine.dataset.expanded;
updateStatus();
},
"icon-button chat-status-dismiss",
"close",
);
statusDismissBtn.type = "button";
statusDismissBtn.hidden = true;
statusLine.setAttribute("role", "status");
statusLine.setAttribute("aria-live", "polite");
statusLine.addEventListener("click", (e) => {
if (e?.target?.closest?.("button")) return;
if (!statusLine.dataset.expandable) return;
const next = statusLine.dataset.expanded !== "true";
if (next) statusLine.dataset.expanded = "true";
else delete statusLine.dataset.expanded;
syncComposerHeight();
});
statusLine.append(statusBadge, statusText, statusDismissBtn);
const history = el("div", undefined, "chat-actions chat-history");
function returnToLatest(opts = {}) {
if (!active()) return;
followLatest(opts);
renderItems();
pollNow();
}
const latestBtn = button(t("Back to latest"), () => returnToLatest(), "ghost small");
history.append(latestBtn);
const jumpBtn = button(
t("Jump to latest"),
() => {
if (!active()) return;
returnToLatest({ preserveHistory: true });
pinLatestSoon();
},
"chat-jump-bottom",
);
jumpBtn.hidden = true;
const jumpGlyph = svgIcon("arrowDown");
if (jumpGlyph) jumpBtn.replaceChildren(jumpGlyph);
function syncJumpButton() {
const blocked = Boolean(
!suggestions.hidden ||
((structuredPromptCard?.parentElement === feed || fallbackPermCard?.parentElement === feed) && following),
);
jumpBtn.hidden = blocked || !entry.items.length || (following && !entry.live);
// New messages arrived below the reader: mark the jump button instead of moving them.
jumpBtn.dataset.unread = String(!jumpBtn.hidden && !following && Boolean(entry.unreadFromId || entry.streamingUnread));
}
const processToggleBtn = button(
t("Expand all work steps"),
() => {
if (!active()) return;
toggleAllWorkProcesses();
},
"chat-process-toggle",
);
processToggleBtn.type = "button";
processToggleBtn.hidden = true;
let processToggleExpanded = null;
function workProcessTargets() {
const targets = [];
for (const group of toolRuns.values()) {
if (group.details?.parentElement === feed)
targets.push({ details: group.details, key: group.discloseKey });
}
for (const [key, card] of cards) {
if (card._item?.kind !== "reasoning" || card.parentElement !== feed)
continue;
const details = card.children?.[0];
if (details?.tagName === "DETAILS" || details?.tag === "details")
targets.push({ details, key });
}
return targets;
}
function syncProcessToggleButton() {
const targets = workProcessTargets();
const keyboardOpen = Boolean(globalThis.document?.documentElement?.classList?.contains?.("keyboard-open"));
const blocked = Boolean(
!targets.length ||
entry.sending ||
entry.progress?.phase === "sending" ||
entry.botChatState?.pending_prompt?.request_id ||
structuredPromptCard?.parentElement === feed ||
fallbackPermCard?.parentElement === feed ||
liveQuestion ||
!suggestions.hidden ||
keyboardOpen,
);
processToggleBtn.hidden = blocked;
if (blocked) return;
const anyOpen = targets.some((item) => Boolean(item.details.open));
const label = t(
anyOpen ? "Collapse all work steps" : "Expand all work steps",
);
processToggleBtn.setAttribute("aria-label", label);
processToggleBtn.title = label;
processToggleBtn.setAttribute("aria-pressed", String(anyOpen));
processToggleBtn.dataset.expanded = String(anyOpen);
if (processToggleExpanded !== anyOpen) {
processToggleExpanded = anyOpen;
const glyph = chatIcon(anyOpen ? "chevronsDownUp" : "chevronsUpDown");
if (glyph) processToggleBtn.replaceChildren(glyph);
}
}
function toggleAllWorkProcesses() {
const targets = workProcessTargets();
if (!targets.length) {
syncProcessToggleButton();
return;
}
const anyOpen = targets.some((item) => Boolean(item.details.open)),
targetOpen = !anyOpen,
anchor = readerAnchor(),
feedTop = feed.getBoundingClientRect?.().top,
anchorIsTarget =
!targetOpen &&
anchor &&
targets.some(
({ details }) =>
details === anchor.node || details.parentElement === anchor.node,
);
entry.disclosures ||= new Map();
for (const { details, key } of targets) {
if (Boolean(details.open) !== targetOpen) details.open = targetOpen;
if (targetOpen) {
entry.disclosures.set(key, true);
details._loadLazy?.();
} else {
entry.disclosures.delete(key);
}
}
syncProcessToggleButton();
if (following && !entry.live) {
pinLatestSoon();
} else {
if (
anchorIsTarget &&
anchor.node.parentElement &&
typeof feedTop === "number" &&
anchor.top < 0
) {
const nextTop = anchor.node.getBoundingClientRect?.().top;
if (typeof nextTop === "number") {
feed.scrollTop += nextTop - feedTop;
lastTop = feed.scrollTop;
}
} else {
restoreReader(anchor);
}
if (!targetOpen && !entry.live) {
const gap =
(feed.scrollHeight || 0) -
(feed.scrollTop || 0) -
(feed.clientHeight || 0);
if (gap <= 1) {
following = true;
if (entry.unreadFromId) {
entry.unreadFromId = null;
unreadDivider?.remove();
}
syncLiveCardVisibility();
}
}
syncScroll();
syncJumpButton();
}
}
const pollStatus = el("div", undefined, "chat-actions"),
pollText = el("span", undefined, "muted");
pollStatus.setAttribute("role", "status");
const retryBtn = button(
t("Retry"),
() => (failedEarlier ? run(loadEarlier) : pollNow()),
"ghost small",
);
pollStatus.append(pollText, retryBtn);
pollStatus.hidden = true;
const input = el("textarea", undefined, "chat-input");
input.rows = 1;
input.placeholder = t("Message agent (Bracketed Paste)…");
input.setAttribute("aria-label", t("Chat prompt"));
let floatLiveCard = null,
floatRateBanner = null;
function rootComposerTargets() {
const doc = globalThis.document;
if (!doc) return [];
const app = doc.getElementById?.("mobile-app");
return app?.style ? [app] : [];
}
let lastComposerH = null,
lastFloatBottom = null,
rootComposerH = null,
rootFloatBottom = null;
function clearRootComposerVars() {
if (composerVarOwner !== shell) return;
composerVarOwner = null;
rootComposerH = null;
rootFloatBottom = null;
for (const target of rootComposerTargets()) {
target.style.removeProperty?.("--chat-composer-h");
target.style.removeProperty?.("--chat-float-bottom");
}
}
function syncComposerHeight() {
if (shell.style && composer.offsetHeight) {
const composerH = composer.offsetHeight;
const floatBottom =
composerH +
(floatLiveCard && !floatLiveCard.hidden && floatLiveCard.offsetHeight
? floatLiveCard.offsetHeight + 16
: 0) +
(floatRateBanner &&
!floatRateBanner.hidden &&
floatRateBanner.offsetHeight
? floatRateBanner.offsetHeight + 4
: 0);
if (composerH !== lastComposerH) {
lastComposerH = composerH;
shell.style.setProperty("--chat-composer-h", composerH + "px");
}
if (floatBottom !== lastFloatBottom) {
lastFloatBottom = floatBottom;
shell.style.setProperty("--chat-float-bottom", floatBottom + "px");
}
if (visible && !disposed) {
const ownerChanged = composerVarOwner !== shell,
below = opts.belowComposer?.() || 0;
composerVarOwner = shell;
if (
ownerChanged ||
composerH !== rootComposerH ||
floatBottom + below !== rootFloatBottom
) {
rootComposerH = composerH;
rootFloatBottom = floatBottom + below;
for (const target of rootComposerTargets()) {
target.style.setProperty?.("--chat-composer-h", composerH + "px");
target.style.setProperty?.("--chat-float-bottom", floatBottom + below + "px");
}
}
}
}
}
let sizedValue = null,
sizedWidth = -1;
function sizeInput(force = false) {
if (!input.style) return;
const kbOpen = Boolean(globalThis.document?.documentElement?.classList?.contains?.("keyboard-open"));
const vvH = globalThis.MkKeyboard?.vvHeight?.() || globalThis.visualViewport?.height || 0;
const maxH = kbOpen ? Math.min(96, Math.max(56, vvH > 0 ? Math.round(vvH * 0.22) : 96)) : 140;
const width = input.clientWidth || 0;
if (!force && sizedValue === input.value && sizedWidth === width && sizeInput._maxH === maxH) return;
const prev = input.style.height;
sizedValue = input.value;
sizedWidth = width;
sizeInput._maxH = maxH;
let nextH = prev;
if (!input.value) {
nextH = "36px";
if (prev !== nextH) input.style.height = nextH;
} else {
input.style.height = "auto";
const sh = input.scrollHeight || 0;
if (sh) {
nextH = Math.min(maxH, Math.max(36, sh)) + "px";
input.style.height = nextH;
}
}
if (nextH !== prev || force || lastComposerH === null) syncComposerHeight();
if (input.style.height !== prev) {
const atEnd = typeof input.selectionStart !== "number" || input.selectionStart >= input.value.length;
const sh = input.scrollHeight || 0,
ch = input.clientHeight || 0;
if (atEnd && globalThis.document?.activeElement === input && sh > ch)
input.scrollTop = sh;
pinLatest();
}
}
const saveDrafts = () => {
if (ownsEntry()) (ctx.saveDrafts || M.persistDrafts)?.();
};
input.value = drafts.get(sessionId) || "";
function insertText(text) {
if (!active()) return false;
const clean = String(text ?? "")
.replace(/\r\n?/g, "\n")
.replace(/^\n+|\n+$/g, "");
if (!clean) return false;
if (entry.progress?.phase === "error") {
entry.progress = null;
updateStatus();
}
const value = input.value,
start =
typeof input.selectionStart === "number"
? input.selectionStart
: value.length,
end =
typeof input.selectionEnd === "number" ? input.selectionEnd : start;
input.value = value.slice(0, start) + clean + value.slice(end);
input.selectionStart = input.selectionEnd = start + clean.length;
entry.draftVersion = (entry.draftVersion || 0) + 1;
drafts.set(sessionId, input.value);
saveDrafts();
sizeInput();
closeSuggestions();
syncWorkingControls();
input.focus?.();
return true;
}
let composing = false,
compositionEndedAt = 0,
disposed = false,
pollTimer = null,
inFlight = false,
retryWithoutTail = false,
failures = 0,
lastSuccess = entry.lastSuccess || 0,
earlierPending = false,
visible = opts.visible !== false,
following = true;
entry.initialized ??= entry.offset > 0;
entry.loaded ??= entry.initialized;
let earlierEpoch = 0,
earlierQueued = false,
autoBlocked = null,
failedEarlier = false,
prefetchedEarlier = null,
fillPages = 0;
let resetHistory = !!entry.latestRecovery,
refreshLatest =
resetHistory ||
!!entry.truncated ||
(!!entry.initialized && Date.now() - lastSuccess > 3000);
// Only the reader moving up stops following; pins and late layout growth never do.
let lastTop = 0,
lastHeight = 0,
lastViewport = feed.clientHeight,
programmaticScroll = false,
programmaticScrollTarget = null,
programmaticScrollUntil = 0,
layoutShrinkUntil = 0,
userScrollIntentAt = 0,
userTouching = false;
function clearProgrammaticScroll() {
programmaticScrollTarget = null;
programmaticScrollUntil = 0;
}
function setFeedScrollTop(next) {
if (!Number.isFinite(next)) return;
const prev = feed.scrollTop || 0;
programmaticScroll = true;
try {
feed.scrollTop = next;
const applied = feed.scrollTop || 0;
syncScroll();
if (Math.abs(applied - prev) > 0.01) {
programmaticScrollTarget = applied;
programmaticScrollUntil = Date.now() + 120;
}
} finally {
programmaticScroll = false;
}
}
function syncScroll() {
lastTop = feed.scrollTop;
lastHeight = feed.scrollHeight;
lastViewport = feed.clientHeight;
}
function markUserScroll() {
userScrollIntentAt = Date.now();
}
feed.addEventListener("pointerdown", markUserScroll, { passive: true });
feed.addEventListener("scroll", () => {
const top = feed.scrollTop,
gap = feed.scrollHeight - top - feed.clientHeight;
if (
programmaticScroll ||
(programmaticScrollTarget !== null &&
Date.now() <= programmaticScrollUntil &&
Math.abs(top - programmaticScrollTarget) <= 2)
) {
clearProgrammaticScroll();
syncScroll();
return;
}
if (programmaticScrollTarget !== null) clearProgrammaticScroll();
// Layout clamps and our own pins/prepends are not a new request to read backwards.
const recentUserIntent = Date.now() - userScrollIntentAt < 1500;
const upward =
!programmaticScroll &&
top < lastTop - 1 &&
(recentUserIntent ||
userTouching ||
(lastHeight === feed.scrollHeight &&
lastViewport === feed.clientHeight));
const prevTop = lastTop,
prevHeight = lastHeight,
downward = top > prevTop + 1,
shrunk =
feed.scrollHeight < prevHeight - 1 ||
(!downward && Date.now() <= layoutShrinkUntil);
syncScroll();
const userReachedBottom =
!shrunk && (downward || (recentUserIntent && top >= prevTop - 0.5));
// A reader back at the newest row resumes live updates without discarding loaded history. A trimmed window keeps its place.
if (
gap <= 2 &&
(following || userReachedBottom) &&
entry.live &&
!earlierPending &&
entry.items.at(-1)?.id === entry.live.items.at(-1)?.id
) {
returnToLatest({ preserveHistory: true });
return;
}
if (gap <= 2 && (following || userReachedBottom)) {
following = true;
entry.streamingUnread = false;
if (entry.unreadFromId) {
entry.unreadFromId = null;
unreadDivider?.remove();
}
} else if (upward) following = false;
else if (downward && !shrunk && gap <= 24 && !entry.live) {
following = true;
entry.streamingUnread = false;
if (entry.unreadFromId) {
entry.unreadFromId = null;
unreadDivider?.remove();
}
}
syncLiveCardVisibility();
syncJumpButton();
if (!canReadEarlier()) return;
const threshold = historyThreshold();
if (top > threshold) {
autoBlocked = null;
earlierQueued = false;
} else if (upward && !following) {
earlierQueued = true;
if (!earlierPending) drainEarlier();
}
});
let touchStartX = null, touchStartY = null, touchHistory = false, wheelAt = -Infinity;
function earlierGesture() {
if (!canReadEarlier()) return;
const unscrollable = feed.scrollHeight <= feed.clientHeight + 1;
if (!unscrollable && (feed.scrollTop || 0) > 2) return;
if (!earlierPage()) return;
following = false; syncLiveCardVisibility(); fillPages = 0; autoBlocked = null; earlierQueued = true;
if (!earlierPending) drainEarlier();
}
feed.addEventListener("touchstart", e => {userTouching = true; markUserScroll(); if (e.touches && e.touches.length !== 1) {touchStartX = touchStartY = null; return;} touchStartX = e.touches?.[0]?.clientX ?? null; touchStartY = e.touches?.[0]?.clientY ?? null; touchHistory = false;}, {passive:true});
feed.addEventListener("touchmove", e => {markUserScroll(); if (e.touches && e.touches.length !== 1) {touchStartX = touchStartY = null; return;} if (touchStartY !== null && !touchHistory) {const dy = (e.touches?.[0]?.clientY ?? touchStartY) - touchStartY, dx = touchStartX !== null ? Math.abs((e.touches?.[0]?.clientX ?? touchStartX) - touchStartX) : 0; if (dy > 12 && dy > dx) {touchHistory = true; earlierGesture();}}}, {passive:true});
const resetUserTouching = () => {userTouching = false; touchStartX = touchStartY = null;};
const onTouchEnd = e => {if (!e?.touches || e.touches.length === 0) resetUserTouching(); else {touchStartX = touchStartY = null;}};
feed.addEventListener("touchend", onTouchEnd, {passive:true});
feed.addEventListener("touchcancel", onTouchEnd, {passive:true});
const onWindowBlur = () => resetUserTouching();
globalThis.window?.addEventListener?.("blur", onWindowBlur);
feed.addEventListener("wheel", e => {markUserScroll(); const now = Date.now(), continuing = now - wheelAt < 250; wheelAt = now; if (e.deltaY < 0 && !continuing) earlierGesture();}, {passive:true});
function followLatest(opts = {}) {
const preserveHistory = Boolean(opts?.preserveHistory);
if (failedEarlier) requestLatest();
earlierEpoch++;
prefetchedEarlier = null;
fillPages = 0;
earlierQueued = false;
failedEarlier = false;
autoBlocked = null;
entry.unreadFromId = null;
entry.streamingUnread = false;
unreadDivider?.remove();
pollStatus.hidden = true;
if (entry.live && !resetHistory) {
const liveItems = Array.isArray(entry.live.items) ? entry.live.items : [];
let keptHistory = false;
if (preserveHistory) {
if (!liveItems.length) {
keptHistory = true;
} else {
const lastId = entry.items.at(-1)?.id;
const tailIdx =
lastId !== undefined
? liveItems.findIndex((item) => item.id === lastId)
: -1;
if (tailIdx >= 0) {
if (tailIdx + 1 < liveItems.length) {
const seen = new Set(entry.items.map((item) => item.id));
entry.items = [
...entry.items,
...liveItems
.slice(tailIdx + 1)
.filter((item) => !seen.has(item.id)),
];
}
keptHistory = true;
}
}
}
if (!keptHistory) entry.items = liveItems;
entry.offset = entry.live.offset;
entry.live = null;
if (keptHistory) trimItems(true);
}
following = true;
syncLiveCardVisibility();
syncJumpButton();
}
function pinLatest() {
if (visible && following && !entry.live && !userTouching) {
setFeedScrollTop(feed.scrollHeight || 0);
} else {
syncScroll();
}
syncJumpButton();
}
function pinLatestSoon() {
pinLatest();
globalThis.requestAnimationFrame?.(() => {
if (!disposed) pinLatest();
});
}
// Late fonts, disclosures, a shown pane or keyboard resize re-pin a following reader.
const resize = globalThis.ResizeObserver
? new ResizeObserver(() => {
syncComposerHeight();
clampSuggestionsHeight();
pinLatest();
})
: null;
resize?.observe(feed);
resize?.observe(composer);
const unsubscribeKeyboard = globalThis.MkKeyboard?.subscribe?.(() => {
if (!disposed && visible) {
sizeInput(true);
clampSuggestionsHeight();
syncProcessToggleButton();
pinLatest();
}
});
const cards = new Map(),
noteCards = new Map(),
botNoteCards = new Map(),
timeDividers = new Map(),
echoes = new Map(),
toolRuns = new Map(),
copiedCode = new Map(),
codeButtonsByCard = new Map();
function clearCopiedCode() {
for (const state of copiedCode.values()) clearTimeout(state.timer);
copiedCode.clear();
codeButtonsByCard.clear();
}
let tailRun = null,
groupAt = 0,
renderedCount = 0,
renderedItems = null;
const sentCards = new Map(),
tailOf = (...nodes) => nodes.find((n) => n?.parentElement === feed) || null;
function renderWorkNote(item) {
const trimmed = assistantDisplayText(item).trim(),
note = el("div", undefined, "chat-card chat-work-note"),
badge = el("span", t("Note"), "badge"),
textNode = el("span", trimmed, "chat-work-note-text");
note.append(badge, textNode);
note._text = trimmed;
note._textNode = textNode;
return note;
}
function runCategoryIcon(targetRun) {
if (!targetRun.tools && targetRun.thoughts) return "brain";
if (targetRun.categories?.size === 1) {
const [only] = targetRun.categories;
return TOOL_CATEGORY_ICONS[only] || "wrench";
}
return "wrench";
}
const observedTail = new Set();
function syncObservedTail() {
if (!resize) return;
const kids = Array.from(feed.children || []);
const keep = new Set(kids.slice(-4));
if (streamingCard?.parentElement === feed) keep.add(streamingCard);
for (const card of sentCards.values()) keep.add(card);
if (structuredPromptCard?.parentElement === feed) keep.add(structuredPromptCard);
if (fallbackPermCard?.parentElement === feed) keep.add(fallbackPermCard);
for (const n of observedTail) {
if (!keep.has(n)) {
resize.unobserve?.(n);
observedTail.delete(n);
}
}
for (const n of keep) {
if (!observedTail.has(n)) {
resize.observe(n);
observedTail.add(n);
}
}
}
function syncRunSummary(targetRun, isTail) {
if (!targetRun) return;
const isActive = Boolean(
isTail &&
!entry.live &&
targetRun.endIndex === entry.items.length &&
isBotWorkingNow(),
);
const progressCount =
targetRun.totalTools > 0
? `${targetRun.completedTools}/${targetRun.totalTools}`
: targetRun.thoughts > 0
? `${targetRun.thoughts}/${targetRun.thoughts}`
: "";
let elapsedBadge = "";
if (targetRun.minAtMs !== null) {
const endMs = isActive ? Date.now() : targetRun.maxAtMs;
if (endMs !== null && endMs >= targetRun.minAtMs)
elapsedBadge = formatElapsedSecs((endMs - targetRun.minAtMs) / 1000, t);
}
const hasDiff = Boolean(
targetRun.diffFiles?.size ||
targetRun.diffAdded ||
targetRun.diffDeleted,
);
const statusPart = targetRun.errors
? t("Tool error")
: !targetRun.count && targetRun.tools
? t("Tool activity")
: "",
stepParts = [
...[...targetRun.steps]
.filter(([step]) => !(hasDiff && step === "changed"))
.map(([step, n]) => formatToolStep(step, n, t)),
targetRun.thoughts && (!targetRun.tools || targetRun.count === 1)
? targetRun.thoughts === 1
? t("Thought 1 time")
: t("Thought {0} times", targetRun.thoughts)
: !targetRun.tools && !targetRun.thoughts && targetRun.notes
? t("Tool activity")
: "",
].filter(Boolean);
let mainParts;
if (isActive) {
const pendingCall = targetRun.pending.at(-1)?.call,
inFlightDetail = pendingCall
? toolDetail(pendingCall) ||
pendingCall.tool_name ||
t("Tool call")
: "",
currentDetail =
inFlightDetail ||
targetRun.activeDetail ||
targetRun.detail ||
targetRun.thoughtDetail ||
targetRun.noteDetail;
mainParts = [
t("Working"),
progressCount,
statusPart,
currentDetail,
...stepParts,
].filter(Boolean);
} else {
const finalDetail = targetRun.count
? targetRun.detail
: targetRun.detail ||
targetRun.thoughtDetail ||
targetRun.noteDetail;
mainParts = [statusPart, ...stepParts, finalDetail].filter(Boolean);
}
const mainText = mainParts
.map((p) => String(p || "").replace(/^[\s·•]+|[\s·•]+$/g, "").trim())
.filter(Boolean)
.join(" · ");
let diffText = "";
if (hasDiff) {
const fileCount = targetRun.diffFiles?.size || 1,
files = String(fileCount),
added = String(targetRun.diffAdded || 0),
deleted = String(targetRun.diffDeleted || 0);
diffText = t(
fileCount === 1
? "Changed 1 file (+{1} -{2})"
: "Changed {0} files (+{1} -{2})",
files,
added,
deleted,
)
.replace("{0}", files)
.replace("{1}", added)
.replace("{2}", deleted);
}
const catIcon = runCategoryIcon(targetRun),
sig = `${isActive ? 1 : 0}\0${progressCount}\0${elapsedBadge}\0${catIcon}\0${mainText}\0${diffText}`;
if (targetRun._summarySig === sig) return;
targetRun._summarySig = sig;
if (isActive) targetRun.details.dataset.active = "true";
else delete targetRun.details.dataset.active;
if (isActive && progressCount)
targetRun.details.dataset.progress = progressCount;
else delete targetRun.details.dataset.progress;
if (elapsedBadge) targetRun.details.dataset.elapsed = elapsedBadge;
else delete targetRun.details.dataset.elapsed;
const summaryNodes = [],
iconWrap = el("span", undefined, "chat-tool-summary-icon"),
glyph = chatIcon(catIcon);
iconWrap.setAttribute("aria-hidden", "true");
if (glyph) iconWrap.append(glyph);
summaryNodes.push(iconWrap);
if (mainText)
summaryNodes.push(el("span", mainText, "chat-tool-summary-text"));
if (diffText) {
summaryNodes.push(
el("span", diffText, "chat-run-diff-summary"),
);
}
if (elapsedBadge) {
if (mainText || diffText)
summaryNodes.push(el("span", " · ", "chat-tool-summary-sep"));
summaryNodes.push(
el("span", elapsedBadge, "chat-tool-summary-elapsed"),
);
}
const caretWrap = el("span", undefined, "chat-tool-summary-caret"),
caretGlyph = chatIcon("chevronRight");
caretWrap.setAttribute("aria-hidden", "true");
if (caretGlyph) caretWrap.append(caretGlyph);
summaryNodes.push(caretWrap);
targetRun.summary.replaceChildren(...summaryNodes);
}
let runElapsedTimer = null;
function clearRunElapsedTimer() {
clearTimeout(runElapsedTimer);
runElapsedTimer = null;
}
function syncRunElapsedTimer() {
const needsTick = Boolean(
!disposed &&
isVisible() &&
tailRun &&
tailRun.minAtMs !== null &&
!entry.live &&
tailRun.endIndex === entry.items.length &&
isBotWorkingNow(),
);
if (!needsTick) {
clearRunElapsedTimer();
return;
}
if (runElapsedTimer) return;
runElapsedTimer = setTimeout(() => {
runElapsedTimer = null;
if (disposed || !isVisible()) return;
syncTailRunSummary();
}, 1000);
runElapsedTimer?.unref?.();
}
function syncTailRunSummary() {
if (tailRun) syncRunSummary(tailRun, true);
syncRunElapsedTimer();
}
function syncDraft() {
if (!ownsEntry() || entry.sending) return;
const current = drafts.get(sessionId) || "";
if (input.value === current) return;
entry.draftVersion = (entry.draftVersion || 0) + 1;
input.value
? drafts.set(sessionId, input.value)
: drafts.delete(sessionId);
saveDrafts();
}
input.addEventListener("input", (event) => {
if (
!composing &&
!event?.isComposing &&
event?.inputType !== "insertCompositionText"
) {
compositionEndedAt = 0;
}
if (entry.progress?.phase === "error") {
entry.progress = null;
updateStatus();
}
entry.draftVersion = (entry.draftVersion || 0) + 1;
input.value
? drafts.set(sessionId, input.value)
: drafts.delete(sessionId);
saveDrafts();
sizeInput();
suggest();
syncWorkingControls();
});
input.addEventListener("paste", (event) => {
if (!active() || liveQuestion || entry.sending) return;
const cd = event?.clipboardData;
if (!cd) return;
const files = [];
const items = cd.items ? [...cd.items] : [];
for (const item of items) {
if (item?.kind === "file" && typeof item.getAsFile === "function") {
const f = item.getAsFile();
if (f) files.push(f);
}
}
if (!files.length && cd.files?.length) {
for (const f of cd.files) if (f) files.push(f);
}
if (!files.length) return;
const canFiles = supportsFileAttachments();
const attachable = canFiles ? files : files.filter((f) => isImageAttachmentFile(f));
if (!attachable.length) return;
const plainText = typeof cd.getData === "function" ? cd.getData("text/plain") : "";
if (!plainText) event.preventDefault?.();
addAttachmentFiles(attachable);
input.focus?.();
});
input.addEventListener("change", syncDraft);
input.addEventListener("blur", syncDraft);
input.addEventListener("focus", () => {
globalThis.MkKeyboard?.sync?.();
if (!entry.live && following) {
pinLatestSoon();
}
});
input.addEventListener("compositionstart", () => {
composing = true;
closeSuggestions();
});
input.addEventListener("compositionend", () => {
composing = false;
compositionEndedAt = Date.now();
entry.draftVersion = (entry.draftVersion || 0) + 1;
input.value
? drafts.set(sessionId, input.value)
: drafts.delete(sessionId);
saveDrafts();
sizeInput();
suggest();
syncWorkingControls();
});
function currentAttachments() {
if (Array.isArray(entry.attachments) && entry.attachments.length)
return entry.attachments;
return entry.photo ? [entry.photo] : [];
}
function syncEntryPhoto() {
entry.attachments ||= [];
entry.photo = entry.attachments[0] || null;
}
const attachment = el("div", undefined, "chat-actions chat-attachments-list");
attachment.setAttribute("role", "status");
const searchBar = el("div", undefined, "chat-search-bar"),
searchInput = el("input", undefined, "chat-search-input"),
searchCount = el("span", "", "chat-search-count muted"),
searchPrevBtn = button(t("Previous"), () => stepSearch(-1), "icon-button chat-search-nav", "chevronUp"),
searchNextBtn = button(t("Next"), () => stepSearch(1), "icon-button chat-search-nav", "chevronDown"),
searchCloseBtn = button(t("Close"), () => closeSearch(), "icon-button chat-search-nav", "close"),
actionsDialog = el("dialog", undefined, "chat-actions-sheet");
searchBar.hidden = true;
searchInput.type = "search";
searchInput.placeholder = t("Search messages");
searchInput.setAttribute("aria-label", t("Search messages"));
searchPrevBtn.disabled = true;
searchNextBtn.disabled = true;
searchBar.append(
searchInput,
searchCount,
searchPrevBtn,
searchNextBtn,
searchCloseBtn,
);
actionsDialog.setAttribute("aria-modal", "true");
actionsDialog.setAttribute("aria-label", t("Actions"));
const supportsFileAttachments = () =>
capability("file_attachments") && typeof ctx.attachFile === "function";
function addAttachmentFiles(files) {
const list = [...(files || [])].filter(Boolean);
if (!list.length) return false;
const canFiles = supportsFileAttachments();
if (entry.progress?.phase === "error") entry.progress = null;
const room = Math.max(0, MAX_PHOTOS - currentAttachments().length);
if (list.length > room)
ctx.error?.(
Error(
t(
canFiles
? "Maximum 4 attachments per message."
: "Maximum 4 photos per message.",
),
),
);
const picked = list.slice(0, room);
if (!picked.length) return false;
entry.attachments ||= [];
const added = picked.map((f) => {
const kind = canFiles && !isImageAttachmentFile(f) ? "file" : "photo";
const att = {
file: f,
kind,
name: f.name || t(kind === "file" ? "File" : "Photo"),
status: "pending",
version: ++entry.photoVersion,
};
entry.attachments.push(att);
return att;
});
const photoAtts = entry.attachments.filter((a) => !isFileAttachment(a));
const count = Math.max(1, photoAtts.length);
const perPhotoMax = Math.floor(MAX_PROMPT_PHOTO_RAW_BYTES / count);
if (count > 1) {
for (const other of photoAtts) {
if (added.includes(other) || !other.file) continue;
const overBudget =
(other.status === "ready" &&
estimatedPhotoBytes(other.prepared) > perPhotoMax) ||
(other.status === "pending" &&
(other.budgetBytes ?? MAX_PROMPT_PHOTO_RAW_BYTES) > perPhotoMax);
if (overBudget) void preparePhoto(other.file, other);
}
}
for (const att of added) {
if (isFileAttachment(att)) void prepareFile(att.file, att);
else void preparePhoto(att.file, att);
}
return true;
}
const photoPicker = el("input");
photoPicker.type = "file";
photoPicker.accept = capability("file_attachments") ? "" : "image/*";
photoPicker.multiple = true;
photoPicker.hidden = true;
photoPicker.addEventListener("change", () => {
const files = [...(photoPicker.files || [])];
photoPicker.value = "";
addAttachmentFiles(files);
});
const attachBtn = button(
t("Photo"),
() => {
if (currentAttachments().length >= MAX_PHOTOS || entry.sending) return;
photoPicker.value = "";
if (M.updates?.pickFile) M.updates.pickFile(photoPicker);
else photoPicker.click?.();
},
"icon-button composer-icon",
"plus",
);
const searchToggleBtn = button(
t("Search messages"),
() => toggleSearch(),
"icon-button composer-icon chat-search-toggle",
);
const searchToggleGlyph = svgIcon("search");
if (searchToggleGlyph) searchToggleBtn.replaceChildren(searchToggleGlyph);
searchToggleBtn.type = "button";
const sendBtn = el("button", undefined, "primary composer-send");
sendBtn.dataset.mode = "send";
sendBtn.type = "submit";
sendBtn.setAttribute("aria-label", t("Send"));
if (ctx.icon) sendBtn.append(ctx.icon("arrowUp"));
else sendBtn.textContent = t("Send");
const stopBtn = el("button", undefined, "secondary composer-stop");
stopBtn.type = "button";
stopBtn.hidden = true;
stopBtn.setAttribute("aria-label", t("Stop"));
{
const stopGlyph = svgIcon("stop");
if (stopGlyph) stopBtn.append(stopGlyph);
else stopBtn.textContent = t("Stop");
}
const modelBtn = button(t("Model"), () => onTapUnifiedPill(), "composer-pill"),
modelAgentIcon = el("span", undefined, "composer-pill-agent-icon"),
modelName = el("span", undefined, "composer-model-name"),
modelEffort = el("span", undefined, "composer-model-effort"),
stagedBadge = el("div", undefined, "chat-staged-badge"),
contextMeter = button(
t("Context"),
() => openContextSheet(),
"composer-context",
),
leading = el("div", undefined, "composer-leading");
modelAgentIcon.hidden = true;
modelBtn.replaceChildren(modelAgentIcon, modelName, modelEffort);
stagedBadge.hidden = true;
stagedBadge.setAttribute("role", "status");
stagedBadge.dataset.stagedSwitch = "true";
contextMeter.hidden = true;
function setContextRing(host, usage) {
if (host._ringUsage === usage) return;
host._ringUsage = usage;
const doc = globalThis.document,
svg = doc?.createElementNS?.(SVG_NS, "svg");
if (!svg) {
host.replaceChildren?.();
if (host.style)
host.style.background = `conic-gradient(var(--foreground) ${usage}%, var(--border) 0)`;
return;
}
svg.setAttribute("viewBox", "0 0 18 18");
svg.setAttribute("aria-hidden", "true");
const r = 6.5,
c = 2 * Math.PI * r,
track = doc.createElementNS(SVG_NS, "circle"),
arc = doc.createElementNS(SVG_NS, "circle");
for (const [node, color, dash, offset] of [
[track, "color-mix(in srgb, currentColor 22%, transparent)", null, null],
[arc, "currentColor", c.toFixed(2), (c * (1 - usage / 100)).toFixed(2)],
]) {
node.setAttribute("cx", "9");
node.setAttribute("cy", "9");
node.setAttribute("r", String(r));
node.setAttribute("fill", "none");
node.setAttribute("stroke", color);
node.setAttribute("stroke-width", "2");
if (dash) {
node.setAttribute("stroke-dasharray", dash);
node.setAttribute("stroke-dashoffset", offset);
node.setAttribute("transform", "rotate(-90 9 9)");
}
}
svg.append(track, arc);
if (host.style) host.style.background = "";
host.replaceChildren(svg);
}
function openContextSheet() {
const status = matchesChatAgent(entry.composerStatus?.agent)
? entry.composerStatus
: null,
percent = status?.context?.percent;
if (typeof percent !== "number" || !Number.isFinite(percent)) return;
const usage = Math.round(Math.max(0, Math.min(100, percent))),
currentModel =
(entry.model?.agent === chatAgent() && entry.model.scope === scope()
? entry.model.label
: null) ||
status?.model_label ||
status?.model;
ctx.sheet?.(t("Context"), [], t("Context used {0}%", usage), (body) => {
const group = el("div", undefined, "sheet-group context-sheet-group"),
addRow = (label, value) => {
const row = el("div", undefined, "context-sheet-row");
row.append(
el("span", t(label), "muted"),
el("strong", String(value)),
);
group.append(row);
};
addRow("Model", currentModel ? fullModel(currentModel) : t("Model"));
addRow("Context used", `${usage}%`);
const used = status.context?.used ?? status.context?.tokens,
limit = status.context?.limit ?? status.context?.max;
if (Number.isFinite(used) && Number.isFinite(limit) && limit > 0) {
const fmtNum = (n) =>
M.i18n?.formatNumber
? M.i18n.formatNumber(n)
: Number(n).toLocaleString(M.i18n?.language || undefined);
addRow("Tokens", `${fmtNum(used)} / ${fmtNum(limit)}`);
}
body.append(group);
}, { closeLabel: t("Close") });
}
const focusInputIfDesktop = () => {
if (
typeof globalThis.matchMedia !== "function" ||
!globalThis.matchMedia("(pointer: coarse)")?.matches
)
input.focus?.();
};
const suggestions = el("div", undefined, "chat-composer-suggestions"),
modelDialog = el("dialog", undefined, "chat-model-sheet"),
choiceList = el("div", undefined, "chat-composer-options");
choiceList.id = `chat-composer-options-${sessionId}`;
suggestions.hidden = true;
modelDialog.setAttribute("aria-modal", "true");
modelDialog.setAttribute("aria-label", t("Model"));
function currentSelectionText() {
try {
return String(
globalThis.window?.getSelection?.()?.toString?.() ??
globalThis.getSelection?.()?.toString?.() ??
"",
);
} catch {
return "";
}
}
function bindBackdropDismiss(target, onDismiss, canDismiss) {
let downOnBackdrop = null,
sawPointerDown = false,
downSelection = "";
const onDown = (event) => {
downOnBackdrop = event.target === target;
downSelection = currentSelectionText();
};
target.addEventListener("pointerdown", (event) => {
sawPointerDown = true;
onDown(event);
});
target.addEventListener("mousedown", (event) => {
if (!sawPointerDown) onDown(event);
});
target.addEventListener("close", () => {
downOnBackdrop = null;
sawPointerDown = false;
downSelection = "";
});
target.addEventListener("click", (event) => {
const originOk = downOnBackdrop !== false,
prevSel = downSelection;
downOnBackdrop = null;
sawPointerDown = false;
downSelection = "";
if (event.target !== target || !originOk) return;
const curSel = currentSelectionText();
if (curSel && curSel !== prevSel) return;
if (canDismiss && !canDismiss(event)) return;
onDismiss(event);
});
}
modelDialog.addEventListener("cancel", (event) => {
event.preventDefault();
if (!suggestions.dataset.pending) {
closeSuggestions();
focusInputIfDesktop();
}
});
bindBackdropDismiss(
modelDialog,
() => {
closeSuggestions();
focusInputIfDesktop();
},
() => !suggestions.dataset.pending,
);
bindBackdropDismiss(
suggestions,
() => {
closeSuggestions();
focusInputIfDesktop();
},
() =>
isSheetPicker(picker) &&
!suggestions.dataset.pending,
);
choiceList.setAttribute("role", "listbox");
choiceList.setAttribute("aria-label", t("Commands, skills and files"));
const box = el("div", undefined, "chat-composer-box"),
queuedStrip = el("div", undefined, "chat-queued-strip"),
workingActions = el("div", undefined, "chat-working-actions"),
queueBtn = button(
t("Queue"),
() => enqueuePrompt(),
"ghost small composer-queue",
),
steerBtn = button(
t("Steer"),
() =>
dispatchPrompt({
text: input.value,
photos: currentAttachments(),
steer: true,
fromDraft: true,
}),
"secondary small composer-steer",
),
rateLimitBanner = el("div", undefined, "chat-rate-limit-banner");
queuedStrip.hidden = true;
workingActions.hidden = true;
queueBtn.type = "button";
queueBtn.hidden = true;
steerBtn.type = "button";
steerBtn.hidden = true;
rateLimitBanner.hidden = true;
rateLimitBanner.append(
el("span", t("Rate limit reached on current account.")),
button(
t("Switch account"),
() => {
if (ctx.openAccountSwitch) return ctx.openAccountSwitch(sessionId);
if (ctx.go) ctx.go("/accounts");
else M.app?.navigate?.("/accounts");
},
"secondary small",
),
);
workingActions.append(queueBtn, steerBtn);
leading.append(attachBtn, modelBtn, searchToggleBtn);
statusRow.append(leading, contextMeter, stopBtn, sendBtn);
const voiceCtl = M.voice?.attach?.(input, statusRow, {
ctx,
targetKind: "session",
targetId: () => String(sessionId),
beforeNode: stopBtn,
onInsert: () => {
sizeInput(true);
syncWorkingControls();
},
});
const replyBanner = el("div", undefined, "chat-reply-banner"),
replyText = el("span", "", "chat-reply-text"),
replyCancelBtn = button("×", () => setReplyTarget(null), "ghost small chat-reply-cancel");
replyCancelBtn.type = "button";
replyCancelBtn.setAttribute("aria-label", t("Cancel reply"));
replyBanner.append(replyText, replyCancelBtn);
replyBanner.hidden = true;
let replyTarget = null;
const isSlashCommand = (s) => /^\s*\//.test(String(s || ""));
function resolveRealBotItemId(rawId, isBotItem) {
const id = String(rawId || "").trim();
if (!id) return "";
if (isBotItem === true) return id;
const botItems = typeof opts.getBotItems === "function" ? opts.getBotItems() : null;
if (Array.isArray(botItems) && botItems.some((it) => it && (String(it.uid || "") === id || String(it.id || "") === id))) {
return id;
}
return "";
}
function normalizeReplyTarget(next) {
const excerpt = String(next?.excerpt || "").replace(/\s+/g, " ").trim().slice(0, 200);
if (!next || !excerpt) return null;
return { itemId: resolveRealBotItemId(next.itemId, next.isBotItem), excerpt, isBotItem: next.isBotItem === true };
}
function setReplyTarget(next) {
if (readOnly && next) return;
replyTarget = normalizeReplyTarget(next);
replyBanner.hidden = !replyTarget;
replyText.textContent = replyTarget ? `↩ ${replyTarget.excerpt}` : "";
if (replyTarget && !readOnly) input.focus?.();
}
function isHorizontalScrollTarget(tgt, boundary) {
let cur = tgt;
while (cur && cur !== boundary) {
const tag = String(cur.tagName || "").toUpperCase();
if (tag === "PRE" || tag === "CODE" || tag === "TABLE") return true;
try {
const ox = cur.style?.overflowX || globalThis.getComputedStyle?.(cur)?.overflowX || "";
if (ox === "auto" || ox === "scroll") return true;
} catch {}
cur = cur.parentElement;
}
return false;
}
function attachSwipeReply(node, getInfo) {
if (!node || typeof node.addEventListener !== "function") return;
let sx = null, sy = 0, dx = 0, locked = false, activeSwipe = false;
const hint = el("span", `↩ ${t("Reply")}`, "swipe-reply-hint");
hint.setAttribute("aria-hidden", "true");
const start = (x, y, tgt) => {
if (readOnly) return;
if (tgt?.closest?.("button,input,textarea,a,select,summary,dialog")) return;
if (isHorizontalScrollTarget(tgt, node)) return;
sx = x; sy = y; dx = 0; locked = false; activeSwipe = false;
};
const move = (x, y) => {
if (sx === null) return;
if (readOnly) { cancel(); return; }
const d = x - sx, dy = y - sy;
if (!locked) {
if (Math.abs(dy) > 10 && Math.abs(dy) > Math.abs(d)) { sx = null; return; }
if (d < -10 && Math.abs(d) > Math.abs(dy) * 1.4) { locked = true; activeSwipe = true; }
else if (d > 12) { sx = null; return; }
else return;
}
dx = Math.max(-72, Math.min(0, d));
if (node.style) node.style.transform = `translateX(${Math.round(dx)}px)`;
node.classList?.toggle?.("swiping", dx < -20);
if (dx < -20 && !hint.parentElement) node.append?.(hint);
};
const cancel = () => {
if (sx === null) return;
sx = null; dx = 0; locked = false; activeSwipe = false;
if (node.style) node.style.transform = "";
node.classList?.remove?.("swiping");
hint.remove?.();
};
const end = () => {
const hit = !readOnly && sx !== null && activeSwipe && dx <= -48;
cancel();
if (hit) setReplyTarget(getInfo());
};
node.addEventListener("touchstart", (e) => { const p = e.touches?.[0]; if (p && e.touches.length === 1) start(p.clientX, p.clientY, e.target); }, { passive: true });
node.addEventListener("touchmove", (e) => { const p = e.touches?.[0]; if (p && e.touches.length === 1) move(p.clientX, p.clientY); }, { passive: true });
node.addEventListener("touchend", end, { passive: true });
node.addEventListener("touchcancel", cancel, { passive: true });
node.addEventListener("pointerdown", (e) => { if (e.pointerType === "pen") start(e.clientX, e.clientY, e.target); });
node.addEventListener("pointermove", (e) => { if (sx !== null && e.pointerType === "pen") move(e.clientX, e.clientY); });
node.addEventListener("pointerup", (e) => { if (e.pointerType === "pen") end(); });
node.addEventListener("pointercancel", cancel);
}
box.append(suggestions, statusLine, queuedStrip, stagedBadge, attachment, replyBanner, input, workingActions, statusRow);
box.addEventListener("click", (event) => {
if (!active() || liveQuestion || input.disabled) return;
const target = event?.target;
if (!target || target === input) return;
if (typeof target.closest === "function") {
if (target.closest("button,input,textarea,a,select,dialog,.chat-composer-suggestions")) return;
} else {
const tag = String(target.tagName || target.tag || "").toLowerCase();
if (["button", "input", "textarea", "a", "select", "dialog"].includes(tag)) return;
}
input.focus?.();
});
composer.append(box, photoPicker);
// Like Orca, the send tap takes focus so the IME commits the last syllable first.
for (const row of [attachment, leading, contextMeter])
globalThis.MkKeyboard?.keepFocus(row, ctx.signal);
// Read-only discovery is scoped to this mount, host cache and current provider/workspace.
const CANONICAL_AGENTS = new Set(["claude", "codex", "agy", "opencode", "cursor", "pi", "omp", "grok"]);
function normScopeAgent(a) {
if (typeof M.agentKey === "function") {
const k = M.agentKey(a);
if (k) return k;
}
const raw = String(a || "").trim().toLowerCase();
if (!raw) return "";
if (raw === "antigravity" || raw === "agy") return "agy";
if (raw === "claude code" || raw === "claude") return "claude";
if (raw === "cursor cli" || raw === "cursor") return "cursor";
if (raw === "open code" || raw === "opencode") return "opencode";
if (raw === "oh my pi" || raw === "oh-my-pi" || raw === "omp") return "omp";
if (raw === "grok cli" || raw === "grok-cli" || raw === "grok") return "grok";
return raw;
}
function currentBotSummary() {
return botSession ? opts.getBotSession?.() || null : null;
}
function effectiveLifecycle() {
const sum = currentBotSummary();
const sess = state.sessions?.get(sessionId);
return normLifecycle(
entry.botChatState?.lifecycle ||
entry.composerStatus?.lifecycle ||
sum?.lifecycle ||
sess?.lifecycle,
);
}
function effectiveEngineMode() {
const sum = currentBotSummary();
const sess = state.sessions?.get(sessionId);
return normEngineMode(
entry.botChatState?.engine_mode ||
entry.composerStatus?.engine_mode ||
sum?.engine_mode ||
sess?.engine_mode,
);
}
function isStructuredBot() {
if (!botSession) return false;
const em = effectiveEngineMode();
if (em) return em === "structured";
return (
effectiveLifecycle() !== "pty_takeover" &&
(capability("bots_structured") || capability("bots.structured.v1")) &&
CANONICAL_AGENTS.has(normScopeAgent(chatAgent()))
);
}
function isAtRestBot() {
if (!botSession) return false;
const lc = effectiveLifecycle();
if (lc === "at_rest") return true;
if (lc === "closed") return false;
const sum = currentBotSummary();
const sess = state.sessions?.get(sessionId);
const pid = sum?.pid ?? sess?.pid;
return pid === 0 && (effectiveEngineMode() === "structured" || (lc === "" && sum?.live === true && !sum?.last_error));
}
// This Home places messages itself, even mid-turn, so none waits in the app.
function sendsDirect() {
return capability("bots_parallel") && botSession && opts.isHomeSession?.() !== false && effectiveEngineMode() === "structured" && effectiveLifecycle() !== "pty_takeover";
}
function connUnsupported(flag) {
const gen = state.connection?.generation ?? true;
return flag !== undefined && flag !== null && flag === gen;
}
function hasStructuredBotCap() {
return Boolean(
capability("bots_structured") ||
capability("bots.structured.v1") ||
isStructuredBot() ||
isAtRestBot(),
);
}
function supportsStructuredBotActions() {
return Boolean(botSession && resolvedBotId && hasStructuredBotCap());
}
function isSheetPicker(p) {
return p?.kind === "models" || p?.kind === "agents" || p?.kind === "options";
}
function canSwitchBotAgent() {
return Boolean(
supportsStructuredBotActions() && !connUnsupported(entry.agentSwitchUnsupported),
);
}
function canSelectModelFor(agent, status, currentModel) {
const exitedBot = Boolean(botSession && isSessionExited()),
controllable = CANONICAL_AGENTS.has(normScopeAgent(agent)),
canBotModelFallback = Boolean(
(exitedBot || isAtRestBot() || isStructuredBot()) &&
typeof opts.loadBotModels === "function" &&
typeof opts.onPickBotModel === "function",
);
return Boolean(
agent &&
(canBotModelFallback ||
(capability("composer_models") &&
(controllable ||
!status ||
status.supported ||
status.model ||
status.model_label ||
currentModel))),
);
}
function isBotWorkingNow() {
const sess = state.sessions?.get(sessionId);
if (sess?.state === "Working") return true;
if (!botSession) return false;
return Boolean(
entry.botChatState?.working === true ||
currentBotSummary()?.working === true,
);
}
function activeStagedSwitch() {
const raw = entry.botChatState?.staged_switch || entry.stagedSwitch || entry.composerStatus?.staged_switch || null;
if (raw && typeof raw === "object") {
const aid = String(raw.agent_id || "").trim();
const mod = String(raw.model || "").trim();
const ml = String(raw.model_label || "").trim();
const eff = String(raw.effort || "").trim();
if (aid || mod || ml || eff) {
return { agentId: aid, model: mod, modelLabel: ml, effort: eff };
}
}
const sumStaged = String(currentBotSummary()?.staged_agent_id || "").trim();
if (sumStaged) return { agentId: sumStaged, model: "", modelLabel: "", effort: "" };
return null;
}
function switchToTerm() {
if (typeof onSwitchTerm !== "function") return;
if (opts.handlesTakeover) {
onSwitchTerm();
return;
}
const lc = effectiveLifecycle();
const needsTakeover = Boolean(
botSession &&
resolvedBotId &&
!connUnsupported(entry.takeoverUnsupported) &&
lc !== "pty_takeover" &&
lc !== "closed" &&
(isAtRestBot() || isStructuredBot()),
);
if (!needsTakeover) {
onSwitchTerm();
return;
}
const runTakeover = async (force) => {
let res;
try {
res = await ctx.rpc({
action: "bots.chat.takeover_terminal",
bot_id: resolvedBotId,
session_id: sessionId,
force,
});
} catch (err) {
if (disposed || ctx.signal?.aborted) return;
if (isUnsupportedStructuredAction(err)) {
entry.takeoverUnsupported = state.connection?.generation ?? true;
onSwitchTerm();
return;
}
if (!force && isTakeoverBusyError(err)) {
openTakeoverBusySheet();
return;
}
throw err;
}
if (disposed || ctx.signal?.aborted) return;
if (!force && res?.busy === true) {
openTakeoverBusySheet();
return;
}
if (entry.botChatState) {
entry.botChatState.lifecycle = "pty_takeover";
entry.botChatState.engine_mode = "pty";
}
onSwitchTerm();
};
const openTakeoverBusySheet = () => {
if (!ctx.sheet) return;
ctx.sheet(
t("Agent is still working"),
[],
t("Interrupt the active turn and switch to terminal?"),
(body) => {
const confirmBtn = button(
t("Interrupt and open terminal"),
() => {
ctx.closeSheet?.();
run(() => runTakeover(true));
},
"primary danger",
);
confirmBtn.dataset.forceTakeover = "true";
body.append(confirmBtn);
},
);
};
run(() => runTakeover(false));
}
function chatAgent() {
const sess = state.sessions?.get(sessionId);
const activeBotAgent = botSession
? entry.botChatState?.active_agent_id || currentBotSummary()?.active_agent_id || ""
: "";
return (
(activeBotAgent ? normScopeAgent(activeBotAgent) : "") ||
M.sessionAgent?.({
...sess,
...(entry.agent ? { agent: entry.agent } : {}),
}) ||
entry.agent ||
sess?.agent ||
""
);
}
function matchesChatAgent(observed) {
const cur = chatAgent();
if (!observed) return !cur;
if (observed === cur) return true;
const normObs = normScopeAgent(observed),
normCur = normScopeAgent(cur);
if (normObs && normObs === normCur) return true;
const custom = state.sessions?.get(sessionId)?.profile_id || normCur;
if (
custom &&
!CANONICAL_AGENTS.has(normScopeAgent(custom)) &&
CANONICAL_AGENTS.has(normObs)
) {
return true;
}
return false;
}
function ownsEntry() {
return (
state.chatCache === cacheMap &&
state.drafts === drafts &&
cacheMap.get(sessionId) === entry &&
(state.sessions?.has(sessionId) || !!botSession)
);
}
function active() {
if (disposed || ctx.signal?.aborted || !ownsEntry()) return false;
syncReadScope();
return true;
}
// Snapshot identity changes clear private paint immediately; transient read failures do not.
let pollQueued = false,
refreshPollQueued = false,
appliedTimer = null;
function syncReadScope() {
const sess = state.sessions?.get(sessionId);
if (!sess) return;
const sKey = ctx.sessionKey?.(sessionId) ?? sessionId,
normAgent = normScopeAgent(sess.agent),
groupKey = sess.groupKey || "",
provider = sess.provider || "",
accountId = sess.account_id || "",
profileId = sess.profile_id || "",
isCwdGroup = (g) => typeof g === "string" && g.startsWith("cwd:");
const key = JSON.stringify([
sKey,
normAgent,
groupKey,
provider,
accountId,
profileId,
]);
if (entry.readScope === key) return;
const changed = entry.readScope !== undefined;
const wasSynthetic = !!entry.readScopeSynthetic;
const prevKey = entry.readScopeSessionKey;
const prevAgent = entry.readScopeAgent || "";
const prevGroup = entry.readScopeGroup || "";
const prevProvider = entry.readScopeProvider || "";
const prevAccount = entry.readScopeAccount || "";
const prevProfile = entry.readScopeProfile || "";
entry.readScope = key;
entry.readScopeSynthetic = !!sess._synthetic;
entry.readScopeSessionKey = sKey;
entry.readScopeAgent = normAgent || prevAgent;
entry.readScopeGroup = groupKey || prevGroup;
entry.readScopeProvider = provider || prevProvider;
entry.readScopeAccount = accountId || prevAccount;
entry.readScopeProfile = profileId || prevProfile;
if (!changed) return;
const sameSession = prevKey === sKey,
entryAgent = normScopeAgent(entry.agent),
compatibleAgent =
(!prevAgent || !normAgent || prevAgent === normAgent) &&
(!entryAgent || !normAgent || entryAgent === normAgent),
compatibleGroup =
prevGroup === groupKey ||
(isCwdGroup(prevGroup) && isCwdGroup(groupKey)) ||
(!!botSession && (!prevGroup || !groupKey || prevGroup.startsWith("bot:") !== groupKey.startsWith("bot:"))),
compatibleMeta =
(!prevProvider || !provider || prevProvider === provider) &&
(!prevAccount || !accountId || prevAccount === accountId) &&
(!prevProfile || !profileId || prevProfile === profileId);
if (
(wasSynthetic && !sess._synthetic && compatibleAgent) ||
(sameSession && compatibleAgent && compatibleGroup && compatibleMeta)
) {
if (inFlight && !entry.loaded && !entry.items.length) {
refreshLatest = true;
refreshPollQueued = true;
}
return;
}
earlierEpoch++;
earlierQueued = false;
failedEarlier = false;
autoBlocked = null;
resetHistory = false;
refreshLatest = true;
entry.latestRecovery = false;
clearTranscript();
entry.offset = 0;
entry.generation = "";
entry.initialized = false;
entry.loaded = false;
entry.progress = null;
lastSuccess = entry.lastSuccess = 0;
failures = 0;
pollStatus.hidden = true;
following = true;
subscribed = false;
subscribedOffset = null;
subscribedConn = null;
renderItems();
syncChatSubscription();
if (!inFlight) pollNow();
}
function requestLatest() {
refreshLatest = true;
resetHistory = true;
entry.latestRecovery = true;
latestBtn.hidden = false;
history.hidden = false;
}
function isSessionExited() {
if (isAtRestBot()) return false;
const lc = effectiveLifecycle();
if (botSession && (lc === "live" || lc === "pty_takeover")) {
const sess = state.sessions?.get(sessionId);
if (!sess?.agent_exited && !sess?.exited) return false;
}
const sess = state.sessions?.get(sessionId);
return Boolean(
opts.isSessionExited?.() ||
sess?.exited ||
(botSession && sess?.agent_exited),
);
}
function scope() {
const sess = state.sessions?.get(sessionId),
agent = chatAgent(),
canon = normScopeAgent(agent || sess?.agent || ""),
profile = sess?.profile_id || "",
cmdCtx = sess?.command_context ?? "",
fg = canon || profile || cmdCtx ? "" : sess?.foreground || "",
key = JSON.stringify([
agent,
sess?.agent || "",
fg,
sess?.cwd || "",
sess?.groupKey || "",
sess?.provider || "",
sess?.account_id || "",
profile,
cmdCtx,
]);
// A scope epoch also fences A → B → A account/profile switches while a read/change is pending.
if (entry.composerScope !== key) {
const prevSynth = !!entry.composerScopeSynthetic,
curSynth = !!sess?._synthetic,
prevNormAgent = entry.composerScopeAgent || "",
compatibleAgent = !prevNormAgent || !canon || prevNormAgent === canon,
syntheticHydration =
entry.composerScope !== undefined &&
prevSynth &&
!curSynth &&
compatibleAgent &&
(!entry.composerScopeProvider || entry.composerScopeProvider === (sess?.provider || "")) &&
(!entry.composerScopeAccount || entry.composerScopeAccount === (sess?.account_id || "")) &&
(!entry.composerScopeProfile || entry.composerScopeProfile === profile);
entry.composerScope = key;
entry.composerScopeSynthetic = curSynth;
entry.composerScopeAgent = canon;
entry.composerScopeProvider = sess?.provider || "";
entry.composerScopeAccount = sess?.account_id || "";
entry.composerScopeProfile = profile;
if (!syntheticHydration) {
entry.composerEpoch = (entry.composerEpoch || 0) + 1;
entry.composerStableKey = key;
entry.model = null;
entry.composerStatus = null;
entry.composerStatusAt = 0;
entry.composerProbes = 0;
statusFlight = null;
clearStatusRetry();
discovery.clear();
discovering.clear();
closeSuggestions();
}
}
return `${entry.composerEpoch}:${entry.composerStableKey ?? entry.composerScope}`;
}
function capability(name) {
return state.snapshot?.capabilities?.[name] === true;
}
const discovery = new Map(),
discovering = new Map();
let suggestVersion = 0,
suggestTimer = null,
picker = null,
choices = [],
choiceIndex = 0;
function clampSuggestionsHeight() {
if (!suggestions?.style) return;
if (suggestions.hidden || isSheetPicker(picker)) {
suggestions.style.maxHeight = "";
return;
}
const composerTop = composer.getBoundingClientRect?.().top;
const visibleTop = globalThis.MkKeyboard?.offsetTop?.() || globalThis.visualViewport?.offsetTop || 0;
if (typeof composerTop === "number" && Number.isFinite(composerTop) && composerTop > 0) {
const maxH = Math.max(120, Math.min(368, Math.floor(composerTop - visibleTop - 16)));
suggestions.style.maxHeight = `${maxH}px`;
} else {
suggestions.style.maxHeight = "";
}
}
function closeSuggestions() {
suggestVersion++;
clearTimeout(suggestTimer);
suggestTimer = null;
picker = null;
choices = [];
delete suggestions.dataset.kind;
delete suggestions.dataset.pending;
if (suggestions.style) suggestions.style.maxHeight = "";
if (modelDialog.open && typeof modelDialog.close === "function")
modelDialog.close();
suggestions.hidden = true;
input.setAttribute("aria-expanded", "false");
input.setAttribute("aria-activedescendant", "");
syncProcessToggleButton();
syncJumpButton();
}
function paintChoices(items, message, preserveSelection = false) {
const isOptions = picker?.kind === "options",
isModels = picker?.kind === "models",
isAgents = picker?.kind === "agents",
isSheet = isOptions || isModels || isAgents;
const prevItem = !isSheet && preserveSelection ? choices[choiceIndex] : null;
choices = items;
if (isSheet) {
choiceIndex = Math.max(0, items.findIndex((i) => i.current));
} else if (prevItem) {
const kept = items.findIndex(
(i) => i.source === prevItem.source && i.text === prevItem.text && i.label === prevItem.label,
);
choiceIndex = kept >= 0 ? kept : 0;
} else {
choiceIndex = 0;
}
const keepModelDialog =
isSheet &&
(modelDialog.parentNode === suggestions ||
modelDialog.parentElement === suggestions);
if (!keepModelDialog) suggestions.replaceChildren();
choiceList.replaceChildren();
suggestions.hidden = false;
if (isSheet) suggestions.dataset.kind = picker.kind;
else delete suggestions.dataset.kind;
const head = el("div", undefined, "chat-actions"),
close = button(
t(isSheet ? "Done" : "Close suggestions"),
() => {
closeSuggestions();
if (isSheet) focusInputIfDesktop();
else input.focus?.();
},
isSheet ? "ghost small chat-model-done" : "ghost small",
);
close.type = "button";
const titleEl = el(
"span",
t(
isOptions
? "Chat options"
: isAgents
? "Switch agent"
: isModels
? "Model"
: picker?.kind === "files"
? items.some((i) => i.source === "bot")
? "Bot mentions"
: "Workspace files"
: "Commands and skills",
),
isSheet ? "chat-model-title" : "muted",
);
if (isSheet && picker?.fromOptions) {
head.classList?.add?.("has-back");
const backBtn = button(
"",
() => {
if (!suggestions.dataset.pending) openChatOptions({ keepDialog: true });
},
"ghost small chat-sheet-back",
);
backBtn.type = "button";
backBtn.dataset.sheetBack = "true";
backBtn.setAttribute("aria-label", t("Back"));
const backGlyph = svgIcon("chevronLeft");
if (backGlyph) backBtn.append(backGlyph);
backBtn.append(el("span", t("Back")));
head.append(backBtn, titleEl, close);
} else {
head.append(titleEl, close);
}
input.setAttribute("aria-expanded", "true");
let row = null,
group;
for (const [index, item] of items.entries()) {
if (item.group !== group) {
group = item.group;
row = el(
"div",
undefined,
group === "options"
? "chat-model-group chat-options-group"
: group === "models" || group === "agents"
? "chat-model-group"
: group === "efforts"
? "chat-effort-segment"
: "chat-composer-chips",
);
if (group === "efforts") {
row.setAttribute("role", "group");
row.setAttribute("aria-label", t("Reasoning Effort"));
choiceList.append(
el("span", t("Reasoning Effort"), "muted chat-composer-section"),
);
}
choiceList.append(row);
}
const cls =
group === "options"
? "ghost chat-composer-chip chat-model-row chat-option-nav-row"
: group === "agents"
? "ghost chat-composer-chip chat-model-row chat-agent-row"
: group === "models"
? "ghost chat-composer-chip chat-model-row"
: group === "efforts"
? "ghost chat-composer-chip chat-effort-option"
: group
? "ghost chat-composer-chip"
: "ghost chat-composer-option";
const node = button("", () => selectChoice(index), cls);
if (item.current) node.setAttribute("aria-current", "true");
node.type = "button";
node.tabIndex = -1;
node.id = `chat-option-${sessionId}-${index}`;
node.setAttribute("role", "option");
if (group === "options") {
node.dataset.optionRow = item.id;
node.append(el("span", item.label, "chat-composer-option-label"));
const valWrap = el("span", undefined, "chat-option-row-value");
if (item.agentKey && typeof agentIcon === "function") {
const iconNode = agentIcon(item.agentKey, { el, icon: ctx.icon });
if (iconNode) {
const iconWrap = el("span", undefined, "chat-option-agent-icon");
iconWrap.append(iconNode);
valWrap.append(iconWrap);
}
}
if (item.value) valWrap.append(el("span", item.value, "chat-option-value-text muted"));
const chev = el("span", undefined, "chat-option-chevron");
chev.setAttribute("aria-hidden", "true");
const chevGlyph = svgIcon("chevronRight");
if (chevGlyph) chev.append(chevGlyph);
else chev.textContent = "›";
valWrap.append(chev);
node.append(valWrap);
} else if (group === "agents") {
const main = el("span", undefined, "chat-agent-row-main");
const iconNode = typeof agentIcon === "function" ? agentIcon(item.id, { el, icon: ctx.icon }) : null;
if (iconNode) {
const iconWrap = el("span", undefined, "chat-option-agent-icon");
iconWrap.append(iconNode);
main.append(iconWrap);
}
main.append(el("span", item.label, "chat-composer-option-label"));
node.append(main);
if (item.detail) node.append(el("span", item.detail, "muted"));
} else {
node.append(el("span", item.label, "chat-composer-option-label"));
if (item.detail) node.append(el("span", item.detail, "muted"));
if (item.badge) node.append(el("span", item.badge, item.paused ? "chat-choice-badge is-paused" : "chat-choice-badge"));
}
if ((group === "models" || group === "agents") && item.current) {
const check = el("span", undefined, "chat-model-check");
check.setAttribute("aria-hidden", "true");
const glyph = svgIcon("check");
if (glyph) check.append(glyph);
else check.textContent = "✓";
node.append(check);
}
if (!isSheet) node.addEventListener("pointerdown", (event) => event.preventDefault());
(group ? row : choiceList).append(node);
item.node = node;
}
if (isSheet) {
if (suggestions.style) suggestions.style.maxHeight = "";
modelDialog.setAttribute("aria-label", t(isOptions ? "Chat options" : isAgents ? "Switch agent" : "Model"));
modelDialog.replaceChildren(el("div", undefined, "sheet-handle"), head);
if (items.length) {
modelDialog.append(choiceList);
if (message) modelDialog.append(el("p", message, "muted chat-picker-note"));
} else {
if (message) modelDialog.append(el("p", message, "muted chat-picker-note"));
modelDialog.append(choiceList);
}
if (!keepModelDialog) suggestions.append(modelDialog);
if (!modelDialog.open && typeof modelDialog.showModal === "function")
modelDialog.showModal();
} else {
if (modelDialog.open && typeof modelDialog.close === "function")
modelDialog.close();
suggestions.append(head);
if (message) suggestions.append(el("p", message, "muted"));
suggestions.append(choiceList);
clampSuggestionsHeight();
}
markChoice();
syncProcessToggleButton();
syncJumpButton();
}
function markChoice() {
for (const [i, item] of choices.entries())
item.node.setAttribute("aria-selected", String(i === choiceIndex));
input.setAttribute(
"aria-activedescendant",
choices[choiceIndex]?.node.id || "",
);
if (!(isSheetPicker(picker) && suggestions.dataset.pending)) {
choices[choiceIndex]?.node.scrollIntoView?.({ block: "nearest", inline: "nearest" });
}
}
async function discover(action, query = "") {
const context = scope(),
key = `${context}\n${action}\n${query}`,
cached = discovery.get(key);
if (
action !== "composer_models" &&
cached &&
Date.now() - cached.at < 30000
)
return cached.data;
let request = discovering.get(key);
if (!request) {
request = ctx.rpc({
action,
session: sessionId,
...(action === "mention_files" ? { query } : {}),
});
discovering.set(key, request);
}
let data;
try {
data = await request;
} finally {
if (discovering.get(key) === request) discovering.delete(key);
}
if (active() && scope() === context && action !== "composer_models" && (action !== "command_catalog" || (data?.supported !== false && data?.items?.length))) {
discovery.set(key, { at: Date.now(), data });
while (discovery.size > 20)
discovery.delete(discovery.keys().next().value);
}
return data;
}
function trigger() {
const end =
typeof input.selectionStart === "number"
? input.selectionStart
: input.value.length;
if (typeof input.selectionEnd === "number" && input.selectionEnd !== end)
return null;
const before = input.value.slice(0, end),
slash = before.match(/^\/([^\s]*)$/),
mention = before.match(/(?:^|\s)@([^\s@]*)$/);
if (slash) return { kind: "commands", query: slash[1], start: 0, end };
if (mention)
return {
kind: "files",
query: mention[1],
start: end - mention[1].length - 1,
end,
};
return null;
}
function botMentionCandidates(query) {
const curBot = typeof opts.getBot === "function" ? opts.getBot() : null;
if (!curBot?.can_orchestrate_bots) return [];
const list = typeof opts.getBots === "function" ? opts.getBots() : [];
if (!Array.isArray(list) || !list.length) return [];
const q = String(query || "").trim().toLocaleLowerCase();
if (q.includes("..")) return [];
const selfId = String(curBot.id || opts.botId || "");
const ranked = [];
for (const b of list) {
if (!b || !b.id || String(b.id) === selfId) continue;
const name = String(b.name || b.slug || "").trim();
const slug = String(b.slug || "").trim();
const nameL = name.toLocaleLowerCase();
const slugL = slug.toLocaleLowerCase();
const rank = !q ? 0 : nameL === q || slugL === q ? 0 : nameL.startsWith(q) || slugL.startsWith(q) ? 1 : nameL.includes(q) || slugL.includes(q) ? 2 : -1;
if (rank < 0) continue;
const paused = Boolean(b.paused);
const cleanName = name.replace(/[\r\n\x00-\x1f\x7f]/g, "").trim() || slug;
ranked.push({
rank,
pausedRank: paused ? 1 : 0,
key: nameL,
item: {
label: name,
detail: slug ? `@${slug}` : "",
text: `@${cleanName}`,
source: "bot",
paused,
badge: t(paused ? "Paused" : "Bot"),
},
});
}
ranked.sort((a, b) => a.rank - b.rank || a.pausedRank - b.pausedRank || a.key.localeCompare(b.key));
return ranked.slice(0, 80).map((x) => x.item);
}
function suggest() {
closeSuggestions();
if (!active() || composing || !visible) return;
const token = trigger();
if (!token) return;
const action =
token.kind === "commands" ? "command_catalog" : "mention_files";
const structuredSlashFallback =
token.kind === "commands" && supportsStructuredBotActions();
const canBotMention =
token.kind === "files" && Boolean(typeof opts.getBot === "function" && opts.getBot()?.can_orchestrate_bots);
if (!capability(action) && !structuredSlashFallback && !canBotMention) return;
const context = scope(),
version = suggestVersion,
draft = input.value;
picker = { ...token, scope: context };
const botHits = canBotMention ? botMentionCandidates(token.query) : [];
if (!capability(action) && token.kind === "files") {
paintChoices(botHits, botHits.length ? undefined : t("No matches"));
return;
}
paintChoices(botHits, botHits.length ? undefined : t("Searching…"));
const load = async () => {
try {
if (
!active() ||
version !== suggestVersion ||
context !== scope() ||
draft !== input.value
)
return;
const data = capability(action)
? await discover(
action,
token.kind === "files" ? token.query : "",
).catch((err) => (structuredSlashFallback || canBotMention ? { items: [] } : Promise.reject(err)))
: { items: [] };
if (
!active() ||
version !== suggestVersion ||
context !== scope() ||
draft !== input.value
)
return;
let items;
if (token.kind === "commands") {
const query = token.query.toLocaleLowerCase();
const rawCmds = Array.isArray(data?.items) ? data.items.slice() : [];
const hasCmd = (cmd) => rawCmds.some((it) => String(it?.text || "").trim().toLowerCase() === cmd);
if (structuredSlashFallback && !hasCmd("/clear")) {
rawCmds.unshift({
name: "clear",
text: "/clear",
kind: "Command",
scope: "Built-in",
description: "Clear the conversation and start fresh",
});
}
if (!hasCmd("/effort") && (hasCmd("/model") || typeof opts.loadBotModels === "function")) {
rawCmds.push({
name: "effort",
text: "/effort",
kind: "Command",
scope: "Built-in",
description: "Set reasoning effort level",
});
}
if (!hasCmd("/new") && (hasCmd("/clear") || typeof opts.clearBotContext === "function")) {
rawCmds.push({
name: "new",
text: "/new",
kind: "Command",
scope: "Built-in",
description: "Start a new conversation",
});
}
const validCmds = rawCmds.filter(
(item) => typeof item.text === "string" && !/[\r\n\x00-\x1f\x7f]/.test(item.text),
);
let matched;
if (!query) {
matched = validCmds;
} else {
const prefixHits = [], containsHits = [], descHits = [];
for (const item of validCmds) {
const nm = String(item.name || item.text.replace(/^\//, "")).toLocaleLowerCase();
const tx = item.text.toLocaleLowerCase();
if (nm.startsWith(query) || tx.startsWith("/" + query)) prefixHits.push(item);
else if (nm.includes(query) || tx.includes(query)) containsHits.push(item);
else {
const desc = (item.description ? t(item.description) : "").toLocaleLowerCase();
if (query.length >= 3 && desc.includes(query)) descHits.push(item);
}
}
matched = prefixHits.length || containsHits.length ? [...prefixHits, ...containsHits] : descHits;
}
items = matched
.slice(0, 80)
.map((item) => ({
label: item.text,
detail: [
t(item.kind || "Command"),
item.description ? t(item.description) : "",
]
.filter(Boolean)
.join(" · "),
text: item.text,
}));
if (query && !items.length) {
closeSuggestions();
return;
}
} else {
const fileItems = (data?.items || [])
.filter(
(item) =>
typeof item.path === "string" &&
item.path &&
!/^(?:[\/\\]|[a-z]:)/i.test(item.path) &&
!item.path.split(/[\/\\]/).includes("..") &&
!/[\x00-\x1f\x7f]/.test(item.path),
)
.slice(0, 80)
.map((item) => ({
label: item.path,
detail: t("Insert file path as text"),
text: JSON.stringify(item.path),
}));
items = botHits.length ? [...botHits, ...fileItems] : fileItems;
}
paintChoices(
items,
!items.length
? t("No matches")
: data.truncated
? t("More results available. Keep typing.")
: undefined,
token.kind === "files",
);
} catch (error) {
if (active() && version === suggestVersion && context === scope())
paintChoices([], t("Search unavailable. Try again."));
}
};
if (token.kind === "files") suggestTimer = setTimeout(load, 150);
else load();
}
function selectEffortChoice(choice, token) {
const agent = chatAgent();
const activeModelId =
modelSheetState?.activeModelId ||
entry.model?.id ||
entry.composerStatus?.model ||
null;
const footerUncertain = !entry.composerStatus?.model || !entry.bound;
if (
!token.botFallback &&
(agent === "agy" || agent === "codex") &&
activeModelId &&
footerUncertain
) {
const activeModelChoice =
modelSheetState?.models?.find((m) => m.id === activeModelId) ||
{ id: activeModelId, label: entry.model?.label || activeModelId };
applyModel(activeModelChoice, choice.id, { effortOnly: true });
return;
}
applyModel(null, choice.id, {
modelHint: activeModelId,
sendModelHint: footerUncertain,
botFallback: Boolean(token.botFallback),
});
}
function selectChoice(index) {
const choice = choices[index],
token = picker;
if (!choice || !token || !active() || composing) return;
if (token.scope !== scope()) {
closeSuggestions();
return;
}
if (token.kind === "options") {
if (choice.group === "options") {
if (choice.id === "agent") chooseAgent({ fromOptions: true });
else if (choice.id === "model") chooseModel({ fromOptions: true });
return;
}
if (choice.group === "efforts") {
selectEffortChoice(choice, token);
return;
}
}
if (token.kind === "agents") {
applyAgentSwitch(choice);
return;
}
if (token.kind === "models") {
if (choice.group === "efforts") {
selectEffortChoice(choice, token);
return;
}
const effort =
modelSheetState?.activeEffort || entry.composerStatus?.effort;
const modelEffort = chatAgent() === "claude"
? undefined
: choice.efforts?.length === 1
? choice.efforts[0]
: choice.efforts?.includes(effort)
? effort
: undefined;
applyModel(choice, modelEffort, { botFallback: Boolean(token.botFallback) }); return;
}
const current = trigger();
if (
!current ||
current.start !== token.start ||
current.end !== token.end ||
current.kind !== token.kind ||
current.query !== token.query
) {
closeSuggestions();
return;
}
if ((choice.text === "/model" || choice.text === "/effort") && (capability("composer_models") || typeof opts.loadBotModels === "function")) {
openModelCommand(token.start, token.end);
return;
}
if (
(choice.text === "/clear" || (choice.text === "/new" && typeof opts.clearBotContext === "function")) &&
!currentAttachments().length &&
!input.value.slice(0, token.start).trim() &&
!input.value.slice(token.end).trim()
) {
closeSuggestions();
entry.draftVersion = (entry.draftVersion || 0) + 1;
input.value = "";
drafts.delete(sessionId);
saveDrafts();
sizeInput();
dispatchPrompt({ text: choice.text, photos: [], steer: false, fromDraft: true });
return;
}
const before = input.value.slice(0, token.start),
after = input.value.slice(token.end),
lead = token.start > 0 && !/\s$/.test(before) ? " " : "",
trail = /^\s/.test(after) ? "" : " ";
input.selectionStart = token.start;
input.selectionEnd = token.end;
insertText(lead + choice.text + trail);
}
input.setAttribute("aria-controls", choiceList.id);
input.setAttribute("aria-haspopup", "listbox");
input.setAttribute("aria-autocomplete", "list");
input.setAttribute("aria-expanded", "false");
input.addEventListener("click", () => {
globalThis.MkKeyboard?.sync?.();
if (!isSheetPicker(picker)) suggest();
});
input.addEventListener("keydown", (event) => {
const modEnterDuringHangul = Boolean(
(event.metaKey || event.ctrlKey) &&
(event.key === "Enter" || event.keyCode === 13) &&
(composing || event.isComposing) &&
/[ㄱ-ㅣ가-힣]/.test(input.value || ""),
);
if (!modEnterDuringHangul && isImeEnterEvent(event, compositionEndedAt, composing)) return;
if (modEnterDuringHangul) {
composing = false;
compositionEndedAt = Date.now();
}
if (event.key !== "Enter") compositionEndedAt = 0;
if (!suggestions.hidden) {
if (event.key === "Escape") {
event.preventDefault();
event.stopPropagation();
closeSuggestions();
return;
} else if (
(event.key === "ArrowDown" || event.key === "ArrowUp") &&
choices.length
) {
event.preventDefault();
event.stopPropagation();
choiceIndex =
(choiceIndex + (event.key === "ArrowDown" ? 1 : choices.length - 1)) %
choices.length;
markChoice();
return;
} else if (
(event.key === "Enter" || event.key === "Tab") &&
choices.length
) {
event.preventDefault();
event.stopPropagation();
selectChoice(choiceIndex);
return;
} else if (event.key === "Enter" && !choices.length) {
closeSuggestions();
} else {
return;
}
}
if (event.key === "Enter") {
const modSubmit = Boolean(event.metaKey || event.ctrlKey),
plainEnter = !event.shiftKey && !event.altKey && !modSubmit,
desktopPointer =
typeof globalThis.matchMedia !== "function" ||
!globalThis.matchMedia("(pointer: coarse)")?.matches;
if (modSubmit && isWorkingSession()) {
if (input.value.trim() || currentAttachments().length) {
event.preventDefault();
dispatchPrompt({
text: input.value,
photos: currentAttachments(),
steer: true,
fromDraft: true,
});
}
return;
}
if (modSubmit || (plainEnter && desktopPointer)) {
event.preventDefault();
if (typeof composer.requestSubmit === "function")
composer.requestSubmit();
else
composer.dispatchEvent(new Event("submit", { cancelable: true }));
}
}
});
function openModelCommand(start, end) {
input.value = input.value.slice(0, start) + input.value.slice(end);
input.selectionStart = input.selectionEnd = start;
entry.draftVersion = (entry.draftVersion || 0) + 1;
input.value
? drafts.set(sessionId, input.value)
: drafts.delete(sessionId);
saveDrafts();
sizeInput();
syncWorkingControls();
chooseModel();
}
function availableBotAgents() {
const snapshotAgents =
opts.getBotAgents?.() || state.snapshot?.agents || [];
const base = [
{ id: "claude", name: "Claude Code" },
{ id: "codex", name: "Codex" },
{ id: "agy", name: "Antigravity" },
{ id: "opencode", name: "OpenCode" },
{ id: "cursor", name: "Cursor CLI" },
{ id: "pi", name: "Pi" },
{ id: "omp", name: "OMP" },
{ id: "grok", name: "Grok" },
];
const list = [],
seen = new Set();
for (const item of [...snapshotAgents, ...base]) {
const id = normScopeAgent(item?.id);
if (!id || seen.has(id)) continue;
seen.add(id);
list.push({ id, name: item.name || agentName(id) || id });
}
const cur = normScopeAgent(chatAgent());
if (cur && !seen.has(cur)) list.unshift({ id: cur, name: agentName(cur) || cur });
return list;
}
function currentComposerMeta() {
const context = scope(),
agent = chatAgent(),
botMeta = botSession ? opts.getBotModel?.() || null : null,
botState = botSession ? entry.botChatState : null,
status = matchesChatAgent(entry.composerStatus?.agent) ? entry.composerStatus : null,
currentEntryModel = entry.model?.agent === agent && entry.model.scope === context ? entry.model : null,
currentModel = currentEntryModel?.label || null,
useBotFallback = !currentModel && !status?.model_label && !status?.model,
observedModel =
currentModel ||
status?.model_label ||
status?.model ||
botState?.model ||
botMeta?.label ||
botMeta?.model ||
null,
observedEffort =
currentEntryModel?.effort ||
status?.effort ||
botState?.effort ||
(useBotFallback ? botMeta?.effort : null) ||
null;
return { context, agent, botMeta, botState, status, currentEntryModel, currentModel, observedModel, observedEffort };
}
function currentAvailableEfforts(meta) {
const context = meta.context,
status = meta.status,
activeModelId =
(modelSheetState?.context === context ? modelSheetState.activeModelId : null) ||
meta.currentEntryModel?.id ||
status?.model ||
meta.botState?.model ||
meta.botMeta?.model ||
null;
let rawEfforts = [];
if (modelSheetState?.context === context && modelSheetState.effortSupported) {
const activeItem = modelSheetState.models?.find((m) => m.id === activeModelId);
rawEfforts = activeItem?.efforts?.length ? activeItem.efforts : modelSheetState.statusEfforts || [];
} else if (status?.effort_supported || status?.efforts?.length || status?.models?.length) {
const modelMatch = status?.models?.find((m) => m.id === activeModelId);
rawEfforts = modelMatch?.efforts?.length ? modelMatch.efforts : status?.efforts || [];
} else if (entry.modelChoices?.scope === context) {
rawEfforts = (entry.modelChoices.items || []).filter((i) => i.group === "efforts").map((i) => i.id);
}
return sortEfforts(rawEfforts);
}
function onTapUnifiedPill() {
if (!active() || entry.modelPending || entry.agentSwitchPending) return;
if (isSheetPicker(picker)) {
closeSuggestions();
return;
}
if (canSwitchBotAgent()) {
openChatOptions();
} else {
chooseModel();
}
}
function botAgentLabel(id) {
const key = normScopeAgent(id);
return (key && availableBotAgents().find((a) => a.id === key)?.name) || agentName(key || id) || "";
}
function openChatOptions(sheetOpts = {}) {
if (!active() || entry.modelPending || entry.agentSwitchPending || !canSwitchBotAgent()) return;
const keepDialog = Boolean(sheetOpts.keepDialog);
if (!keepDialog && isSheetPicker(picker)) {
closeSuggestions();
return;
}
if (keepDialog) {
suggestVersion++;
clearTimeout(suggestTimer);
suggestTimer = null;
delete suggestions.dataset.pending;
} else {
closeSuggestions();
globalThis.document?.activeElement?.blur?.();
}
const meta = currentComposerMeta(),
context = meta.context,
version = suggestVersion,
curAgentKey = normScopeAgent(meta.agent),
staged = activeStagedSwitch(),
stagedAgentKey = staged?.agentId ? normScopeAgent(staged.agentId) : "",
displayAgentKey = stagedAgentKey || curAgentKey,
agentDisplay = botAgentLabel(displayAgentKey) || t("Agent"),
agentStaged = Boolean(stagedAgentKey && stagedAgentKey !== curAgentKey),
canPickModel = canSelectModelFor(meta.agent, meta.status, meta.currentModel),
stagedModelRaw = staged?.modelLabel || staged?.model || null,
modelRaw = stagedModelRaw || (agentStaged ? null : meta.observedModel),
modelDisplay = modelRaw ? fullModel(modelRaw) : "",
modelStaged = Boolean(stagedModelRaw && !agentStaged),
efforts = canPickModel && !agentStaged ? currentAvailableEfforts(meta) : [],
activeEffort = (staged && !agentStaged ? staged.effort : null) || meta.observedEffort || null,
canBotModelFallback = Boolean(
botSession &&
typeof opts.loadBotModels === "function" &&
typeof opts.onPickBotModel === "function",
),
useBotFallback = Boolean(
canBotModelFallback &&
(isSessionExited() || (isAtRestBot() && !capability("composer_models")) || !capability("composer_models")),
);
const items = [
{
id: "agent",
group: "options",
label: t("Agent"),
agentKey: displayAgentKey,
value: agentStaged ? `${agentDisplay} · ${t("Next turn")}` : agentDisplay,
},
];
if (canPickModel) {
items.push({
id: "model",
group: "options",
label: t("Model"),
value: modelDisplay ? (modelStaged ? `${modelDisplay} · ${t("Next turn")}` : modelDisplay) : "",
});
}
if (canPickModel && efforts.length > 1) {
for (const eff of efforts) {
items.push({
id: eff,
group: "efforts",
current: eff === activeEffort,
label: t(EFFORT_LABELS.get(eff) || eff),
});
}
}
picker = { kind: "options", scope: context, botFallback: useBotFallback };
paintChoices(items);
if (canPickModel && !agentStaged && efforts.length <= 1 && capability("chat_composer") && !meta.status && state.connection?.phase === "ready") {
refreshStatus(false)
.then(() => {
if (active() && picker?.kind === "options" && suggestVersion === version && scope() === context && !suggestions.hidden) {
const nextEfforts = currentAvailableEfforts(currentComposerMeta());
if (nextEfforts.length > 1) openChatOptions({ keepDialog: true });
}
})
.catch(() => {});
}
}
function chooseAgent(sheetOpts = {}) {
if (!active() || entry.agentSwitchPending || !canSwitchBotAgent())
return;
const fromOptions = Boolean(sheetOpts?.fromOptions);
if (!fromOptions && picker?.kind === "agents") {
closeSuggestions();
return;
}
if (fromOptions) {
suggestVersion++;
clearTimeout(suggestTimer);
suggestTimer = null;
delete suggestions.dataset.pending;
} else {
closeSuggestions();
globalThis.document?.activeElement?.blur?.();
}
const context = scope(),
cur = normScopeAgent(chatAgent()),
staged = activeStagedSwitch(),
stagedAgent = staged?.agentId ? normScopeAgent(staged.agentId) : "";
const items = availableBotAgents().map((a) => ({
id: a.id,
group: "agents",
current: a.id === cur,
label: a.name,
detail: stagedAgent && stagedAgent === a.id && a.id !== cur ? t("Next turn") : "",
}));
picker = { kind: "agents", scope: context, fromOptions };
paintChoices(items);
}
async function applyAgentSwitch(choice) {
if (!choice?.id || !active() || !resolvedBotId || entry.agentSwitchPending || state.connection?.phase !== "ready")
return;
const cur = normScopeAgent(chatAgent());
const staged = activeStagedSwitch();
if (choice.id === cur && (!staged || normScopeAgent(staged.agentId) === cur)) {
closeSuggestions();
return;
}
const context = scope(),
version = suggestVersion;
entry.agentSwitchPending = true;
if (picker?.kind === "agents" && !suggestions.hidden) {
suggestions.dataset.pending = "true";
for (const item of choices) {
if (item.node) item.node.disabled = true;
}
}
syncAgent();
try {
const payload = {
action: "bots.chat.switch_agent",
bot_id: resolvedBotId,
session_id: sessionId,
target_agent_id: choice.id,
...(choice.model ? { model: choice.model } : {}),
...(choice.effort ? { effort: choice.effort } : {}),
...(choice.permission_mode ? { permission_mode: choice.permission_mode } : {}),
};
const res = await ctx.rpc(payload);
if (!ownsEntry() || disposed) return;
if (res?.staged === true || res?.staged_switch) {
entry.stagedSwitch = res.staged_switch || {
agent_id: choice.id,
model: res.model || choice.model || null,
effort: res.effort || choice.effort || null,
model_label: res.model_label || null,
};
if (entry.botChatState) entry.botChatState.staged_switch = entry.stagedSwitch;
if (active() && version === suggestVersion) closeSuggestions();
syncAgent();
ctx.toast?.(t("Switch staged for next turn"));
opts.onBotAgentSwitched?.({ agentId: choice.id, staged: true, res });
refreshBotChatState(true).catch(() => {});
} else {
const nextAgent = normScopeAgent(res?.active_agent_id || choice.id) || choice.id;
entry.stagedSwitch = null;
entry.agent = nextAgent;
entry.model = null;
entry.modelChoices = null;
entry.composerStatus = null;
entry.composerStatusAt = 0;
discovery.clear();
if (entry.botChatState) {
entry.botChatState.active_agent_id = nextAgent;
entry.botChatState.staged_switch = null;
entry.botChatState.engine_mode =
res?.engine_mode ||
(CANONICAL_AGENTS.has(nextAgent) ? "structured" : entry.botChatState.engine_mode);
if (res?.lifecycle) entry.botChatState.lifecycle = res.lifecycle;
}
const sess = state.sessions?.get(sessionId);
if (sess) sess.agent = nextAgent;
if (active() && version === suggestVersion) closeSuggestions();
syncAgent();
ctx.toast?.(t("Switched to {0}", agentName(nextAgent)));
opts.onBotAgentSwitched?.({ agentId: nextAgent, staged: false, res });
pollNow().catch(() => {});
refreshBotChatState(true).catch(() => {});
refreshStatus(true).catch(() => {});
}
} catch (err) {
if (isUnsupportedStructuredAction(err)) {
entry.agentSwitchUnsupported = state.connection?.generation ?? true;
if (active() && version === suggestVersion) closeSuggestions();
syncAgent();
ctx.toast?.(t("Agent switching requires a newer desktop version."));
} else if (active() && version === suggestVersion && scope() === context) {
const msg = cleanRpcError(err, t) || t("Could not switch agent");
paintModelSheetError(msg);
}
} finally {
delete suggestions.dataset.pending;
entry.agentSwitchPending = false;
if (!disposed) syncAgent();
}
}
async function clearBotContext() {
if (!active() || !resolvedBotId || state.connection?.phase !== "ready")
return { unsupported: true };
if (connUnsupported(entry.botClearUnsupported)) return { unsupported: true };
let res;
try {
res = await ctx.rpc({
action: "bots.chat.clear",
bot_id: resolvedBotId,
session_id: sessionId,
});
} catch (err) {
if (isUnsupportedStructuredAction(err)) {
entry.botClearUnsupported = state.connection?.generation ?? true;
return { unsupported: true };
}
throw err;
}
if (!ownsEntry()) return { ok: true };
entry.progress = entry.waiting = null;
entry.stagedSwitch = null;
entry.queuedPrompts = [];
entry.queuePaused = false;
if (entry.botChatState) {
entry.botChatState.staged_switch = null;
entry.botChatState.pending_prompt = null;
entry.botChatState.streaming_text = "";
entry.botChatState.streaming_reasoning = "";
entry.botChatState.streaming_reasoning_translated = "";
entry.botChatState.working = false;
entry.botChatState.lifecycle = "at_rest";
}
const appliedState = applyBotChatState(res);
syncStreamingPreview();
syncStructuredPrompt();
syncAgent();
renderQueuedStrip();
updateStatus();
ctx.toast?.(t("Context cleared"));
if (!disposed) {
await pollNow();
if (!appliedState) refreshBotChatState(true).catch(() => {});
refreshStatus(true).catch(() => {});
await ctx.refresh?.();
}
return { ok: true };
}
let botStateFlight = null,
botStateTimer = null,
botStateQueued = false,
botStateFailures = 0;
function clearBotStateTimer() {
clearTimeout(botStateTimer);
botStateTimer = null;
}
function shouldPollBotChatState() {
return Boolean(
botSession &&
resolvedBotId &&
!connUnsupported(entry.botStateUnsupported) &&
hasStructuredBotCap(),
);
}
function scheduleBotStatePoll(delay = 300, allowRetry = false) {
clearBotStateTimer();
if (
disposed ||
!active() ||
!isVisible() ||
state.cached ||
state.connection?.phase !== "ready" ||
!shouldPollBotChatState()
)
return;
if (!isBotWorkingNow() && !entry.botChatState?.pending_prompt && !allowRetry) return;
botStateTimer = setTimeout(() => {
botStateTimer = null;
if (!disposed && isVisible() && shouldPollBotChatState()) {
refreshBotChatState(true).catch(() => {});
}
}, delay);
botStateTimer?.unref?.();
}
function applyBotChatState(raw) {
const snap = raw?.state && typeof raw.state === "object" ? raw.state : raw;
if (!snap || typeof snap !== "object") return false;
const hasData =
Boolean(
snap.engine_mode ||
snap.lifecycle ||
snap.active_agent_id ||
snap.staged_switch ||
snap.pending_prompt ||
snap.streaming_text ||
snap.streaming_reasoning ||
snap.streaming_reasoning_translated ||
typeof snap.working === "boolean" ||
typeof snap.runtime_fence === "number",
);
if (!hasData) return false;
if (typeof snap.runtime_fence === "number" && typeof entry.botChatState?.runtime_fence === "number" && snap.runtime_fence < entry.botChatState.runtime_fence) return false;
const prevWorking = Boolean(entry.botChatState?.working);
if (
!snap.engine_mode &&
normLifecycle(snap.lifecycle) !== "pty_takeover" &&
CANONICAL_AGENTS.has(normScopeAgent(snap.active_agent_id || chatAgent()))
) {
snap.engine_mode = "structured";
}
entry.botChatState = snap;
if (snap.active_agent_id) {
const normA = normScopeAgent(snap.active_agent_id);
if (normA && entry.agent !== normA) {
entry.agent = normA;
const sess = state.sessions?.get(sessionId);
if (sess && sess._synthetic) sess.agent = normA;
}
}
entry.stagedSwitch = snap.staged_switch || null;
const sess = state.sessions?.get(sessionId);
if (sess) {
if (snap.engine_mode) sess.engine_mode = normEngineMode(snap.engine_mode) || snap.engine_mode;
if (snap.lifecycle) sess.lifecycle = normLifecycle(snap.lifecycle) || snap.lifecycle;
if (typeof snap.working === "boolean") {
if (snap.working && sess.state !== "Working") sess.state = "Working";
else if (!snap.working && prevWorking && sess.state === "Working") sess.state = "Done";
}
}
opts.onBotChatState?.(snap);
syncAgent();
syncStreamingPreview();
syncStructuredPrompt();
syncWorkingControls();
updateStatus();
scheduleBotStatePoll();
if (prevWorking && snap.working === false && !disposed) {
pollNow().catch(() => {});
}
return true;
}
async function refreshBotChatState(force = false) {
if (
!active() ||
!shouldPollBotChatState() ||
state.cached ||
state.connection?.phase !== "ready"
)
return;
if (botStateFlight) {
if (force) botStateQueued = true;
return force ? botStateFlight : botStateFlight.catch(() => {});
}
const owner = ctx.transport,
linkEpoch = state.connection?.generation,
pg = pushGen;
const p = Promise.resolve().then(async () => {
try {
const res = await ctx.rpc({
action: "bots.chat.state",
bot_id: resolvedBotId,
session_id: sessionId,
});
if (
!active() ||
owner !== ctx.transport ||
linkEpoch !== state.connection?.generation ||
pg !== pushGen
)
return;
botStateFailures = 0;
applyBotChatState(res);
} catch (err) {
if (isUnsupportedStructuredAction(err)) {
entry.botStateUnsupported = state.connection?.generation ?? true;
botStateQueued = false;
clearBotStateTimer();
} else if (
!disposed &&
active() &&
owner === ctx.transport &&
linkEpoch === state.connection?.generation
) {
botStateFailures = Math.min(botStateFailures + 1, 5);
const wantRetry = Boolean(force && entry.progress && entry.progress.phase !== "error");
scheduleBotStatePoll(Math.min(5000, 300 * (1 << Math.min(botStateFailures, 4))), wantRetry);
}
} finally {
if (botStateFlight === p) botStateFlight = null;
if (botStateQueued && !disposed && active() && shouldPollBotChatState()) {
botStateQueued = false;
refreshBotChatState(true).catch(() => {});
}
}
});
botStateFlight = p;
return p;
}
async function chooseModel(sheetOpts = {}) {
if (!active() || entry.modelPending) return;
const fromOptions = Boolean(sheetOpts?.fromOptions);
if (!fromOptions && picker?.kind === "models") {
closeSuggestions();
return;
}
if (fromOptions) {
suggestVersion++;
clearTimeout(suggestTimer);
suggestTimer = null;
delete suggestions.dataset.pending;
} else {
closeSuggestions();
}
const canBotModelFallback = Boolean(
botSession &&
typeof opts.loadBotModels === "function" &&
typeof opts.onPickBotModel === "function",
);
let useBotFallback = Boolean(
canBotModelFallback &&
(isSessionExited() || (isAtRestBot() && !capability("composer_models"))),
);
if (!useBotFallback && !capability("composer_models")) {
if (canBotModelFallback) useBotFallback = true;
else return;
}
if (!fromOptions) globalThis.document?.activeElement?.blur?.();
const context = scope(),
version = suggestVersion,
warm =
entry.modelChoices?.scope === context ? entry.modelChoices.items : [];
picker = { kind: "models", scope: context, botFallback: useBotFallback, fromOptions };
paintChoices(warm, warm.length ? undefined : t("Loading…"));
try {
let data;
if (useBotFallback) {
data = await opts.loadBotModels();
} else {
const [, discovered] = await Promise.all([
refreshStatus(true).catch(() => { /* demock: allow refreshStatus already resets composerStatus/syncAgent; keep picker usable */ }),
discover("composer_models"),
]);
if ((!discovered?.supported || !(discovered.items || discovered.models || []).length) && canBotModelFallback) {
useBotFallback = true;
if (picker) picker.botFallback = true;
data = await opts.loadBotModels();
} else {
data = discovered;
}
}
if (!active() || version !== suggestVersion || scope() !== context)
return;
if (
!useBotFallback &&
data?.supported &&
capability("chat_composer") &&
!entry.composerStatus?.effort_supported &&
!entry.composerStatus?.models?.length
) {
await refreshStatus(true).catch(() => { /* demock: allow best-effort effort metadata probe after model discovery */ });
if (!active() || version !== suggestVersion || scope() !== context)
return;
}
const models = data?.supported
? (data.items || data.models || []).filter(
(item) => typeof item.id === "string" && item.id,
)
: [];
const status = useBotFallback ? null : entry.composerStatus,
agent = chatAgent(),
observedEffort = useBotFallback ? data?.effort || null : status?.effort || null,
current = models.find((item) => item.id === data.current);
entry.model = current
? {
agent,
scope: context,
id: current.id,
label: current.label || current.name || current.id,
effort: observedEffort,
statusBefore: status?.model,
statusEffortBefore: status?.effort,
fromPicker: true,
}
: null;
syncAgent();
const effortSupported = Boolean(
status?.effort_supported ||
(data?.supported &&
models.some(
(m) => Array.isArray(m.efforts) && m.efforts.length,
)),
),
activeModelId = data?.current || status?.model,
hasCurrent = Boolean(data?.current && models.some((m) => m.id === data.current));
const items = models.map((item) => {
const isCurrent = hasCurrent ? item.id === data.current : matchesModel(agent, item.id, status?.model),
matchesStatus = matchesModel(agent, item.id, status?.model),
label = t(item.label || item.name || item.id);
return {
id: item.id,
group: "models",
current: isCurrent,
label:
isCurrent && matchesStatus && agent === "claude" && status?.model && (!item.label || !/\d/.test(item.label))
? fullModel(status.model)
: label,
efforts: effortSupported
? (Array.isArray(item.efforts)
? item.efforts
: status?.models?.find((model) => model.id === item.id)
?.efforts) || []
: [],
};
});
const efforts = sortEfforts(
models.find((model) => model.id === activeModelId)?.efforts ||
status?.models?.find((model) => model.id === activeModelId)
?.efforts ||
status?.efforts ||
[],
);
if (effortSupported && efforts.length > 1)
for (const effort of efforts)
items.push({
id: effort,
group: "efforts",
current: effort === observedEffort,
label: t(EFFORT_LABELS.get(effort) || effort),
});
entry.modelChoices = { scope: context, items };
modelSheetState = {
context,
effortSupported,
models: items.filter((it) => it.group === "models"),
statusEfforts: status?.efforts || [],
activeModelId: items.find((it) => it.group === "models" && it.current)?.id || activeModelId || null,
activeEffort: observedEffort,
};
paintChoices(
items,
models.length
? undefined
: t(
data?.reason ||
"Model selection is unavailable for this session.",
),
);
} catch (error) {
if (active() && version === suggestVersion && scope() === context)
paintChoices(
[],
t("Model selection is unavailable for this session."),
);
}
}
let modelSheetState = null,
queuedEffort = null;
function buildModelSheetItems(sheetState) {
if (!sheetState) return [];
const items = sheetState.models.map((m) => ({
...m,
current: m.id === sheetState.activeModelId,
}));
const activeItem = sheetState.models.find((m) => m.id === sheetState.activeModelId);
const rawEfforts = activeItem?.efforts?.length
? activeItem.efforts
: sheetState.statusEfforts || [];
const efforts = sortEfforts(rawEfforts);
if (sheetState.effortSupported && efforts.length > 1) {
for (const eff of efforts) {
items.push({
id: eff,
group: "efforts",
current: eff === sheetState.activeEffort,
label: t(EFFORT_LABELS.get(eff) || eff),
});
}
}
return items;
}
function paintModelSheetError(message, restartInfo = null) {
if (!isSheetPicker(picker) || suggestions.hidden) return;
const items = picker?.kind === "models" && modelSheetState ? buildModelSheetItems(modelSheetState) : choices;
paintChoices(items.length ? items : [], message);
for (const child of Array.from(modelDialog.children || [])) {
if (String(child.className || "").includes("chat-picker-note")) {
child.className = "danger chat-picker-note";
}
}
if (restartInfo && !isStructuredBot() && typeof opts.onRestartBotSession === "function") {
const btn = button(t("Restart session"), () => {
closeSuggestions();
Promise.resolve(opts.onRestartBotSession(restartInfo)).catch(() => {});
}, "secondary small");
btn.dataset.restartBotSession = "true";
modelDialog.append(btn);
}
}
async function applyModel(choice, effort, applyOpts = {}) {
if (!active() || state.connection?.phase !== "ready")
return;
const effortOnly = Boolean(applyOpts?.effortOnly);
const botFallback = Boolean(
applyOpts?.botFallback ||
picker?.botFallback ||
(botSession && isSessionExited() && typeof opts.onPickBotModel === "function"),
);
const modelHint = applyOpts?.modelHint || modelSheetState?.activeModelId || null;
const sendModelHint = Boolean(applyOpts?.sendModelHint && modelHint);
if (entry.modelPending) {
if ((!choice || effortOnly) && effort) queuedEffort = effort;
return;
}
const context = scope(),
version = suggestVersion,
operation = { scope: context },
sendEffort = choice && !effortOnly && chatAgent() === "claude" ? undefined : effort,
prevSheetState = modelSheetState ? { ...modelSheetState } : null;
entry.modelPending = operation;
if ((picker?.kind === "models" || picker?.kind === "options") && !suggestions.hidden) {
suggestions.dataset.pending = "true";
if (picker.kind === "models" && modelSheetState && modelSheetState.context === context) {
if (choice && !effortOnly) {
modelSheetState.activeModelId = choice.id;
const nextEfforts = choice.efforts?.length
? choice.efforts
: modelSheetState.statusEfforts || [];
if (sendEffort) modelSheetState.activeEffort = sendEffort;
else if (nextEfforts.length && !nextEfforts.includes(modelSheetState.activeEffort)) {
modelSheetState.activeEffort = nextEfforts[0] || null;
}
} else if (effort) {
modelSheetState.activeEffort = effort;
}
paintChoices(buildModelSheetItems(modelSheetState));
const chosen = choice && !effortOnly
? choices.find((item) => item.group === "models" && item.id === choice.id)
: choices.find((item) => item.group === "efforts" && item.id === effort);
if (chosen?.node) chosen.node.dataset.pending = "true";
for (const item of choices) {
if (item.node && (choice && !effortOnly ? item.group === "models" : true))
item.node.disabled = true;
}
} else if (picker.kind === "options") {
const chosen = choices.find((item) => item.group === "efforts" && item.id === effort);
if (chosen?.node) chosen.node.dataset.pending = "true";
for (const item of choices) {
if (item.node) item.node.disabled = true;
}
}
}
updateComposer();
let succeeded = false;
try {
let result = botFallback
? await opts.onPickBotModel({
model: choice ? choice.id : modelHint,
effort: sendEffort,
})
: await ctx.rpc({
action: choice ? "set_model" : "set_effort",
session: sessionId,
...(choice ? { model: choice.id } : sendModelHint ? { model: modelHint } : {}),
...(sendEffort ? { effort: sendEffort } : {}),
});
if (
!botFallback &&
!choice &&
result?.applied !== true &&
modelHint &&
sendEffort &&
(chatAgent() === "agy" || chatAgent() === "codex") &&
ownsEntry() &&
entry.modelPending === operation &&
scope() === context
) {
result = await ctx.rpc({
action: "set_model",
session: sessionId,
model: modelHint,
effort: sendEffort,
});
}
if (
!ownsEntry() ||
entry.modelPending !== operation ||
scope() !== context
)
return;
discovery.clear();
if (result?.applied === true || (isStructuredBot() && result?.staged === true)) {
succeeded = true;
entry.modelChoices = null;
const id =
typeof result.model === "string" ? result.model : choice?.id,
nextEffort =
result.effort === null
? null
: result.effort ||
sendEffort ||
entry.model?.effort ||
entry.composerStatus?.effort ||
null;
if (result?.staged === true || result?.staged_switch) {
entry.stagedSwitch = result.staged_switch || {
agent_id: chatAgent(),
model: id || modelHint || null,
effort: nextEffort,
model_label: result.label || (id === choice?.id ? choice?.label : null),
};
if (entry.botChatState) entry.botChatState.staged_switch = entry.stagedSwitch;
ctx.toast?.(t("Applied on next turn"));
} else if (entry.stagedSwitch && (!entry.stagedSwitch.agent_id || normScopeAgent(entry.stagedSwitch.agent_id) === normScopeAgent(chatAgent()))) {
entry.stagedSwitch = null;
if (entry.botChatState) entry.botChatState.staged_switch = null;
}
if (id)
entry.model = {
agent: chatAgent(),
scope: context,
id,
label: result.label || (id === choice?.id ? choice.label : id),
effort: nextEffort,
statusBefore: entry.composerStatus?.model,
statusEffortBefore: entry.composerStatus?.effort,
};
else if (result.effort && entry.model?.scope === context) {
entry.model.statusEffortBefore = entry.composerStatus?.effort;
entry.model.effort = result.effort;
} else if (
result.effort &&
entry.composerStatus &&
(entry.composerStatus.model || entry.composerStatus.model_label)
)
entry.model = {
agent: chatAgent(),
scope: context,
id: entry.composerStatus.model || "",
label:
entry.composerStatus.model_label ||
entry.composerStatus.model ||
"",
effort: result.effort,
statusBefore: entry.composerStatus.model,
statusEffortBefore: entry.composerStatus.effort,
};
entry.composerStatusAt = 0;
entry.composerProbes = 0;
if (entry.composerStatus && (result.effort !== undefined || sendEffort))
entry.composerStatus.effort = nextEffort;
clearTimeout(appliedTimer);
modelBtn.dataset.applied = "true";
appliedTimer = setTimeout(() => {
delete modelBtn.dataset.applied;
}, 1500);
if (active() && version === suggestVersion) {
if (!choice || effortOnly) {
closeSuggestions();
} else if (picker?.kind === "models" && !suggestions.hidden) {
if (modelSheetState && modelSheetState.context === context) {
modelSheetState.activeModelId = id || choice.id;
modelSheetState.activeEffort = nextEffort;
const nextItems = buildModelSheetItems(modelSheetState);
entry.modelChoices = { scope: context, items: nextItems };
paintChoices(nextItems);
}
}
}
if (!botFallback && active()) refreshStatus(true).catch(() => {});
if (isStructuredBot() && active()) refreshBotChatState(true).catch(() => {});
if (
!botFallback &&
botSession &&
typeof opts.onPickBotModel === "function"
) {
const syncModel = id || modelHint || null;
Promise.resolve(
opts.onPickBotModel({
model: syncModel,
effort: nextEffort,
silentSync: true,
}),
).catch(() => {});
}
} else if (active() && version === suggestVersion) {
if (prevSheetState) modelSheetState = prevSheetState;
queuedEffort = null;
const restartInfo =
!isStructuredBot() &&
result?.restart_required === true &&
botSession &&
typeof opts.onRestartBotSession === "function"
? { requestedModel: result.requested_model || null }
: null;
paintModelSheetError(t(result?.reason || "Model change was not confirmed."), restartInfo);
}
} catch (error) {
if (
active() &&
entry.modelPending === operation &&
scope() === context &&
version === suggestVersion
) {
if (prevSheetState) modelSheetState = prevSheetState;
queuedEffort = null;
const generic = t(
"Request failed. Check the desktop connection and try again.",
),
cleaned = error?.message ? cleanRpcError(error, t) : "";
paintModelSheetError(
cleaned && cleaned !== generic
? cleaned
: t("Model change was not confirmed."),
);
}
} finally {
delete suggestions.dataset.pending;
const followEffort = succeeded && choice && !effortOnly ? queuedEffort : null;
queuedEffort = null;
if (entry.modelPending === operation) {
entry.modelPending = null;
if (ownsEntry()) entry.notifyComposer?.();
}
if (followEffort && active() && scope() === context && version === suggestVersion) {
const followModelId = modelSheetState?.activeModelId || entry.model?.id || null;
const agent = chatAgent();
if (!botFallback && (agent === "agy" || agent === "codex") && followModelId) {
const activeModelChoice =
modelSheetState?.models?.find((m) => m.id === followModelId) ||
{ id: followModelId, label: entry.model?.label || followModelId };
void applyModel(activeModelChoice, followEffort, { effortOnly: true });
} else {
void applyModel(null, followEffort, { modelHint: followModelId, botFallback });
}
} else if (!entry.modelPending) {
if (!disposed) flushQueued();
ctx.flushOutbox?.();
}
}
}
let statusFlight = null,
statusRetryTimer = null;
function clearStatusRetry() {
clearTimeout(statusRetryTimer);
statusRetryTimer = null;
}
function hasSettledComposerMeta(status) {
if (!status) return false;
const hasModel = Boolean(status.model || (status.supported && status.model_label));
if (!hasModel) return false;
if (isSessionExited()) return true;
const reason = String(status.reason || "");
if (!status.supported && /still loading|try again in a moment/i.test(reason)) return false;
const agent = chatAgent();
if (
["agy", "claude", "codex", "pi"].includes(agent) &&
!status.supported &&
(!status.model_label || !status.effort)
) {
return false;
}
return true;
}
async function refreshStatus(force = false) {
if (!active() || !capability("chat_composer") || state.cached || state.connection?.phase !== "ready") return;
const binding = scope(), generation = entry.generation, owner = ctx.transport, linkEpoch = state.connection?.generation;
if (statusFlight?.binding === binding) return force ? statusFlight.promise : statusFlight.promise.catch(() => {});
const hasLiveMeta = hasSettledComposerMeta(entry.composerStatus),
probes = entry.composerProbes || 0,
ttl = hasLiveMeta || probes >= 12 ? 15000 : probes <= 1 ? 700 : 1500;
if (!force && (!isVisible() || Date.now() - (entry.composerStatusAt || 0) < ttl)) return;
const flight = {binding};
const stillActive = () => statusFlight === flight && active() && scope() === binding && owner === ctx.transport && linkEpoch === state.connection?.generation;
const generationMatches = (observedGen) => {
if (generation) {
return entry.generation === generation && (!observedGen || observedGen === generation);
}
return !entry.generation || !observedGen || entry.generation === observedGen;
};
const current = () => stillActive() && entry.generation === generation;
let applied = false;
flight.promise = Promise.resolve().then(async () => {
try {
const data = await ctx.rpc({action:"chat_composer", session:sessionId});
if (!stillActive() || !matchesChatAgent(data?.agent) || !generationMatches(data?.generation)) return;
if (entry.model?.fromPicker && (data.model || data.model_label)) {
entry.model = null;
} else if (entry.model && data.model && data.model !== entry.model.statusBefore && !matchesModel(chatAgent(), entry.model.id, data.model)) entry.model = null;
else if (entry.model && ((data.effort && data.effort !== entry.model.statusEffortBefore) || (data.effort === null && data.model && matchesModel(chatAgent(), entry.model.id, data.model) && data.effort_supported === false))) entry.model.effort = data.effort;
const gotModel = hasSettledComposerMeta(data);
entry.composerProbes = gotModel ? 0 : (entry.composerProbes || 0) + 1;
entry.composerStatus = data; entry.composerStatusAt = Date.now(); applied = true; syncAgent();
if (opts.getQuestion) {
const nextQ = opts.getQuestion();
if (nextQ || (liveQuestion && liveQuestion._fromLivePrompt)) setQuestion(nextQ || null);
}
syncQuestionCards();
syncLiveFallbackPrompt();
clearStatusRetry();
if (!gotModel && entry.composerProbes < 12 && isVisible() && state.connection?.phase === "ready") {
const delay = entry.composerProbes === 1 ? 700 : 1500;
statusRetryTimer = setTimeout(() => {
statusRetryTimer = null;
if (active() && isVisible()) refreshStatus();
}, delay);
statusRetryTimer?.unref?.();
}
} catch (error) {
clearStatusRetry();
if (current()) {entry.composerStatus = null; entry.composerStatusAt = Date.now(); syncAgent(); if (force) throw error;}
} finally {if (statusFlight === flight) statusFlight = null; if (active() && scope() === binding && entry.generation !== generation && !applied) refreshStatus();}
});
statusFlight = flight; return flight.promise;
}
function matchesModel(agent, selected, observed) {
return selected === observed || agent === "claude" && ["opus","sonnet","haiku","fable"].includes(selected) && String(observed || "").startsWith(`claude-${selected}-`);
}
function syncStagedSwitchBadge() {
const staged = activeStagedSwitch();
const prevHidden = stagedBadge.hidden;
if (!staged) {
stagedBadge.hidden = true;
stagedBadge.textContent = "";
delete stagedBadge.dataset.stagedAgent;
if (!prevHidden) syncComposerHeight();
return;
}
const curAgent = normScopeAgent(chatAgent());
const nextAgent = staged.agentId ? normScopeAgent(staged.agentId) : "";
const agentPart = nextAgent && nextAgent !== curAgent ? agentName(nextAgent) : "";
const modelPart = staged.modelLabel || (staged.model ? shortModel(staged.model) : "");
const effKey = String(staged.effort || "").toLowerCase();
const effortPart = effKey ? t(EFFORT_SHORT.get(effKey) || EFFORT_LABELS.get(effKey) || staged.effort) : "";
const detail = [agentPart, modelPart, effortPart].filter(Boolean).join(" ") || agentName(nextAgent || curAgent);
const copy = t("Next turn: {0}", detail);
stagedBadge.hidden = false;
if (stagedBadge.textContent !== copy) stagedBadge.textContent = copy;
if (nextAgent) stagedBadge.dataset.stagedAgent = nextAgent;
else delete stagedBadge.dataset.stagedAgent;
if (prevHidden) syncComposerHeight();
}
let lastAgentIconKey = null;
function syncAgent() {
const meta = currentComposerMeta(),
agent = meta.agent,
status = meta.status,
currentModel = meta.currentModel,
observedModel = meta.observedModel,
observedEffort = meta.observedEffort,
canSwitchAgent = canSwitchBotAgent(),
canPickModel = canSelectModelFor(agent, status, currentModel),
staged = activeStagedSwitch(),
curAgentKey = normScopeAgent(agent),
stagedAgentKey = staged?.agentId ? normScopeAgent(staged.agentId) : "",
displayAgentKey = canSwitchAgent && stagedAgentKey ? stagedAgentKey : curAgentKey,
stagedChangedAgent = Boolean(canSwitchAgent && stagedAgentKey && stagedAgentKey !== curAgentKey),
pillModelRaw = (staged?.modelLabel || staged?.model) || (stagedChangedAgent ? null : observedModel),
pillEffortRaw = staged ? (staged.effort || (stagedChangedAgent ? null : observedEffort)) : observedEffort,
effortKey = String(pillEffortRaw || "").toLowerCase(),
hasEffort = Boolean(pillEffortRaw && (EFFORT_SHORT.has(effortKey) || EFFORT_LABELS.has(effortKey))),
hasStatus = capability("chat_composer"),
displayAgentName = canSwitchAgent ? botAgentLabel(displayAgentKey) : (agentName(displayAgentKey) || displayAgentKey || ""),
modelText = pillModelRaw ? shortModel(pillModelRaw) : canSwitchAgent ? (displayAgentName || t("Model")) : t("Model"),
displayModel = pillModelRaw ? fullModel(pillModelRaw) : canSwitchAgent ? (displayAgentName || t("Model")) : t("Model"),
effortLong = hasEffort ? t(EFFORT_LABELS.get(effortKey) || pillEffortRaw) : "",
effortShort = hasEffort ? t(EFFORT_SHORT.get(effortKey) || EFFORT_LABELS.get(effortKey) || pillEffortRaw) : "",
baseLabel = hasEffort ? `${displayModel} · ${effortLong}` : displayModel,
label = canSwitchAgent && pillModelRaw && displayAgentName ? `${displayAgentName} · ${baseLabel}` : baseLabel;
shell.dataset.composerStatus = String(hasStatus);
if ((modelBtn.getAttribute ? modelBtn.getAttribute("aria-label") : modelBtn.attrs?.["aria-label"]) !== label) modelBtn.setAttribute("aria-label", label);
modelName.textContent = modelText;
modelEffort.hidden = !hasEffort;
modelEffort.textContent = effortShort;
if (hasEffort) modelEffort.dataset.effort = effortKey;
else delete modelEffort.dataset.effort;
modelBtn.title = label;
if (staged) modelBtn.dataset.staged = "true";
else delete modelBtn.dataset.staged;
if (canSwitchAgent) {
modelBtn.dataset.botAgentSwitch = "true";
const nextIconKey = displayAgentKey || agent || "";
if (lastAgentIconKey !== nextIconKey) {
lastAgentIconKey = nextIconKey;
const iconNode = typeof agentIcon === "function" ? agentIcon(nextIconKey, { el, icon: ctx.icon }) : null;
if (iconNode) {
modelAgentIcon.hidden = false;
modelAgentIcon.replaceChildren(iconNode);
} else {
modelAgentIcon.hidden = true;
modelAgentIcon.replaceChildren();
}
}
} else {
delete modelBtn.dataset.botAgentSwitch;
if (lastAgentIconKey !== null) {
lastAgentIconKey = null;
modelAgentIcon.hidden = true;
modelAgentIcon.replaceChildren();
}
}
const percent = !entry.model || matchesModel(agent, entry.model.id, status?.model) ? status?.context?.percent : undefined, known = typeof percent === "number" && Number.isFinite(percent);
contextMeter.hidden = !known;
if (known) {
const usage = Math.round(Math.max(0,Math.min(100,percent))), description = t("Context used {0}%", usage);
contextMeter.dataset.percent = String(usage);
contextMeter.title = description;
contextMeter.setAttribute("aria-label", description);
setContextRing(contextMeter, usage);
} else {
delete contextMeter.dataset.percent;
}
modelBtn.hidden = !canPickModel && !canSwitchAgent;
modelBtn.disabled =
!!entry.modelPending ||
!!entry.agentSwitchPending ||
state.connection?.phase !== "ready";
syncStagedSwitchBadge();
const text = liveQuestion ? t("Answer the current question above") : agent
? t("Message {0}", agentName(agent))
: t("Message agent (Bracketed Paste)…");
if (input.placeholder !== text) input.placeholder = text;
rateLimitBanner.hidden = !Boolean(status?.rate_limited);
syncComposerHeight();
for (const card of cards.values()) {
card._syncPermission?.();
card._syncQuestion?.();
}
}
const copyTimers = new WeakMap();
function copyText(text, node) {
run(async () => {
await writeClipboardText(el, t, text);
if (disposed) return;
if (!node) {
ctx.toast?.(t("Copied"));
return;
}
const prevTimer = copyTimers.get(node);
if (prevTimer) clearShortTimer(prevTimer);
if (ctx.icon && String(node.className || "").includes("chat-copy")) {
node.replaceChildren(ctx.icon("check"));
node.setAttribute("aria-label", t("Copied"));
node.dataset.copied = "true";
copyTimers.set(
node,
scheduleShortTimer(() => {
copyTimers.delete(node);
if (disposed) return;
node.replaceChildren(ctx.icon("copy"));
node.setAttribute("aria-label", t("Copy"));
delete node.dataset.copied;
}, CODE_COPY_FEEDBACK_MS),
);
} else {
if (node.dataset.copyLabel === undefined) {
node.dataset.copyLabel = node.textContent;
}
const prev = node.dataset.copyLabel;
node.textContent = t("Copied");
node.dataset.copied = "true";
copyTimers.set(
node,
scheduleShortTimer(() => {
copyTimers.delete(node);
if (disposed) return;
node.textContent = prev;
delete node.dataset.copied;
delete node.dataset.copyLabel;
}, CODE_COPY_FEEDBACK_MS),
);
}
});
}
function setCodeCopyState(btn, copied) {
if (!btn) return;
const label = t(copied ? "Copied" : "Copy");
btn.setAttribute("aria-label", label);
if (copied) {
btn.dataset.copied = "true";
const nodes = [],
checkIcon = ctx.icon ? ctx.icon("check") : svgIcon("check");
if (checkIcon) nodes.push(checkIcon);
nodes.push(el("span", label, "chat-code-copy-label"));
btn.replaceChildren(...nodes);
} else {
delete btn.dataset.copied;
btn.replaceChildren();
btn.textContent = label;
}
}
function copyCodeBlock(target, code) {
const id = `${target.key}\0${target.blockIndex}`;
run(async () => {
await writeClipboardText(el, t, code);
if (disposed) return;
const prev = copiedCode.get(id);
if (prev) clearTimeout(prev.timer);
const liveBtn = () =>
codeButtonsByCard.get(target.key)?.[target.blockIndex] || target.btn;
setCodeCopyState(liveBtn(), true);
const timer = setTimeout(() => {
copiedCode.delete(id);
if (!disposed) setCodeCopyState(liveBtn(), false);
}, CODE_COPY_FEEDBACK_MS);
copiedCode.set(id, { timer });
});
}
function setCodeWrapState(btn, pre, wrapped) {
const label = t(wrapped ? "Disable line wrap" : "Wrap lines");
btn.setAttribute("aria-pressed", String(wrapped));
btn.setAttribute("aria-label", label);
btn.title = label;
if (pre) {
if (wrapped) pre.dataset.wrapped = "true";
else delete pre.dataset.wrapped;
}
}
function copyChatPath(target) {
run(async () => {
await writeClipboardText(el, t, target);
if (!disposed) ctx.toast?.(t("Path copied"));
});
}
function openChatImage(path, name) {
if (!M.openImageViewer) return false;
const sid = +sessionId;
const hostId = resolveChatDbScope()?.hostId || (ctx.getConnections?.() || []).find((h) => h?.active)?.id || null;
M.openImageViewer({ path, name: name || String(path || "").split(/[\\/]/).filter(Boolean).pop() || undefined, sessionId: Number.isSafeInteger(sid) && sid > 0 ? sid : undefined, hostId, rpc: (req) => ctx.rpc(req) });
return true;
}
const botItem = (match) => (opts.getBotItems?.() || []).find(match);
// A note names an item; the loaded list knows how it stands now.
function noteItem(note) {
const it = botItem((x) => x.uid === note.item_uid),
last = (note.item_uid && entry.botNotes?.findLast((n) => n.item_uid === note.item_uid)) || note;
return {
uid: note.item_uid,
number: last.item_number,
title: last.title,
status: last.status,
...it,
at: Number(it?.closed_at_ms || it?.last_activity_at_ms || last.at_ms),
line: note.action === "commented" ? firstNonEmptyLine(note.detail) : "",
};
}
function itemTag(num) {
const note = entry.botNotes?.find((n) => String(n.item_number) === num),
hit = botItem((x) => String(x.number) === num) || (note && noteItem(note));
if (!hit) return null;
const tag = button(`#${num}`, () => opts.onOpenBotItem(hit), "chat-item-tag");
tag.setAttribute("aria-label", t("Item #{0}", num));
return tag;
}
function richOptsFor(key) {
return {
t,
itemTag: opts.onOpenBotItem && itemTag,
onImageChip: (path, name) => {
if (!openChatImage(path, name)) copyChatPath(path || name);
},
onFileChip: (label, path) => {
const target = path || label;
if (!isImgRef(target) || !openChatImage(target)) copyChatPath(target);
},
renderCodeWrap: (block, pre) => {
const wrapKey = `code-wrap:${key}:${block.blockIndex}`,
wrapBtn = button("", () => {
const next = !entry.disclosures?.get(wrapKey);
entry.disclosures ||= new Map();
if (next) entry.disclosures.set(wrapKey, true);
else entry.disclosures.delete(wrapKey);
setCodeWrapState(wrapBtn, pre, next);
}, "chat-code-wrap-btn");
wrapBtn.type = "button";
wrapBtn.setAttribute("type", "button");
const glyph = svgIcon("textWrap");
if (glyph) wrapBtn.append(glyph);
setCodeWrapState(
wrapBtn,
pre,
Boolean(entry.disclosures?.get(wrapKey)),
);
return wrapBtn;
},
renderCodeCopy: (block) => {
const copyBtn = button(
t("Copy"),
() =>
copyCodeBlock(
{ key, blockIndex: block.blockIndex, btn: copyBtn },
block.code,
),
"chat-code-copy",
);
copyBtn.type = "button";
copyBtn.setAttribute("type", "button");
let list = codeButtonsByCard.get(key);
if (!list) {
list = [];
codeButtonsByCard.set(key, list);
}
list[block.blockIndex] = copyBtn;
setCodeCopyState(copyBtn, copiedCode.has(`${key}\0${block.blockIndex}`));
return copyBtn;
},
};
}
// 오늘은 시각만, 다른 날은 날짜와 시각을 보인다(Orca 메시지 아래 표기).
function formatTime(at) {
const ms = parseItemAtMs(at);
if (ms === null) return "";
const date = new Date(ms);
if (Number.isNaN(date.getTime())) return "";
const lang = M.i18n?.language,
today = new Date().toDateString() === date.toDateString();
return date.toLocaleString(
lang,
today
? { hour: "numeric", minute: "2-digit" }
: {
month: "numeric",
day: "numeric",
hour: "numeric",
minute: "2-digit",
},
);
}
function insertQuote(text) {
const cleaned = String(text ?? "")
.replace(/\r\n?/g, "\n")
.trim();
if (!cleaned) return false;
const quoted =
cleaned
.split("\n")
.map((line) => (line ? `> ${line}` : ">"))
.join("\n") + "\n\n";
const current = input.value || "";
const prefix = !current
? ""
: current.endsWith("\n\n")
? current
: current.endsWith("\n")
? `${current}\n`
: `${current}\n\n`;
input.value = `${prefix}${quoted}`;
input.selectionStart = input.selectionEnd = input.value.length;
entry.draftVersion = (entry.draftVersion || 0) + 1;
drafts.set(sessionId, input.value);
saveDrafts();
sizeInput(true);
updateComposer();
input.focus?.();
return true;
}
let lastActionsFocus = null;
function closeActionsSheet(restoreFocus = true) {
if (actionsDialog.open && typeof actionsDialog.close === "function")
actionsDialog.close();
actionsDialog.open = false;
delete actionsDialog.dataset.fallbackBackdrop;
actionsDialog.replaceChildren();
const prev = lastActionsFocus;
lastActionsFocus = null;
if (restoreFocus && prev?.isConnected && typeof prev.focus === "function") {
prev.focus({ preventScroll: true });
}
}
function openMessageActions(item, trigger) {
if (!item || disposed) return;
const active = document.activeElement;
lastActionsFocus =
trigger ||
(active && active !== document.body && !actionsDialog.contains?.(active)
? active
: null);
const list = el("div", undefined, "chat-actions-sheet-list");
const text = assistantDisplayText(item);
if (text.trim()) {
list.append(
button(
t("Copy"),
() => {
closeActionsSheet();
copyText(text);
},
"ghost",
),
button(
t("Quote"),
() => {
closeActionsSheet(false);
insertQuote(text);
},
"ghost",
),
);
}
list.append(
button(
t("Jump to Term"),
() => {
closeActionsSheet(false);
switchToTerm();
},
"ghost",
),
button(t("Close"), () => closeActionsSheet(), "secondary"),
);
actionsDialog.replaceChildren(el("div", undefined, "sheet-handle"), list);
let shownModal = false;
if (!actionsDialog.open && typeof actionsDialog.showModal === "function") {
try {
actionsDialog.showModal();
shownModal = true;
} catch {
shownModal = false;
}
}
if (!shownModal) actionsDialog.dataset.fallbackBackdrop = "true";
actionsDialog.open = true;
}
function messageMeta(item) {
const meta = el("footer", undefined, "chat-meta"),
copy = button(
t("Copy"),
() => copyText(assistantDisplayText(item), copy),
"icon-button chat-copy",
"copy",
);
meta.append(copy);
const ms = parseItemAtMs(item.at),
when = ms !== null ? formatTime(ms) : "";
if (when) {
const time = el("time", when, "chat-time");
time.setAttribute("datetime", new Date(ms).toISOString());
meta.append(time);
}
if (botSession && String(item?.text || item?.title || "").trim()) {
const explicitBotItemId = String(item?.bot_item_id || item?.item_uid || "").trim();
const replyBtn = button("↩", () => setReplyTarget({ itemId: explicitBotItemId, isBotItem: Boolean(explicitBotItemId), excerpt: item.text || item.title || "" }), "icon-button chat-reply-btn");
replyBtn.type = "button";
replyBtn.disabled = readOnly;
replyBtn.setAttribute("aria-label", t("Reply"));
meta.append(replyBtn);
}
if (capability("chat_tail") || capability("chat_composer")) {
const more = button(
t("Actions"),
() => openMessageActions(item, more),
"icon-button chat-msg-more",
);
const moreGlyph = svgIcon("moreHorizontal");
if (moreGlyph) more.replaceChildren(moreGlyph);
more.setAttribute("aria-label", t("Actions"));
meta.append(more);
}
return meta;
}
// act owns product-level error presentation; local operations retain their own visible status.
function run(fn) {
if (ctx.act) ctx.act(fn);
else
Promise.resolve()
.then(fn)
.catch((e) => ctx.error?.(Error(cleanRpcError(e, t))));
}
let queueSeq = 0,
stopCooldownTimer = null,
unreadDivider = null;
function syncStopLatch() {
const sess = state.sessions?.get(sessionId);
if (
entry.stopCooldownUntil &&
(!isBotWorkingNow() ||
(entry.stopCooldownStamp &&
sess?.state_since_unix_ns &&
sess.state_since_unix_ns !== entry.stopCooldownStamp))
) {
entry.stopCooldownUntil = 0;
entry.stopCooldownStamp = null;
clearTimeout(stopCooldownTimer);
stopCooldownTimer = null;
}
}
const isStopCooldown = () =>
Boolean(entry.stopCooldownUntil && Date.now() < entry.stopCooldownUntil);
function hasComposerDraft() {
return Boolean(
input.value.trim() ||
currentAttachments().some((a) => a.status === "ready"),
);
}
function isWorkingSession() {
syncStopLatch();
const canInterrupt =
capability("chat_interrupt") ||
(supportsStructuredBotActions() && !connUnsupported(entry.botInterruptUnsupported));
return canInterrupt && isBotWorkingNow() && !entry.sending;
}
function isStopMode() {
return isWorkingSession() && !hasComposerDraft();
}
const stopDisabled = () =>
!!entry.stopping ||
isStopCooldown() ||
!!liveQuestion ||
state.connection?.phase !== "ready";
function syncWorkingControls() {
const atts = currentAttachments(),
hasReady = atts.some((a) => a.status === "ready"),
hasBusyOrErr = atts.some(
(a) => a.status === "pending" || a.status === "error",
),
hasDraft = Boolean(input.value.trim()) || hasReady,
working = isWorkingSession(),
stopMode = working && !hasDraft,
wantMode = stopMode ? "stop" : "send";
if (sendBtn.dataset.mode !== wantMode) {
sendBtn.dataset.mode = wantMode;
sendBtn.type = stopMode ? "button" : "submit";
const label = t(stopMode ? "Stop" : "Send");
sendBtn.setAttribute("aria-label", label);
const glyph = ctx.icon
? stopMode
? svgIcon("stop")
: ctx.icon("arrowUp")
: null;
if (glyph) sendBtn.replaceChildren(glyph);
else sendBtn.textContent = label;
}
sendBtn.disabled = readOnly || (stopMode
? stopDisabled()
: !!liveQuestion ||
entry.sending ||
hasBusyOrErr);
const showWorkingDraft = !readOnly && working && hasDraft;
const prevWorkingHidden = workingActions.hidden;
stopBtn.hidden = !showWorkingDraft;
stopBtn.disabled = readOnly || stopDisabled();
workingActions.hidden = !showWorkingDraft;
const queueDisabled =
readOnly ||
!!liveQuestion ||
!!entry.sending ||
hasBusyOrErr ||
state.connection?.phase !== "ready";
const steerDisabled = queueDisabled || !!entry.modelPending;
queueBtn.hidden = !showWorkingDraft || sendsDirect();
steerBtn.hidden = !showWorkingDraft;
queueBtn.disabled = queueDisabled;
steerBtn.disabled = steerDisabled;
if (prevWorkingHidden !== workingActions.hidden) syncComposerHeight();
}
const outboxScopeKey = () => ctx.outboxScope?.() || null;
let resolvedBotId = opts.botId || null;
const outboxTargetKey = () => (resolvedBotId || opts.botId ? `bot:${resolvedBotId || opts.botId}:${sessionId}` : `session:${sessionId}`);
const unsubOutbox = M.outbox?.onChange?.(() => { if (!disposed) renderQueuedStrip(); });
let lastQueuedSig = "";
function renderQueuedStrip() {
const items = entry.queuedPrompts || [];
const outboxItems = M.outbox && outboxScopeKey() ? M.outbox.list(outboxScopeKey(), outboxTargetKey()) : [];
const workingNow = isWorkingSession();
const sendDisabled =
entry.sending ||
!!liveQuestion ||
!!entry.modelPending ||
state.connection?.phase !== "ready";
const sig = !items.length && !outboxItems.length
? ""
: JSON.stringify([
workingNow,
sendDisabled,
Boolean(entry.queuePaused),
outboxItems.map((ob) => [ob.id, ob.status, ob.text, ob.error || ""]),
items.map((it) => [it.id, it.text || "", it.failed ? 1 : 0, it.attachments?.length || 0, it.photo ? 1 : 0]),
]);
if (sig === lastQueuedSig && queuedStrip.hidden === !sig) return;
lastQueuedSig = sig;
queuedStrip.replaceChildren();
queuedStrip.hidden = !items.length && !outboxItems.length;
if (!items.length && !outboxItems.length) return;
for (const ob of outboxItems) {
const row = el("div", undefined, `chat-queued-item outbox-item is-${ob.status}`);
const copy = el("div", undefined, "outbox-copy");
const pill = el("span", t(ob.status === "sending" ? "Sending…" : ob.status === "failed" ? "Failed" : "Queued offline"), `bot-status-pill ${ob.status === "failed" ? "blocked" : ob.status === "sending" ? "working" : "unknown"}`);
const label = el("span", String(ob.text || "").trim(), "chat-queued-label");
const top = el("div", undefined, "outbox-top");
top.append(pill, label);
copy.append(top);
if (ob.status === "failed" && ob.error) copy.append(el("small", ob.error, "account-error"));
const rowActions = el("div", undefined, "chat-queued-actions");
if (ob.status === "failed") {
rowActions.append(button(t("Retry"), () => M.outbox.retry(ob.id), "ghost small"));
}
if (ob.status !== "sending") {
rowActions.append(button(t("Edit"), () => {
M.outbox.remove(ob.id);
entry.draftVersion = (entry.draftVersion || 0) + 1;
input.value = ob.text || "";
if (input.value) drafts.set(sessionId, input.value);
else drafts.delete(sessionId);
saveDrafts();
sizeInput();
updateComposer();
input.focus?.();
}, "ghost small"));
rowActions.append(button(t("Cancel"), () => M.outbox.remove(ob.id), "ghost small"));
}
row.append(copy, rowActions);
queuedStrip.append(row);
}
for (const [idx, item] of items.entries()) {
const firstAtt = item.attachments?.[0] || item.photo,
row = el("div", undefined, "chat-queued-item"),
rowActions = el("div", undefined, "chat-queued-actions"),
preview =
String(item.text || "").trim() ||
(isFileAttachment(firstAtt) ? firstAtt.name || t("File") : t("Photo"));
row.append(el("span", preview, "chat-queued-label"));
if (idx === 0 && entry.queuePaused) {
rowActions.append(
button(
t("Retry"),
() => {
delete item.failed;
entry.queuePaused = false;
updateComposer();
},
"ghost small",
),
);
}
rowActions.append(
button(
t("Edit"),
() => {
entry.queuedPrompts = (entry.queuedPrompts || []).filter((q) => q.id !== item.id);
if (!entry.queuedPrompts.length) entry.queuePaused = false;
entry.draftVersion = (entry.draftVersion || 0) + 1;
input.value = item.text || "";
if (input.value) drafts.set(sessionId, input.value);
else drafts.delete(sessionId);
saveDrafts();
if (item.attachments?.length) {
entry.photoVersion++;
entry.attachments = item.attachments.slice();
syncEntryPhoto();
}
if (item.replyTarget) setReplyTarget(item.replyTarget);
sizeInput();
updateComposer();
input.focus?.();
},
"ghost small",
),
);
const sendQueuedBtn = button(
t(workingNow ? "Steer" : "Send now"),
() => {
if (
entry.sending ||
liveQuestion ||
entry.modelPending ||
state.connection?.phase !== "ready"
)
return;
const wasHead = entry.queuedPrompts?.[0]?.id === item.id;
const remaining = (entry.queuedPrompts || []).filter(
(q) => q.id !== item.id,
);
if (!remaining.length || (wasHead && !remaining[0]?.failed)) {
entry.queuePaused = false;
}
delete item.failed;
entry.queuedPrompts = remaining;
renderQueuedStrip();
dispatchPrompt({
text: item.text,
photo: item.photo,
photos: item.attachments,
steer: workingNow,
fromDraft: false,
queuedItem: item,
replyTarget: item.replyTarget || null,
});
},
"ghost small chat-queued-steer",
);
sendQueuedBtn.disabled = sendDisabled;
rowActions.append(
sendQueuedBtn,
button(
t("Remove queued"),
() => {
const wasHead = entry.queuedPrompts?.[0]?.id === item.id;
const remaining = (entry.queuedPrompts || []).filter(
(q) => q.id !== item.id,
);
if (!remaining.length || (wasHead && !remaining[0]?.failed)) {
entry.queuePaused = false;
}
entry.queuedPrompts = remaining;
renderQueuedStrip();
if (!entry.queuePaused) Promise.resolve().then(() => { if (!disposed) flushQueued(); });
},
"ghost small",
),
);
row.append(rowActions);
queuedStrip.append(row);
}
}
function enqueuePrompt() {
const atts = currentAttachments();
if (
readOnly ||
!active() ||
liveQuestion ||
atts.some((a) => a.status === "pending" || a.status === "error")
)
return;
const text = input.value;
if (!text.trim() && !atts.length) return;
if (sendsDirect()) return dispatchPrompt({ text, photos: atts, steer: false, fromDraft: true });
holdDraft(text, atts);
}
function holdDraft(text, atts) {
const queuedReply = !isSlashCommand(text) && replyTarget ? { ...replyTarget } : null;
if (!(entry.queuedPrompts?.length > 0)) entry.queuePaused = false;
entry.queuedPrompts ||= [];
entry.queuedPrompts.push({
id: ++queueSeq,
text,
attachments: atts.slice(),
photo: atts[0] || null,
...(queuedReply ? { replyTarget: queuedReply } : {}),
});
if (queuedReply) setReplyTarget(null);
entry.draftVersion = (entry.draftVersion || 0) + 1;
input.value = "";
drafts.delete(sessionId);
saveDrafts();
if (atts.length) {
entry.photoVersion++;
entry.attachments = [];
syncEntryPhoto();
}
closeSuggestions();
sizeInput();
updateComposer();
}
function flushQueued() {
const sess = state.sessions?.get(sessionId);
if (
!active() ||
entry.sending ||
entry.queuePaused ||
liveQuestion ||
entry.modelPending ||
state.connection?.phase !== "ready" ||
!(entry.queuedPrompts?.length > 0) ||
sess?.state === "Exited" ||
(["Working", "Waiting", "Blocked"].includes(sess?.state) && !sendsDirect())
)
return;
const next = entry.queuedPrompts.shift();
renderQueuedStrip();
dispatchPrompt({
text: next.text,
photo: next.photo,
photos: next.attachments,
steer: false,
fromDraft: false,
queuedItem: next,
replyTarget: next.replyTarget || null,
});
}
function dispatchPrompt({ text, photo, photos, steer, fromDraft, queuedItem, replyTarget: passedReply }) {
const attList =
Array.isArray(photos) && photos.length ? photos : photo ? [photo] : [];
if (
readOnly ||
!active() ||
liveQuestion ||
entry.sending ||
attList.some((a) => a.status === "pending" || a.status === "error")
)
return;
const version = entry.draftVersion || 0;
if (
fromDraft &&
text.trim() === "/model" &&
!attList.length &&
capability("composer_models")
) {
if (entry.modelPending) return;
openModelCommand(0, text.length);
return;
}
if (!String(text || "").trim() && !attList.length) return;
if (entry.modelPending) {
if (!fromDraft) return;
holdDraft(text, attList);
ctx.toast?.(t("Queued — will send once model change finishes."));
return;
}
const trimmedText = String(text || "").trim();
if (
!attList.length &&
trimmedText &&
(state.connection?.phase !== "ready" || state.cached) &&
M.outbox &&
outboxScopeKey()
) {
if (/^\/(clear|new)$/i.test(trimmedText)) {
ctx.error?.(Error(t("Reconnect to desktop first")));
return;
}
try {
const outboxReply = !isSlashCommand(trimmedText) && replyTarget ? { ...replyTarget } : null;
M.outbox.enqueue({
scopeKey: outboxScopeKey(),
hostId: ctx.activeHostId?.() || "",
deviceId: ctx.activeDeviceId?.() || "",
kind: "chat_prompt",
targetKey: outboxTargetKey(),
botId: resolvedBotId || opts.botId || null,
sessionId,
text,
...(outboxReply
? {
...(outboxReply.itemId ? { replyToItemId: outboxReply.itemId } : {}),
replyToExcerpt: outboxReply.excerpt,
}
: {}),
});
if (outboxReply) setReplyTarget(null);
entry.draftVersion = (entry.draftVersion || 0) + 1;
input.value = "";
drafts.delete(sessionId);
saveDrafts();
closeSuggestions();
sizeInput();
updateComposer();
ctx.toast?.(t("Queued offline — will send when reconnected."));
} catch (err) {
ctx.error?.(err);
}
return;
}
const hadLive = !!entry.live;
followLatest({ preserveHistory: true });
const photoAtts = attList.filter((a) => !isFileAttachment(a));
const fileAtts = attList.filter((a) => isFileAttachment(a));
const direct = sendsDirect(),
// The connection keeps the order, so plain text never waits for the message before it.
free = direct && !steer && !attList.length && !replyTarget && !isSlashCommand(text) && !isSessionExited();
if (entry.progress?.direct && optimisticText()) (entry.waiting ||= []).push(entry.progress);
const progress = {
phase: "sending",
direct,
after: +entry.items.at(-1)?.id || 0,
text,
photo: photoAtts.length > 0,
fileLabel: fileAtts.length ? fileAtts.map((a) => a.name || t("File")).join(", ") : "",
at: Date.now(),
canConfirm: entry.loaded && entry.bound,
generation: entry.generation,
lastState: state.sessions?.get(sessionId)?.state,
stamp: state.sessions?.get(sessionId)?.state_since_unix_ns,
ids: new Set(entry.items.map((item) => item.id)),
};
entry.progress = progress;
if (!free) entry.sending = true;
let clearedDraftOnSend = false;
let sendAccepted = false;
if (fromDraft && (entry.draftVersion || 0) === version && input.value === text) {
input.value = "";
drafts.delete(sessionId);
saveDrafts();
clearedDraftOnSend = true;
}
closeSuggestions();
if (hadLive) renderItems();
updateComposer();
syncProcessToggleButton();
pinLatestSoon();
let targetSessionId = sessionId;
let lockedNextEntry = null;
run(async () => {
try {
if (!active()) return;
const photoFields =
photoAtts.length > 1
? { photos: photoAtts.map((a) => a.prepared) }
: photoAtts.length === 1
? { photo: photoAtts[0].prepared }
: {};
const attachmentFields = fileAtts.length
? { attachments: fileAtts.map((a) => a.prepared.attachmentId) }
: {};
const curReply = isSlashCommand(text)
? null
: queuedItem
? normalizeReplyTarget(passedReply ?? queuedItem.replyTarget ?? null)
: replyTarget;
const hasReply = Boolean(curReply);
const supportsWorkroom = capability("bots_workroom");
const wireText = hasReply && !supportsWorkroom ? `[답글: ${curReply.excerpt}]\n${text}` : text;
const rpcPayload = {
action: "prompt",
session: sessionId,
text: wireText,
...(hasReply && supportsWorkroom
? {
...(curReply.itemId ? { reply_to_item_id: curReply.itemId } : {}),
reply_to_excerpt: curReply.excerpt,
}
: {}),
...(steer && capability("prompt_steer") ? { mode: "steer" } : {}),
...photoFields,
...attachmentFields,
};
if (attList.length > 0) {
const totalRawBytes = photoAtts.reduce(
(sum, a) => sum + estimatedPhotoBytes(a.prepared),
0,
);
const serialized = JSON.stringify(rpcPayload);
const requestBytes =
typeof TextEncoder === "function"
? new TextEncoder().encode(serialized).length
: serialized.length;
if (
totalRawBytes > MAX_PROMPT_PHOTO_HARD_RAW_BYTES ||
requestBytes > MAX_PROMPT_REQUEST_BYTES
) {
throw Object.assign(
Error(
t(
"Photos are too large to send together. Remove a photo or choose smaller images.",
),
),
{ definitive: true },
);
}
}
voiceCtl?.onSend?.(text);
const maybeClear = /^\/(clear|new)$/i.test(text.trim());
if (
maybeClear &&
!attList.length &&
supportsStructuredBotActions() &&
!connUnsupported(entry.botClearUnsupported)
) {
const clearRes = await clearBotContext();
if (!clearRes?.unsupported) {
sendAccepted = true;
if (
fromDraft &&
(entry.draftVersion || 0) === version &&
drafts.get(sessionId) === text
) {
drafts.delete(sessionId);
saveDrafts();
entry.notifyComposer?.({ version, text });
}
return;
}
}
const sendViaExitedResume = async () => {
if (!attList.length) {
const nextSid = Number(await opts.onSendExited(wireText));
if (!Number.isSafeInteger(nextSid) || nextSid <= 0) {
throw Object.assign(Error(t("Could not open bot chat")), { definitive: true });
}
targetSessionId = nextSid;
sendAccepted = true;
if (!queuedItem && hasReply && replyTarget === curReply) setReplyTarget(null);
progress.phase = "accepted";
entry.notifyComposer?.();
if (fromDraft) {
if (
(entry.draftVersion || 0) === version &&
drafts.get(sessionId) === text
) {
drafts.delete(sessionId);
saveDrafts();
entry.notifyComposer?.({ version, text });
}
}
return true;
}
const nextSid = Number(
await opts.onSendExited(undefined, { keepAttachments: true }),
);
if (!Number.isSafeInteger(nextSid) || nextSid <= 0) {
throw Object.assign(Error(t("Could not open bot chat")), { definitive: true });
}
rpcPayload.session = nextSid;
targetSessionId = nextSid;
if (state.chatCache) {
const nextEntry = state.chatCache.get(nextSid);
if (nextEntry) {
nextEntry.progress = {
...progress,
phase: "sending",
canConfirm: Boolean(nextEntry.loaded && nextEntry.bound),
generation: nextEntry.generation || "",
ids: new Set((nextEntry.items || []).map((item) => item.id)),
};
if (nextSid !== sessionId) {
lockedNextEntry = nextEntry;
nextEntry.sending = true;
}
nextEntry.notifyComposer?.();
}
}
return false;
};
if (
!maybeClear &&
isSessionExited() &&
typeof opts.onSendExited === "function"
) {
if (await sendViaExitedResume()) return;
}
if (maybeClear) entry.clearing = true;
let rpcRes;
try {
rpcRes = await ctx.rpc(rpcPayload);
} catch (rpcErr) {
if (
botSession &&
!maybeClear &&
rpcPayload.session === sessionId &&
typeof opts.onSendExited === "function" &&
rpcErr?.definitive &&
/bot session is not running/i.test(String(rpcErr?.message || ""))
) {
if (await sendViaExitedResume()) return;
rpcRes = await ctx.rpc(rpcPayload);
} else {
throw rpcErr;
}
}
sendAccepted = true;
if (!queuedItem && hasReply && replyTarget === curReply) setReplyTarget(null);
const switchedSid = Number(rpcRes?.session_id);
if (
Number.isSafeInteger(switchedSid) &&
switchedSid > 0 &&
switchedSid !== sessionId
) {
targetSessionId = switchedSid;
if (!rpcRes?.cleared) {
const cache = state.chatCache || (state.chatCache = new Map());
let nextEntry = cache.get(switchedSid);
if (!nextEntry) {
nextEntry = {
offset: 0,
items: [],
agent: entry.agent || "",
bound: false,
pages: [],
attachments: [],
};
cache.set(switchedSid, nextEntry);
}
nextEntry.progress = {
...progress,
phase: "accepted",
canConfirm: Boolean(nextEntry.loaded && nextEntry.bound),
generation: nextEntry.generation || "",
ids: new Set((nextEntry.items || []).map((item) => item.id)),
};
}
opts.onSessionSwitch?.(switchedSid);
const mountedNext = state.chatCache?.get?.(switchedSid);
mountedNext?.notifyComposer?.();
}
let didClear = false;
if (rpcRes?.cleared) {
didClear = true;
const prevAgent = entry.agent;
if (typeof rpcRes.cleared_at_ms === "number")
entry.clearedAtMs = rpcRes.cleared_at_ms;
entry.clearEpoch = (entry.clearEpoch || 0) + 1;
earlierEpoch++;
earlierQueued = false;
failedEarlier = false;
autoBlocked = null;
resetHistory = false;
refreshLatest = false;
failures = 0;
pollStatus.hidden = true;
following = true;
clearTranscript(true);
{
const sc = resolveChatDbScope();
if (sc && M.localDb) M.localDb.del(sc.hostId, sc.scope, "chat", String(sessionId));
if (sc && M.chatStorage?.remove) M.chatStorage.remove(sc.scope, sessionId);
}
entry.agent = rpcRes.agent || prevAgent || "";
entry.model = null;
if (liveQuestion?._fromLivePrompt) setQuestion(null);
entry.offset = 0;
entry.generation = "";
entry.initialized = false;
entry.latestRecovery = false;
entry.progress = null;
entry.queuedPrompts = [];
entry.queuePaused = false;
entry.questionDraft = null;
subscribed = false;
subscribedOffset = null;
subscribedConn = null;
if (inFlight) refreshPollQueued = true;
if (replyTarget) setReplyTarget(null);
renderItems();
} else progress.phase = "accepted";
entry.notifyComposer?.();
if (fromDraft) {
if (
(entry.draftVersion || 0) === version &&
drafts.get(sessionId) === text
) {
drafts.delete(sessionId);
saveDrafts();
entry.notifyComposer?.({ version, text });
}
if (attList.length) {
const sentSet = new Set(attList);
entry.attachments = (entry.attachments || []).filter(
(a) => !sentSet.has(a),
);
syncEntryPhoto();
}
}
if (targetSessionId !== sessionId) {
const nextEntry = state.chatCache?.get?.(targetSessionId);
if (nextEntry?.progress && nextEntry.progress.phase === "sending") {
nextEntry.progress.phase = "accepted";
nextEntry.notifyComposer?.();
}
}
if (!disposed) {
await pollNow();
if (didClear) refreshStatus(true).catch(() => {});
if (shouldPollBotChatState()) refreshBotChatState(true).catch(() => {});
await ctx.refresh?.();
} else if (targetSessionId !== sessionId) {
const nextEntry = state.chatCache?.get?.(targetSessionId);
await nextEntry?.pollNow?.();
await ctx.refresh?.();
}
} catch (error) {
const message = cleanRpcError(error, t);
const isDefinitive = Boolean(error?.definitive && !error?.transport);
if (progress.phase === "sending") {
progress.phase = "error";
progress.error = message;
progress.definitive = isDefinitive;
}
if (
clearedDraftOnSend &&
!sendAccepted &&
targetSessionId === sessionId &&
text
) {
if ((disposed || !input.value) && !drafts.get(sessionId)) {
drafts.set(sessionId, text);
saveDrafts();
entry.notifyComposer?.({ restore: true, text });
} else if (free) queuedItem = { id: ++queueSeq, text };
}
if (targetSessionId !== sessionId) {
const nextEntry = state.chatCache?.get?.(targetSessionId);
let restoredText = false;
if (fromDraft) {
if (text && !drafts.get(targetSessionId)) {
drafts.set(targetSessionId, text);
if (drafts.get(sessionId) === text) drafts.delete(sessionId);
saveDrafts();
if (nextEntry) nextEntry.draftVersion = (nextEntry.draftVersion || 0) + 1;
restoredText = true;
}
if (attList.length && nextEntry) {
const migratedSet = new Set(attList);
entry.attachments = (entry.attachments || []).filter((a) => !migratedSet.has(a));
syncEntryPhoto();
const existingAtts = Array.isArray(nextEntry.attachments)
? nextEntry.attachments
: nextEntry.photo
? [nextEntry.photo]
: [];
const mergedAtts = [...existingAtts];
for (const a of attList) {
if (!mergedAtts.includes(a)) mergedAtts.push(a);
}
nextEntry.attachments = mergedAtts;
nextEntry.photo = mergedAtts[0] || null;
nextEntry.photoVersion = (nextEntry.photoVersion || 0) + 1;
}
}
if (nextEntry) {
if (nextEntry.progress && nextEntry.progress.phase === "sending") {
nextEntry.progress.phase = "error";
nextEntry.progress.error = message;
nextEntry.progress.definitive = isDefinitive;
}
nextEntry.notifyComposer?.(restoredText ? { restore: true, text } : undefined);
}
}
if (queuedItem) {
queuedItem.failed = true;
entry.queuePaused = true;
entry.queuedPrompts ||= [];
entry.queuedPrompts.unshift(queuedItem);
}
throw Object.assign(Error(message), {
...(error?.definitive ? { definitive: true } : {}),
...(error?.transport ? { transport: true } : {}),
...(error?.code !== undefined ? { code: error.code } : {}),
...(error?.data !== undefined ? { data: error.data } : {}),
});
} finally {
entry.clearing = false;
if (!free) entry.sending = false;
if (lockedNextEntry) {
lockedNextEntry.sending = false;
lockedNextEntry.notifyComposer?.();
}
entry.notifyComposer?.();
}
});
}
let lastAttachmentSig = null;
function updateComposer(sent) {
updateStatus();
let cleared = false;
// Completion belongs to the shared draft version, including a newly mounted composer.
if (
sent &&
!sent.restore &&
(entry.draftVersion || 0) === sent.version &&
input.value === sent.text
) {
input.value = "";
cleared = true;
} else if (
sent?.restore &&
!input.value &&
typeof sent.text === "string" &&
sent.text
) {
input.value = sent.text;
}
if (liveQuestion) syncDraft();
sizeInput();
syncOptimistic();
if (cleared) pinLatestSoon();
input.disabled = readOnly || !!liveQuestion;
input.readOnly = readOnly;
composer.dataset.readonly = readOnly ? "true" : "false";
if (readOnly) {
if (replyTarget) setReplyTarget(null);
input.placeholder = t("Read-only archive");
}
modelBtn.disabled =
readOnly ||
!!entry.modelPending ||
!!entry.agentSwitchPending ||
state.connection?.phase !== "ready";
const nextAccept = capability("file_attachments") ? "" : "image/*";
if (photoPicker.accept !== nextAccept) photoPicker.accept = nextAccept;
attachBtn.setAttribute?.(
"aria-label",
t(capability("file_attachments") ? "Attach file or photo" : "Photo"),
);
const atts = currentAttachments();
attachBtn.disabled =
readOnly || !!liveQuestion || entry.sending || atts.length >= MAX_PHOTOS;
voiceCtl?.setDisabled?.(readOnly || !!liveQuestion || !!entry.sending);
syncWorkingControls();
renderQueuedStrip();
Promise.resolve().then(() => {
if (!disposed) flushQueued();
});
const attSig = atts.length
? JSON.stringify(
atts.map((a) => [
a.version,
a.kind || "photo",
a.name || "",
a.status || "",
a.error || "",
a.prepared?.mime || "",
a.prepared?.data?.length || 0,
a.prepared?.attachmentId || "",
Boolean(entry.sending),
]),
)
: "";
if (attSig === lastAttachmentSig) return;
const prevWasEmpty = !lastAttachmentSig;
lastAttachmentSig = attSig;
attachment.replaceChildren();
if (!atts.length) {
if (!prevWasEmpty) syncComposerHeight();
return;
}
for (const att of atts) {
const isFile = isFileAttachment(att);
const chip = el(
"div",
undefined,
isFile ? "chat-attachment-chip chat-attachment-file" : "chat-attachment-chip",
);
chip.dataset.status = att.status || "pending";
const statusMsg =
att.status === "pending"
? t(isFile ? "Uploading file…" : "Preparing photo…")
: att.status === "error"
? att.error ||
t(
isFile
? "File upload failed. Retry or remove it."
: "Photo preparation failed. Retry or remove it.",
)
: t(
isFile
? "File ready. It will be sent with this message."
: "Photo ready. It will be sent with this message.",
);
const fullLabel = `${att.name}: ${statusMsg}`;
chip.title = fullLabel;
chip.setAttribute("aria-label", fullLabel);
if (!isFile) {
if (att.status === "ready" && att.prepared?.data) {
const img = el("img", undefined, "chat-photo-thumb"),
src = `data:${att.prepared.mime || "image/jpeg"};base64,${att.prepared.data}`;
img.alt = "";
img.src = src;
img.setAttribute("alt", "");
img.setAttribute("src", src);
chip.append(img);
} else if (att.status === "error") {
chip.append(el("span", statusMsg, "chat-attachment-meta danger"));
} else {
chip.append(el("span", "…", "chat-attachment-badge muted"));
}
} else {
chip.append(
el(
"span",
att.name || t("File"),
att.status === "error" ? "chat-attachment-name danger" : "chat-attachment-name",
),
);
if (att.status !== "ready") {
chip.append(
el(
"span",
statusMsg,
att.status === "error"
? "chat-attachment-meta danger"
: "chat-attachment-meta muted",
),
);
}
}
if (att.status === "error") {
const retryAttBtn = button(
t(isFile ? "Retry file" : "Retry photo"),
() => {
if (entry.sending) return;
if (isFile) prepareFile(att.file, att);
else preparePhoto(att.file, att);
},
"ghost small chat-attachment-retry",
);
retryAttBtn.disabled = !!entry.sending;
chip.append(retryAttBtn);
}
const removeLabel = t(isFile ? "Remove file" : "Remove photo");
const removeBtn = button(
removeLabel,
() => {
if (entry.sending) return;
const hadFocus = globalThis.document?.activeElement === input;
if (entry.progress?.phase === "error") entry.progress = null;
entry.photoVersion++;
entry.attachments = (entry.attachments || []).filter(
(a) => a !== att,
);
syncEntryPhoto();
updateComposer();
if (hadFocus) input.focus?.();
},
"chat-attachment-remove",
);
removeBtn.type = "button";
removeBtn.setAttribute("aria-label", removeLabel);
removeBtn.title = removeLabel;
removeBtn.disabled = !!entry.sending;
chip.append(removeBtn);
attachment.append(chip);
}
syncComposerHeight();
}
async function prepareFile(file, targetAtt = null) {
entry.attachments ||= [];
if (!targetAtt && entry.attachments.length >= MAX_PHOTOS) return;
const version = ++entry.photoVersion;
const att = targetAtt || {
file,
kind: "file",
name: file.name || t("File"),
};
att.kind = "file";
att.status = "pending";
att.version = version;
delete att.error;
if (!targetAtt) entry.attachments.push(att);
syncEntryPhoto();
updateComposer();
try {
const prepared = await ctx.attachFile?.(sessionId, file, { prepare: true });
if (att.version !== version || !entry.attachments.includes(att)) return;
if (!prepared?.attachmentId)
throw new Error(t("File upload unavailable"));
att.status = "ready";
att.prepared = { kind: "file", attachmentId: prepared.attachmentId };
} catch (error) {
if (att.version === version && entry.attachments.includes(att)) {
att.status = "error";
att.error = cleanRpcError(error, t);
}
}
syncEntryPhoto();
entry.notifyComposer?.();
}
async function preparePhoto(file, targetAtt = null) {
entry.attachments ||= [];
if (!targetAtt && entry.attachments.length >= MAX_PHOTOS) return;
const version = ++entry.photoVersion;
const att = targetAtt || {
file,
kind: "photo",
name: file.name || t("Photo"),
};
att.kind = "photo";
att.status = "pending";
att.version = version;
delete att.error;
if (!targetAtt) entry.attachments.push(att);
const photoAtts = entry.attachments.filter((a) => !isFileAttachment(a));
const count = Math.max(1, photoAtts.length);
const perPhotoMax = Math.floor(MAX_PROMPT_PHOTO_RAW_BYTES / count);
att.budgetBytes = count > 1 ? perPhotoMax : MAX_PROMPT_PHOTO_RAW_BYTES;
if (!targetAtt && count > 1) {
for (const other of photoAtts) {
if (other === att || !other.file) continue;
const overBudget =
(other.status === "ready" &&
estimatedPhotoBytes(other.prepared) > perPhotoMax) ||
(other.status === "pending" &&
(other.budgetBytes ?? MAX_PROMPT_PHOTO_RAW_BYTES) > perPhotoMax);
if (overBudget) {
void preparePhoto(other.file, other);
}
}
}
syncEntryPhoto();
updateComposer();
try {
const photoOpts =
count > 1 ? { prepare: true, maxBytes: perPhotoMax } : { prepare: true };
const prepared = await ctx.photo?.(sessionId, file, photoOpts);
if (att.version !== version || !entry.attachments.includes(att)) return;
if (!prepared?.mime || !prepared?.data)
throw new Error(t("Photo preparation unavailable"));
const finalCount = Math.max(
1,
entry.attachments.filter((a) => !isFileAttachment(a)).length,
);
const finalCap = Math.floor(MAX_PROMPT_PHOTO_RAW_BYTES / finalCount);
if (
finalCount > 1 &&
estimatedPhotoBytes(prepared) > finalCap &&
(att.budgetBytes ?? MAX_PROMPT_PHOTO_RAW_BYTES) > finalCap
) {
void preparePhoto(file, att);
return;
}
att.status = "ready";
att.prepared = prepared;
} catch (error) {
if (att.version === version && entry.attachments.includes(att)) {
att.status = "error";
att.error = cleanRpcError(error, t);
}
}
syncEntryPhoto();
entry.notifyComposer?.();
}
function triggerStop(e) {
e.preventDefault();
if (e.detail > 1 || !active() || stopDisabled()) return;
entry.stopping = true;
const stamp = state.sessions?.get(sessionId)?.state_since_unix_ns || null;
entry.stopCooldownStamp = stamp;
entry.stopCooldownUntil = Date.now() + 1800;
clearTimeout(stopCooldownTimer);
stopCooldownTimer = setTimeout(() => {
stopCooldownTimer = null;
if (!disposed) updateComposer();
}, 1800);
stopCooldownTimer?.unref?.();
updateComposer();
run(async () => {
try {
let res;
const useStructuredInterrupt = Boolean(
supportsStructuredBotActions() && !connUnsupported(entry.botInterruptUnsupported),
);
if (useStructuredInterrupt) {
try {
res = await ctx.rpc({
action: "bots.chat.interrupt",
bot_id: resolvedBotId,
session_id: sessionId,
});
} catch (intErr) {
if (isUnsupportedStructuredAction(intErr)) {
entry.botInterruptUnsupported = state.connection?.generation ?? true;
if (capability("chat_interrupt")) {
res = await ctx.rpc({ action: "interrupt", session: sessionId });
} else {
throw intErr;
}
} else {
throw intErr;
}
}
} else {
res = await ctx.rpc({ action: "interrupt", session: sessionId });
}
if (typeof res?.session_state === "string" && res.session_state) {
applyAuthoritativeSessionState(res.session_state);
}
if (res?.interrupted === false) {
entry.stopCooldownUntil = 0;
entry.stopCooldownStamp = null;
clearTimeout(stopCooldownTimer);
stopCooldownTimer = null;
if (ownsEntry()) await ctx.refresh?.();
} else if (!disposed) {
await pollNow();
refreshBotChatState(true).catch(() => {});
await ctx.refresh?.();
for (const delay of [350, 1000]) {
scheduleShortTimer(() => {
if (disposed || !isWorkingSession()) return;
pollNow().catch?.(() => {});
refreshBotChatState(true).catch?.(() => {});
ctx.refresh?.().catch?.(() => {});
}, delay);
}
}
} catch (err) {
entry.stopCooldownUntil = 0;
entry.stopCooldownStamp = null;
clearTimeout(stopCooldownTimer);
stopCooldownTimer = null;
throw err;
} finally {
entry.stopping = false;
if (!disposed) updateComposer();
else entry.notifyComposer?.();
}
});
}
sendBtn.addEventListener("click", (e) => {
if (!isStopMode() || sendBtn.disabled) return;
triggerStop(e);
});
stopBtn.addEventListener("click", (e) => {
if (!isWorkingSession() || stopBtn.disabled) return;
triggerStop(e);
});
composer.addEventListener("submit", (e) => {
e.preventDefault();
if (readOnly) return;
if (!suggestions.hidden) {
if (isSheetPicker(picker)) return;
closeSuggestions();
}
dispatchPrompt({
text: input.value,
photos: currentAttachments(),
steer: false,
fromDraft: true,
});
});
const liveCard = el("section", undefined, "chat-live-question"),
liveCopy = el("div", undefined, "live-question-copy"),
liveTitle = el("strong"),
liveOpen = button(
t("Answer question"),
() => openQuestion(),
"secondary live-question-open",
);
liveCard.hidden = true;
liveCard.setAttribute("aria-label", t("Current question"));
liveCopy.append(
el("small", t("Current question"), "live-question-label"),
liveTitle,
);
liveCard.append(liveCopy, liveOpen);
const skeleton = el("div", undefined, "chat-skeleton");
skeleton.setAttribute("aria-hidden", "true");
skeleton.append(
el("div", undefined, "chat-skeleton-bar short"),
el("div", undefined, "chat-skeleton-bar long"),
el("div", undefined, "chat-skeleton-bar medium"),
);
skeleton.hidden = true;
const streamingDots = el("div", undefined, "chat-streaming-dots");
streamingDots.setAttribute("aria-hidden", "true");
streamingDots.append(el("span"), el("span"), el("span"));
streamingDots.hidden = true;
actionsDialog.addEventListener("cancel", (e) => {
e.preventDefault();
closeActionsSheet();
});
bindBackdropDismiss(actionsDialog, () => closeActionsSheet());
let searchOpen = false,
searchQuery = "",
searchHits = [],
searchIdx = -1,
searchComp = false,
searchCompEndedAt = 0,
hadSearchMarks = false;
function clearSearchMarks(container) {
if (!container?.querySelectorAll) return;
for (const mark of Array.from(container.querySelectorAll("mark.chat-search-mark"))) {
const parent = mark.parentNode;
if (!parent) continue;
parent.replaceChild(globalThis.document.createTextNode(mark.textContent || ""), mark);
parent.normalize?.();
}
}
function highlightSearchInCard(card, qLower, isActiveCard) {
if (!qLower || !card?.querySelectorAll || typeof globalThis.document?.createTextNode !== "function") return null;
const qLen = qLower.length;
let firstMark = null;
const walk = (node) => {
if (!node) return;
if (node.nodeType === 1) {
const tag = String(node.tagName || "").toUpperCase();
if (tag === "BUTTON" || tag === "FOOTER" || tag === "MARK" || tag === "SVG" || tag === "SCRIPT" || tag === "STYLE") return;
for (const child of Array.from(node.childNodes || [])) walk(child);
return;
}
if (node.nodeType !== 3) return;
const val = node.nodeValue || "";
const lower = val.toLowerCase();
let pos = lower.indexOf(qLower);
if (pos < 0) return;
const parent = node.parentNode;
if (!parent) return;
let cursor = 0;
while (pos >= 0) {
if (pos > cursor) parent.insertBefore(globalThis.document.createTextNode(val.slice(cursor, pos)), node);
const mark = el("mark", val.slice(pos, pos + qLen), isActiveCard && !firstMark ? "chat-search-mark chat-search-mark-active" : "chat-search-mark");
if (!firstMark) firstMark = mark;
parent.insertBefore(mark, node);
cursor = pos + qLen;
pos = lower.indexOf(qLower, cursor);
}
if (cursor < val.length) parent.insertBefore(globalThis.document.createTextNode(val.slice(cursor)), node);
parent.removeChild(node);
};
walk(card);
return firstMark;
}
function applySearch(shouldScroll = true) {
if (!searchOpen && !hadSearchMarks) return;
const q = searchOpen ? String(searchQuery || "").trim().toLowerCase() : "";
clearSearchMarks(feed);
const cardsList = Array.from(feed.children || []).filter((n) =>
String(n.className || "").split(/\s+/).includes("chat-card"),
);
for (const n of cardsList) {
setClass(n, "chat-search-hit", false);
setClass(n, "chat-search-active", false);
}
if (!q) {
hadSearchMarks = false;
searchHits = [];
searchIdx = -1;
searchCount.textContent = searchOpen && searchInput.value ? t("No matches") : "";
searchPrevBtn.disabled = true;
searchNextBtn.disabled = true;
return;
}
searchHits = cardsList.filter((n) =>
String(n.textContent || "").toLowerCase().includes(q),
);
for (const n of searchHits) setClass(n, "chat-search-hit", true);
if (!searchHits.length) {
hadSearchMarks = false;
searchIdx = -1;
searchCount.textContent = t("No matches");
searchPrevBtn.disabled = true;
searchNextBtn.disabled = true;
return;
}
hadSearchMarks = true;
if (searchIdx < 0 || searchIdx >= searchHits.length) searchIdx = 0;
const activeCard = searchHits[searchIdx];
setClass(activeCard, "chat-search-active", true);
let activeMark = null;
for (const n of searchHits) {
const mark = highlightSearchInCard(n, q, n === activeCard);
if (n === activeCard) activeMark = mark;
}
searchCount.textContent = `${searchIdx + 1} / ${searchHits.length}`;
searchPrevBtn.disabled = false;
searchNextBtn.disabled = false;
if (shouldScroll) {
following = false;
syncJumpButton();
syncLiveCardVisibility();
(activeMark || activeCard).scrollIntoView?.({ block: "center", inline: "nearest" });
}
}
function stepSearch(delta) {
if (!searchHits.length) return;
searchIdx = (searchIdx + delta + searchHits.length) % searchHits.length;
applySearch();
}
function openSearch() {
searchOpen = true;
searchBar.hidden = false;
applySearch();
searchInput.focus?.();
}
function closeSearch() {
searchOpen = false;
searchQuery = "";
searchInput.value = "";
searchBar.hidden = true;
applySearch();
input.focus?.();
}
function toggleSearch() {
if (searchOpen) closeSearch();
else openSearch();
}
searchInput.addEventListener("compositionstart", () => { searchComp = true; });
searchInput.addEventListener("compositionend", () => { searchComp = false; searchCompEndedAt = Date.now(); });
searchInput.addEventListener("input", () => {
searchQuery = searchInput.value;
searchIdx = 0;
applySearch();
});
searchInput.addEventListener("keydown", (e) => {
if (e.key === "Escape") {
e.preventDefault?.();
closeSearch();
} else if (e.key === "Enter") {
if (isImeEnterEvent(e, searchCompEndedAt, searchComp)) return;
e.preventDefault?.();
stepSearch(e.shiftKey ? -1 : 1);
}
});
const onDocKeyDown = (e) => {
if (!active() || !isVisible()) return;
if (e.key === "Escape") {
if (!suggestions.hidden && !suggestions.dataset.pending) {
const wasSheet = isSheetPicker(picker);
e.preventDefault?.();
closeSuggestions();
if (wasSheet) focusInputIfDesktop();
else input.focus?.();
return;
}
if (actionsDialog.open) {
e.preventDefault?.();
closeActionsSheet();
return;
}
}
if (
(e.metaKey || e.ctrlKey) &&
!e.altKey &&
String(e.key || "").toLowerCase() === "f"
) {
e.preventDefault?.();
openSearch();
}
};
globalThis.document?.addEventListener?.("keydown", onDocKeyDown);
floatLiveCard = liveCard;
floatRateBanner = rateLimitBanner;
resize?.observe(liveCard);
resize?.observe(rateLimitBanner);
shell.append(history, pollStatus, searchBar, feed, skeleton, streamingDots, processToggleBtn, jumpBtn, liveCard, rateLimitBanner, composer, actionsDialog);
root.replaceChildren(shell);
// Only a complete live terminal screen supplies an answer target. Historical cards stay inert.
let liveQuestion = null,
activeQuestionKey = null,
replyPanel = null;
const isWriteInLabel = (label) =>
/^(?:other(?:\b|[ (])|type something|write[- ]?in|직접 입력|기타)/i.test(
label || "",
);
const compactQuestionText = (value) =>
String(value || "").replace(/[\s`]+/g, "");
function matchesLiveQuestion(item, question) {
if (
!item ||
item.kind !== "question" ||
!question ||
Boolean(item.multi_select) !== Boolean(question.multiple) ||
!Array.isArray(item.options) ||
item.options.length < 2 ||
!Array.isArray(question.choices) ||
question.choices.length < item.options.length
)
return false;
return item.options.every((opt, index) => {
const choice = compactQuestionText(question.choices[index]?.label),
label = compactQuestionText(opt?.label),
withDesc = opt?.description
? compactQuestionText(`${opt.label} ${opt.description}`)
: label;
return Boolean(label) && (choice === label || choice === withDesc);
});
}
function computeActiveQuestionKey() {
if (!liveQuestion || !entry.items.length) return null;
for (let idx = entry.items.length - 1; idx >= 0; idx--) {
const item = entry.items[idx];
if (item.kind === "question") {
if (matchesLiveQuestion(item, liveQuestion))
return itemKey(item, idx);
continue;
}
if (item.kind === "reasoning") continue;
break;
}
return null;
}
function syncLiveCardVisibility() {
if (!liveCard) return;
liveCard.hidden =
!liveQuestion || Boolean(activeQuestionKey && following && !entry.live);
syncComposerHeight();
}
function findTrailingPermissionIndex() {
for (let idx = entry.items.length - 1; idx >= 0; idx--) {
const item = entry.items[idx];
if (item.kind === "permission") return idx;
if (item.kind === "reasoning" || item.kind === "question") continue;
break;
}
return -1;
}
let fallbackPermCard = null,
fallbackPermMode = null,
fallbackPermBusy = false;
function fillLivePromptControls(children, itemText, lp, isBusy, setBusy) {
if (lp?.kind === "numbered_menu" && Array.isArray(lp.options) && lp.options.length) {
if (lp.is_plan_approval) children.push(el("span", t("Plan approval"), "chat-plan-badge"));
children.push(el("p", itemText || lp.prompt || "", "chat-p"));
const row = el("div", undefined, "chat-perm-actions");
if (lp.multi_select) {
const selected = new Set();
const checkedList = Array.isArray(lp.checked) ? lp.checked : [];
lp.options.forEach((opt, optIdx) => {
if (opt?.checked || checkedList.includes(optIdx)) selected.add(optIdx);
});
const submitBtn = button(
t("Submit"),
() =>
run(async () => {
setBusy(true);
try {
await ctx.rpc({
action: "live_prompt_reply",
session: sessionId,
expected_prompt: lp.prompt || itemText || "",
multi_selected: [...selected].sort((a, b) => a - b),
});
if (!disposed) {
await pollNow();
await refreshStatus(true);
}
} finally {
setBusy(false);
}
}),
"primary small",
);
const syncMulti = () => {
submitBtn.disabled = isBusy || state.connection?.phase !== "ready" || selected.size === 0;
};
lp.options.forEach((opt, optIdx) => {
const baseLabel = opt.label || String(optIdx + 1);
const paintBtn = (btn) => {
const on = selected.has(optIdx);
btn.textContent = `${on ? "☑ " : "☐ "}${baseLabel}`;
btn.className = on ? "primary small" : "secondary small";
btn.setAttribute("aria-pressed", String(on));
};
const b = button(
baseLabel,
() => {
if (selected.has(optIdx)) selected.delete(optIdx);
else selected.add(optIdx);
paintBtn(b);
syncMulti();
},
"secondary small",
);
paintBtn(b);
b.disabled = isBusy || state.connection?.phase !== "ready";
row.append(b);
});
syncMulti();
row.append(submitBtn);
} else {
lp.options.forEach((opt, optIdx) => {
const b = button(
opt.label || String(optIdx + 1),
() =>
run(async () => {
setBusy(true);
try {
await ctx.rpc({
action: "live_prompt_reply",
session: sessionId,
expected_prompt: lp.prompt || itemText || "",
choice: optIdx,
});
if (!disposed) {
await pollNow();
await refreshStatus(true);
}
} finally {
setBusy(false);
}
}),
optIdx === 0 ? "primary small" : "secondary small",
);
b.disabled = isBusy || state.connection?.phase !== "ready";
row.append(b);
});
}
children.push(row);
if (lp.allows_other) {
const otherIdx = lp.options.findIndex((o) => isWriteInLabel(o?.label));
const targetIdx = otherIdx >= 0 ? otherIdx : lp.options.length - 1;
const permOtherInput = el("input");
permOtherInput.type = "text";
permOtherInput.placeholder = t("Other (write-in)…");
permOtherInput.setAttribute("aria-label", t("Other answer notes"));
const permOtherBtn = button(
t("Send other"),
() => {
const customText = String(permOtherInput.value || "").trim();
if (!customText || isBusy) return;
run(async () => {
setBusy(true);
try {
await ctx.rpc({
action: "live_prompt_reply",
session: sessionId,
expected_prompt: lp.prompt || itemText || "",
choice: targetIdx,
custom_text: customText,
});
permOtherInput.value = "";
if (!disposed) {
await pollNow();
await refreshStatus(true);
}
} finally {
setBusy(false);
}
});
},
"primary small chat-other-submit",
);
permOtherBtn.disabled = isBusy || state.connection?.phase !== "ready" || !String(permOtherInput.value || "").trim();
permOtherInput.addEventListener("input", () => {
permOtherBtn.disabled = isBusy || state.connection?.phase !== "ready" || !String(permOtherInput.value || "").trim();
});
bindImeEnter(permOtherInput, (ev) => {
if (!permOtherBtn.disabled) {
ev.preventDefault?.();
permOtherBtn.click?.();
}
});
const permOtherRow = el("div", undefined, "chat-other-row");
permOtherRow.append(permOtherInput, permOtherBtn);
children.push(permOtherRow);
}
return true;
}
if (lp?.kind === "yes_no") {
children.push(el("p", itemText || lp.prompt || "", "chat-p"));
const row = el("div", undefined, "chat-perm-actions");
for (const [label, yesNo, cls] of [
[t("Approve"), true, "primary small"],
[t("Reject"), false, "secondary small"],
]) {
const b = button(
label,
() =>
run(async () => {
setBusy(true);
try {
await ctx.rpc({
action: "live_prompt_reply",
session: sessionId,
expected_prompt: lp.prompt || itemText || "",
yes: yesNo,
});
if (!disposed) {
await pollNow();
await refreshStatus(true);
}
} finally {
setBusy(false);
}
}),
cls,
);
b.disabled = isBusy || state.connection?.phase !== "ready";
row.append(b);
}
children.push(row);
return true;
}
return false;
}
function syncLiveFallbackPrompt() {
const statusLp = matchesChatAgent(entry.composerStatus?.agent) ? entry.composerStatus?.live_prompt : null;
const lp = capability("live_prompt_reply") ? statusLp : null;
const hasPermItem = findTrailingPermissionIndex() >= 0;
const show = Boolean(
lp &&
((lp.kind === "numbered_menu" && Array.isArray(lp.options) && lp.options.length) || lp.kind === "yes_no") &&
!hasPermItem &&
!activeQuestionKey &&
!(lp.kind === "numbered_menu" && liveQuestion),
);
if (!show) {
if (fallbackPermCard) {
fallbackPermCard.remove();
resize?.unobserve(fallbackPermCard);
fallbackPermCard = null;
fallbackPermMode = null;
syncProcessToggleButton();
syncJumpButton();
}
return;
}
const modeKey = JSON.stringify([lp, fallbackPermBusy, state.connection?.phase === "ready"]);
if (!fallbackPermCard) {
fallbackPermCard = el("article", undefined, "chat-card chat-permission");
fallbackPermCard.dataset.livePermission = "true";
fallbackPermMode = null;
}
for (const child of Array.from(feed.children || []))
if (child.className === "chat-empty") child.remove();
const before = tailOf(...sentCards.values(), streamingCard, structuredPromptCard);
if (fallbackPermCard.parentElement !== feed || (before && fallbackPermCard.nextSibling !== before)) {
feed.insertBefore(fallbackPermCard, before);
resize?.observe(fallbackPermCard);
}
if (fallbackPermMode === modeKey) return;
fallbackPermMode = modeKey;
const children = [
el("header", `${t("Permission")} • ${t(lp.is_plan_approval ? "Plan approval" : "Approval")}`, "chat-role"),
];
fillLivePromptControls(children, lp.prompt || "", lp, fallbackPermBusy, (busy) => {
fallbackPermBusy = busy;
fallbackPermMode = null;
if (!disposed) syncLiveFallbackPrompt();
});
fallbackPermCard.replaceChildren(...children);
syncProcessToggleButton();
pinLatest();
}
function syncQuestionCards() {
activeQuestionKey = computeActiveQuestionKey();
for (const card of cards.values()) {
card._syncQuestion?.();
card._syncPermission?.();
}
}
const draftFor = (question) => {
if (entry.questionDraft?.identity !== question.identity)
entry.questionDraft = {
identity: question.identity,
selected: question.multiple
? question.choices.flatMap((choice, i) =>
choice.checked ? [i] : [],
)
: [],
};
return entry.questionDraft;
};
const panelOpen = (panel) =>
panel &&
(!("isConnected" in panel.root) || panel.root.isConnected) &&
panel.root.closest?.("dialog")?.open !== false;
function setQuestion(question, status = {}) {
if (disposed) return;
if (!question && status.settled) entry.questionDraft = null;
if (!question && !liveQuestion && !status.settled && !activeQuestionKey) return;
liveQuestion = question;
const prevActive = activeQuestionKey;
syncQuestionCards();
renderLiveQuestion();
if (activeQuestionKey && activeQuestionKey !== prevActive)
pinLatestSoon();
if (panelOpen(replyPanel)) renderReplyPanel(replyPanel);
}
function renderLiveQuestion() {
syncLiveCardVisibility();
syncProcessToggleButton();
updateComposer();
syncAgent();
if (!liveQuestion) {
updateStatus();
return;
}
const question = liveQuestion,
draft = draftFor(question);
liveTitle.textContent = question.title || t("Choose an answer");
liveOpen.textContent = t(
draft.selected.length ? "Continue answering" : "Answer question",
);
liveOpen.setAttribute("aria-label", liveOpen.textContent);
liveOpen.disabled = !question.enabled || entry.questionSending;
updateStatus();
}
function openQuestion() {
const question = opts.getQuestion?.() || liveQuestion;
if (!question || !question.enabled || disposed) return;
liveQuestion = question;
draftFor(question);
ctx.sheet(t("Answer question"), [], undefined, (body) => {
const root = el("section", undefined, "question-reply-panel"),
list = el("div", undefined, "question-reply-options"),
heading = el("div", undefined, "question-reply-heading"),
title = el("h3", question.title || t("Choose an answer")),
kind = el(
"p",
t(
question.multiple
? "Select one or more answers"
: "Select one answer",
),
"muted",
),
status = el("p", undefined, "question-reply-status"),
footer = el("div", undefined, "question-reply-footer");
status.setAttribute("role", "status");
heading.append(title, kind);
const close = button(
t("Close"),
() => ctx.closeSheet?.(),
"icon-button question-reply-close",
"close",
);
heading.append(close);
const send = button(
t("Send answer"),
() => submitQuestion(panel),
"primary question-reply-send",
),
write = button(
t("Write an answer in Term"),
() => {
ctx.closeSheet?.();
switchToTerm();
},
"ghost question-reply-write",
);
const panel = {
root,
list,
status,
send,
footer,
question,
buttons: [],
error: "",
};
replyPanel = panel;
const draft = draftFor(question);
list.setAttribute("role", question.multiple ? "group" : "radiogroup");
list.setAttribute(
"aria-label",
question.title || t("Choose an answer"),
);
question.choices.forEach((choice, index) => {
const row = button(
"",
() => {
if (
!liveQuestion?.enabled ||
entry.questionSending ||
liveQuestion.identity !== question.identity
)
return;
const selected = draft.selected;
draft.changed = true;
draft.selected = question.multiple
? selected.includes(index)
? selected.filter((i) => i !== index)
: [...selected, index]
: [index];
panel.error = "";
renderReplyPanel(panel);
renderLiveQuestion();
},
"question-reply-choice",
);
row.setAttribute("aria-label", choice.label);
row.setAttribute("role", question.multiple ? "checkbox" : "radio");
const mark = el("span", undefined, "question-reply-check"),
label = el("span", choice.label, "question-reply-label");
mark.setAttribute("aria-hidden", "true");
row.append(mark, label);
panel.buttons.push({ row, mark, index });
list.append(row);
row.addEventListener("keydown", (event) => {
if (
question.multiple ||
!["ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight"].includes(
event.key,
)
)
return;
event.preventDefault();
const offset = ["ArrowDown", "ArrowRight"].includes(event.key)
? 1
: panel.buttons.length - 1,
target = panel.buttons[(index + offset) % panel.buttons.length];
target.row.click?.();
target.row.focus?.();
});
});
const lpForModal =
capability("live_prompt_reply") &&
matchesChatAgent(entry.composerStatus?.agent)
? entry.composerStatus?.live_prompt
: null;
const otherModalIndex =
lpForModal?.kind === "numbered_menu" && lpForModal.allows_other
? question.choices.findIndex((c) => isWriteInLabel(c?.label))
: -1;
let otherRow = null;
if (otherModalIndex >= 0) {
const otherInput = el("input");
otherInput.type = "text";
otherInput.placeholder = t("Other (write-in)…");
otherInput.setAttribute("aria-label", t("Other answer notes"));
const otherBtn = button(
t("Send other"),
() => {
const txt = String(otherInput.value || "").trim();
if (!txt || entry.questionSending || disposed) return;
run(async () => {
entry.questionSending = true;
panel.error = "";
renderReplyPanel(panel);
renderLiveQuestion();
try {
await ctx.rpc({
action: "live_prompt_reply",
session: sessionId,
expected_prompt: lpForModal.prompt || question.title || "",
choice: otherModalIndex,
custom_text: txt,
});
if (disposed || ctx.signal?.aborted) return;
otherInput.value = "";
if (panelOpen(panel)) ctx.closeSheet?.();
ctx.toast?.(t("Answer sent"));
await pollNow();
await refreshStatus(true);
} catch (err) {
if (!disposed && panelOpen(panel)) {
panel.error = cleanRpcError(err, t);
renderReplyPanel(panel);
}
} finally {
entry.questionSending = false;
if (!disposed) {
renderLiveQuestion();
if (panelOpen(panel)) renderReplyPanel(panel);
updateComposer();
}
}
});
},
"primary small chat-other-submit",
);
otherBtn.disabled = true;
otherInput.addEventListener("input", () => {
otherBtn.disabled = entry.questionSending || state.connection?.phase !== "ready" || !String(otherInput.value || "").trim();
});
bindImeEnter(otherInput, (ev) => {
if (!otherBtn.disabled) {
ev.preventDefault?.();
otherBtn.click?.();
}
});
otherRow = el("div", undefined, "chat-other-row");
otherRow.append(otherInput, otherBtn);
}
if (otherRow) footer.append(otherRow, status, send, write);
else footer.append(status, send, write);
root.append(heading, list, footer);
body.append(root);
renderReplyPanel(panel);
});
}
function renderReplyPanel(panel) {
const draft = entry.questionDraft,
matching = liveQuestion?.identity === panel.question.identity,
enabled =
matching &&
liveQuestion.enabled &&
!entry.questionSending &&
!disposed,
selected = matching
? draftFor(liveQuestion).selected
: draft?.identity === panel.question.identity
? draft.selected
: [];
for (const { row, mark, index } of panel.buttons) {
const checked = selected.includes(index);
row.setAttribute("aria-checked", String(checked));
row.dataset.selected = String(checked);
row.disabled = !enabled;
mark.textContent = checked ? "✓" : "";
}
panel.send.disabled =
!enabled || (!selected.length && !panel.question.multiple);
panel.send.textContent = t(
entry.questionSending ? "Sending answer…" : "Send answer",
);
panel.send.setAttribute("aria-label", panel.send.textContent);
panel.status.textContent =
panel.error ||
(!matching
? t(
"The question changed. Review the current question before sending.",
)
: !enabled && !entry.questionSending
? t(
"Waiting for the current question. Check Term if this continues.",
)
: selected.length
? t(
"Selected {0}. Nothing is sent until you press Send answer.",
selected.length,
)
: t(
panel.question.multiple
? "No options selected. Send answer to continue without selections."
: "Select an answer. It will not be sent immediately.",
));
panel.status.dataset.error = String(!!panel.error || !matching);
}
async function submitQuestion(panel) {
if (!panelOpen(panel) || entry.questionSending || disposed) return;
const question = opts.getQuestion?.() || liveQuestion,
draft = entry.questionDraft;
if (
!question?.enabled ||
question.identity !== panel.question.identity ||
draft?.identity !== question.identity ||
(!draft.selected.length && !question.multiple)
) {
panel.error = t(
"The question changed. Review the current question before sending.",
);
renderReplyPanel(panel);
return;
}
const selected = draft.selected.slice();
entry.questionSending = true;
panel.error = "";
renderReplyPanel(panel);
renderLiveQuestion();
try {
await opts.onAnswerQuestion(question.token, selected);
if (disposed || ctx.signal?.aborted) return;
if (entry.questionDraft === draft) entry.questionDraft = null;
if (panelOpen(panel)) ctx.closeSheet?.();
ctx.toast?.(t("Answer sent"));
// Native write-in choices open the agent's own text prompt; do not inject unbound chat text.
if (
selected.some((i) =>
/^(?:other(?:\b|[ (])|type something|write[- ]?in|직접 입력|기타)/i.test(
question.choices[i]?.label || "",
),
)
)
switchToTerm();
} catch (error) {
if (!disposed && panelOpen(panel)) {
panel.error = cleanRpcError(error, t);
renderReplyPanel(panel);
}
} finally {
entry.questionSending = false;
if (!disposed) {
renderLiveQuestion();
if (panelOpen(panel)) renderReplyPanel(panel);
}
}
}
function itemKey(item, idx) {
return `${entry.generation || ""}:${item.id || `${item._pageStart || 0}:${idx}:${item.tool_id || ""}:${item.text}`}`;
}
function isStableAnchorNode(card) {
const cls = String(card?.className || "");
if (!cls) return true;
return (
!cls.includes("chat-bot-note") &&
!cls.includes("chat-unread-divider") &&
!cls.includes("chat-divider-time") &&
!cls.includes("chat-empty") &&
!cls.includes("chat-optimistic") &&
!cls.includes("chat-streaming-preview") &&
!cls.includes("chat-structured-prompt")
);
}
function readerAnchor() {
if (following || !(feed.clientHeight > 0)) return null;
const kids = feed.children || [];
if (!kids.length) return null;
const feedRect = feed.getBoundingClientRect?.(),
feedTop = feedRect?.top ?? 0,
useRect = Boolean(feedRect),
belowTop = (card) =>
useRect && card.getBoundingClientRect
? card.getBoundingClientRect().bottom > feedTop
: (card.offsetTop || 0) + (card.clientHeight || 0) > feed.scrollTop;
let lo = 0,
hi = kids.length;
while (lo < hi) {
const mid = (lo + hi) >> 1;
if (belowTop(kids[mid])) hi = mid;
else lo = mid + 1;
}
if (lo >= kids.length) return null;
let node = null;
for (let i = lo; i < kids.length; i++) {
if (isStableAnchorNode(kids[i])) {
node = kids[i];
break;
}
}
node ||= kids[lo];
return node
? {
node,
top:
useRect && node.getBoundingClientRect
? node.getBoundingClientRect().top - feedTop
: (node.offsetTop || 0) - feed.scrollTop,
}
: null;
}
function restoreReader(anchor) {
if (!following && anchor && anchor.node.parentElement === feed) {
const feedRect = feed.getBoundingClientRect?.(),
nodeRect = anchor.node.getBoundingClientRect?.();
if (nodeRect && nodeRect.height === 0 && nodeRect.width === 0) return;
const top =
feedRect && nodeRect
? nodeRect.top - (feedRect.top ?? 0)
: (anchor.node.offsetTop || 0) - feed.scrollTop;
const delta = top - anchor.top;
if (Math.abs(delta) < 0.5) return;
setFeedScrollTop((feed.scrollTop || 0) + delta);
}
}
function finishCardRemoval(anchor) {
restoreReader(anchor);
if (!following) layoutShrinkUntil = Date.now() + 180;
syncScroll();
}
function optimisticText(p = entry.progress) {
if (
!p ||
p.rendered ||
entry.live ||
(p.phase !== "sending" && p.phase !== "accepted") ||
(p.generation && entry.generation && p.generation !== entry.generation)
)
return "";
const curSessState = state.sessions?.get(sessionId)?.state;
if (curSessState === "Working") p.sawWorking = true;
if (p.phase !== "sending" && state.sessions?.get(sessionId)?.exited)
return "";
// Home can keep a message until its turn ends: only its own row settles it, or two idle minutes without one.
if (p.phase !== "accepted" || isBotWorkingNow()) p.idleAt = 0;
else p.idleAt ||= Date.now();
if (
p.direct
? p.idleAt && Date.now() - p.idleAt > 12e4
: p.phase === "accepted" &&
p.sawWorking &&
curSessState &&
curSessState !== "Working"
) {
p.rendered = true;
return "";
}
const normOpt = (s) => String(s || "").trim().replace(/\s+/g, " ");
const wantText = normOpt(p.text);
const row = entry.items.find((item) => {
if (p.ids.has(item.id) || item.kind !== "user" || (p.direct && +item.id <= p.after)) return false;
// A row can begin with the attached files' paths, and a very long one is cut.
const got = normOpt(item.text).replace(/^(['"].*?krill-paste.*?['"]( |$))+/, "");
if (wantText && (got === wantText || (got.length > 4e3 && wantText.startsWith(got)))) return true;
if ((p.photo || p.fileLabel) && userAttachmentPaths(item).length > 0 && (!wantText || got === wantText))
return true;
return !wantText && !got;
});
if (row) {
// One row settles one of several equal messages.
for (const q of [...(entry.waiting || []), entry.progress]) if (q !== p) q?.ids.add(row.id);
p.rendered = true;
return "";
}
return p.text || (p.fileLabel ? p.fileLabel : p.photo ? t("Photo") : "");
}
let streamingCard = null,
streamingReasonEl = null,
sReasonBody = null,
sReasonHead = null,
sReasonBtn = null,
sReasonTxt = null,
sReasonTitle = null,
streamingBodyEl = null,
streamingFixedEl = null,
streamingTailEl = null,
streamingPrefix = "",
streamingSig = "",
streamingRenderedAt = 0,
streamingThrottleTimer = null,
structuredPromptCard = null,
structuredPromptSig = "",
structuredPromptBusy = false,
structuredPromptErr = "",
structuredPromptDraft = null;
function clearStreamingThrottle() {
clearTimeout(streamingThrottleTimer);
streamingThrottleTimer = null;
}
function hasLiveStreamingPreview() {
if (!botSession || entry.live) return false;
const st = entry.botChatState;
return Boolean(
String(st?.streaming_text || "") ||
String(st?.streaming_reasoning || "") ||
String(st?.streaming_reasoning_translated || ""),
);
}
function syncStreamingPreview(forceRender = false) {
const st = botSession && !entry.live ? entry.botChatState : null;
const text = String(st?.streaming_text || "");
const reasoning = String(st?.streaming_reasoning || "");
const rTr = String(st?.streaming_reasoning_translated || "");
const hasRTr = hasTr(rTr);
if (!reasoning && !hasRTr) {
origReasoning.delete("__live__");
entry.disclosures?.delete("__live__");
if (streamingReasonEl) streamingReasonEl.open = false;
}
const showOrig = origReasoning.has("__live__");
const shownR = !showOrig && hasRTr ? rTr : reasoning;
const canToggle = Boolean(hasRTr && reasoning);
const show = Boolean(text || shownR);
const sig = show
? `${canToggle ? (showOrig ? 1 : 2) : 0}:${shownR.length}:${shownR}\0${text.length}:${text}`
: "";
if (!show) {
clearStreamingThrottle();
streamingRenderedAt = 0;
if (streamingCard) {
const anchor = readerAnchor();
streamingCard.remove();
resize?.unobserve(streamingCard);
observedTail.delete(streamingCard);
streamingCard = null;
streamingReasonEl = sReasonTitle = sReasonBody = sReasonHead = sReasonBtn = sReasonTxt = null;
streamingBodyEl = null;
streamingFixedEl = null;
streamingTailEl = null;
streamingPrefix = "";
streamingSig = "";
finishCardRemoval(anchor);
}
return;
}
const hadCard = Boolean(streamingCard);
const sigChanged = streamingSig !== sig;
const now = Date.now();
if (hadCard && sigChanged && !forceRender && streamingRenderedAt > 0 && now - streamingRenderedAt < 60) {
if (!following) {
entry.streamingUnread = true;
syncJumpButton();
}
if (!streamingThrottleTimer) {
streamingThrottleTimer = setTimeout(() => {
streamingThrottleTimer = null;
if (!disposed) syncStreamingPreview(true);
}, Math.max(16, 60 - (now - streamingRenderedAt)));
streamingThrottleTimer?.unref?.();
}
return;
}
clearStreamingThrottle();
const anchor = readerAnchor();
for (const child of Array.from(feed.children || []))
if (child.className === "chat-empty") child.remove();
if (!streamingCard) {
streamingCard = el("article", undefined, "chat-card chat-assistant chat-streaming-preview");
streamingCard.dataset.chatStreaming = "true";
streamingReasonEl = el("details", undefined, "chat-reasoning chat-streaming-reasoning");
const sSummary = el("summary", undefined, "chat-reasoning-summary");
const sIconWrap = el("span", undefined, "chat-reasoning-icon");
const sBrain = svgIcon("brain");
sIconWrap.setAttribute("aria-hidden", "true");
if (sBrain) sIconWrap.append(sBrain);
sReasonTitle = el("span", undefined, "chat-reasoning-headline");
const sCaretWrap = el("span", undefined, "chat-reasoning-caret");
const sCaret = svgIcon("chevronRight");
sCaretWrap.setAttribute("aria-hidden", "true");
if (sCaret) sCaretWrap.append(sCaret);
sSummary.append(sIconWrap, sReasonTitle, sCaretWrap);
rememberDetails(streamingReasonEl, "__live__");
sReasonBody = el("div", undefined, "chat-reasoning-body chat-streaming-reasoning-body");
sReasonHead = el("div", undefined, "chat-reasoning-body-head");
sReasonBtn = button(
"",
(ev) => {
ev?.preventDefault?.();
ev?.stopPropagation?.();
if (origReasoning.has("__live__")) origReasoning.delete("__live__");
else origReasoning.add("__live__");
syncStreamingPreview(true);
},
"chat-reasoning-orig-btn",
);
sReasonHead.append(sReasonBtn);
sReasonHead.hidden = true;
sReasonTxt = el("div", undefined, "chat-streaming-reasoning-text");
sReasonBody.append(sReasonHead, sReasonTxt);
streamingReasonEl.append(sSummary, sReasonBody);
streamingBodyEl = el("div", undefined, "chat-streaming-body");
streamingFixedEl = el("div", undefined, "chat-streaming-fixed");
streamingTailEl = el("div", undefined, "chat-streaming-tail");
streamingBodyEl.append(streamingFixedEl, streamingTailEl);
streamingCard.append(streamingReasonEl, streamingBodyEl);
streamingPrefix = "";
}
const before = structuredPromptCard?.parentElement === feed ? structuredPromptCard : null;
if (streamingCard.parentElement !== feed || nextSiblingOf(feed, streamingCard) !== before) {
feed.insertBefore(streamingCard, before);
syncObservedTail();
}
if (sigChanged) {
streamingSig = sig;
streamingRenderedAt = now;
streamingReasonEl.hidden = !shownR;
sReasonTitle.textContent = t(text ? "Reasoning" : "Thinking");
sReasonTxt.textContent = shownR || "";
sReasonHead.hidden = !canToggle;
if (canToggle) syncOrigBtn(sReasonBtn, showOrig);
else sReasonBtn.textContent = "";
streamingBodyEl.hidden = !text;
if (text) {
const streamRichOpts = { ...richOptsFor("stream"), streaming: true };
const splitAt = streamSplitIndex(text);
if (splitAt > 0 && text.startsWith(streamingPrefix)) {
if (splitAt > streamingPrefix.length) {
const delta = text.slice(streamingPrefix.length, splitAt).trim();
if (delta) streamingFixedEl.append(renderRichText(el, delta, streamRichOpts));
streamingPrefix = text.slice(0, splitAt);
}
const tail = text.slice(splitAt);
if (tail) streamingTailEl.replaceChildren(renderRichText(el, tail, streamRichOpts));
else streamingTailEl.replaceChildren();
} else if (splitAt > 0) {
streamingFixedEl.replaceChildren(renderRichText(el, text.slice(0, splitAt).trim(), streamRichOpts));
streamingPrefix = text.slice(0, splitAt);
const tail = text.slice(splitAt);
if (tail) streamingTailEl.replaceChildren(renderRichText(el, tail, streamRichOpts));
else streamingTailEl.replaceChildren();
} else {
if (streamingPrefix) {
streamingFixedEl.replaceChildren();
streamingPrefix = "";
}
streamingTailEl.replaceChildren(renderRichText(el, text, streamRichOpts));
}
} else {
streamingPrefix = "";
streamingFixedEl.replaceChildren();
streamingTailEl.replaceChildren();
}
if (!following) {
entry.streamingUnread = true;
syncJumpButton();
}
}
if (following) pinLatest();
else restoreReader(anchor);
}
function syncStructuredPrompt() {
const req =
botSession && !entry.live && entry.botChatState?.pending_prompt?.request_id
? entry.botChatState.pending_prompt
: null;
if (!req) {
if (structuredPromptCard) {
const anchor = readerAnchor();
structuredPromptCard.remove();
resize?.unobserve(structuredPromptCard);
structuredPromptCard = null;
structuredPromptSig = "";
structuredPromptErr = "";
structuredPromptDraft = null;
syncProcessToggleButton();
finishCardRemoval(anchor);
}
return;
}
if (!structuredPromptDraft || structuredPromptDraft.requestId !== req.request_id) {
structuredPromptDraft = {
requestId: req.request_id,
selected: new Set(),
answerText: "",
};
structuredPromptErr = "";
}
const isReady = state.connection?.phase === "ready";
const sig = JSON.stringify([
req,
structuredPromptBusy,
structuredPromptErr,
isReady,
[...structuredPromptDraft.selected],
]);
const anchor = readerAnchor();
for (const child of Array.from(feed.children || []))
if (child.className === "chat-empty") child.remove();
if (!structuredPromptCard) {
structuredPromptCard = el("article", undefined, "chat-card chat-permission chat-structured-prompt");
structuredPromptSig = "";
}
structuredPromptCard.dataset.structuredPromptId = String(req.request_id);
if (
structuredPromptCard.parentElement !== feed ||
feed.children?.[feed.children.length - 1] !== structuredPromptCard
) {
feed.append(structuredPromptCard);
resize?.observe(structuredPromptCard);
}
syncProcessToggleButton();
if (structuredPromptSig === sig) return;
structuredPromptSig = sig;
const submitStructured = ({ approved, answerText, selectedOptions }) => {
if (structuredPromptBusy || !resolvedBotId || state.connection?.phase !== "ready") return;
run(async () => {
structuredPromptBusy = true;
structuredPromptErr = "";
structuredPromptSig = "";
syncStructuredPrompt();
try {
await ctx.rpc({
action: "bots.chat.respond_prompt",
bot_id: resolvedBotId,
session_id: sessionId,
request_id: req.request_id,
approved: Boolean(approved),
...(answerText ? { answer_text: answerText } : {}),
...(Array.isArray(selectedOptions) && selectedOptions.length
? { selected_options: selectedOptions }
: {}),
});
if (entry.botChatState?.pending_prompt?.request_id === req.request_id) {
entry.botChatState.pending_prompt = null;
}
structuredPromptDraft = null;
ctx.toast?.(
t(req.kind === "question" ? "Answer sent" : approved ? "Approved" : "Denied"),
);
if (!disposed) {
syncStructuredPrompt();
updateStatus();
await pollNow();
refreshBotChatState(true).catch(() => {});
}
} catch (err) {
if (!disposed) {
structuredPromptErr = cleanRpcError(err, t);
structuredPromptSig = "";
syncStructuredPrompt();
}
} finally {
structuredPromptBusy = false;
if (!disposed) {
structuredPromptSig = "";
syncStructuredPrompt();
}
}
});
};
const isQuestion = req.kind === "question";
const titleSuffix = req.title || req.tool_name || "";
const heading = titleSuffix
? `${t(isQuestion ? "Question" : "Permission")} · ${titleSuffix}`
: t(isQuestion ? "Question" : "Permission");
const children = [el("header", heading, "chat-role")];
if (req.text) {
children.push(
renderRichText(el, req.text, { ...richOptsFor("structured-prompt"), preserveLineBreaks: true }),
);
}
const optsList = Array.isArray(req.options) ? req.options : [];
const disabled = structuredPromptBusy || !isReady;
if (optsList.length > 0) {
const optRow = el("div", undefined, "chat-perm-options");
const footerRow = el("div", undefined, "chat-perm-footer");
if (req.multi_select) {
optsList.forEach((opt, i) => {
const lbl = String(opt?.label || i + 1);
const on = structuredPromptDraft.selected.has(lbl);
const b = button(
opt?.description ? "" : `${on ? "☑ " : "☐ "}${lbl}`,
() => {
if (structuredPromptDraft.selected.has(lbl)) structuredPromptDraft.selected.delete(lbl);
else structuredPromptDraft.selected.add(lbl);
structuredPromptSig = "";
syncStructuredPrompt();
},
`${on ? "primary" : "secondary"} small chat-perm-opt`,
);
if (opt?.description) {
b.setAttribute("aria-label", `${lbl} — ${opt.description}`);
b.replaceChildren(
el("span", `${on ? "☑ " : "☐ "}${lbl}`, "chat-perm-opt-label"),
el("small", String(opt.description), "chat-perm-opt-desc muted"),
);
}
b.setAttribute("aria-pressed", String(on));
b.disabled = disabled;
optRow.append(b);
});
const submitBtn = button(
t("Send answer"),
() =>
submitStructured({
approved: true,
selectedOptions: [...structuredPromptDraft.selected],
answerText: structuredPromptDraft.answerText.trim() || undefined,
}),
"primary small",
);
submitBtn.disabled = disabled || (!structuredPromptDraft.selected.size && !structuredPromptDraft.answerText.trim());
const denyBtn = button(
t(isQuestion ? "Cancel" : "Deny"),
() => submitStructured({ approved: false }),
"ghost small",
);
denyBtn.disabled = disabled;
footerRow.append(submitBtn, denyBtn);
} else {
optsList.forEach((opt, i) => {
const lbl = String(opt?.label || i + 1);
const b = button(
opt?.description ? "" : lbl,
() =>
submitStructured({
approved: true,
selectedOptions: [lbl],
answerText: lbl,
}),
`${i === 0 ? "primary" : "secondary"} small chat-perm-opt`,
);
if (opt?.description) {
b.setAttribute("aria-label", `${lbl} — ${opt.description}`);
b.replaceChildren(
el("span", lbl, "chat-perm-opt-label"),
el("small", String(opt.description), "chat-perm-opt-desc muted"),
);
}
b.disabled = disabled;
optRow.append(b);
});
const denyBtn = button(
t(isQuestion ? "Cancel" : "Deny"),
() => submitStructured({ approved: false }),
"ghost small",
);
denyBtn.disabled = disabled;
footerRow.append(denyBtn);
}
children.push(optRow, footerRow);
} else if (isQuestion) {
const ansRow = el("div", undefined, "chat-other-row");
const ansInput = el("input");
ansInput.type = "text";
ansInput.value = structuredPromptDraft.answerText || "";
ansInput.placeholder = t("Write an answer…");
ansInput.setAttribute("aria-label", t("Write an answer…"));
ansInput.disabled = disabled;
const sendAns = button(
t("Send"),
() => {
const val = String(ansInput.value || "").trim();
if (!val) return;
submitStructured({ approved: true, answerText: val });
},
"primary small",
);
sendAns.disabled = disabled || !String(ansInput.value || "").trim();
const cancelBtn = button(
t("Cancel"),
() => submitStructured({ approved: false }),
"ghost small",
);
cancelBtn.disabled = disabled;
ansInput.addEventListener("input", () => {
structuredPromptDraft.answerText = ansInput.value;
sendAns.disabled = disabled || !String(ansInput.value || "").trim();
});
bindImeEnter(ansInput, (ev) => {
if (!sendAns.disabled) {
ev.preventDefault?.();
sendAns.click?.();
}
});
ansRow.append(ansInput);
const footerRow = el("div", undefined, "chat-perm-footer");
footerRow.append(sendAns, cancelBtn);
children.push(ansRow, footerRow);
} else {
const row = el("div", undefined, "chat-perm-actions chat-perm-footer");
const approveBtn = button(
t("Approve"),
() => submitStructured({ approved: true }),
"primary small",
);
approveBtn.dataset.promptDecision = "approve";
approveBtn.disabled = disabled;
const denyBtn = button(
t("Deny"),
() => submitStructured({ approved: false }),
"secondary small",
);
denyBtn.dataset.promptDecision = "deny";
denyBtn.disabled = disabled;
row.append(approveBtn, denyBtn);
children.push(row);
}
if (structuredPromptErr) {
children.push(el("p", structuredPromptErr, "chat-structured-prompt-error"));
}
structuredPromptCard.replaceChildren(...children);
if (following) pinLatest();
else restoreReader(anchor);
}
function syncOptimistic() {
const sent = [...(entry.waiting || []), entry.progress].filter((p) => optimisticText(p)),
gone = [...sentCards].filter(([p]) => !sent.includes(p));
entry.waiting = entry.waiting?.filter((p) => !p.rendered && p.phase !== "error");
if (gone.length) {
const anchor = readerAnchor();
for (const [p, card] of gone) {
card.remove();
resize?.unobserve(card);
sentCards.delete(p);
}
if (
!sent.length &&
!entry.items.length &&
entry.loaded &&
!hasLiveStreamingPreview() &&
!entry.botChatState?.pending_prompt &&
!Array.from(feed.children || []).some(
(c) => c.className === "chat-empty",
)
) {
const empty = el("div", undefined, "chat-empty");
empty.append(el("p", t("Start a conversation"), "muted"));
feed.append(empty);
}
finishCardRemoval(anchor);
}
if (!sent.length) return;
for (const child of Array.from(feed.children || []))
if (child.className === "chat-empty") child.remove();
let at = tailOf(streamingCard, structuredPromptCard);
for (const card of sent.map(sentCard).reverse()) {
if (card.parentElement !== feed || nextSiblingOf(feed, card) !== at) feed.insertBefore(card, at);
at = card;
}
syncProcessToggleButton();
}
function sentCard(p) {
let card = sentCards.get(p);
if (!card) {
card = renderCard({ kind: "user", text: optimisticText(p), at: p.at }, "optimistic");
card.className = "chat-card chat-user chat-optimistic";
card.dataset.chatOptimistic = "true";
resize?.observe(card);
sentCards.set(p, card);
}
card.dataset.phase = p.phase;
const meta = card.children?.[1];
if (meta) {
const metaChildren = Array.from(meta.children || []),
timeEl = metaChildren.find((n) => n.className === "chat-time");
let statusEl = metaChildren.find(
(n) => n.className === "chat-optimistic-status",
);
if (p.phase === "sending") {
if (timeEl) timeEl.hidden = true;
if (!statusEl) {
statusEl = el("span", t("Sending…"), "chat-optimistic-status");
meta.append(statusEl);
}
statusEl.hidden = false;
} else {
if (statusEl) statusEl.remove();
if (timeEl) timeEl.hidden = false;
}
}
return card;
}
function parseItemMs(at) {
if (typeof at === "number" && Number.isFinite(at)) return at;
if (typeof at === "string" && at) {
const parsed = Date.parse(at);
if (Number.isFinite(parsed)) return parsed;
}
return 0;
}
function memoryNoteCard(note) {
const card = el("article", undefined, "chat-card chat-bot-note");
const details = el("details", undefined, "chat-memory-note");
const added = Array.isArray(note.added) ? note.added : [];
const removed = Array.isArray(note.removed) ? note.removed : [];
const counts = [added.length ? `+${added.length}` : "", removed.length ? `-${removed.length}` : ""].filter(Boolean).join(" ");
const summary = el("summary", undefined, "chat-bot-note-summary");
summary.append(el("span", t("Memory updated"), "chat-bot-note-title"));
if (counts) summary.append(el("span", counts, "chat-bot-note-badge muted"));
rememberDetails(details, `botnote:${note.id}`);
details.append(summary);
if (added.length || removed.length) {
const body = el("div", undefined, "chat-memory-note-body");
for (const fact of added) body.append(el("div", `+ ${fact}`, "chat-memory-line added"));
for (const fact of removed) body.append(el("div", `- ${fact}`, "chat-memory-line removed"));
details.append(body);
}
card.append(details);
return card;
}
// Files, documents and PRs a reply names, each on its own card.
const OUTPUT_RE = /(^|[\s"'`(<[|*,:])(https?:\/\/[^\s<>()[\]"'`|*]{1,400}?\/pull\/\d+|(?:https?:\/\/|file:\/\/|~?\/)[^\s<>()[\]"'`|*]{1,400}?\.(?:md|pdf|html?|csv|xlsx?|docx?|pptx?|txt|zip|png|jpe?g|gif|webp|svg|mp4)(?!\w)(?:[?#][^\s<>()[\]"'`|*]+)?)/gi;
const outputCard = (raw, from) => M.botsUi.outputCard(ctx, t, M.botsUi.outputLink(raw), from, openChatImage);
function outputCards(item, text) {
if (!botSession) return [];
const refs = [...userAttachmentPaths(item), ...Array.from(text.replace(/```[\s\S]*?(?:```|$)/g, "").matchAll(OUTPUT_RE), (m) => m[2])];
return [...new Set(refs)].slice(0, 4).map((raw) => outputCard(raw)).filter(Boolean);
}
function decisionNotice(info) {
const card = el("article", undefined, "chat-card chat-bot-note chat-decision-notice"),
said = t("Item #{0} answered", info.item_num || "");
card.append(el("div", info.text || said, "chat-answer"), el("small", [info.text && said, info.title].filter(Boolean).join(" · "), "muted"));
return card;
}
// Moving a card closes its keyboard and breaks a half-typed syllable, so one in use stays put.
const inUse = (node) => node?.parentElement === feed && Boolean(node.contains?.(globalThis.document?.activeElement));
const feedTail = () => tailOf(fallbackPermCard, ...sentCards.values(), streamingCard, structuredPromptCard);
function nextSiblingOf(parent, node) {
if ("nextSibling" in node) return node.nextSibling;
const kids = parent?.children;
if (!kids) return null;
const i = kids.indexOf(node);
return i >= 0 && i + 1 < kids.length ? kids[i + 1] : null;
}
function buildFeedTimeline(sourceNodes) {
const timeline = [];
for (const node of sourceNodes) {
if (!node) continue;
const cls = String(node.className || "");
if (
cls.includes("chat-bot-note") ||
cls.includes("chat-unread-divider") ||
cls.includes("chat-divider") ||
cls.includes("chat-empty") ||
cls.includes("chat-optimistic") ||
cls.includes("chat-streaming-preview") ||
cls.includes("chat-structured-prompt") ||
node.dataset?.livePermission === "true" ||
isDividerItem(node._item)
)
continue;
if (node._item) {
const ms = parseItemMs(node._item.at);
timeline.push({
node,
item: node._item,
kind: node._item.kind || "assistant",
ms,
minMs: ms,
maxMs: ms,
});
} else if (cls.includes("chat-tool-run")) {
const minMs = Number(node._minAtMs) || 0;
const maxMs = Number(node._maxAtMs) || minMs;
timeline.push({
node,
item: null,
kind: "tool_run",
ms: minMs,
minMs,
maxMs,
});
}
}
return timeline;
}
function planBotNotes(timeline) {
const notes = Array.isArray(entry.botNotes) ? entry.botNotes : [];
const beforeMap = new Map();
const trailing = [];
const visibleIds = new Set();
let earliestLoadedMs = Infinity;
for (let i = 0; i < entry.items.length; i++) {
const ms = parseItemMs(entry.items[i]?.at);
if (ms > 0 && ms < earliestLoadedMs) earliestLoadedMs = ms;
}
if (!Number.isFinite(earliestLoadedMs)) earliestLoadedMs = 0;
const hasEarlier = Boolean(earlierPage());
const turns = [];
let curTurn = null;
for (const rec of timeline) {
if (rec.kind === "user" || rec.kind === "bot_decision_answer") {
curTurn = {
startMs: rec.ms,
firstMs: rec.ms,
firstNode: rec.node,
finalAssistant: null,
};
turns.push(curTurn);
} else if (rec.kind === "assistant" && !isPureQuietAssistant(rec.item)) {
if (!curTurn) {
curTurn = {
startMs: 0,
firstMs: rec.ms,
firstNode: rec.node,
finalAssistant: rec,
};
turns.push(curTurn);
} else {
curTurn.finalAssistant = rec;
if (!curTurn.firstMs && rec.ms) curTurn.firstMs = rec.ms;
}
} else {
if (!curTurn) {
curTurn = {
startMs: 0,
firstMs: rec.minMs || rec.ms,
firstNode: rec.node,
finalAssistant: null,
};
turns.push(curTurn);
} else if (!curTurn.firstMs && (rec.minMs || rec.ms)) {
curTurn.firstMs = rec.minMs || rec.ms;
}
}
rec.turn = turns.length - 1;
}
const hasFinalAssistant = turns.some((turn) => Boolean(turn.finalAssistant));
const unloaded = (ms) =>
hasEarlier &&
ms > 0 &&
((earliestLoadedMs > 0 && ms < earliestLoadedMs - 5000) ||
(earliestLoadedMs === 0 && !hasFinalAssistant));
const startOf = (turn) => turn.startMs || turn.firstMs || 0;
const turnAt = (ms) => {
for (let i = turns.length - 1; i >= 0; i--) {
const start = startOf(turns[i]),
next = i + 1 < turns.length ? startOf(turns[i + 1]) : Infinity;
if (start > 0 && ms + 2000 >= start && (next === 0 || ms < next + 1000)) return i;
}
return -1;
};
const gapOf = (node) => node?._gap || node || null;
const put = (id, ms, sig, build, after, sent, next) => {
visibleIds.add(id);
let node = botNoteCards.get(id);
if (!node || (node._sig !== sig && (sent || !inUse(node)))) {
const next = build();
next.dataset.botNoteId = id;
next._sig = sig;
if (node) {
node.remove();
resize?.unobserve(node);
}
botNoteCards.set(id, next);
resize?.observe(next);
node = next;
}
// Notes sit right before their turn's final reply; open questions and fresh answers follow it.
const ti = turnAt(ms);
let anchorNode = next;
if (next !== undefined) {
} else if (ti >= 0) anchorNode = (!after && turns[ti].finalAssistant?.node) || gapOf(turns[ti + 1]?.firstNode);
else {
const rec = timeline.find((r) => r.ms > 0 && r.ms >= ms - 5000) ||
(earliestLoadedMs === 0 && !after && timeline.find((r) => r.kind === "assistant"));
anchorNode = gapOf(rec?.node);
}
if (!anchorNode) trailing.push(node);
else if (beforeMap.has(anchorNode)) beforeMap.get(anchorNode).push(node);
else beforeMap.set(anchorNode, [node]);
};
// Another chat's questions stay out, as its notes do.
const asks = (readOnly ? [] : opts.askCards?.() || [])
.filter((a) => !unloaded(a.at) && (opts.isHomeSession?.() !== false || notes.some((n) => n.item_uid === a.uid)))
.sort((a, b) => a.at - b.at);
// One card per item and turn: the newest note, unless the question itself is on screen.
const taken = new Set(asks.map((a) => `${turnAt(a.at)}:${a.uid}`));
const shown = [],
answers = [],
sigOf = (item, extra) => JSON.stringify([extra, item.number, item.title, item.status, item.line, M.formatAge?.(item.at, t)]),
itemCard = (item, ...more) => {
const card = el("article", undefined, "chat-card chat-bot-note");
card.append(M.botsUi.taskCard(ctx, t, item, (it) => opts.onOpenBotItem?.(it)), ...more);
return card;
};
// A work's card sits under each message that went to it and above its answer.
timeline.forEach((rec, i) => {
const how = workRow(rec.item),
uid = rec.item?.tool_id;
if (!how || !uid) return;
taken.add(`${rec.turn}:${uid}`);
const id = `row:${rec.item.id}`,
item = noteItem({ item_uid: uid, title: rec.item.title || firstNonEmptyLine(rec.item.text), at_ms: rec.ms }),
// Splitting takes out the last message a work got, so only that one offers it.
mode = how === "parallel" ? "merge_into" : timeline.findLast((r) => r.item?.tool_id === uid && /steer|queue/.test(workRow(r.item))) === rec && "split_parallel",
can = mode && !readOnly && sendsDirect() && !movedRows.has(id) && /^(work|wait|plan|need)/.test(item.status),
card = [id, rec.ms, sigOf(item, can), () => itemCard(item, ...(can ? [button(t(M.botsUi.MOVES[mode]), () => run(() => moveRow(id, item, mode)), "text-button bot-fold-btn")] : [])), false, false];
if (how === "result") answers.push([...card, rec.node]);
else put(...card, gapOf(timeline[i + 1]?.node));
});
for (const note of [...notes].reverse()) {
const id = String(note.id || ""),
ms = Number(note.at_ms) || 0;
if (unloaded(ms)) continue;
if (note.kind === "memory") {
shown.push([id, ms, JSON.stringify(note), () => memoryNoteCard(note)]);
continue;
}
const ti = turnAt(ms),
out = note.action === "linked" && M.botsUi.outputLink(note.detail) ? note.detail : "",
key = `${ti}:${out || note.item_uid || id}`;
if (taken.has(key) || (out && assistantDisplayText(turns[ti]?.finalAssistant?.item).includes(out))) continue;
taken.add(key);
const item = noteItem(note);
shown.push([id, ms, sigOf(item, out), () => {
const card = itemCard(item),
file = out && outputCard(out, M.botsUi.itemLabel(item));
if (file) card.replaceChildren(file);
return card;
}]);
}
for (const args of shown.reverse()) put(...args);
for (const a of asks) put(`ask:${a.uid}`, a.at, a.sig, a.build, true, a.picked);
for (const [num, echo] of echoes) {
if (lastAnswerKey(num) !== echo.last) echoes.delete(num);
else put(`echo:${num}`, echo.at, echo.info.text, () => decisionNotice(echo.info), true);
}
for (const args of answers) put(...args);
for (const [id, node] of botNoteCards) {
if (!visibleIds.has(id)) {
node.remove();
resize?.unobserve(node);
botNoteCards.delete(id);
}
}
return { beforeMap, trailing };
}
// The chosen answer shows at once and gives way to the transcript's own line.
function lastAnswerKey(num) {
const i = entry.items.findLastIndex((it) => String((it.kind === "bot_decision_answer" ? it : it.kind === "user" && parseOwnerDecisionFallback(it.text))?.item_num || "") === num);
return i < 0 ? "" : itemKey(entry.items[i], i);
}
function echoAnswer(info) {
const num = String(info.item_num || ""),
echo = { info, last: lastAnswerKey(num), at: Math.max(Date.now(), parseItemMs(entry.items.at(-1)?.at)) };
echoes.set(num, echo);
return () => {
if (echoes.get(num) !== echo) return;
echoes.delete(num);
refreshBotCards();
};
}
function syncBotNotes() {
const plan = planBotNotes(buildFeedTimeline(Array.from(feed.children || [])));
for (const [anchorNode, list] of [...plan.beforeMap, [feedTail(), plan.trailing]]) {
if (anchorNode && anchorNode.parentElement !== feed) continue;
let before = anchorNode;
for (const node of [...list].reverse()) {
if ((node.parentElement !== feed || nextSiblingOf(feed, node) !== before) && !inUse(node)) {
feed.insertBefore(node, before);
resize?.observe(node);
}
before = node;
}
}
}
let botCardsSig = "";
const movedRows = new Set();
// The button leaves with the tap and comes back only if nothing moved.
async function moveRow(id, item, mode) {
const redraw = (on) => {
movedRows[on ? "add" : "delete"](id);
botCardsSig = "";
refreshBotCards();
};
redraw(true);
let moved;
try {
moved = await opts.onRerouteBotItem(item, mode);
} finally {
if (!moved) redraw();
}
}
function refreshBotCards() {
if (disposed || !botSession) return;
const sig = JSON.stringify([
[...echoes.keys()],
(opts.askCards?.() || []).map((a) => [a.uid, a.sig]),
(opts.getBotItems?.() || []).map((it) => [it.uid, it.status, it.title, M.formatAge?.(Number(it.closed_at_ms || it.last_activity_at_ms), t)]),
]);
if (sig === botCardsSig) return;
botCardsSig = sig;
const anchor = readerAnchor();
syncBotNotes();
pinLatest();
restoreReader(anchor);
}
function syncHistoryControls() {
latestBtn.hidden = !failedEarlier && !entry.latestRecovery;
history.hidden = latestBtn.hidden;
}
const DELEGATION_ACTIVE_TTL = 3000;
const DELEGATION_LIST_IDLE_TTL = 30000;
const DELEGATION_ERROR_BACKOFF = 15000;
const delegationCache = new Map();
const delegationMeta = new Map();
let delegationsFetchedAt = 0;
let delegationsListFailed = false;
let delegationsFetchInFlight = false;
const delegationPendingIds = new Set();
let delegationTimer = null;
function isDelegationTerminal(st) {
return st === "completed" || st === "failed" || st === "canceled" || st === "cancelled";
}
function pickNewerDelegation(a, b) {
if (!a) return b || null;
if (!b) return a;
const ta = Number(a.updated_at_ms || 0), tb = Number(b.updated_at_ms || 0);
if (tb !== ta) return tb > ta ? b : a;
const termA = isDelegationTerminal(a.status), termB = isDelegationTerminal(b.status);
if (termB !== termA) return termB ? b : a;
return b;
}
function clearDelegationTimer() {
if (delegationTimer) {
clearTimeout(delegationTimer);
delegationTimer = null;
}
}
function scheduleDelegationRefresh(delayMs = DELEGATION_ACTIVE_TTL) {
if (delegationTimer || disposed || !active() || !isVisible()) return;
delegationTimer = setTimeout(() => {
delegationTimer = null;
if (disposed || !active() || !isVisible()) return;
for (const it of entry.items) {
if (!isDelegationItem(it)) continue;
const id = String(it?.tool_id || "").trim();
if (!id) continue;
const rec = delegationCache.get(id);
const st = rec?.status || delegationStatusFromEvent(delegationEvent(it) || "created", Boolean(it?.is_error));
if (!isDelegationTerminal(st)) ensureDelegations(id, true);
}
}, Math.max(100, delayMs));
}
function resetDelegationCooldownForItems(list) {
let any = false;
for (const it of list || []) {
if (!isDelegationItem(it)) continue;
const id = String(it?.tool_id || "").trim();
if (id) {
delegationMeta.delete(id);
any = true;
}
}
if (any) {
delegationsFetchedAt = 0;
delegationsListFailed = false;
clearDelegationTimer();
}
}
function fetchDelegationById(delegationId) {
if (!delegationId || delegationPendingIds.has(delegationId)) return;
const now = Date.now();
const cached = delegationCache.get(delegationId);
if (cached && isDelegationTerminal(cached.status)) return;
const meta = delegationMeta.get(delegationId);
if (meta) {
const wait = meta.failed || meta.missing ? DELEGATION_ERROR_BACKOFF : DELEGATION_ACTIVE_TTL;
if (now - meta.fetchedAt < wait) return;
}
delegationPendingIds.add(delegationId);
ctx.rpc({ action: "bots.delegation.get", delegation_id: String(delegationId) })
.then((res) => {
const ts = Date.now();
const next = res?.delegation?.delegation_id ? res.delegation : null;
if (next) {
const id = String(next.delegation_id);
const prev = delegationCache.get(id);
const merged = pickNewerDelegation(prev, next);
delegationCache.set(id, merged);
delegationMeta.set(id, { fetchedAt: ts, failed: false, missing: false });
if (!ctx.signal?.aborted && !disposed && JSON.stringify(prev || null) !== JSON.stringify(merged)) {
renderItems();
}
} else {
delegationMeta.set(delegationId, { fetchedAt: ts, failed: false, missing: true });
}
})
.catch(() => {
delegationMeta.set(delegationId, { fetchedAt: Date.now(), failed: true, missing: false });
})
.finally(() => delegationPendingIds.delete(delegationId));
}
function ensureDelegations(delegationId, activeStatus) {
const now = Date.now();
const cached = delegationId ? delegationCache.get(delegationId) : null;
const isTerminal = Boolean(cached && isDelegationTerminal(cached.status));
if (activeStatus && !isTerminal) {
const meta = delegationId ? delegationMeta.get(delegationId) : null;
const wait = meta && (meta.failed || meta.missing) ? DELEGATION_ERROR_BACKOFF : DELEGATION_ACTIVE_TTL;
scheduleDelegationRefresh(wait);
}
const curBot = typeof opts.getBot === "function" ? opts.getBot() : null;
const fromBotId = curBot?.id || opts.botId || "";
const listTtl = delegationsListFailed
? DELEGATION_ERROR_BACKOFF
: activeStatus
? DELEGATION_ACTIVE_TTL
: DELEGATION_LIST_IDLE_TTL;
const needList = Boolean(
fromBotId &&
!delegationsFetchInFlight &&
!isTerminal &&
(delegationsFetchedAt === 0 || now - delegationsFetchedAt >= listTtl),
);
if (needList) {
delegationsFetchInFlight = true;
ctx.rpc({ action: "bots.delegations.list", bot_id: String(fromBotId) })
.then((res) => {
const ts = Date.now();
delegationsFetchedAt = ts;
delegationsListFailed = false;
let changed = false;
const list = Array.isArray(res?.delegations) ? res.delegations : [];
for (const d of list) {
if (!d?.delegation_id) continue;
const id = String(d.delegation_id);
const prev = delegationCache.get(id);
const merged = pickNewerDelegation(prev, d);
delegationCache.set(id, merged);
delegationMeta.set(id, { fetchedAt: ts, failed: false, missing: false });
if (JSON.stringify(prev || null) !== JSON.stringify(merged)) changed = true;
}
if (delegationId && !delegationCache.has(delegationId)) {
fetchDelegationById(delegationId);
}
if (changed && !ctx.signal?.aborted && !disposed) renderItems();
})
.catch(() => {
delegationsFetchedAt = Date.now();
delegationsListFailed = true;
if (delegationId && !isTerminal) fetchDelegationById(delegationId);
})
.finally(() => {
delegationsFetchInFlight = false;
});
} else if (delegationId && !isTerminal && !delegationsFetchInFlight && (!cached || activeStatus)) {
fetchDelegationById(delegationId);
}
}
function renderDelegationCard(item) {
const ev = delegationEvent(item) || "created";
const id = String(item?.tool_id || "").trim();
const fallbackStatus = delegationStatusFromEvent(ev, Boolean(item?.is_error));
const rec = id ? delegationCache.get(id) : null;
const status = rec?.status || fallbackStatus;
const isActive = status === "running" || status === "needs_you";
if (id) ensureDelegations(id, isActive);
const fb = parseDelegationFallback(item?.text);
const allBotsList = typeof opts.getBots === "function" ? opts.getBots() : [];
const targetBot = (Array.isArray(allBotsList) ? allBotsList : []).find((b) =>
rec?.to_bot_id ? String(b?.id) === String(rec.to_bot_id) : fb.target && String(b?.name || "").toLowerCase() === fb.target.toLowerCase(),
);
const targetName = targetBot?.name || fb.target || rec?.to_bot_id || t("Another bot");
const title = String(rec?.title || item?.title || targetName).trim() || targetName;
const summary = String(
(status === "failed" ? rec?.error || rec?.result_summary : rec?.result_summary || rec?.error) || fb.detail || "",
).trim();
const toBotId = rec?.to_bot_id || targetBot?.id || "";
const targetSid = rec?.target_session_id || null;
const canOpen = Boolean(toBotId && typeof opts.onOpenTargetBot === "function");
const card = el(canOpen ? "button" : "article", undefined, `chat-delegation-card is-${status}`);
if (canOpen) {
card.type = "button";
card.setAttribute("aria-label", `${title} · ${t(delegationStatusLabel(status))}`);
card.addEventListener("click", () => opts.onOpenTargetBot(toBotId, targetSid));
}
const head = el("div", undefined, "chat-delegation-head");
head.append(
el("strong", title, "chat-delegation-title"),
el("span", t(delegationStatusLabel(status)), `chat-delegation-badge is-${status}`),
);
const metaText = rec?.target_item_number
? `${fmtT(t, "Delegated to {0}", targetName)} · #${rec.target_item_number}`
: fmtT(t, "Delegated to {0}", targetName);
const body = el("div", undefined, "chat-delegation-body");
body.append(head, el("small", metaText, "chat-delegation-meta"));
if (summary) body.append(el("small", summary, status === "failed" ? "chat-delegation-summary is-error" : "chat-delegation-summary"));
card.append(body);
if (canOpen) {
const chev = el("span", undefined, "chat-delegation-chevron");
chev.setAttribute("aria-hidden", "true");
const glyph = svgIcon("chevronRight");
if (glyph) chev.append(glyph);
else chev.textContent = "›";
card.append(chev);
}
return card;
}
function renderItems(appendFrom, renderOpts) {
const anchor =
renderOpts && "anchor" in renderOpts ? renderOpts.anchor : readerAnchor(),
foldable = computeFoldableNotes(entry.items);
let prevPromotedToRun = false;
if (appendFrom > 0) {
let firstVisibleAppend = appendFrom;
while (
firstVisibleAppend < entry.items.length &&
isPureQuietAssistant(entry.items[firstVisibleAppend])
)
firstVisibleAppend++;
let prevVisible = appendFrom - 1;
while (prevVisible >= 0 && isPureQuietAssistant(entry.items[prevVisible]))
prevVisible--;
if (
!tailRun &&
prevVisible >= 0 &&
entry.items[prevVisible]?.kind === "reasoning" &&
firstVisibleAppend < entry.items.length &&
(isWorkItemKind(entry.items[firstVisibleAppend]?.kind) ||
foldable[firstVisibleAppend])
)
prevPromotedToRun = true;
for (let i = appendFrom - 1; !prevPromotedToRun && i >= 0; i--) {
const prevKind = entry.items[i]?.kind || "assistant";
if (isTurnBoundaryKind(prevKind)) break;
if (foldable[i] && cards.has(itemKey(entry.items[i], i))) {
prevPromotedToRun = true;
break;
}
}
}
const appendedDelegation = appendFrom > 0 && entry.items.slice(appendFrom).some((it) => isDelegationItem(it));
const incremental =
appendFrom > 0 &&
renderedItems === entry.items &&
renderedCount === appendFrom &&
!prevPromotedToRun &&
!appendedDelegation;
const wanted = new Set(),
wantedNotes = new Set(),
wantedRuns = new Set(),
nodes = [];
if (!incremental) groupAt = 0;
let unreadInserted = false;
function pushUnreadDivider() {
unreadInserted = true;
unreadDivider ||= el("div", undefined, "chat-unread-divider");
unreadDivider.replaceChildren(el("span", t("New")));
nodes.push(unreadDivider);
}
// A new day or a quiet stretch opens with its time.
function pushTime(node, key, at) {
node._gap = null;
if (at === null) return;
const label = formatTime(at);
let gap = timeDividers.get(key);
if (gap?._label !== label) {
gap?.remove();
gap = el("div", undefined, "chat-divider chat-divider-time");
gap.append(el("time", label, "chat-divider-label"));
gap._label = label;
timeDividers.set(key, gap);
}
nodes.push((node._gap = gap));
}
let run = incremental ? tailRun : null,
runEnd = 0;
const latestDelegationIdx = new Map();
for (let dIdx = 0; dIdx < entry.items.length; dIdx++) {
const dItem = entry.items[dIdx];
if (isDelegationItem(dItem) && String(dItem?.tool_id || "").trim()) {
latestDelegationIdx.set(String(dItem.tool_id).trim(), dIdx);
}
}
// Retain the actual question/details nodes so selection, write-in, focus and expansion survive deltas.
for (
let idx = incremental ? appendFrom : 0;
idx < entry.items.length;
idx++
) {
const item = entry.items[idx];
if (item.kind && !KNOWN_CHAT_KINDS.has(item.kind)) continue;
if (isDelegationItem(item)) {
const dId = String(item.tool_id || "").trim();
if (dId && latestDelegationIdx.get(dId) !== idx) continue;
}
if (isPureQuietAssistant(item)) continue;
if (
!isDividerItem(item) &&
!isDelegationItem(item) &&
(item.kind || "assistant") === "assistant" &&
!assistantDisplayText(item).trim() &&
!userAttachmentPaths(item).length
)
continue;
const key = itemKey(item, idx),
isFoldedNote = Boolean(foldable[idx]),
atMs = parseItemAtMs(item.at),
opensAt = botSession && atMs !== null && (atMs - groupAt >= 600000 || new Date(atMs).toDateString() !== new Date(groupAt).toDateString()) ? atMs : null;
if (atMs !== null) groupAt = atMs;
if (!run && idx >= runEnd)
runEnd = workRunEnd(entry.items, idx, foldable);
const inWorkRun = run ? isWorkItemKind(item.kind) || isFoldedNote : idx < runEnd;
let card = null;
if (!(isFoldedNote && inWorkRun)) {
wanted.add(key);
card = cards.get(key);
const delRecSig = isDelegationItem(item)
? JSON.stringify(delegationCache.get(String(item.tool_id || "").trim()) || null)
: "";
if (!card) {
card = renderCard(item, key);
card.dataset.chatId = key;
card._delSig = delRecSig;
cards.set(key, card);
} else if (!sameItem(card._item, item) || card._delSig !== delRecSig) {
const next = renderCard(item, key);
card.replaceChildren(...Array.from(next.children));
card._syncQuestion = next._syncQuestion;
card._syncPermission = next._syncPermission;
card._delSig = delRecSig;
}
card._item = item;
}
if (inWorkRun) {
if (!run) {
let group = toolRuns.get(key);
if (!group && !incremental) {
for (let m = idx; m < runEnd && !group; m++) {
const memberKey = itemKey(entry.items[m], m);
for (const [oldKey, oldGroup] of toolRuns) {
if (
!wantedRuns.has(oldKey) &&
oldGroup.memberKeys?.has(memberKey)
) {
const discloseKey = "run:" + key;
toolRuns.delete(oldKey);
toolRuns.set(key, oldGroup);
if (
oldGroup.discloseKey &&
oldGroup.discloseKey !== discloseKey &&
entry.disclosures?.has(oldGroup.discloseKey)
) {
entry.disclosures.set(
discloseKey,
entry.disclosures.get(oldGroup.discloseKey),
);
entry.disclosures.delete(oldGroup.discloseKey);
}
oldGroup.discloseKey = discloseKey;
group = oldGroup;
break;
}
}
}
}
if (!group) {
const details = el("details", undefined, "chat-tool-run"),
summary = el("summary", undefined, "chat-tool-summary"),
body = el("div", undefined, "chat-tool-items");
group = {
details,
summary,
body,
pairs: new Map(),
memberKeys: new Set(),
discloseKey: "run:" + key,
};
details._minAtMs = null;
details._maxAtMs = null;
rememberDetails(details, () => group.discloseKey);
details.append(summary, body);
toolRuns.set(key, group);
} else {
group.memberKeys.clear();
group.details._minAtMs = null;
group.details._maxAtMs = null;
}
const nodeSet = new Set(),
activePairs = new Set();
group.activeNodes = nodeSet;
group.activePairs = activePairs;
run = {
...group,
key,
nodes: [],
nodeSet,
activePairs,
steps: new Map(),
categories: new Set(),
calls: new Map(),
pending: [],
pairs: group.pairs,
memberKeys: group.memberKeys,
count: 0,
tools: 0,
totalTools: 0,
completedTools: 0,
thoughts: 0,
notes: 0,
errors: 0,
detail: "",
thoughtDetail: "",
noteDetail: "",
activeDetail: "",
minAtMs: null,
maxAtMs: null,
diffFiles: new Set(),
diffAdded: 0,
diffDeleted: 0,
endIndex: idx,
};
wantedRuns.add(key);
pushTime(run.details, key, opensAt);
if (
!unreadInserted &&
entry.unreadFromId &&
entry.items
.slice(idx, runEnd)
.some((member) => member.id === entry.unreadFromId)
)
pushUnreadDivider();
nodes.push(run.details);
}
run.memberKeys.add(key);
run.endIndex = idx + 1;
if (atMs !== null) {
if (run.minAtMs === null || atMs < run.minAtMs) run.minAtMs = atMs;
if (run.maxAtMs === null || atMs > run.maxAtMs) run.maxAtMs = atMs;
run.details._minAtMs = run.minAtMs;
run.details._maxAtMs = run.maxAtMs;
}
let node = card;
if (isFoldedNote) {
wantedNotes.add(key);
let noteNode = noteCards.get(key);
const trimmed = assistantDisplayText(item).trim();
if (!noteNode) {
noteNode = renderWorkNote(item);
noteNode.dataset.chatId = key;
noteCards.set(key, noteNode);
} else if (noteNode._text !== trimmed) {
noteNode._text = trimmed;
if (noteNode._textNode) noteNode._textNode.textContent = trimmed;
}
run.notes++;
if (trimmed) {
run.noteDetail = trimmed;
run.activeDetail = trimmed;
}
node = noteNode;
} else if (item.kind === "reasoning") {
run.thoughts++;
const thoughtLine = firstNonEmptyLine(reasoningText(item, key));
if (!run.count)
run.thoughtDetail = thoughtLine || run.thoughtDetail;
run.activeDetail = thoughtLine || t("Reasoning");
} else {
run.tools++;
// Pair results by the wire tool ID, with ordered fallback for older transcripts.
const callId = item.call_id || item.tool_use_id || item.tool_id;
let pair;
if (item.kind === "tool_call") {
pair = run.pairs.get(key) || {
node: el("div", undefined, "chat-tool-pair"),
call: item,
callCard: card,
};
pair.call = item;
pair.callCard = card;
run.pairs.set(key, pair);
run.activePairs.add(key);
run.pending.push(pair);
if (callId) run.calls.set(String(callId), pair);
run.count++;
run.totalTools++;
const detail = toolDetail(item);
run.detail = detail || run.detail;
run.activeDetail = detail || item.tool_name || t("Tool call");
const step = toolStep(item.tool_name);
run.steps.set(step, (run.steps.get(step) || 0) + 1);
run.categories.add(toolCategory(item.tool_name));
if (
toolCategory(item.tool_name) === "fileChange" &&
/^(?:@@ |\+\+\+ |--- |diff --git |\*\*\* Update File:)/m.test(
item.text || "",
)
) {
run.diffFiles ||= new Set();
run.diffFiles.add(item.file_path || key);
for (const dl of String(item.text || "").split("\n")) {
if (dl.startsWith("+") && !dl.startsWith("+++"))
run.diffAdded = (run.diffAdded || 0) + 1;
else if (dl.startsWith("-") && !dl.startsWith("---"))
run.diffDeleted = (run.diffDeleted || 0) + 1;
}
}
} else {
pair = callId ? run.calls.get(String(callId)) : run.pending[0];
if (pair) {
const index = run.pending.indexOf(pair);
if (index >= 0) run.pending.splice(index, 1);
run.completedTools++;
if (item.is_error && pair.callCard?.children?.[0])
pair.callCard.children[0].dataset.error = "true";
const summary = card.children?.[0]?.children?.[0];
if (summary)
summary.textContent = [
t(item.is_error ? "Tool error" : "Tool output"),
pair.call.tool_name,
pair.call.title || pair.call.file_path,
]
.filter(Boolean)
.join(" · ");
} else {
run.totalTools++;
run.completedTools++;
const orphanDetail =
toolDetail(item) || firstNonEmptyLine(item.text);
run.detail = orphanDetail || run.detail;
run.activeDetail = orphanDetail || t("Tool activity");
}
}
node = pair?.node || card;
if (pair) {
const at =
pair.node.children?.[item.kind === "tool_call" ? 0 : 1];
if (at !== card) pair.node.insertBefore(card, at || null);
}
if (item.is_error) run.errors++;
}
if (!run.nodeSet.has(node)) {
run.nodeSet.add(node);
run.nodes.push(node);
const at = run.body.children?.[run.nodes.length - 1];
if (at !== node) run.body.insertBefore(node, at || null);
}
} else {
if (run) syncRunSummary(run, false);
run = null;
runEnd = 0;
pushTime(card, key, opensAt);
if (
!unreadInserted &&
entry.unreadFromId &&
item.id === entry.unreadFromId
)
pushUnreadDivider();
nodes.push(card);
}
}
for (const [key, group] of toolRuns)
if (!incremental) {
if (!wantedRuns.has(key)) {
group.details.remove();
resize?.unobserve(group.details);
toolRuns.delete(key);
} else {
for (const [callKey, pair] of group.pairs)
if (!group.activePairs?.has(callKey)) {
pair.node.remove();
group.pairs.delete(callKey);
}
for (const child of Array.from(group.body.children || []))
if (!group.activeNodes?.has(child)) child.remove();
}
}
for (const [key, card] of cards)
if (!incremental && !wanted.has(key)) {
card.remove();
resize?.unobserve(card);
cards.delete(key);
codeButtonsByCard.delete(key);
}
for (const [key, gap] of timeDividers)
if (!incremental && !nodes.includes(gap)) {
gap.remove();
timeDividers.delete(key);
}
for (const [key, noteNode] of noteCards)
if (!incremental && !wantedNotes.has(key)) {
noteNode.remove();
noteCards.delete(key);
}
if (!incremental) {
if (!unreadInserted && (!entry.unreadFromId || !unreadDivider?.parentElement))
unreadDivider?.remove();
for (const child of Array.from(feed.children || []))
if (child.className === "chat-empty") child.remove();
for (const dKey of entry.disclosures?.keys() || []) {
const keep =
cards.has(dKey) ||
dKey.startsWith("botnote:") ||
(dKey.startsWith("run:") && toolRuns.has(dKey.slice(4))) ||
(dKey.startsWith("past:") && cards.has(dKey.slice(5))) ||
(dKey.startsWith("user:") && cards.has(dKey.slice(5))) ||
(dKey.startsWith("code-wrap:") &&
cards.has(dKey.slice(10).replace(/:\d+$/, "")));
if (!keep) entry.disclosures.delete(dKey);
}
for (const rKey of origReasoning)
if (rKey !== "__live__" && !cards.has(rKey)) origReasoning.delete(rKey);
}
if (incremental) {
for (const node of nodes) feed.insertBefore(node, feedTail());
} else {
const notePlan = planBotNotes(buildFeedTimeline(nodes));
const desired = [];
for (const node of nodes) {
const beforeNotes = notePlan.beforeMap.get(node);
if (beforeNotes) desired.push(...beforeNotes);
desired.push(node);
}
if (notePlan.trailing.length) desired.push(...notePlan.trailing);
for (let idx = 0; idx < desired.length; idx++) {
const node = desired[idx];
const at = feed.children?.[idx];
if (at !== node && !inUse(node)) {
feed.insertBefore(node, at || null);
}
}
}
syncObservedTail();
feed.classList?.toggle?.("is-large-feed", (feed.children?.length || 0) >= 80);
tailRun = run;
syncTailRunSummary();
renderedCount = entry.items.length;
renderedItems = entry.items;
if (
!entry.items.some(
(item) =>
!isPureQuietAssistant(item) &&
!(
!isDividerItem(item) &&
(item.kind || "assistant") === "assistant" &&
!assistantDisplayText(item).trim() &&
!userAttachmentPaths(item).length
),
) &&
!botNoteCards.size &&
entry.loaded &&
!optimisticText() &&
!hasLiveStreamingPreview() &&
!entry.botChatState?.pending_prompt
) {
const empty = el("div", undefined, "chat-empty");
empty.append(el("p", t("Start a conversation"), "muted"));
feed.append(empty);
}
syncJumpButton();
syncProcessToggleButton();
applySearch(false);
syncHistoryControls();
syncQuestionCards();
syncLiveFallbackPrompt();
syncLiveCardVisibility();
syncOptimistic();
syncStreamingPreview();
syncStructuredPrompt();
if (incremental && botSession) syncBotNotes();
skeleton.hidden = !(
!entry.loaded &&
!entry.items.length &&
!optimisticText() &&
state.connection?.phase === "ready"
);
pinLatest();
restoreReader(anchor);
}
function rememberDetails(node, key) {
const resolve = () => (typeof key === "function" ? key() : key);
node.open = entry.disclosures?.get(resolve()) || false;
node.addEventListener("toggle", () => {
const current = resolve();
entry.disclosures ||= new Map();
if (node.open) entry.disclosures.set(current, true);
else entry.disclosures.delete(current);
syncProcessToggleButton();
syncJumpButton();
});
}
function lazyDetails(details, build) {
const load = () => {
if (details.dataset.loaded) return;
details.dataset.loaded = "true";
build();
};
details._loadLazy = load;
if (details.open) load();
else
details.addEventListener("toggle", () => {
if (details.open) load();
});
}
function userAttachmentPaths(item) {
return String(item?.file_path || "")
.split(/\r?\n/)
.map((s) => s.trim())
.filter(Boolean);
}
function parseOwnerDecisionFallback(text) {
const trimmed = String(text || "").trim();
const m = trimmed.match(/^\[Owner answered item #(\d+)(?::\s*([^\]]*))?\]\s*(?:Decision:\s*)?([\s\S]*)$/i);
if (!m) return null;
return { item_num: m[1], title: (m[2] || "").trim(), text: (m[3] || "").trim() };
}
function parseOrchMail(text) {
const raw = String(text || "").trim();
if (!raw.startsWith("[Krill orchestration]")) return null;
const items = [];
for (const line of raw.split(/\r?\n/)) {
const m = /^- item #(\d+)(?:\s*\((.+)\))?\s*\|\s*([a-z_]+)\s+from\s+([^|]+?)\s*(?:\||$)/i.exec(line.trim());
if (m) items.push({ n: m[1], title: (m[2] || "").trim(), kind: m[3].toLowerCase(), from: m[4].trim() });
}
return { items, raw };
}
function orchMailSummary(info) {
if (info.items.length > 1) return fmtT(t, "{0} worker updates · #{1} +{2} more", info.items.length, info.items[0].n, info.items.length - 1);
if (info.items.length === 1) {
const it = info.items[0],
k = it.kind === "worker_done" ? "done" : it.kind === "question" ? "question" : it.kind === "escalation" ? "escalation" : it.kind === "decision_gate" ? "decision" : "update";
return fmtT(t, "Worker update · {0} ({1})", it.title ? `#${it.n} ${it.title}` : `#${it.n}`, t(k));
}
return t("Worker notification");
}
function renderCard(item, key) {
const dk = dividerKind(item);
if (dk) {
const divider = el("div", undefined, `chat-divider chat-divider-${dk}`);
divider.setAttribute("role", "separator");
divider.dataset.divider = dk;
if (dk === "context_rollover" && String(item.text || "").trim()) {
const det = el("details", undefined, "chat-divider-rollover");
det.append(
el("summary", String(item.title || "").trim() || t("Context rolled over"), "chat-divider-label"),
el("p", String(item.text || "").trim(), "chat-divider-summary"),
);
divider.append(det);
} else {
const label =
t(String(item.text || item.title || "").trim()) ||
t(dk === "context_clear" ? "Context cleared" : dk === "context_rollover" ? "Context rolled over" : "Agent switched");
divider.append(el("span", label, "chat-divider-label"));
}
return divider;
}
const orchMail =
item.kind === "user" && !userAttachmentPaths(item).length
? parseOrchMail(item.text)
: null;
const fallbackDecision =
!orchMail && item.kind === "user" && !userAttachmentPaths(item).length
? parseOwnerDecisionFallback(item.text)
: null;
const kind = orchMail ? "orch_mail" : fallbackDecision ? "bot_decision_answer" : item.kind || "assistant",
card = el("article", undefined, `chat-card chat-${kind}`),
richOpts = richOptsFor(key);
codeButtonsByCard.set(key, []);
if (kind === "orch_mail") {
card.className = "chat-card chat-bot-note chat-orch-mail";
const det = el("details", undefined, "chat-orch-mail-details"),
sum = el("summary", undefined, "chat-bot-note-summary");
sum.append(el("span", orchMailSummary(orchMail), "chat-orch-mail-label"));
rememberDetails(det, `orch:${key}`);
det.append(sum, el("pre", orchMail.raw, "chat-orch-mail-raw"));
card.append(det);
} else if (kind === "bot_decision_answer") {
return decisionNotice(fallbackDecision || item);
} else if (kind === "user") {
const bubble = el("div", undefined, "chat-user-bubble"),
attPaths = userAttachmentPaths(item),
hasText = Boolean(String(item.text || "").trim());
if (attPaths.length) {
const attRow = el("div", undefined, "chat-user-attachments");
let imgNum = 0;
for (const rawPath of attPaths) {
const base = rawPath.split(/[\\/]/).filter(Boolean).pop() || rawPath,
isImg = isImgRef(base),
isMobileHashImg = isImg && /^mobile-[0-9a-f]{24,}\.[a-z0-9]+$/i.test(base),
label = isImg ? (isMobileHashImg ? t("Photo #{0}", ++imgNum) : `#${++imgNum} ${base}`) : base,
chip = el(isImg ? "button" : "span", label, isImg ? "chat-file-chip chat-user-attachment-chip chat-file-chip-image" : "chat-file-chip chat-user-attachment-chip");
if (isImg) chip.type = "button";
chip.setAttribute("title", rawPath);
chip.dataset.attachmentPath = rawPath;
if (isImg) {
chip.setAttribute("aria-label", imgAria(richOpts, label));
const glyph = svgIcon("image");
if (glyph) chip.insertBefore(glyph, chip.children?.[0] || null);
chip.addEventListener("click", () => {
if (!openChatImage(rawPath, base)) copyChatPath(rawPath);
});
} else {
chip.setAttribute("role", "button");
chip.tabIndex = 0;
chip.setAttribute("aria-label", `${label} · ${t("Copy path")}`);
const act = () => richOpts.onFileChip?.(rawPath, rawPath);
chip.addEventListener("click", act);
chip.addEventListener("keydown", (e) => {
if (e.key === "Enter" || e.key === " ") {
e.preventDefault();
act();
}
});
}
attRow.append(chip);
}
bubble.append(attRow);
}
if (hasText || !attPaths.length) {
const body = renderRichText(el, item.text, { ...richOpts, preserveLineBreaks: true });
if (userMessageFolds(item.text)) {
const foldKey = `user:${key}`,
foldWrap = el("div", undefined, "chat-user-fold"),
toggleBtn = button(
"",
() => {
const nextOpen = !entry.disclosures?.get(foldKey);
entry.disclosures ||= new Map();
if (nextOpen) entry.disclosures.set(foldKey, true);
else entry.disclosures.delete(foldKey);
syncFold();
},
"ghost small chat-user-fold-toggle",
),
syncFold = () => {
const open = Boolean(entry.disclosures?.get(foldKey)),
label = t(open ? "Show less" : "Show full message");
foldWrap.dataset.folded = String(!open);
toggleBtn.textContent = label;
toggleBtn.setAttribute("aria-expanded", String(open));
toggleBtn.setAttribute("aria-label", label);
};
foldWrap.append(body);
syncFold();
bubble.append(foldWrap, toggleBtn);
} else {
bubble.append(body);
}
}
card.append(bubble, messageMeta(item));
} else if (kind === "assistant") {
if (isDelegationItem(item)) {
card.append(renderDelegationCard(item));
} else {
const shown = assistantDisplayText(item);
card.append(renderRichText(el, shown, richOpts), ...outputCards(item, shown), messageMeta(item));
}
} else if (kind === "reasoning") {
const translated = hasTr(item.translated_text),
fallbackHead = t(item.status === "completed" ? "Thought" : "Reasoning"),
headText = () =>
translated
? firstNonEmptyLine(reasoningText(item, key)) || fallbackHead
: fallbackHead,
details = el("details", undefined, "chat-reasoning"),
summary = el("summary", undefined, "chat-reasoning-summary"),
iconWrap = el("span", undefined, "chat-reasoning-icon"),
brain = svgIcon("brain"),
headline = el("span", headText(), "chat-reasoning-headline"),
caretWrap = el("span", undefined, "chat-reasoning-caret"),
caret = svgIcon("chevronRight");
iconWrap.setAttribute("aria-hidden", "true");
if (brain) iconWrap.append(brain);
caretWrap.setAttribute("aria-hidden", "true");
if (caret) caretWrap.append(caret);
summary.append(iconWrap, headline, caretWrap);
rememberDetails(details, key);
details.append(summary);
lazyDetails(details, () => {
const body = el("div", undefined, "chat-reasoning-body");
if (translated) {
const headBar = el("div", undefined, "chat-reasoning-body-head"),
content = el("div", undefined, "chat-reasoning-text"),
origBtn = button(
"",
() => {
if (origReasoning.has(key)) origReasoning.delete(key);
else origReasoning.add(key);
syncR();
for (const g of toolRuns.values()) if (g.memberKeys?.has(key)) { renderItems(); break; }
},
"chat-reasoning-orig-btn",
),
syncR = () => {
headline.textContent = headText();
syncOrigBtn(origBtn, origReasoning.has(key));
content.replaceChildren(renderRichText(el, reasoningText(item, key), richOpts));
};
headBar.append(origBtn);
body.append(headBar, content);
syncR();
} else {
body.append(renderRichText(el, item.text, richOpts));
}
details.append(body);
});
card.append(details);
} else if (kind === "tool_result") {
const details = el("details", undefined, "chat-tool-result");
rememberDetails(details, key);
details.append(
el("summary", t(item.is_error ? "Tool error" : "Tool output")),
);
lazyDetails(details, () =>
details.append(el("pre", item.text, "chat-code")),
);
card.append(details);
} else if (kind === "tool_call") {
const details = el("details", undefined, "chat-tool-call"),
head = el("summary", undefined, "chat-tool-head"),
line = toolLineLabel(item),
iconWrap = el("span", undefined, "chat-tool-icon"),
glyph = svgIcon(line.icon);
if (item.is_error) details.dataset.error = "true";
iconWrap.setAttribute("aria-hidden", "true");
if (glyph) iconWrap.append(glyph);
head.append(iconWrap);
if (line.verb) head.append(el("span", t(line.verb), "chat-tool-verb"));
if (line.target)
head.append(el("span", line.target, "chat-tool-title"));
else if (!line.verb)
head.append(
el("span", item.tool_name || t("Tool call"), "chat-tool-title"),
);
const hasDetail = Boolean(
item.file_path || (item.text && item.text !== item.file_path),
);
if (hasDetail) {
const caretWrap = el("span", undefined, "chat-tool-caret"),
caret = svgIcon("chevronRight");
caretWrap.setAttribute("aria-hidden", "true");
if (caret) caretWrap.append(caret);
head.append(caretWrap);
}
rememberDetails(details, key);
details.append(head);
if (item.file_path && !READ_ONLY_TOOLS.test(String(item.tool_name || "").trim()))
details.append(
button(
t("Current diff"),
() => openDiff(item.file_path),
"ghost small",
),
);
if (item.text && item.text !== item.file_path)
lazyDetails(details, () => {
const isDiff =
toolCategory(item.tool_name) === "fileChange" &&
/^(?:@@ |\+\+\+ |--- |diff --git |\*\*\* Update File:)/m.test(
item.text,
);
const pre = el(
"pre",
isDiff ? undefined : item.text,
isDiff ? "chat-tool-body git-patch" : "chat-tool-body",
);
if (isDiff) renderDiffContent(pre, item.text);
details.append(pre);
});
card.append(details);
} else if (kind === "question") renderQuestionCard(card, item, key);
else if (kind === "permission") {
let permBusy = false,
permMode = null;
function syncPermission() {
const lastPermIdx = findTrailingPermissionIndex(),
isLatest =
lastPermIdx >= 0 &&
itemKey(entry.items[lastPermIdx], lastPermIdx) === key,
statusLp =
matchesChatAgent(entry.composerStatus?.agent)
? entry.composerStatus?.live_prompt
: null,
lp =
isLatest && !activeQuestionKey && capability("live_prompt_reply")
? statusLp
: null,
modeKey = lp ? JSON.stringify([lp, permBusy, state.connection?.phase === "ready"]) : "hist";
if (permMode === modeKey) return;
permMode = modeKey;
const children = [
el(
"header",
`${t("Permission")} • ${item.title || item.tool_name || t("Approval")}`,
"chat-role",
),
];
const hasLivePty = !botSession || effectiveLifecycle() === "pty_takeover" || (!isStructuredBot() && !isAtRestBot());
if (!fillLivePromptControls(children, item.text, lp, permBusy, (busy) => {
permBusy = busy;
permMode = null;
if (!disposed) syncPermission();
})) {
children.push(
renderRichText(el, item.text || "", { ...richOpts, preserveLineBreaks: true }),
);
if (hasLivePty && !(isStructuredBot() && entry.botChatState?.pending_prompt)) {
children.push(
el(
"p",
t("Historical request. Confirm the current request in Term."),
"muted",
),
button(t("Confirm in Term"), () => switchToTerm(), "ghost small"),
);
} else if (!hasLivePty) {
children.push(el("p", t("Historical request."), "muted"));
}
}
card.replaceChildren(...children);
}
card._syncPermission = syncPermission;
syncPermission();
}
if (botSession && (kind === "user" || kind === "assistant") && String(item.text || "").trim()) {
const explicitBotItemId = String(item?.bot_item_id || item?.item_uid || "").trim();
attachSwipeReply(card, () => ({ itemId: explicitBotItemId, isBotItem: Boolean(explicitBotItemId), excerpt: item.text || item.title || "" }));
}
return card;
}
function renderQuestionCard(card, item, key) {
const history = el("details", undefined, "chat-past-question"),
summary = el("summary"),
body = el("div", undefined, "chat-past-question-body");
let wasLive = false,
ignoreToggle = false,
cardError = "",
sendingIndex = -1;
history.open = entry.disclosures?.get("past:" + key) || false;
history.addEventListener("toggle", () => {
if (ignoreToggle || activeQuestionKey === key) return;
entry.disclosures ||= new Map();
if (history.open) entry.disclosures.set("past:" + key, true);
else entry.disclosures.delete("past:" + key);
});
history.append(summary, body);
card.append(history);
body.append(el("p", item.text, "chat-p"));
const list = el("div", undefined, "chat-question-options"),
selected = new Set(),
buttons = [];
const custom = el("input");
custom.type = "text";
custom.value = "";
custom.placeholder = t("Other (write-in)…");
custom.setAttribute("aria-label", t("Other answer notes"));
const statusNote = el(
"p",
t(
"These are answer notes only. Confirm the current question and enter your answer in Term.",
),
"muted",
);
const currentLive = () => {
if (activeQuestionKey !== key) return null;
const q = opts.getQuestion?.() || liveQuestion;
return matchesLiveQuestion(item, q) ? q : null;
};
const draftAnswer = () =>
[
...[...selected].map((i) => item.options?.[i]?.label).filter(Boolean),
String(custom.value || "").trim(),
]
.filter(Boolean)
.join(", ");
const copyBtn = button(
t("Copy answer"),
() => {
const ans = draftAnswer();
if (ans) copyText(ans, copyBtn);
},
"secondary small",
);
const sendAnswerBtn = button(
t("Send answer"),
() => {
const question = currentLive();
if (question)
sendFromCard(question, draftFor(question).selected.slice());
},
"primary small",
);
const termBtn = button(
t("Confirm in Term"),
() => switchToTerm(),
"ghost small",
);
const otherSendBtn = button(
t("Send other"),
() => {
const question = currentLive(),
lp =
capability("live_prompt_reply") &&
matchesChatAgent(entry.composerStatus?.agent)
? entry.composerStatus?.live_prompt
: null,
text = String(custom.value || "").trim(),
otherIndex = question?.choices?.findIndex((c) =>
isWriteInLabel(c?.label),
);
if (
!question?.enabled ||
entry.questionSending ||
disposed ||
!lp?.allows_other ||
otherIndex < 0 ||
!text
)
return;
run(async () => {
entry.questionSending = true;
cardError = "";
syncCard();
renderLiveQuestion();
updateComposer();
try {
await ctx.rpc({
action: "live_prompt_reply",
session: sessionId,
expected_prompt: lp.prompt || item.text || "",
choice: otherIndex,
custom_text: text,
});
custom.value = "";
ctx.toast?.(t("Answer sent"));
if (!disposed) {
await pollNow();
await refreshStatus(true);
}
} catch (error) {
if (!disposed) cardError = cleanRpcError(error, t);
} finally {
entry.questionSending = false;
if (!disposed) {
syncCard();
renderLiveQuestion();
updateComposer();
}
}
});
},
"primary small chat-other-submit",
);
otherSendBtn.hidden = true;
async function sendFromCard(question, picks) {
if (
!question?.enabled ||
entry.questionSending ||
disposed ||
(!picks.length && !question.multiple)
)
return;
const draft = entry.questionDraft;
entry.questionSending = true;
sendingIndex = !question.multiple && picks.length === 1 ? picks[0] : -1;
cardError = "";
syncQuestionCards();
renderLiveQuestion();
if (panelOpen(replyPanel)) renderReplyPanel(replyPanel);
try {
await opts.onAnswerQuestion(question.token, picks);
if (disposed || ctx.signal?.aborted) return;
if (draft && entry.questionDraft === draft) entry.questionDraft = null;
if (panelOpen(replyPanel)) ctx.closeSheet?.();
ctx.toast?.(t("Answer sent"));
if (picks.some((i) => isWriteInLabel(question.choices[i]?.label)))
switchToTerm();
} catch (error) {
if (!disposed) cardError = cleanRpcError(error, t);
} finally {
entry.questionSending = false;
sendingIndex = -1;
if (!disposed) {
syncQuestionCards();
renderLiveQuestion();
if (panelOpen(replyPanel)) renderReplyPanel(replyPanel);
}
}
}
function syncCard() {
const question = activeQuestionKey === key ? liveQuestion : null,
isLive = Boolean(question);
card.dataset.liveQuestion = String(isLive);
const prefix = t(isLive ? "Current question" : "Past question");
summary.textContent = item.title ? `${prefix} • ${item.title}` : prefix;
if (isLive && !history.open) {
ignoreToggle = true;
history.open = true;
Promise.resolve().then(() => {
ignoreToggle = false;
});
} else if (!isLive && wasLive) {
const saved = entry.disclosures?.get("past:" + key) || false;
if (history.open !== saved) {
ignoreToggle = true;
history.open = saved;
Promise.resolve().then(() => {
ignoreToggle = false;
});
}
}
wasLive = isLive;
if (isLive) {
const draft = draftFor(question),
picks = question.multiple
? draft.selected
: sendingIndex >= 0
? [sendingIndex]
: [],
enabled = question.enabled && !entry.questionSending && !disposed;
buttons.forEach(({ button: b, baseLabel }, i) => {
const active = picks.includes(i);
b.textContent = question.multiple
? `${active ? "☑ " : "☐ "}${baseLabel}`
: baseLabel;
b.className = `${active ? "primary" : "ghost"} small chat-opt`;
b.setAttribute("aria-pressed", String(active));
b.disabled = !enabled;
});
const lp =
capability("live_prompt_reply") &&
matchesChatAgent(entry.composerStatus?.agent)
? entry.composerStatus?.live_prompt
: null,
otherLiveIndex =
lp?.kind === "numbered_menu" && lp.allows_other
? question.choices.findIndex((c) => isWriteInLabel(c?.label))
: -1;
custom.hidden = otherLiveIndex < 0;
otherSendBtn.hidden = otherLiveIndex < 0;
otherSendBtn.disabled =
!enabled || !String(custom.value || "").trim();
copyBtn.hidden = true;
copyBtn.disabled = true;
sendAnswerBtn.hidden = !question.multiple;
sendAnswerBtn.disabled = !enabled;
sendAnswerBtn.textContent = t(
entry.questionSending ? "Sending answer…" : "Send answer",
);
sendAnswerBtn.setAttribute("aria-label", sendAnswerBtn.textContent);
termBtn.textContent = t("Write an answer in Term");
termBtn.setAttribute("aria-label", termBtn.textContent);
const note =
cardError ||
(entry.questionSending
? t("Sending answer…")
: !question.enabled
? t(
"Waiting for the current question. Check Term if this continues.",
)
: question.multiple
? t("Select answers, then submit")
: "");
statusNote.textContent = note;
statusNote.hidden = !note;
statusNote.dataset.error = String(Boolean(cardError));
} else {
cardError = "";
buttons.forEach(({ button: b, baseLabel }, i) => {
const active = selected.has(i);
b.textContent = baseLabel;
b.className = `${active ? "primary" : "ghost"} small chat-opt`;
b.setAttribute("aria-pressed", String(active));
b.disabled = false;
});
custom.hidden = false;
otherSendBtn.hidden = true;
const has = Boolean(draftAnswer());
copyBtn.hidden = !has;
copyBtn.disabled = !has;
sendAnswerBtn.hidden = true;
sendAnswerBtn.disabled = true;
const hasLivePty = !botSession || effectiveLifecycle() === "pty_takeover" || (!isStructuredBot() && !isAtRestBot());
termBtn.hidden = !hasLivePty;
termBtn.textContent = t("Confirm in Term");
termBtn.setAttribute("aria-label", termBtn.textContent);
statusNote.textContent = hasLivePty
? t(
"These are answer notes only. Confirm the current question and enter your answer in Term.",
)
: t("Past question");
statusNote.hidden = false;
statusNote.dataset.error = "false";
}
}
for (const [index, opt] of (item.options || []).entries()) {
const baseLabel = opt.description
? `${opt.label} — ${opt.description}`
: opt.label;
const b = button(
baseLabel,
() => {
const question = currentLive();
if (question) {
if (!question.enabled || entry.questionSending || disposed)
return;
cardError = "";
if (question.multiple) {
const draft = draftFor(question),
cur = draft.selected;
draft.changed = true;
draft.selected = cur.includes(index)
? cur.filter((i) => i !== index)
: [...cur, index];
syncCard();
renderLiveQuestion();
if (panelOpen(replyPanel)) renderReplyPanel(replyPanel);
} else {
sendFromCard(question, [index]);
}
return;
}
if (!item.multi_select) selected.clear();
if (selected.has(index)) selected.delete(index);
else selected.add(index);
syncCard();
},
"ghost small chat-opt",
);
b.setAttribute("aria-pressed", "false");
buttons.push({ button: b, baseLabel });
list.append(b);
}
custom.addEventListener("input", syncCard);
const otherRow = el("div", undefined, "chat-other-row");
otherRow.append(custom, otherSendBtn);
const actions = el("div", undefined, "chat-actions");
actions.append(sendAnswerBtn, termBtn, copyBtn);
body.append(list, otherRow, statusNote, actions);
card._syncQuestion = syncCard;
syncCard();
}
const renderDiffContent = (container, value) =>
M.renderDiffLines(container, value, { el, signal: ctx.signal, uiTextScale: state.preferences?.uiTextScale });
function openDiff(filePath) {
run(async () => {
const normalizePrefix = (p) =>
String(p || "").replace(/^\/private(?=\/(?:tmp|var)(?:\/|$))/, "");
const sess = state.sessions?.get(sessionId),
cwd = normalizePrefix(sess?.cwd).replace(/\/+$/, ""),
path = normalizePrefix(filePath);
const relPath =
cwd && path.startsWith(cwd + "/")
? path.slice(cwd.length + 1)
: filePath;
const data = await ctx.rpc({
action: "git",
session: sessionId,
path: relPath,
});
if (disposed || ctx.signal?.aborted) return;
ctx.sheet?.(
t("Current diff") + `: ${filePath}`,
[],
undefined,
(body) => {
const message =
data?.diff_status === "outside_scope"
? t("This file is outside the current workspace diff.")
: t(
"No current changes for this file. This is a historical tool record; its earlier diff is not stored here.",
);
if (data?.patch) {
const pre = el("pre", undefined, "chat-code git-patch");
renderDiffContent(pre, data.patch);
body.append(pre);
} else {
body.append(el("pre", message, "muted"));
}
},
);
});
}
function updateStatus() {
if (entry.progress?.direct) syncOptimistic();
const sess = state.sessions?.get(sessionId),
progress = entry.progress;
const currentItems = entry.live?.items || entry.items;
if (progress?.phase === "accepted" && sess?.state === "Working")
progress.confirmed = true;
const normProgressText = (s) =>
String(s || "")
.trim()
.replace(/\s+/g, " ");
if (
progress?.canConfirm &&
!progress.confirmed &&
(!progress.generation || progress.generation === entry.generation) &&
currentItems.some((item) => {
if (item.kind !== "user" || progress.ids.has(item.id)) return false;
const want = normProgressText(progress.text),
got = normProgressText(item.text);
if (got === want) return true;
if ((progress.photo || progress.fileLabel) && userAttachmentPaths(item).length > 0) {
return !want || got === want;
}
return false;
})
)
progress.confirmed = true;
const stallMsg = sess?.startup_stall
? t(
"The agent has not started. A shell startup file is stuck at {0}.",
sess.startup_stall,
)
: "";
const sessionErr = sess?.turn_error || sess?.last_error || stallMsg;
const exitedNow = isSessionExited();
const workingNow = isBotWorkingNow();
let status = workingNow ? "Working" : sess?.state || (isAtRestBot() ? "Ready" : "Unknown"),
message = sess?.lines?.at(-1) || "";
if (state.connection?.phase !== "ready") {
status = "Offline";
message = t("Offline. Reconnect to update activity.");
} else if (progress) {
if (sess?.state !== progress.lastState) {
progress.stateChanged = true;
progress.lastState = sess?.state;
}
const changed =
progress.stateChanged ||
(sess?.state_since_unix_ns &&
sess.state_since_unix_ns !== progress.stamp);
if (progress.phase === "sending") {
status = "Sending";
message = t("Sending…");
} else if (progress.phase === "error") {
status = "Blocked";
message =
progress.definitive && progress.error
? progress.error
: t("Send not confirmed. Draft kept; check activity before retrying.");
} else if (exitedNow) {
status = "Exited";
message = sessionErr || t("Session ended.");
} else if (sessionErr) {
status = sess?.turn_error || sess?.last_error ? "Blocked" : "Waiting";
message = sessionErr;
} else if (
changed &&
["Waiting", "Blocked", "Done"].includes(sess?.state)
)
message = t(
sess.state === "Done"
? "Completed"
: sess.state === "Waiting"
? "Waiting for input"
: "Agent blocked",
);
else if (sess?.state === "Working") {
status = "Working";
message = t("Working");
} else {
status = "Accepted";
message = t("Accepted. Awaiting agent response…");
}
if (
progress.phase !== "sending" &&
progress.phase !== "error" &&
!["Waiting", "Blocked", "Done", "Exited"].includes(status)
) {
const latest =
progress.generation === entry.generation
? currentItems.findLast(
(item) => !progress.ids.has(item.id) && item.kind !== "user" && !isDividerItem(item),
)
: null;
if (latest) {
if (latest.kind === "tool_call") {
status = "Working";
message = [
t("Tool activity"),
latest.tool_name,
latest.title || latest.file_path,
]
.filter(Boolean)
.join(" · ");
} else if (latest.kind === "tool_result" && latest.is_error) {
status = "Blocked";
message = t("Tool error");
} else if (
latest.kind === "question" ||
latest.kind === "permission"
) {
status = "Waiting";
message = t("Waiting for input");
} else if (status !== "Working") message = t("Response received");
}
}
} else if (sessionErr) {
status = exitedNow
? "Exited"
: sess?.turn_error || sess?.last_error
? "Blocked"
: "Waiting";
message = sessionErr;
} else if (botSession && exitedNow) {
status = "Exited";
message = t("Session ended.");
}
const unconfirmed = progress && !progress.confirmed,
// Online, the status above already names the send phase.
receipt = !unconfirmed || status !== "Offline"
? ""
: progress.phase === "sending"
? t("Sending…")
: progress.phase === "error"
? progress.definitive && progress.error
? progress.error
: t("Send not confirmed")
: t("Accepted. Awaiting agent response…"),
draft =
unconfirmed && !(progress.phase === "error" && progress.definitive)
? progress.text || t("Photo")
: "",
badge = t(status),
bare = (text) => text.replace(/[….]+$/, "");
const fullStatusMsg = [
receipt,
bare(message) === bare(badge) ? "" : message,
draft.length > 240 ? draft.slice(0, 240) + "…" : draft,
]
.filter(Boolean)
.join(" · ");
const isErrorStatus = status === "Blocked" || progress?.phase === "error";
const suppressedByDismiss = Boolean(
isErrorStatus &&
entry.dismissedErr &&
entry.dismissedErr === fullStatusMsg &&
!progress,
);
if (!isErrorStatus && entry.dismissedErr) entry.dismissedErr = "";
statusLine.hidden =
suppressedByDismiss ||
(!liveQuestion && !progress && !sessionErr && !(botSession && exitedNow) &&
state.connection?.phase === "ready" &&
!["Waiting", "Blocked", "Working"].includes(status));
// Plain work already shows in the transcript, so here it is only read out.
statusLine.className = `chat-status${status === "Working" && !receipt && !draft && !liveQuestion ? " sr-only" : ""}`;
statusBadge.textContent = badge;
statusBadge.dataset.state = status;
statusText.textContent = fullStatusMsg;
statusLine.title = fullStatusMsg;
if (isErrorStatus && fullStatusMsg) {
statusLine.dataset.expandable = "true";
statusDismissBtn.hidden = false;
} else {
delete statusLine.dataset.expandable;
delete statusLine.dataset.expanded;
statusDismissBtn.hidden = true;
}
skeleton.hidden = !(
!entry.loaded &&
!entry.items.length &&
!optimisticText() &&
state.connection?.phase === "ready"
);
const previewing = hasLiveStreamingPreview();
streamingDots.hidden = !(
state.connection?.phase === "ready" &&
workingNow &&
skeleton.hidden &&
!liveQuestion &&
!previewing &&
!entry.botChatState?.pending_prompt?.request_id
);
// One moving sign of work per screen: while the dots or the thinking mark show, header and tab dots hold still.
if (previewing && !entry.botChatState.streaming_text) shell.dataset.work = "thinking";
else if (!streamingDots.hidden) shell.dataset.work = "dots";
else delete shell.dataset.work;
syncTailRunSummary();
syncAgent();
}
function normalizeItems(res, start) {
return (res.items || []).map((item, index) => ({
...item,
id: item.id || `${start}:${index}`,
_pageStart: start,
_retainedBytes: JSON.stringify(item).length * 2,
}));
}
function clearTranscript(clearSessionState = true) {
prefetchedEarlier = null; fillPages = 0;
entry.composerStatus = null; entry.composerStatusAt = 0; entry.composerProbes = 0; statusFlight = null; clearStatusRetry();
entry.items = [];
entry.retainedBytes = 0;
if (clearSessionState) entry.disclosures?.clear();
if (clearSessionState) entry.origReasoning?.clear();
if (clearSessionState) entry.unreadFromId = null;
entry.streamingUnread = false;
entry.dismissedErr = "";
clearStreamingThrottle();
streamingRenderedAt = 0;
unreadDivider?.remove();
entry.pages = [];
entry.live = null;
entry.agent = "";
entry.bound = false;
cards.clear();
observedTail.clear();
noteCards.clear();
for (const node of botNoteCards.values()) node.remove();
botNoteCards.clear();
if (clearSessionState) {
entry.botNotes = [];
entry.botNotesSig = "";
}
codeButtonsByCard.clear();
if (clearSessionState) clearCopiedCode();
toolRuns.clear();
tailRun = null;
sentCards.clear();
if (clearSessionState) entry.waiting = [];
fallbackPermCard = null;
fallbackPermMode = null;
fallbackPermBusy = false;
streamingCard = null;
streamingReasonEl = sReasonTitle = sReasonBody = sReasonHead = sReasonBtn = sReasonTxt = null;
streamingBodyEl = null;
streamingSig = "";
structuredPromptCard = null;
structuredPromptSig = "";
structuredPromptBusy = false;
structuredPromptErr = "";
structuredPromptDraft = null;
feed.replaceChildren();
resize?.disconnect();
resize?.observe(feed);
resize?.observe(composer);
if (floatLiveCard) resize?.observe(floatLiveCard);
if (floatRateBanner) resize?.observe(floatRateBanner);
syncProcessToggleButton();
syncJumpButton();
}
// Pages are chronological links. Cursor numbers may decrease between live pages.
function rememberPage(start, next) {
if (
!Number.isSafeInteger(start) ||
!Number.isSafeInteger(next) ||
start < 0 ||
next < 0 ||
start === next
)
return;
const pages = entry.pages;
if (!pages.some((p) => p.start === start)) {
const after = pages.findIndex((p) => p.start === next),
before = pages.findIndex((p) => p.next === start);
pages.splice(
after >= 0 ? after : before >= 0 ? before + 1 : pages.length,
0,
{ start, next },
);
}
while (pages.length > pageLimit) {
const first = entry.items[0]?._pageStart ?? start,
index = pages.findIndex((p) => p.start === first);
if (index > 0) pages.shift();
else pages.pop();
}
}
function trimItems(fromStart) {
let bytes = entry.items.reduce(
(n, item) => n + (item._retainedBytes || 0),
0,
),
count = 0;
while (
entry.items.length - count > 1 &&
(entry.items.length - count > itemLimit || bytes > itemByteLimit)
) {
const item =
entry.items[fromStart ? count : entry.items.length - 1 - count];
bytes -= item._retainedBytes || 0;
count++;
}
entry.retainedBytes =
bytes +
(entry.live?.items.reduce(
(n, item) => n + (item._retainedBytes || 0),
0,
) || 0);
if (!count) return false;
if (fromStart) {
const removed = entry.items.splice(0, count),
first = entry.items[0];
// Re-read this page only when it actually contained an item that was clipped.
if (first && removed.at(-1)?._pageStart === first._pageStart)
first._clipped = true;
} else entry.items.length -= count;
return true;
}
function showPollError(error) {
const anchor = readerAnchor();
failures++;
pollStatus.hidden = false;
const when = lastSuccess
? new Date(lastSuccess).toTimeString().slice(0, 8)
: t("never");
const detail = error ? cleanRpcError(error, t) : "";
updateStatus();
pollText.textContent = `${t("Chat history update failed")} (${failures}). ${t("Last updated")}: ${when}. ${t("Retry or check Term.")}${detail ? ` ${detail}` : ""}`;
restoreReader(anchor);
}
function sameItem(a, b) {
if (!a || !b) return false;
if (
(b.id !== undefined && a.id !== b.id) ||
a.kind !== b.kind ||
a.text !== b.text ||
(a.translated_text || "") !== (b.translated_text || "") ||
a.at !== b.at ||
a.title !== b.title ||
a.tool_name !== b.tool_name ||
a.tool_id !== b.tool_id ||
a.file_path !== b.file_path ||
a.is_error !== b.is_error ||
a.status !== b.status ||
a.multi_select !== b.multi_select
)
return false;
const ao = a.options,
bo = b.options;
if (!!ao !== !!bo) return false;
if (ao) {
if (ao.length !== bo.length) return false;
for (let i = 0; i < ao.length; i++)
if (
ao[i]?.label !== bo[i]?.label ||
ao[i]?.description !== bo[i]?.description
)
return false;
}
return true;
}
let subscribed = false,
subscribedOffset = null,
subscribedConn = null,
pushGen = 0;
function pollDelay() {
return capability("chat_push") && subscribed ? 5000 : 1500;
}
function syncChatSubscription() {
if (!capability("chat_push")) return;
const connGen = state.connection?.generation ?? null;
const canSub =
!disposed &&
active() &&
isVisible() &&
entry.loaded &&
!state.cached &&
state.connection?.phase === "ready";
if (!canSub) {
if (subscribed) {
subscribed = false;
subscribedOffset = null;
subscribedConn = null;
schedule();
if (!state.cached && state.connection?.phase === "ready") {
try {
Promise.resolve(
ctx.rpc({ action: "chat_unsubscribe", session: sessionId }),
).catch(() => {});
} catch {}
}
}
return;
}
if (
subscribed &&
subscribedOffset === entry.offset &&
subscribedConn === connGen
)
return;
subscribed = true;
subscribedOffset = entry.offset;
subscribedConn = connGen;
schedule();
const sentOffset = entry.offset;
const clearSub = () => {
if (subscribedOffset === sentOffset && subscribedConn === connGen) {
subscribed = false;
subscribedOffset = null;
subscribedConn = null;
schedule();
}
};
try {
Promise.resolve(
ctx.rpc({ action: "chat_subscribe", session: sessionId, offset: sentOffset }),
).catch(clearSub);
} catch {
clearSub();
}
}
function applyAuthoritativeSessionState(nextState, explicitWorking) {
if (typeof nextState !== "string" || !nextState) return;
const sess = state.sessions?.get?.(sessionId);
if (sess && sess.state !== nextState) {
sess.state = nextState;
if (nextState === "Exited") sess.exited = true;
}
if (entry.botChatState && explicitWorking === undefined) {
if (nextState === "Working") entry.botChatState.working = true;
else if (["Done", "Waiting", "Blocked", "Exited"].includes(nextState))
entry.botChatState.working = false;
}
opts.onSessionState?.(sessionId, nextState);
ctx.onSessionState?.(sessionId, nextState);
syncWorkingControls();
}
function applyPollPayload(
res,
{ start, latest, resetHistory: wasResetHistory, changed, sameTail, fromPush, pg },
) {
const hadItems = entry.items.length,
wasLoaded = entry.loaded;
const generationChanged = Boolean(
!res.bound ||
(entry.generation &&
res.generation &&
entry.generation !== res.generation),
);
const keepReading = !following && !generationChanged && hadItems > 0;
const reset = Boolean(
generationChanged ||
(!keepReading && (res.reset || changed || (latest && wasResetHistory))),
);
const raced = !fromPush && !reset && pg !== undefined && pg !== pushGen,
rewound = raced && typeof res.next_offset === "number" && res.next_offset < entry.offset;
if (!raced && typeof res.session_state === "string" && res.session_state) {
applyAuthoritativeSessionState(
res.session_state,
typeof res.working === "boolean" ? res.working : undefined,
);
}
if (typeof res.is_bot_home === "boolean") {
entry.isBotHome = res.is_bot_home;
}
let botNotesChanged = false;
if (Array.isArray(res.bot_notes)) {
const sig = JSON.stringify(res.bot_notes);
if (sig !== (entry.botNotesSig || "")) {
entry.botNotes = res.bot_notes;
entry.botNotesSig = sig;
botNotesChanged = true;
}
}
const rItems = res.items || [];
const metaChanged =
entry.agent !== (res.agent || "") || entry.bound !== !!res.bound;
const anchor =
(!sameTail && (rItems.length || metaChanged || reset)) || !pollStatus.hidden
? readerAnchor()
: null;
const generationSwitched = Boolean(
entry.progress?.generation &&
res.generation &&
entry.progress.generation !== res.generation,
);
if (
res.reset &&
entry.progress &&
entry.progress.phase !== "sending" &&
(generationSwitched || (rItems.length > 0 && !entry.progress.direct))
)
entry.progress.rendered = true;
if (reset) {
clearTranscript(generationChanged);
following = true;
}
entry.generation = res.generation || entry.generation;
entry.agent = res.agent || "";
entry.bound = !!res.bound;
entry.initialized = entry.bound;
entry.loaded = true;
refreshLatest = false;
resetHistory = false;
entry.latestRecovery = false;
if (latest && !rewound) delete entry.truncated;
const effectiveStart = res.page_start ?? (res.reset ? 0 : start);
const incoming = normalizeItems(res, effectiveStart),
before = entry.items.length,
prevIds = new Set(entry.items.map((item) => item.id));
let reconciled = false;
if (incoming.length) {
if ((latest || (keepReading && res.reset)) && !reset && !sameTail && !rewound) {
const incomingIds = new Set(incoming.map((item) => item.id));
let overlap = entry.items.findIndex((old) => incomingIds.has(old.id)), merged = incoming;
if (overlap < 0 && entry.items.length) {
const sig = (x) => `${x.kind || ""}\0${x.at ?? ""}\0${x.tool_id || x.tool_name || ""}\0${String(x.text || "").slice(0, 128)}`,
a = entry.items.map(sig), b = incoming.map(sig),
tryAt = (oi, ni, n) => {
if ((n < 2 && !(n === 1 && incoming[ni]?.at != null)) || !a.slice(oi, oi + n).every((v, j) => v === b[ni + j])) return 0;
overlap = oi;
merged = incoming.map((x, i) => (i >= ni && i < ni + n ? { ...x, id: entry.items[oi + i - ni].id } : x));
return 1;
};
for (let k = Math.max(0, a.length - b.length); k < a.length && !tryAt(k, 0, a.length - k); k++);
for (let m = 1; overlap < 0 && m < b.length && !tryAt(0, m, Math.min(a.length, b.length - m)); m++);
}
if (overlap < 0 && !following && hadItems > 0) {
entry.live = {
items: incoming,
offset: typeof res.next_offset === "number" ? res.next_offset : entry.offset,
};
const firstNew = incoming.find((item) => !isPureQuietAssistant(item));
if (firstNew) entry.unreadFromId ||= firstNew.id;
} else {
const next =
overlap >= 0
? [...entry.items.slice(0, overlap), ...merged]
: merged;
reconciled =
next.length !== entry.items.length ||
next.some((item, i) => !sameItem(entry.items[i], item));
if (reconciled) entry.items = next;
}
} else if (!sameTail && !rewound) {
const byId = new Map(entry.items.map((item, i) => [item.id, i]));
for (const item of incoming) {
const at = byId.get(item.id);
if (at === undefined) {
byId.set(item.id, entry.items.length);
entry.items.push(item);
} else if (!sameItem(entry.items[at], item)) {
entry.items[at] = item;
reconciled = true;
}
}
}
rememberPage(effectiveStart, res.next_offset);
}
const freshDelegations = incoming.filter(
(item) => isDelegationItem(item) && !prevIds.has(item.id),
);
if (freshDelegations.length) resetDelegationCooldownForItems(freshDelegations);
const trimmed = incoming.length && trimItems(true);
if (
!reset &&
wasLoaded &&
hadItems > 0 &&
!following &&
entry.items.length > before
) {
const firstUnread = entry.items.find(
(item) => !prevIds.has(item.id) && !isPureQuietAssistant(item),
);
if (firstUnread) entry.unreadFromId ||= firstUnread.id;
}
if (typeof res.bot_id === "string" && res.bot_id) {
resolvedBotId = res.bot_id;
}
if (typeof res.next_offset === "number" && !rewound) entry.offset = res.next_offset;
if (fromPush && subscribed) {
subscribedOffset = entry.offset;
subscribedConn = state.connection?.generation ?? null;
}
lastSuccess = entry.lastSuccess = Date.now();
failures = 0;
pollStatus.hidden = true;
const hasInlineBotState = Boolean(
botSession &&
("streaming_text" in res ||
"streaming_reasoning" in res ||
"streaming_reasoning_translated" in res ||
"pending_prompt" in res ||
typeof res.working === "boolean" ||
typeof res.lifecycle === "string" ||
typeof res.engine_mode === "string" ||
typeof res.active_agent_id === "string" ||
typeof res.runtime_fence === "number" ||
"staged_switch" in res),
);
const committedAssistant = incoming.some(
(item) =>
!prevIds.has(item.id) &&
!isDividerItem(item) &&
(item.kind || "assistant") === "assistant" &&
Boolean(assistantDisplayText(item).trim()),
);
if (hasInlineBotState && !raced) {
const merged = { ...(entry.botChatState || {}) };
if ("streaming_text" in res) merged.streaming_text = res.streaming_text || "";
if ("streaming_reasoning" in res) merged.streaming_reasoning = res.streaming_reasoning || "";
if ("streaming_reasoning_translated" in res) merged.streaming_reasoning_translated = res.streaming_reasoning_translated || "";
else if ("streaming_reasoning" in res) merged.streaming_reasoning_translated = "";
if ("pending_prompt" in res) merged.pending_prompt = res.pending_prompt || null;
if (typeof res.working === "boolean") merged.working = res.working;
if (typeof res.lifecycle === "string" && res.lifecycle) merged.lifecycle = res.lifecycle;
if (typeof res.engine_mode === "string" && res.engine_mode) merged.engine_mode = res.engine_mode;
if (typeof res.active_agent_id === "string" && res.active_agent_id) merged.active_agent_id = res.active_agent_id;
if (typeof res.runtime_fence === "number") merged.runtime_fence = res.runtime_fence;
if ("staged_switch" in res) merged.staged_switch = res.staged_switch || null;
if (committedAssistant && merged.working === false) {
merged.streaming_text = "";
merged.streaming_reasoning = "";
merged.streaming_reasoning_translated = "";
}
applyBotChatState(merged);
} else if (!raced && botSession && committedAssistant && entry.botChatState && (res.session_state === "Done" || entry.botChatState.working === false)) {
entry.botChatState.streaming_text = "";
entry.botChatState.streaming_reasoning = "";
entry.botChatState.streaming_reasoning_translated = "";
}
if (
reconciled ||
entry.items.length !== before ||
trimmed ||
metaChanged ||
botNotesChanged ||
!wasLoaded ||
(reset && (hadItems || !renderedItems))
)
renderItems(!reset && !trimmed && !reconciled ? before : undefined);
updateStatus();
restoreReader(anchor);
pruneCache(state);
if (!sameTail && (incoming.length || botNotesChanged || reset || !wasLoaded || reconciled))
persistEntryToLocalDb();
refreshStatus(
incoming.some(
(item) => item.kind === "permission" || item.kind === "question",
),
).catch(() => {});
if (shouldPollBotChatState() && !hasInlineBotState)
refreshBotChatState(fromPush || incoming.length > 0).catch(() => {});
syncChatSubscription();
}
function applyCrossClientClear(clearedAtMs, resAgent) {
const adoptHistorical =
!entry.initialized &&
!entry.items.length &&
entry.clearedAtMs === undefined;
const keepProgress = Boolean(
entry.progress &&
(adoptHistorical ||
(typeof entry.progress.at === "number" &&
entry.progress.at > clearedAtMs)),
);
entry.clearedAtMs = clearedAtMs;
if (adoptHistorical) {
if (resAgent && !entry.agent) entry.agent = resAgent;
entry.loaded = true;
entry.latestRecovery = false;
pollStatus.hidden = true;
renderItems();
updateStatus();
syncChatSubscription();
refreshStatus().catch(() => {});
return;
}
const prevAgent = entry.agent;
entry.clearEpoch = (entry.clearEpoch || 0) + 1;
earlierEpoch++;
earlierQueued = false;
failedEarlier = false;
autoBlocked = null;
resetHistory = false;
refreshLatest = false;
failures = 0;
pollStatus.hidden = true;
following = true;
clearTranscript(true);
entry.agent = resAgent || prevAgent || "";
entry.model = null;
if (liveQuestion?._fromLivePrompt) setQuestion(null);
entry.offset = 0;
entry.generation = "";
entry.initialized = false;
entry.loaded = true;
entry.latestRecovery = false;
if (!keepProgress) entry.progress = null;
{
const sc = resolveChatDbScope();
if (sc && M.localDb) M.localDb.del(sc.hostId, sc.scope, "chat", String(sessionId));
if (sc && M.chatStorage?.remove) M.chatStorage.remove(sc.scope, sessionId);
}
subscribed = false;
subscribedOffset = null;
subscribedConn = null;
renderItems();
updateStatus();
syncChatSubscription();
refreshStatus(true).catch(() => {});
}
function handlePush(p) {
if (disposed || !p || p.session !== sessionId) return;
if (p.push === "chat_stale") {
pushGen++;
subscribedOffset = null;
refreshLatest = true;
if (inFlight) refreshPollQueued = true;
if (
active() &&
isVisible() &&
!state.cached &&
!entry.clearing &&
!earlierPending &&
!entry.live &&
state.connection?.phase === "ready"
) {
pollNow();
}
return;
}
if (
!active() ||
!isVisible() ||
state.cached ||
entry.clearing ||
earlierPending ||
entry.live ||
state.connection?.phase !== "ready"
)
return;
if (p.push !== "chat_delta" || !p.data || typeof p.data !== "object")
return;
pushGen++;
const res = p.data;
if (
typeof res.cleared_at_ms === "number" &&
res.cleared_at_ms > (entry.clearedAtMs || 0)
) {
applyCrossClientClear(res.cleared_at_ms, res.agent);
if (!res.bound && !(res.items || []).length) return;
}
const changed = Boolean(
entry.generation && res.generation && entry.generation !== res.generation,
);
if (
res.reset ||
changed ||
(!res.bound && (entry.items.length || entry.latestRecovery)) ||
(typeof res.page_start === "number" && res.page_start > entry.offset)
) {
if (!(typeof res.page_start === "number" && res.page_start > entry.offset))
requestLatest();
pollNow();
return;
}
applyPollPayload(res, {
start: res.page_start ?? entry.offset,
latest: false,
resetHistory: false,
changed: false,
sameTail: false,
fromPush: true,
});
}
pushHandlers.add(handlePush);
async function pollNow(initial = false) {
// 숨은 Chat도 첫 내용을 받을 때까지는 받아 둔다(실패 2회까지). 연결 전에 마운트돼 첫 프리페치를 놓쳐도 ready 뒤 update()가 다시 받아, Chat을 누른 첫 프레임에 내용이 있다.
if (
!active() ||
state.cached ||
(!visible && !initial && (entry.loaded || failures >= 2)) ||
globalThis.document?.hidden ||
globalThis.document?.visibilityState === "hidden" ||
inFlight ||
earlierPending ||
(entry.live && !resetHistory) ||
state.connection?.phase !== "ready"
)
return;
let epoch = earlierEpoch,
clearEpoch = entry.clearEpoch || 0;
const prefetch = !visible,
owner = ctx.transport,
linkEpoch = state.connection?.generation;
const current = () =>
active() &&
epoch === earlierEpoch &&
clearEpoch === (entry.clearEpoch || 0) &&
owner === ctx.transport &&
linkEpoch === state.connection?.generation &&
!state.cached &&
(visible || prefetch) &&
!globalThis.document?.hidden &&
globalThis.document?.visibilityState !== "hidden" &&
state.connection?.phase === "ready";
inFlight = true;
refreshPollQueued = false;
try {
// v0.1.37 이하 데몬은 latest를 모르는 필드로 거부한다. chat_tail이 없는 데몬이 그렇게 거부하면 처음부터 이어 읽는다(빈 화면으로 남기지 않는다).
if (entry.noTail && state.snapshot?.capabilities?.chat_tail === true)
entry.noTail = false;
let start = entry.offset, pg = pushGen;
let latest = !entry.initialized || refreshLatest,
res = await ctx.rpc({
action: "chat_poll",
session: sessionId,
offset: latest ? 0 : start,
...(latest && !entry.noTail ? { latest: true } : {}),
});
if (!current() || earlierPending || (entry.live && !resetHistory))
return;
if (!res)
throw new Error(t("Transcript changed. Return to latest and retry."));
if (!res.bound && entry.clearing) return;
let clearedNow = false;
if (
typeof res.cleared_at_ms === "number" &&
res.cleared_at_ms > (entry.clearedAtMs || 0)
) {
applyCrossClientClear(res.cleared_at_ms, res.agent);
epoch = earlierEpoch;
clearEpoch = entry.clearEpoch || 0;
start = 0;
clearedNow = true;
if (!res.bound && !(res.items || []).length) return;
if (res.page_start === 0) latest = true;
}
if (
!res.bound &&
typeof res.cleared_at_ms === "number" &&
entry.clearedAtMs === res.cleared_at_ms &&
!entry.items.length
) {
if (res.agent) entry.agent = res.agent;
entry.loaded = true;
entry.latestRecovery = false;
pollStatus.hidden = true;
renderItems();
updateStatus();
syncChatSubscription();
refreshStatus().catch(() => {});
return;
}
let changed =
entry.generation &&
res.generation &&
entry.generation !== res.generation;
const canRecover = !!(entry.items.length || entry.latestRecovery);
// Rebinding also opens at the tail. Keep the current paint until that window is ready.
if (
!latest &&
!entry.noTail &&
(res.reset || changed || (clearedNow && res.page_start !== 0) || (!res.bound && canRecover))
) {
requestLatest();
pg = pushGen;
res = await ctx.rpc({
action: "chat_poll",
session: sessionId,
offset: 0,
latest: true,
});
if (!current() || earlierPending || (entry.live && !resetHistory))
return;
if (!res)
throw new Error(
t("Transcript changed. Return to latest and retry."),
);
if (!res.bound && entry.clearing) return;
if (
typeof res.cleared_at_ms === "number" &&
res.cleared_at_ms > (entry.clearedAtMs || 0)
) {
applyCrossClientClear(res.cleared_at_ms, res.agent);
epoch = earlierEpoch;
clearEpoch = entry.clearEpoch || 0;
start = 0;
if (!res.bound && !(res.items || []).length) return;
}
latest = true;
changed = Boolean(
entry.generation && res.generation && entry.generation !== res.generation,
);
}
if (!res.bound && (entry.items.length || entry.latestRecovery)) {
requestLatest();
renderItems();
throw new Error(t("Transcript changed. Return to latest and retry."));
}
const rItems = res.items || [],
sameTail =
latest &&
(!resetHistory || !following) &&
!changed &&
!res.reset &&
entry.generation === res.generation &&
entry.items.length === rItems.length &&
rItems.every((item, index) => sameItem(entry.items[index], item));
applyPollPayload(res, {
start,
latest,
resetHistory,
changed,
sameTail,
fromPush: false,
pg,
});
} catch (error) {
if (!current()) return;
if (
!entry.noTail &&
state.snapshot &&
!state.cached &&
state.snapshot.capabilities?.chat_tail !== true &&
/invalid mobile authentication or frame/i.test(
String(error?.message || error),
)
) {
entry.noTail = true;
retryWithoutTail = true;
return;
}
if (refreshLatest && entry.items.length) requestLatest();
showPollError(error);
} finally {
inFlight = false;
if (earlierQueued) drainEarlier();
prefetchEarlier();
fillHistory();
if (retryWithoutTail) {
retryWithoutTail = false;
pollNow(initial);
} else if (refreshPollQueued) {
refreshPollQueued = false;
if (!disposed) pollNow();
} else if (pollQueued) {
pollQueued = false;
if (canReadEarlier() && !entry.loaded) pollNow();
}
}
}
function canReadEarlier() {
return (
active() &&
isVisible() &&
!state.cached &&
state.connection?.phase === "ready"
);
}
function earlierPage() {
const first = entry.items[0];
if (!first) return null;
const page = first._clipped
? entry.pages.find((page) => page.start === first._pageStart)
: entry.pages[
entry.pages.findIndex((page) => page.start === first._pageStart) - 1
];
const start = page?.start,
end = page?.next ?? first._pageStart;
return start === undefined && !end
? null
: {
first,
start,
end,
key: `${entry.generation}:${start}:${end}:${first.id}`,
};
}
function historyThreshold() {return capability("chat_tail") ? Math.max(600, feed.clientHeight * 1.5) : 120;}
function prefetchEarlier() {
if (!capability("chat_tail") || !canReadEarlier() || earlierPending) return null;
const page = earlierPage();
if (!page) {prefetchedEarlier = null; return null;}
if (autoBlocked === page.key) return null;
if (prefetchedEarlier?.key === page.key) return prefetchedEarlier;
if (prefetchedEarlier && !prefetchedEarlier.settled) return null;
const prepared = {key:page.key, promise:Promise.resolve().then(() => ctx.rpc({action:"chat_poll",session:sessionId,offset:page.start??0,end_offset:page.end,...page.start===undefined?{latest:true}:{}}, {priority:"low"}))};
prepared.promise.then(() => prepared.settled = true, () => prepared.settled = true);
prefetchedEarlier = prepared; return prepared;
}
function isUnscrollable() {
return capability("chat_tail") && feed.scrollHeight <= feed.clientHeight + 1;
}
function needsHistoryFill() {
if (!capability("chat_tail") || !(feed.clientHeight > 0)) return false;
if (feed.scrollHeight <= feed.clientHeight + 1) return true;
const padBottom =
parseFloat(globalThis.getComputedStyle?.(feed)?.paddingBottom) || 0;
const contentHeight = Math.max(0, (feed.scrollHeight || 0) - padBottom);
const minRoom = Math.max(1, Math.floor(feed.clientHeight * 0.5));
return contentHeight < feed.clientHeight + minRoom;
}
function fillHistory() {
if (!capability("chat_tail") || !canReadEarlier() || inFlight || earlierPending || !earlierPage() || autoBlocked) return;
const shouldFill = (following ? needsHistoryFill() : isUnscrollable()) && fillPages < 4;
if (shouldFill) {earlierQueued = true; drainEarlier();}
}
function drainEarlier() {
if (!earlierQueued || inFlight) return;
earlierQueued = false;
const filling = following && needsHistoryFill() && fillPages < 4;
if (canReadEarlier() && (!following || filling) && feed.scrollTop <= historyThreshold())
loadEarlier(true, filling).catch(() => {});
}
async function loadEarlier(automatic = false, filling = false) {
if (!canReadEarlier() || earlierPending || inFlight) return;
const page = earlierPage();
if (!page || (automatic && autoBlocked === page.key)) return;
const { first, end } = page;
const prepared = prefetchedEarlier?.key === page.key ? prefetchedEarlier : prefetchEarlier();
let { start } = page;
const epoch = ++earlierEpoch,
generation = entry.generation,
owner = ctx.transport,
linkEpoch = state.connection?.generation;
const current = () =>
canReadEarlier() &&
epoch === earlierEpoch &&
owner === ctx.transport &&
linkEpoch === state.connection?.generation;
earlierQueued = false;
earlierPending = true;
failedEarlier = false;
let loaded = false,
rendered = false;
try {
if (!filling) following = false;
if (filling || isUnscrollable()) fillPages++;
syncHistoryControls();
syncJumpButton();
const res = await (prepared?.key === page.key ? prepared.promise : ctx.rpc({
action: "chat_poll",
session: sessionId,
offset: start ?? 0,
end_offset: end,
...(start === undefined ? { latest: true } : {}),
}));
if (!current()) return;
const responseStart = res?.page_start ?? start;
if (
!res ||
!res.bound ||
res.next_offset !== end ||
res.reset ||
res.generation !== generation ||
entry.generation !== generation ||
!Number.isSafeInteger(responseStart) ||
responseStart < 0 ||
responseStart === end ||
(start !== undefined && responseStart !== start)
)
throw new Error(t("Transcript changed. Return to latest and retry."));
// Capture the viewport after any scrolling during the RPC, before changing chrome/items.
if (!filling) following = false;
const anchor = readerAnchor();
start = responseStart;
rememberPage(start, res.next_offset);
const items = normalizeItems(res, start),
index = items.findIndex((item) => item.id === first.id);
const prefix = index >= 0 ? items.slice(0, index) : items;
const previous = entry.items,
live = entry.live;
const stillFilling = filling && following;
if (!stillFilling && !live)
entry.live = { items: previous.slice(), offset: entry.offset };
const seen = new Set(previous.map((item) => item.id));
entry.items = [
...prefix.filter((item) => {
if (seen.has(item.id)) return false;
seen.add(item.id);
return true;
}),
...previous,
];
trimItems(stillFilling);
const anchorGroup = [...toolRuns.values()].find(
(group) => group.details === anchor?.node,
),
anchorKey = anchor?.node.dataset.chatId;
// If the reader moved past the retained window, defer the prepend rather than evict their card.
if (
anchorKey
? !entry.items.some(
(item, index) => itemKey(item, index) === anchorKey,
)
: anchorGroup &&
!entry.items.some((item, index) =>
anchorGroup.memberKeys?.has(itemKey(item, index)),
)
) {
entry.items = previous;
entry.live = live;
trimItems(false);
return;
}
if (first._clipped && entry.items[0] !== first) delete first._clipped;
loaded = entry.items[0] !== first;
if (filling && !loaded) fillPages = 4;
failures = 0;
pollStatus.hidden = true;
autoBlocked = null;
earlierPending = false;
renderItems(undefined, { anchor });
rendered = true;
} catch (error) {
if (current()) {
autoBlocked = page.key;
if (!filling) {failedEarlier = true; showPollError(error);}
}
} finally {
earlierPending = false;
if (epoch === earlierEpoch && (loaded || !filling)) prefetchedEarlier = null;
if (active()) {
if (!rendered) {
syncHistoryControls();
syncJumpButton();
}
if (epoch === earlierEpoch && loaded) {
prefetchEarlier();
fillHistory();
if (earlierQueued && !earlierPending) drainEarlier();
}
if (epoch !== earlierEpoch && canReadEarlier() && !entry.live)
pollNow();
}
}
}
function isVisible() {
return (
visible &&
!globalThis.document?.hidden &&
globalThis.document?.visibilityState !== "hidden"
);
}
function schedule() {
clearTimeout(pollTimer);
pollTimer = null;
if (!disposed && isVisible())
pollTimer = setTimeout(async () => {
await pollNow();
schedule();
}, pollDelay());
}
function visibilityChanged() {
if (!isVisible()) {
resetUserTouching();
flushEntryToLocalDb();
earlierEpoch++;
prefetchedEarlier = null;
earlierQueued = false;
clearStatusRetry();
clearBotStateTimer();
}
syncChatSubscription();
schedule();
syncTailRunSummary();
if (isVisible()) {
if (Date.now() - lastSuccess > 3000) refreshLatest = true;
sizeInput(true);
pinLatest();
if (inFlight) refreshPollQueued = true;
pollNow();
prefetchEarlier(); refreshStatus();
if (shouldPollBotChatState()) refreshBotChatState().catch(() => {});
}
}
globalThis.document?.addEventListener?.(
"visibilitychange",
visibilityChanged,
);
entry.notifyComposer = updateComposer;
entry.pollNow = pollNow;
active();
renderItems();
updateStatus();
updateComposer();
let initialPollStarted = false;
const startInitialPoll = () => {
if (initialPollStarted || disposed) return;
initialPollStarted = true;
pollNow(true);
refreshStatus();
if (shouldPollBotChatState()) refreshBotChatState(true).catch(() => {});
schedule();
};
if (dbScope && chatCacheEnabled() && !entry.loaded && !entry.items.length) {
const readClearEpoch = entry.clearEpoch || 0;
const canHydrate = () =>
!disposed &&
active() &&
chatCacheEnabled() &&
(entry.clearEpoch || 0) === readClearEpoch &&
!entry.loaded &&
!entry.items.length;
const fallbackLocalDb = () => {
if (!canHydrate() || !M.localDb) return;
M.localDb.ready(dbScope.hostId, dbScope.scope).then(() => {
if (!canHydrate()) return;
const lateHit = M.localDb.get(dbScope.hostId, dbScope.scope, "chat", String(sessionId));
if (hydrateEntryFromLocalDb(lateHit)) {
lastSuccess = entry.lastSuccess || 0;
if (entry.truncated) refreshLatest = true;
renderItems();
updateStatus();
}
}).catch(() => {});
};
if (typeof M.chatStorage?.read === "function") {
let settled = false;
const hydrateTimer = scheduleShortTimer(() => {
if (!settled) { settled = true; startInitialPoll(); }
}, 120);
Promise.resolve()
.then(() => M.chatStorage.read(dbScope.scope, sessionId))
.then((hit) => {
if (!canHydrate()) return;
if (hit && hydrateEntryFromLocalDb(hit, true)) {
lastSuccess = entry.lastSuccess || 0;
renderItems();
updateStatus();
return;
}
fallbackLocalDb();
})
.catch(() => { fallbackLocalDb(); })
.finally(() => {
clearShortTimer(hydrateTimer);
if (!settled) { settled = true; startInitialPoll(); }
});
} else {
fallbackLocalDb();
startInitialPoll();
}
} else {
startInitialPoll();
}
return {
insertText,
openSearch,
closeSearch,
toggleSearch,
pollNow,
refreshStatus,
refreshBotChatState,
clearContext: clearBotContext,
switchToTerm,
setQuestion,
openQuestion,
setReplyTarget,
setReadOnly(next) {
const flag = Boolean(next);
if (flag === readOnly) return;
readOnly = flag;
if (readOnly && replyTarget) setReplyTarget(null);
updateComposer();
},
setBotItems: refreshBotCards,
echoAnswer,
setVisible(next) {
const changed = visible !== !!next;
visible = !!next;
if (!visible) {
resetUserTouching();
clearRootComposerVars();
}
if (changed) visibilityChanged();
},
update() {
active();
if (!canReadEarlier()) {
earlierEpoch++;
earlierQueued = false;
pollQueued = false;
} else if (inFlight && !entry.loaded && !entry.live) {
pollQueued = true;
}
if (picker && picker.scope !== scope()) closeSuggestions();
updateComposer();
syncStreamingPreview();
syncStructuredPrompt();
syncChatSubscription();
pollNow(); refreshStatus();
if (shouldPollBotChatState()) refreshBotChatState().catch(() => {});
},
unmount() {
if (disposed) return;
clearRootComposerVars();
voiceCtl?.cleanup?.();
syncDraft();
M.flushDrafts?.();
flushEntryToLocalDb();
for (const id of shortTimers) clearTimeout(id);
shortTimers.clear();
observedTail.clear();
earlierEpoch++;
earlierQueued = false;
pollQueued = false;
closeSuggestions();
discovery.clear();
discovering.clear();
disposed = true;
unsubOutbox?.();
pushHandlers.delete(handlePush);
if (subscribed) {
subscribed = false;
subscribedOffset = null;
subscribedConn = null;
const unsubTransport = owningTransport?.ready ? owningTransport : null;
if (unsubTransport) {
try {
Promise.resolve(
unsubTransport.rpc({ action: "chat_unsubscribe", session: sessionId }),
).catch(() => {});
} catch {}
} else if (!state.cached && state.connection?.phase === "ready") {
try {
Promise.resolve(
ctx.rpc({ action: "chat_unsubscribe", session: sessionId }),
).catch(() => {});
} catch {}
}
}
if (panelOpen(replyPanel)) ctx.closeSheet?.();
entry.mounts = Math.max(0, (entry.mounts || 1) - 1);
resetUserTouching();
globalThis.document?.removeEventListener?.(
"visibilitychange",
visibilityChanged,
);
globalThis.window?.removeEventListener?.("blur", onWindowBlur);
globalThis.document?.removeEventListener?.("keydown", onDocKeyDown);
closeActionsSheet();
unsubscribeKeyboard?.();
resize?.disconnect();
pruneCache(state);
clearCopiedCode();
clearTimeout(pollTimer);
clearTimeout(appliedTimer);
clearTimeout(stopCooldownTimer);
clearRunElapsedTimer();
clearStatusRetry();
clearBotStateTimer();
clearDelegationTimer();
clearStreamingThrottle();
clearProgrammaticScroll();
pollTimer = null;
stopCooldownTimer = null;
if (entry.notifyComposer === updateComposer)
entry.notifyComposer = null;
if (entry.pollNow === pollNow)
entry.pollNow = null;
},
};
}
M.chat = {
mount: mountChat,
pruneCache,
forgetSession,
isEntryPinned,
shortModel,
sortEfforts,
fenceLang,
parseRichBlocks,
highlightCode,
renderRichText,
streamSplitIndex,
userMessageFolds,
onPush(payload) {
for (const fn of [...pushHandlers]) fn(payload);
},
};
M.screens.chat = (root, ctx) => {
const session = ctx.state.sessions.get(ctx.route.sessionId);
if (!session) {
root.append(
ctx.el("p", (ctx.t || ((s) => s))("Session not found"), "empty"),
);
return {};
}
const handle = mountChat(root, {
ctx,
sessionId: session.id,
onSwitchTerm: () =>
ctx.go(
ctx.groupRoute
? ctx.groupRoute(
ctx.state?.groups?.get(session.groupKey),
session.id,
)
: `/host/local/group/${encodeURIComponent(session.groupKey || "default")}/s/${session.id}`,
),
});
return { update: () => handle.update(), cleanup: () => handle.unmount() };
};
})();
