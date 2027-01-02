// Exhaustive syntax and integrity gate for embedded mobile PWA JS assets and Pages launcher ESM scripts.
'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const vm = require('node:vm');
const zlib = require('node:zlib');
const { spawnSync } = require('node:child_process');

const repoRoot = path.resolve(__dirname, '../../..');
const mobileDir = path.join(repoRoot, 'crates/krilld/src/mobile');
const assetsDir = path.join(mobileDir, 'assets');
const pwaRs = fs.readFileSync(path.join(mobileDir, 'pwa.rs'), 'utf8');

function walkJs(dir) {
  const out = [];
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) out.push(...walkJs(full));
    else if (entry.name.endsWith('.js')) {
      out.push(path.relative(assetsDir, full).split(path.sep).join('/'));
    }
  }
  return out.sort();
}

function checkEsmSource(source, label) {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'krill-mobile-esm-'));
  try {
    const mjs = path.join(tmpDir, 'check.mjs');
    fs.writeFileSync(mjs, source, 'utf8');
    const res = spawnSync(process.execPath, ['--check', mjs], { encoding: 'utf8' });
    return {
      ok: res.status === 0,
      output: (res.stderr || res.stdout || '').replaceAll(mjs, label),
    };
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
}

test('all embedded mobile JS assets pass classic V8 parse, node --check, and .gz parity', () => {
  const embedded = [
    ...new Set(
      [...pwaRs.matchAll(/include_bytes!\("assets\/([^"]+)"\)/g)]
        .map((m) => m[1])
        .filter((name) => !name.endsWith('.gz')),
    ),
  ].sort();

  const html = fs.readFileSync(path.join(assetsDir, 'index.html'), 'utf8');
  const metaMatch = /<meta\s+name="krill-update"\s+content="1 ([^"]+)">/.exec(html);
  assert(metaMatch, 'index.html missing <meta name="krill-update">');
  const inventory = metaMatch[1].split(' ').sort();
  assert.deepEqual(inventory, embedded, 'index.html krill-update inventory must match pwa.rs');

  const jsFiles = walkJs(assetsDir);
  assert(jsFiles.length >= 15, `expected >= 15 mobile JS assets, found ${jsFiles.length}`);
  assert.deepEqual(
    jsFiles,
    embedded.filter((name) => name.endsWith('.js')),
    'all .js files under mobile/assets must be embedded in pwa.rs',
  );

  for (const rel of jsFiles) {
    const fullPath = path.join(assetsDir, rel);
    const plain = fs.readFileSync(fullPath);
    const gzPath = `${fullPath}.gz`;
    assert(fs.existsSync(gzPath), `missing gzipped asset ${rel}.gz`);
    assert(
      zlib.gunzipSync(fs.readFileSync(gzPath)).equals(plain),
      `stale gzipped asset ${rel}.gz does not match ${rel}`,
    );

    // Classic browser script grammar: rejects SyntaxError, top-level import/export, and top-level return.
    new vm.Script(plain.toString('utf8'), { filename: `assets/${rel}` });

    // Real Node CLI syntax check as well.
    const check = spawnSync(process.execPath, ['--check', fullPath], { encoding: 'utf8' });
    assert.equal(check.status, 0, `node --check failed for assets/${rel}:\n${check.stderr}`);
  }

  for (const match of html.matchAll(/<script\b([^>]*)>/gi)) {
    const attrs = match[1];
    assert(!/\btype\s*=\s*["']?module["']?/i.test(attrs), `unexpected module script in index.html: ${match[0]}`);
    const src = /\bsrc\s*=\s*["']([^"']+)["']/i.exec(attrs)?.[1];
    if (src) assert(embedded.includes(src), `index.html references non-embedded script ${src}`);
  }

  const manifest = JSON.parse(fs.readFileSync(path.join(assetsDir, 'manifest.json'), 'utf8'));
  assert.equal(typeof manifest.start_url, 'string');
  assert.equal(typeof manifest.scope, 'string');

  const sw = fs.readFileSync(path.join(assetsDir, 'sw.js'), 'utf8');
  assert(sw.includes("krill-direct-shell-v7"), 'sw.js must bump shell cache to v7 for Web Push');
  assert(sw.includes("addEventListener('push'"), 'sw.js missing push listener');
  assert(sw.includes("addEventListener('notificationclick'"), 'sw.js missing notificationclick listener');
  const shellMatch = /const\s+SHELL\s*=\s*\[([^\]]+)\]/.exec(sw);
  assert(shellMatch, 'sw.js missing SHELL array');
  for (const raw of shellMatch[1].split(',')) {
    const entry = raw.trim().replace(/^['"]|['"]$/g, '');
    if (entry === '/') continue;
    assert(embedded.includes(entry.replace(/^\//, '')), `sw.js SHELL entry ${entry} missing from pwa.rs`);
  }

  const GZIP_BUDGET_BYTES = 502 * 1024;
  assert(
    pwaRs.includes('<= 502 * 1024'),
    'pwa.rs gzip budget constant must stay in sync with mobile_assets.cjs (502 * 1024)',
  );
  let totalGzBytes = 0;
  for (const rel of embedded) {
    const fullPath = path.join(assetsDir, rel);
    const plain = fs.readFileSync(fullPath);
    const gzPath = `${fullPath}.gz`;
    assert(fs.existsSync(gzPath), `missing gzipped asset ${rel}.gz`);
    const gz = fs.readFileSync(gzPath);
    assert(
      zlib.gunzipSync(gz).equals(plain),
      `stale gzipped asset ${rel}.gz does not match ${rel}`,
    );
    totalGzBytes += gz.length;
  }
  assert(
    totalGzBytes <= GZIP_BUDGET_BYTES,
    `embedded mobile gzip total ${totalGzBytes} exceeds budget ${GZIP_BUDGET_BYTES}`,
  );
});

test('ESM parser catches duplicate LATEST_UI declaration from broken launcher.js inlining', () => {
  const hash = '0123456789abcdef';
  const good = [
    `const LATEST_UI = "${hash}";`,
    `const KNOWN_HOST_UI = ["${hash}"];`,
    `export const CURRENT = "${hash}";`,
    `export const pick = (h) => (KNOWN_HOST_UI.includes(h) ? LATEST_UI : CURRENT);`,
  ].join('\n');
  const goodRes = checkEsmSource(good, 'launcher.js');
  assert.equal(goodRes.ok, true, goodRes.output);

  // Exact regression from v0.4.15 krill-mobile.pages.dev/launcher.js outage.
  const broken = [
    `const LATEST_UI = "${hash}";`,
    `const KNOWN_HOST_UI = ["${hash}"];`,
    `import { LATEST_UI, KNOWN_HOST_UI } from './ui-release-manifest.js';`,
    `export const CURRENT = "${hash}";`,
  ].join('\n');
  const brokenRes = checkEsmSource(broken, 'launcher.js');
  assert.equal(brokenRes.ok, false, 'duplicate LATEST_UI import must fail ES module parsing');
  assert.match(brokenRes.output, /SyntaxError: Identifier 'LATEST_UI' has already been declared/);
});

test('local cloud/mobile/dist launcher and root scripts parse cleanly when present', () => {
  const distDir = path.join(repoRoot, 'cloud/mobile/dist');
  if (!fs.existsSync(distDir)) return;
  for (const name of ['launcher.js', 'ui-release.js', 'ui-release-manifest.js']) {
    const file = path.join(distDir, name);
    if (!fs.existsSync(file)) continue;
    const res = checkEsmSource(fs.readFileSync(file, 'utf8'), `cloud/mobile/dist/${name}`);
    assert.equal(res.ok, true, `cloud/mobile/dist/${name} failed ES module parse:\n${res.output}`);
  }
  const swFile = path.join(distDir, 'sw.js');
  if (fs.existsSync(swFile)) {
    new vm.Script(fs.readFileSync(swFile, 'utf8'), { filename: 'cloud/mobile/dist/sw.js' });
  }
});

test('direct sw.js omits AbortSignal.timeout on cold cache miss and attaches it on warm cache hit', async () => {
  const swSrc = fs.readFileSync(path.join(assetsDir, 'sw.js'), 'utf8');
  const listeners = {};
  const fetchCalls = [];
  let cachedHit = null;
  const ctx = {
    self: null,
    location: new URL('http://127.0.0.1:9898/'),
    URL,
    Response,
    AbortSignal: { timeout: (ms) => ({ aborted: false, _timeoutMs: ms }) },
    caches: {
      open: async () => ({
        addAll: async () => {},
        match: async () => cachedHit,
        put: async () => {},
      }),
      keys: async () => [],
      delete: async () => true,
    },
    fetch: async (req, opts) => {
      fetchCalls.push({ url: typeof req === 'string' ? req : req.url, opts });
      return new Response('ok', { status: 200 });
    },
    addEventListener(type, fn) { listeners[type] = fn; },
    skipWaiting: async () => {},
    clients: { claim: async () => {} },
  };
  ctx.self = ctx;
  vm.runInNewContext(swSrc, ctx, { filename: 'sw.js' });
  const dispatch = async (url) => {
    let responsePromise = null;
    const waitPromises = [];
    listeners.fetch({
      request: { method: 'GET', url, mode: 'cors' },
      respondWith(p) { responsePromise = p; },
      waitUntil(p) { waitPromises.push(p); },
    });
    const res = await responsePromise;
    await Promise.all(waitPromises);
    return res;
  };
  cachedHit = null;
  await dispatch('http://127.0.0.1:9898/app.js');
  assert.equal(fetchCalls.length, 1);
  assert.equal(fetchCalls[0].opts?.signal, undefined, 'cold load must not attach AbortSignal.timeout');
  cachedHit = new Response('cached', { status: 200 });
  await dispatch('http://127.0.0.1:9898/app.js');
  assert.equal(fetchCalls.length, 2);
  assert.equal(fetchCalls[1].opts?.signal?._timeoutMs, 3500, 'warm SWR revalidation attaches 3.5s timeout');
});

test('bot chat layout fits a 390px phone, keeps thumb targets and clears the home bar and keyboard', () => {
  const css = fs.readFileSync(path.join(assetsDir, 'app.css'), 'utf8');
  const rule = (selector) => {
    const at = css.indexOf(`\n${selector}{`);
    assert(at >= 0, `missing rule ${selector}`);
    return css.slice(at, css.indexOf('}', at));
  };
  // Four equal tabs share the width, each at least 44px tall.
  assert.match(rule('#mobile-app .bot-nav-btn'), /flex:1 1 0;min-width:0;min-height:(?:4[4-9]|[5-9]\d)px/);
  assert.match(rule('.bot-nav'), /env\(safe-area-inset-bottom\)/);
  assert.match(rule('.bot-nav'), /border-radius:var\(--radius-pill\).*backdrop-filter:blur/);
  assert.match(rule('html.ios-home-indicator .bot-nav'), /max\(28px,env\(safe-area-inset-bottom\)\)/);
  assert.match(rule('html.keyboard-open .bot-nav'), /display:none/);
  // Variant E: bot-strip is completely removed; header meta button opens Work tab with zero extra height.
  assert(!css.includes('.bot-strip{'), 'bot-strip rule must be removed (Variant E)');
  assert.match(rule('#mobile-app .bot-header-meta-btn'), /min-height:0;height:auto/);
  // Replies are cards, 16 to 20px round, on a page of another color.
  const reply = rule('.bot-workspace .chat-assistant>.chat-md,.bot-workspace .chat-streaming-body');
  assert.match(reply, /border-radius:(?:1[6-9]|20)px;background:var\(--composer-surface\)/);
  assert.match(rule('.bot-workspace'), /--chat-canvas:var\(--grouped-page\)/);
  // Nothing in the block pins a width that could push a phone sideways, and long text wraps or ends in dots.
  const block = css.slice(css.indexOf('/* Bot chat: replies are cards'));
  for (const [, px] of block.matchAll(/[;{](?:min-)?width:(\d+)px/g)) assert(Number(px) <= 44, `fixed width ${px}px`);
  assert.match(rule('.bot-card-copy>*'), /overflow:hidden;text-overflow:ellipsis/);
  assert.match(rule('.chat-ask dd'), /overflow-wrap:anywhere/);
  assert.match(rule('.chat-answer'), /overflow-wrap:anywhere/);
  // iOS zooms into fields under 16px.
  assert.match(css, /\.bot-decision-open-form input\{[^}]*font-size:calc\(16px/);
  assert.doesNotMatch(block, /[^}]*input[^{]*\{[^}]*font-size/);
  // Switch track renders at explicit block box so inline <button> wrappers never collapse it to 0px.
  assert.match(rule('.ios-switch-track'), /display:block/);
  assert.match(rule('.bot-switch'), /display:inline-flex.*min-width:48px;min-height:var\(--touch-target\)/);
  // Variant E work/settings row hygiene.
  assert.match(rule('.bot-crow-dot.is-item-waiting'), /background:var\(--muted-foreground\)/);
  assert.match(rule('#mobile-app .bot-item-add'), /width:var\(--touch-target\);height:var\(--touch-target\)/);
  assert(!css.includes('.bot-item-filters'), 'dead .bot-item-filters selector must stay removed');
  assert.doesNotMatch(rule('.bot-crow-tl-node'), /--border-strong/);
  assert.doesNotMatch(rule('.bot-crow-tl-stem'), /--border-strong/);
  // Every CSS var(--...) without fallback must be defined in app.css (legacy --text in .bot-folder-toggle is tracked separately).
  const definedVars = new Set([...css.matchAll(/(--[a-zA-Z0-9_-]+)\s*:/g)].map((m) => m[1]));
  const legacyUndef = new Set(['--text']);
  const missingVars = [...new Set(
    [...css.matchAll(/var\(\s*(--[a-zA-Z0-9_-]+)\s*(,)?/g)]
      .filter((m) => !m[2] && !definedVars.has(m[1]) && !legacyUndef.has(m[1]))
      .map((m) => m[1]),
  )];
  assert.deepEqual(missingVars, [], `undefined CSS custom properties without fallback: ${missingVars.join(', ')}`);
  // Scroll-teleport guards: group chat feed must disable browser scroll-anchoring to avoid double jumps,
  // and large chat cards must not use content-visibility:auto inside overflow-anchor:none feeds.
  assert.match(rule('.bot-group-messages'), /overflow-anchor:none/);
  assert.doesNotMatch(
    css,
    /\.chat-feed\.is-large-feed[^{]*\{[^}]*content-visibility:\s*auto/,
    'chat cards inside overflow-anchor:none feeds must not use content-visibility:auto',
  );
});
