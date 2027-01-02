// Chat failure-path regressions. No daemon, user session, network or browser required.
"use strict";
const assert = require("node:assert/strict"),
  fs = require("node:fs"),
  path = require("node:path"),
  vm = require("node:vm");
class Element extends EventTarget {
  constructor(tag, text, cls) {
    super();
    this.tag = tag;
    this._text = text;
    this.className = cls;
    this.children = [];
    this.dataset = {};
    this.attrs = {};
    this.style = {};
    this.scrollTop = 0;
    this.clientHeight = 100;
    this.value = "";
  }
  get textContent() {
    if (this.children.length)
      return (
        (this._text || "") +
        this.children.map((c) => c.textContent ?? "").join("")
      );
    return this._text;
  }
  set textContent(v) {
    for (const n of this.children) n.parentElement = null;
    this.children = [];
    this._text = v;
  }
  append(...nodes) {
    for (const n of nodes) {
      n.remove();
      n.parentElement = this;
      this.children.push(n);
    }
  }
  insertBefore(node, next) {
    node.remove();
    const i = this.children.indexOf(next);
    node.parentElement = this;
    if (i < 0) this.children.push(node);
    else this.children.splice(i, 0, node);
  }
  replaceChildren(...nodes) {
    for (const n of this.children) n.parentElement = null;
    this.children = [];
    this._text = undefined;
    this.append(...nodes);
  }
  remove() {
    if (this.parentElement) {
      this.parentElement.children = this.parentElement.children.filter(
        (n) => n !== this,
      );
      this.parentElement = null;
    }
  }
  setAttribute(k, v) {
    this.attrs[k] = v;
  }
  descendants() {
    return this.children.flatMap((n) => [n, ...n.descendants()]);
  }
  contains(node) {
    return node === this || this.children.some((n) => n.contains(node));
  }
  get scrollHeight() {
    return this.children.length * 100;
  }
  get offsetTop() {
    return this.parentElement
      ? this.parentElement.children.indexOf(this) * 100
      : 0;
  }
  click() {
    this.action?.();
  }
}
const deferred = () => {
  let resolve, reject;
  const promise = new Promise((a, b) => {
    resolve = a;
    reject = b;
  });
  return { promise, resolve, reject };
};
const flush = async () => {
  for (let i = 0; i < 30; i++) await Promise.resolve();
};
function fixture(options = {}) {
  const buttons = [],
    calls = [],
    sheets = [],
    errors = [],
    tasks = [],
    timers = new Map();
  let id = 0,
    term = 0;
  const copied = [];
  const doc = Object.assign(new EventTarget(), {
    hidden: false,
    visibilityState: "visible",
    createElementNS: (_, tag) => new Element(tag),
    body: new Element("body"),
    execCommand: () => true,
  });
  const sandbox = {
    Event,
    document: doc,
    isSecureContext: true,
    navigator: {
      clipboard: {
        writeText: async (text) => {
          copied.push(text);
        },
      },
    },
    Date: options.Date || Date,
    setTimeout: (fn, ms) => {
      fn.ms = ms;
      timers.set(++id, fn);
      return id;
    },
    clearTimeout: (id) => timers.delete(id),
    KrillMobile: {},
    MkKeyboard: options.MkKeyboard,
    ResizeObserver: options.ResizeObserver,
    getComputedStyle: options.getComputedStyle,
    ...(options.window ? { window: options.window } : {}),
  };
  vm.createContext(sandbox);
  const load = (file) =>
    vm.runInContext(
      fs.readFileSync(
        path.join(__dirname, `../src/mobile/assets/screens/${file}.js`),
        "utf8",
      ),
      sandbox,
    );
  // The page always loads home.js first. Only its shared diff renderer and ages matter here.
  load("home");
  const { renderDiffLines, formatAge } = sandbox.KrillMobile;
  sandbox.KrillMobile = { renderDiffLines, formatAge };
  load("chat");
  // Bot chats borrow their cards from the bot screen.
  load("bots");
  if (options.lang) {
    vm.runInContext(
      fs.readFileSync(
        path.join(__dirname, "../src/mobile/assets/i18n.js"),
        "utf8",
      ),
      sandbox,
    );
    sandbox.KrillMobile.i18n.configure(options.lang);
  }
  const state = {
    sessions: new Map([[7, options.session || { id: 7, state: "Waiting", cwd: "/work" }]]),
    connection: { phase: options.phase || "ready" },
    drafts: new Map(),
    ...(options.chatCache ? { chatCache: options.chatCache } : {}),
    snapshot: { capabilities: options.capabilities || {} },
  };
  const root = new Element("root"),
    el = (...args) => new Element(...args);
  let handler =
    options.handler ||
    (async (request) =>
      request.action === "chat_poll"
        ? {
            generation: "g1",
            agent: "claude",
            bound: true,
            items: [],
            next_offset: request.offset,
          }
        : { sent: true });
  let prepare = async () => ({ mime: "image/jpeg", data: "encoded" });
  const ctx = {
    el,
    state,
    ...(options.lang ? { t: sandbox.KrillMobile.i18n.t } : {}),
    ...(options.icon || options.botSession ? { icon: options.icon || (() => el("svg")) } : {}),
    button(label, action, cls) {
      const b = el("button", label, cls);
      b.action = action;
      buttons.push(b);
      return b;
    },
    rpc: async (request) => {
      calls.push(request);
      return handler(request);
    },
    photo: (...args) => prepare(...args),
    ...(options.attachFile ? { attachFile: (...args) => options.attachFile(...args) } : {}),
    error(e) {
      errors.push(e?.message || String(e));
    },
    act(fn) {
      const p = Promise.resolve()
        .then(fn)
        .catch((e) => errors.push(e));
      tasks.push(p);
      return p;
    },
    refresh: async () => {},
    sheet(title, _, __, render, opts) {
      const body = el("body");
      render(body);
      sheets.push({ title, body, opts });
    },
  };
  if (options.voice) sandbox.KrillMobile.voice = options.voice;
  if (options.botsUi) sandbox.KrillMobile.botsUi = options.botsUi;
  if (options.localDb) sandbox.KrillMobile.localDb = options.localDb;
  if (options.chatStorage) sandbox.KrillMobile.chatStorage = options.chatStorage;
  if (options.outbox) sandbox.KrillMobile.outbox = options.outbox;
  if (options.extraCtx) Object.assign(ctx, options.extraCtx);
  if (options.orchestration) state.snapshot.orchestration = options.orchestration;
  let view = sandbox.KrillMobile.chat.mount(root, {
    ctx,
    sessionId: 7,
    botId: options.botId,
    agentIcon: options.agentIcon,
    isHomeSession: options.isHomeSession,
    parallelTurnsEnabled: options.parallelTurnsEnabled,
    getBotItems: options.getBotItems,
    getBot: options.getBot,
    getBots: options.getBots,
    askCards: options.askCards,
    onOpenBotItem: options.onOpenBotItem,
    onRerouteBotItem: options.onRerouteBotItem,
    belowComposer: options.belowComposer,
    onBotItemUpdated: options.onBotItemUpdated,
    visible: options.visible,
    botSession: options.botSession,
    isSessionExited: options.isSessionExited,
    getBotModel: options.getBotModel,
    loadBotModels: options.loadBotModels,
    onPickBotModel: options.onPickBotModel,
    onRestartBotSession: options.onRestartBotSession,
    onSessionSwitch: options.onSessionSwitch,
    onSendExited: options.onSendExited,
    handlesTakeover: options.handlesTakeover,
    getBotSession: options.getBotSession,
    getBotAgents: options.getBotAgents,
    onBotAgentSwitched: options.onBotAgentSwitched,
    onBotChatState: options.onBotChatState,
    getQuestion: options.getQuestion,
    onAnswerQuestion: options.onAnswerQuestion,
    onSwitchTerm: () => term++,
  });
  const find = (cls) => root.descendants().find((n) => n.className === cls),
    button = (label) =>
      root
        .descendants()
        .find((n) => n.tag === "button" && n.textContent === label);
  return {
    setQuestion: (...args) => view.setQuestion(...args),
    setBotItems: (...args) => view.setBotItems?.(...args),
    echoAnswer: (...args) => view.echoAnswer(...args),
    setReplyTarget: (...args) => view.setReplyTarget?.(...args),
    setReadOnly: (...args) => view.setReadOnly?.(...args),
    openQuestion: () => view.openQuestion(),
    insertText: (text) => view.insertText(text),
    clearContext: () => view.clearContext?.(),
    openSearch: () => view.openSearch?.(),
    closeSearch: () => view.closeSearch?.(),
    switchToTerm: () => view.switchToTerm?.(),
    refreshBotChatState: (force) => view.refreshBotChatState?.(force),
    root,
    state,
    ctx,
    calls,
    buttons,
    sheets,
    errors,
    tasks,
    find,
    button,
    timers,
    doc,
    copied,
    M: sandbox.KrillMobile,
    get term() {
      return term;
    },
    get entry() {
      return state.chatCache.get(7);
    },
    set handler(h) {
      handler = h;
    },
    set prepare(h) {
      prepare = h;
    },
    update() {
      view.update();
    },
    setVisible(v) {
      view.setVisible(v);
    },
    remount() {
      view.unmount();
      view = sandbox.KrillMobile.chat.mount(root, {
        ctx,
        sessionId: 7,
        onSwitchTerm: () => term++,
      });
    },
    dispose() {
      view.unmount();
    },
    input(text) {
      const input = find("chat-input");
      input.value = text;
      input.selectionStart = input.selectionEnd = text.length;
      input.dispatchEvent(new Event("input"));
    },
    submit() {
      find("chat-composer").dispatchEvent(
        new Event("submit", { cancelable: true }),
      );
    },
    async poll(data) {
      handler = async (req) =>
        req.action === "chat_poll" ? data : { sent: true };
      view.update();
      await flush();
    },
  };
}
function unitServer(f) {
  let total = 0;
  const page = (q) => {
    const start = q.offset,
      end = Math.min(total, start + 128, q.end_offset ?? Infinity);
    return {
      generation: "g1",
      items: Array.from({ length: end - start }, (_, i) => ({
        id: start + ":" + i,
        kind: "assistant",
        text: "Message " + (start + i),
      })),
      next_offset: end,
      bound: true,
    };
  };
  f.handler = async (q) => page(q);
  return {
    page,
    set total(n) {
      total = n;
    },
  };
}
async function historyRace() {
  const f = fixture();
  await flush();
  const server = unitServer(f);
  for (let n = 1; n <= 1050; n++) {
    server.total = n;
    f.update();
    await flush();
  }
  const earlier = deferred(),
    live = deferred();
  f.handler = (q) =>
    q.end_offset !== undefined ? earlier.promise : live.promise;
  triggerEarlier(f);
  await flush();
  f.update();
  await flush();
  earlier.resolve(server.page({ offset: 49, end_offset: 50 }));
  await flush();
  const before = Array.from(f.entry.items, (x) => x.id);
  assert.equal(f.entry.items[0].text, "Message 49");
  server.total = 1060;
  live.resolve(server.page({ offset: 1050 }));
  await flush();
  const after = Array.from(f.entry.items, (x) => x.id);
  console.log(
    "historyRace first/last:",
    f.entry.items[0].text,
    f.entry.items.at(-1).text,
  );
  f.dispose();
  assert.deepEqual(
    after,
    before,
    "a live poll queued during earlier-page load must not mutate the historical view",
  );
}
function scroll(feed, top) {
  feed.scrollTop = top;
  feed.dispatchEvent(new Event("scroll"));
}
function pullTop(feed) {
  const start = new Event("touchstart");
  start.touches = [{ clientX: 0, clientY: 10 }];
  const move = new Event("touchmove");
  move.touches = [{ clientX: 0, clientY: 40 }];
  const end = new Event("touchend");
  end.touches = [];
  feed.dispatchEvent(start);
  feed.dispatchEvent(move);
  feed.dispatchEvent(end);
}
function triggerEarlier(f) {
  const feed = f.find("chat-feed");
  if ((feed.scrollTop || 0) <= 2) pullTop(feed);
  else scroll(feed, 0);
}
const historyPage = (start, end) => ({
  generation: "g1",
  agent: "claude",
  bound: true,
  page_start: start,
  next_offset: end,
  items: Array.from({ length: end - start }, (_, i) => ({
    id: `message${start + i}`,
    kind: "assistant",
    text: `Message ${start + i}`,
  })),
});
const historyHandler = async (req) =>
  req.end_offset !== undefined
    ? historyPage(Math.max(0, req.end_offset - 10), req.end_offset)
    : req.latest
      ? historyPage(200, 230)
      : historyPage(req.offset, req.offset);
async function automaticHistory() {
  const f = fixture({ handler: historyHandler });
  await flush();
  const feed = f.find("chat-feed");
  assert.equal(f.calls.length, 1, "initial tail does not eagerly backfill");
  feed.dispatchEvent(new Event("scroll"));
  assert.equal(f.calls.length, 1, "bottom pin event does not backfill");
  Object.defineProperty(feed, "scrollHeight", {
    configurable: true,
    value: 300,
  });
  scroll(feed, 100);
  assert.equal(
    f.calls.length,
    1,
    "layout-induced scroll clamp does not backfill",
  );
  delete feed.scrollHeight;
  scroll(feed, 500);
  const pending = deferred();
  f.handler = (req) =>
    req.end_offset !== undefined ? pending.promise : historyHandler(req);
  scroll(feed, 119);
  scroll(feed, 80);
  scroll(feed, 30);
  scroll(feed, 0);
  await flush();
  assert.equal(
    f.calls.length,
    2,
    "burst of upward scroll events issues a single automatic request",
  );
  assert.equal(f.calls.at(-1).end_offset, 200);
  assert.equal(f.calls.at(-1).latest, true);
  assert.equal(f.button("Load earlier messages"), undefined);
  assert.equal(f.find("chat-actions chat-history").hidden, true);
  assert.equal(f.find("chat-jump-bottom").hidden, false);
  // The reader keeps moving while the page is in flight: preserve the partial card now visible.
  scroll(feed, 450);
  const anchor = feed.children[4],
    screenTop = anchor.offsetTop - feed.scrollTop;
  pending.resolve(historyPage(190, 200));
  await flush();
  assert.equal(
    anchor.offsetTop - feed.scrollTop,
    screenTop,
    "response preserves current partial-card anchor, not the request-time scroll position",
  );
  assert.equal(feed.scrollTop, 1450);
  assert.equal(feed.children[14], anchor);
  assert(f.entry.live);
  assert.equal(f.entry.live.items[0].id, "message200");
  feed.dispatchEvent(new Event("scroll"));
  await flush();
  assert.equal(
    f.calls.length,
    2,
    "prepend-generated scroll event does not request another page",
  );
  f.update();
  for (const [id, fn] of [...f.timers]) {
    f.timers.delete(id);
    await fn();
  }
  assert.equal(f.calls.length, 2, "reading history pauses live polling");
  f.handler = historyHandler;
  scroll(feed, 100);
  await flush();
  assert.equal(f.calls.length, 3, "a new upward scroll reads the next page");
  assert.equal(f.calls.at(-1).end_offset, 190);
  assert.equal(f.entry.items[0].id, "message180");
  assert.equal(
    new Set(f.entry.items.map((x) => x.id)).size,
    f.entry.items.length,
  );
  f.button("Back to latest").action();
  await flush();
  assert.equal(f.entry.items[0].id, "message200");
  assert.equal(feed.scrollTop, feed.scrollHeight);
  f.dispose();
  const live = deferred(),
    queued = fixture({ handler: historyHandler });
  await flush();
  const qfeed = queued.find("chat-feed");
  queued.handler = (req) =>
    req.end_offset !== undefined ? historyHandler(req) : live.promise;
  queued.update();
  await flush();
  scroll(qfeed, 110);
  scroll(qfeed, 20);
  assert.equal(
    queued.calls.length,
    2,
    "upward intent waits for an active live poll",
  );
  live.resolve(historyPage(230, 231));
  await flush();
  assert.equal(
    queued.calls.length,
    3,
    "live poll finally drains the queued upward intent",
  );
  assert.equal(queued.calls.at(-1).end_offset, 200);
  assert.equal(queued.entry.items[0].id, "message190");
  queued.dispose();
  const cancel = fixture({ handler: historyHandler });
  await flush();
  const cfeed = cancel.find("chat-feed"),
    late = deferred();
  cancel.handler = (req) =>
    req.end_offset !== undefined ? late.promise : historyHandler(req);
  scroll(cfeed, 100);
  await flush();
  assert.equal(
    cancel.find("chat-jump-bottom").hidden,
    false,
    "latest jump button is available during the first earlier request",
  );
  cancel.find("chat-jump-bottom").action();
  late.resolve(historyPage(190, 200));
  await flush();
  assert.equal(cancel.entry.live, undefined);
  assert.equal(cancel.entry.items[0].id, "message200");
  assert.equal(cfeed.scrollTop, cfeed.scrollHeight);
  assert.equal(
    cancel.calls.filter((c) => c.end_offset !== undefined).length,
    1,
  );
  assert.equal(
    cancel.calls.length,
    3,
    "latest polling resumes after the cancelled page settles",
  );
  cancel.dispose();
  const nested = fixture({ handler: historyHandler });
  await flush();
  scroll(nested.find("chat-feed"), 100);
  await flush();
  const older = deferred();
  nested.handler = (req) =>
    req.end_offset !== undefined ? older.promise : historyHandler(req);
  scroll(nested.find("chat-feed"), 90);
  await flush();
  nested.button("Back to latest").action();
  older.resolve(historyPage(180, 190));
  await flush();
  assert.equal(nested.entry.live, null);
  assert.equal(
    nested.entry.items[0].id,
    "message200",
    "late second historical page cannot undo latest restore",
  );
  nested.dispose();
  const capped = fixture({ handler: async () => historyPage(200, 1200) });
  await flush();
  const capFeed = capped.find("chat-feed"),
    capPending = deferred();
  capped.handler = () => capPending.promise;
  scroll(capFeed, 100);
  await flush();
  scroll(capFeed, 99850);
  const capAnchor = capFeed.children[998],
    capTop = capAnchor.offsetTop - capFeed.scrollTop;
  capPending.resolve(historyPage(190, 200));
  await flush();
  assert.equal(capped.entry.items.length, 1000);
  assert.equal(capFeed.children[998], capAnchor);
  assert.equal(
    capAnchor.offsetTop - capFeed.scrollTop,
    capTop,
    "a delayed prepend cannot evict the reader moved to the clipped tail",
  );
  assert.equal(
    capped.entry.items[0].id,
    "message200",
    "prepend is deferred when the current reader would fall outside the cap",
  );
  capped.dispose();
  console.log(
    "PASS automatic history: real scroll intent, no mount/layout/prepend backfill, burst single-flight, response-time anchor, live-poll queued intent, paused history and latest cancellation",
  );
}
async function automaticHistoryFailures() {
  const f = fixture({ handler: historyHandler });
  await flush();
  const feed = f.find("chat-feed");
  let attempts = 0;
  f.handler = async (req) => {
    if (req.end_offset !== undefined) {
      attempts++;
      throw Error("earlier unavailable");
    }
    return historyHandler(req);
  };
  scroll(feed, 110);
  await flush();
  assert.equal(attempts, 1);
  assert.equal(f.entry.live, undefined);
  assert.equal(f.button("Load earlier messages"), undefined);
  scroll(feed, 70);
  scroll(feed, 20);
  scroll(feed, 0);
  f.update();
  await flush();
  assert.equal(
    attempts,
    1,
    "same-boundary failure cannot storm as upward events continue",
  );
  scroll(feed, 400);
  scroll(feed, 100);
  await flush();
  assert.equal(
    attempts,
    2,
    "moving away and back explicitly rearms automatic retry",
  );
  f.handler = historyHandler;
  f.button("Retry").action();
  await flush();
  assert.equal(
    f.entry.items[0].id,
    "message190",
    "error Retry retries the historical page",
  );
  f.dispose();
  const manual = fixture({ handler: historyHandler });
  await flush();
  const mfeed = manual.find("chat-feed");
  manual.handler = async () => {
    throw Error("busy");
  };
  scroll(mfeed, 100);
  await flush();
  manual.handler = historyHandler;
  mfeed.scrollTop = 0;
  pullTop(mfeed);
  await flush();
  assert.equal(
    manual.entry.items[0].id,
    "message190",
    "pull-down at top can retry a blocked automatic boundary",
  );
  manual.dispose();
  // Reject the whole page without changing items/pages/live, including missing generation.
  for (const bad of [
    { next_offset: 199 },
    { generation: "g2" },
    { generation: undefined },
    { reset: true },
    { page_start: 200 },
    { page_start: -1 },
  ]) {
    const invalid = fixture({ handler: historyHandler });
    await flush();
    const before = invalid.entry.items.slice(),
      pages = JSON.stringify(invalid.entry.pages);
    invalid.handler = async () => ({ ...historyPage(190, 200), ...bad });
    scroll(invalid.find("chat-feed"), 100);
    await flush();
    assert.deepEqual(invalid.entry.items, before);
    assert.equal(JSON.stringify(invalid.entry.pages), pages);
    assert.equal(invalid.entry.live, undefined);
    assert.equal(invalid.button("Load earlier messages"), undefined);
    assert.equal(invalid.button("Retry").parentElement.hidden, false);
    invalid.dispose();
  }
  const duplicate = fixture({ handler: historyHandler });
  await flush();
  duplicate.handler = async () => ({
    ...historyPage(190, 200),
    items: [
      historyPage(190, 200).items[0],
      historyPage(190, 200).items[0],
      historyPage(200, 201).items[0],
    ],
  });
  scroll(duplicate.find("chat-feed"), 100);
  await flush();
  assert.equal(
    new Set(duplicate.entry.items.map((x) => x.id)).size,
    duplicate.entry.items.length,
    "duplicates inside an incoming page are dropped as well",
  );
  duplicate.dispose();
  console.log(
    "PASS automatic history failures: no retry storm, move-away/manual/error retry, exact end/generation/start/reset validation and duplicate ID defense",
  );
}
async function inactiveHistory() {
  const modes = {
    terminal: (f) => f.setVisible(false),
    document: (f) => {
      f.doc.hidden = true;
      f.doc.visibilityState = "hidden";
      f.doc.dispatchEvent(new Event("visibilitychange"));
    },
    cached: (f) => {
      f.state.cached = true;
      f.update();
    },
    offline: (f) => {
      f.state.connection.phase = "disconnected";
      f.update();
    },
    host: (f) => {
      f.state.chatCache = new Map();
      f.state.drafts = new Map();
    },
    disposed: (f) => f.dispose(),
    aborted: (f) => (f.ctx.signal = { aborted: true }),
  };
  for (const [name, deactivate] of Object.entries(modes)) {
    const f = fixture({ handler: historyHandler });
    await flush();
    const feed = f.find("chat-feed"),
      entry = f.entry;
    deactivate(f);
    scroll(feed, 100);
    feed.scrollTop = 0;
    pullTop(feed);
    await flush();
    assert.equal(f.calls.length, 1, `${name} does not request older pages`);
    assert.equal(entry.items[0].id, "message200");
    f.dispose();
    const stale = fixture({ handler: historyHandler });
    await flush();
    const pending = deferred(),
      sfeed = stale.find("chat-feed"),
      old = stale.entry;
    stale.handler = () => pending.promise;
    scroll(sfeed, 100);
    await flush();
    deactivate(stale);
    pending.resolve(historyPage(190, 200));
    await flush();
    assert.equal(
      old.items[0].id,
      "message200",
      `${name} drops late older results`,
    );
    assert.equal(old.live, undefined);
    assert.equal(stale.calls.length, 2, `${name} does not issue a follow-up`);
    stale.dispose();
    const live = fixture({ handler: historyHandler });
    await flush();
    const waiting = deferred(),
      previous = live.entry;
    live.handler = () => waiting.promise;
    live.update();
    await flush();
    deactivate(live);
    waiting.resolve(historyPage(230, 231));
    await flush();
    assert.equal(
      previous.items.length,
      30,
      `${name} drops a late live delta as well`,
    );
    assert.equal(previous.offset, 230);
    live.dispose();
  }
  // Even a hidden-then-visible transition before completion fences the earlier request.
  const revived = fixture({ handler: historyHandler });
  await flush();
  const pending = deferred();
  revived.handler = (req) =>
    req.end_offset !== undefined ? pending.promise : historyHandler(req);
  scroll(revived.find("chat-feed"), 100);
  await flush();
  revived.setVisible(false);
  revived.setVisible(true);
  pending.resolve(historyPage(190, 200));
  await flush();
  assert.equal(revived.entry.items[0].id, "message200");
  assert.equal(revived.entry.live, undefined);
  revived.dispose();
  // Queued scroll intent is discarded when the pane is hidden before the live poll settles.
  const queued = fixture({ handler: historyHandler });
  await flush();
  const live = deferred();
  queued.handler = () => live.promise;
  queued.update();
  await flush();
  scroll(queued.find("chat-feed"), 100);
  queued.setVisible(false);
  live.resolve(historyPage(230, 230));
  await flush();
  assert.equal(queued.calls.length, 2);
  assert.equal(queued.entry.live, undefined);
  queued.dispose();
  console.log(
    "PASS inactive history: terminal/document hidden, cached, offline, changed host, disposed/aborted do not request/apply earlier pages; hidden cycle and queued intent fenced",
  );
}
async function renderBudgets() {
  const f = fixture({ visible: false });
  await flush();
  const initial = f.calls.length;
  for (let n = 0; n < 10; n++) {
    f.update();
    for (const [id, fn] of [...f.timers]) {
      f.timers.delete(id);
      await fn();
    }
    await flush();
  }
  assert.equal(
    f.calls.length,
    initial,
    "hidden repeated update/timer polls are zero",
  );
  assert.equal(f.timers.size, 0);
  f.setVisible(true);
  await flush();
  assert.equal(
    f.calls.length,
    initial + 1,
    "visibility restore catches up once",
  );
  assert.equal(f.timers.size, 1);
  f.doc.hidden = true;
  f.doc.visibilityState = "hidden";
  f.doc.dispatchEvent(new Event("visibilitychange"));
  assert.equal(f.timers.size, 0);
  f.update();
  await flush();
  assert.equal(f.calls.length, initial + 1);
  f.doc.hidden = false;
  f.doc.visibilityState = "visible";
  f.doc.dispatchEvent(new Event("visibilitychange"));
  await flush();
  assert.equal(
    f.calls.length,
    initial + 2,
    "document foreground catches up once",
  );
  f.input("");
  assert(!f.state.drafts.has(7), "empty drafts do not pin session caches");
  f.dispose();
  const incremental = fixture();
  await flush();
  await incremental.poll({
    bound: true,
    generation: "g1",
    next_offset: 500,
    items: Array.from({ length: 500 }, (_, i) => ({
      id: "i" + i,
      kind: "assistant",
      text: "Message " + i,
    })),
  });
  const liveFeed = incremental.find("chat-feed");
  let reads = 0;
  const original = liveFeed.children;
  Object.defineProperty(liveFeed, "children", {
    configurable: true,
    get() {
      reads++;
      return original;
    },
    set(value) {
      original.splice(0, original.length, ...value);
    },
  });
  await incremental.poll({
    bound: true,
    generation: "g1",
    next_offset: 500,
    items: [],
  });
  assert.equal(
    reads,
    0,
    "live no-op poll does not traverse/reconcile existing feed children",
  );
  await incremental.poll({
    bound: true,
    generation: "g1",
    next_offset: 501,
    items: [{ id: "append", kind: "assistant", text: "Append" }],
  });
  assert(reads < 10, "append reconciliation only touches the appended node");
  incremental.dispose();
  const cache = fixture();
  await flush();
  cache.dispose();
  cache.state.chatCache.clear();
  for (let n = 0; n < 30; n++)
    cache.state.chatCache.set(n, { items: [], retainedBytes: 100 });
  cache.state.drafts.set(0, "unsent");
  cache.state.chatCache.get(1).photo = { status: "ready" };
  cache.state.chatCache.get(2).sending = true;
  cache.state.chatCache.get(3).mounts = 1;
  cache.state.chatCache.get(4).live = { items: [], offset: 1 };
  cache.state.chatCache.get(5).questionDraft = { selected: [1] };
  cache.M.chat.pruneCache(cache.state);
  assert.equal(cache.state.chatCache.size, 24);
  for (const n of [0, 1, 2, 3, 4, 5]) assert(cache.state.chatCache.has(n));
  cache.state.chatCache.set(99, { retainedBytes: 25 * 1024 * 1024 });
  cache.M.chat.pruneCache(cache.state);
  assert(
    !cache.state.chatCache.has(99),
    "byte pressure removes inactive clean entries",
  );
  for (const n of [0, 1, 2, 3, 4, 5]) assert(cache.state.chatCache.has(n));
  const pages = fixture();
  await flush();
  const server = unitServer(pages);
  for (let n = 1; n <= 2400; n++) {
    server.total = n;
    pages.update();
    await flush();
  }
  assert(pages.entry.pages.length <= 2048);
  assert.equal(pages.entry.items.length, 1000);
  assert.equal(pages.entry.items[0].text, "Message 1400");
  triggerEarlier(pages);
  await flush();
  assert.equal(
    pages.entry.items[0].text,
    "Message 1399",
    "pruned page metadata retains exact preceding byte boundary",
  );
  const feed = pages.find("chat-feed"),
    nodes = feed.children.slice();
  let touched = 0;
  const insert = feed.insertBefore.bind(feed);
  feed.insertBefore = (...args) => {
    touched++;
    return insert(...args);
  };
  pages.update();
  await flush();
  assert.equal(
    touched,
    0,
    "paused/no-op update never reconciles feed children",
  );
  assert.deepEqual(feed.children, nodes);
  pages.dispose();
  const bounded = fixture();
  await flush();
  await bounded.poll({
    bound: true,
    generation: "g1",
    next_offset: 100,
    items: Array.from({ length: 100 }, (_, i) => ({
      id: "b" + i,
      kind: "assistant",
      text: "x".repeat(15000),
    })),
  });
  assert(bounded.entry.retainedBytes <= 2 * 1024 * 1024);
  assert(bounded.entry.items.length < 100);
  assert.equal(
    bounded.entry.items[0]._clipped,
    true,
    "byte-trim retains replay information for its partial page",
  );
  bounded.dispose();
  const lazy = fixture();
  await flush();
  await lazy.poll({
    bound: true,
    generation: "g1",
    next_offset: 1,
    items: [
      { id: "huge", kind: "reasoning", text: "reasoning line\n".repeat(5000) },
    ],
  });
  const details = lazy.find("chat-reasoning");
  assert.equal(
    details.children.length,
    1,
    "large closed reasoning only creates its summary",
  );
  details.open = true;
  details.dispatchEvent(new Event("toggle"));
  assert.equal(details.children.length, 2);
  details.open = false;
  details.dispatchEvent(new Event("toggle"));
  assert.equal(lazy.entry.disclosures.size, 0);
  lazy.dispose();
  console.log(
    "PASS render budgets: hidden poll 0, one catch-up, cache 8 with draft/photo/sending/active pins, pages <=2048, exact older boundary, lazy disclosure",
  );
}
async function tailFollow() {
  const observers = [];
  class RO {
    constructor(fn) {
      this.fn = fn;
      this.targets = new Set();
      observers.push(this);
    }
    observe(n) {
      this.targets.add(n);
    }
    unobserve(n) {
      this.targets.delete(n);
    }
    disconnect() {
      this.targets.clear();
    }
  }
  const page = (from, to) => ({
    generation: "g1",
    agent: "claude",
    bound: true,
    page_start: 0,
    next_offset: to,
    items: Array.from({ length: to - from }, (_, i) => ({
      id: "t" + (from + i),
      kind: "assistant",
      text: "Message " + (from + i),
    })),
  });
  const f = fixture({ ResizeObserver: RO });
  await flush();
  await f.poll(page(0, 30));
  f.dispose();
  // A cached transcript paints at the tail synchronously, before the reopen poll answers.
  const reopen = deferred();
  f.handler = () => reopen.promise;
  f.remount();
  const feed = f.find("chat-feed"),
    ro = observers.at(-1);
  assert.equal(feed.children.length, 30);
  assert.equal(
    feed.scrollTop,
    feed.scrollHeight,
    "first chat render is already at the latest message",
  );
  assert(
    ro.targets.has(feed) && ro.targets.has(feed.children.at(-1)),
    "feed and rendered cards are observed for late layout",
  );
  Object.defineProperty(feed, "scrollHeight", {
    value: 5000,
    configurable: true,
  });
  ro.fn([]);
  assert.equal(
    feed.scrollTop,
    5000,
    "late code/image/disclosure growth keeps a following reader at the bottom",
  );
  delete feed.scrollHeight;
  reopen.resolve(page(0, 30));
  await flush();
  feed.scrollTop = feed.scrollHeight - feed.clientHeight;
  feed.dispatchEvent(new Event("scroll"));
  assert.equal(feed.scrollTop, 2900, "scroll near the tail keeps following");
  // Scrolling up by 15px within the bottom 60px band must disengage following immediately so ResizeObserver / new messages do not snap back to bottom.
  feed.scrollTop = feed.scrollHeight - feed.clientHeight - 15;
  feed.dispatchEvent(new Event("scroll"));
  Object.defineProperty(feed, "scrollHeight", {
    value: 5500,
    configurable: true,
  });
  ro.fn([]);
  assert.equal(
    feed.scrollTop,
    2885,
    "upward scroll within bottom 60px disengages following",
  );
  delete feed.scrollHeight;
  feed.scrollTop = 400;
  feed.dispatchEvent(new Event("scroll"));
  Object.defineProperty(feed, "scrollHeight", {
    value: 6000,
    configurable: true,
  });
  ro.fn([]);
  assert.equal(
    feed.scrollTop,
    400,
    "late growth never drags a reader who scrolled up",
  );
  delete feed.scrollHeight;
  await f.poll(page(30, 32));
  assert.equal(
    feed.children.filter((c) => c.className !== "chat-unread-divider").length,
    32,
  );
  assert.equal(feed.children[30].className, "chat-unread-divider");
  assert.equal(
    feed.scrollTop,
    400,
    "new messages do not pull a reader who scrolled up",
  );
  feed.scrollTop = feed.scrollHeight - feed.clientHeight;
  feed.dispatchEvent(new Event("scroll"));
  assert(
    !feed.children.some((c) => c.className === "chat-unread-divider"),
    "returning to bottom clears unread divider",
  );
  await f.poll(page(32, 33));
  assert.equal(
    feed.scrollTop,
    feed.scrollHeight,
    "returning to the bottom resumes following",
  );
  f.dispose();
  assert.equal(ro.targets.size, 0, "unmount disconnects the observer");
  console.log(
    "PASS chat tail: cached first render at bottom, ResizeObserver re-pin while following, scrolled-up reader kept in place, bottom resumes",
  );
}
// 연결 전에 숨은 채 마운트돼도 ready 뒤 첫 페이지를 받아, Chat을 누른 프레임에 내용이 있다. 구버전 데몬이 latest를 거부하면 처음부터 읽는다.
async function hiddenPrefetchAndOldDaemon() {
  const page = {
    generation: "g1",
    agent: "claude",
    bound: true,
    page_start: 0,
    items: [{ id: "a", kind: "assistant", text: "hello" }],
    next_offset: 10,
  };
  const f = fixture({
    visible: false,
    phase: "connecting",
    handler: async () => page,
  });
  await flush();
  assert.equal(f.calls.length, 0);
  f.state.connection.phase = "ready";
  f.update();
  await flush();
  assert.equal(f.calls.length, 1);
  assert.equal(f.calls[0].latest, true);
  f.update();
  await flush();
  assert.equal(
    f.calls.length,
    1,
    "hidden Chat stops polling after the first page",
  );
  f.setVisible(true);
  assert(
    f.root.descendants().some((n) => n.tag === "article"),
    "tapping Chat shows the prefetched page in the same frame",
  );
  f.dispose();
  const old = fixture({
    visible: true,
    handler: async (r) => {
      if (r.latest) throw Error("invalid mobile authentication or frame");
      return {
        ...page,
        items: [{ id: "b", kind: "assistant", text: "old" }],
        next_offset: 5,
      };
    },
  });
  old.state.snapshot = { capabilities: { hybrid_chat: true } };
  old.remount();
  await flush();
  assert.equal(old.calls.length, 3);
  assert.equal(old.calls[2].latest, undefined);
  assert.equal(old.calls[2].offset, 0);
  assert(
    old.root.descendants().some((n) => n.tag === "article"),
    "old daemon still shows the transcript",
  );
  old.dispose();
  const current = fixture({
    visible: true,
    handler: async () => {
      throw Error("invalid mobile authentication or frame");
    },
  });
  current.state.snapshot = { capabilities: { chat_tail: true } };
  current.remount();
  await flush();
  assert(
    current.calls.length > 0 && current.calls.every((c) => c.latest),
    "a chat_tail daemon never drops the tail request",
  );
  current.dispose();
  let fails = 0;
  const flaky = fixture({
    visible: false,
    handler: async () => {
      fails++;
      throw Error("busy");
    },
  });
  await flush();
  for (let i = 0; i < 5; i++) {
    flaky.update();
    await flush();
  }
  assert.equal(fails, 2, "hidden Chat stops retrying after two failures");
  flaky.dispose();
  console.log(
    "PASS hidden Chat prefetches once after connecting; chat_tail-less daemon rejection falls back to offset polling",
  );
}
async function orcaComposerAndMeta() {
  const f = fixture();
  await flush();
  await f.poll({
    generation: "g1",
    agent: "claude",
    bound: true,
    items: [
      { id: "0:0", kind: "user", text: "hi", at: "2026-10-24T03:48:10.000Z" },
      { id: "0:1", kind: "assistant", text: "done" },
    ],
    next_offset: 10,
  });
  const metas = f.root.descendants().filter((n) => n.className === "chat-meta");
  assert.equal(metas.length, 2, "user and agent messages carry a meta row");
  assert.equal(metas[0].children[0].className, "icon-button chat-copy");
  assert.equal(metas[0].children[1].className, "chat-time");
  assert.equal(metas[0].children[1].attrs.datetime, "2026-10-24T03:48:10.000Z");
  assert.equal(
    metas[1].children.length,
    1,
    "a message without a record time shows only the copy button",
  );
  assert.equal(
    f.find("chat-input").placeholder,
    "Message {0}",
    "a known agent gets the per-agent placeholder (this fixture has no translator)",
  );
  assert.equal(
    f.buttons.find((b) => b.className === "composer-pill").hidden,
    true,
    "old daemons do not get a fictional model action",
  );
  f.dispose();
  console.log(
    "PASS Orca composer: copy/time under messages and capability-gated model action",
  );
}
async function markdownFormatting() {
  const f = fixture();
  await flush();
  const text =
    '**실패 지점은 확인했지만, 복구는 아직 못 했습니다.**\n\n- `pwd`뿐 아니라 **셸을 쓰지 않는 자바스크립트 한 줄**도 실패합니다.\n1. 첫 번째 단계\n2. **두 번째** 단계\n> 인용 첫 줄\n> 인용 `코드` 둘째 줄\n| 항목 | 상태 |\n| --- | :---: |\n| `build` | **통과** |\n### **확인 결과**\n[공식 문서](https://example.com/docs)와 *강조*, snake_case, \\*그대로\\*\n```js\nconst raw = "**그대로** <img src=x onerror=alert(1)>";\n```\n<img src=x onerror=alert(1)> [차단](javascript:alert)';
  await f.poll({
    generation: "g1",
    agent: "codex",
    bound: true,
    next_offset: 1,
    items: [{ id: "markdown", kind: "assistant", text }],
  });
  const nodes = f.find("chat-md").descendants(),
    byTag = (tag) => nodes.filter((n) => n.tag === tag);
  assert.deepEqual(
    byTag("strong").map((n) => n.children.map((c) => c.textContent).join("")),
    [
      "실패 지점은 확인했지만, 복구는 아직 못 했습니다.",
      "셸을 쓰지 않는 자바스크립트 한 줄",
      "두 번째",
      "통과",
      "확인 결과",
    ],
  );
  assert.equal(byTag("code")[0].textContent, "pwd");
  assert.equal(byTag("ol").length, 1);
  assert.equal(byTag("ol")[0].className, "chat-ol");
  assert.equal(byTag("ul").length, 1);
  assert.equal(byTag("li").length, 3);
  assert.equal(byTag("ol")[0].children.filter((n) => n.tag === "li").length, 2);
  assert.equal(byTag("blockquote").length, 1);
  assert.equal(byTag("blockquote")[0].className, "chat-quote");
  assert(
    byTag("blockquote")[0]
      .descendants()
      .some((n) => n.tag === "code" && n.textContent === "코드"),
  );
  assert.equal(byTag("table").length, 1);
  assert.equal(byTag("table")[0].className, "chat-table");
  assert.equal(byTag("th").length, 2);
  assert.equal(byTag("td").length, 2);
  assert.equal(byTag("em").length, 1);
  assert.equal(byTag("a").length, 1, "only safe links become anchors");
  assert.equal(byTag("a")[0].attrs.href, "https://example.com/docs");
  assert.equal(
    byTag("pre")[0].children[0].textContent,
    'const raw = "**그대로** <img src=x onerror=alert(1)>";',
    "code blocks retain literal Markdown and HTML",
  );
  assert.equal(byTag("img").length, 0, "message HTML is displayed as text");
  assert(nodes.some((n) => n.textContent?.includes("snake_case")));
  assert.equal(
    byTag("strong").some((n) => n.textContent?.includes("그대로")),
    false,
  );
  const chatInput = f.find("chat-input");
  Object.defineProperty(chatInput, "scrollHeight", {
    configurable: true,
    get: () => 200,
  });
  f.input("long multiline");
  assert.equal(
    chatInput.style.height,
    "140px",
    "sizeInput clamps to 140px max",
  );
  Object.defineProperty(chatInput, "scrollHeight", {
    configurable: true,
    get: () => 18,
  });
  f.input("short");
  assert.equal(chatInput.style.height, "36px", "sizeInput clamps to 36px min");
  f.dispose();
  console.log(
    "PASS mobile Markdown: Korean bold, inline code, ol/blockquote/table, headings, emphasis, safe links, literal code/HTML and sizeInput",
  );
}
async function quickActions() {
  const f = fixture();
  await flush();
  assert.equal(f.insertText("\r\n"), false);
  const input = f.find("chat-input");
  assert.equal(f.insertText("/krill-orchestration "), true);
  assert.equal(input.value, "/krill-orchestration ");
  assert.equal(input.selectionEnd, input.value.length);
  input.value = "use OLD please";
  input.selectionStart = 4;
  input.selectionEnd = 7;
  f.insertText("/ship-dev");
  assert.equal(input.value, "use /ship-dev please");
  assert.equal(f.state.drafts.get(7), input.value);
  assert.equal(input.selectionStart, 13);
  assert(!f.calls.some((q) => q.action === "prompt"), "insert never submits");
  input.selectionStart = input.selectionEnd = undefined;
  f.insertText("\r\nnext\r\nline\r\n");
  assert(input.value.endsWith("next\nline"));
  f.remount();
  assert.equal(f.find("chat-input").value, "use /ship-dev pleasenext\nline");
  f.dispose();
}
// Like Orca, a send tap sends the field even if the IME still reports a composition.
async function imeSendTap() {
  const f = fixture();
  await flush();
  const input = f.find("chat-input");
  f.input("키보드 열린 채로 보내기 ㅎ");
  input.dispatchEvent(new Event("compositionstart"));
  f.submit();
  await flush();
  assert.equal(
    f.calls.find((q) => q.action === "prompt")?.text,
    "키보드 열린 채로 보내기 ㅎ",
    "send tap during IME composition sends the text",
  );
  f.dispose();
}
// Same-generation tail refresh is a merge, including open disclosures and reader anchors.
async function stableLatestRefresh() {
  let now = 10000;
  const Clock = class extends Date {
      static now() {
        return now;
      }
    },
    items = Array.from({ length: 30 }, (_, i) => ({
      id: "stable" + i,
      kind: i === 0 ? "reasoning" : "assistant",
      text: "Message " + i,
    })),
    page = (items) => ({
      generation: "g1",
      agent: "claude",
      bound: true,
      items,
      page_start: 0,
      next_offset: items.length,
    });
  const f = fixture({ Date: Clock, handler: async () => page(items) });
  await flush();
  const feed = f.find("chat-feed"),
    card = feed.children[0],
    details = f.find("chat-reasoning");
  details.open = true;
  details.dispatchEvent(new Event("toggle"));
  feed.scrollTop = 400;
  feed.dispatchEvent(new Event("scroll"));
  const reader = feed.children[4];
  f.setVisible(false);
  now += 5000;
  f.handler = async () =>
    page([...items, { id: "next", kind: "assistant", text: "New reply" }]);
  f.setVisible(true);
  await flush();
  assert.equal(f.calls.at(-1).latest, true);
  assert.equal(feed.children[0], card);
  assert.equal(f.find("chat-reasoning"), details);
  assert(details.open);
  assert.equal(f.entry.disclosures.size, 1);
  assert.equal(feed.scrollTop, 400);
  assert.equal(feed.children[4], reader);
  // A shifted window retains overlapping cards, and a changed item updates its content in place.
  f.setVisible(false);
  now += 5000;
  f.handler = async () =>
    page([
      ...items
        .slice(10)
        .map((item) =>
          item.id === "stable12" ? { ...item, text: "Updated reply" } : item,
        ),
      { id: "last", kind: "assistant", text: "Latest" },
    ]);
  const updated = feed.children[12];
  f.setVisible(true);
  await flush();
  assert.equal(feed.children[0], card);
  assert.equal(feed.children[12], updated);
  assert(updated.descendants().some((n) => n.textContent === "Updated reply"));
  assert.equal(feed.scrollTop, 400);
  // Trim from above the reader while keeping the surviving card's offset.
  const many = Array.from({ length: 1000 }, (_, i) => ({
    id: "many" + i,
    kind: "assistant",
    text: "Many " + i,
  }));
  await f.poll({
    generation: "g2",
    bound: true,
    reset: true,
    items: many,
    next_offset: 1000,
  });
  feed.scrollTop = 400;
  feed.dispatchEvent(new Event("scroll"));
  const kept = feed.children[4];
  await f.poll({
    generation: "g2",
    bound: true,
    items: [{ id: "many1000", kind: "assistant", text: "New" }],
    next_offset: 1001,
  });
  assert.equal(feed.children[3], kept);
  assert.equal(feed.scrollTop, 300);
  // Model chrome above the feed to prove error show/hide preserves the reader's feed-relative position without clipping behind chrome or shifting scrollTop (C4).
  const status = feed.parentElement.children[1];
  feed.getBoundingClientRect = () => ({ top: status.hidden ? 0 : 50 });
  for (const child of feed.children)
    child.getBoundingClientRect = () => ({
      top: (status.hidden ? 0 : 50) + child.offsetTop - feed.scrollTop,
      bottom: (status.hidden ? 0 : 50) + child.offsetTop + 100 - feed.scrollTop,
    });
  const readerRelTop = kept.getBoundingClientRect().top - feed.getBoundingClientRect().top;
  f.handler = async () => {
    throw Error("offline");
  };
  f.update();
  await flush();
  assert.equal(kept.getBoundingClientRect().top - feed.getBoundingClientRect().top, readerRelTop);
  assert.equal(feed.scrollTop, 300);
  await f.poll({ generation: "g2", bound: true, items: [], next_offset: 1001 });
  assert.equal(kept.getBoundingClientRect().top - feed.getBoundingClientRect().top, readerRelTop);
  assert.equal(feed.scrollTop, 300);
  f.dispose();
  console.log(
    "PASS CLS chat: latest merge retains cards/disclosure/following, updates content, trims and error chrome preserve reader anchor",
  );
}
function key(f, value, options = {}) {
  const event = new Event("keydown", { cancelable: true });
  Object.assign(event, { key: value, ...options });
  f.find("chat-input").dispatchEvent(event);
  return event;
}
async function composerDiscovery() {
  const capabilities = {
    command_catalog: true,
    mention_files: true,
    composer_models: true,
  };
  const f = fixture({ capabilities });
  await flush();
  let catalogs = 0;
  const mention = deferred();
  f.handler = async (req) => {
    if (req.action === "command_catalog") {
      catalogs++;
      return {
        supported: true,
        items: [
          {
            name: "review",
            text: "$review",
            kind: "Skill",
            description: "Review code",
          },
          {
            name: "help",
            text: "/help",
            kind: "Command",
            description: "CLI help",
          },
          { name: "unsafe", text: "/bad\nexecute", kind: "Command" },
        ],
      };
    }
    if (req.action === "mention_files") return mention.promise;
    if (req.action === "composer_models")
      return {
        supported: true,
        current: "a",
        items: [
          { id: "a", label: "Model A" },
          { id: "b", label: "Model B" },
        ],
      };
    if (req.action === "set_model") return { applied: true };
    return { bound: true, agent: "codex", items: [], next_offset: 0 };
  };
  f.input("/");
  await flush();
  assert.equal(
    f.find("chat-composer-options").children.length,
    2,
    "catalog includes installed skills and commands, drops control text",
  );
  assert.equal(f.find("chat-input").attrs["aria-expanded"], "true");
  key(f, "ArrowDown");
  assert.equal(
    f.find("chat-composer-options").children[1].attrs["aria-selected"],
    "true",
  );
  const selected = key(f, "Enter");
  assert(selected.defaultPrevented);
  assert.equal(f.find("chat-input").value, "/help ");
  assert.equal(f.state.drafts.get(7), "/help ");
  assert(!f.calls.some((c) => c.action === "prompt"), "selection never sends");
  f.input("/review");
  await flush();
  assert.equal(catalogs, 1, "same provider/workspace catalog is cached");
  key(f, "Enter");
  assert.equal(
    f.find("chat-input").value,
    "$review ",
    "provider invocation text is preserved",
  );
  f.input("/");
  await flush();
  f.find("chat-input").dispatchEvent(new Event("compositionstart"));
  assert.equal(f.find("chat-composer-suggestions").hidden, true);
  assert.equal(key(f, "Enter", { isComposing: true }).defaultPrevented, false);
  f.find("chat-input").dispatchEvent(new Event("compositionend"));
  await flush();
  key(f, "Escape");
  assert.equal(f.find("chat-composer-suggestions").hidden, true);
  f.input("Inspect @src");
  for (const [id, fn] of [...f.timers]) {
    if (id === 1) continue;
    f.timers.delete(id);
    fn();
  }
  await flush();
  mention.resolve({
    items: [
      { path: 'src/a "quoted" file.js' },
      { path: "../escape" },
      { path: "/absolute" },
      { path: "line\nbreak" },
    ],
    truncated: true,
  });
  await flush();
  assert.equal(
    f.find("chat-composer-options").children.length,
    1,
    "only safe relative paths are inserted",
  );
  key(f, "Enter");
  assert.equal(
    f.find("chat-input").value,
    "Inspect " + JSON.stringify('src/a \"quoted\" file.js') + " ",
  );
  assert(!f.calls.some((c) => c.action === "prompt"));
  f.buttons.find((b) => b.className === "composer-pill").action();
  await flush();
  assert.equal(f.find("chat-composer-options").children[0].children.length, 2);
  key(f, "ArrowDown");
  key(f, "Enter");
  await flush();
  assert.equal(f.term, 0);
  assert.equal(f.find("composer-model-name").textContent, "Model B");
  assert.equal(
    f.buttons.find((b) => b.className === "composer-pill").attrs["aria-label"],
    "Model B",
  );
  assert(f.calls.some((c) => c.action === "set_model" && c.model === "b"));
  assert(
    !f.calls.some((c) => c.action === "prompt"),
    "model selection uses only explicit RPC",
  );
  f.dispose();
  const unsupported = fixture({
    capabilities,
    handler: async (req) =>
      req.action === "composer_models"
        ? {
            supported: false,
            items: [{ id: "launch-only", label: "Launch only" }],
            reason: "No live control",
          }
        : { bound: true, agent: "codex", items: [], next_offset: 0 },
  });
  await flush();
  unsupported.buttons.find((b) => b.className === "composer-pill").action();
  await flush();
  assert.equal(unsupported.find("chat-composer-options").children.length, 0);
  assert(
    unsupported
      .find("chat-composer-suggestions")
      .descendants()
      .some((n) => n.textContent === "No live control"),
  );
  assert.equal(unsupported.term, 0);
  unsupported.dispose();
  const changing = deferred(),
    model = fixture({
      capabilities,
      handler: async (req) =>
        req.action === "composer_models"
          ? { supported: true, items: [{ id: "real", label: "Real model" }] }
          : req.action === "set_model"
            ? changing.promise
            : { bound: true, agent: "codex", items: [], next_offset: 0 },
    });
  await flush();
  model.input("unsent draft");
  model.buttons.find((b) => b.className === "composer-pill").action();
  await flush();
  key(model, "Enter");
  await flush();
  assert.equal(
    model.find("composer-model-name").textContent,
    "Model",
    "pending request is not a model change",
  );
  assert.equal(model.find("primary composer-send").disabled, false);
  assert.equal(model.find("composer-pill").disabled, true);
  assert.equal(model.find("chat-input").value, "unsent draft");
  changing.resolve({ applied: false, reason: "Native composer busy" });
  await flush();
  assert.equal(model.find("composer-model-name").textContent, "Model");
  assert(
    model
      .find("chat-composer-suggestions")
      .descendants()
      .some((n) => n.textContent === "Native composer busy"),
  );
  assert.equal(model.find("primary composer-send").disabled, false);
  assert.equal(model.term, 0);
  model.dispose();
  const commandModel = fixture({
    capabilities,
    handler: async (req) =>
      req.action === "command_catalog"
        ? { items: [{ name: "model", text: "/model", kind: "Command" }] }
        : req.action === "composer_models"
          ? { supported: true, items: [{ id: "real", label: "Real model" }] }
          : { bound: true, agent: "codex", items: [], next_offset: 0 },
  });
  await flush();
  commandModel.input("/model");
  await flush();
  key(commandModel, "Enter");
  await flush();
  assert.equal(commandModel.find("chat-input").value, "");
  assert.equal(
    commandModel.find("chat-composer-options").children[0].children[0].children[0]
      .textContent,
    "Real model",
  );
  assert(
    !commandModel.calls.some((c) => c.action === "prompt"),
    "native /model selection routes inline",
  );
  assert.equal(commandModel.term, 0);
  key(commandModel, "Escape");
  commandModel.input("/model keep this draft");
  commandModel.find("chat-input").selectionStart = commandModel.find(
    "chat-input",
  ).selectionEnd = 6;
  commandModel.find("chat-input").dispatchEvent(new Event("input"));
  await flush();
  key(commandModel, "Enter");
  await flush();
  assert.equal(
    commandModel.find("chat-input").value,
    " keep this draft",
    "inline model routing preserves text outside the unchanged trigger",
  );
  key(commandModel, "Escape");
  assert.equal(commandModel.find("chat-input").value, " keep this draft");
  assert(!commandModel.calls.some((c) => c.action === "prompt"));
  commandModel.dispose();
  const late = deferred(),
    race = fixture({ capabilities });
  await flush();
  race.handler = (req) =>
    req.action === "command_catalog"
      ? late.promise
      : Promise.resolve({
          bound: true,
          agent: "codex",
          items: [],
          next_offset: 0,
        });
  race.input("/");
  await flush();
  race.input("new draft");
  late.resolve({ items: [{ text: "$stale", name: "stale" }] });
  await flush();
  assert.equal(race.find("chat-composer-suggestions").hidden, true);
  assert.equal(race.find("chat-input").value, "new draft");
  race.dispose();
  const detached = deferred(),
    host = fixture({ capabilities });
  await flush();
  host.handler = (req) =>
    req.action === "command_catalog" ? detached.promise : Promise.resolve({});
  host.input("/");
  await flush();
  host.state.chatCache = new Map();
  detached.resolve({ items: [{ text: "/stale", name: "stale" }] });
  await flush();
  assert.equal(
    host.find("chat-composer-options").children.length,
    0,
    "late old-host results do not populate choices",
  );
  host.dispose();
  console.log(
    "PASS composer discovery: provider text, skills+commands, safe path text, keyboard/IME, no auto-send, cache/stale-host guards, truthful models without Term",
  );
}
async function composerRaces() {
  const capabilities = {
      command_catalog: true,
      mention_files: true,
      composer_models: true,
    },
    modelButton = (f) =>
      f.buttons.find(
        (b) =>
          b.className === "composer-pill" && f.root.descendants().includes(b),
      );
  for (const field of [
    "account_id",
    "profile_id",
    "provider",
    "groupKey",
    "command_context",
  ]) {
    const f = fixture({ capabilities });
    await flush();
    const pending = deferred(),
      sess = f.state.sessions.get(7);
    sess[field] = "A";
    f.update();
    await flush();
    f.handler = (req) =>
      req.action === "command_catalog" ? pending.promise : historyHandler(req);
    f.input("/private");
    await flush();
    assert.equal(f.calls.at(-1).action, "command_catalog");
    sess[field] = "B";
    f.update();
    pending.resolve({ items: [{ text: "/private-A", name: "private-A" }] });
    await flush();
    assert.equal(
      f.find("chat-composer-suggestions").hidden,
      true,
      `${field} change hides pending old catalog`,
    );
    assert.equal(f.find("chat-composer-options").children.length, 0);
    key(f, "Tab");
    assert.equal(f.find("chat-input").value, "/private");
    f.handler = async (req) =>
      req.action === "command_catalog"
        ? { items: [{ text: "/private-B", name: "private-B" }] }
        : historyHandler(req);
    f.input("/private");
    await flush();
    const old = f.find("chat-composer-options").children[0];
    assert.equal(old.children[0].textContent, "/private-B");
    sess[field] = "C";
    old.action();
    assert.equal(
      f.find("chat-input").value,
      "/private",
      "a stale rendered button cannot insert across a scope change even before update",
    );
    f.dispose();
  }
  const raw = fixture({
    capabilities,
    handler: async (req) => ({
      ...(await historyHandler(req)),
      agent: "codex",
    }),
  });
  await flush();
  raw.state.sessions.get(7).agent = "codex";
  raw.update();
  await flush();
  const rawCatalog = deferred();
  raw.handler = (req) =>
    req.action === "command_catalog"
      ? rawCatalog.promise
      : Promise.resolve({
          generation: "g1",
          agent: "codex",
          bound: true,
          items: [],
          next_offset: req.offset,
        });
  raw.input("/");
  await flush();
  raw.state.sessions.get(7).agent = "claude";
  raw.update();
  await flush();
  assert.equal(
    raw.entry.agent,
    "codex",
    "transcript agent can lag behind the raw snapshot agent",
  );
  rawCatalog.resolve({ items: [{ text: "/codex-only", name: "codex-only" }] });
  await flush();
  assert.equal(raw.find("chat-composer-suggestions").hidden, true);
  assert.equal(
    raw.find("chat-composer-options").children.length,
    0,
    "raw agent change fences a catalog even while entry.agent masks chatAgent",
  );
  assert.equal(raw.find("chat-input").value, "/");
  raw.dispose();
  // A -> B -> A changes must not revive the original request or its cached catalog.
  const cycle = fixture({ capabilities });
  await flush();
  const catalog = deferred(),
    sess = cycle.state.sessions.get(7);
  sess.account_id = "A";
  cycle.update();
  cycle.handler = (req) =>
    req.action === "command_catalog" ? catalog.promise : historyHandler(req);
  cycle.input("/");
  await flush();
  sess.account_id = "B";
  cycle.update();
  sess.account_id = "A";
  cycle.update();
  catalog.resolve({ items: [{ text: "/old-A", name: "old-A" }] });
  await flush();
  assert.equal(cycle.find("chat-composer-suggestions").hidden, true);
  cycle.handler = async (req) =>
    req.action === "command_catalog"
      ? { items: [{ text: "/fresh-A", name: "fresh-A" }] }
      : historyHandler(req);
  cycle.input("/");
  await flush();
  assert.equal(
    cycle.find("chat-composer-options").children[0].children[0].textContent,
    "/fresh-A",
  );
  assert.equal(
    cycle.calls.filter((q) => q.action === "command_catalog").length,
    2,
  );
  cycle.dispose();
  const known = {
    supported: true,
    current: "a",
    items: [
      { id: "a", label: "Model A" },
      { id: "b", label: "Model B" },
    ],
  };
  for (const data of [
    { supported: false, current: null, items: [] },
    { ...known, current: null },
    { ...known, current: "unlisted" },
    null,
  ]) {
    const f = fixture({ capabilities });
    await flush();
    f.handler = (req) =>
      req.action === "composer_models" ? known : historyHandler(req);
    modelButton(f).action();
    await flush();
    assert.equal(f.find("composer-model-name").textContent, "Model A");
    f.button("Done").action();
    f.handler = async (req) => {
      if (req.action !== "composer_models") return historyHandler(req);
      if (data === null) throw Error("model unavailable");
      return data;
    };
    modelButton(f).action();
    assert.equal(
      f.find("composer-model-name").textContent,
      "Model A",
      "MODEL-7: opening model picker preserves prior model until discovery resolves",
    );
    await flush();
    if (data === null) {
      assert.equal(
        f.find("composer-model-name").textContent,
        "Model A",
        "MODEL-7: discovery error preserves prior model instead of blanking to Model",
      );
      assert.equal(f.entry.model?.label, "Model A");
    } else {
      assert.equal(f.find("composer-model-name").textContent, "Model");
      assert.equal(f.entry.model, null);
    }
    assert.equal(
      f.calls.filter((q) => q.action === "composer_models").length,
      2,
      "every reopen queries current live support/current",
    );
    f.dispose();
  }
  const staleRead = fixture({ capabilities });
  await flush();
  const modelRead = deferred();
  staleRead.handler = (req) =>
    req.action === "composer_models" ? modelRead.promise : historyHandler(req);
  modelButton(staleRead).action();
  await flush();
  staleRead.state.sessions.get(7).profile_id = "new-profile";
  staleRead.update();
  modelRead.resolve(known);
  await flush();
  assert.equal(staleRead.find("chat-composer-suggestions").hidden, true);
  assert.equal(staleRead.find("composer-model-name").textContent, "Model");
  staleRead.dispose();
  for (const applied of [true, false]) {
    const f = fixture({ capabilities });
    await flush();
    const pending = deferred();
    f.handler = (req) =>
      req.action === "composer_models"
        ? known
        : req.action === "set_model"
          ? pending.promise
          : historyHandler(req);
    f.input("draft before model");
    modelButton(f).action();
    await flush();
    key(f, "ArrowDown");
    key(f, "Enter");
    await flush();
    const token = f.entry.modelPending;
    assert(token);
    assert.equal(f.find("primary composer-send").disabled, false);
    assert.equal(modelButton(f).disabled, true);
    f.remount();
    await flush();
    f.input("newer unsent draft");
    assert.equal(f.entry.modelPending, token);
    assert.equal(
      f.find("primary composer-send").disabled,
      false,
      "Send remains tappable during modelPending so prompts queue instead of being dropped",
    );
    assert.equal(modelButton(f).disabled, true);
    f.submit();
    modelButton(f).action();
    await flush();
    assert(!f.calls.some((q) => q.action === "prompt"));
    assert.equal(f.entry.queuedPrompts.length, 1);
    assert.equal(f.entry.queuedPrompts[0].text, "newer unsent draft");
    assert.equal(f.calls.filter((q) => q.action === "set_model").length, 1);
    assert.equal(
      f.calls.filter((q) => q.action === "composer_models").length,
      1,
      "remount cannot start another model picker while pending",
    );
    pending.resolve({ applied, model: "b" });
    await flush();
    assert.equal(f.entry.modelPending, null);
    assert.equal(f.find("primary composer-send").disabled, false);
    assert.equal(f.find("composer-model-name").textContent, applied ? "Model B" : "Model A");
    assert.equal(f.find("chat-input").value, "");
    assert.equal(f.state.drafts.get(7), undefined);
    // Session default state is "Waiting", so queued prompt waits until session is idle ("Done").
    assert.equal(f.entry.queuedPrompts.length, 1);
    f.state.sessions.get(7).state = "Done";
    f.update();
    await flush();
    assert.equal(
      f.calls.filter((q) => q.action === "prompt" && q.text === "newer unsent draft").length,
      1,
      "queued prompt auto-flushes once modelPending clears and session is idle",
    );
    f.dispose();
  }
  const changed = fixture({ capabilities });
  await flush();
  const applying = deferred();
  changed.handler = (req) =>
    req.action === "composer_models"
      ? known
      : req.action === "set_model"
        ? applying.promise
        : historyHandler(req);
  modelButton(changed).action();
  await flush();
  key(changed, "ArrowDown");
  key(changed, "Enter");
  await flush();
  const cs = changed.state.sessions.get(7);
  cs.account_id = "B";
  changed.update();
  cs.account_id = undefined;
  changed.update();
  applying.resolve({ applied: true, model: "b" });
  await flush();
  assert.equal(changed.entry.modelPending, null);
  assert.equal(
    changed.entry.model,
    null,
    "old scope success cannot claim a model after an A -> B -> A scope transition",
  );
  assert.equal(changed.find("composer-model-name").textContent, "Model");
  changed.dispose();
  const host = fixture({ capabilities });
  await flush();
  const oldSet = deferred(),
    newSet = deferred();
  let count = 0;
  host.handler = (req) =>
    req.action === "composer_models"
      ? known
      : req.action === "set_model"
        ? ++count === 1
          ? oldSet.promise
          : newSet.promise
        : historyHandler(req);
  modelButton(host).action();
  await flush();
  key(host, "ArrowDown");
  key(host, "Enter");
  await flush();
  const oldEntry = host.entry;
  host.state.chatCache = new Map();
  host.state.drafts = new Map([[7, "new host draft"]]);
  host.remount();
  await flush();
  modelButton(host).action();
  await flush();
  key(host, "ArrowDown");
  key(host, "Enter");
  await flush();
  const newToken = host.entry.modelPending;
  oldSet.resolve({ applied: true, model: "old-host-model" });
  await flush();
  assert.equal(
    host.entry.modelPending,
    newToken,
    "old host completion cannot release the new host lock",
  );
  assert.equal(host.entry.model.id, "a");
  assert.equal(modelButton(host).disabled, true);
  assert.equal(host.state.drafts.get(7), "new host draft");
  assert.equal(oldEntry.modelPending, null);
  newSet.resolve({ applied: true, model: "b" });
  await flush();
  assert.equal(host.find("composer-model-name").textContent, "Model B");
  host.dispose();
  const pinned = fixture({ capabilities });
  await flush();
  const wait = deferred();
  pinned.handler = (req) =>
    req.action === "composer_models"
      ? known
      : req.action === "set_model"
        ? wait.promise
        : historyHandler(req);
  modelButton(pinned).action();
  await flush();
  key(pinned, "ArrowDown");
  key(pinned, "Enter");
  await flush();
  const entry = pinned.entry;
  pinned.dispose();
  for (let n = 100; n < 120; n++)
    pinned.state.chatCache.set(n, { items: [], retainedBytes: 100 });
  pinned.M.chat.pruneCache(pinned.state);
  assert.equal(
    pinned.state.chatCache.get(7),
    entry,
    "a pending model operation pins its shared entry even without draft/mount",
  );
  wait.resolve({ applied: false });
  await flush();
  assert.equal(entry.modelPending, null);
  console.log(
    "PASS composer races: account/profile/provider epochs fence catalogs/models; uncertain current clears, live model reads stay fresh; shared model operation locks remount, preserves edits, fences old host and pins pending cache",
  );
}
async function composerProgress() {
  const f = fixture();
  await flush();
  const sent = deferred();
  f.handler = async (req) =>
    req.action === "prompt"
      ? sent.promise
      : {
          generation: "g1",
          bound: true,
          agent: "claude",
          items: [],
          next_offset: 0,
        };
  f.input("Review this");
  f.submit();
  assert.equal(f.find("badge").textContent, "Sending");
  assert.equal(
    f.find("chat-live-text").textContent,
    "Review this",
    "the badge says Sending and the line keeps the sent draft",
  );
  await flush();
  sent.resolve({ sent: true });
  await flush();
  assert.equal(
    f.find("chat-live-text").textContent,
    "Accepted. Awaiting agent response… · Review this",
  );
  assert.equal(f.find("chat-input").value, "");
  const sess = f.state.sessions.get(7);
  sess.state = "Working";
  sess.state_since_unix_ns = "2";
  f.update();
  await flush();
  assert.equal(f.find("badge").textContent, "Working");
  assert.equal(
    f.find("chat-live-text").textContent,
    "",
    "a working agent has picked up the message",
  );
  await f.poll({
    generation: "g1",
    bound: true,
    agent: "claude",
    items: [
      { id: "u", kind: "user", text: "Review this" },
      {
        id: "t",
        kind: "tool_call",
        tool_name: "read_file",
        file_path: "src/main.rs",
      },
    ],
    next_offset: 3,
  });
  assert(f.find("chat-live-text").textContent.includes("read_file"));
  assert(
    !f.find("chat-live-text").textContent.includes("Review this"),
    "actual transcript confirmation removes provisional acknowledgement",
  );
  sess.state = "Waiting";
  sess.state_since_unix_ns = "3";
  f.update();
  await flush();
  assert.equal(f.find("chat-live-text").textContent, "Waiting for input");
  sess.state = "Done";
  sess.state_since_unix_ns = "4";
  f.update();
  await flush();
  assert.equal(f.find("chat-live-text").textContent, "Completed");
  f.state.connection.phase = "disconnected";
  f.update();
  assert.equal(
    f.find("chat-live-text").textContent,
    "Offline. Reconnect to update activity.",
  );
  f.dispose();
  const failure = fixture();
  await flush();
  failure.handler = async (req) => {
    if (req.action === "prompt") throw Error("timeout");
    return { items: [], next_offset: 0 };
  };
  failure.input("keep draft");
  failure.submit();
  await flush();
  assert.equal(failure.state.drafts.get(7), "keep draft");
  assert.equal(failure.find("chat-input").value, "keep draft");
  assert.equal(
    failure.find("chat-live-text").textContent,
    "Send not confirmed. Draft kept; check activity before retrying. · keep draft",
  );
  assert.equal(failure.find("primary composer-send").disabled, false);
  failure.state.connection.phase = "disconnected";
  failure.update();
  assert.equal(
    failure.find("chat-live-text").textContent,
    "Send not confirmed · Offline. Reconnect to update activity. · keep draft",
    "losing the connection never hides the failed send",
  );
  failure.dispose();
  const refreshed = fixture();
  await flush();
  refreshed.ctx.refresh = async () => {
    throw Error("snapshot failed");
  };
  refreshed.input("accepted request");
  refreshed.submit();
  await flush();
  assert.equal(refreshed.find("chat-input").value, "");
  assert.equal(
    refreshed.find("chat-live-text").textContent,
    "Accepted. Awaiting agent response… · accepted request",
    "refresh failure does not relabel an accepted prompt as send failure",
  );
  refreshed.dispose();
  const stale = fixture();
  await flush();
  stale.state.sessions.get(7).state = "Done";
  stale.input("new work");
  stale.submit();
  await flush();
  await stale.poll({
    generation: "g1",
    bound: true,
    items: [{ id: "newtool", kind: "tool_call", tool_name: "search" }],
    next_offset: 1,
  });
  stale.update();
  await flush();
  assert.notEqual(
    stale.find("chat-live-text").textContent,
    "Completed",
    "a stale pre-send Done snapshot is not completion evidence",
  );
  stale.dispose();
  const queued = fixture();
  await flush();
  queued.input("old host");
  queued.submit();
  queued.state.chatCache = new Map();
  await flush();
  assert(
    !queued.calls.some((c) => c.action === "prompt"),
    "host replacement before the queued action fences the send",
  );
  queued.dispose();
  console.log(
    "PASS composer progress: immediate provisional acknowledgement, accepted vs observed work/tool/wait/done/offline, transcript reconciliation and failure draft retry",
  );
}
async function opaqueCursorReplay() {
  // Actual mounted mobile code, with the independently observed decreasing token pair.
  const end = 5160216417328039,
    partial = 2908416603642792;
  assert(
    Number.isSafeInteger(end) && Number.isSafeInteger(partial) && partial < end,
  );
  const rows = (start, count) =>
    Array.from({ length: count }, (_, i) => ({
      id: `${start}:${i}`,
      kind: "assistant",
      text: `Record ${start}:${i}`,
    }));
  const f = fixture({
    handler: async () => ({
      generation: "g1",
      agent: "opencode",
      bound: true,
      page_start: 0,
      next_offset: end,
      items: rows(0, 1),
    }),
  });
  await flush();
  await f.poll({
    generation: "g1",
    agent: "opencode",
    bound: true,
    next_offset: partial,
    items: rows(end, 128),
  });
  assert.deepEqual(
    Array.from(f.entry.pages, (p) => [p.start, p.next]),
    [
      [0, end],
      [end, partial],
    ],
  );
  // Clip inside the decreasing-token page. Exact replay must restore its missing rows.
  for (let n = 0; n < 7; n++)
    await f.poll({
      generation: "g1",
      agent: "opencode",
      bound: true,
      next_offset: partial + n + 1,
      items: rows(partial + n, 128),
    });
  const first = f.entry.items[0];
  assert.equal(first._pageStart, end);
  assert(first._clipped);
  f.handler = async (req) => {
    assert.equal(req.offset, end);
    assert.equal(req.end_offset, partial);
    return {
      generation: "g1",
      bound: true,
      page_start: end,
      next_offset: partial,
      items: rows(end, 128),
    };
  };
  triggerEarlier(f);
  await flush();
  assert.equal(f.errors.length, 0);
  assert.equal(f.entry.items[0].id, `${end}:0`);
  assert(f.entry.live);
  // Then replay the old end after later appends; it remains byte-for-byte the observed end.
  f.handler = async (req) => {
    assert.equal(req.offset, 0);
    assert.equal(req.end_offset, end);
    return {
      generation: "g1",
      bound: true,
      page_start: 0,
      next_offset: end,
      items: rows(0, 1),
    };
  };
  triggerEarlier(f);
  await flush();
  assert.equal(f.entry.items[0].id, "0:0");
  assert.equal(
    f.root
      .descendants()
      .find(
        (n) =>
          n.attrs.role === "status" &&
          n.children.some((c) => c.textContent === "Retry"),
      ).hidden,
    true,
  );
  assert.equal(
    new Set(f.entry.items.map((i) => i.id)).size,
    f.entry.items.length,
  );
  f.handler = async (req) => ({
    generation: "g1",
    agent: "opencode",
    bound: true,
    next_offset: req.offset,
    items: [],
  });
  f.button("Back to latest").action();
  await flush();
  // A bounded read that fails closed discards stale state and restarts from latest.
  let calls = 0;
  f.handler = async (req) => {
    calls++;
    return req.latest
      ? {
          generation: "g1",
          agent: "opencode",
          bound: true,
          page_start: 0,
          next_offset: end,
          items: rows(0, 1),
        }
      : {
          generation: "g1",
          bound: false,
          reset: true,
          next_offset: 0,
          items: [],
        };
  };
  f.update();
  await flush();
  assert.equal(calls, 2);
  assert.equal(f.entry.items.length, 1);
  assert.equal(f.entry.offset, end);
  assert.equal(f.entry.pages.length, 1);
  f.dispose();
  // Eviction/deadline on the first earlier read must leave a usable escape to a
  // fresh latest boundary, without discarding the current paint until it succeeds.
  const stale = fixture({
    handler: async () => ({
      generation: "g1",
      agent: "opencode",
      bound: true,
      page_start: partial,
      next_offset: end,
      items: rows(partial, 2),
    }),
  });
  await flush();
  const old = stale.entry.items.slice();
  stale.handler = async () => ({
    generation: "g1",
    bound: false,
    reset: true,
    next_offset: 0,
    items: [],
  });
  triggerEarlier(stale);
  await flush();
  assert.deepEqual(stale.entry.items, old);
  assert.equal(stale.entry.live, undefined);
  assert.equal(stale.button("Back to latest").hidden, false);
  stale.handler = async (req) => {
    assert(req.latest);
    assert.equal(req.offset, 0);
    return {
      generation: "g1",
      agent: "opencode",
      bound: true,
      page_start: 100,
      next_offset: end + 1,
      items: rows(100, 2),
    };
  };
  stale.button("Back to latest").action();
  await flush();
  assert.equal(stale.entry.items[0].id, "100:0");
  assert.deepEqual(
    Array.from(stale.entry.pages, (p) => [p.start, p.next]),
    [[100, end + 1]],
  );
  stale.dispose();
  console.log(
    "PASS opaque SQLite tokens: decreasing end-to-partial remembered, clipped replay, immutable old end, live resource reset and expired-history latest recovery",
  );
}
async function recoveryPaint() {
  const E = 5160216417328039,
    P = 2908416603642792;
  const row = (n) => ({
    id: "stable" + n,
    kind: "assistant",
    text: "Row " + n,
  });
  const page = (start, end, items, extra = {}) => ({
    generation: "g1",
    agent: "opencode",
    bound: true,
    page_start: start,
    next_offset: end,
    items,
    ...extra,
  });
  const metadata = (f) =>
    JSON.stringify(
      [
        "pages",
        "offset",
        "generation",
        "agent",
        "bound",
        "loaded",
        "initialized",
        "retainedBytes",
        "lastSuccess",
      ].map((k) => f.entry[k]),
    );
  const unchanged = (f, old, cards, meta) => {
    assert.deepEqual(f.entry.items, old);
    assert.deepEqual(f.find("chat-feed").children, cards);
    assert.equal(metadata(f), meta);
    assert.equal(f.button("Retry").parentElement.hidden, false);
  };
  // Exact independent regressions: unbound latest after live reset, and after expired history.
  for (const origin of [
    "live",
    "history",
    "nested-history",
    "stale-mount",
    "legacy",
  ]) {
    for (const failure of ["unbound", "throw", "null"]) {
      const earlierResponse = (req) => origin === "nested-history" && req.end_offset === P
        ? page(P - 1, P, [row(4)])
        : page(0, 0, [], { bound: false, reset: true });
      const f = fixture({
        capabilities: { chat_tail: true },
        handler: async (req) => req.end_offset !== undefined
          ? earlierResponse(req)
          : page(P, E, [row(5), row(6)]),
      });
      await flush();
      if (origin === "nested-history") {
        f.handler = async () => page(P - 1, P, [row(4)]);
        triggerEarlier(f);
        await flush();
        assert(f.entry.live);
      }
      if (origin === "history" || origin === "nested-history") {
        f.handler = async () => page(0, 0, [], { bound: false, reset: true });
        triggerEarlier(f);
        await flush();
      }
      if (origin === "legacy") {
        f.entry.noTail = true;
        f.state.snapshot.capabilities = {};
      }
      const old = f.entry.items.slice(),
        cards = f.find("chat-feed").children.slice(),
        meta = metadata(f),
        live = f.entry.live;
      let n = 0;
      f.handler = async (req) => {
        if (req.end_offset !== undefined) return earlierResponse(req);
        n++;
        if (
          (origin === "live" || origin === "legacy") &&
          !req.latest &&
          req.offset !== 0
        )
          return page(0, 0, [], { bound: false, reset: true });
        assert.equal(req.offset, 0);
        if (origin !== "legacy") assert(req.latest);
        if (failure === "throw") throw Error("still overloaded");
        return failure === "null"
          ? null
          : page(0, 0, [], { bound: false, reset: false });
      };
      if (origin === "stale-mount") {
        f.entry.lastSuccess = 1;
        f.remount();
      } else if (origin === "history" || origin === "nested-history")
        f.button("Back to latest").action();
      else f.update();
      await flush();
      if (origin === "legacy") {
        assert.equal(n, 1);
        f.button("Retry").action();
        await flush();
      } else assert.equal(n, origin === "live" ? 2 : 1);
      // Remount creates new DOM nodes, but must retain the same transcript and page metadata.
      if (origin === "stale-mount") {
        assert.deepEqual(f.entry.items, old);
        assert.equal(f.entry.offset, E);
      } else unchanged(f, old, cards, meta);
      assert.equal(f.entry.live, live);
      assert.equal(
        f.button("Back to latest").hidden,
        false,
        origin + "/" + failure + " retains latest control",
      );
      // Recovery intent survives remount and every Retry goes straight to a fresh tail.
      if (origin === "history" && failure === "unbound") {
        f.remount();
        await flush();
        assert.deepEqual(f.entry.items, old);
      }
      f.handler = async (req) => {
        if (req.end_offset !== undefined) return earlierResponse(req);
        assert.equal(req.offset, 0);
        assert.equal(req.latest, origin === "legacy" ? undefined : true);
        return page(100, E + 1, [row(100)]);
      };
      f.button("Retry").action();
      await flush();
      assert.deepEqual(
        Array.from(f.entry.items, (x) => x.id),
        ["stable100"],
      );
      assert.deepEqual(
        Array.from(f.entry.pages, (p) => [p.start, p.next]),
        [[100, E + 1]],
      );
      assert.equal(f.entry.offset, E + 1);
      assert.equal(f.entry.live, null);
      assert.equal(f.button("Retry").parentElement.hidden, true);
      f.dispose();
    }
  }
  // A bound empty replacement is authoritative, and new generation data cannot merge old text.
  const empty = fixture({ handler: async () => page(P, E, [row(5)]) });
  await flush();
  empty.handler = async (req) =>
    req.latest
      ? page(0, 0, [], { generation: "g2" })
      : page(0, 0, [], { bound: false, reset: true });
  empty.update();
  await flush();
  assert.equal(empty.entry.items.length, 0);
  assert.equal(empty.entry.generation, "g2");
  assert.equal(
    empty.find("chat-empty").children[0].textContent,
    "Start a conversation",
  );
  empty.dispose();
  console.log(
    "PASS recovery paint: exact live-reset and expired-history unbound regressions; thrown/null failures, nested history, stale remount and legacy retry preserve paint/pages until successful fresh tail; bound empty clears",
  );
}
async function recoveryOwnership() {
  const oldPage = historyPage(200, 230),
    fresh = { ...historyPage(0, 1), generation: "fresh" };
  // An observed A -> B -> A identity cycle cannot revive A's pending response.
  // Note: command_context (MOB-3) and transient cwd / late-hydrating empty->populated
  // metadata (C1) are NOT destructive transcript-wipe triggers; genuine non-empty
  // switches of account_id, profile_id, provider, agent, or groupKey still clear immediately.
  for (const field of [
    "account_id",
    "profile_id",
    "provider",
    "agent",
    "groupKey",
  ]) {
    for (const earlier of [false, true]) {
      const f = fixture({
        session: {
          id: 7,
          state: "Waiting",
          cwd: "/work",
          account_id: "acct-a",
          profile_id: "prof-a",
          provider: "prov-a",
          agent: "claude",
          groupKey: "g-a",
        },
        handler: async () => oldPage,
      });
      await flush();
      const pending = deferred(),
        sess = f.state.sessions.get(7),
        original = sess[field];
      f.handler = () => pending.promise;
      if (earlier) triggerEarlier(f);
      else f.update();
      await flush();
      sess[field] = "other";
      f.update();
      assert.equal(
        f.entry.items.length,
        0,
        field + " identity clears old private paint",
      );
      assert.equal(f.find("chat-feed").children.length, 0);
      sess[field] = original;
      f.update();
      f.handler = async () => fresh;
      pending.resolve(earlier ? historyPage(190, 200) : historyPage(230, 231));
      await flush();
      f.update();
      await flush();
      assert.deepEqual(
        Array.from(f.entry.items, (x) => x.id),
        ["message0"],
      );
      assert.equal(f.entry.generation, "fresh");
      f.dispose();
    }
  }
  // Check a changed identity even when the snapshot update callback has not run yet.
  const silent = fixture({
    session: { id: 7, state: "Waiting", cwd: "/work", account_id: "acct-a" },
    handler: async () => oldPage,
  });
  await flush();
  const stale = deferred();
  silent.handler = () => stale.promise;
  silent.update();
  silent.state.sessions.get(7).account_id = "new";
  stale.resolve(historyPage(230, 231));
  await flush();
  assert.equal(silent.entry.items.length, 0);
  assert.equal(silent.find("chat-feed").children.length, 0);
  silent.dispose();
  // Reconnect epoch/transport changes fence both the initial and second (fresh-tail) await.
  for (const stage of ["live", "tail", "earlier"])
    for (const change of [
      "link",
      "transport",
      "host",
      "session",
      "abort",
      "unmount",
      "navigation",
    ]) {
      const f = fixture({ handler: async () => oldPage });
      await flush();
      const old = f.entry,
        items = old.items.slice(),
        pages = JSON.stringify(old.pages),
        pending = deferred();
      f.handler = (req) =>
        stage === "tail" && !req.latest
          ? Promise.resolve({ ...oldPage, reset: true, items: [] })
          : pending.promise;
      if (stage === "earlier") triggerEarlier(f);
      else f.update();
      await flush();
      if (change === "link") f.state.connection.generation = 1;
      if (change === "transport") f.ctx.transport = {};
      if (change === "host") {
        f.state.chatCache = new Map();
        f.state.drafts = new Map();
      }
      if (change === "session") f.state.sessions.delete(7);
      if (change === "abort") f.ctx.signal = { aborted: true };
      if (change === "unmount") f.dispose();
      if (change === "navigation") f.button("Back to latest").action();
      // Do not allow a deliberately resumed poll to obscure whether this response was rejected.
      f.handler = async () => {
        throw Error("later retry");
      };
      pending.resolve(stage === "earlier" ? historyPage(190, 200) : fresh);
      await flush();
      assert.deepEqual(
        old.items,
        items,
        stage + "/" + change + " discards stale response",
      );
      assert.equal(JSON.stringify(old.pages), pages);
      assert.equal(old.offset, 230);
      f.dispose();
    }
  console.log(
    "PASS recovery ownership: identity changes clear private paint and fence A-B-A/no-update replies; link epoch, transport, host, session, abort, unmount and page navigation fence live/fresh-tail/earlier responses",
  );
}

async function liveQuestionSheet() {
  let question = {
      title: "Choose a way",
      identity: "q1",
      token: "t1",
      enabled: true,
      multiple: false,
      choices: [
        { label: "Keep current flow", checked: null },
        { label: "Change flow", checked: null },
      ],
    },
    replies = [],
    pending = deferred();
  const f = fixture({
    getQuestion: () => question,
    onAnswerQuestion: async (token, selected) => {
      replies.push({ token, selected: Array.from(selected) });
      return pending.promise;
    },
  });
  await flush();
  f.input("keep my chat draft");
  f.setQuestion(question);
  assert.equal(f.find("chat-live-question").hidden, false);
  assert.equal(f.find("chat-input").disabled, true);
  f.submit();
  await flush();
  assert(
    !f.calls.some((c) => c.action === "prompt"),
    "normal composer cannot write into the active native question",
  );
  f.button("Answer question").action();
  const sheet = f.sheets.at(-1),
    nodes = () => sheet.body.descendants(),
    choices = () =>
      nodes().filter((n) => n.className === "question-reply-choice"),
    send = nodes().find((n) => n.className === "primary question-reply-send");
  assert(send.disabled);
  choices()[1].action();
  assert.equal(replies.length, 0, "selecting only creates a local draft");
  assert.equal(choices()[1].attrs["aria-checked"], "true");
  assert(!send.disabled);
  send.action();
  send.action();
  await flush();
  assert.deepEqual(replies, [{ token: "t1", selected: [1] }]);
  assert(send.disabled, "pending reply is not sent twice");
  pending.reject(Error("delivery uncertain"));
  await flush();
  assert.equal(choices()[1].attrs["aria-checked"], "true");
  assert(
    nodes().some((n) => n.textContent === "delivery uncertain"),
    "failure is shown in the sheet without losing selection",
  );
  pending = deferred();
  question = { ...question, token: "t2" };
  f.setQuestion(question);
  send.action();
  await flush();
  assert.equal(replies.at(-1).token, "t2", "retry rechecks the live target");
  pending.resolve();
  await flush();
  assert.equal(f.entry.questionDraft.selected.length, 0);
  assert.equal(f.entry.questionSending, false);
  f.setQuestion(null);
  assert.equal(f.find("chat-input").value, "keep my chat draft");
  assert.equal(f.find("chat-input").disabled, false);
  f.dispose();
  question = {
    ...question,
    identity: "multi",
    multiple: true,
    token: "m1",
    choices: [
      { label: "First", checked: true },
      { label: "Second", checked: false },
    ],
  };
  const multi = fixture({
    getQuestion: () => question,
    onAnswerQuestion: async () => {
      throw Error("must not send");
    },
  });
  await flush();
  multi.setQuestion(question);
  multi.openQuestion();
  const body = multi.sheets.at(-1).body,
    rows = body
      .descendants()
      .filter((n) => n.className === "question-reply-choice");
  assert.equal(rows[0].attrs["aria-checked"], "true");
  rows[1].action();
  assert.deepEqual(Array.from(multi.entry.questionDraft.selected), [0, 1]);
  rows[0].action();
  rows[1].action();
  assert.equal(
    body
      .descendants()
      .find((n) => n.className === "primary question-reply-send").disabled,
    false,
    "native multi-select permits explicit empty submission",
  );
  assert(
    multi.entry.questionDraft.changed,
    "cleared selections still pin the draft",
  );
  rows[0].action();
  rows[1].action();
  multi.openQuestion();
  assert.deepEqual(
    Array.from(multi.entry.questionDraft.selected),
    [0, 1],
    "closing/reopening retains the local multi-select draft",
  );
  multi.setQuestion(null);
  assert.deepEqual(
    Array.from(multi.entry.questionDraft.selected),
    [0, 1],
    "disconnect retains the draft",
  );
  multi.setQuestion(question);
  const active = multi.sheets.at(-1).body,
    submit = active
      .descendants()
      .find((n) => n.className === "primary question-reply-send");
  question = { ...question, identity: "new", token: "m2" };
  multi.setQuestion(question);
  assert(submit.disabled);
  assert(
    active
      .descendants()
      .some((n) => String(n.textContent).includes("question changed")),
  );
  multi.setQuestion(null, { settled: true });
  assert.equal(
    multi.entry.questionDraft,
    null,
    "completed questions release drafts/cache/update pins",
  );
  multi.dispose();
  // Inline transcript question card matching liveQuestion: opens automatically and 1-tap option immediately proceeds.
  const inlineReplies = [];
  let inlineLive = {
    identity: "capture-q",
    token: "cap-1",
    title: "지금 찍을까요?",
    enabled: true,
    multiple: false,
    choices: [
      {
        label:
          "지금 찍어 (Recommended) 10초쯤 기다려 주시면 설정 열기, 시스템 순서로 찍어 둡니다",
        checked: null,
      },
      {
        label: "찍지 마 글 초안만 쓰고 캡처는 하지 않습니다",
        checked: null,
      },
      { label: "Type something.", checked: null },
      { label: "Chat about this", checked: null },
    ],
  };
  const inline = fixture({
    getQuestion: () => inlineLive,
    onAnswerQuestion: async (token, selected) => {
      inlineReplies.push({ token, selected: Array.from(selected) });
    },
  });
  await flush();
  await inline.poll({
    generation: "g-inline",
    items: [
      {
        id: "q-old",
        kind: "question",
        title: "이전",
        text: "Old question",
        multi_select: false,
        options: [{ label: "Run" }, { label: "Skip" }],
      },
      { id: "a-mid", kind: "assistant", text: "계속합니다." },
      {
        id: "q-cap",
        kind: "question",
        title: "캡처",
        text: "지금 찍을까요?",
        multi_select: false,
        options: [
          {
            label: "지금 찍어 (Recommended)",
            description: "10초쯤 기다려 주시면 설정 열기, 시스템 순서로 찍어 둡니다",
          },
          {
            label: "찍지 마",
            description: "글 초안만 쓰고 캡처는 하지 않습니다",
          },
        ],
      },
    ],
    next_offset: 10,
    bound: true,
  });
  inline.setQuestion(inlineLive);
  const qCards = inline.root
    .descendants()
    .filter((n) => n.className === "chat-card chat-question");
  assert.equal(qCards[0].dataset.liveQuestion, "false");
  assert.equal(qCards[1].dataset.liveQuestion, "true");
  assert.equal(qCards[1].children[0].open, true);
  assert.equal(
    inline.find("chat-live-question").hidden,
    true,
    "matched inline question card suppresses duplicate bottom banner while following",
  );
  inline.button("찍지 마 — 글 초안만 쓰고 캡처는 하지 않습니다").action();
  await flush();
  assert.deepEqual(inlineReplies, [{ token: "cap-1", selected: [1] }]);
  inlineLive = null;
  inline.setQuestion(null, { settled: true });
  await flush();
  assert.equal(qCards[1].dataset.liveQuestion, "false");
  assert.equal(qCards[1].children[0].open, false);
  inline.dispose();
  console.log(
    "PASS A+B current-question card/sheet: local selection, inline 1-tap proceed, disabled composer preserves its draft, duplicate send, failed-send retention, fresh retry token, multi-select/reopen, changed-question gate",
  );
}


async function workRunCoalescing() {
  const ko = fixture({ lang: "ko" });
  await flush();
  await ko.poll({
    generation: "g1",
    agent: "claude",
    bound: true,
    next_offset: 8,
    items: [
      { id: "u1", kind: "user", text: "리뷰해줘" },
      { id: "r1", kind: "reasoning", text: "파일 구조를 먼저 살핀다" },
      {
        id: "c1",
        kind: "tool_call",
        tool_id: "t1",
        tool_name: "Read",
        file_path: "/work/src/lib.rs",
        text: "/work/src/lib.rs",
      },
      { id: "o1", kind: "tool_result", tool_id: "t1", text: "pub fn run() {}" },
      { id: "r2", kind: "reasoning", text: "테스트를 실행해 확인한다" },
      {
        id: "c2",
        kind: "tool_call",
        tool_id: "t2",
        tool_name: "Bash",
        title: "cargo nextest",
        text: "cargo nextest run",
      },
      { id: "o2", kind: "tool_result", tool_id: "t2", text: "1 passed" },
      { id: "a1", kind: "assistant", text: "검토를 마쳤습니다." },
    ],
  });
  const koFeed = ko.find("chat-feed"),
    koRuns = ko.root
      .descendants()
      .filter((n) => n.className === "chat-tool-run");
  assert.equal(
    koRuns.length,
    1,
    "interleaved reasoning and tool items coalesce into one work run",
  );
  assert.deepEqual(
    koFeed.children.map((n) => n.className),
    ["chat-card chat-user", "chat-tool-run", "chat-card chat-assistant"],
  );
  const koRun = koRuns[0];
  assert.equal(koRun.open, false, "coalesced work run defaults closed");
  assert.equal(
    koRun.children[0].textContent,
    "파일 1개 확인 · 명령 1번 실행 · cargo nextest",
  );
  koRun.open = true;
  koRun.dispatchEvent(new Event("toggle"));
  assert.deepEqual(
    koRun.children[1].children.map((n) => n.className),
    [
      "chat-card chat-reasoning",
      "chat-tool-pair",
      "chat-card chat-reasoning",
      "chat-tool-pair",
    ],
  );
  assert.deepEqual(
    koRun.children[1].children[1].children.map((n) => n.className),
    ["chat-card chat-tool_call", "chat-card chat-tool_result"],
  );
  assert.deepEqual(
    koRun.children[1].children[1].children.map((n) => n.children[0].className),
    ["chat-tool-call", "chat-tool-result"],
  );
  assert.deepEqual(
    koRun.children[1].children[3].children.map((n) => n.className),
    ["chat-card chat-tool_call", "chat-card chat-tool_result"],
  );
  ko.dispose();

  const thoughtsKo = fixture({ lang: "ko" });
  await flush();
  await thoughtsKo.poll({
    generation: "g1",
    bound: true,
    next_offset: 2,
    items: [
      { id: "tk1", kind: "reasoning", text: "첫 번째 가설 점검\n세부 내용" },
      { id: "tk2", kind: "reasoning", text: "두 번째 경계 조건 확인\n세부 내용" },
    ],
  });
  const thoughtRun = thoughtsKo.find("chat-tool-run");
  assert(thoughtRun, "two contiguous reasoning items coalesce into a work run");
  assert.equal(thoughtRun.open, false);
  assert.equal(
    thoughtRun.children[0].textContent,
    "생각 2회 · 두 번째 경계 조건 확인",
  );
  thoughtsKo.dispose();

  const orphanEn = fixture({ lang: "en" });
  await flush();
  await orphanEn.poll({
    generation: "g1",
    bound: true,
    next_offset: 1,
    items: [
      { id: "or1", kind: "tool_result", text: "\n  orphan stdout line\nmore" },
    ],
  });
  assert.equal(
    orphanEn.find("chat-tool-run").children[0].textContent,
    "Tool activity · orphan stdout line",
  );
  orphanEn.dispose();

  const stream = fixture({ lang: "en" });
  await flush();
  await stream.poll({
    generation: "g1",
    bound: true,
    page_start: 0,
    next_offset: 1,
    items: [{ id: "sr1", kind: "reasoning", text: "Checking config" }],
  });
  const streamFeed = stream.find("chat-feed");
  assert.deepEqual(
    streamFeed.children.map((n) => n.className),
    ["chat-card chat-reasoning"],
  );
  assert.equal(stream.find("chat-tool-run"), undefined);
  await stream.poll({
    generation: "g1",
    bound: true,
    page_start: 1,
    next_offset: 3,
    items: [
      {
        id: "sc1",
        kind: "tool_call",
        tool_id: "st1",
        tool_name: "Read",
        file_path: "/work/cfg.toml",
        text: "/work/cfg.toml",
      },
      { id: "so1", kind: "tool_result", tool_id: "st1", text: "ok" },
    ],
  });
  assert.deepEqual(
    streamFeed.children.map((n) => n.className),
    ["chat-tool-run"],
    "streaming tool delta promotes preceding solo reasoning into one closed work run",
  );
  const promoted = streamFeed.children[0];
  assert.equal(promoted.open, false);
  assert.equal(
    promoted.children[0].textContent,
    "Read 1 file · Thought 1 time · /work/cfg.toml",
  );
  assert.deepEqual(
    promoted.children[1].children.map((n) => n.className),
    ["chat-card chat-reasoning", "chat-tool-pair"],
  );
  await stream.poll({
    generation: "g1",
    bound: true,
    page_start: 3,
    next_offset: 5,
    items: [
      { id: "sa1", kind: "assistant", text: "Config looks valid." },
      { id: "sr2", kind: "reasoning", text: "Standalone follow-up thought" },
    ],
  });
  assert.deepEqual(
    streamFeed.children.map((n) => n.className),
    [
      "chat-tool-run",
      "chat-card chat-assistant",
      "chat-card chat-reasoning",
    ],
  );
  stream.dispose();

  const paged = fixture({
    lang: "en",
    handler: async (req) =>
      req.end_offset !== undefined
        ? {
            generation: "g1",
            agent: "claude",
            bound: true,
            page_start: 0,
            next_offset: 100,
            items: [
              { id: "u0", kind: "user", text: "Check project" },
              {
                id: "c1",
                kind: "tool_call",
                tool_id: "p1",
                tool_name: "Read",
                file_path: "/work/first.rs",
                text: "/work/first.rs",
              },
              { id: "o1", kind: "tool_result", tool_id: "p1", text: "fn a()" },
            ],
          }
        : {
            generation: "g1",
            agent: "claude",
            bound: true,
            page_start: 100,
            next_offset: 200,
            items: [
              {
                id: "c2",
                kind: "tool_call",
                tool_id: "p2",
                tool_name: "Bash",
                title: "step 2",
                text: "echo 2",
              },
              { id: "o2", kind: "tool_result", tool_id: "p2", text: "2" },
              { id: "a2", kind: "assistant", text: "Reply 1" },
              { id: "a3", kind: "assistant", text: "Reply 2" },
              { id: "a4", kind: "assistant", text: "Reply 3" },
            ],
          },
  });
  await flush();
  const pagedFeed = paged.find("chat-feed"),
    openRun = paged.find("chat-tool-run");
  openRun.open = true;
  openRun.dispatchEvent(new Event("toggle"));
  const holdEarlier = deferred();
  paged.handler = (req) =>
    req.end_offset !== undefined
      ? holdEarlier.promise
      : Promise.resolve({
          generation: "g1",
          bound: true,
          page_start: 200,
          next_offset: 200,
          items: [],
        });
  scroll(pagedFeed, 200);
  scroll(pagedFeed, 25);
  await flush();
  const anchorOffset = openRun.offsetTop - pagedFeed.scrollTop;
  holdEarlier.resolve({
    generation: "g1",
    agent: "claude",
    bound: true,
    page_start: 0,
    next_offset: 100,
    items: [
      { id: "u0", kind: "user", text: "Check project" },
      {
        id: "c1",
        kind: "tool_call",
        tool_id: "p1",
        tool_name: "Read",
        file_path: "/work/first.rs",
        text: "/work/first.rs",
      },
      { id: "o1", kind: "tool_result", tool_id: "p1", text: "fn a()" },
    ],
  });
  await flush();
  assert.equal(
    pagedFeed.children[1],
    openRun,
    "loadEarlier prepend into an open work run keeps the exact details DOM node",
  );
  assert.equal(openRun.open, true, "open state survives loadEarlier prepend");
  assert.equal(
    openRun.offsetTop - pagedFeed.scrollTop,
    anchorOffset,
    "readerAnchor keeps the open work run pinned in viewport across prepend",
  );
  assert.equal(
    openRun.children[0].textContent,
    "Read 1 file · Ran 1 command · step 2",
  );
  assert.equal(openRun.children[1].children.length, 2);
  paged.remount();
  assert.equal(
    paged.find("chat-tool-run").open,
    true,
    "migrated disclosure key survives remount after loadEarlier",
  );
  paged.dispose();

  const trimmed = fixture({ lang: "en" });
  await flush();
  await trimmed.poll({
    generation: "g1",
    bound: true,
    page_start: 0,
    next_offset: 1000,
    items: [
      { id: "tc0", kind: "tool_call", tool_name: "Read", file_path: "a.rs" },
      { id: "tc1", kind: "tool_call", tool_name: "Read", file_path: "b.rs" },
      ...Array.from({ length: 998 }, (_, i) => ({
        id: `ta${i}`,
        kind: "assistant",
        text: `Msg ${i}`,
      })),
    ],
  });
  const trimRun = trimmed.find("chat-tool-run");
  trimRun.open = true;
  trimRun.dispatchEvent(new Event("toggle"));
  await trimmed.poll({
    generation: "g1",
    bound: true,
    page_start: 1000,
    next_offset: 1001,
    items: [{ id: "ta998", kind: "assistant", text: "Msg 998" }],
  });
  assert.equal(
    trimmed.find("chat-tool-run"),
    trimRun,
    "front trim across MAX_RENDERED_ITEMS preserves the surviving work run DOM node",
  );
  assert.equal(trimRun.open, true);
  assert.equal(trimRun.children[0].textContent, "Read 1 file · b.rs");
  trimmed.dispose();

  const boundaries = fixture({ lang: "en" });
  await flush();
  await boundaries.poll({
    generation: "g1",
    bound: true,
    next_offset: 8,
    items: [
      { id: "br0", kind: "reasoning", text: "Solo thought" },
      { id: "ba1", kind: "assistant", text: "Interim message\nSecond line" },
      { id: "bc1", kind: "tool_call", tool_name: "Read", file_path: "x.rs" },
      {
        id: "bq1",
        kind: "question",
        text: "Proceed?",
        options: [{ label: "Yes" }],
      },
      { id: "bc2", kind: "tool_call", tool_name: "Bash", text: "ls" },
      { id: "bp1", kind: "permission", title: "Allow write", text: "Write y" },
      { id: "br2", kind: "reasoning", text: "Preparing edit" },
      { id: "bc3", kind: "tool_call", tool_name: "Edit", file_path: "y.rs" },
    ],
  });
  assert.deepEqual(
    boundaries.find("chat-feed").children.map((n) => n.className),
    [
      "chat-card chat-reasoning",
      "chat-card chat-assistant",
      "chat-tool-run",
      "chat-card chat-question",
      "chat-tool-run",
      "chat-card chat-permission",
      "chat-tool-run",
    ],
    "solo reasoning stays top-level and question/permission items break runs",
  );
  assert.equal(boundaries.find("chat-reasoning").tag, "details");
  boundaries.dispose();

  const css = fs.readFileSync(
    path.join(__dirname, "../src/mobile/assets/app.css"),
    "utf8",
  );
  assert(
    css.includes(
      ".chat-tool-run{border:0;border-radius:0;color:var(--muted-foreground);background:transparent;padding:0}",
    ),
    "work run container is borderless",
  );
  assert(
    css.includes(
      ".chat-tool-items{display:flex;flex-direction:column;gap:2px;margin-left:7px;margin-top:2px;padding:0 0 0 13px;border-left:1px solid var(--border)}",
    ),
    "work run items use Orca 1px left vertical guide line",
  );
  assert(
    css.includes(
      ".chat-tool-items>:is(.chat-card,.chat-tool-pair){border:0;border-radius:0;padding:2px 0;background:transparent}",
    ),
    "work run items drop heavy row dividers",
  );
  assert(
    css.includes(
      ".chat-tool-pair{display:flex;flex-direction:column;gap:2px;min-width:0}",
    ),
  );
  assert(
    css.includes(
      ".chat-tool-pair>.chat-card{border:0;border-radius:0;padding:0;background:transparent}",
    ),
    "paired tool cards strip nested card borders",
  );
  assert(
    css.includes(
      "#mobile-app :is(button,summary){min-width:var(--touch-target);min-height:var(--touch-target)}",
    ),
    "44px touch target floor remains intact",
  );
  console.log(
    "PASS work-run coalescing: interleaved thoughts/tools, streaming promotion, loadEarlier/trim DOM & anchor retention, question/permission boundaries and borderless guide-line CSS",
  );
}

async function codeBlockHeaderWrapAndCopy() {
  const icon = (name) => {
    const svg = new Element("svg"),
      p = new Element("path");
    p.setAttribute("d", name === "check" ? "M20 6 9 17l-5-5" : "");
    svg.append(p);
    return svg;
  };
  const f = fixture({ icon });
  await flush();
  assert.equal(f.M.chat.fenceLang("ts"), "TypeScript");
  assert.equal(f.M.chat.fenceLang("tsx"), "TSX");
  assert.equal(f.M.chat.fenceLang("js"), "JavaScript");
  assert.equal(f.M.chat.fenceLang("py"), "Python");
  assert.equal(f.M.chat.fenceLang("rs"), "Rust");
  assert.equal(f.M.chat.fenceLang("rust"), "Rust");
  assert.equal(f.M.chat.fenceLang("sh"), "Bash");
  assert.equal(f.M.chat.fenceLang("bash"), "Bash");
  assert.equal(f.M.chat.fenceLang("yml"), "YAML");
  assert.equal(f.M.chat.fenceLang("yaml"), "YAML");
  assert.equal(f.M.chat.fenceLang("md"), "Markdown");
  assert.equal(
    f.M.chat.fenceLang('  TypeScript\u0007 title="app.ts" {1,3}'),
    "TypeScript",
  );
  assert.equal(f.M.chat.fenceLang(""), "Code");
  assert.equal(f.M.chat.fenceLang("   \u001b\u0000 "), "Code");
  assert.deepEqual(
    Array.from(
      f.M.chat.parseRichBlocks(
        '서론\n````md\n```rust\nlet x = 1;\n```\n````\nuse ```inline``` safely\n~~~sh\nprintf "streaming"',
      ),
      (b) => ({ ...b }),
    ),
    [
      { kind: "prose", text: "서론" },
      {
        kind: "code",
        lang: "Markdown",
        code: "```rust\nlet x = 1;\n```",
        blockIndex: 0,
      },
      { kind: "prose", text: "use ```inline``` safely" },
      {
        kind: "code",
        lang: "Bash",
        code: 'printf "streaming"',
        blockIndex: 1,
      },
    ],
  );

  const baseBlocks =
    '안내 문장\n```rs\nfn first() -> i32 { 1 }\n```\n중간 설명\n```TypeScript title="app.ts"\nexport const answer = 42;\n```\n```\nplain snippet\n```\n```py\nprint("part 1")';
  await f.poll({
    generation: "g1",
    agent: "claude",
    bound: true,
    next_offset: 1,
    items: [{ id: "m1", kind: "assistant", text: baseBlocks }],
  });
  const wraps = () =>
    f.root.descendants().filter((n) => n.className === "chat-code-wrap");
  assert.equal(wraps().length, 4);
  for (const wrap of wraps()) {
    assert.equal(wrap.children[0].className, "chat-code-head");
    assert.equal(wrap.children[0].children[0].className, "chat-code-lang");
    assert.equal(wrap.children[0].children[1].className, "chat-code-actions");
    assert.equal(
      wrap.children[0].children[1].children[0].className,
      "chat-code-wrap-btn",
    );
    assert.equal(
      wrap.children[0].children[1].children[1].className,
      "chat-code-copy",
    );
    assert.equal(wrap.children[1].tag, "pre");
    assert.equal(wrap.children[1].className, "chat-code");
    assert.equal(wrap.children[1].children[0].tag, "code");
  }
  assert.deepEqual(
    wraps().map((w) => w.children[0].children[0].textContent),
    ["Rust", "TypeScript", "Code", "Python"],
  );
  const wrapBtns = () =>
    wraps().map((w) => w.children[0].children[1].children[0]);
  const copyBtns = () =>
    wraps().map((w) => w.children[0].children[1].children[1]);
  assert.deepEqual(
    copyBtns().map((b) => b.textContent),
    ["Copy", "Copy", "Copy", "Copy"],
  );
  assert.equal(wrapBtns()[1].attrs["aria-pressed"], "false");
  assert.equal(wrapBtns()[1].attrs["aria-label"], "Wrap lines");
  assert.equal(wraps()[1].children[1].dataset.wrapped, undefined);

  // Toggle line-wrap on block 1 and verify disclosure + data-wrapped persist across streaming & non-incremental polls.
  wrapBtns()[1].click();
  assert.equal(wrapBtns()[1].attrs["aria-pressed"], "true");
  assert.equal(wrapBtns()[1].attrs["aria-label"], "Disable line wrap");
  assert.equal(wraps()[1].children[1].dataset.wrapped, "true");
  assert.equal(f.entry.disclosures.get("code-wrap:g1:m1:1"), true);

  const timersBefore = new Set(f.timers.keys());
  copyBtns()[1].click();
  await flush();
  assert.equal(
    f.copied.at(-1),
    "export const answer = 42;",
    "clicking individual code copy copies only that block's code",
  );
  assert.equal(copyBtns()[1].dataset.copied, "true");
  assert.equal(copyBtns()[1].textContent, "Copied");
  assert.equal(copyBtns()[1].attrs["aria-label"], "Copied");
  assert(
    copyBtns()[1].descendants().some((n) => n.tag === "svg"),
    "copied state renders check SVG mark",
  );
  assert.equal(copyBtns()[0].dataset.copied, undefined);
  const addedTimers = [...f.timers.entries()].filter(
    ([id]) => !timersBefore.has(id),
  );
  assert.equal(addedTimers.length, 1);
  assert.equal(addedTimers[0][1].ms, 1500);

  // Streaming incremental update + same-generation reset both preserve Copied and code-wrap by blockIndex.
  await f.poll({
    generation: "g1",
    agent: "claude",
    bound: true,
    next_offset: 2,
    items: [
      {
        id: "m1",
        kind: "assistant",
        text: baseBlocks + '\nprint("part 2")',
      },
    ],
  });
  assert.equal(copyBtns()[1].dataset.copied, "true");
  assert.equal(wrapBtns()[1].attrs["aria-pressed"], "true");
  assert.equal(wraps()[1].children[1].dataset.wrapped, "true");

  await f.poll({
    generation: "g1",
    agent: "claude",
    bound: true,
    reset: true,
    next_offset: 3,
    items: [
      {
        id: "m1",
        kind: "assistant",
        text: baseBlocks + '\nprint("part 2")\n```\n완료',
      },
    ],
  });
  assert.equal(
    copyBtns()[1].dataset.copied,
    "true",
    "same-generation streaming reset preserves Copied state by blockIndex",
  );
  assert.equal(
    wraps()[1].children[1].dataset.wrapped,
    "true",
    "same-generation streaming reset preserves line-wrap disclosure by blockIndex",
  );

  // Non-incremental tail refresh keeps code-wrap disclosure in entry.disclosures.
  f.setVisible(false);
  f.setVisible(true);
  await f.poll({
    generation: "g1",
    agent: "claude",
    bound: true,
    next_offset: 4,
    items: [
      {
        id: "m1",
        kind: "assistant",
        text: baseBlocks + '\nprint("part 2")\n```\n완료',
      },
      { id: "m2", kind: "assistant", text: "trailing reply" },
    ],
  });
  assert.equal(f.entry.disclosures.get("code-wrap:g1:m1:1"), true);

  // Expiring the 1.5s timer reverts the post-stream live button in place.
  const [copyTimerId, copyTimerFn] = addedTimers[0];
  f.timers.delete(copyTimerId);
  copyTimerFn();
  assert.equal(copyBtns()[1].dataset.copied, undefined);
  assert.equal(copyBtns()[1].textContent, "Copy");
  assert.equal(copyBtns()[1].attrs["aria-label"], "Copy");
  assert.equal(copyBtns()[1].children.length, 0);
  f.dispose();

  const ko = fixture({ lang: "ko", icon });
  await flush();
  await ko.poll({
    generation: "g-ko",
    agent: "claude",
    bound: true,
    next_offset: 1,
    items: [{ id: "k1", kind: "assistant", text: "```\necho 안녕\n```" }],
  });
  const koLang = ko.find("chat-code-lang"),
    koWrapBtn = ko.find("chat-code-wrap-btn"),
    koBtn = ko.find("chat-code-copy");
  assert.equal(koLang.textContent, "코드");
  assert.equal(koWrapBtn.attrs["aria-label"], "줄 바꿈 켜기");
  koWrapBtn.click();
  assert.equal(koWrapBtn.attrs["aria-label"], "줄 바꿈 끄기");
  assert.equal(koBtn.textContent, "복사");
  koBtn.click();
  await flush();
  assert.equal(ko.copied.at(-1), "echo 안녕");
  assert.equal(koBtn.dataset.copied, "true");
  assert.equal(koBtn.textContent, "복사됨");
  ko.dispose();
  console.log(
    "PASS mobile code block normalization, wrap toggle, individual copy, and streaming-preserved 1.5s Copied feedback",
  );
}

async function messageRowsFoldingAndReasoning() {
  const short8Lines = Array.from({ length: 8 }, (_, i) => `line ${i + 1}`).join(
      "\n",
    ),
    long9Lines = Array.from({ length: 9 }, (_, i) => `line ${i + 1}`).join("\n"),
    exact600 = "a".repeat(600),
    over601 = "a".repeat(601);
  const f = fixture({ lang: "en" });
  await flush();
  await f.poll({
    generation: "g-rows",
    agent: "claude",
    bound: true,
    next_offset: 6,
    items: [
      { id: "u-short", kind: "user", text: short8Lines },
      { id: "u-exact", kind: "user", text: exact600 },
      { id: "u-9lines", kind: "user", text: long9Lines },
      { id: "u-601", kind: "user", text: over601 },
      {
        id: "r-1",
        kind: "reasoning",
        text: "Thinking step one",
        status: "completed",
      },
      { id: "a-1", kind: "assistant", text: "Done." },
    ],
  });

  // User & assistant rows never emit <header class="chat-role"> in DOM.
  assert.equal(
    f.root.descendants().filter((n) => n.className === "chat-role").length,
    0,
    "user and assistant cards emit no chat-role header in DOM",
  );
  const userCards = f.root
    .descendants()
    .filter((n) => n.className === "chat-card chat-user");
  assert.equal(userCards.length, 4);
  for (const card of userCards) {
    assert.equal(card.children[0].className, "chat-user-bubble");
    assert.equal(card.children[1].className, "chat-meta");
  }
  assert.equal(
    userCards[0].descendants().some((n) => n.className === "chat-user-fold"),
    false,
    "8-line user prompt is not folded",
  );
  assert.equal(
    userCards[1].descendants().some((n) => n.className === "chat-user-fold"),
    false,
    "600-char user prompt is not folded",
  );
  const fold9 = userCards[2]
      .descendants()
      .find((n) => n.className === "chat-user-fold"),
    toggle9 = userCards[2]
      .descendants()
      .find((n) => n.className === "ghost small chat-user-fold-toggle"),
    fold601 = userCards[3]
      .descendants()
      .find((n) => n.className === "chat-user-fold"),
    toggle601 = userCards[3]
      .descendants()
      .find((n) => n.className === "ghost small chat-user-fold-toggle");
  assert(fold9 && toggle9, "9-line user prompt folds");
  assert(fold601 && toggle601, "601-char user prompt folds");
  assert.equal(fold9.dataset.folded, "true");
  assert.equal(toggle9.textContent, "Show full message");
  assert.equal(toggle9.attrs["aria-expanded"], "false");
  toggle9.click();
  assert.equal(fold9.dataset.folded, "false");
  assert.equal(toggle9.textContent, "Show less");
  assert.equal(toggle9.attrs["aria-expanded"], "true");
  assert.equal(f.entry.disclosures.get("user:g-rows:u-9lines"), true);

  // Non-incremental update keeps user fold disclosure.
  await f.poll({
    generation: "g-rows",
    agent: "claude",
    bound: true,
    reset: true,
    next_offset: 7,
    items: [
      { id: "u-9lines", kind: "user", text: long9Lines },
      {
        id: "r-1",
        kind: "reasoning",
        text: "Thinking step one",
        status: "completed",
      },
      { id: "a-2", kind: "assistant", text: "Follow-up" },
    ],
  });
  const toggleAfter = f.find("ghost small chat-user-fold-toggle"),
    foldAfter = f.find("chat-user-fold");
  assert.equal(foldAfter.dataset.folded, "false");
  assert.equal(toggleAfter.textContent, "Show less");

  // Reasoning single-line disclosure (brain SVG + Thought/Reasoning + chevron) + 22px indented body.
  const reasonCard = f.find("chat-card chat-reasoning"),
    reasonDetails = f.find("chat-reasoning");
  assert(reasonCard && reasonDetails && reasonDetails.tag === "details");
  assert.equal(reasonDetails.children.length, 1);
  assert.equal(
    reasonDetails.children[0].children[0].className,
    "chat-reasoning-icon",
  );
  assert(
    reasonDetails.children[0].children[0]
      .descendants()
      .some((n) => n.tag === "svg"),
  );
  assert.equal(
    reasonDetails.children[0].children[1].className,
    "chat-reasoning-headline",
  );
  assert.equal(reasonDetails.children[0].children[1].textContent, "Thought");
  assert.equal(
    reasonDetails.children[0].children[2].className,
    "chat-reasoning-caret",
  );
  reasonDetails.open = true;
  reasonDetails.dispatchEvent(new Event("toggle"));
  assert.equal(reasonDetails.children.length, 2);
  assert.equal(reasonDetails.children[1].className, "chat-reasoning-body");
  f.dispose();

  // Korean labels and optimistic "Sending…" status.
  const sending = deferred();
  const ko = fixture({
    lang: "ko",
    handler: async (req) =>
      req.action === "prompt"
        ? sending.promise
        : { generation: "g-k", agent: "claude", bound: true, items: [], next_offset: 0 },
  });
  await flush();
  ko.input("가".repeat(601));
  ko.submit();
  const opt = ko.find("chat-card chat-user chat-optimistic");
  assert.equal(opt.dataset.phase, "sending");
  assert.equal(
    opt.descendants().find((n) => n.className === "chat-optimistic-status")
      ?.textContent,
    "전송 중…",
  );
  assert.equal(
    opt.descendants().find((n) => n.className === "ghost small chat-user-fold-toggle")
      ?.textContent,
    "전체 메시지 보기",
  );
  sending.resolve({ sent: true });
  await flush();
  assert.equal(opt.dataset.phase, "accepted");
  assert.equal(
    opt.descendants().find((n) => n.className === "chat-optimistic-status"),
    undefined,
  );
  ko.dispose();
  console.log(
    "PASS Orca message rows: no role headers, intrinsic bubble folding, Sending… status, and quiet reasoning disclosure",
  );
}

async function workRunProgressElapsedAndPreamble() {
  // 1) Preamble folding (pre-run & mid-run <=160 scalar single-line) + Korean 160/161 boundary + final answer preservation.
  const exact160Ko = "가".repeat(160),
    over161Ko = "가".repeat(161);
  const foldKo = fixture({ lang: "ko" });
  await flush();
  await foldKo.poll({
    generation: "g1",
    agent: "claude",
    bound: true,
    next_offset: 8,
    items: [
      { id: "fu1", kind: "user", text: "확인해서 고쳐줘" },
      {
        id: "fp0",
        kind: "assistant",
        text: "먼저 관련 파일을 읽고 확인하겠습니다.",
        at: "2026-11-16T00:00:00Z",
      },
      {
        id: "fc1",
        kind: "tool_call",
        tool_id: "ft1",
        tool_name: "Read",
        title: "Read chat.js",
        at: "2026-11-16T00:00:01Z",
      },
      {
        id: "fr1",
        kind: "tool_result",
        tool_id: "ft1",
        text: "function renderItems() {}",
        at: "2026-11-16T00:00:05Z",
      },
      {
        id: "fp1",
        kind: "assistant",
        text: exact160Ko,
        at: "2026-11-16T00:00:06Z",
      },
      {
        id: "fc2",
        kind: "tool_call",
        tool_id: "ft2",
        tool_name: "Edit",
        title: "Edit chat.js",
        at: "2026-11-16T00:00:07Z",
      },
      {
        id: "fr2",
        kind: "tool_result",
        tool_id: "ft2",
        text: "updated",
        at: "2026-11-16T00:00:12Z",
      },
      {
        id: "ff1",
        kind: "assistant",
        text: "모든 수정과 검증을 완료했습니다.",
        at: "2026-11-16T00:00:13Z",
      },
    ],
  });
  const foldFeed = foldKo.find("chat-feed");
  assert.deepEqual(
    foldFeed.children.map((n) => n.className),
    ["chat-card chat-user", "chat-tool-run", "chat-card chat-assistant"],
    "short pre-run and mid-run preambles fold into one work run while final answer stays a body card",
  );
  const foldedRun = foldFeed.children[1],
    finalCard = foldFeed.children[2];
  assert.equal(foldedRun.dataset.active, undefined);
  assert.equal(foldedRun.dataset.elapsed, "12초");
  assert.equal(
    foldedRun.children[0].textContent,
    "파일 1개 확인 · 파일 1개 수정 · Edit chat.js · 12초",
  );
  assert.deepEqual(
    foldedRun.children[1].children.map((n) => n.className),
    [
      "chat-card chat-work-note",
      "chat-tool-pair",
      "chat-card chat-work-note",
      "chat-tool-pair",
    ],
  );
  assert.equal(foldedRun.children[1].children[0].children[0].textContent, "메모");
  assert.equal(
    foldedRun.children[1].children[0].children[1].textContent,
    "먼저 관련 파일을 읽고 확인하겠습니다.",
  );
  assert.equal(
    foldedRun.children[1].children[2].children[1].textContent,
    exact160Ko,
  );
  // ToolLine rows render inline icon + muted verb + target without badge pills.
  const firstToolHead =
    foldedRun.children[1].children[1].children[0].children[0].children[0];
  assert.equal(firstToolHead.children[0].className, "chat-tool-icon");
  assert.equal(firstToolHead.children[1].className, "chat-tool-verb");
  assert.equal(firstToolHead.children[1].textContent, "확인");
  assert.equal(firstToolHead.children[2].className, "chat-tool-title");
  assert.equal(
    firstToolHead.descendants().some((n) => n.className === "badge"),
    false,
  );
  assert(
    finalCard.descendants().some((n) => n.className === "chat-md"),
    "final assistant card retains full chat-md body tone",
  );
  foldKo.dispose();

  // 2) Reject folding for 161-scalar Korean, multiline, code fence, or markdown block starters.
  const unfold = fixture({ lang: "en" });
  await flush();
  await unfold.poll({
    generation: "g1",
    bound: true,
    next_offset: 9,
    items: [
      { id: "na1", kind: "assistant", text: over161Ko },
      { id: "nc1", kind: "tool_call", tool_name: "Read", file_path: "a.rs" },
      { id: "na2", kind: "assistant", text: "Check ```js\nx\n``` next" },
      { id: "nc2", kind: "tool_call", tool_name: "Read", file_path: "b.rs" },
      { id: "na3", kind: "assistant", text: "- bullet list item" },
      { id: "nc3", kind: "tool_call", tool_name: "Read", file_path: "c.rs" },
      { id: "na4", kind: "assistant", text: "# Heading block" },
      { id: "nc4", kind: "tool_call", tool_name: "Read", file_path: "d.rs" },
      { id: "na5", kind: "assistant", text: "1. Numbered step" },
    ],
  });
  assert.deepEqual(
    unfold.find("chat-feed").children.map((n) => n.className),
    [
      "chat-card chat-assistant",
      "chat-tool-run",
      "chat-card chat-assistant",
      "chat-tool-run",
      "chat-card chat-assistant",
      "chat-tool-run",
      "chat-card chat-assistant",
      "chat-tool-run",
      "chat-card chat-assistant",
    ],
    "161-char Korean, codefence, bullet, heading, and trailing solo assistant remain top-level cards",
  );
  unfold.dispose();

  // 3) Live streaming: short preamble promotes when tool arrives, active Working header shows m/n + current tool title,
  //    and completion shows 1m 04s elapsed (or omits elapsed when timestamps are missing/invalid/<1s).
  let nowMs = Date.parse("2026-11-16T01:00:00Z");
  class FakeDate extends Date {
    static now() {
      return nowMs;
    }
  }
  const live = fixture({ lang: "en", Date: FakeDate });
  live.state.sessions.get(7).state = "Working";
  await flush();
  await live.poll({
    generation: "g1",
    bound: true,
    page_start: 0,
    next_offset: 2,
    items: [
      { id: "lu1", kind: "user", text: "Fix header" },
      {
        id: "lp1",
        kind: "assistant",
        text: "Reading the chat screen source.",
        at: "2026-11-16T01:00:00Z",
      },
    ],
  });
  const liveFeed = live.find("chat-feed");
  assert.deepEqual(
    liveFeed.children.map((n) => n.className),
    ["chat-card chat-user", "chat-card chat-assistant"],
  );

  nowMs = Date.parse("2026-11-16T01:00:03Z");
  await live.poll({
    generation: "g1",
    bound: true,
    page_start: 2,
    next_offset: 3,
    items: [
      {
        id: "lc1",
        kind: "tool_call",
        tool_id: "lt1",
        tool_name: "Read",
        title: "Read screens/chat.js",
        at: "2026-11-16T01:00:01Z",
      },
    ],
  });
  assert.deepEqual(
    liveFeed.children.map((n) => n.className),
    ["chat-card chat-user", "chat-tool-run"],
    "streaming tool call absorbs preceding short preamble into active work run",
  );
  const liveRun = liveFeed.children[1];
  assert.equal(liveRun.dataset.active, "true");
  assert.equal(liveRun.dataset.progress, "0/1");
  assert.equal(liveRun.dataset.elapsed, "3s");
  assert.equal(
    liveRun.children[0].textContent,
    "Working · 0/1 · Read screens/chat.js · Read 1 file · 3s",
  );

  nowMs = Date.parse("2026-11-16T01:00:15Z");
  await live.poll({
    generation: "g1",
    bound: true,
    page_start: 3,
    next_offset: 5,
    items: [
      {
        id: "lr1",
        kind: "tool_result",
        tool_id: "lt1",
        text: "ok",
        at: "2026-11-16T01:00:08Z",
      },
      {
        id: "lc2",
        kind: "tool_call",
        tool_id: "lt2",
        tool_name: "Edit",
        title: "Edit screens/chat.js",
        at: "2026-11-16T01:00:10Z",
      },
    ],
  });
  assert.equal(liveRun.dataset.active, "true");
  assert.equal(liveRun.dataset.progress, "1/2");
  assert.equal(liveRun.dataset.elapsed, "15s");
  assert.equal(
    liveRun.children[0].textContent,
    "Working · 1/2 · Edit screens/chat.js · Read 1 file · Changed 1 file · 15s",
  );

  nowMs = Date.parse("2026-11-16T01:01:05Z");
  live.state.sessions.get(7).state = "Done";
  await live.poll({
    generation: "g1",
    bound: true,
    page_start: 5,
    next_offset: 7,
    items: [
      {
        id: "lr2",
        kind: "tool_result",
        tool_id: "lt2",
        text: "done",
        at: "2026-11-16T01:01:04Z",
      },
      {
        id: "lf1",
        kind: "assistant",
        text: "Header progress and elapsed time are ready.",
        at: "2026-11-16T01:01:05Z",
      },
    ],
  });
  assert.deepEqual(
    liveFeed.children.map((n) => n.className),
    ["chat-card chat-user", "chat-tool-run", "chat-card chat-assistant"],
  );
  assert.equal(liveRun.dataset.active, undefined);
  assert.equal(liveRun.dataset.progress, undefined);
  assert.equal(liveRun.dataset.elapsed, "1m 04s");
  assert.equal(
    liveRun.children[0].textContent,
    "Read 1 file · Changed 1 file · Edit screens/chat.js · 1m 04s",
  );
  live.dispose();

  // 4) Invalid or sub-second timestamps omit elapsed badge cleanly.
  const noElapsed = fixture({ lang: "en" });
  await flush();
  await noElapsed.poll({
    generation: "g1",
    bound: true,
    next_offset: 2,
    items: [
      {
        id: "ne1",
        kind: "tool_call",
        tool_id: "nt1",
        tool_name: "Bash",
        title: "git status",
        at: "not-a-timestamp",
      },
      {
        id: "ne2",
        kind: "tool_result",
        tool_id: "nt1",
        text: "clean",
        at: "2026-11-16T01:00:00.400Z",
      },
    ],
  });
  const neRun = noElapsed.find("chat-tool-run");
  assert.equal(neRun.dataset.elapsed, undefined);
  assert.equal(neRun.children[0].textContent, "Ran 1 command · git status");
  noElapsed.dispose();
  console.log(
    "PASS work-run progress, elapsed & preamble folding: 160-scalar boundary, active m/n + tool title, 12s/1m 04s elapsed and omission",
  );
}

async function effortOrdering() {
  const f = fixture({
    capabilities: { chat_composer: true, composer_models: true, model_set: true },
    handler: async (req) => {
      if (req.action === "chat_composer")
        return {
          agent: "codex",
          model: "gpt-6.1-sol",
          effort: "high",
          effort_supported: true,
          models: [
            {
              id: "gpt-6.1-sol",
              label: "GPT-6.1 Sol",
              efforts: ["max", "xhigh", "high", "medium", "low"],
            },
          ],
          efforts: [],
        };
      if (req.action === "composer_models")
        return {
          supported: true,
          current: "gpt-6.1-sol",
          items: [
            {
              id: "gpt-6.1-sol",
              label: "GPT-6.1 Sol",
              efforts: ["max", "xhigh", "high", "medium", "low"],
            },
          ],
        };
      return { generation: "g-eff", agent: "codex", bound: true, items: [], next_offset: 0 };
    },
  });
  await flush();
  f.find("composer-pill").action();
  await flush();
  const chips = f
    .find("chat-composer-options")
    .children.flatMap((row) => row.children || []);
  assert.deepEqual(
    chips.slice(1).map((c) => c.children[0].textContent),
    ["Low", "Medium", "High", "Extra high", "Max"],
    "effort chips sort lowest-to-highest even when backend reports highest-first",
  );
  f.dispose();
  console.log("PASS effort chips sort lowest-to-highest");
}

async function main() {
  await codeBlockHeaderWrapAndCopy();
  await messageRowsFoldingAndReasoning();
  await effortOrdering();
  await require("./chat_release_ui.cjs")({fixture,flush,deferred,scroll,historyPage});
  await workRunCoalescing();
  await workRunProgressElapsedAndPreamble();
  await liveQuestionSheet();
  await recoveryPaint();
  await recoveryOwnership();
  await opaqueCursorReplay();
  await composerDiscovery();
  await composerRaces();
  await composerProgress();
  await quickActions();
  await imeSendTap();
  await markdownFormatting();
  await orcaComposerAndMeta();
  await hiddenPrefetchAndOldDaemon();
  await tailFollow();
  await stableLatestRefresh();
  await renderBudgets();
  const cold = deferred(),
    recent = Array.from({ length: 128 }, (_, i) => ({
      id: `872:${i}`,
      kind: "assistant",
      text: `Message ${872 + i}`,
    }));
  let now = Date.now();
  const chatClock = class extends Date {
    static now() {
      return now;
    }
  };
  const warm = fixture({
    visible: false,
    Date: chatClock,
    handler: () => cold.promise,
  });
  assert.equal(warm.calls[0].latest, true);
  assert.equal(
    warm.find("chat-empty"),
    undefined,
    "no false empty transcript before the first reply",
  );
  cold.resolve({
    generation: "g1",
    agent: "claude",
    bound: true,
    items: recent,
    page_start: 872,
    next_offset: 1000,
    has_earlier: true,
  });
  await flush();
  assert.equal(warm.calls.length, 1, "one request reaches the current tail");
  assert.equal(warm.entry.items.at(-1).text, "Message 999");
  const preparedFeed = warm.find("chat-feed"),
    preparedLast = preparedFeed.children.at(-1);
  warm.handler = async (req) =>
    req.latest
      ? {
          generation: "g1",
          bound: true,
          page_start: 744,
          next_offset: 872,
          items: Array.from({ length: 128 }, (_, i) => ({
            id: `744:${i}`,
            kind: "assistant",
            text: `Message ${744 + i}`,
          })),
        }
      : {
          generation: "g1",
          bound: true,
          page_start: 1000,
          next_offset: 1000,
          items: [],
        };
  warm.setVisible(true);
  assert.equal(
    preparedFeed.scrollTop,
    preparedFeed.scrollHeight,
    "first visible frame is pinned to the latest message",
  );
  await flush();
  warm.input("draft");
  warm.setVisible(false);
  warm.setVisible(true);
  await flush();
  assert.equal(warm.find("chat-feed"), preparedFeed);
  assert.equal(preparedFeed.children.at(-1), preparedLast);
  assert.equal(warm.find("chat-input").value, "draft");
  const warmAnchor = preparedFeed.children[0],
    warmCount = warm.calls.length;
  preparedFeed.scrollTop = 0;
  preparedFeed.dispatchEvent(new Event("scroll"));
  warm.update();
  await flush();
  assert.equal(
    warm.calls.length,
    warmCount + 1,
    "upward scroll loads one earlier page without a button click",
  );
  assert.equal(warm.calls.at(-1).latest, true);
  assert.equal(warm.calls.at(-1).end_offset, 872);
  assert.equal(warm.entry.items[0].text, "Message 744");
  assert.equal(preparedFeed.children[128], warmAnchor);
  assert.equal(preparedFeed.scrollTop, 12800);
  warm.button("Back to latest").action();
  await flush();
  assert.equal(warm.entry.items[0].text, "Message 872");
  assert.equal(preparedFeed.scrollTop, preparedFeed.scrollHeight);
  warm.setVisible(false);
  now += 5000;
  warm.handler = async () => ({
    generation: "g1",
    bound: true,
    page_start: 9872,
    next_offset: 10000,
    items: [{ id: "9872:0", kind: "assistant", text: "Message 9999" }],
  });
  warm.setVisible(true);
  await flush();
  assert.equal(
    warm.calls.at(-1).latest,
    true,
    "after a long stay in Term, skip the backlog in one tail request",
  );
  assert.equal(warm.entry.items.at(-1).text, "Message 9999");
  const unchangedTail = preparedFeed.children.at(-1);
  warm.setVisible(false);
  now += 5000;
  warm.setVisible(true);
  await flush();
  assert.equal(
    preparedFeed.children.at(-1),
    unchangedTail,
    "an unchanged tail refresh keeps the existing message nodes",
  );
  warm.dispose();
  console.log(
    "PASS first response opens at latest, hidden prefetch survives mode flips, backward paging anchors and explicit latest pins",
  );
  await historyRace();
  await automaticHistory();
  await automaticHistoryFailures();
  await inactiveHistory();
  const tools = fixture();
  await flush();
  await tools.poll({
    generation: "g1",
    bound: true,
    next_offset: 1,
    items: [
      { id: "user", kind: "user", text: "Please review" },
      {
        id: "call",
        kind: "tool_call",
        tool_name: "Read",
        file_path: "/work/a.rs",
        text: "Large tool arguments",
      },
      { id: "result", kind: "tool_result", text: "Long tool output" },
      { id: "answer", kind: "assistant", text: "Here is the answer" },
    ],
  });
  const run = tools.find("chat-tool-run");
  assert(run);
  assert(!run.open);
  assert(!tools.find("chat-tool-call").open);
  assert(!tools.find("chat-tool-result").open);
  assert.equal(tools.find("chat-feed").children.length, 3);
  assert(run.children[0].textContent.includes("Read"));
  run.open = true;
  tools.find("chat-tool-call").open = true;
  await tools.poll({
    generation: "g1",
    bound: true,
    next_offset: 2,
    items: [{ id: "more", kind: "assistant", text: "More context" }],
  });
  assert.equal(tools.find("chat-tool-run"), run);
  assert(run.open);
  assert(tools.find("chat-tool-call").open);
  tools.dispose();
  console.log(
    "PASS message-first chat groups adjacent tools, defaults closed and preserves disclosure on deltas",
  );
  const failedTools = fixture();
  await flush();
  await failedTools.poll({
    generation: "g1",
    bound: true,
    next_offset: 1,
    items: [
      {
        id: "failed-call",
        kind: "tool_call",
        tool_name: "Read",
        text: "Read the file",
      },
      {
        id: "failed-result",
        kind: "tool_result",
        is_error: true,
        text: "Permission denied",
      },
    ],
  });
  const failedRun = failedTools.find("chat-tool-run");
  assert(failedRun);
  assert(!failedRun.open);
  assert(
    failedRun.children[0].textContent.includes("Tool error"),
    "a collapsed tool group must expose failures without opening it",
  );
  assert(failedRun.children[0].textContent.includes("Read"));
  failedTools.dispose();
  console.log("PASS collapsed tool group exposes tool failure in its summary");
  let f = fixture();
  await flush();
  const pending = deferred();
  f.handler = async (req) =>
    req.action === "prompt"
      ? pending.promise
      : { generation: "g1", items: [], next_offset: req.offset, bound: true };
  f.input("first");
  f.submit();
  await flush();
  f.input("second");
  f.submit();
  await flush();
  assert.equal(f.calls.filter((c) => c.action === "prompt").length, 1);
  pending.resolve({ sent: true });
  await flush();
  assert.equal(f.find("chat-input").value, "second");
  assert.equal(f.state.drafts.get(7), "second");
  const next = deferred();
  f.handler = async (req) =>
    req.action === "prompt"
      ? next.promise
      : { generation: "g1", items: [], next_offset: req.offset, bound: true };
  f.submit();
  await flush();
  f.remount();
  await flush();
  f.input("third");
  f.submit();
  await flush();
  assert.equal(f.calls.filter((c) => c.action === "prompt").length, 2);
  next.resolve({ sent: true });
  await flush();
  assert.equal(f.state.drafts.get(7), "third");
  assert.equal(f.find("chat-input").value, "third");
  f.dispose();
  console.log(
    "PASS TR-A02 delayed success preserves edits, remount draft and duplicate-submit lock",
  );
  // The current mount must consume an older mount's successful completion, without another edit.
  f = fixture();
  await flush();
  const remounted = deferred();
  f.handler = async (req) =>
    req.action === "prompt"
      ? remounted.promise
      : { generation: "g1", items: [], next_offset: req.offset, bound: true };
  f.input("send once");
  f.submit();
  assert.equal(f.find("chat-input").value, "");
  await flush();
  f.remount();
  await flush();
  assert.equal(f.find("chat-input").value, "");
  remounted.resolve({ sent: true });
  await flush();
  assert.equal(f.find("chat-input").value, "");
  assert.equal(f.state.drafts.has(7), false);
  f.submit();
  await flush();
  assert.equal(f.calls.filter((c) => c.action === "prompt").length, 1);
  f.dispose();
  // Editing back to exactly the same text is still a newer draft and must survive completion.
  f = fixture();
  await flush();
  const edited = deferred();
  f.handler = async (req) =>
    req.action === "prompt"
      ? edited.promise
      : { generation: "g1", items: [], next_offset: req.offset, bound: true };
  f.input("same text");
  f.submit();
  await flush();
  f.remount();
  await flush();
  f.input("new edit");
  f.input("same text");
  edited.resolve({ sent: true });
  await flush();
  assert.equal(f.find("chat-input").value, "same text");
  assert.equal(f.state.drafts.get(7), "same text");
  f.dispose();
  console.log(
    "PASS P1 composer completion clears unchanged remount, preserves even identical-text newer edits, no duplicate send",
  );
  f = fixture();
  await flush();
  const q = {
      id: "q",
      kind: "question",
      text: "Choose",
      multi_select: true,
      options: [{ label: "Safe" }, { label: "Fast" }],
    },
    reason = { id: "r", kind: "reasoning", text: "Thought" },
    permission = { id: "p", kind: "permission", text: "Approve?" };
  await f.poll({
    generation: "g1",
    items: [q, reason, permission],
    next_offset: 10,
    bound: true,
  });
  const card = f.find("chat-card chat-question"),
    custom = card.descendants().find((n) => n.tag === "input"),
    details = f.find("chat-reasoning");
  f.button("Safe").action();
  custom.value = "keep notes";
  custom.dispatchEvent(new Event("input"));
  details.open = true;
  assert.equal(f.button("Copy answer").hidden, false);
  f.button("Copy answer").action();
  await flush();
  assert.equal(f.copied.at(-1), "Safe, keep notes");
  await f.poll({
    generation: "g1",
    items: [{ id: "a", kind: "assistant", text: "delta" }],
    next_offset: 20,
    bound: true,
  });
  assert.equal(f.find("chat-card chat-question"), card);
  assert.equal(custom.value, "keep notes");
  assert.equal(details.open, true);
  assert.equal(f.button("Safe").attrs["aria-pressed"], "true");
  f.button("Confirm in Term").action();
  assert.equal(f.term, 1);
  assert(
    !f.calls.some((c) => ["approve", "answer_question"].includes(c.action)),
  );
  await f.poll({
    generation: "g2",
    items: [],
    next_offset: 0,
    reset: true,
    bound: true,
  });
  assert.equal(
    f.root.descendants().filter((n) => n.tag === "article").length,
    0,
  );
  assert.equal(f.entry.items.length, 0);
  assert.equal(f.entry.bound, true);
  assert.equal(f.entry.agent, "");
  assert.equal(
    f.find("chat-empty").children[0].textContent,
    "Start a conversation",
  );
  f.dispose();
  console.log(
    "PASS TR-A01/06/07 historical cards direct to Term, Copy answer copies draft, DOM notes/selection/expansion survive, successful empty replacement clears",
  );
  f = fixture();
  await flush();
  f.handler = async () => {
    throw new Error("history unavailable");
  };
  f.update();
  await flush();
  const status = f.root
    .descendants()
    .find(
      (n) =>
        n.attrs.role === "status" &&
        n.children.some((c) => c.textContent === "Retry"),
    );
  assert.equal(status.hidden, false);
  assert.match(status.children[0].textContent, /history unavailable/);
  assert.match(status.children[0].textContent, /\d\d:\d\d:\d\d/);
  f.handler = async (req) => ({
    generation: "g1",
    items: [],
    next_offset: req.offset,
    bound: true,
  });
  f.button("Retry").action();
  await flush();
  assert.equal(status.hidden, true);
  f.dispose();
  console.log(
    "PASS TR-A08 poll failure includes 24h HH:MM:SS last update, explicit retry recovers",
  );
  // Photo picker uses ctx.el, so intercept just its file input to dispatch the actual change callback.
  f = fixture();
  await flush();
  let picker;
  const oldEl = f.ctx.el;
  f.ctx.el = (...args) => {
    const n = oldEl(...args);
    if (n.tag === "input") picker = n;
    return n;
  };
  // mount captures el, so remount after installing instrumentation.
  f.remount();
  await flush();
  const photo1 = deferred();
  f.prepare = () => photo1.promise;
  f.button("Photo").action();
  picker.files = [{ name: "first.jpg" }];
  picker.dispatchEvent(new Event("change"));
  await flush();
  assert.equal(f.entry.photo.status, "pending");
  f.input("with image");
  f.submit();
  await flush();
  assert(!f.calls.some((c) => c.action === "prompt"));
  photo1.reject(new Error("compression failed"));
  await flush();
  assert.equal(f.entry.photo.status, "error");
  assert(f.button("Retry photo"));
  f.submit();
  await flush();
  assert(!f.calls.some((c) => c.action === "prompt"));
  f.prepare = async () => ({ mime: "image/jpeg", data: "image1" });
  f.button("Retry photo").action();
  await flush();
  assert.equal(f.entry.photo.status, "ready");
  const thumb = f.find("chat-photo-thumb");
  assert(thumb);
  assert.equal(thumb.attrs.src, "data:image/jpeg;base64,image1");
  f.submit();
  await flush();
  const sent = f.calls.find((c) => c.action === "prompt");
  assert.equal(sent.text, "with image");
  assert.equal(sent.photo.data, "image1");
  assert.equal(f.entry.photo, null);
  assert(!f.calls.some((c) => c.action === "photo"));
  assert.equal(f.find("chat-input").value, "");
  const stale = deferred();
  f.prepare = () => stale.promise;
  f.button("Photo").action();
  picker.files = [{ name: "stale.jpg" }];
  picker.dispatchEvent(new Event("change"));
  await flush();
  f.button("Remove photo").action();
  stale.resolve({ mime: "image/jpeg", data: "stale" });
  await flush();
  assert.equal(f.entry.photo, null);
  // Submit rejection must retain both draft and prepared photo for retry.
  f.prepare = async () => ({ mime: "image/jpeg", data: "retry-image" });
  f.button("Photo").action();
  picker.files = [{ name: "retry.jpg" }];
  picker.dispatchEvent(new Event("change"));
  await flush();
  f.handler = async (req) => {
    if (req.action === "prompt") throw new Error("send failed");
    return { generation: "g1", items: [], next_offset: req.offset };
  };
  f.input("retry draft");
  f.submit();
  await flush();
  assert.equal(f.state.drafts.get(7), "retry draft");
  assert.equal(f.entry.photo.prepared.data, "retry-image");
  f.dispose();
  console.log(
    "PASS TR-A11 preparation pending/error/retry, no early send, one ordered request, remove race, failed-send retention",
  );
  f = fixture();
  await flush();
  await f.poll({
    generation: "g1",
    items: [
      {
        id: "tool",
        kind: "tool_call",
        file_path: "/work/src/a.rs",
        text: "read",
      },
    ],
    next_offset: 1,
    bound: true,
  });
  f.handler = async (req) =>
    req.action === "git" ? { patch: "", diff_status: "no_current_diff" } : {};
  f.button("Current diff").action();
  await flush();
  assert.match(
    f.sheets[0].body.children[0].textContent,
    /historical tool record/,
  );
  assert.equal(f.calls.at(-1).path, "src/a.rs");
  f.dispose();
  console.log(
    "PASS TR-A12 current empty diff has historical-context explanation",
  );
  f = fixture();
  await flush();
  const items = Array.from({ length: 1050 }, (_, i) => ({
    id: `row${i}`,
    kind: "assistant",
    text: `Message ${i}`,
  }));
  f.handler = async (req) => {
    const end = Math.min(
      items.length,
      req.offset + 128,
      req.end_offset ?? Infinity,
    );
    return {
      generation: "g1",
      items: items.slice(req.offset, end),
      next_offset: end,
      bound: true,
    };
  };
  for (let i = 0; i < 9; i++) {
    f.update();
    await flush();
  }
  assert.equal(f.entry.items.length, 1000);
  assert.equal(f.entry.items[0].id, "row50");
  assert.equal(f.button("Load earlier messages"), undefined);
  assert.equal(f.find("chat-actions chat-history").hidden, true);
  const feed = f.find("chat-feed"),
    anchor = feed.children[0];
  feed.scrollTop = 0;
  const oldTop = anchor.offsetTop;
  triggerEarlier(f);
  await flush();
  assert.equal(f.entry.items.length, 1000);
  assert.equal(f.entry.items[0].id, "row0");
  assert.equal(f.find("chat-feed").children[50], anchor);
  assert.equal(feed.scrollTop, anchor.offsetTop - oldTop);
  assert(f.entry.live);
  const count = f.calls.length;
  f.update();
  await flush();
  assert.equal(f.calls.length, count);
  f.button("Back to latest").action();
  await flush();
  assert.equal(f.entry.items[0].id, "row50");
  assert.equal(f.entry.items.at(-1).id, "row1049");
  assert.equal(f.entry.offset, 1050);
  f.dispose();
  // Repeated previous-page reads must use prior offsets, not merely replay the first clipped page.
  f = fixture();
  await flush();
  const longer = Array.from({ length: 1350 }, (_, i) => ({
    id: `long${i}`,
    kind: "assistant",
    text: `Older ${i}`,
  }));
  const longPage = async (req) => {
    const end = Math.min(
      longer.length,
      req.offset + 128,
      req.end_offset ?? Infinity,
    );
    return {
      generation: "g1",
      items: longer.slice(req.offset, end),
      next_offset: end,
      bound: true,
    };
  };
  f.handler = longPage;
  for (let i = 0; i < 11; i++) {
    f.update();
    await flush();
  }
  assert.equal(f.entry.items[0].id, "long350");
  triggerEarlier(f);
  await flush();
  assert.equal(f.entry.items[0].id, "long256");
  triggerEarlier(f);
  await flush();
  assert.equal(f.entry.items[0].id, "long128");
  assert.equal(f.calls.at(-1).offset, 128);
  const before = f.entry.items[0];
  f.handler = async () => {
    throw new Error("earlier page failed");
  };
  triggerEarlier(f);
  await flush();
  assert.equal(f.entry.items[0], before);
  assert.equal(f.button("Load earlier messages"), undefined);
  f.handler = longPage;
  f.find("chat-feed").scrollTop = 0;
  pullTop(f.find("chat-feed"));
  await flush();
  assert.equal(f.entry.items[0].id, "long0");
  assert.equal(f.entry.items.at(-1).id, "long999");
  assert.equal(f.entry.items.length, 1000);
  const callsAtStart = f.calls.length;
  f.find("chat-feed").scrollTop = 0;
  pullTop(f.find("chat-feed"));
  await flush();
  assert.equal(f.calls.length, callsAtStart);
  f.dispose();
  console.log(
    "PASS TR-A14 visible 1000 cap, real earlier RPC, stable anchor, history pause and latest restore",
  );
  // Realistic byte offsets and page-local IDs: every append was observed as a one-item page.
  // A later unbounded replay would return 128 items with different IDs for the same records.
  f = fixture();
  await flush();
  const records = Array.from({ length: 1050 }, (_, i) => ({
    kind: "assistant",
    text: i === 48 || i === 49 ? "Identical text" : `Message ${i}`,
  }));
  const offsets = [0];
  for (const record of records)
    offsets.push(
      offsets.at(-1) + Buffer.byteLength(JSON.stringify(record) + "\n"),
    );
  let total = 0;
  f.handler = async (req) => {
    const begin = offsets.indexOf(req.offset);
    assert(begin >= 0, "request starts at a recorded byte boundary");
    const end = Math.min(
      total,
      begin + 128,
      req.end_offset === undefined ? total : offsets.indexOf(req.end_offset),
    );
    assert(end >= begin, "replay end is a recorded byte boundary");
    return {
      generation: "g1",
      items: records
        .slice(begin, end)
        .map((item, i) => ({ ...item, id: `${req.offset}:${i}` })),
      next_offset: offsets[end],
      bound: true,
    };
  };
  for (total = 1; total <= 1050; total++) {
    f.update();
    await flush();
  }
  const smallIds = (start) =>
    Array.from({ length: 1000 }, (_, i) => `${offsets[start + i]}:0`);
  assert.deepEqual(
    Array.from(f.entry.items, (item) => item.id),
    smallIds(50),
  );
  assert.equal(f.entry.items[0]._clipped, undefined);
  const firstCard = f.find("chat-feed").children[0];
  f.find("chat-feed").scrollTop = 0;
  for (let start = 49; start >= 0; start--) {
    triggerEarlier(f);
    await flush();
    assert.equal(f.calls.at(-1).offset, offsets[start]);
    assert.equal(f.calls.at(-1).end_offset, offsets[start + 1]);
    assert.deepEqual(
      Array.from(f.entry.items, (item) => item.id),
      smallIds(start),
    );
    assert.equal(f.entry.items.length, 1000);
    assert.equal(f.errors.length, 0);
    if (start === 49) {
      assert.equal(f.find("chat-feed").children[1], firstCard);
      assert.equal(f.find("chat-feed").scrollTop, 100);
    }
    if (start === 48) {
      assert.equal(f.entry.items[0].text, "Identical text");
      assert.equal(f.entry.items[1].text, "Identical text");
      assert.notEqual(f.entry.items[0].id, f.entry.items[1].id);
    }
  }
  const callsAtEnd = f.calls.length;
  triggerEarlier(f);
  await flush();
  assert.equal(f.calls.length, callsAtEnd);
  assert.equal(new Set(f.entry.items.map((item) => item.id)).size, 1000);
  f.button("Back to latest").action();
  await flush();
  assert.deepEqual(
    Array.from(f.entry.items, (item) => item.id),
    smallIds(50),
  );
  assert.equal(f.entry.offset, offsets[1050]);
  f.dispose();
  console.log(
    "PASS P1 1050 one-item append pages replay exact byte ends, 50 earlier reads stay unique/chronological, identical text retained",
  );
  f = fixture();
  await flush();
  const previousHost = deferred();
  f.handler = async (req) =>
    req.action === "prompt"
      ? previousHost.promise
      : { generation: "old", items: [], next_offset: 0 };
  f.input("same text");
  f.submit();
  await flush();
  f.state.drafts = new Map([[7, "same text"]]);
  f.state.chatCache = new Map();
  f.remount();
  await flush();
  previousHost.resolve({ sent: true });
  await flush();
  assert.equal(f.state.drafts.get(7), "same text");
  assert.equal(f.find("chat-input").value, "same text");
  f.dispose();
  console.log(
    "PASS late previous-host prompt completion cannot erase the new host draft with an identical session ID/text",
  );
  // Scrolled-up / historical submit immediately exits history, renders optimistic user bubble, pins bottom, and deduplicates on poll.
  f = fixture();
  await flush();
  await f.poll({
    generation: "g1",
    page_start: 100,
    items: [
      { id: "m1", kind: "assistant", text: "Earlier 1" },
      { id: "m2", kind: "assistant", text: "Earlier 2" },
      { id: "m3", kind: "assistant", text: "Latest 3" },
    ],
    next_offset: 300,
    bound: true,
  });
  f.handler = async (req) => ({
    generation: "g1",
    page_start: 0,
    items: [{ id: "m0", kind: "assistant", text: "Oldest 0" }],
    next_offset: 100,
    bound: true,
  });
  const feedEl = f.find("chat-feed");
  feedEl.scrollTop = 0;
  triggerEarlier(f);
  await flush();
  assert(f.entry.live, "entered historical reading mode");
  feedEl.scrollTop = 0;
  const promptDeferred = deferred(),
    pollDeferred = deferred();
  f.handler = async (req) =>
    req.action === "prompt"
      ? promptDeferred.promise
      : req.action === "chat_poll"
        ? pollDeferred.promise
        : {};
  const inputEl = f.find("chat-input");
  let heightWrites = 0,
    currentHeight = inputEl.style.height;
  Object.defineProperty(inputEl.style, "height", {
    configurable: true,
    get: () => currentHeight,
    set: (v) => {
      heightWrites++;
      currentHeight = v;
    },
  });
  f.input("방금 음성으로 입력한 메시지");
  const writesAfterInput = heightWrites;
  f.update();
  f.update();
  assert.equal(
    heightWrites,
    writesAfterInput,
    "idle background updates do not thrash textarea style.height during dictation",
  );
  f.submit();
  assert.equal(f.entry.live, null, "submit exits history mode immediately");
  const optimistic = feedEl.children.at(-1);
  assert.equal(
    optimistic?.className,
    "chat-card chat-user chat-optimistic",
    "optimistic user bubble mounts immediately at the bottom of feed",
  );
  assert.equal(optimistic.dataset.phase, "sending");
  assert(
    optimistic.descendants().some((n) => n.textContent === "방금 음성으로 입력한 메시지"),
  );
  assert.equal(
    feedEl.scrollTop,
    feedEl.scrollHeight,
    "feed scrolls immediately to the very bottom on submit",
  );
  promptDeferred.resolve({ sent: true });
  await flush();
  assert.equal(inputEl.value, "");
  assert.equal(
    feedEl.children.at(-1)?.dataset.phase,
    "accepted",
    "optimistic user bubble stays visible after composer clears before chat_poll",
  );
  assert.equal(feedEl.scrollTop, feedEl.scrollHeight);
  pollDeferred.resolve({
    generation: "g1",
    page_start: 300,
    items: [
      { id: "u4", kind: "user", text: "방금 음성으로 입력한 메시지" },
      { id: "a5", kind: "assistant", text: "답변입니다" },
    ],
    next_offset: 400,
    bound: true,
  });
  await flush();
  assert(
    !feedEl.children.some((n) => n.className?.includes("chat-optimistic")),
    "optimistic bubble removes cleanly when transcript user item arrives",
  );
  assert.equal(
    feedEl.children.filter((n) => n.className?.includes("chat-user")).length,
    1,
    "exactly one user bubble remains without duplicates",
  );
  assert.equal(feedEl.scrollTop, feedEl.scrollHeight);
  // Native dictation commit without input event survives blur and unmount.
  inputEl.value = "음성 받아쓰기 마지막 문장";
  inputEl.dispatchEvent(new Event("blur"));
  assert.equal(f.state.drafts.get(7), "음성 받아쓰기 마지막 문장");
  f.dispose();
  console.log(
    "PASS scrolled-up submit jumps to bottom with optimistic user bubble, reconciles without duplicate, and protects dictation input",
  );
  await agyStartupAndModelApplyUx();
  await unboundEmptyAndVisibilityTransitions();
  await botChatCards();
  await botParallelSends();
  await botWorkRows();
  await delegationAndMentionRegressions();
  await chatStorageHydrateAndDeltaSync();
  await chatCacheSafetyRegressions();
}

async function agyStartupAndModelApplyUx() {
  let clock = 100000;
  const Clock = class extends Date {
    static now() {
      return clock;
    }
  };
  const poll1 = deferred(),
    modelsDeferred = deferred(),
    setModelDeferred = deferred();
  let pollCount = 0,
    composerProbes = 0,
    settled = false;
  const f = fixture({
    Date: Clock,
    capabilities: {
      chat_composer: true,
      composer_models: true,
      set_model: true,
      set_effort: true,
    },
    handler: async (req) => {
      if (req.action === "chat_poll") {
        pollCount++;
        if (pollCount === 1) return poll1.promise;
        return {
          generation: "g-agy",
          agent: "agy",
          bound: true,
          items: [],
          next_offset: 0,
        };
      }
      if (req.action === "chat_composer") {
        composerProbes++;
        return settled
          ? {
              agent: "agy",
              supported: true,
              effort_supported: true,
              model: "gemini-4-carbon",
              model_label: "Gemini 4 Carbon",
              effort: "high",
              models: [
                {
                  id: "gemini-4-carbon",
                  label: "Gemini 4 Carbon",
                  efforts: ["low", "medium", "high"],
                },
                {
                  id: "gemini-4-argon",
                  label: "Gemini 4 Argon",
                  efforts: ["low", "medium", "high"],
                },
              ],
            }
          : {
              agent: "agy",
              supported: false,
              effort_supported: false,
              model: null,
              model_label: "Gemini 4 Carbon",
              effort: "high",
              models: [],
            };
      }
      if (req.action === "composer_models") return modelsDeferred.promise;
      if (req.action === "set_model") return setModelDeferred.promise;
      return {};
    },
  });
  const sess = f.state.sessions.get(7);
  sess.agent = "agy";
  f.update();
  await flush();
  // Snapshot upgrades synthetic expected session identity while poll1 is still in flight.
  sess.profile_id = "agy";
  sess.command_context = "ctx-agy";
  f.update();
  poll1.resolve({
    generation: "g-old",
    agent: "agy",
    bound: false,
    items: [],
    next_offset: 0,
  });
  await flush();
  assert.equal(
    pollCount,
    2,
    "scope upgrade during in-flight initial poll reloads immediately without waiting 1.5s",
  );
  assert.equal(
    f.find("chat-empty")?.children[0]?.textContent,
    "Start a conversation",
    "empty state renders as soon as post-upgrade poll finishes",
  );
  const pill = f.find("composer-pill"),
    modelName = f.find("composer-model-name"),
    effortLabel = f.find("composer-model-effort");
  assert.equal(
    pill.hidden,
    false,
    "controllable provider keeps model pill visible while cold catalog settles",
  );
  assert.equal(modelName.textContent, "Gemini 4 Carbon");
  assert.equal(effortLabel.hidden, false);
  assert.equal(effortLabel.textContent, "High");
  assert.equal(effortLabel.dataset.effort, "high");
  const probesBefore = composerProbes;
  clock += 1600;
  f.update();
  await flush();
  assert(
    composerProbes > probesBefore,
    "startup status probes retry after 1.5s instead of locking out for 15s",
  );
  // Cold picker open shows Loading…, settles catalog, and renders model + effort groups + note.
  pill.click();
  const suggestions = f.find("chat-composer-suggestions");
  assert.equal(suggestions.hidden, false);
  assert.equal(suggestions.dataset.kind, "models");
  assert(
    suggestions.descendants().some((n) => n.textContent === "Loading…"),
    "cold model picker displays Loading… immediately",
  );
  settled = true;
  modelsDeferred.resolve({
    agent: "agy",
    supported: true,
    current: "gemini-4-carbon",
    note: "Antigravity also saves this as the default for new sessions.",
    items: [
      {
        id: "gemini-4-carbon",
        label: "Gemini 4 Carbon",
        efforts: ["low", "medium", "high"],
      },
      {
        id: "gemini-4-argon",
        label: "Gemini 4 Argon",
        efforts: ["low", "medium", "high"],
      },
    ],
  });
  await flush();
  assert(
    !suggestions
      .descendants()
      .some(
        (n) =>
          n.textContent ===
          "Antigravity also saves this as the default for new sessions.",
      ),
    "P0-3: static normal-state provider note is omitted when models are available",
  );
  const options = suggestions
    .descendants()
    .filter((n) => n.attrs?.role === "option");
  const argonOption = options.find((n) =>
    n.descendants().some((c) => c.textContent === "Gemini 4 Argon"),
  );
  const highOption = options.find((n) =>
    n.descendants().some((c) => c.textContent === "High"),
  );
  assert(argonOption, "Gemini 4 Argon chip rendered");
  assert(highOption, "High effort chip rendered");
  assert.equal(highOption.attrs["aria-current"], "true");
  argonOption.click();
  await flush();
  assert.equal(pill.disabled, true);
  f.update();
  assert.equal(
    pill.disabled,
    true,
    "background update does not re-enable model pill while set_model is in flight",
  );
  assert.equal(
    modelName.textContent,
    "Gemini 4 Carbon",
    "unconfirmed target model is never optimistically shown on composer pill",
  );
  assert.equal(
    suggestions.dataset.pending,
    "true",
    "in-flight model change marks sheet pending while preserving options list",
  );
  assert(
    suggestions
      .descendants()
      .some(
        (n) =>
          n.attrs?.role === "option" &&
          n.dataset?.pending === "true" &&
          n.descendants().some((c) => c.textContent === "Gemini 4 Argon"),
      ),
    "chosen model row shows optimistic pending/selected state while in flight",
  );
  setModelDeferred.resolve({
    applied: true,
    supported: true,
    model: "gemini-4-argon",
    label: "Gemini 4 Argon",
    effort: "high",
  });
  await flush();
  assert.equal(
    suggestions.hidden,
    false,
    "P0-3: sheet stays open after model switch so effort can be adjusted immediately",
  );
  assert.equal(suggestions.dataset.kind, "models");
  assert.equal(modelName.textContent, "Gemini 4 Argon");
  assert.equal(
    effortLabel.hidden,
    false,
    "confirmed effort label remains visible after model switch",
  );
  assert.equal(effortLabel.textContent, "High");
  assert.equal(effortLabel.dataset.effort, "high");
  assert.equal(pill.dataset.applied, "true");
  // Closing sheet via Escape works cleanly after model apply.
  key(f, "Escape");
  assert.equal(suggestions.hidden, true);
  assert.equal(suggestions.dataset.kind, undefined);
  f.dispose();
  // Jump-to-latest button stays hidden while following live items and reveals when scrolled up
  {
    const page = (from, to) => ({
      ...historyPage(from, to),
      items: Array.from({ length: to - from }, (_, i) => ({
        id: "j" + (from + i),
        kind: "assistant",
        text: "Message " + (from + i),
      })),
    });
    const jumpFx = fixture({
      capabilities: { chat_tail: true },
      handler: async (q) =>
        q.end_offset !== undefined
          ? page(Math.max(0, q.end_offset - 30), q.end_offset)
          : q.latest
            ? page(60, 90)
            : page(q.offset, q.offset),
    });
    await flush();
    const feed = jumpFx.find("chat-feed"),
      jumpBtn = jumpFx.find("chat-jump-bottom");
    assert.equal(jumpBtn.hidden, true, "jump button hides while following");
    scroll(feed, 800);
    scroll(feed, 400);
    await flush();
    assert.equal(jumpBtn.hidden, false, "jump button appears after scrolling up");
    jumpBtn.action();
    await flush();
    assert.equal(jumpBtn.hidden, true, "clicking jump button returns to latest");
    jumpFx.dispose();
  }
  console.log(
    "PASS agy startup reload, 1.5s boot probe, cold picker Loading…/note, Applying… lock, and confirmed effort retention",
  );

  // OWE-1349: Working turns switch Send to Stop, send a single interrupt RPC, ignore double-taps, lock duplicate taps, and preserve drafts.
  {
    const stopChat = fixture({
      capabilities: { chat_interrupt: true },
      handler: async (req) => {
        if (req.action === "chat_poll")
          return {
            generation: "g-stop",
            agent: "claude",
            bound: true,
            items: [],
            next_offset: req.offset,
          };
        if (req.action === "interrupt") return { interrupted: true };
        return { sent: true };
      },
    });
    await flush();
    const sendBtn = stopChat.find("primary composer-send");
    assert.equal(sendBtn.dataset.mode, "send");
    assert.equal(sendBtn.type, "submit");
    assert.equal(sendBtn.attrs["aria-label"], "Send");
    assert.equal(sendBtn.textContent, "Send");

    stopChat.input("작성 중인 모바일 초안");
    stopChat.state.sessions.set(7, {
      id: 7,
      state: "Working",
      state_since_unix_ns: "1001",
      cwd: "/work",
    });
    stopChat.update();
    await flush();

    // Working with a draft keeps Send active AND reveals dedicated Stop right beside it.
    const stopBtn = stopChat.find("secondary composer-stop");
    assert.equal(sendBtn.dataset.mode, "send");
    assert.equal(sendBtn.type, "submit");
    assert.equal(sendBtn.attrs["aria-label"], "Send");
    assert.equal(sendBtn.disabled, false);
    assert.equal(stopBtn.hidden, false);
    assert.equal(stopBtn.attrs["aria-label"], "Stop");
    assert.equal(stopBtn.disabled, false);

    // Double-tap (event.detail > 1) on Stop must be ignored before latching.
    const dbl = new Event("click");
    dbl.detail = 2;
    stopBtn.dispatchEvent(dbl);
    await flush();
    assert.equal(
      stopChat.calls.filter((c) => c.action === "interrupt").length,
      0,
    );
    assert.equal(stopBtn.disabled, false);

    // First Stop tap sends interrupt RPC once, latches cooldown, and preserves the draft.
    stopBtn.dispatchEvent(new Event("click"));
    await flush();
    assert.equal(
      stopChat.calls.filter((c) => c.action === "interrupt").length,
      1,
    );
    assert.deepEqual(
      { ...stopChat.calls.find((c) => c.action === "interrupt") },
      { action: "interrupt", session: 7 },
    );
    assert.equal(stopBtn.disabled, true);
    assert.equal(stopChat.find("chat-input").value, "작성 중인 모바일 초안");
    assert.equal(stopChat.state.drafts.get(7), "작성 중인 모바일 초안");

    // Duplicate taps while Working (including after remount) must NOT send a second interrupt.
    stopBtn.dispatchEvent(new Event("click"));
    await flush();
    stopChat.remount();
    await flush();
    const remountedSendBtn = stopChat.find("primary composer-send");
    const remountedStopBtn = stopChat.find("secondary composer-stop");
    assert.equal(remountedSendBtn.dataset.mode, "send");
    assert.equal(remountedStopBtn.hidden, false);
    assert.equal(remountedStopBtn.disabled, true);
    remountedStopBtn.dispatchEvent(new Event("click"));
    await flush();
    assert.equal(
      stopChat.calls.filter((c) => c.action === "interrupt").length,
      1,
    );

    // Leaving Working clears the stop latch, hides dedicated Stop, and keeps the draft intact.
    stopChat.state.sessions.set(7, {
      id: 7,
      state: "Waiting",
      state_since_unix_ns: "2002",
      cwd: "/work",
    });
    stopChat.update();
    await flush();
    assert.equal(remountedSendBtn.dataset.mode, "send");
    assert.equal(remountedSendBtn.type, "submit");
    assert.equal(remountedSendBtn.attrs["aria-label"], "Send");
    assert.equal(remountedSendBtn.disabled, false);
    assert.equal(remountedStopBtn.hidden, true);
    assert.equal(stopChat.find("chat-input").value, "작성 중인 모바일 초안");

    // Entering a new Working turn with empty draft turns primary button into Stop; submitting with draft sends immediately!
    stopChat.input("");
    stopChat.state.sessions.set(7, {
      id: 7,
      state: "Working",
      state_since_unix_ns: "3003",
      cwd: "/work",
    });
    stopChat.update();
    await flush();
    assert.equal(remountedSendBtn.dataset.mode, "stop");
    assert.equal(remountedSendBtn.type, "button");
    assert.equal(remountedSendBtn.attrs["aria-label"], "Stop");
    assert.equal(remountedSendBtn.disabled, false);
    assert.equal(remountedStopBtn.hidden, true);
    remountedSendBtn.dispatchEvent(new Event("click"));
    await flush();
    assert.equal(
      stopChat.calls.filter((c) => c.action === "interrupt").length,
      2,
    );

    // Typing a follow-up command while Working immediately switches primary button to Send and submits it.
    stopChat.input("작업 중 추가 명령");
    assert.equal(remountedSendBtn.dataset.mode, "send");
    assert.equal(remountedSendBtn.type, "submit");
    assert.equal(remountedStopBtn.hidden, false);
    stopChat.submit();
    await flush();
    assert(
      stopChat.calls.some(
        (c) => c.action === "prompt" && c.text === "작업 중 추가 명령" && !c.mode,
      ),
      "submitting a draft while Working must send the follow-up prompt immediately",
    );
    stopChat.dispose();

    // Korean i18n check for Stop label (both empty-draft primary Stop and draft-present dedicated Stop).
    const koChat = fixture({
      lang: "ko",
      capabilities: { chat_interrupt: true },
    });
    koChat.state.sessions.set(7, {
      id: 7,
      state: "Working",
      state_since_unix_ns: "4004",
      cwd: "/work",
    });
    koChat.update();
    await flush();
    assert.equal(
      koChat.find("primary composer-send").attrs["aria-label"],
      "중지",
    );
    koChat.input("추가 지시");
    assert.equal(
      koChat.find("primary composer-send").attrs["aria-label"],
      "보내기",
    );
    assert.equal(
      koChat.find("secondary composer-stop").attrs["aria-label"],
      "중지",
    );
    koChat.dispose();
  }
  console.log(
    "PASS working send+stop split, single interrupt, double-tap guard, duplicate tap latch, draft retention, and mid-turn follow-up submit",
  );
}
async function unboundEmptyAndVisibilityTransitions() {
  // 1) Unbound / empty Windows Claude Code sessions must always show .chat-view and an active .chat-composer
  // and must never raise a spurious "Transcript changed" error when an empty transcript stays unbound.
  let pollSeq = 0;
  const unbound = fixture({
    visible: true,
    capabilities: { chat_tail: true, chat_composer: true, composer_models: true },
    handler: async (req) => {
      if (req.action === "chat_composer") return { supported: false };
      if (req.action === "chat_poll") {
        pollSeq++;
        if (pollSeq === 1)
          return {
            generation: "g0",
            agent: "claude",
            bound: true,
            items: [],
            next_offset: 0,
            page_start: 0,
            has_more: false,
          };
        return {
          generation: "",
          agent: "claude",
          bound: false,
          items: [],
          next_offset: 0,
          page_start: 0,
          has_more: false,
        };
      }
      return { sent: true };
    },
  });
  await flush();
  assert.equal(pollSeq, 1);
  assert(unbound.find("chat-view"));
  assert(unbound.find("chat-feed"));
  assert(unbound.find("chat-composer"));
  assert(!unbound.find("chat-composer").hidden);
  assert.equal(unbound.find("chat-input").disabled, false);
  assert.equal(unbound.find("primary composer-send").disabled, false);
  // Second poll transitions from empty-bound to unbound: must NOT trigger "Back to latest" or poll error.
  for (const fn of [...unbound.timers.values()]) fn();
  await flush();
  const statusEl = unbound.root.descendants().find((n) => n.attrs?.role === "status");
  assert.equal(
    statusEl.hidden,
    true,
    "empty unbound transcript must not display Transcript changed poll error",
  );
  assert.equal(
    unbound.button("Back to latest").hidden,
    true,
    "empty unbound transcript must not show Back to latest recovery button",
  );
  assert(unbound.find("chat-empty"));
  unbound.dispose();

  // 2) Hidden -> visible transition while a hidden poll is still in flight must queue a visible follow-up poll
  // and re-measure .chat-input height once visible.
  const firstPoll = deferred();
  let mode = "hidden";
  const switched = fixture({
    visible: false,
    capabilities: { chat_tail: true, chat_composer: true },
    handler: async (req) => {
      if (req.action !== "chat_poll") return { supported: true, agent: "claude" };
      if (mode === "hidden") return firstPoll.promise;
      return {
        generation: "g-win",
        agent: "claude",
        bound: true,
        items: [{ id: "m1", kind: "assistant", text: "Visible after switch" }],
        next_offset: 64,
        page_start: 0,
        has_more: false,
      };
    },
  });
  let isShown = false;
  const input = switched.find("chat-input");
  Object.defineProperty(input, "clientWidth", {
    get: () => (isShown ? 320 : 0),
  });
  Object.defineProperty(input, "scrollHeight", {
    get: () => (isShown ? 88 : 28),
  });
  switched.input("line1\nline2\nline3");
  await flush();
  assert.equal(input.style.height, "36px");

  // User taps Chat while hidden poll is still inFlight.
  isShown = true;
  mode = "visible";
  switched.setVisible(true);
  assert.equal(
    input.style.height,
    "88px",
    "visibilityChanged must resize .chat-input when becoming visible",
  );
  firstPoll.resolve({
    generation: "",
    agent: "claude",
    bound: false,
    items: [],
    next_offset: 0,
    page_start: 0,
    has_more: false,
  });
  await flush();
  assert(
    switched.find("chat-feed").textContent.includes("Visible after switch"),
    "in-flight hidden poll must not drop visible refresh poll on setVisible(true)",
  );
  switched.dispose();

  // 3) Model button stays enabled at all times, including while liveQuestion is active.
  const qChat = fixture({
    visible: true,
    capabilities: { chat_tail: true, chat_composer: true, composer_models: true },
    getQuestion: () => ({
      token: "q-tok",
      prompt: "Pick?",
      options: [{ label: "Yes" }],
    }),
    handler: async (req) =>
      req.action === "chat_composer"
        ? { supported: true, agent: "claude", model: "opus", model_label: "Opus" }
        : {
            generation: "gq",
            agent: "claude",
            bound: true,
            items: [],
            next_offset: 0,
            page_start: 0,
            has_more: false,
          },
  });
  qChat.setQuestion({
    token: "q-tok",
    identity: "q1",
    prompt: "Pick?",
    enabled: true,
    options: [{ label: "Yes" }],
  });
  await flush();
  assert.equal(
    qChat.find("composer-pill").disabled,
    false,
    "modelBtn must stay enabled even while liveQuestion is active",
  );
  qChat.dispose();

  // 3b) Selecting a model while Working (queued daemon apply) keeps picker & pill usable without errors.
  const queuedModelChat = fixture({
    visible: true,
    capabilities: { chat_tail: true, chat_composer: true, composer_models: true, chat_interrupt: true },
    handler: async (req) => {
      if (req.action === "chat_composer")
        return { supported: true, agent: "agy", model: "gemini-4-carbon", model_label: "Gemini 4 Carbon" };
      if (req.action === "composer_models")
        return {
          supported: true,
          agent: "agy",
          current: "gemini-4-carbon",
          items: [
            { id: "gemini-4-carbon", label: "Gemini 4 Carbon", efforts: ["low", "medium", "high"] },
            { id: "gemini-3.8-flash", label: "Gemini 3.8 Flash", efforts: ["low", "high"] },
          ],
        };
      if (req.action === "set_model")
        return {
          applied: true,
          queued: true,
          supported: true,
          model: req.model,
          label: "Gemini 3.8 Flash",
          effort: "high",
        };
      return {
        generation: "gm",
        agent: "agy",
        bound: true,
        items: [],
        next_offset: 0,
        page_start: 0,
        has_more: false,
      };
    },
  });
  queuedModelChat.state.sessions.set(7, {
    id: 7,
    agent: "agy",
    state: "Working",
    state_since_unix_ns: "600",
    cwd: "/work",
  });
  queuedModelChat.update();
  await flush();
  const workingModelBtn = queuedModelChat.find("composer-pill");
  assert.equal(workingModelBtn.disabled, false, "modelBtn stays enabled while Working");
  workingModelBtn.action();
  await flush();
  const flashChoice = queuedModelChat.button("Gemini 3.8 Flash");
  assert(flashChoice, "model picker lists all models while Working");
  flashChoice.action();
  await flush();
  assert(
    queuedModelChat.calls.some((c) => c.action === "set_model" && c.model === "gemini-3.8-flash"),
    "selecting model while Working dispatches set_model RPC",
  );
  assert.equal(
    queuedModelChat.find("composer-model-name").textContent,
    "Gemini 3.8 Flash",
    "queued model apply updates the composer pill cleanly",
  );
  assert(
    !queuedModelChat.find("chat-model-sheet").descendants().some((n) => String(n.className || "").includes("danger")),
    "queued model apply must not show an error note",
  );
  queuedModelChat.dispose();
  console.log(
    "PASS unbound empty composer stays usable without error, hidden->visible poll queue & input resize, and model selection enabled during liveQuestion/Working",
  );

  // 4) MkKeyboard.keepFocus covers attachment/leading/contextMeter without blocking Send button focus transfer (IME commit).
  const kept = [];
  const imeFx = fixture({
    MkKeyboard: {
      keepFocus(container) {
        kept.push(container);
      },
    },
  });
  await flush();
  const hasNode = (rootNode, target) =>
    rootNode === target || rootNode.descendants().includes(target);
  const sendNode = imeFx.find("primary composer-send");
  const modelNode = imeFx.find("composer-pill");
  const attachNode = imeFx.find("icon-button composer-icon");
  const ctxNode = imeFx.find("composer-context");
  assert(
    !kept.some((c) => hasNode(c, sendNode)),
    "sendBtn must stay outside keepFocus so tapping Send commits IME composition",
  );
  assert(kept.some((c) => hasNode(c, modelNode)));
  assert(kept.some((c) => hasNode(c, attachNode)));
  assert(kept.some((c) => hasNode(c, ctxNode)));
  imeFx.dispose();
  console.log(
    "PASS MkKeyboard.keepFocus protects composer accessories without capturing Send",
  );

  // 5) Phase 1B: Markdown overhaul, zero-dep highlighting, colored Diff sheet, Tab/Enter submit, <dialog> modal model sheet, skeleton & streaming dots.
  {
    let draftSaved = 0;
    const p1b = fixture({
      capabilities: {
        chat_tail: true,
        chat_composer: true,
        composer_models: true,
        command_catalog: true,
      },
      handler: async (req) => {
        if (req.action === "command_catalog")
          return { items: [{ name: "compact", text: "/compact", kind: "Command" }] };
        if (req.action === "composer_models")
          return {
            supported: true,
            current: "m1",
            items: [{ id: "m1", label: "Model 1", efforts: ["low", "high"] }],
          };
        if (req.action === "git")
          return { patch: "@@ -1 +1 @@\n-old\n+new" };
        if (req.action === "chat_poll")
          return {
            generation: "g-p1b",
            agent: "claude",
            bound: true,
            next_offset: 10,
            items: [
              { id: "unk", kind: "unknown_future_kind", text: "ignored" },
              {
                id: "md2",
                kind: "assistant",
                text:
                  "Paragraph line 1\nParagraph line 2\n\n#### H4\n##### H5\n###### H6\n---\n- [ ] todo item\n- [x] **done** ~~old~~ _ital_ snake_case\n  - nested\n| A | B |\n| --- | --- |\n| 1 | 2 |\n```rust\nfn main() { let x = 42; }\n```",
              },
              {
                id: "t1",
                kind: "tool_call",
                tool_name: "Edit",
                file_path: "/work/a.rs",
                text: "edited",
              },
            ],
          };
        return { sent: true };
      },
    });
    p1b.ctx.saveDrafts = () => {
      draftSaved++;
    };
    const skel = p1b.find("chat-skeleton");
    assert.equal(skel.hidden, false, "skeleton shows before first poll settles");
    await flush();
    assert.equal(skel.hidden, true, "skeleton hides once items load");

    const feedNodes = p1b.find("chat-feed").children;
    assert(
      !feedNodes.some((n) => n.className?.includes("unknown_future_kind")),
      "unknown item kinds are skipped cleanly",
    );
    const md = p1b.find("chat-md"),
      mdDesc = md.descendants();
    assert(mdDesc.some((n) => n.tag === "p" && n.textContent === "Paragraph line 1 Paragraph line 2"));
    assert(mdDesc.some((n) => n.tag === "h5" && n.textContent === "H4"));
    assert(mdDesc.some((n) => n.tag === "h6" && n.textContent === "H5"));
    assert(mdDesc.some((n) => n.tag === "hr" && n.className === "chat-hr"));
    assert(mdDesc.some((n) => n.tag === "del" && n.textContent === "old"));
    assert(mdDesc.some((n) => n.tag === "em" && n.textContent === "ital"));
    assert(mdDesc.some((n) => n.className === "chat-task" && n.dataset.checked === "true"));
    assert(mdDesc.some((n) => n.className === "chat-task" && n.dataset.checked === "false"));
    assert(mdDesc.some((n) => n.className === "chat-table-wrap"), "tables use chat-table-wrap not chat-code");
    const codeNode = mdDesc.find((n) => n.tag === "code" && n.textContent.includes("fn main()"));
    assert.equal(codeNode.textContent, "fn main() { let x = 42; }");
    assert(codeNode.descendants().some((n) => n.className === "tok-kw" && n.textContent === "fn"));
    assert(codeNode.descendants().some((n) => n.className === "tok-num" && n.textContent === "42"));

    // Diff sheet uses colored diff-added/diff-deleted/diff-hunk lines
    p1b.button("Current diff").action();
    await flush();
    const sheetPre = p1b.sheets.at(-1).body.children[0];
    assert(sheetPre.descendants().some((n) => n.className?.includes("diff-hunk")));
    assert(sheetPre.descendants().some((n) => n.className?.includes("diff-deleted")));
    assert(sheetPre.descendants().some((n) => n.className?.includes("diff-added")));

    // Tab accepts slash autocomplete and Enter submits when suggestions closed
    p1b.input("/");
    await flush();
    const tabEv = new Event("keydown", { cancelable: true });
    tabEv.key = "Tab";
    p1b.find("chat-input").dispatchEvent(tabEv);
    assert(tabEv.defaultPrevented);
    assert.equal(p1b.find("chat-input").value, "/compact ");
    assert(draftSaved > 0);

    // Streaming dots toggle on Working state
    const dots = p1b.find("chat-streaming-dots"),
      view = p1b.find("chat-view"),
      line = p1b.find("chat-status");
    assert.equal(dots.hidden, true);
    assert.equal(view.dataset.work, undefined);
    p1b.state.sessions.get(7).state = "Working";
    p1b.update();
    assert.equal(dots.hidden, false);
    assert.equal(view.dataset.work, "dots", "the transcript owns the one moving sign of work");
    assert.equal(line.className, "chat-status sr-only", "plain work is not repeated above the composer");
    assert.equal(line.hidden, false, "it is still announced");
    p1b.state.sessions.get(7).state = "Waiting";
    p1b.update();
    assert.equal(dots.hidden, true);
    assert.equal(view.dataset.work, undefined, "header and tab dots move again once the transcript is still");
    assert.equal(line.className, "chat-status", "waiting for you stays in plain sight");

    const enterEv = new Event("keydown", { cancelable: true });
    enterEv.key = "Enter";
    p1b.find("chat-input").dispatchEvent(enterEv);
    await flush();
    assert(enterEv.defaultPrevented);
    assert(p1b.calls.some((c) => c.action === "prompt" && c.text === "/compact "));

    // Model picker renders inside modal <dialog class="chat-model-sheet">
    let modalShown = false;
    const dlg = p1b.find("chat-composer-box").descendants().find((n) => n.tag === "dialog");
    p1b.buttons.find((b) => b.className === "composer-pill").action();
    await flush();
    const mountedDlg = p1b.find("chat-composer-suggestions").descendants().find((n) => n.tag === "dialog");
    assert(mountedDlg && mountedDlg.className === "chat-model-sheet");
    mountedDlg.showModal = () => { modalShown = true; mountedDlg.open = true; };
    assert.equal(dlg, undefined);
    assert.equal(mountedDlg.attrs["aria-modal"], "true");

    p1b.dispose();
    console.log("PASS Phase 1B: Markdown, highlighting, diff sheet, Tab/Enter submit, modal <dialog>, skeleton and streaming dots");
  }

  // Phase 2B: Queue/Steer on Working, 2s Stop cooldown, inline diffs, unread divider, rate-limit banner, live_prompt_reply cards.
  {
    let livePromptPayload = {
      kind: "numbered_menu",
      prompt: "Proceed with this plan?",
      options: [
        { number: 1, label: "Yes, approve plan", selected: true, checked: false },
        { number: 2, label: "No, keep planning", selected: false, checked: false },
      ],
      cursor: 0,
      checked: [],
      is_plan_approval: true,
      allows_other: false,
    };
    let rateLimited = true;
    const routes = [];
    let pollStep = 0;
    let queuedPollData = null;
    const p2b = fixture({
      lang: "en",
      capabilities: {
        chat_tail: true,
        chat_interrupt: true,
        chat_composer: true,
        composer_models: true,
        prompt_steer: true,
        live_prompt_reply: true,
      },
      handler: async (req) => {
        if (req.action === "chat_composer") {
          return {
            agent: "claude",
            supported: true,
            model: "claude-opus-5-5",
            rate_limited: rateLimited,
            live_prompt: livePromptPayload,
          };
        }
        if (req.action === "chat_poll") {
          if (queuedPollData !== null) {
            const d = queuedPollData;
            queuedPollData = null;
            return d;
          }
          pollStep++;
          if (pollStep === 1) {
            return {
              generation: "g-2b",
              agent: "claude",
              bound: true,
              page_start: 0,
              next_offset: 100,
              items: [
                {
                  id: "m1",
                  kind: "user",
                  text: "implement feature",
                },
                {
                  id: "m2",
                  kind: "tool_call",
                  tool_name: "Edit",
                  file_path: "src/lib.rs",
                  text: "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-old\n+new\n",
                },
                {
                  id: "m3",
                  kind: "permission",
                  tool_name: "ExitPlanMode",
                  text: "Proceed with this plan?",
                },
              ],
            };
          }
          if (pollStep === 2) {
            return {
              generation: "g-2b",
              agent: "claude",
              bound: true,
              page_start: 100,
              next_offset: 200,
              items: [
                {
                  id: "m4",
                  kind: "assistant",
                  text: "New unread reply",
                },
              ],
            };
          }
          return {
            generation: "g-2b",
            agent: "claude",
            bound: true,
            page_start: 200,
            next_offset: 200,
            items: [],
          };
        }
        if (req.action === "interrupt") return { interrupted: true };
        return { sent: true };
      },
    });
    p2b.ctx.go = (path) => routes.push(path);
    await flush();

    // WorkRun diff summary
    const diffSummary = p2b.find("chat-run-diff-summary");
    assert(diffSummary.textContent.includes("+1 -1"), "WorkRun header shows +1 -1 diff stats");

    // Rate-limit banner navigates to /accounts on Switch account click
    const rlBanner = p2b.find("chat-rate-limit-banner");
    assert.equal(rlBanner.hidden, false);
    p2b.button("Switch account").action();
    await flush();
    assert.equal(routes.at(-1), "/accounts");

    // ExitPlanMode badge and numbered permission choice dispatch live_prompt_reply
    const planBadge = p2b.find("chat-plan-badge");
    assert.equal(planBadge.textContent, "Plan approval");
    p2b.button("Yes, approve plan").action();
    await flush();
    assert(
      p2b.calls.some(
        (c) =>
          c.action === "live_prompt_reply" &&
          c.choice === 0 &&
          c.expected_prompt === "Proceed with this plan?",
      ),
    );

    // Queue + Steer + 2s Stop cooldown while Working
    p2b.state.sessions.set(7, {
      id: 7,
      state: "Working",
      state_since_unix_ns: "501",
      cwd: "/work",
    });
    p2b.update();
    await flush();
    p2b.input("follow-up task");
    const qBtn = p2b.button("Queue"),
      sBtn = p2b.button("Steer"),
      sendBtn = p2b.find("primary composer-send"),
      stopBtn = p2b.find("secondary composer-stop");
    assert.equal(sendBtn.dataset.mode, "send");
    assert.equal(stopBtn.hidden, false);
    assert.equal(qBtn.hidden, false);
    assert.equal(sBtn.hidden, false);

    qBtn.action();
    await flush();
    assert.equal(p2b.find("chat-input").value, "");
    assert.equal(sendBtn.dataset.mode, "stop");
    assert.equal(stopBtn.hidden, true);
    assert.equal(p2b.find("chat-queued-strip").hidden, false);
    assert.equal(p2b.find("chat-queued-strip").children.length, 1);
    assert(
      p2b
        .find("chat-queued-strip")
        .descendants()
        .some((n) => String(n.className || "").includes("chat-queued-steer")),
      "queued item must expose Steer / Send now button",
    );

    // Queue a second item and tap its inline Steer button to send immediately while Working.
    p2b.input("second queued item");
    qBtn.action();
    await flush();
    assert.equal(p2b.find("chat-queued-strip").children.length, 2);
    const secondRowSteer = p2b
      .find("chat-queued-strip")
      .children[1].descendants()
      .find((n) => String(n.className || "").includes("chat-queued-steer"));
    assert(secondRowSteer, "second queued row exposes Steer button");
    secondRowSteer.action();
    await flush();
    assert.equal(p2b.find("chat-queued-strip").children.length, 1);
    assert(
      p2b.calls.some(
        (c) =>
          c.action === "prompt" &&
          c.text === "second queued item" &&
          c.mode === "steer",
      ),
      "tapping Steer on a queued row dispatches that item with steer mode",
    );

    // Cmd+Enter while Working steers immediately without touching queue
    p2b.input("steer now");
    const cmdEnter = new Event("keydown", { cancelable: true });
    cmdEnter.key = "Enter";
    cmdEnter.metaKey = true;
    p2b.find("chat-input").dispatchEvent(cmdEnter);
    await flush();
    assert(
      p2b.calls.some(
        (c) => c.action === "prompt" && c.text === "steer now" && c.mode === "steer",
      ),
    );

    // Clicking Stop starts cooldown and disables Stop
    sendBtn.dispatchEvent(new Event("click"));
    await flush();
    assert.equal(sendBtn.disabled, true);

    // Leaving Working for Done auto-flushes queued item FIFO
    p2b.state.sessions.set(7, {
      id: 7,
      state: "Done",
      state_since_unix_ns: "502",
      cwd: "/work",
    });
    p2b.update();
    await flush();
    assert(
      p2b.calls.some((c) => c.action === "prompt" && c.text === "follow-up task" && !c.mode),
    );
    assert.equal(p2b.find("chat-queued-strip").hidden, true);

    // Inline UnreadDivider appears only when new items arrive while scrolled up (!following)
    const feed = p2b.find("chat-feed");
    feed.clientHeight = 100;
    Object.defineProperty(feed, "scrollHeight", { value: 1000, configurable: true });
    feed.scrollTop = 200;
    feed.dispatchEvent(new Event("scroll"));
    feed.scrollTop = 40;
    feed.dispatchEvent(new Event("scroll"));
    delete feed.scrollHeight;
    queuedPollData = {
      generation: "g-2b",
      agent: "claude",
      bound: true,
      page_start: 120,
      next_offset: 180,
      items: [{ id: "m-unread", kind: "assistant", text: "New unread reply" }],
    };
    p2b.update();
    await flush();
    assert(
      feed.descendants().some((n) => n.className === "chat-unread-divider"),
      "unread divider appears before new items received while scrolled up",
    );
    p2b.find("chat-jump-bottom").action();
    await flush();
    assert(!feed.descendants().some((n) => n.className === "chat-unread-divider"));

    // Yes/No live permission prompt dispatches yes_no: true on Approve
    livePromptPayload = {
      kind: "yes_no",
      prompt: "Deploy to production? (y/n)",
    };
    queuedPollData = {
      generation: "g-2b",
      agent: "claude",
      bound: true,
      page_start: 150,
      next_offset: 200,
      items: [
        {
          id: "perm-yn",
          kind: "permission",
          tool_name: "Bash",
          text: "Deploy to production? (y/n)",
        },
      ],
    };
    p2b.update();
    await flush();
    p2b.button("Approve").action();
    await flush();
    assert(
      p2b.calls.some(
        (c) =>
          c.action === "live_prompt_reply" &&
          c.yes === true &&
          c.expected_prompt === "Deploy to production? (y/n)",
      ),
    );

    // Without live_prompt_reply capability, permission falls back to historical Confirm in Term card
    const legacy = fixture({
      capabilities: { chat_tail: true, chat_composer: true },
      handler: async (req) => {
        if (req.action === "chat_composer") {
          return {
            agent: "claude",
            supported: true,
            live_prompt: { kind: "yes_no", prompt: "Allow?" },
          };
        }
        return {
          generation: "g-legacy",
          agent: "claude",
          bound: true,
          page_start: 0,
          next_offset: 10,
          items: [{ id: "p-old", kind: "permission", tool_name: "Bash", text: "Allow?" }],
        };
      },
    });
    await flush();
    assert(legacy.button("Confirm in Term"));
    assert(!legacy.buttons.some((b) => b.textContent === "Approve"));
    legacy.dispose();

    // Live Question with allows_other & Other option submits write-in via live_prompt_reply
    livePromptPayload = {
      kind: "numbered_menu",
      prompt: "Pick deployment mode",
      options: [
        { number: 1, label: "Staging", selected: true, checked: false },
        { number: 2, label: "Other", selected: false, checked: false },
      ],
      cursor: 0,
      checked: [],
      is_plan_approval: false,
      allows_other: true,
    };
    queuedPollData = {
      generation: "g-2b",
      agent: "claude",
      bound: true,
      page_start: 200,
      next_offset: 300,
      items: [
        {
          id: "q1",
          kind: "question",
          title: "Deploy",
          text: "Pick deployment mode",
          options: [
            { label: "Staging", description: "" },
            { label: "Other", description: "" },
          ],
        },
      ],
    };
    p2b.update();
    await flush();
    p2b.setQuestion({
      identity: "q-other",
      token: "tok-other",
      title: "Pick deployment mode",
      multiple: false,
      enabled: true,
      choices: [
        { label: "Staging", selected: true },
        { label: "Other", selected: false },
      ],
    });
    await flush();
    const qInput = p2b
      .find("chat-question-options")
      .parentElement.descendants()
      .find((n) => n.tag === "input");
    assert.equal(qInput.hidden, false);
    qInput.value = "Canary 10%";
    qInput.dispatchEvent(new Event("input"));
    p2b.button("Send other").action();
    await flush();
    assert(
      p2b.calls.some(
        (c) =>
          c.action === "live_prompt_reply" &&
          c.choice === 1 &&
          c.custom_text === "Canary 10%",
      ),
    );

    p2b.dispose();
    console.log("PASS Phase 2B: Queue/Steer, Stop cooldown, WorkRun diffs, unread divider, rate-limit banner, live_prompt_reply");
  }

  // Phase 3A: chat_push subscribe/unsubscribe and chat_delta/chat_stale dispatch.
  {
    let pollReply = {
      generation: "g-3a",
      agent: "claude",
      bound: true,
      page_start: 0,
      next_offset: 100,
      items: [{ id: "0:0", kind: "assistant", text: "initial tail" }],
    };
    const p3a = fixture({
      lang: "en",
      capabilities: {
        chat_tail: true,
        chat_push: true,
        chat_composer: true,
        live_prompt_reply: true,
      },
      handler: async (req) => {
        if (req.action === "chat_composer") {
          return { agent: "claude", supported: true, model: "claude-opus-5-5" };
        }
        return pollReply;
      },
    });
    await flush();
    assert(
      p3a.calls.some(
        (c) => c.action === "chat_subscribe" && c.session === 7 && c.offset === 100,
      ),
      "expected initial chat_subscribe after poll",
    );
    const pollsBefore = p3a.calls.filter((c) => c.action === "chat_poll").length;
    const subsBefore = p3a.calls.filter((c) => c.action === "chat_subscribe").length;

    p3a.M.chat.onPush({
      push: "chat_delta",
      session: 7,
      data: {
        generation: "g-3a",
        agent: "claude",
        bound: true,
        page_start: 100,
        next_offset: 160,
        items: [{ id: "100:0", kind: "assistant", text: "pushed delta reply" }],
      },
    });
    await flush();
    assert.equal(p3a.entry.offset, 160);
    assert(p3a.entry.items.some((i) => i.text === "pushed delta reply"));
    assert.equal(p3a.calls.filter((c) => c.action === "chat_poll").length, pollsBefore);
    assert.equal(p3a.calls.filter((c) => c.action === "chat_subscribe").length, subsBefore);

    const statusCallsBefore = p3a.calls.filter((c) => c.action === "chat_composer").length;
    p3a.M.chat.onPush({
      push: "chat_delta",
      session: 7,
      data: {
        generation: "g-3a",
        agent: "claude",
        bound: true,
        page_start: 160,
        next_offset: 200,
        items: [{ id: "160:0", kind: "permission", tool_name: "Bash", text: "Allow?" }],
      },
    });
    await flush();
    assert(
      p3a.calls.filter((c) => c.action === "chat_composer").length > statusCallsBefore,
      "permission delta should trigger status refresh",
    );

    pollReply = {
      generation: "g-3a",
      agent: "claude",
      bound: true,
      page_start: 200,
      next_offset: 240,
      items: [{ id: "200:0", kind: "assistant", text: "stale fallback item" }],
    };
    p3a.M.chat.onPush({ push: "chat_stale", session: 7 });
    await flush();
    assert(p3a.calls.filter((c) => c.action === "chat_poll").length > pollsBefore);
    assert(p3a.entry.items.some((i) => i.text === "stale fallback item"));

    p3a.dispose();
    await flush();
    assert(
      p3a.calls.some((c) => c.action === "chat_unsubscribe" && c.session === 7),
      "dispose should unsubscribe chat push",
    );
    console.log("PASS Phase 3A: chat_subscribe/unsubscribe and chat_delta/chat_stale push client");
  }

  // Phase 3B: In-chat search bar, multi-photo attachments (<=4), and message actions <dialog>.
  {
    const p3b = fixture({
      lang: "en",
      capabilities: { chat_tail: true, chat_composer: true },
      handler: async () => ({
        generation: "g-3b",
        agent: "claude",
        bound: true,
        page_start: 0,
        next_offset: 50,
        items: [
          { id: "0:0", kind: "assistant", text: "alpha first finding" },
          { id: "0:1", kind: "user", text: "alpha second turn" },
          { id: "0:2", kind: "assistant", text: "gamma summary" },
        ],
      }),
    });
    await flush();

    // 1. In-chat search bar toggles, counts, highlights, and navigates hits.
    const searchBar = p3b.find("chat-search-bar");
    assert.equal(searchBar.hidden, true);
    p3b.find("icon-button composer-icon chat-search-toggle").action();
    assert.equal(searchBar.hidden, false);
    const searchInput = p3b.find("chat-search-input");
    searchInput.value = "alpha";
    searchInput.dispatchEvent(new Event("input"));
    assert.equal(p3b.find("chat-search-count muted").textContent, "1 / 2");
    assert.equal(
      p3b.root.descendants().filter((n) => String(n.className || "").includes("chat-search-hit")).length,
      2,
    );
    p3b.button("Next").action();
    assert.equal(p3b.find("chat-search-count muted").textContent, "2 / 2");
    p3b.button("Close").action();
    assert.equal(searchBar.hidden, true);
    assert.equal(
      p3b.root.descendants().filter((n) => String(n.className || "").includes("chat-search-hit")).length,
      0,
    );

    // 2. Multi-attachment (<= 4 photos) sends `photos`, rejects/caps 5th.
    const picker = p3b.root
      .descendants()
      .find((n) => n.tag === "input" && n.type === "file");
    assert.equal(picker.multiple, true);
    let picSeq = 0;
    p3b.prepare = async (_s, file) => ({
      mime: "image/png",
      data: `img-${++picSeq}-${file.name}`,
    });
    picker.files = [{ name: "a.png" }, { name: "b.png" }];
    picker.dispatchEvent(new Event("change"));
    await flush();
    assert.equal(p3b.entry.photo.name, "a.png");
    assert.equal(
      p3b.root.descendants().filter((n) => n.className === "chat-attachment-chip").length,
      2,
    );
    picker.files = [
      { name: "c.png" },
      { name: "d.png" },
      { name: "e.png" },
    ];
    picker.dispatchEvent(new Event("change"));
    await flush();
    assert.equal(p3b.entry.attachments.length, 4);
    assert(p3b.errors.some((e) => e.includes("Maximum 4 photos")));
    p3b.input("send multi");
    p3b.submit();
    await flush();
    const multiPrompt = p3b.calls.find(
      (c) => c.action === "prompt" && c.text === "send multi",
    );
    assert(multiPrompt, "multi-photo prompt must submit");
    assert.equal(multiPrompt.photos.length, 4);
    assert.equal(multiPrompt.photo, undefined);
    assert.equal(p3b.entry.photo, null);

    // 3. Message actions <dialog> sheet quotes into composer and switches to Term.
    const moreButtons = p3b.root
      .descendants()
      .filter((n) => n.className === "icon-button chat-msg-more");
    assert(moreButtons.length >= 2);
    moreButtons[0].action();
    const sheet = p3b.find("chat-actions-sheet");
    assert.equal(sheet.open, true);
    p3b.button("Quote").action();
    assert.equal(sheet.open, false);
    assert.equal(p3b.find("chat-input").value, "> alpha first finding\n\n");

    const termBefore = p3b.term;
    moreButtons[0].action();
    p3b.button("Jump to Term").action();
    assert.equal(p3b.term, termBefore + 1);

    p3b.dispose();
    console.log("PASS Phase 3B: in-chat search, multi-attachment (<=4), and message actions <dialog>");
  }

  // Queued prompt failure preserves text + photo attachments instead of dropping data
  {
    let failNextPrompt = true;
    const fx = fixture({
      capabilities: { chat_tail: true, chat_interrupt: true, prompt_steer: true },
      handler: async (req) => {
        if (req.action === "prompt" && failNextPrompt) {
          throw new Error("Connection interrupted");
        }
        if (req.action === "prompt") return { sent: true };
        if (req.action === "chat_poll") {
          return { generation: "g-q", agent: "claude", bound: true, items: [], page_start: 0, next_offset: 0 };
        }
        return { supported: false };
      },
    });
    fx.state.sessions.set(7, { id: 7, state: "Working", state_since_unix_ns: "1", cwd: "/work" });
    fx.update();
    await flush();

    const picker = fx.root.descendants().find((n) => n.tag === "input" && n.type === "file");
    fx.prepare = async (_s, f) => ({ mime: "image/png", data: `q-${f.name}` });
    picker.files = [{ name: "shot.png" }];
    picker.dispatchEvent(new Event("change"));
    await flush();
    fx.input("queued with photo");
    fx.button("Queue").action();
    await flush();
    assert.equal(fx.find("chat-input").value, "");
    assert.equal(fx.entry.attachments.length, 0);

    // Second queued prompt stays behind while first fails into empty composer draft
    fx.input("second queued");
    fx.button("Queue").action();
    await flush();

    fx.state.sessions.set(7, { id: 7, state: "Done", state_since_unix_ns: "2", cwd: "/work" });
    fx.update();
    await flush();
    assert.equal(
      fx.entry.queuedPrompts[0].text,
      "queued with photo",
      "MPWA-14: failed queued prompt stays at head of queue (FIFO preserved)",
    );
    assert.equal(fx.entry.queuedPrompts[1].text, "second queued");
    assert.equal(fx.entry.queuePaused, true);
    assert.equal(
      fx.calls.filter((c) => c.action === "prompt").length,
      1,
      "second queued item must wait when first fails instead of jumping ahead",
    );
    // Tapping Edit on failed head restores its text + photo into composer draft.
    fx.button("Edit").action();
    await flush();
    assert.equal(fx.find("chat-input").value, "queued with photo");
    assert.equal(fx.state.drafts.get(7), "queued with photo");
    assert.equal(fx.entry.attachments.length, 1);
    assert.equal(fx.entry.attachments[0].prepared.data, "q-shot.png");

    // Case 2: if user already typed a new draft, failed queued prompt returns to head of queue with Retry
    fx.button("Remove queued").action();
    await flush();
    fx.state.sessions.set(7, { id: 7, state: "Working", state_since_unix_ns: "3", cwd: "/work" });
    fx.update();
    await flush();
    // Clear photo and queue a text prompt, then type a new draft
    fx.entry.attachments = [];
    fx.entry.photo = null;
    fx.input("queued kept behind draft");
    fx.button("Queue").action();
    await flush();
    fx.input("brand new draft");

    fx.state.sessions.set(7, { id: 7, state: "Done", state_since_unix_ns: "4", cwd: "/work" });
    fx.update();
    await flush();
    assert.equal(fx.find("chat-input").value, "brand new draft", "new user draft is never overwritten");
    assert.equal(fx.entry.queuedPrompts.length, 1);
    assert.equal(fx.entry.queuedPrompts[0].text, "queued kept behind draft");
    assert.equal(fx.find("chat-queued-strip").hidden, false);

    failNextPrompt = false;
    const retryQueueBtn = fx
      .find("chat-queued-strip")
      .descendants()
      .find((n) => n.textContent === "Retry");
    assert(retryQueueBtn, "paused queued item renders Retry button");
    retryQueueBtn.action();
    await flush();
    assert(
      fx.calls.some((c) => c.action === "prompt" && c.text === "queued kept behind draft"),
      "Retry dispatches the preserved queued item",
    );
    assert.equal(fx.find("chat-queued-strip").hidden, true);
    assert.equal(fx.find("chat-input").value, "brand new draft");

    fx.dispose();
    console.log("PASS failed queued prompts preserve text/photos without dropping or clobbering active drafts");
  }

  // Floating bulk work-process toggle button above jump-to-bottom.
  {
    const iconPaths = (btn) =>
      btn
        .descendants()
        .filter((n) => n.tag === "path")
        .map((n) => n.attrs.d);
    const EXPAND_PATHS = ["m7 15 5 5 5-5", "m7 9 5-5 5 5"];
    const COLLAPSE_PATHS = ["m7 20 5-5 5 5", "m7 4 5 5 5-5"];

    // 1. Hidden when chat has no work process blocks (empty, user/assistant/question/permission only).
    const plain = fixture({ lang: "ko" });
    await flush();
    const plainToggle = plain.find("chat-process-toggle");
    assert(plainToggle, "floating work-process toggle button mounts in chat view");
    assert.equal(plainToggle.hidden, true, "hidden in empty chat");
    await plain.poll({
      generation: "g-plain",
      agent: "claude",
      bound: true,
      next_offset: 3,
      items: [
        { id: "u1", kind: "user", text: "Line\n".repeat(12) },
        { id: "a1", kind: "assistant", text: "```js\nconsole.log(1)\n```" },
        {
          id: "q1",
          kind: "question",
          title: "Pick",
          text: "Choose one",
          options: [{ label: "A" }, { label: "B" }],
        },
      ],
    });
    assert.equal(
      plainToggle.hidden,
      true,
      "hidden when only user/assistant/question cards exist",
    );
    plain.dispose();

    // 2. Visible with work runs + standalone reasoning; syncs with manual toggles, bulk collapse/expand, active Working run, and preserves unrelated disclosures.
    const bulk = fixture({ lang: "ko" });
    bulk.state.sessions.set(7, { id: 7, state: "Working", cwd: "/work" });
    await flush();
    await bulk.poll({
      generation: "g-bulk",
      agent: "agy",
      bound: true,
      next_offset: 9,
      items: [
        { id: "u1", kind: "user", text: "작업 시작해줘" },
        { id: "r0", kind: "reasoning", text: "단독 생각 과정 내용입니다." },
        { id: "a0", kind: "assistant", text: "첫 번째 단계입니다.\n다음으로 도구를 실행합니다." },
        {
          id: "t1",
          kind: "tool_call",
          call_id: "c1",
          tool_name: "read_file",
          file_path: "/work/a.rs",
        },
        { id: "tr1", kind: "tool_result", call_id: "c1", text: "ok" },
        {
          id: "q1",
          kind: "question",
          title: "Confirm",
          text: "Proceed?",
          options: [{ label: "Yes" }, { label: "No" }],
        },
        { id: "a1", kind: "assistant", text: "두 번째 작업 진행합니다." },
        { id: "r2", kind: "reasoning", text: "진행 중 생각" },
        {
          id: "t2",
          kind: "tool_call",
          call_id: "c2",
          tool_name: "run_command",
          title: "cargo nextest",
          text: "cargo nextest",
        },
      ],
    });

    const toggleBtn = bulk.find("chat-process-toggle");
    const jumpBtn = bulk.find("chat-jump-bottom");
    const runs = bulk.root
      .descendants()
      .filter((n) => n.className === "chat-tool-run");
    const standaloneReasoning = bulk
      .find("chat-feed")
      .children.find((n) => n.className === "chat-card chat-reasoning")
      ?.children?.[0];
    const pastQuestion = bulk.find("chat-past-question");
    assert.equal(runs.length, 2, "two work runs (completed + active Working)");
    assert(standaloneReasoning, "standalone top-level reasoning exists");
    assert.equal(runs[1].dataset.active, "true", "tail run is active Working");
    assert.equal(jumpBtn.hidden, true, "jump button is hidden while following at bottom");
    assert.equal(
      toggleBtn.hidden,
      false,
      "work-process toggle remains visible even when jump button is hidden",
    );
    assert.equal(toggleBtn.dataset.expanded, "false");
    assert.equal(toggleBtn.attrs["aria-pressed"], "false");
    assert.equal(toggleBtn.attrs["aria-label"], "작업 과정 모두 펼치기");
    assert.equal(toggleBtn.title, "작업 과정 모두 펼치기");
    assert.deepEqual(iconPaths(toggleBtn), EXPAND_PATHS);

    // Open pastQuestion independently to prove bulk toggle never touches unrelated disclosures.
    pastQuestion.open = true;
    pastQuestion.dispatchEvent(new Event("toggle"));
    assert.equal(
      toggleBtn.dataset.expanded,
      "false",
      "opening a question card does not flip work-process toggle state",
    );

    // Bulk expand when all work processes are closed.
    toggleBtn.action();
    assert.equal(runs[0].open, true);
    assert.equal(runs[1].open, true);
    assert.equal(standaloneReasoning.open, true);
    assert.equal(
      standaloneReasoning.children.length,
      2,
      "bulk expand synchronously populates lazy reasoning body",
    );
    assert.equal(toggleBtn.dataset.expanded, "true");
    assert.equal(toggleBtn.attrs["aria-pressed"], "true");
    assert.equal(toggleBtn.attrs["aria-label"], "작업 과정 모두 접기");
    assert.equal(toggleBtn.title, "작업 과정 모두 접기");
    assert.deepEqual(iconPaths(toggleBtn), COLLAPSE_PATHS);
    assert.equal(pastQuestion.open, true, "unrelated question card stays open");

    // Bulk collapse closes everything including active Working run.
    toggleBtn.action();
    assert.equal(runs[0].open, false);
    assert.equal(runs[1].open, false);
    assert.equal(standaloneReasoning.open, false);
    assert.equal(toggleBtn.dataset.expanded, "false");
    assert.equal(toggleBtn.attrs["aria-label"], "작업 과정 모두 펼치기");
    assert.deepEqual(iconPaths(toggleBtn), EXPAND_PATHS);
    assert.equal(pastQuestion.open, true, "unrelated question card is untouched on collapse");

    // Manually opening a single run (the active Working run) switches button to collapse-all, and clicking closes it.
    runs[1].open = true;
    runs[1].dispatchEvent(new Event("toggle"));
    assert.equal(toggleBtn.dataset.expanded, "true");
    assert.equal(toggleBtn.attrs["aria-label"], "작업 과정 모두 접기");
    assert.deepEqual(iconPaths(toggleBtn), COLLAPSE_PATHS);

    // Manually closing that run switches button back to expand-all.
    runs[1].open = false;
    runs[1].dispatchEvent(new Event("toggle"));
    assert.equal(toggleBtn.dataset.expanded, "false");
    assert.equal(toggleBtn.attrs["aria-label"], "작업 과정 모두 펼치기");

    // Manually open 1 of 3 targets, then bulk click collapses all.
    runs[0].open = true;
    runs[0].dispatchEvent(new Event("toggle"));
    assert.equal(toggleBtn.dataset.expanded, "true");
    toggleBtn.action();
    assert.equal(runs[0].open, false);
    assert.equal(runs[1].open, false);
    assert.equal(standaloneReasoning.open, false);
    assert.equal(toggleBtn.dataset.expanded, "false");

    // 3. Session switch isolates toggle state per session (no state leak from session 7 to session 8).
    toggleBtn.action(); // Expand all on session 7
    assert.equal(toggleBtn.dataset.expanded, "true");
    bulk.dispose();

    bulk.state.sessions.set(8, { id: 8, state: "Waiting", cwd: "/work2" });
    const s7Items = bulk.entry.items.slice();
    bulk.handler = async (req) =>
      req.action === "chat_poll"
        ? req.session === 8
          ? {
              generation: "g-s8",
              agent: "claude",
              bound: true,
              next_offset: 2,
              items: [
                { id: "s8-u", kind: "user", text: "다른 세션" },
                { id: "s8-t", kind: "tool_call", tool_name: "read_file", file_path: "/work2/b.rs" },
              ],
            }
          : {
              generation: "g-bulk",
              agent: "agy",
              bound: true,
              next_offset: s7Items.length,
              items: s7Items,
            }
        : { sent: true };
    const s8View = bulk.M.chat.mount(bulk.root, { ctx: bulk.ctx, sessionId: 8 });
    await flush();
    const s8Toggle = bulk.find("chat-process-toggle");
    const s8Run = bulk.find("chat-tool-run");
    assert.equal(s8Run.open, false, "new session starts collapsed without leaking previous session state");
    assert.equal(s8Toggle.hidden, false);
    assert.equal(s8Toggle.dataset.expanded, "false");
    assert.equal(s8Toggle.attrs["aria-label"], "작업 과정 모두 펼치기");
    s8View.unmount();

    // Switching back to session 7 restores session 7's open state accurately.
    const s7Back = bulk.M.chat.mount(bulk.root, { ctx: bulk.ctx, sessionId: 7 });
    await flush();
    assert.equal(bulk.find("chat-process-toggle").dataset.expanded, "true");
    assert.equal(bulk.find("chat-process-toggle").attrs["aria-label"], "작업 과정 모두 접기");
    s7Back.unmount();

    // 4. English locale labels.
    const en = fixture({ lang: "en" });
    await flush();
    await en.poll({
      generation: "g-en",
      agent: "claude",
      bound: true,
      next_offset: 1,
      items: [{ id: "t1", kind: "tool_call", tool_name: "read_file", file_path: "/a" }],
    });
    const enBtn = en.find("chat-process-toggle");
    assert.equal(enBtn.attrs["aria-label"], "Expand all work steps");
    enBtn.action();
    assert.equal(enBtn.attrs["aria-label"], "Collapse all work steps");
    en.dispose();

    console.log(
      "PASS floating bulk work-process toggle: visibility, expand/collapse all, manual sync, active run, unrelated disclosures, i18n, and session isolation",
    );
  }

  // Sweep W2 regressions: MB-21, MB-27, MB-28, MB-57, MB-58, MB-59, MB-64.
  {
    // MB-57: isEntryPinned treats queuedPrompts as pinned.
    const fPin = fixture({});
    assert.equal(fPin.M.chat.isEntryPinned({ mounts: 0, queuedPrompts: [{ id: 1, text: "queued" }] }), true, "MB-57: queuedPrompts pins chat entry");
    fPin.dispose();

    // MB-58: 10-digit epoch-second timestamps render in actual year, not 1970-01-21.
    const fTime = fixture({
      handler: async (req) =>
        req.action === "chat_poll"
          ? {
              bound: true,
              agent: "agy",
              items: [{ id: "agy-1", kind: "assistant", text: "Hi", at: "1735689600" }],
              next_offset: 1,
              reset: false,
            }
          : {},
    });
    await flush();
    const timeEl = fTime.find("chat-time");
    assert(timeEl, "MB-58: chat-time element rendered");
    assert(timeEl.attrs.datetime.startsWith("2025-01-01"), `MB-58: expected 2025-01-01, got ${timeEl.attrs.datetime}`);
    fTime.dispose();

    // MB-28: syncReadScope() nulling entry.progress during in-flight prompt does not throw TypeError.
    let resolvePrompt;
    const fProg = fixture({
      handler: (req) => {
        if (req.action === "prompt") return new Promise((r) => { resolvePrompt = r; });
        return Promise.resolve({ bound: true, agent: "claude", items: [], next_offset: 0, reset: false });
      },
    });
    await flush();
    fProg.input("hello");
    fProg.submit();
    await flush();
    // Change read scope mid-RPC -> syncReadScope() sets entry.progress = null
    fProg.state.sessions.set(7, { id: 7, agent: "claude", cwd: "/other-cwd", groupKey: "g2", state: "Done" });
    fProg.update();
    assert.equal(fProg.entry.progress, null, "MB-28: syncReadScope cleared entry.progress");
    resolvePrompt({ ok: true });
    await flush();
    assert.equal(fProg.errors.length, 0, "MB-28: no TypeError when entry.progress cleared mid-RPC");
    assert.equal(fProg.state.drafts.has(7), false, "MB-28: draft still cleared on prompt resolve");
    fProg.dispose();

    // MB-21: Multi-photo preparation passes adaptive maxBytes and oversized combined payload rejects cleanly before RPC.
    const photoOptsLog = [];
    const fPhoto = fixture({
      handler: async () => ({ bound: true, agent: "claude", items: [], next_offset: 0, reset: false }),
    });
    await flush();
    fPhoto.prepare = async (_s, file, opts) => {
      photoOptsLog.push({ name: file.name, opts });
      return { mime: "image/jpeg", data: "A".repeat(400000) };
    };
    const picker = fPhoto.root.descendants().find((n) => n.tag === "input" && n.type === "file");
    picker.files = [{ name: "p1.jpg", type: "image/jpeg", size: 100 }, { name: "p2.jpg", type: "image/jpeg", size: 100 }];
    picker.dispatchEvent(new Event("change"));
    await flush();
    assert(photoOptsLog.some((x) => x.opts && x.opts.maxBytes === Math.floor((480 * 1024) / 2)), "MB-21: multi-photo passes shared raw byte budget maxBytes");
    // Combined two 400KB base64 (~600KB raw > 512KB) must fail cleanly before ctx.rpc
    fPhoto.submit();
    await flush();
    assert.equal(fPhoto.calls.filter((c) => c.action === "prompt").length, 0, "MB-21: oversized combined photos rejected before rpc");
    assert(fPhoto.errors.some((e) => String(e).includes("Photos are too large")), "MB-21: shows clear combined photo limit error");
    fPhoto.dispose();

    // MB-27 (chat.js): botSession keeps ownsEntry true across snapshot wipe and upgrades synthetic -> real without clearing transcript.
    const fBot = fixture({
      session: { id: 7, agent: "claude", groupKey: "bot:b1", state: "Done", _synthetic: true },
      botSession: true,
      handler: async (req) =>
        req.action === "chat_poll"
          ? { bound: true, agent: "claude", items: [{ id: "m1", kind: "assistant", text: "Bot reply" }], next_offset: 1, reset: false }
          : {},
    });
    await flush();
    assert(fBot.find("chat-feed").textContent.includes("Bot reply"));
    // Wipe state.sessions (snapshot excluded bot session)
    fBot.state.sessions = new Map();
    fBot.update();
    await flush();
    assert(fBot.find("chat-feed").textContent.includes("Bot reply"), "MB-27: botSession keeps transcript when excluded from snapshot");
    // Real session arrives with different cwd/groupKey -> must NOT clear transcript
    fBot.state.sessions.set(7, { id: 7, agent: "claude", cwd: "/bots/b1", groupKey: "hex-real", state: "Done" });
    fBot.update();
    await flush();
    assert.equal(fBot.entry.items.length, 1, "MB-27: synthetic -> real session upgrade preserves transcript without clearTranscript wipe");
    fBot.dispose();

    // MB-59: clearTranscript re-observes composer as well as feed.
    const observed = [];
    const fResize = fixture({
      handler: async () => ({ bound: true, agent: "claude", items: [], next_offset: 0, reset: false }),
      ResizeObserver: class {
        observe(el) { observed.push(el.className); }
        disconnect() { observed.push("disconnect"); }
      },
    });
    await flush();
    fResize.state.sessions.set(7, { id: 7, agent: "claude", cwd: "/changed", groupKey: "g-changed", state: "Done" });
    fResize.update();
    await flush();
    const afterDisconnect = observed.slice(observed.lastIndexOf("disconnect") + 1);
    assert(afterDisconnect.some((c) => String(c).includes("chat-feed")), "MB-59: clearTranscript re-observes feed");
    assert(afterDisconnect.some((c) => String(c).includes("chat-composer")), "MB-59: clearTranscript re-observes composer");
    fResize.dispose();

    // MB-64: double-tapping non-icon copyText button restores original label ("Copy answer"), not "Copied".
    const fCopy = fixture({
      handler: async (req) =>
        req.action === "chat_poll"
          ? {
              bound: true,
              agent: "claude",
              items: [{ id: "q1", kind: "question", text: "Pick?", options: ["Yes", "No"] }],
              next_offset: 1,
              reset: false,
            }
          : {},
    });
    await flush();
    const optBtn = fCopy.root.descendants().find((b) => b.tag === "button" && String(b.textContent || "").includes("Yes"));
    if (optBtn) {
      optBtn.action();
      await flush();
      const copyBtn = fCopy.button("Copy answer");
      assert(copyBtn, "MB-64: Copy answer button rendered");
      copyBtn.action();
      await flush();
      assert.equal(copyBtn.textContent, "Copied");
      // Second tap while still showing "Copied"
      copyBtn.action();
      await flush();
      assert.equal(copyBtn.dataset.copyLabel, "Copy answer", "MB-64: original label preserved on double-tap");
      // Fire reset timer -> must restore "Copy answer", NOT "Copied"
      for (const fn of [...fCopy.timers.values()]) {
        if (fn.ms === 1500) fn();
      }
      assert.equal(copyBtn.textContent, "Copy answer", "MB-64: timer restores original label Copy answer");
    }
    fCopy.dispose();
    console.log("PASS sweep W2 chat regressions: MB-21, MB-27, MB-28, MB-57, MB-58, MB-59, MB-64");

    // R2M-12: Multi-select photoPicker gives ALL selected photos the shared per-photo budget up front,
    // AND adding a second photo while the first is still pending re-triggers the pending photo at half budget.
    {
      const calls = [];
      const fMulti = fixture({
        handler: async () => ({ bound: true, agent: "claude", items: [], next_offset: 0, reset: false }),
      });
      await flush();
      fMulti.prepare = async (_s, file, opts) => {
        calls.push({ name: file.name, maxBytes: opts?.maxBytes ?? null });
        return { mime: "image/jpeg", data: "A".repeat(1000) };
      };
      const picker = fMulti.root.descendants().find((n) => n.tag === "input" && n.type === "file");
      picker.files = [
        { name: "m1.jpg", type: "image/jpeg", size: 100 },
        { name: "m2.jpg", type: "image/jpeg", size: 100 },
        { name: "m3.jpg", type: "image/jpeg", size: 100 },
      ];
      picker.dispatchEvent(new Event("change"));
      await flush();
      const expectedThird = Math.floor((480 * 1024) / 3);
      assert.equal(calls.length, 3, "R2M-12: 3 photos prepared once each with final 3-way cap");
      assert(calls.every((c) => c.maxBytes === expectedThird), `R2M-12: all 3 photos got maxBytes=${expectedThird}, got ${JSON.stringify(calls)}`);
      fMulti.dispose();

      // Sequential pick while Photo 1 is STILL pending: Photo 1 must be re-triggered with half budget and ignore stale oversized completion.
      const seqCalls = [];
      let resolveFirstStale = null;
      const fSeq = fixture({
        handler: async () => ({ bound: true, agent: "claude", items: [], next_offset: 0, reset: false }),
      });
      await flush();
      fSeq.prepare = (_s, file, opts) => {
        seqCalls.push({ name: file.name, maxBytes: opts?.maxBytes ?? null });
        if (file.name === "s1.jpg" && !opts?.maxBytes) {
          return new Promise((r) => {
            resolveFirstStale = () => r({ mime: "image/jpeg", data: "B".repeat(600000) });
          });
        }
        return Promise.resolve({ mime: "image/jpeg", data: "C".repeat(200000) });
      };
      const pSeq = fSeq.root.descendants().find((n) => n.tag === "input" && n.type === "file");
      pSeq.files = [{ name: "s1.jpg", type: "image/jpeg", size: 100 }];
      pSeq.dispatchEvent(new Event("change"));
      // Photo 1 is still pending; pick Photo 2 immediately.
      pSeq.files = [{ name: "s2.jpg", type: "image/jpeg", size: 100 }];
      pSeq.dispatchEvent(new Event("change"));
      resolveFirstStale?.();
      await flush();
      const half = Math.floor((480 * 1024) / 2);
      assert(
        seqCalls.some((c) => c.name === "s1.jpg" && c.maxBytes === half),
        `R2M-12: pending s1.jpg re-triggered with maxBytes=${half}, calls=${JSON.stringify(seqCalls)}`,
      );
      assert.equal(fSeq.entry.attachments[0].prepared.data.length, 200000, "R2M-12: stale oversized pending s1.jpg resolution discarded");
      fSeq.dispose();
    }

    // R2M-13 + R2M-24: Live question card syncs write-in inputs when chat_composer resolves after chat_poll,
    // guards agent match, and chat_composer error on forced poll refresh never causes unhandledRejection.
    {
      let resolveComposer = null;
      const fQ = fixture({
        capabilities: { chat_composer: true, live_prompt_reply: true },
        handler: (req) => {
          if (req.action === "chat_poll") {
            return Promise.resolve({
              bound: true,
              agent: "claude",
              items: [
                {
                  id: "q-r2m13",
                  kind: "question",
                  title: "Target",
                  text: "Choose target",
                  options: [{ label: "Staging" }, { label: "Other" }],
                },
              ],
              next_offset: 1,
              reset: false,
            });
          }
          if (req.action === "chat_composer") {
            return new Promise((r) => {
              resolveComposer = r;
            });
          }
          return Promise.resolve({});
        },
      });
      await flush();
      fQ.setQuestion({
        identity: "q-r2m13",
        token: "tok-13",
        title: "Choose target",
        enabled: true,
        multiple: false,
        choices: [{ label: "Staging", selected: true }, { label: "Other", selected: false }],
      });
      await flush();
      const otherBtn = fQ.root.descendants().find((n) => String(n.className || "").includes("chat-other-submit"));
      assert(otherBtn, "R2M-13: Send other button exists on question card");
      assert.equal(otherBtn.hidden, true, "R2M-13: hidden before chat_composer delivers live_prompt");
      // Mismatched agent composerStatus must NOT unhide Send other.
      resolveComposer?.({
        agent: "codex",
        supported: true,
        model: "gpt-5",
        live_prompt: { kind: "numbered_menu", allows_other: true, prompt: "Choose target" },
      });
      await flush();
      assert.equal(otherBtn.hidden, true, "R2M-13: mismatched agent does not unhide write-in");
      // Now resolve a fresh chat_composer with matching agent -> syncAgent calls card._syncQuestion and unhides write-in.
      fQ.entry.composerStatusAt = 0;
      fQ.update();
      await flush();
      resolveComposer?.({
        agent: "claude",
        supported: true,
        model: "claude-sonnet-4",
        live_prompt: { kind: "numbered_menu", allows_other: true, prompt: "Choose target" },
      });
      await flush();
      assert.equal(otherBtn.hidden, false, "R2M-13: syncAgent calls card._syncQuestion and unhides Send other");
      // Also verify mismatched agent directly on entry.composerStatus keeps write-in hidden after syncQuestion.
      fQ.entry.composerStatus = {
        agent: "codex",
        supported: true,
        model: "gpt-5",
        live_prompt: { kind: "numbered_menu", allows_other: true, prompt: "Choose target" },
      };
      fQ.update();
      await flush();
      assert.equal(otherBtn.hidden, true, "R2M-13: guard entry.composerStatus.agent === chatAgent() hides write-in on mismatch");
      fQ.dispose();

      // R2M-24: Forced refreshStatus(true) and coalesced refreshStatus(false) catch rejections cleanly.
      let unhandled = 0;
      const onUnhandled = () => { unhandled++; };
      process.on("unhandledRejection", onUnhandled);
      try {
        let rejectComposer;
        const fErr = fixture({
          capabilities: { chat_composer: true },
          handler: (req) => {
            if (req.action === "chat_poll") {
              return Promise.resolve({
                bound: true,
                agent: "claude",
                items: [{ id: "perm-r2m24", kind: "permission", text: "Allow tool?" }],
                next_offset: 1,
                reset: false,
              });
            }
            if (req.action === "chat_composer") {
              return new Promise((_, reject) => {
                rejectComposer = () => reject(Error("composer boom"));
              });
            }
            return Promise.resolve({});
          },
        });
        await flush();
        fErr.update();
        await flush();
        rejectComposer?.();
        await flush();
        await new Promise((r) => setTimeout(r, 20));
        assert.equal(unhandled, 0, "R2M-24: failing forced and coalesced refreshStatus must not trigger unhandledRejection");
        fErr.dispose();
      } finally {
        process.off("unhandledRejection", onUnhandled);
      }
      console.log("PASS sweep R2 chat regressions: R2M-12, R2M-13, R2M-24");

      // Regression: short assistant message followed by a long/multiline assistant message and a tool_call
      // must not mark the earlier short assistant message as an orphaned foldable note that passes null to insertBefore.
      let orphanUnhandled = 0;
      const onOrphanUnhandled = () => { orphanUnhandled++; };
      process.on("unhandledRejection", onOrphanUnhandled);
      try {
        const fOrphan = fixture({
          capabilities: { chat_tail: true },
          handler: async (req) => {
            if (req.action === "chat_poll" && req.latest) {
              return {
                generation: "g-orphan",
                agent: "claude",
                bound: true,
                page_start: 100,
                next_offset: 200,
                items: [
                  { id: "a1", kind: "assistant", text: "Short intro." },
                  { id: "a2", kind: "assistant", text: "Line one\nLine two with details." },
                  { id: "t1", kind: "tool_call", tool_name: "Bash", text: "ls" },
                  { id: "t2", kind: "tool_result", tool_name: "Bash", text: "ok" },
                ],
              };
            }
            if (req.action === "chat_poll") {
              return {
                generation: "g-orphan",
                agent: "claude",
                bound: true,
                page_start: 0,
                next_offset: 100,
                items: [
                  { id: "u0", kind: "user", text: "run check" },
                ],
              };
            }
            return {};
          },
        });
        await flush();
        await new Promise((r) => setTimeout(r, 20));
        const feed = fOrphan.find("chat-feed");
        assert(
          feed.children.every((node) => node !== null && node !== undefined),
          "feed never receives a null child when a short assistant precedes a non-foldable assistant and tool_call",
        );
        assert(
          feed.children.some(
            (n) =>
              n.tag === "article" &&
              [n, ...n.descendants()].some((d) =>
                String(d.textContent || "").includes("Short intro."),
              ),
          ),
          "short assistant message separated by a non-foldable assistant message renders as a normal card",
        );
        assert.equal(orphanUnhandled, 0, "fillHistory/loadEarlier must not emit unhandledRejection");
        fOrphan.dispose();
      } finally {
        process.off("unhandledRejection", onOrphanUnhandled);
      }
      console.log("PASS regression: orphaned foldable note across non-foldable assistant and loadEarlier");
    }
    // MOB-02, MOB-04, MOB-07, MOB-16 regressions in chat.js
    {
      let voiceOpts = null;
      let voiceCleaned = 0;
      const fMob = fixture({
        capabilities: { composer_models: true, chat_composer: true },
        voice: {
          attach(_ta, _host, opts) {
            voiceOpts = opts;
            return {
              el: null,
              onSend() {},
              setDisabled() {},
              cleanup() {
                voiceCleaned++;
              },
            };
          },
        },
        handler: async (req) => {
          if (req.action === "chat_poll") {
            return {
              generation: "g-mob",
              agent: "claude",
              bound: true,
              next_offset: 10,
              items: [
                { id: "m1", kind: "assistant", text: "alpha hit one" },
                { id: "m2", kind: "assistant", text: "alpha hit two" },
              ],
            };
          }
          if (req.action === "chat_composer_status") {
            return { supported: true, models: [{ id: "m1", label: "M1" }], effort_supported: false };
          }
          if (req.action === "composer_models") {
            return { supported: true, items: [{ id: "m1", label: "M1" }] };
          }
          return {};
        },
      });
      await flush();
      // MOB-02: invoking voice onInsert calls sizeInput(true) without throwing ReferenceError.
      assert(voiceOpts && typeof voiceOpts.onInsert === "function", "MOB-02: voice.attach receives onInsert");
      assert.doesNotThrow(() => voiceOpts.onInsert("dictated phrase"), "MOB-02: onInsert must not throw ReferenceError");
      // MOB-07: chooseModel() blurs document.activeElement before opening model sheet.
      let blurred = 0;
      const inputEl = fMob.find("chat-input");
      inputEl.blur = () => { blurred++; };
      fMob.doc.activeElement = inputEl;
      const modelBtn = fMob.find("composer-model-name")?.parentElement;
      assert(modelBtn && typeof modelBtn.action === "function", "model button exists");
      modelBtn.action();
      await flush();
      assert(blurred >= 1, "MOB-07: chooseModel() blurs activeElement before opening model sheet");
      // MOB-16: Chat Search Enter ignored during IME composition (isComposing / keyCode 229).
      const searchToggle = fMob.root.descendants().find((n) => n.attrs?.["aria-label"] === "Search messages");
      searchToggle?.action?.();
      await flush();
      const searchIn = fMob.find("chat-search-input");
      assert(searchIn, "chat search input exists");
      searchIn.value = "alpha";
      searchIn.dispatchEvent(new Event("input"));
      const countEl = fMob.find("chat-search-count");
      const beforeCount = countEl?.textContent;
      searchIn.dispatchEvent(Object.assign(new Event("keydown", { cancelable: true }), { key: "Enter", isComposing: true }));
      assert.equal(countEl?.textContent, beforeCount, "MOB-16: Enter with isComposing must not step search");
      searchIn.dispatchEvent(Object.assign(new Event("keydown", { cancelable: true }), { key: "Enter", keyCode: 229 }));
      assert.equal(countEl?.textContent, beforeCount, "MOB-16: Enter with keyCode 229 must not step search");
      // MOB-04: chat unmount calls voiceCtl.cleanup().
      fMob.dispose();
      assert.equal(voiceCleaned, 1, "MOB-04: chat unmount cleans up voiceCtl");
      console.log("PASS MOB-02/MOB-04/MOB-07/MOB-16 chat voice insert, unmount cleanup, model blur & search IME guard");
    }

    // PR-1 v0.4.0 regressions: P0-1 Stop cooldown re-enable, P0-2 /clear 1st-Enter & queue purge,
    // P0-3 Claude no-effort-in-set_model + error preserves list, MPWA-07 gapped push, MPWA-08 scroll,
    // MPWA-10 TUI-only live_prompt & allows_other, MPWA-13 file:// chips, MPWA-14 FIFO queue, MPWA-15 att.error, MPWA-16 table \|.
    {
      // P0-1: Stop cooldown re-enables after 1.8s while still Working so stuck turns can be interrupted again.
      let nowStop = 50000;
      const p01 = fixture({
        Date: { now: () => nowStop },
        capabilities: { chat_interrupt: true },
        handler: async (req) =>
          req.action === "interrupt"
            ? { interrupted: true }
            : { generation: "g-p01", agent: "agy", bound: true, items: [], next_offset: req.offset || 0 },
      });
      await flush();
      p01.state.sessions.set(7, { id: 7, state: "Working", state_since_unix_ns: "9001", cwd: "/work" });
      p01.update();
      await flush();
      const sb = p01.find("primary composer-send");
      assert.equal(sb.dataset.mode, "stop");
      sb.dispatchEvent(new Event("click"));
      await flush();
      assert.equal(p01.calls.filter((c) => c.action === "interrupt").length, 1);
      assert.equal(sb.disabled, true, "P0-1: Stop disabled during 1.8s cooldown");
      nowStop += 1850;
      const cdTimer = [...p01.timers.entries()].find(([, fn]) => fn.ms === 1800);
      if (cdTimer) {
        p01.timers.delete(cdTimer[0]);
        cdTimer[1]();
      } else {
        p01.update();
      }
      await flush();
      assert.equal(sb.disabled, false, "P0-1: Stop re-enables after cooldown expires while still Working");
      sb.dispatchEvent(new Event("click"));
      await flush();
      assert.equal(p01.calls.filter((c) => c.action === "interrupt").length, 2, "P0-1: second Stop fires after cooldown");
      p01.dispose();

      // P0-2: /clear executes on 1st Enter even with suggestions open, empty No matches doesn't block submit, and cleared purges queue.
      const p02 = fixture({
        capabilities: { command_catalog: true, chat_tail: true },
        handler: async (req) => {
          if (req.action === "command_catalog")
            return { items: [{ name: "clear", text: "/clear", kind: "Command", scope: "Built-in", description: "Clear the conversation and start fresh" }] };
          if (req.action === "prompt")
            return { sent: true, cleared: req.text.trim() === "/clear" };
          return { generation: "g-p02", agent: "codex", bound: true, items: [{ id: "u1", kind: "user", text: "old" }], next_offset: 10 };
        },
      });
      await flush();
      p02.entry.queuedPrompts = [{ id: 1, text: "queued before clear", attachments: [] }];
      p02.entry.queuePaused = true;
      p02.entry.questionDraft = { identity: "q1", selected: [0] };
      p02.input("/clear");
      await flush();
      key(p02, "Enter");
      await flush();
      assert(
        p02.calls.some((c) => c.action === "prompt" && c.text === "/clear"),
        "P0-2: 1st Enter on /clear submits immediately",
      );
      assert.equal(p02.entry.queuedPrompts.length, 0, "P0-2: cleared purges queuedPrompts");
      assert.equal(p02.entry.queuePaused, false, "P0-2: cleared resets queuePaused");
      assert.equal(p02.entry.questionDraft, null, "P0-2: cleared resets questionDraft");
      // Defect #3: status strip lives outside composer-leading so it cannot crush the model pill on narrow viewports.
      const statusNode = p02.find("chat-status"),
        leadingNode = p02.find("composer-leading"),
        boxNode = p02.find("chat-composer-box");
      assert(statusNode && leadingNode && boxNode, "composer layout nodes exist");
      assert(
        !leadingNode.children.includes(statusNode) && boxNode.descendants().includes(statusNode),
        "chat-status is separated from composer-leading inside chat-composer-box",
      );
      // Empty No matches popover must not block normal slash submit.
      p02.input("/unknowncmd");
      await flush();
      p02.submit();
      await flush();
      assert(
        p02.calls.some((c) => c.action === "prompt" && c.text === "/unknowncmd"),
        "P0-2: empty No matches popover never blocks form submit",
      );
      p02.dispose();

      // Blocker #2: in-flight chat_poll returning bound:false across /clear must never show "Transcript changed" or "Back to latest".
      let clearPollSeq = 0;
      const stalePoll = deferred();
      const clearPrompt = deferred();
      let isCleared = false;
      const race = fixture({
        capabilities: { chat_tail: true, chat_composer: true, composer_models: true },
        handler: async (req) => {
          if (req.action === "chat_composer")
            return { agent: "agy", model: "gemini-4-neon", model_label: "Gemini 4 Neon", effort: "medium", effort_supported: true, supported: true };
          if (req.action === "prompt") {
            isCleared = true;
            return clearPrompt.promise;
          }
          if (req.action === "chat_poll") {
            clearPollSeq++;
            if (clearPollSeq === 1)
              return { generation: "g-before", agent: "agy", bound: true, items: [{ id: "u1", kind: "user", text: "hi" }], next_offset: 10, page_start: 0 };
            if (clearPollSeq === 2) return stalePoll.promise;
            return { generation: "", agent: "agy", bound: false, items: [], next_offset: 0, page_start: 0 };
          }
          return { ok: true };
        },
      });
      await flush();
      assert.equal(race.entry.items.length, 1);
      // Start an in-flight chat_poll BEFORE /clear resolves.
      for (const fn of [...race.timers.values()]) fn();
      await flush();
      assert.equal(clearPollSeq, 2, "in-flight poll started before /clear");
      // Submit /clear while poll #2 is in flight.
      race.input("/clear");
      race.submit();
      await flush();
      // Case A: stale poll resolves with bound:false while /clear is still in flight, then /clear resolves.
      stalePoll.resolve({ generation: "", agent: "agy", bound: false, items: [], next_offset: 0, page_start: 0 });
      await flush();
      clearPrompt.resolve({ sent: true, cleared: true });
      await flush();
      assert.equal(race.entry.items.length, 0, "cleared transcript is empty");
      assert.equal(race.entry.latestRecovery, false, "latestRecovery stays false after /clear");
      assert.equal(race.button("Back to latest").hidden, true, "Back to latest hidden after /clear");
      const pollBanner = race.root.descendants().find((n) => n.className === "chat-actions" && n.attrs?.role === "status");
      assert.equal(pollBanner.hidden, true, "poll error banner stays hidden after /clear race");
      assert(!race.root.textContent.includes("Transcript changed"), "no Transcript changed banner after /clear");
      race.dispose();

      // Case B: stale poll from BEFORE /clear resolves AFTER rpcRes.cleared (epoch fence must discard it).
      let raceBSeq = 0;
      const raceBStale = deferred();
      const raceB = fixture({
        capabilities: { chat_tail: true, chat_composer: true },
        handler: async (req) => {
          if (req.action === "chat_composer") return { agent: "agy", supported: true };
          if (req.action === "prompt") return { sent: true, cleared: true };
          if (req.action === "chat_poll") {
            raceBSeq++;
            if (raceBSeq === 1)
              return { generation: "g-b1", agent: "agy", bound: true, items: [{ id: "u1", kind: "user", text: "old" }], next_offset: 10, page_start: 0 };
            if (raceBSeq === 2) return raceBStale.promise;
            return { generation: "", agent: "agy", bound: false, items: [], next_offset: 0, page_start: 0 };
          }
          return { ok: true };
        },
      });
      await flush();
      for (const fn of [...raceB.timers.values()]) fn();
      await flush();
      raceB.input("/clear");
      raceB.submit();
      await flush();
      // Stale poll resolves AFTER /clear with old items — epoch fence must ignore it and run fresh poll!
      raceBStale.resolve({ generation: "g-b1", agent: "agy", bound: true, items: [{ id: "u2", kind: "assistant", text: "stale resurrection" }], next_offset: 20, page_start: 10 });
      await flush();
      assert.equal(raceB.entry.items.length, 0, "epoch fence prevents stale pre-clear poll from resurrecting items");
      assert.equal(raceB.button("Back to latest").hidden, true, "Back to latest stays hidden after epoch-fenced poll");
      assert(!raceB.root.textContent.includes("Transcript changed"), "no Transcript changed error on epoch-fenced poll");
      raceB.dispose();

      // P0-3: Claude set_model never includes effort; inline error preserves model list.
      const p03 = fixture({
        capabilities: { chat_composer: true, composer_models: true, model_set: true },
        handler: async (req) => {
          if (req.action === "chat_composer")
            return { agent: "claude", model: "claude-opus-5-5", model_label: "Opus 5.5", effort: "high", effort_supported: true, efforts: ["low", "medium", "high", "max"], models: [] };
          if (req.action === "composer_models")
            return { supported: true, current: "opus", items: [{ id: "opus", label: "Opus 5.5" }, { id: "sonnet", label: "Sonnet 5.5" }] };
          if (req.action === "set_model")
            return { applied: false, reason: "Session busy" };
          return { generation: "g-p03", agent: "claude", bound: true, items: [], next_offset: 0 };
        },
      });
      await flush();
      p03.find("composer-pill").action();
      await flush();
      const sonnetChip = p03.find("chat-composer-suggestions").descendants().find((n) => n.attrs?.role === "option" && n.descendants().some((c) => c.textContent === "Sonnet 5.5"));
      assert(sonnetChip, "P0-3: Sonnet option rendered");
      sonnetChip.click();
      await flush();
      const setModelCall = p03.calls.find((c) => c.action === "set_model");
      assert.equal(setModelCall?.model, "sonnet");
      assert.equal(Object.hasOwn(setModelCall || {}, "effort"), false, "P0-3: Claude set_model omits effort");
      assert(
        p03.find("chat-composer-suggestions").descendants().filter((n) => n.attrs?.role === "option").length >= 2,
        "P0-3: inline error preserves model & effort list",
      );
      assert(
        p03.find("chat-composer-suggestions").descendants().some((n) => n.textContent === "Session busy"),
        "P0-3: inline error message shown",
      );
      p03.dispose();

      // MPWA-07: gapped chat_delta (page_start > entry.offset) triggers pollNow instead of skipping.
      let p07Polls = 0;
      const p07 = fixture({
        capabilities: { chat_tail: true, chat_push: true },
        handler: async (req) => {
          if (req.action === "chat_poll") {
            p07Polls++;
            return { generation: "g-p07", agent: "claude", bound: true, page_start: 0, next_offset: 100, items: [{ id: "m1", kind: "assistant", text: "first" }] };
          }
          return { subscribed: true };
        },
      });
      await flush();
      const beforePolls = p07Polls;
      p07.M.chat.onPush({
        push: "chat_delta",
        session: 7,
        data: {
          generation: "g-p07",
          agent: "claude",
          bound: true,
          page_start: 500,
          next_offset: 600,
          items: [{ id: "m3", kind: "assistant", text: "gapped" }],
        },
      });
      await flush();
      assert(p07Polls > beforePolls, "MPWA-07: gapped chat_delta triggers recovery poll");
      assert(!p07.entry.items.some((it) => it.id === "m3"), "MPWA-07: gapped items are not blindly appended");
      p07.dispose();

      // MPWA-10: TUI-only live_prompt fallback card renders & replies even without a JSONL permission item.
      const p10 = fixture({
        capabilities: { chat_composer: true, live_prompt_reply: true },
        handler: async (req) => {
          if (req.action === "chat_composer")
            return {
              agent: "codex",
              supported: true,
              live_prompt: {
                kind: "numbered_menu",
                prompt: "Approve bash command?",
                allows_other: true,
                options: [{ label: "Allow once" }, { label: "Deny" }, { label: "Other" }],
              },
            };
          if (req.action === "live_prompt_reply") return { ok: true };
          return { generation: "g-p10", agent: "codex", bound: true, items: [{ id: "u1", kind: "user", text: "run" }], next_offset: 10 };
        },
      });
      await flush();
      const fallbackCard = p10.find("chat-feed").descendants().find((n) => n.dataset?.livePermission === "true");
      assert(fallbackCard, "MPWA-10: TUI-only live_prompt renders fallback permission card");
      const otherRow = fallbackCard.descendants().find((n) => n.className === "chat-other-row");
      assert(otherRow, "MPWA-10: allows_other renders .chat-other-row on permission card");
      const permIn = otherRow.descendants().find((n) => n.tag === "input");
      const permSend = otherRow.descendants().find((n) => n.tag === "button");
      permIn.value = "only ls";
      permIn.dispatchEvent(new Event("input"));
      permSend.click();
      await flush();
      const lpReply = p10.calls.find((c) => c.action === "live_prompt_reply");
      assert.equal(lpReply?.custom_text, "only ls", "MPWA-10: permission allows_other sends custom_text");
      p10.dispose();

      // MPWA-13 & MPWA-16: file:// links render as safe chips; javascript:/data: stay inert; table cells respect \| and backticks.
      const p13 = fixture({
        capabilities: {},
        handler: async () => ({
          generation: "g-p13",
          agent: "claude",
          bound: true,
          items: [
            {
              id: "m-file",
              kind: "assistant",
              text: "See [chat.js](file:///Users/me/chat.js#L10-L20) and [bad](javascript:alert(1)) and [d](data:text/html,x)\n\n| Col A | Col B |\n| --- | --- |\n| `a | b` | x \\| y |",
            },
          ],
          next_offset: 100,
        }),
      });
      await flush();
      const feed13 = p13.find("chat-feed");
      const fileChip = feed13.descendants().find((n) => n.className === "chat-file-chip");
      assert(fileChip, "MPWA-13: file:// link renders .chat-file-chip");
      assert.equal(fileChip.textContent, "chat.js#L10-L20");
      assert(!feed13.descendants().some((n) => n.tag === "a"), "MPWA-13: javascript:/data: never render anchor tags");
      const tds = feed13.descendants().filter((n) => n.tag === "td");
      assert.equal(tds.length, 2, "MPWA-16: pipe inside backticks and escaped \\| keep 2 table cells");
      p13.dispose();

      // MPWA-14 & MPWA-15: failed queued head preserves FIFO order & att.error is surfaced.
      let failFirst = true;
      const p14 = fixture({
        capabilities: { chat_interrupt: true },
        photo: async () => { throw Error("Photo must be smaller than 20 MB"); },
        handler: async (req) => {
          if (req.action === "prompt") {
            if (failFirst) { failFirst = false; throw Error("Temporary send error"); }
            return { sent: true };
          }
          return { generation: "g-p14", agent: "claude", bound: true, items: [], next_offset: 0 };
        },
      });
      await flush();
      p14.state.sessions.set(7, { id: 7, state: "Working", state_since_unix_ns: "1", cwd: "/work" });
      p14.update();
      await flush();
      p14.input("first queued");
      p14.button("Queue").action();
      p14.input("second queued");
      p14.button("Queue").action();
      assert.deepEqual([...p14.entry.queuedPrompts.map((q) => q.text)], ["first queued", "second queued"]);
      p14.state.sessions.set(7, { id: 7, state: "Done", state_since_unix_ns: "2", cwd: "/work" });
      p14.update();
      await flush();
      assert.equal(p14.entry.queuePaused, true, "MPWA-14: failed flush pauses queue");
      assert.equal(p14.entry.queuedPrompts[0].text, "first queued", "MPWA-14: failed head stays at index 0 (FIFO preserved)");
      assert.equal(p14.entry.queuedPrompts[1].text, "second queued");
      // Removing second item while paused must NOT auto-flush first item.
      const removeBtns = p14.find("chat-queued-strip").descendants().filter((n) => n.textContent === "Remove queued");
      removeBtns[1].action();
      await flush();
      assert.equal(p14.entry.queuePaused, true, "MPWA-14: removing while paused keeps queuePaused true");
      assert.equal(p14.entry.queuedPrompts.length, 1);
      // MPWA-15: photo error displays specific att.error reason.
      p14.prepare = async () => { throw Error("Photo must be smaller than 20 MB"); };
      const fileIn = p14.root.descendants().find((n) => n.tag === "input" && n.type === "file");
      fileIn.files = [{ name: "huge.png", size: 25 * 1024 * 1024 }];
      fileIn.dispatchEvent(new Event("change"));
      await flush();
      assert(
        p14.root.descendants().some((n) => String(n.textContent || "").includes("Photo must be smaller than 20 MB")),
        "MPWA-15: specific att.error reason renders in attachment chip",
      );
      p14.dispose();
      console.log("PASS PR-1 v0.4.0 mobile_chat regressions (P0-1, P0-2, P0-3, MPWA-07, MPWA-10, MPWA-13, MPWA-14, MPWA-15, MPWA-16)");

      // Quiet marker defense-in-depth in screens/chat.js:
      // pure [[KRILL_QUIET]] assistant items never render or break work runs; trailing markers are stripped;
      // user prompts and mid-sentence/backtick mentions remain intact.
      const quietItems = [
        { id: "0:0", kind: "user", text: "Why did it say [[KRILL_QUIET]]" },
        { id: "0:1", kind: "assistant", text: "  [[KRILL_QUIET]]  \n" },
        { id: "0:2", kind: "assistant", text: "Checking repo.\n[[KRILL_QUIET]]" },
        { id: "0:3", kind: "assistant", text: "[[KRILL_QUIET]]\n[[KRILL_QUIET]]" },
        { id: "0:4", kind: "tool_call", tool_id: "t1", tool_name: "Read", file_path: "Cargo.toml", title: "Cargo.toml" },
        { id: "0:5", kind: "tool_result", tool_id: "t1", text: "[package]" },
        { id: "0:6", kind: "assistant", text: "[[KRILL_QUIET]]" },
        { id: "0:7", kind: "tool_call", tool_id: "t2", tool_name: "Read", file_path: "README.md", title: "README.md" },
        { id: "0:8", kind: "tool_result", tool_id: "t2", text: "# Krill" },
        { id: "0:9", kind: "assistant", text: "All quiet on main.\n[[KRILL_QUIET]]\n[[KRILL_QUIET]]" },
        { id: "0:10", kind: "assistant", text: "Use `[[KRILL_QUIET]]` when silent." },
        { id: "0:11", kind: "assistant", text: "[[KRILL_QUIET]]" },
      ];
      let quietPollSeq = 0;
      const pq = fixture({
        capabilities: { chat_tail: true },
        handler: async (req) => {
          if (req.action !== "chat_poll") return {};
          quietPollSeq++;
          if (quietPollSeq === 1) {
            return {
              generation: "g-quiet",
              agent: "claude",
              bound: true,
              page_start: 0,
              next_offset: 120,
              items: quietItems,
            };
          }
          if (quietPollSeq === 2) {
            return {
              generation: "g-quiet",
              agent: "claude",
              bound: true,
              page_start: 120,
              next_offset: 160,
              items: [{ id: "120:0", kind: "assistant", text: "[[KRILL_QUIET]]" }],
            };
          }
          return {
            generation: "g-quiet",
            agent: "claude",
            bound: true,
            page_start: 160,
            next_offset: 200,
            items: [{ id: "160:0", kind: "assistant", text: "Visible follow-up.\n[[KRILL_QUIET]]" }],
          };
        },
      });
      await flush();
      const qFeed = pq.find("chat-feed");
      const qUserCards = qFeed.descendants().filter((n) => n.className === "chat-card chat-user");
      const qAssistantCards = qFeed.descendants().filter((n) => n.className === "chat-card chat-assistant");
      const qRuns = qFeed.descendants().filter((n) => n.className === "chat-tool-run");
      const qNotes = qFeed.descendants().filter((n) => n.className === "chat-card chat-work-note");
      assert.equal(qUserCards.length, 1, "user prompt mentioning [[KRILL_QUIET]] renders");
      assert(
        qUserCards[0].descendants().some((n) => String(n.textContent || "").includes("Why did it say [[KRILL_QUIET]]")),
        "user prompt keeps [[KRILL_QUIET]] verbatim",
      );
      assert.equal(qRuns.length, 1, "pure [[KRILL_QUIET]] between work items must not split the tool run");
      assert.equal(qNotes.length, 1, "pure [[KRILL_QUIET]] must never become a work note");
      assert.equal(qNotes[0]._text, "Checking repo.", "folded work note strips trailing [[KRILL_QUIET]]");
      assert.equal(qAssistantCards.length, 2, "pure [[KRILL_QUIET]] assistant items must not render cards");
      const firstAsstText = qAssistantCards[0].descendants().map((n) => n.textContent || "").join("");
      const secondAsstText = qAssistantCards[1].descendants().map((n) => n.textContent || "").join("");
      assert(firstAsstText.includes("All quiet on main."), "trailing marker stripped from prose");
      assert(!firstAsstText.includes("[[KRILL_QUIET]]"), "stripped assistant card must not contain [[KRILL_QUIET]]");
      assert(secondAsstText.includes("[[KRILL_QUIET]]"), "backtick-wrapped mid-sentence mention stays intact");

      // Copy button and Actions sheet (Copy & Quote) on assistant cards strip trailing [[KRILL_QUIET]],
      // while user messages preserve [[KRILL_QUIET]] verbatim.
      const qAsstCopyBtn = qAssistantCards[0].descendants().find((n) => n.className === "icon-button chat-copy");
      const qAsstMoreBtn = qAssistantCards[0].descendants().find((n) => n.className === "icon-button chat-msg-more");
      assert(qAsstCopyBtn && qAsstMoreBtn, "assistant card exposes copy and actions buttons");
      qAsstCopyBtn.action();
      await flush();
      assert.equal(pq.copied.at(-1), "All quiet on main.", "assistant copy button strips trailing [[KRILL_QUIET]]");

      qAsstMoreBtn.action();
      const qSheet = pq.find("chat-actions-sheet");
      assert.equal(qSheet.open, true, "assistant actions sheet opens");
      qSheet.descendants().find((n) => n.textContent === "Copy").action();
      await flush();
      assert.equal(pq.copied.at(-1), "All quiet on main.", "assistant actions sheet Copy strips trailing [[KRILL_QUIET]]");

      qAsstMoreBtn.action();
      qSheet.descendants().find((n) => n.textContent === "Quote").action();
      await flush();
      assert.equal(pq.find("chat-input").value, "> All quiet on main.\n\n", "assistant actions sheet Quote strips trailing [[KRILL_QUIET]]");

      const qUserCopyBtn = qUserCards[0].descendants().find((n) => n.className === "icon-button chat-copy");
      const qUserMoreBtn = qUserCards[0].descendants().find((n) => n.className === "icon-button chat-msg-more");
      assert(qUserCopyBtn && qUserMoreBtn, "user card exposes copy and actions buttons");
      qUserCopyBtn.action();
      await flush();
      assert.equal(pq.copied.at(-1), "Why did it say [[KRILL_QUIET]]", "user copy button preserves [[KRILL_QUIET]] verbatim");

      qUserMoreBtn.action();
      qSheet.descendants().find((n) => n.textContent === "Copy").action();
      await flush();
      assert.equal(pq.copied.at(-1), "Why did it say [[KRILL_QUIET]]", "user actions sheet Copy preserves [[KRILL_QUIET]] verbatim");

      pq.find("chat-input").value = "";
      qUserMoreBtn.action();
      qSheet.descendants().find((n) => n.textContent === "Quote").action();
      await flush();
      assert.equal(pq.find("chat-input").value, "> Why did it say [[KRILL_QUIET]]\n\n", "user actions sheet Quote preserves [[KRILL_QUIET]] verbatim");

      // Scrolled up + polling a pure quiet assistant item must not set unreadFromId,
      // while a subsequent visible item still sets unreadFromId and strips its trailing marker.
      qFeed.clientHeight = 100;
      Object.defineProperty(qFeed, "scrollHeight", { value: 1000, configurable: true });
      qFeed.scrollTop = 200;
      qFeed.dispatchEvent(new Event("scroll"));
      qFeed.scrollTop = 40;
      qFeed.dispatchEvent(new Event("scroll"));
      delete qFeed.scrollHeight;
      pq.update();
      await flush();
      assert.equal(quietPollSeq, 2, "second poll ran");
      assert.equal(pq.entry.unreadFromId || null, null, "pure quiet poll must not set unreadFromId");
      assert(!qFeed.descendants().some((n) => n.className === "chat-unread-divider"), "no unread divider after quiet-only poll");
      pq.update();
      await flush();
      assert.equal(quietPollSeq, 3, "third poll ran");
      assert.equal(pq.entry.unreadFromId, "160:0", "visible poll after quiet poll sets unreadFromId");
      assert(qFeed.descendants().some((n) => n.className === "chat-unread-divider"), "unread divider appears before visible item");
      const allAssistantAfter = qFeed.descendants().filter((n) => n.className === "chat-card chat-assistant");
      assert.equal(allAssistantAfter.length, 3, "visible follow-up rendered while quiet item stayed hidden");
      const thirdAsstText = allAssistantAfter[2].descendants().map((n) => n.textContent || "").join("");
      assert(thirdAsstText.includes("Visible follow-up.") && !thirdAsstText.includes("[[KRILL_QUIET]]"));
      pq.dispose();
      console.log("PASS quiet marker hiding & stripping in screens/chat.js");
    }

    // Swarm Mobile UX BUG-2: insertText() and openModelCommand() sync Working-mode Send/Stop/Queue/Steer controls.
    {
      const fWork = fixture({
        capabilities: {
          chat_interrupt: true,
          composer_models: true,
          prompt_steer: true,
        },
        handler: async (req) => {
          if (req.action === "composer_models") {
            return { supported: true, items: [{ id: "m1", label: "M1" }], current: "m1" };
          }
          if (req.action === "chat_composer_status") {
            return { agent: "claude", model: "m1", effort_supported: false, models: [{ id: "m1", label: "M1" }] };
          }
          return { generation: "g-work-sync", agent: "claude", bound: true, items: [], next_offset: req.offset || 0 };
        },
      });
      await flush();
      fWork.state.sessions.set(7, { id: 7, agent: "claude", state: "Working", state_since_unix_ns: "1001", cwd: "/work" });
      fWork.update();
      await flush();
      const sendBtn = fWork.find("primary composer-send");
      const stopBtn = fWork.find("secondary composer-stop");
      const workingActions = fWork.find("chat-working-actions");
      assert.equal(sendBtn.dataset.mode, "stop", "empty Working composer starts in stop mode");
      assert.equal(stopBtn.hidden, true, "secondary stop button hidden when draft is empty");
      assert.equal(workingActions.hidden, true, "Queue/Steer actions hidden when draft is empty");

      // Programmatic insertText() while Working must switch primary button to send and reveal Stop/Queue/Steer.
      assert.equal(fWork.insertText("/ship-dev"), true);
      assert.equal(sendBtn.dataset.mode, "send", "insertText while Working switches sendBtn to send mode");
      assert.equal(sendBtn.type, "submit", "insertText while Working switches sendBtn type to submit");
      assert.equal(stopBtn.hidden, false, "insertText while Working reveals secondary stop button");
      assert.equal(workingActions.hidden, false, "insertText while Working reveals Queue/Steer actions");

      // Typing /model and submitting invokes openModelCommand(), clearing the draft and reverting to stop mode.
      fWork.input("/model");
      assert.equal(sendBtn.dataset.mode, "send");
      assert.equal(stopBtn.hidden, false);
      assert.equal(workingActions.hidden, false);
      fWork.submit();
      await flush();
      assert.equal(fWork.find("chat-input").value, "", "openModelCommand clears /model from input");
      assert.equal(sendBtn.dataset.mode, "stop", "openModelCommand reverts empty Working composer to stop mode");
      assert.equal(stopBtn.hidden, true, "openModelCommand hides secondary stop button when draft is now empty");
      assert.equal(workingActions.hidden, true, "openModelCommand hides Queue/Steer actions when draft is now empty");
      fWork.dispose();
      console.log("PASS Working-mode composer controls stay synced across insertText and openModelCommand");
    }
    // Bug 7: Chat search preserves scroll on background polls, Message Actions Copy toasts & restores focus, task-list file:// chip triggers onFileChip.
    {
      const toasts = [];
      let pollStep = 0;
      const f7 = fixture({
        capabilities: { chat_tail: true, chat_composer: true },
        handler: async (req) => {
          if (req.action === "chat_poll") {
            pollStep++;
            if (pollStep === 1) {
              return {
                generation: "g-bug7",
                agent: "claude",
                bound: true,
                page_start: 0,
                next_offset: 2,
                items: [
                  { id: "m1", kind: "assistant", text: "alpha first match\n- [x] [main.rs](file:///repo/src/main.rs)" },
                  { id: "m2", kind: "assistant", text: "alpha second match" },
                ],
              };
            }
            return {
              generation: "g-bug7",
              agent: "claude",
              bound: true,
              page_start: 2,
              next_offset: 3,
              items: [{ id: "m3", kind: "assistant", text: "alpha streamed third match" }],
            };
          }
          return { sent: true };
        },
      });
      f7.ctx.toast = (msg) => toasts.push(msg);
      await flush();

      // Instrument scrollIntoView on rendered chat cards.
      let scrollCalls = 0;
      const instrumentCards = () => {
        for (const c of f7.root.descendants().filter((n) => String(n.className || "").includes("chat-card"))) {
          if (!c._scrollInstrumented) {
            c._scrollInstrumented = true;
            c.scrollIntoView = () => { scrollCalls++; };
          }
        }
      };
      instrumentCards();

      // 7a. Search input & Next step scroll to match, but background poll updates count WITHOUT hijacking scroll.
      f7.find("icon-button composer-icon chat-search-toggle").action();
      const searchIn = f7.find("chat-search-input");
      searchIn.value = "alpha";
      searchIn.dispatchEvent(new Event("input"));
      assert.equal(f7.find("chat-search-count muted").textContent, "1 / 2");
      assert.equal(scrollCalls, 1, "Bug 7a: typing in search scrolls to active hit");
      f7.button("Next").action();
      assert.equal(f7.find("chat-search-count muted").textContent, "2 / 2");
      assert.equal(scrollCalls, 2, "Bug 7a: stepping Next scrolls to active hit");
      f7.update();
      await flush();
      instrumentCards();
      assert.equal(f7.find("chat-search-count muted").textContent, "2 / 3", "Bug 7a: streaming poll updates search hit count");
      assert.equal(scrollCalls, 2, "Bug 7a: streaming poll must NOT hijack scroll via scrollIntoView");

      // 7b. Message Actions Copy gives Copied toast & restores focus to trigger button; Close also restores focus.
      const moreBtn = f7.root.descendants().find((n) => n.className === "icon-button chat-msg-more");
      assert(moreBtn, "assistant card has Actions trigger button");
      let focusCount = 0;
      moreBtn.isConnected = true;
      moreBtn.focus = () => { focusCount++; f7.doc.activeElement = moreBtn; };
      moreBtn.action();
      const dialog = f7.find("chat-actions-sheet");
      assert.equal(dialog.open, true);
      const copyAction = dialog.descendants().find((n) => n.tag === "button" && n.textContent === "Copy");
      assert(copyAction, "Message Actions sheet renders Copy button");
      copyAction.action();
      await flush();
      assert.equal(dialog.open, false);
      assert(toasts.includes("Copied"), "Bug 7b: Message Actions Copy shows Copied toast");
      assert(f7.copied.at(-1)?.includes("alpha first match"), "Bug 7b: Message Actions Copy writes clipboard");
      assert.equal(focusCount, 1, "Bug 7b: closing Message Actions after Copy restores focus to trigger");
      moreBtn.action();
      const closeAction = dialog.descendants().find((n) => n.tag === "button" && n.textContent === "Close");
      closeAction.action();
      assert.equal(focusCount, 2, "Bug 7b: closing Message Actions via Close restores focus to trigger");

      // 7c. Task-list markdown file:// chip invokes onFileChip (copies path & shows Path copied toast).
      const fileChip = f7.root.descendants().find((n) => n.className === "chat-file-chip");
      assert(fileChip, "Bug 7c: task-list markdown renders .chat-file-chip");
      fileChip.dispatchEvent(new Event("click", { cancelable: true }));
      await flush();
      assert.equal(f7.copied.at(-1), "/repo/src/main.rs", "Bug 7c: clicking task-list file:// chip copies file path");
      assert(toasts.includes("Path copied"), "Bug 7c: clicking task-list file:// chip shows Path copied toast");

      f7.dispose();
      console.log("PASS Bug 7 chat regressions: poll search scroll lock, Message Actions Copy toast + focus restore, task-list file:// chip");
    }
    // MOB-3, MOB-4, MOB-7, MOB-11, MOB-13, MOB-14: Mobile Bots & Chat Audit Regressions
    {
      // MOB-3: Synthetic agy -> real Antigravity hydration, empty -> populated hydration,
      // command_context toggling preserve transcript; true account_id change resets subscription & re-polls.
      let pollCount = 0;
      const f3 = fixture({
        session: {
          id: 7,
          agent: "agy",
          state: "Working",
          cwd: "",
          groupKey: "bot:b1",
          _synthetic: true,
        },
        capabilities: { chat_tail: true, chat_push: true, chat_composer: true },
        handler: async (req) => {
          if (req.action === "chat_poll") {
            pollCount++;
            return {
              generation: "g-mob3",
              agent: "agy",
              bound: true,
              page_start: 0,
              next_offset: 120,
              items: [{ id: "0:0", kind: "assistant", text: "Bot reply kept" }],
            };
          }
          if (req.action === "chat_subscribe") return { subscribed: true };
          return {};
        },
      });
      await flush();
      assert.equal(f3.entry.items.length, 1);
      // Real snapshot hydrates agent "Antigravity" + cwd + account_id + command_context + _synthetic:false -> MUST NOT wipe.
      f3.state.sessions.set(7, {
        id: 7,
        agent: "Antigravity",
        state: "Working",
        cwd: "/bots/b1",
        groupKey: "cwd:/bots/b1",
        account_id: "acct-a",
        command_context: "ctx-hash-1",
        _synthetic: false,
      });
      f3.update();
      await flush();
      assert.equal(f3.entry.items.length, 1, "MOB-3: synthetic agy -> Antigravity hydration must preserve transcript");
      // command_context trimmed to null and restored -> MUST NOT wipe transcript.
      f3.state.sessions.get(7).command_context = null;
      f3.update();
      assert.equal(f3.entry.items.length, 1, "MOB-3: trimmed command_context must not wipe transcript");
      f3.state.sessions.get(7).command_context = "ctx-hash-2";
      f3.update();
      assert.equal(f3.entry.items.length, 1, "MOB-3: command_context hash update must not wipe transcript");
      // True identity change (account_id) clears transcript, resets subscription, and triggers fresh poll + re-subscribe.
      const subBefore = f3.calls.filter((c) => c.action === "chat_subscribe").length;
      const pollsBefore = pollCount;
      f3.state.sessions.get(7).account_id = "acct-b";
      f3.update();
      await flush();
      assert(pollCount > pollsBefore, "MOB-3: true identity change must trigger fresh chat_poll");
      assert(
        f3.calls.filter((c) => c.action === "chat_subscribe").length > subBefore,
        "MOB-3: true identity change must re-subscribe chat push",
      );
      f3.dispose();

      // MOB-4: Cross-client /clear via cleared_at_ms clears transcript cleanly without "Transcript changed" error.
      let mob4Reply = {
        generation: "g-pre-clear",
        agent: "claude",
        bound: true,
        page_start: 0,
        next_offset: 100,
        items: [{ id: "0:0", kind: "assistant", text: "Pre-clear turn" }],
      };
      const f4 = fixture({
        capabilities: { chat_tail: true, chat_push: true },
        handler: async (req) => {
          if (req.action === "chat_poll") return mob4Reply;
          if (req.action === "chat_subscribe") return { subscribed: true };
          return {};
        },
      });
      await flush();
      assert.equal(f4.entry.items.length, 1);
      // Cross-client /clear arrives via chat_delta push with bound:false and cleared_at_ms.
      f4.M.chat.onPush({
        push: "chat_delta",
        session: 7,
        data: { bound: false, items: [], next_offset: 0, cleared_at_ms: 1700000100000 },
      });
      await flush();
      assert.equal(f4.entry.items.length, 0, "MOB-4: cross-client /clear push clears transcript");
      assert.equal(f4.entry.clearedAtMs, 1700000100000);
      assert(!f4.root.textContent.includes("Transcript changed"), "MOB-4: no Transcript changed error on push clear");
      // Subsequent poll still unbound with same cleared_at_ms stays clean.
      mob4Reply = { bound: false, items: [], next_offset: 0, cleared_at_ms: 1700000100000 };
      f4.update();
      await flush();
      assert.equal(f4.entry.items.length, 0);
      assert(!f4.root.textContent.includes("Transcript changed"), "MOB-4: unbound post-clear poll stays error-free");
      // Post-clear turn binds and displays normally, then a second /clear via poll clears again.
      mob4Reply = {
        generation: "g-post-clear",
        agent: "claude",
        bound: true,
        page_start: 0,
        next_offset: 50,
        cleared_at_ms: 1700000100000,
        items: [{ id: "0:0", kind: "assistant", text: "Post-clear turn" }],
      };
      f4.update();
      await flush();
      assert.equal(f4.entry.items.length, 1);
      mob4Reply = { bound: false, items: [], next_offset: 0, cleared_at_ms: 1700000200000 };
      f4.update();
      await flush();
      assert.equal(f4.entry.items.length, 0, "MOB-4: second cross-client /clear via poll clears cleanly");
      assert(!f4.root.textContent.includes("Transcript changed"));
      f4.dispose();

      // MOB-4(a): incremental poll sees desktop /clear followed immediately by a new bound turn (reset:true, cleared_at_ms > prev)
      // -> fetches latest:true and MUST NOT drop the reply due to stale epoch/clearEpoch.
      let mob4aStage = 0;
      const f4a = fixture({
        capabilities: { chat_tail: true },
        handler: async (req) => {
          if (req.action === "chat_poll") {
            if (mob4aStage === 0) {
              return {
                generation: "g-old",
                agent: "claude",
                bound: true,
                page_start: 0,
                next_offset: 80,
                items: [{ id: "0:0", kind: "assistant", text: "Old turn" }],
              };
            }
            if (!req.latest) {
              return {
                generation: "g-new",
                agent: "claude",
                bound: true,
                reset: true,
                cleared_at_ms: 1700000500000,
                page_start: 0,
                next_offset: 60,
                items: [{ id: "0:0", kind: "assistant", text: "Fresh post-clear turn" }],
              };
            }
            return {
              generation: "g-new",
              agent: "claude",
              bound: true,
              reset: false,
              cleared_at_ms: 1700000500000,
              page_start: 0,
              next_offset: 60,
              items: [{ id: "0:0", kind: "assistant", text: "Fresh post-clear turn" }],
            };
          }
          return {};
        },
      });
      await flush();
      assert.equal(f4a.entry.items[0]?.text, "Old turn");
      mob4aStage = 1;
      f4a.update();
      await flush();
      assert.equal(
        f4a.entry.items.length,
        1,
        "MOB-4(a): latest:true reply after reset+cleared_at_ms must not be dropped by stale epoch",
      );
      assert.equal(f4a.entry.items[0].text, "Fresh post-clear turn");
      f4a.dispose();

      // MOB-4(b): fresh mount with pre-seeded optimistic progress (at > historical cleared_at_ms) preserves optimistic bubble.
      const f4b = fixture({
        capabilities: { chat_tail: true },
        phase: "connecting",
        handler: async (req) => {
          if (req.action === "chat_poll") {
            return {
              bound: false,
              items: [],
              next_offset: 0,
              cleared_at_ms: 1700000100000,
            };
          }
          return {};
        },
      });
      f4b.entry.progress = {
        phase: "accepted",
        text: "First prompt after historical clear",
        photo: false,
        at: 1700000900000,
        canConfirm: false,
        generation: "",
        ids: new Set(),
      };
      f4b.state.connection.phase = "ready";
      f4b.update();
      await flush();
      assert.equal(f4b.entry.clearedAtMs, 1700000100000);
      assert.equal(
        f4b.entry.progress?.text,
        "First prompt after historical clear",
        "MOB-4(b): historical cleared_at_ms on fresh mount must preserve newer optimistic progress",
      );
      assert(f4b.root.textContent.includes("First prompt after historical clear"));
      f4b.dispose();

      // MOB-7: chat_stale push requests latest:true offset:0 (not old offset).
      const stalePolls = [];
      const f7 = fixture({
        capabilities: { chat_tail: true, chat_push: true },
        handler: async (req) => {
          if (req.action === "chat_poll") {
            stalePolls.push(req);
            return {
              generation: "g-mob7",
              agent: "claude",
              bound: true,
              page_start: 0,
              next_offset: 500,
              items: [{ id: "0:0", kind: "assistant", text: "Initial" }],
            };
          }
          if (req.action === "chat_subscribe") return { subscribed: true };
          return {};
        },
      });
      await flush();
      const beforeStale = stalePolls.length;
      f7.M.chat.onPush({ push: "chat_stale", session: 7 });
      await flush();
      const staleReq = stalePolls[beforeStale];
      assert(staleReq, "MOB-7: chat_stale triggered poll");
      assert.equal(staleReq.latest, true, "MOB-7: chat_stale must request latest:true");
      assert.equal(staleReq.offset, 0, "MOB-7: chat_stale must request offset:0");
      f7.dispose();

      // MOB-11: startup_stall formatted with i18n template, turn_error / last_error render in statusLine;
      // synthetic custom-profile bot session (no profile_id) accepts canonical chat_composer.
      const f11 = fixture({
        lang: "en",
        session: {
          id: 7,
          agent: "my-claude-wrapper",
          state: "Done",
          cwd: "/work",
          last_error: "Bot startup failed: missing API key",
          _synthetic: true,
        },
        capabilities: { chat_tail: true, chat_composer: true, composer_models: true },
        handler: async (req) => {
          if (req.action === "chat_poll") {
            return { generation: "g-mob11", agent: "my-claude-wrapper", bound: true, page_start: 0, next_offset: 10, items: [] };
          }
          if (req.action === "chat_composer") {
            return { agent: "claude", model: "claude-opus-4-6", model_label: "Opus 4.6", supported: true };
          }
          return {};
        },
      });
      await flush();
      const stLine = f11.find("chat-status");
      assert.equal(stLine.hidden, false, "MOB-11: last_error keeps statusLine visible");
      assert(stLine.textContent.includes("Bot startup failed: missing API key"), "MOB-11: last_error rendered in statusLine");
      assert.equal(
        f11.entry.composerStatus?.model_label,
        "Opus 4.6",
        "MOB-11: synthetic custom-profile agent accepts canonical claude chat_composer payload",
      );
      f11.state.sessions.get(7).last_error = null;
      f11.state.sessions.get(7).startup_stall = "nvm";
      f11.update();
      assert.equal(stLine.hidden, false, "MOB-11: startup_stall keeps statusLine visible");
      assert(
        stLine.textContent.includes("The agent has not started. A shell startup file is stuck at nvm."),
        "MOB-11: startup_stall must be formatted with full localized message",
      );
      f11.dispose();

      // MOB-13: 80ms post-compositionend Enter guard blocks premature Safari WebKit submit AND suggestion select;
      // submit works cleanly after 80ms window.
      let fakeNow = 10000;
      const FakeDate = class extends Date {
        static now() { return fakeNow; }
      };
      const f13 = fixture({
        Date: FakeDate,
        capabilities: { chat_tail: true, command_catalog: true },
        handler: async (req) => {
          if (req.action === "chat_poll") {
            return { generation: "g-mob13", agent: "claude", bound: true, page_start: 0, next_offset: 10, items: [] };
          }
          if (req.action === "command_catalog") {
            return { items: [{ text: "/help", name: "help", description: "Help" }] };
          }
          return { sent: true };
        },
      });
      await flush();
      const inp13 = f13.find("chat-input");
      // First verify Enter within 80ms of compositionend does NOT prematurely select an open suggestion.
      inp13.dispatchEvent(new Event("compositionstart"));
      inp13.value = "/";
      inp13.selectionStart = inp13.selectionEnd = 1;
      fakeNow = 10010;
      inp13.dispatchEvent(new Event("compositionend"));
      await flush();
      assert.equal(f13.find("chat-composer-suggestions").hidden, false);
      fakeNow = 10030;
      const sugEnter = key(f13, "Enter");
      assert.equal(sugEnter.defaultPrevented, false, "MOB-13: Enter within 80ms of compositionend must not prematurely select suggestion");
      assert.equal(inp13.value, "/");
      // Now verify form submit guard within 80ms vs after 80ms.
      inp13.dispatchEvent(new Event("compositionstart"));
      inp13.value = "안녕하세요";
      inp13.dispatchEvent(new Event("input"));
      fakeNow = 10050;
      inp13.dispatchEvent(new Event("compositionend"));
      // 20ms later (within 80ms Safari WebKit window): Enter must NOT submit.
      fakeNow = 10070;
      key(f13, "Enter");
      await flush();
      assert(!f13.calls.some((c) => c.action === "prompt"), "MOB-13: Enter within 80ms of compositionend must not submit");
      // 100ms after compositionend: Enter submits cleanly.
      fakeNow = 10160;
      key(f13, "Enter");
      await flush();
      assert(f13.calls.some((c) => c.action === "prompt" && c.text === "안녕하세요"), "MOB-13: Enter after 80ms submits normally");
      f13.dispose();

      // MOB-14: chatHandle.update() invokes syncChatSubscription() when connection becomes ready.
      const f14 = fixture({
        phase: "connecting",
        capabilities: { chat_tail: true, chat_push: true },
        handler: async (req) => {
          if (req.action === "chat_poll") {
            return { generation: "g-mob14", agent: "claude", bound: true, page_start: 0, next_offset: 10, items: [] };
          }
          if (req.action === "chat_subscribe") return { subscribed: true };
          return {};
        },
      });
      f14.entry.loaded = true;
      await flush();
      assert(!f14.calls.some((c) => c.action === "chat_subscribe"));
      f14.state.connection.phase = "ready";
      f14.update();
      await flush();
      assert(
        f14.calls.some((c) => c.action === "chat_subscribe" && c.session === 7),
        "MOB-14: update() must call syncChatSubscription() on reconnect",
      );
      f14.dispose();

      console.log("PASS MOB-3/MOB-4/MOB-7/MOB-11/MOB-13/MOB-14 mobile_chat audit regressions");
    }

    // General file attachments (.pdf, .hwp, .hwpx, Korean filenames) + empty text send + mixed photo/file + Retry/Remove.
    {
      const uploaded = [];
      let failOnce = true;
      let attSeq = 0;
      const fAtt = fixture({
        capabilities: { file_attachments: true, chat_tail: true },
        attachFile: async (sid, file, opts) => {
          uploaded.push({ sid, name: file.name, opts });
          if (failOnce && file.name === "실패.hwp") {
            failOnce = false;
            throw new Error("upload interrupted");
          }
          return {
            kind: "file",
            attachmentId: `${(++attSeq).toString(16).padStart(32, "a")}`,
            name: file.name,
            size: file.size || 100,
          };
        },
        handler: async (req) =>
          req.action === "chat_poll"
            ? { generation: "g-att", agent: "codex", bound: true, page_start: 0, next_offset: 0, items: [] }
            : { sent: true },
      });
      await flush();
      const picker = fAtt.root
        .descendants()
        .find((n) => n.tag === "input" && n.type === "file");
      assert.equal(picker.accept, "", "file_attachments capability must drop image/* restriction");

      // Pick PDF + HWP + HWPX with Korean filenames and submit with EMPTY text.
      picker.files = [
        { name: "보고서.pdf", type: "application/pdf", size: 2048 },
        { name: "공고문.hwp", type: "application/x-hwp", size: 4096 },
        { name: "계약서.hwpx", type: "application/octet-stream", size: 8192 },
      ];
      picker.dispatchEvent(new Event("change"));
      await flush();
      assert.equal(uploaded.length, 3, "non-image files route to ctx.attachFile, not ctx.photo");
      assert(uploaded.every((u) => u.sid === 7 && u.opts?.prepare === true));
      const chips = fAtt.root
        .descendants()
        .filter((n) => String(n.className || "").includes("chat-attachment-file"));
      assert.equal(chips.length, 3, "renders 3 file chips");
      assert(
        !fAtt.root.descendants().some((n) => n.className === "chat-photo-thumb"),
        "file chips must not render <img> photo thumbnails",
      );
      const sendBtn = fAtt.find("primary composer-send");
      assert.equal(sendBtn.disabled, false, "Send must be enabled with ready file attachments and empty text");
      fAtt.submit();
      await flush();
      const sentFilesOnly = fAtt.calls.find((c) => c.action === "prompt");
      assert(sentFilesOnly, "empty-text file-only prompt must submit");
      assert.equal(sentFilesOnly.text, "");
      assert.equal(sentFilesOnly.photo, undefined);
      assert.equal(sentFilesOnly.photos, undefined);
      assert.equal(sentFilesOnly.attachments.length, 3);
      assert.equal(fAtt.entry.attachments.length, 0, "attachments clear after successful submit");

      // Retry/Remove on failed file upload + mixed photo + file submission + >4 combined cap.
      picker.files = [{ name: "실패.hwp", type: "", size: 1024 }];
      picker.dispatchEvent(new Event("change"));
      await flush();
      assert.equal(fAtt.entry.attachments[0].status, "error");
      assert(fAtt.button("Retry file"), "failed file chip offers Retry file");
      fAtt.button("Retry file").action();
      await flush();
      assert.equal(fAtt.entry.attachments[0].status, "ready");

      const photoBudgetLog = [];
      fAtt.prepare = async (_s, file, opts) => {
        photoBudgetLog.push({ name: file.name, opts });
        return { mime: "image/jpeg", data: "A".repeat(400000) };
      };
      picker.files = [{ name: "화면.png", type: "image/png", size: 1024 }];
      picker.dispatchEvent(new Event("change"));
      await flush();
      assert.equal(
        photoBudgetLog[0].opts.maxBytes,
        undefined,
        "staged file must not reduce inline photo raw-byte budget",
      );
      // Attempting 3 more when 2 already attached triggers 4-attachment limit.
      picker.files = [
        { name: "a.pdf", type: "application/pdf", size: 100 },
        { name: "b.hwp", type: "", size: 100 },
        { name: "c.hwpx", type: "", size: 100 },
      ];
      picker.dispatchEvent(new Event("change"));
      await flush();
      assert.equal(fAtt.entry.attachments.length, 4);
      assert(
        fAtt.errors.some((e) => String(e).includes("Maximum 4 attachments")),
        "enforces combined 4-attachment limit",
      );
      fAtt.input("같이 검토해줘");
      fAtt.submit();
      await flush();
      const mixedPrompt = fAtt.calls.filter((c) => c.action === "prompt").at(-1);
      assert.equal(mixedPrompt.text, "같이 검토해줘");
      assert.equal(mixedPrompt.photo.mime, "image/jpeg");
      assert.equal(mixedPrompt.attachments.length, 3);
      fAtt.dispose();

      // Verify app.js attachFile chunked upload (384 KiB chunks), error validation, and host-switch guard.
      const appLines = fs
        .readFileSync(path.join(__dirname, "../src/mobile/assets/app.js"), "utf8")
        .split("\n");
      const attachLine = appLines.find((l) => l.includes("async function attachFile("));
      assert(attachLine, "app.js must define attachFile");
      const rpcLog = [];
      let toasts = [];
      let holds = 0;
      const chunkPayload = new Uint8Array(384 * 1024 + 512).fill(0x41);
      const fakeFile = {
        name: "대용량 보고서.hwp",
        size: chunkPayload.length,
        slice(start, end) {
          return {
            async arrayBuffer() {
              return chunkPayload.slice(start, end).buffer;
            },
          };
        },
      };
      const tA = {
        ready: true,
        async rpc(req) {
          rpcLog.push(req);
          const chunkLen = Buffer.from(req.data, "base64").length;
          const received = req.offset + chunkLen;
          return received >= req.size
            ? { received, attachment_id: req.upload, ...(req.insert ? { attached: true } : {}) }
            : { received };
        },
      };
      const attachCtx = vm.createContext({
        transport: tA,
        hostGeneration: 1,
        state: { cached: false },
        M: { update: { hold() { holds++; return () => holds--; } } },
        crypto: { getRandomValues: (arr) => arr.fill(0xab) },
        Uint8Array,
        btoa: (s) => Buffer.from(s, "binary").toString("base64"),
        toast: (m) => toasts.push(m),
      });
      vm.runInContext(attachLine + ";globalThis.testAttach=attachFile;", attachCtx);
      const staged = await attachCtx.testAttach(9, fakeFile, { insert: true });
      assert.equal(holds, 0, "update hold released after attachFile");
      assert.equal(rpcLog.length, 2, "splits >384 KiB file into 2 attach_put chunks");
      assert.equal(rpcLog[0].action, "attach_put");
      assert.equal(rpcLog[0].offset, 0);
      assert.equal(rpcLog[1].offset, 384 * 1024);
      assert.equal(rpcLog[1].insert, true);
      assert.equal(rpcLog[1].session, 9);
      assert.equal(staged.attachmentId, "ab".repeat(16));
      assert(toasts.includes("File attached to selected session"));
      await assert.rejects(attachCtx.testAttach(9, { name: "empty.pdf", size: 0 }), /empty/);
      await assert.rejects(
        attachCtx.testAttach(9, { name: "huge.pdf", size: 20 * 1024 * 1024 + 1 }),
        /20 MB/,
      );
      // Host switch mid-upload must abort before next chunk RPC.
      let releaseSlice;
      const slowFile = {
        name: "switch.pdf",
        size: 10,
        slice() {
          return {
            arrayBuffer() {
              return new Promise((r) => {
                releaseSlice = () => r(new Uint8Array(10).buffer);
              });
            },
          };
        },
      };
      const inFlight = attachCtx.testAttach(9, slowFile, { prepare: true });
      attachCtx.hostGeneration = 2;
      releaseSlice();
      await assert.rejects(inFlight, /target changed/);
      assert.equal(holds, 0);
      console.log("PASS general file attachments: .pdf/.hwp/.hwpx Korean filenames, empty-text send, mixed photo+file, chunking and host guard");
    }
    // Bot chat initial model/effort convergence:
    // 1) Initial chat_composer arriving before chat_poll (entry.generation === "") is NOT dropped even when data.generation is non-empty.
    // 2) Cold agy catalog returning supported=false with transcript model still retries on short interval until settled.
    // 3) Async scroll with fractional DPR drift right after restoreReader does not flip following or trigger spurious earlier fetch.
    {
      let now = 500000;
      const Clock = { now: () => now };
      const poll1 = deferred();
      let composerCalls = 0;
      let agyCatalogWarm = false;
      const f = fixture({
        Date: Clock,
        botSession: true,
        session: { id: 7, agent: "agy", state: "Waiting", cwd: "/work" },
        capabilities: { chat_tail: true, chat_composer: true, composer_models: true, model_set: true },
        handler: async (req) => {
          if (req.action === "chat_poll") return poll1.promise;
          if (req.action === "chat_composer") {
            composerCalls++;
            return agyCatalogWarm
              ? {
                  agent: "agy",
                  generation: "sha-bot-1",
                  supported: true,
                  effort_supported: true,
                  model: "gemini-4-neon",
                  model_label: "Gemini 4 Neon",
                  effort: "high",
                  models: [
                    { id: "gemini-4-neon", label: "Gemini 4 Neon", efforts: ["low", "medium", "high"] },
                    { id: "gemini-pro-orchestrator-neon", label: "Orchestrator (Neon)", efforts: [] },
                  ],
                }
              : {
                  agent: "agy",
                  generation: "sha-bot-1",
                  supported: false,
                  effort_supported: false,
                  model: "gemini-4-neon",
                  model_label: null,
                  effort: "high",
                  reason: "Antigravity models are still loading. Try again in a moment.",
                  models: [],
                };
          }
          return {};
        },
      });
      f.state.sessions.get(7).agent = "agy";
      f.update();
      await flush();
      // Even BEFORE poll1 resolves (entry.generation === ""), chat_composer response was accepted and formatted cleanly!
      assert.equal(f.find("composer-model-name").textContent, "Gemini 4 Neon", "initial chat_composer with non-empty data.generation is accepted and formats gemini slug cleanly");
      assert.equal(f.find("composer-model-effort").textContent, "High", "initial effort displays before chat_poll settles");
      // Cold catalog MUST schedule short-interval retry instead of locking out for 15s!
      const retryEntry = [...f.timers.entries()].find(([, fn]) => fn.ms === 700 || fn.ms === 1500);
      assert(retryEntry, "cold agy catalog with transcript model schedules short-interval retry");
      poll1.resolve({
        generation: "sha-bot-1",
        agent: "agy",
        bound: true,
        items: [],
        next_offset: 0,
      });
      await flush();
      agyCatalogWarm = true;
      now += retryEntry[1].ms;
      f.timers.delete(retryEntry[0]);
      retryEntry[1]();
      await flush();
      assert.equal(f.find("composer-model-name").textContent, "Gemini 4 Neon", "short-interval retry converges to friendly model_label without tapping Model");
      assert.equal(f.find("composer-model-effort").textContent, "High");
      f.dispose();

      // Async fractional-DPR scroll event right after restoreReader must not flip following or trigger earlier load.
      const readerFx = fixture({
        Date: Clock,
        capabilities: { chat_tail: true },
        handler: async (q) =>
          q.end_offset !== undefined
            ? {
                ...historyPage(Math.max(0, q.end_offset - 10), q.end_offset),
                items: Array.from({ length: 10 }, (_, i) => ({
                  id: `r-${q.end_offset - 10 + i}`,
                  kind: "assistant",
                  text: `Row ${q.end_offset - 10 + i}`,
                })),
              }
            : {
                ...historyPage(90, 100),
                items: Array.from({ length: 10 }, (_, i) => ({
                  id: `r-${90 + i}`,
                  kind: "assistant",
                  text: `Row ${90 + i}`,
                })),
              },
      });
      await flush();
      const feed = readerFx.find("chat-feed");
      scroll(feed, 400);
      scroll(feed, 200);
      await flush();
      const beforeScrollTop = feed.scrollTop;
      const callsBefore = readerFx.calls.length;
      // Simulate fractional DPR async scroll event at the restored scrollTop (+0.5px drift).
      feed.scrollTop = beforeScrollTop + 0.5;
      feed.dispatchEvent(new Event("scroll"));
      await flush();
      assert.equal(readerFx.calls.length, callsBefore, "async fractional-DPR scroll after restoreReader triggers no spurious fetch");
      assert.equal(readerFx.find("chat-jump-bottom").hidden, false, "async fractional-DPR scroll keeps reader unpinned");
      assert.equal(readerFx.find("chat-actions chat-history").hidden, true, "normal history reading keeps top history bar hidden");
      readerFx.dispose();

      // BC-11..18 & live dogfood #11 (#6, #15, #16): Escape dismisses model picker, search unpins following,
      // matchesChatAgent + reconnect modeKey on permission cards, JSON tool target cleanup, no double middot,
      // GFM short table separator, file-chip role=button, large highlightCode fast-path, Context closeLabel.
      {
        let connPhase = "disconnected";
        const fx = fixture({
          session: { id: 7, agent: "agy", state: "Working", cwd: "/work" },
          capabilities: {
            chat_tail: true,
            chat_composer: true,
            composer_models: true,
            live_prompt_reply: true,
            chat_interrupt: true,
          },
          handler: async (q) => {
            if (q.action === "chat_poll") {
              return {
                bound: true,
                generation: "g-bc",
                agent: "agy",
                next_offset: 5,
                items: [
                  { id: "m1", kind: "assistant", text: "Needle first\n\n| A | B |\n| - | - |\n| 1 | 2 |\n\n[bots.js](file:///tmp/bots.js#L10)" },
                  { id: "t1", kind: "tool_call", tool_name: "read_file", text: '{"EndLine":175,"Path":"/work/bots.js","StartLine":1}', at: 1000 },
                  { id: "t2", kind: "tool_call", tool_name: "run_command", title: " · echo hi · ", text: "echo hi", at: 65000 },
                  { id: "p1", kind: "permission", title: "Allow tool", text: "Run command?" },
                ],
              };
            }
            if (q.action === "chat_composer") {
              return {
                agent: "antigravity",
                supported: true,
                model: "gemini-4-neon",
                effort: "high",
                effort_supported: true,
                context: { percent: 42 },
                live_prompt: { kind: "yes_no", prompt: "Run command?" },
              };
            }
            if (q.action === "composer_models") {
              return {
                supported: true,
                current: "gemini-4-neon",
                items: [
                  { id: "gemini-4-carbon", label: "Gemini 4 Carbon", efforts: ["low", "high"] },
                  { id: "gemini-4-neon", label: "Gemini 4 Neon", efforts: ["low", "high"] },
                ],
              };
            }
            return { ok: true };
          },
        });
        await flush();
        // Model slug formatted cleanly, Context sheet passes closeLabel: Close
        assert.equal(fx.find("composer-model-name").textContent, "Gemini 4 Neon");
        fx.find("composer-context").action();
        assert.equal(fx.sheets.at(-1)?.opts?.closeLabel, "Close", "Context sheet uses Close label");
        // JSON tool args summarized cleanly to basename, no raw JSON in summary/title, no double middot
        const toolTitles = fx.root.descendants().filter((n) => n.className === "chat-tool-title").map((n) => n.textContent);
        assert(toolTitles.includes("bots.js"), "JSON tool arg summarizes Path to basename");
        assert(!toolTitles.some((s) => s.includes("EndLine")), "no raw JSON in tool header");
        const runSummary = fx.find("chat-tool-summary").textContent;
        assert(!runSummary.includes("· ·") && !runSummary.includes("··"), "no double middot in tool run summary: " + runSummary);
        // GFM short table separator parsed as <th> + <td> (1 header row + 1 data row = 2 rows, separator excluded)
        const table = fx.root.descendants().find((n) => n.className === "chat-table");
        assert(table && table.children.length === 2, "GFM | - | - | separator parsed as table header");
        // file:// chip has role=button
        const fChip = fx.root.descendants().find((n) => n.className === "chat-file-chip");
        assert.equal(fChip?.attrs?.role, "button");
        // Huge code block >20KB uses fast plain-text path without tens of thousands of token spans
        const hugePre = fx.M.chat.renderRichText(fx.ctx.el, "```js\n" + "const x = 1;\n".repeat(2500) + "```");
        const codeNode = hugePre.descendants().find((n) => n.tag === "code");
        assert.equal(codeNode.children.length, 0, "huge code block skips per-token span creation");
        // Escape key on document dismisses Model picker sheet
        fx.find("composer-pill").action();
        await flush();
        assert.equal(fx.find("chat-composer-suggestions").hidden, false);
        const escEv = new Event("keydown", { cancelable: true });
        escEv.key = "Escape";
        fx.doc.dispatchEvent(escEv);
        assert.equal(fx.find("chat-composer-suggestions").hidden, true, "Escape dismisses model picker cleanly");
        // matchesChatAgent activates live_prompt for "antigravity" vs "agy", and reconnect re-enables buttons
        fx.state.connection.phase = connPhase;
        fx.update();
        await flush();
        const permCardOff = fx.root.descendants().find((n) => String(n.className || "").includes("chat-permission"));
        const approveOff = permCardOff.descendants().find((n) => n.tag === "button" && n.textContent === "Approve");
        assert(approveOff && approveOff.disabled === true, "permission button matches antigravity==agy and disables offline");
        fx.state.connection.phase = "ready";
        fx.update();
        await flush();
        const approveOn = permCardOff.descendants().find((n) => n.tag === "button" && n.textContent === "Approve");
        assert(approveOn && approveOn.disabled === false, "permission button re-enables on reconnect");
        // Search jump unpins following so jump button appears and ResizeObserver won't yank back to bottom
        fx.find("icon-button composer-icon chat-search-toggle").action();
        const sIn = fx.find("chat-search-input");
        sIn.value = "Needle";
        sIn.dispatchEvent(new Event("input"));
        assert.equal(fx.find("chat-jump-bottom").hidden, false, "search jump sets following=false");
        // Queued prompt wraps buttons in .chat-queued-actions
        fx.input("queued follow-up");
        fx.button("Queue").action();
        assert(fx.root.descendants().some((n) => n.className === "chat-queued-actions"), "queued row wraps actions for narrow wrap");
        fx.dispose();
      }
      console.log("PASS bot initial chat_composer empty-generation acceptance, cold-catalog retry convergence, chat async scroll guard, and BC-11..18 regressions");
    }

    // MOB-BOT-1, MOB-BOT-3, MOB-BOT-4, MOB-BOT-5, MOB-BOT-8 regressions
    {
      // MOB-BOT-1: newline-separated item.file_path renders attachment chips in user bubbles (including image-only)
      const fImg = fixture({
        capabilities: { chat_tail: true },
        handler: async (req) =>
          req.action === "chat_poll"
            ? {
                generation: "g-mob-bot-1",
                agent: "agy",
                bound: true,
                page_start: 0,
                next_offset: 100,
                items: [
                  {
                    id: "u1",
                    kind: "user",
                    text: "이거 확인해줘",
                    file_path: "/Users/macmini/Downloads/IMG_6269.PNG\n/tmp/shot2.heic\n/tmp/spec.pdf",
                    at: "2026-12-03T09:55:54Z",
                  },
                  {
                    id: "u2",
                    kind: "user",
                    text: "",
                    file_path: "/tmp/only_image.png",
                    at: "2026-12-03T09:56:00Z",
                  },
                ],
              }
            : {},
      });
      await flush();
      const userCards = fImg.root.descendants().filter((n) => String(n.className || "").includes("chat-user-bubble"));
      assert.equal(userCards.length, 2, "MOB-BOT-1: both user bubbles rendered");
      const chips1 = userCards[0].descendants().filter((n) => String(n.className || "").includes("chat-user-attachment-chip"));
      assert.deepEqual(
        chips1.map((c) => c.textContent),
        ["#1 IMG_6269.PNG", "#2 shot2.heic", "spec.pdf"],
        "MOB-BOT-1: renders newline-separated image and file attachment chips",
      );
      const chips2 = userCards[1].descendants().filter((n) => String(n.className || "").includes("chat-user-attachment-chip"));
      assert.deepEqual(chips2.map((c) => c.textContent), ["#1 only_image.png"], "MOB-BOT-1: image-only user bubble renders chip");
      assert(!userCards[1].descendants().some((n) => n.className === "chat-md"), "MOB-BOT-1: image-only bubble omits empty chat-md body");
      fImg.dispose();

      // MOB-BOT-3: structured data.refusal on Action::Prompt error uses phone-worded refusal copy (wired to bots.js M.botRefusal)
      const botsVm = { KrillMobile: {}, console, Date, AbortController, setTimeout, clearTimeout, setInterval, clearInterval, navigator: {}, document: { hidden: false } };
      vm.createContext(botsVm);
      vm.runInContext(
        fs.readFileSync(path.join(__dirname, "../src/mobile/assets/screens/bots.js"), "utf8"),
        botsVm,
      );
      const fRef = fixture({
        capabilities: { chat_tail: true },
        handler: async (req) => {
          if (req.action === "chat_poll") {
            return { generation: "g-ref", agent: "agy", bound: true, page_start: 0, next_offset: 0, items: [] };
          }
          if (req.action === "prompt") {
            throw Object.assign(Error("Session 7: HTTP 401 /Users/macmini/secret"), {
              data: { refusal: { code: "bot_paused", agent: "agy", detail: "크릴" } },
            });
          }
          return {};
        },
      });
      fRef.M.botRefusal = botsVm.KrillMobile.botRefusal;
      await flush();
      fRef.input("hello");
      fRef.submit();
      await flush();
      assert(
        fRef.errors.some((e) => String(e).includes("Bot '크릴' is paused")),
        "MOB-BOT-3: cleanRpcError formats structured data.refusal via bots.js M.botRefusal: " + fRef.errors.join("; "),
      );
      fRef.dispose();

      // MOB-BOT-4: exited bot chat with staged file attachment invokes onSendExited and forwards prompt to new sessionId
      let openedForAtt = false;
      const fEx = fixture({
        capabilities: { chat_tail: true, file_attachments: true },
        session: { id: 7, agent: "agy", state: "Exited", exited: true },
        botSession: true,
        onSendExited: async (text, meta) => {
          openedForAtt = Boolean(meta?.keepAttachments) && text === undefined;
          return 99;
        },
        attachFile: async () => ({
          kind: "file",
          attachmentId: "a".repeat(32),
          name: "report.pdf",
          size: 512,
        }),
        handler: async (req) =>
          req.action === "chat_poll"
            ? { generation: "g-ex", agent: "agy", bound: true, page_start: 0, next_offset: 0, items: [] }
            : { sent: true },
      });
      await flush();
      const exPicker = fEx.root.descendants().find((n) => n.tag === "input" && n.type === "file");
      exPicker.files = [{ name: "report.pdf", type: "application/pdf", size: 512 }];
      exPicker.dispatchEvent(new Event("change"));
      await flush();
      fEx.input("please review");
      fEx.submit();
      await flush();
      assert.equal(openedForAtt, true, "MOB-BOT-4: exited bot chat with attachment calls onSendExited with keepAttachments");
      const sentToNew = fEx.calls.find((c) => c.action === "prompt");
      assert.equal(sentToNew?.session, 99, "MOB-BOT-4: prompt with attachment dispatched to newly opened bot session 99");
      assert.deepEqual([...(sentToNew?.attachments || [])], ["a".repeat(32)]);
      fEx.dispose();

      // MOB-BOT-5: empty res.reset poll does not wipe pre-seeded optimistic bubble; confirms attachment-stripped prompt
      let pollCount5 = 0;
      const preCache = new Map([
        [
          7,
          {
            items: [],
            offset: 0,
            generation: "",
            agent: "agy",
            bound: false,
            initialized: false,
            loaded: false,
            lastSuccess: 0,
            retainedBytes: 0,
            pages: [],
            live: null,
            progress: {
              phase: "accepted",
              text: "first bot prompt",
              photo: true,
              at: Date.now(),
              canConfirm: true,
              generation: "",
              ids: new Set(),
            },
            sending: false,
            disclosures: new Map(),
            mounts: 0,
            lastUsed: Date.now(),
          },
        ],
      ]);
      const fOpt = fixture({
        capabilities: { chat_tail: true },
        chatCache: preCache,
        handler: async (req) => {
          if (req.action === "chat_poll") {
            pollCount5++;
            if (pollCount5 === 1) {
              return { generation: "g-opt-1", agent: "agy", bound: true, reset: true, page_start: 0, next_offset: 0, items: [] };
            }
            return {
              generation: "g-opt-1",
              agent: "agy",
              bound: true,
              reset: false,
              page_start: 0,
              next_offset: 50,
              items: [{ id: "u-arrived", kind: "user", text: "first bot prompt", file_path: "/tmp/img.png", at: Date.now() }],
            };
          }
          return {};
        },
      });
      await flush();
      assert(
        fOpt.root.descendants().some((n) => String(n.className || "").includes("chat-optimistic")),
        "MOB-BOT-5: empty reset poll preserves optimistic bubble instead of flashing empty state",
      );
      fOpt.update();
      await flush();
      assert.equal(fOpt.entry.progress.confirmed, true, "MOB-BOT-5: attachment-stripped user item confirms optimistic progress");
      assert(
        !fOpt.root.descendants().some((n) => String(n.className || "").includes("chat-optimistic")),
        "MOB-BOT-5: optimistic bubble clears once user item arrives",
      );
      fOpt.dispose();

      // MOB-BOT-8: >= 1h work-run elapsed formats hours + minutes (not 185m 00s)
      const fHrs = fixture({
        capabilities: { chat_tail: true },
        handler: async (req) =>
          req.action === "chat_poll"
            ? {
                generation: "g-hrs",
                agent: "agy",
                bound: true,
                page_start: 0,
                next_offset: 200,
                items: [
                  { id: "u0", kind: "user", text: "work long", at: "2026-12-03T09:55:54Z" },
                  { id: "t1", kind: "tool_call", tool_name: "run_command", title: "step1", at: "2026-12-03T09:55:54Z" },
                  { id: "r1", kind: "tool_result", tool_name: "run_command", text: "ok", at: "2026-12-03T13:01:07Z" },
                  { id: "a1", kind: "assistant", text: "done", at: "2026-12-03T13:01:07Z" },
                ],
              }
            : {},
      });
      await flush();
      const hrsSummary = fHrs.find("chat-tool-summary").textContent;
      assert(hrsSummary.includes("3h 5m"), "MOB-BOT-8: 3h 5m elapsed formats as hours+mins, got: " + hrsSummary);
      assert(!hrsSummary.includes("185m"), "MOB-BOT-8: must not format 3h5m as 185m");
      fHrs.dispose();

      console.log("PASS MOB-BOT-1, MOB-BOT-3, MOB-BOT-4, MOB-BOT-5, MOB-BOT-8 mobile_chat regressions");
    }

    // Empty / unsupported command_catalog responses must never be cached; next slash trigger retries.
    {
      let catCalls = 0;
      const fCat = fixture({
        capabilities: { chat_tail: true, command_catalog: true },
        handler: async (req) => {
          if (req.action === "chat_poll") {
            return { generation: "g-cat", agent: "agy", bound: true, page_start: 0, next_offset: 10, items: [] };
          }
          if (req.action === "command_catalog") {
            catCalls++;
            if (catCalls === 1) return { agent: "bash", supported: false, items: [] };
            if (catCalls === 2) return { agent: "agy", supported: true, items: [] };
            return {
              agent: "agy",
              supported: true,
              items: [
                { name: "clear", text: "/clear", description: "Clear the conversation and start fresh", kind: "Command", scope: "Built-in" },
                { name: "run-workflow", text: "/run-workflow", description: "Run workflow", kind: "Skill", scope: "Global" },
              ],
            };
          }
          return {};
        },
      });
      await flush();
      const inp = fCat.find("chat-input");
      for (const value of ["/", "/c", "/cl", "/cle"]) {
        inp.value = value;
        inp.selectionStart = inp.selectionEnd = value.length;
        inp.dispatchEvent(new Event("input"));
        await flush();
      }
      assert.equal(catCalls, 3, "empty/unsupported command_catalog must retry, then cache non-empty catalog");
      const text = fCat.find("chat-composer-suggestions").textContent;
      assert(text.includes("/clear"), "recovered catalog must show /clear: " + text);
      fCat.dispose();
      console.log("PASS command_catalog does not cache empty or unsupported responses");
    }
    // Focusing or re-tapping the chat composer textarea triggers MkKeyboard.sync().
    {
      let syncCalls = 0;
      const fKb = fixture({
        capabilities: { chat_tail: true },
        MkKeyboard: {
          subscribe: () => () => {},
          keepFocus: () => {},
          sync: () => {
            syncCalls++;
          },
        },
        handler: async (req) => {
          if (req.action === "chat_poll") {
            return { generation: "g-kb", agent: "agy", bound: true, page_start: 0, next_offset: 0, items: [] };
          }
          return {};
        },
      });
      await flush();
      const inp = fKb.find("chat-input");
      inp.dispatchEvent(new Event("focus"));
      inp.dispatchEvent(new Event("click"));
      assert.equal(syncCalls, 2, "chat input focus and click must both trigger MkKeyboard.sync()");
      fKb.dispose();
      console.log("PASS chat composer focus and click sync MkKeyboard");
    }
    // Orca mobile UI polish regressions: no chat-feed horizontal reflow, unread dot on jump button, surfaces/hairlines/motion contracts.
    {
      const css = fs.readFileSync(
        path.join(__dirname, "../src/mobile/assets/app.css"),
        "utf8",
      );
      assert(
        !css.includes("padding-right:56px"),
        "floating chat buttons must not change .chat-feed right padding (causes horizontal reflow)",
      );
      assert(
        css.includes("--chat-canvas:#161616;") &&
          css.includes("--grouped-page:#f5f5f5;--grouped-card:#ffffff;"),
        "Orca chat canvas and light grouped page/card tokens present",
      );
      assert(
        css.includes(":where(button:not(:disabled)):active{opacity:.7;") &&
          !css.includes("cursor:default}button:active{background:var(--surface-raised)}"),
        "global button:active uses opacity press feedback instead of harsh grey background",
      );
      assert(
        css.includes("@media(min-resolution:2dppx)") &&
          css.includes("border-bottom-width:.5px") &&
          css.includes("@media(prefers-reduced-motion:no-preference)"),
        "Retina 0.5px hairlines and reduced-motion guarded transitions present",
      );

      let pollRound = 0;
      const fUnread = fixture({
        capabilities: { chat_tail: true },
        handler: async (req) => {
          if (req.action !== "chat_poll") return {};
          pollRound++;
          if (pollRound === 1) {
            return {
              generation: "g-unread",
              agent: "claude",
              bound: true,
              page_start: 0,
              next_offset: 2,
              items: [
                { id: "m1", kind: "user", text: "first" },
                { id: "m2", kind: "assistant", text: "reply 1" },
              ],
            };
          }
          return {
            generation: "g-unread",
            agent: "claude",
            bound: true,
            page_start: 2,
            next_offset: 3,
            items: [{ id: "m3", kind: "assistant", text: "new reply while scrolled up" }],
          };
        },
      });
      await flush();
      const feed = fUnread.find("chat-feed");
      const jumpBtn = fUnread.find("chat-jump-bottom");
      feed.clientHeight = 500;
      Object.defineProperty(feed, "scrollHeight", { value: 1200, configurable: true });
      feed.scrollTop = 200;
      feed.dispatchEvent(new Event("scroll"));
      feed.scrollTop = 80;
      feed.dispatchEvent(new Event("scroll"));
      delete feed.scrollHeight;
      await flush();
      assert.equal(jumpBtn.hidden, false, "jump button shows when scrolled up");
      assert.equal(jumpBtn.dataset.unread, "false", "no unread badge before new items arrive");
      fUnread.update();
      await flush();
      assert.equal(
        jumpBtn.dataset.unread,
        "true",
        "jump button marks unread dot when new message arrives while scrolled up",
      );
      jumpBtn.action();
      await flush();
      assert.equal(jumpBtn.dataset.unread, "false", "unread dot clears after jumping to latest");
      fUnread.dispose();
      console.log("PASS Orca mobile UI polish regressions: no feed reflow, unread jump badge, tokens/hairlines/motion");
    }

    // Comprehensive mobile bot/model/composer regressions (MODEL-1/3/4/6/7/8, COMP-1..7, BOT-1/5/6, MOB-1, MOB-4A)
    {
      // MODEL-1: /clear & pollNow early-return & cross-client clear preserve agent, clear stale liveQuestion, and refreshStatus to restore model.
      let clearStatusCount = 0;
      let cleared = false;
      const clearDef = deferred();
      const fM1 = fixture({
        capabilities: { chat_tail: true, chat_composer: true, composer_models: true, model_set: true },
        session: { id: 7, agent: "agy", state: "Waiting", cwd: "/work" },
        handler: async (req) => {
          if (req.action === "chat_composer") {
            clearStatusCount++;
            return { agent: "agy", supported: true, model: "gemini-4-carbon", model_label: "Gemini 4 Carbon", effort: "high", effort_supported: true };
          }
          if (req.action === "prompt" && req.text === "/clear") {
            cleared = true;
            return clearDef.promise;
          }
          if (req.action === "chat_poll") {
            if (cleared) return { bound: false, agent: "agy", cleared_at_ms: 5000, items: [], next_offset: 0 };
            return { bound: true, agent: "agy", generation: "g1", items: [{ id: "1", kind: "user", text: "hi" }], next_offset: 1 };
          }
          return { sent: true };
        },
      });
      await flush();
      assert.equal(fM1.find("composer-model-name").textContent, "Gemini 4 Carbon");
      const beforeClearStatus = clearStatusCount;
      fM1.input("/clear");
      fM1.submit();
      await flush();
      fM1.setQuestion({ identity: "lp:1", title: "Pick", choices: [{ label: "A" }], _fromLivePrompt: true });
      assert.equal(fM1.find("chat-live-question").hidden, false);
      clearDef.resolve({ sent: true, cleared: true, cleared_at_ms: 5000, agent: "agy" });
      await flush();
      assert.equal(fM1.entry.agent, "agy", "MODEL-1: agent preserved after /clear");
      assert.equal(fM1.find("chat-live-question").hidden, true, "MODEL-1: stale _fromLivePrompt cleared on /clear");
      assert(clearStatusCount > beforeClearStatus, "MODEL-1: refreshStatus fires after /clear");
      assert.equal(fM1.find("composer-model-name").textContent, "Gemini 4 Carbon", "MODEL-1: model pill restored after /clear");
      // Cross-client clear via push also preserves agent, clears stale _fromLivePrompt & refreshes model.
      fM1.setQuestion({ identity: "lp:2", title: "Pick 2", choices: [{ label: "B" }], _fromLivePrompt: true });
      const beforeXClear = clearStatusCount;
      fM1.M.chat.onPush({ push: "chat_delta", session: 7, data: { bound: false, agent: "agy", cleared_at_ms: 6000, items: [] } });
      await flush();
      assert.equal(fM1.entry.agent, "agy", "MODEL-1: cross-client clear preserves agent");
      assert.equal(fM1.find("chat-live-question").hidden, true, "MODEL-1: cross-client clear clears stale _fromLivePrompt");
      assert(clearStatusCount > beforeXClear, "MODEL-1: cross-client clear triggers refreshStatus");
      fM1.dispose();

      // MODEL-3: volatile foreground ignored when canonical agent known; _synthetic -> real preserves composerEpoch, model & open picker.
      const fM3 = fixture({
        capabilities: { chat_composer: true, composer_models: true },
        session: { id: 7, agent: "agy", state: "Waiting", cwd: "/work", _synthetic: true },
        handler: async (req) => {
          if (req.action === "chat_composer") {
            return { agent: "agy", supported: true, model: "gemini-4-carbon", model_label: "Gemini 4 Carbon", effort: "high" };
          }
          if (req.action === "composer_models") {
            return { supported: true, current: "gemini-4-carbon", items: [{ id: "gemini-4-carbon", label: "Gemini 4 Carbon", efforts: ["low", "high"] }] };
          }
          return { bound: true, agent: "agy", generation: "g3", items: [], next_offset: 0 };
        },
      });
      await flush();
      const epoch0 = fM3.entry.composerEpoch;
      fM3.buttons.find((b) => b.className === "composer-pill").action();
      await flush();
      assert.equal(fM3.find("chat-composer-suggestions").hidden, false);
      // Hydrate synthetic -> real snapshot with same compatible agent + new cwd/foreground.
      const s3 = fM3.state.sessions.get(7);
      s3._synthetic = false;
      s3.foreground = "git";
      s3.cwd = "/work/sub";
      fM3.update();
      await flush();
      assert.equal(fM3.entry.composerEpoch, epoch0, "MODEL-3: synthetic->real hydration does not bump composerEpoch");
      assert.equal(fM3.find("chat-composer-suggestions").hidden, false, "MODEL-3: synthetic->real hydration keeps model picker open");
      assert.equal(fM3.find("composer-model-name").textContent, "Gemini 4 Carbon", "MODEL-3: synthetic->real keeps model");
      // Subsequent volatile foreground churn with canonical agent does not bump epoch or close picker.
      s3.foreground = "node";
      fM3.update();
      assert.equal(fM3.entry.composerEpoch, epoch0, "MODEL-3: volatile foreground ignored when canonical agent is known");
      assert.equal(fM3.find("chat-composer-suggestions").hidden, false);
      fM3.dispose();

      // MODEL-4: exited bot chat displays configured bot model & opens working model/effort picker via loadBotModels + onPickBotModel.
      let botPicked = null;
      let botModelState = { agent: "agy", model: "gemini-4-carbon", label: "Gemini 4 Carbon", effort: "high" };
      const fM4 = fixture({
        capabilities: { chat_tail: true },
        session: { id: 7, agent: "agy", state: "Exited", exited: true },
        botSession: true,
        isSessionExited: () => true,
        getBotModel: () => botModelState,
        loadBotModels: async () => ({
          agent: "agy",
          supported: true,
          current: botModelState.model,
          effort: botModelState.effort,
          items: [
            { id: "gemini-4-carbon", label: "Gemini 4 Carbon", efforts: ["medium", "high"] },
            { id: "gemini-4-argon", label: "Gemini 4 Argon", efforts: ["medium", "high"] },
          ],
        }),
        onPickBotModel: async (picked) => {
          botPicked = picked;
          botModelState = { agent: "agy", model: picked.model, label: "Gemini 4 Argon", effort: picked.effort || "high" };
          return { applied: true, model: picked.model, label: "Gemini 4 Argon", effort: picked.effort || "high" };
        },
        handler: async () => ({ bound: true, agent: "agy", generation: "g4", items: [], next_offset: 0 }),
      });
      await flush();
      const m4Pill = fM4.find("composer-pill");
      assert.equal(m4Pill.hidden, false, "MODEL-4: exited bot chat shows model pill");
      assert.equal(fM4.find("composer-model-name").textContent, "Gemini 4 Carbon", "MODEL-4: exited bot chat displays configured bot model");
      m4Pill.action();
      await flush();
      const argonBtn = fM4.find("chat-composer-options").descendants().find((n) => n.attrs?.role === "option" && n.textContent.includes("Gemini 4 Argon"));
      assert(argonBtn, "MODEL-4: bot fallback picker renders models");
      argonBtn.action();
      await flush();
      assert.deepEqual({ ...botPicked }, { model: "gemini-4-argon", effort: "high" }, "MODEL-4: picking model calls onPickBotModel");
      assert.equal(fM4.find("composer-model-name").textContent, "Gemini 4 Argon");
      fM4.dispose();

      // MODEL-6 + MODEL-7 + MODEL-8: post-/clear effort chip sends set_model with activeModelId; pi controllable; dialog stays attached in place; enqueuePrompt works while modelPending.
      let showModalCount = 0;
      const setModelGate = deferred();
      const fM678 = fixture({
        capabilities: { chat_composer: true, composer_models: true, model_set: true, chat_interrupt: true },
        session: { id: 7, agent: "agy", state: "Working", cwd: "/work" },
        handler: async (req) => {
          if (req.action === "chat_poll") return { bound: false, agent: "agy", cleared_at_ms: 100, items: [], next_offset: 0 };
          if (req.action === "chat_composer") return { agent: "agy", supported: true, model: null, effort: "high", effort_supported: true };
          if (req.action === "composer_models") {
            return {
              supported: true,
              current: "gemini-4-carbon",
              items: [{ id: "gemini-4-carbon", label: "Gemini 4 Carbon", efforts: ["low", "high"] }],
            };
          }
          if (req.action === "set_model") return setModelGate.promise;
          return { sent: true };
        },
      });
      await flush();
      fM678.find("composer-pill").action();
      await flush();
      const dlg678 = fM678.find("chat-composer-suggestions").descendants().find((n) => n.tag === "dialog");
      dlg678.open = true;
      dlg678.showModal = () => { showModalCount++; dlg678.open = true; };
      const lowChip = fM678.find("chat-composer-options").descendants().find((n) => n.attrs?.role === "option" && n.textContent === "Low");
      lowChip.action();
      await flush();
      assert.equal(showModalCount, 0, "MODEL-7: paintChoices updates open modelDialog in place without re-calling showModal");
      const effCall = fM678.calls.find((c) => c.action === "set_model");
      assert.deepEqual({ ...effCall }, { action: "set_model", session: 7, model: "gemini-4-carbon", effort: "low" }, "MODEL-6: post-clear effort chip on agy sends set_model with activeModelId");
      // MODEL-8: enqueuePrompt allowed while modelPending is in flight.
      assert(fM678.entry.modelPending, "modelPending is active");
      fM678.input("queued while switching model");
      assert.equal(fM678.button("Queue").disabled, false, "MODEL-8: Queue button enabled while modelPending");
      fM678.button("Queue").action();
      assert.equal(fM678.entry.queuedPrompts.length, 1, "MODEL-8: prompt enqueued during modelPending");
      setModelGate.resolve({ applied: true, model: "gemini-4-carbon", effort: "low" });
      await flush();
      assert.equal(fM678.entry.modelPending, null);
      fM678.dispose();

      // MODEL-7: pi is controllable
      const fPi = fixture({
        capabilities: { chat_composer: true, composer_models: true },
        session: { id: 7, agent: "pi", state: "Waiting" },
        handler: async (req) =>
          req.action === "chat_composer"
            ? { agent: "pi", supported: false, model: null, model_label: null }
            : { bound: true, agent: "pi", generation: "gp", items: [], next_offset: 0 },
      });
      await flush();
      assert.equal(fPi.find("composer-pill").hidden, false, "MODEL-7: pi stays controllable and visible");
      fPi.dispose();

      // COMP-1 + COMP-3 + COMP-4 + COMP-5 + COMP-6 + COMP-7: composer vars mirroring, multi-image paste dedup/batch, signature-gated attachments, box tap focus, error clear on edit, CSS contracts.
      const appCss = fs.readFileSync(path.join(__dirname, "../src/mobile/assets/app.css"), "utf8");
      assert(appCss.includes("body[data-has-composer=true] #notice{bottom:min(calc(var(--vv-height,100svh) - 120px),calc(var(--chat-float-bottom,var(--chat-composer-h,110px)) + 8px + var(--keyboard-inset,0px)));right:max(60px,calc(var(--space-md) + env(safe-area-inset-right)))}"), "COMP-1: #notice anchors above live composer height and clears floating FABs");
      assert(appCss.includes("body[data-has-composer=true] .voice-pill{bottom:min(calc(var(--vv-height,100svh) - 120px),calc(var(--chat-float-bottom,var(--chat-composer-h,110px)) + 8px + var(--keyboard-inset,0px)))}"), "COMP-1: .voice-pill anchors above live composer height");
      assert(appCss.includes(".chat-attachments-list{display:flex;flex-wrap:nowrap;") && appCss.includes("overflow-x:auto;") && appCss.includes("max-height:84px"), "COMP-2: compact single-row horizontal attachment strip CSS");
      assert(appCss.includes(".chat-attachments-list .small::after{inset:0}"), "COMP-5: no vertical .small::after bleed in attachment strip");
      assert(appCss.includes("html.keyboard-open #mobile-app .chat-composer-box>.chat-input{max-height:min(96px,calc(var(--vv-height,100svh) * .22))}"), "COMP-2: bounded composer input height when keyboard open");
      assert(appCss.includes(":not(:has(.chat-attachment-chip)) .composer-send"), "COMP-7: attachment lights up primary send button even with empty textarea");

      const fComp = fixture({
        capabilities: { chat_tail: true, file_attachments: false },
        handler: async (req) =>
          req.action === "prompt"
            ? (() => { throw Object.assign(Error("bot session is not running; resume or start the session first"), { definitive: true }); })()
            : { bound: true, agent: "claude", generation: "gc", items: [], next_offset: 0 },
      });
      await flush();
      const mobileAppEl = new Element("div");
      const rootVars = new Map();
      mobileAppEl.style = {
        setProperty: (k, v) => rootVars.set(k, v),
        removeProperty: (k) => rootVars.delete(k),
      };
      fComp.doc.getElementById = (id) => (id === "mobile-app" ? mobileAppEl : null);
      const compEl = fComp.find("chat-composer");
      compEl.offsetHeight = 132;
      const shellEl = fComp.find("chat-view");
      shellEl.style = { setProperty: () => {} };
      fComp.update();
      assert.equal(rootVars.get("--chat-composer-h"), "132px", "COMP-1: mirrors --chat-composer-h to #mobile-app");
      assert.equal(rootVars.get("--chat-float-bottom"), "132px", "COMP-1: mirrors --chat-float-bottom to #mobile-app");
      fComp.setVisible(false);
      assert.equal(rootVars.has("--chat-composer-h"), false, "COMP-1: clears root vars on setVisible(false)");
      fComp.setVisible(true);
      assert.equal(rootVars.get("--chat-composer-h"), "132px", "COMP-1: restores root vars on setVisible(true)");

      // MOB-1 + COMP-6: definitive error shows actual error text directly, and editing input clears it.
      fComp.input("fail me");
      fComp.submit();
      await flush();
      assert.equal(
        fComp.find("chat-live-text").textContent,
        "bot session is not running; resume or start the session first",
        "MOB-1: definitive rejection shows actual error message directly",
      );
      fComp.input("edited draft");
      assert.equal(fComp.entry.progress, null, "COMP-6: editing input clears error progress");

      // COMP-3 + COMP-4 + COMP-5: multi-image paste deduplicates items vs files, batches maxBytes once, signature-gates DOM, and preserves focus on remove & box click.
      const pasteBudgets = [];
      fComp.prepare = async (_s, f, opts) => {
        pasteBudgets.push({ name: f.name, maxBytes: opts?.maxBytes });
        return { mime: "image/png", data: "AAAA" };
      };
      let focusCount = 0;
      const compInput = fComp.find("chat-input");
      compInput.focus = () => { focusCount++; fComp.doc.activeElement = compInput; };
      // Text-only paste does NOT preventDefault.
      const textPaste = new Event("paste", { cancelable: true });
      textPaste.clipboardData = { items: [{ kind: "string" }], files: [], getData: () => "hello" };
      compInput.dispatchEvent(textPaste);
      assert.equal(textPaste.defaultPrevented, false, "COMP-3: text-only paste not prevented");
      // 2-image paste with BOTH items and files (must deduplicate to 2, not 4!).
      const img1 = { name: "p1.png", type: "image/png" },
        img2 = { name: "p2.png", type: "image/png" };
      const imgPaste = new Event("paste", { cancelable: true });
      imgPaste.clipboardData = {
        items: [
          { kind: "file", getAsFile: () => img1 },
          { kind: "file", getAsFile: () => img2 },
        ],
        files: [img1, img2],
        getData: () => "",
      };
      compInput.dispatchEvent(imgPaste);
      await flush();
      assert.equal(imgPaste.defaultPrevented, true, "COMP-3: pure image paste calls preventDefault");
      assert.equal(fComp.entry.attachments.length, 2, "COMP-3: deduplicates items vs files");
      assert.equal(pasteBudgets.length, 2, "COMP-3: batched paste prepares each image once with split budget");
      assert.equal(pasteBudgets[0].maxBytes, pasteBudgets[1].maxBytes, "COMP-3: perPhotoMax computed once for batch");
      assert(pasteBudgets[0].maxBytes > 0, "COMP-3: perPhotoMax split for 2 images");
      // COMP-4: unchanged attachments do NOT call replaceChildren on updateComposer.
      const attList = fComp.find("chat-actions chat-attachments-list");
      let replaceCount = 0;
      const origReplace = attList.replaceChildren.bind(attList);
      attList.replaceChildren = (...args) => { replaceCount++; return origReplace(...args); };
      fComp.update();
      assert.equal(replaceCount, 0, "COMP-4: signature gate skips redundant replaceChildren");
      // COMP-5: clicking composer box focuses input, removing attachment keeps focus on input.
      const beforeFocus = focusCount;
      const compBox = fComp.find("chat-composer-box");
      const boxClick = new Event("click");
      Object.defineProperty(boxClick, "target", { value: compBox });
      compBox.dispatchEvent(boxClick);
      assert(focusCount > beforeFocus, "COMP-5: tapping composer box padding focuses input");
      const beforeRmFocus = focusCount;
      fComp.button("Remove photo").action();
      assert(focusCount > beforeRmFocus, "COMP-5: removing attachment preserves input focus");
      fComp.dispose();
      assert.equal(rootVars.has("--chat-composer-h"), false, "COMP-1: unmount clears root composer vars");

      // BOT-1 + BOT-5 + BOT-6 + MOB-4A: agent_exited, auto-resume session_id switch, /clear never calls onSendExited, BOT-6 nextEntry error propagation, MOB-4A slash submit with suggestions open.
      let clearCalledResume = false;
      const fClearEx = fixture({
        capabilities: { chat_tail: true, command_catalog: true },
        session: { id: 7, agent: "agy", state: "Running", exited: false, agent_exited: true },
        botSession: true,
        onSendExited: async () => { clearCalledResume = true; return 99; },
        handler: async (req) =>
          req.action === "command_catalog"
            ? { items: [{ name: "compact", text: "/compact", kind: "Command" }] }
            : req.action === "chat_poll"
              ? { bound: true, agent: "agy", generation: "g5", items: [], next_offset: 0 }
              : { sent: true, cleared: req.text === "/clear" },
      });
      await flush();
      assert.equal(fClearEx.find("badge").dataset.state, "Exited", "BOT-1: agent_exited marks bot chat Exited");
      fClearEx.input("/clear");
      fClearEx.submit();
      await flush();
      assert.equal(clearCalledResume, false, "BOT-5: /clear on exited bot chat must NOT invoke onSendExited");
      fClearEx.dispose();

      // MOB-4A: explicit submit of /compact while suggestions popover is open dispatches prompt!
      const fSlash = fixture({
        capabilities: { chat_tail: true, command_catalog: true },
        handler: async (req) =>
          req.action === "command_catalog"
            ? { items: [{ name: "compact", text: "/compact", kind: "Command" }] }
            : req.action === "chat_poll"
              ? { bound: true, agent: "claude", generation: "gs", items: [], next_offset: 0 }
              : { sent: true, session_id: 88 },
      });
      await flush();
      fSlash.input("/compact");
      await flush();
      assert.equal(fSlash.find("chat-composer-suggestions").hidden, false);
      fSlash.submit();
      await flush();
      assert(fSlash.calls.some((c) => c.action === "prompt" && c.text === "/compact"), "MOB-4A: Send dispatches /compact even with suggestions open");
      assert.equal(fSlash.find("chat-composer-suggestions").hidden, true);
      fSlash.dispose();

      // BOT-1 auto-resume session_id switch + BOT-6 nextEntry error propagation.
      let switchedTo = null;
      const fAuto = fixture({
        capabilities: { chat_tail: true },
        botSession: true,
        onSessionSwitch: (sid) => { switchedTo = sid; },
        handler: async (req) =>
          req.action === "prompt"
            ? { sent: true, session_id: 123 }
            : { bound: true, agent: "agy", generation: "ga", items: [], next_offset: 0 },
      });
      await flush();
      fAuto.input("wake via backend");
      fAuto.submit();
      await flush();
      assert.equal(switchedTo, 123, "BOT-1: backend auto-resume session_id invokes onSessionSwitch");
      fAuto.dispose();

      const restoredPayloads = [];
      let sendingDuringRpc = false;
      const sharedCache = new Map([
        [99, { items: [], offset: 0, generation: "", agent: "agy", bound: false, loaded: false, pages: [], progress: null, notifyComposer: (arg) => { if (arg) restoredPayloads.push(arg); } }],
      ]);
      const fB6 = fixture({
        capabilities: { chat_tail: true, file_attachments: true },
        chatCache: sharedCache,
        session: { id: 7, agent: "agy", state: "Exited", exited: true },
        botSession: true,
        onSendExited: async () => 99,
        attachFile: async () => ({ kind: "file", attachmentId: "b".repeat(32), name: "a.pdf", size: 100 }),
        handler: async (req) => {
          if (req.action === "prompt") {
            sendingDuringRpc = Boolean(sharedCache.get(99)?.sending);
            throw Object.assign(Error("disk full"), { definitive: true });
          }
          return { bound: true, agent: "agy", generation: "gb6", items: [], next_offset: 0 };
        },
      });
      await flush();
      const b6Picker = fB6.root.descendants().find((n) => n.tag === "input" && n.type === "file");
      b6Picker.files = [{ name: "a.pdf", type: "application/pdf", size: 100 }];
      b6Picker.dispatchEvent(new Event("change"));
      await flush();
      fB6.input("attach fail");
      fB6.submit();
      await flush();
      assert.equal(sendingDuringRpc, true, "BOT-6: nextEntry.sending locked to true while resumed attachment RPC is in flight");
      assert.equal(sharedCache.get(99).sending, false, "BOT-6: nextEntry.sending cleared in finally");
      assert.equal(sharedCache.get(99).progress?.phase, "error", "BOT-6: failed resumed prompt transitions nextEntry.progress to error");
      assert.equal(sharedCache.get(99).progress?.definitive, true, "BOT-6: definitive flag propagated to nextEntry");
      assert.equal(sharedCache.get(99).attachments?.length, 1, "BOT-6: failed resumed prompt migrates attachments to nextEntry");
      assert.equal(sharedCache.get(99).attachments?.[0]?.name, "a.pdf");
      assert.equal(fB6.entry.attachments?.length || 0, 0, "BOT-6: migrated attachments removed from old exited entry");
      assert.deepEqual(
        restoredPayloads.map((p) => ({ ...p })),
        [{ restore: true, text: "attach fail" }],
        "BOT-6: draft text migrated and restore notification sent to nextEntry",
      );
      fB6.dispose();

      // Resumed attachment success when old view unmounts during `onSendExited` still awaits `nextEntry.pollNow()`.
      let nextPollCalls = 0;
      const pollCache = new Map([
        [105, { items: [], offset: 0, generation: "", agent: "agy", bound: true, loaded: true, pages: [], progress: null, pollNow: async () => { nextPollCalls++; } }],
      ]);
      let fB6Ok;
      fB6Ok = fixture({
        capabilities: { chat_tail: true, file_attachments: true },
        chatCache: pollCache,
        session: { id: 8, agent: "agy", state: "Exited", exited: true },
        botSession: true,
        onSendExited: async () => {
          fB6Ok.dispose();
          return 105;
        },
        attachFile: async () => ({ kind: "file", attachmentId: "c".repeat(32), name: "ok.pdf", size: 64 }),
        handler: async (req) =>
          req.action === "chat_poll"
            ? { bound: true, agent: "agy", generation: "gb6ok", items: [], next_offset: 0 }
            : { sent: true },
      });
      await flush();
      const okPicker = fB6Ok.root.descendants().find((n) => n.tag === "input" && n.type === "file");
      okPicker.files = [{ name: "ok.pdf", type: "application/pdf", size: 64 }];
      okPicker.dispatchEvent(new Event("change"));
      await flush();
      fB6Ok.input("resumed attach ok");
      fB6Ok.submit();
      await flush();
      assert.equal(nextPollCalls, 1, "BOT-6: unmounted old session awaits nextEntry.pollNow() after attachment send succeeds");
      assert.equal(pollCache.get(105).sending, false);

      console.log("PASS MODEL-1/3/4/6/7/8, COMP-1..7, BOT-1/5/6, MOB-1, MOB-4A mobile_chat regressions");
    }
    // A2Z PR-D regressions: H-03 decision notice, H-06 optimistic eviction on assistant reply,
    // H-07 bot_notes interleaving above final assistant reply, H-08 session_state sync,
    // H-10(d) normal queued Edit button, H-15 multiline <br>, bare file:// chip, compact photo #N chip.
    {
      let stateNotified = null;
      let pollStep = 0;
      const prd = fixture({
        lang: "ko",
        capabilities: { chat_tail: true, chat_interrupt: true },
        session: { id: 77, agent: "agy", state: "Working", state_since_unix_ns: "1" },
        botSession: true,
        handler: async (req) => {
          if (req.action === "chat_poll") {
            if (pollStep === 0) {
              return {
                bound: true,
                agent: "agy",
                generation: "gprd",
                session_state: "Working",
                items: [
                  {
                    id: "0:0",
                    kind: "bot_decision_answer",
                    item_num: "3",
                    title: "배포 승인",
                    text: "카나리 10%",
                    at: "2026-12-09T10:00:00Z",
                  },
                  {
                    id: "0:1",
                    kind: "user",
                    text: "첫째 줄\n둘째 줄 file:///Users/macmini/plain.txt.",
                    file_path: "/tmp/mobile-f2f6886955434eebf8ab9deffc2cc267319b7ef97cbc8187c9714e21948272b7.jpg",
                    at: "2026-12-09T10:00:05Z",
                  },
                ],
                next_offset: 50,
              };
            }
            return {
              bound: true,
              agent: "agy",
              generation: "gprd",
              session_state: "Done",
              items: [
                {
                  id: "50:0",
                  kind: "assistant",
                  text: "최종 답변입니다.",
                  at: "2026-12-09T10:00:12Z",
                },
              ],
              bot_notes: [
                {
                  id: "item:it1:1",
                  kind: "item",
                  at_ms: Date.parse("2026-12-09T10:00:08Z"),
                  action: "status",
                  status: "done",
                  item_number: 3,
                  title: "배포 승인",
                  detail: "",
                },
                {
                  id: "mem:m1",
                  kind: "memory",
                  at_ms: Date.parse("2026-12-09T10:00:13Z"),
                  added: ["카나리 10% 선호"],
                  removed: [],
                  other_changes: false,
                },
              ],
              next_offset: 120,
            };
          }
          return { sent: true };
        },
      });
      prd.ctx.onSessionState = (sid, st) => { stateNotified = [sid, st]; };
      await flush();
      // H-03: decision notice row rendered, not user bubble
      const decNotice = prd.root.descendants().find((n) => String(n.className || "").includes("chat-decision-notice"));
      assert(decNotice && decNotice.textContent.includes("항목 #3 답변됨") && decNotice.textContent.includes("카나리 10%"), "H-03: decision answer renders as compact system notice");
      // H-15: user bubble preserves single \n as <br>, auto-chips bare file://, shortens mobile-<64hex>.jpg to 사진 #1
      const userCard = prd.root.descendants().find((n) => String(n.className || "").includes("chat-user"));
      assert(userCard.descendants().some((n) => n.tag === "br"), "H-15: single newline preserved as <br> in user bubble");
      const fileChip = userCard.descendants().find((n) => String(n.className || "") === "chat-file-chip");
      assert(fileChip && fileChip.textContent === "plain.txt", "H-15: bare file:/// URL auto-chipped");
      const attChip = userCard.descendants().find((n) => String(n.className || "").includes("chat-user-attachment-chip"));
      assert(attChip && attChip.textContent === "사진 #1", "H-15: 64-hex mobile photo chip compacted to 사진 #1");
      // H-10(d): normal queued item (queuePaused=false) exposes Edit button and restores draft
      prd.entry.queuedPrompts = [{ id: 101, text: "대기 중 편집 테스트", attachments: [] }];
      prd.entry.queuePaused = false;
      prd.update();
      await flush();
      const editBtn = prd.root.descendants().find((n) => n.tag === "button" && n.textContent === "수정");
      assert(editBtn, "H-10(d): normal queued prompt has Edit button");
      editBtn.click();
      await flush();
      assert.equal(prd.entry.queuedPrompts.length, 0, "H-10(d): Edit removes item from queue");
      assert.equal(prd.find("chat-input").value, "대기 중 편집 테스트", "H-10(d): Edit restores queued text to composer");
      prd.input("");
      // H-06: canConfirm=true accepted optimistic bubble evicted when assistant reply arrives
      prd.entry.progress = {
        phase: "accepted",
        text: "낙관적 메시지",
        ids: new Set(prd.entry.items.map((i) => i.id)),
        canConfirm: true,
        generation: "gprd",
      };
      prd.update();
      await flush();
      assert(prd.root.descendants().some((n) => String(n.className || "").includes("chat-optimistic")), "H-06: optimistic mounted before reply");
      // Advance poll to Done + assistant reply + bot_notes
      pollStep = 1;
      await prd.entry.pollNow();
      await flush();
      assert(!prd.root.descendants().some((n) => String(n.className || "").includes("chat-optimistic")), "H-06: optimistic bubble evicted when assistant reply arrives even with canConfirm=true");
      // H-08: session_state Done synced immediately to composer & onSessionState callback
      assert.deepEqual(stateNotified, [7, "Done"], "H-08: authoritative session_state notifies host");
      assert.equal(prd.find("primary composer-send").dataset.mode, "send", "H-08: composer immediately returns to send mode");
      // H-07: bot_notes (item + memory) interleaved strictly BEFORE the final assistant reply
      const feedKids = prd.find("chat-feed").children;
      const itemNoteIdx = feedKids.findIndex((n) => n.dataset?.botNoteId === "item:it1:1");
      const memNoteIdx = feedKids.findIndex((n) => n.dataset?.botNoteId === "mem:m1");
      const assistIdx = feedKids.findIndex((n) => String(n.className || "").includes("chat-assistant"));
      assert(itemNoteIdx >= 0 && memNoteIdx >= 0 && assistIdx >= 0, "H-07: item note, memory note, and assistant reply rendered");
      assert(itemNoteIdx < assistIdx && memNoteIdx < assistIdx, `H-07: bot notes must render BEFORE assistant reply (item=${itemNoteIdx}, mem=${memNoteIdx}, assist=${assistIdx})`);
      prd.dispose();
      console.log("PASS A2Z PR-D chat regressions: H-03, H-06, H-07, H-08, H-10(d), H-15");
    }

    // M-04, M-09, M-11, M-12, M-13, M-17 (chat.js) + M-01, M-02, M-03, M-05, M-06, M-07, M-08, M-10, M-14, M-15, M-16 (bots.js & client.js)
    {
      // M-04: multi_select numbered_menu in chat.js submits multi_selected
      const fMulti = fixture({
        capabilities: { chat_tail: true, chat_composer: true, live_prompt_reply: true },
        handler: async (req) => {
          if (req.action === "chat_composer") {
            return {
              agent: "claude",
              supported: true,
              live_prompt: {
                kind: "numbered_menu",
                prompt: "Choose targets",
                multi_select: true,
                options: [
                  { number: 1, label: "iOS", checked: false },
                  { number: 2, label: "macOS", checked: true },
                  { number: 3, label: "Web", checked: false },
                ],
                checked: [1],
                allows_other: false,
              },
            };
          }
          if (req.action === "chat_poll") {
            return { bound: true, agent: "claude", generation: "gm4", items: [], next_offset: 10 };
          }
          return { ok: true };
        },
      });
      await flush();
      const webBtn = fMulti.root.descendants().find((n) => n.tag === "button" && String(n.textContent || "").includes("Web"));
      const submitBtn = fMulti.root.descendants().find((n) => n.tag === "button" && n.textContent === "Submit");
      assert(webBtn && submitBtn, "M-04: multi_select toggle and Submit buttons rendered");
      webBtn.action();
      await submitBtn.action();
      await flush();
      assert(
        fMulti.calls.some((c) => c.action === "live_prompt_reply" && JSON.stringify(c.multi_selected) === "[1,2]"),
        "M-04: multi_select sends sorted multi_selected indices",
      );
      fMulti.dispose();

      // M-09: historical permission followed by assistant reply does NOT suppress fallbackPermCard
      const fHistPerm = fixture({
        capabilities: { chat_tail: true, chat_composer: true, live_prompt_reply: true },
        handler: async (req) => {
          if (req.action === "chat_composer") {
            return {
              agent: "claude",
              supported: true,
              live_prompt: { kind: "yes_no", prompt: "Run deploy now?" },
            };
          }
          if (req.action === "chat_poll") {
            return {
              bound: true,
              agent: "claude",
              generation: "gm9",
              items: [
                { id: "old-p", kind: "permission", tool_name: "Bash", text: "Old command?" },
                { id: "a1", kind: "assistant", text: "Old command finished." },
              ],
              next_offset: 50,
            };
          }
          return { ok: true };
        },
      });
      await flush();
      const fallbackCard = fHistPerm.root.descendants().find((n) => n.dataset?.livePermission === "true");
      assert(fallbackCard, "M-09: fallback live permission card renders despite historical permission item");
      const oldCard = fHistPerm.root.descendants().find((n) => String(n.className || "").includes("chat-permission") && n !== fallbackCard);
      assert(oldCard && !oldCard.descendants().some((b) => b.tag === "button" && b.textContent === "Approve"), "M-09: historical permission card must not receive live Approve button");
      fHistPerm.dispose();

      // M-11: chat_stale while hidden invalidates subscribedOffset so returning visible re-subscribes even at same offset
      const fStale = fixture({
        capabilities: { chat_tail: true, chat_push: true },
        handler: async (req) => {
          if (req.action === "chat_poll") {
            return { bound: true, agent: "claude", generation: "gm11", items: [], next_offset: 42 };
          }
          return { ok: true };
        },
      });
      await flush();
      const subsBefore = fStale.calls.filter((c) => c.action === "chat_subscribe").length;
      assert.equal(subsBefore, 1, "M-11: initial subscribe sent");
      fStale.setVisible(false);
      fStale.M.chat.onPush({ push: "chat_stale", session: 7 });
      fStale.setVisible(true);
      await flush();
      const subsAfter = fStale.calls.filter((c) => c.action === "chat_subscribe").length;
      assert(subsAfter >= 2, `M-11: chat_stale while hidden must force re-subscribe (got ${subsAfter})`);
      fStale.dispose();

      // M-12: Action::Prompt session switch seeds optimistic progress on switchedSid before onSessionSwitch
      let seededOnSwitch = null;
      const switchCache = new Map();
      const fSwitch = fixture({
        capabilities: { chat_tail: true },
        chatCache: switchCache,
        botSession: true,
        onSessionSwitch: (sid) => {
          seededOnSwitch = switchCache.get(sid)?.progress || null;
        },
        handler: async (req) => {
          if (req.action === "chat_poll") {
            return { bound: true, agent: "claude", generation: "gm12", items: [], next_offset: 10 };
          }
          if (req.action === "prompt") {
            return { sent: true, session_id: 88 };
          }
          return { ok: true };
        },
      });
      await flush();
      fSwitch.input("resume hello");
      fSwitch.submit();
      await flush();
      assert(seededOnSwitch && seededOnSwitch.phase === "accepted" && seededOnSwitch.text === "resume hello", "M-12: switched session receives seeded accepted progress before unmount");
      fSwitch.dispose();

      // M-13: cleanRpcError redacts local paths and preserves non-Usage-API HTTP status
      const fErr = fixture({
        capabilities: { chat_tail: true },
        handler: async (req) => {
          if (req.action === "chat_poll") return { bound: true, agent: "claude", generation: "ge", items: [], next_offset: 0 };
          if (req.action === "prompt") throw Object.assign(Error("Workspace '/Users/owen/missing' not found (HTTP 429)"), { definitive: true });
          return { ok: true };
        },
      });
      await flush();
      fErr.input("hi");
      fErr.submit();
      await flush();
      assert(
        fErr.errors.some((e) => String(e).includes("[path]") && String(e).includes("HTTP 429") && !String(e).includes("/Users/owen")),
        "M-13: path redacted in-place while preserving actionable reason: " + fErr.errors.join("; "),
      );
      fErr.dispose();

      // M-17: live bot session model change syncs to onPickBotModel(silentSync: true) + fallback when composer_models unsupported
      const syncedModels = [];
      let fallbackLoaded = false;
      const fModel = fixture({
        capabilities: { chat_tail: true, chat_composer: true, composer_models: true },
        botSession: true,
        loadBotModels: async () => {
          fallbackLoaded = true;
          return { agent: "opencode", supported: true, current: "m1", items: [{ id: "m1", label: "Model 1", efforts: [] }] };
        },
        onPickBotModel: async (arg) => {
          syncedModels.push(arg);
          return { applied: true, model: arg.model, effort: arg.effort || null };
        },
        handler: async (req) => {
          if (req.action === "chat_poll") return { bound: true, agent: "claude", generation: "gm17", items: [], next_offset: 0 };
          if (req.action === "chat_composer") return { agent: "claude", supported: true, model: "sonnet", effort: "medium", effort_supported: true };
          if (req.action === "composer_models") return { supported: true, current: "sonnet", items: [{ id: "opus", label: "Opus", efforts: ["low", "high"] }] };
          if (req.action === "set_model") return { applied: true, model: "opus", effort: "high" };
          return { ok: true };
        },
      });
      await flush();
      fModel.find("composer-pill").action();
      await flush();
      const opusOpt = fModel.root.descendants().find((n) => n.tag === "button" && String(n.textContent || "").includes("Opus"));
      assert(opusOpt, "M-17: model option present");
      opusOpt.action();
      await flush();
      assert(syncedModels.some((m) => m.model === "opus" && m.silentSync === true), "M-17: live model change syncs to bots.update via silentSync");
      fModel.dispose();

      const fModelFallback = fixture({
        capabilities: { chat_tail: true, chat_composer: true, composer_models: true },
        botSession: true,
        loadBotModels: async () => {
          fallbackLoaded = true;
          return { agent: "opencode", supported: true, current: "m1", items: [{ id: "m1", label: "Model 1", efforts: [] }] };
        },
        onPickBotModel: async (arg) => ({ applied: true, model: arg.model }),
        handler: async (req) => {
          if (req.action === "chat_poll") return { bound: true, agent: "opencode", generation: "gm17b", items: [], next_offset: 0 };
          if (req.action === "chat_composer") return { agent: "opencode", supported: false };
          if (req.action === "composer_models") return { supported: false, reason: "unsupported" };
          return { ok: true };
        },
      });
      await flush();
      fModelFallback.find("composer-pill").action();
      await flush();
      assert.equal(fallbackLoaded, true, "M-17: unsupported live composer_models falls back to loadBotModels");
      fModelFallback.dispose();

      // M-06: client.js gives bots.groups.send 120s and bots.chat.regenerate_title 45s
      const clientSrc = fs.readFileSync(path.join(__dirname, "../src/mobile/assets/client.js"), "utf8");
      assert(clientSrc.includes('"bots.chat.regenerate_title"'), "M-06: bots.chat.regenerate_title in LONG_RPC_ACTIONS");
      assert(clientSrc.includes('EXTRA_LONG_RPC_ACTIONS = new Set(["bots.groups.send"])') && clientSrc.includes("120e3"), "M-06: bots.groups.send has 120s deadline");

      // Behavioral bots.js runtime regressions for M-01, M-02, M-03, M-05, M-07, M-08, M-10, M-14, M-16
      {
        const bTimers = [];
        let bNextId = 1;
        const bSandbox = vm.createContext({
          KrillMobile: { screens: {}, chat: { renderRichText: (el, txt) => el("p", txt) } },
          document: { visibilityState: "visible", addEventListener() {}, removeEventListener() {} },
          setTimeout(fn, ms) {
            const id = bNextId++;
            bTimers.push({ id, fn, ms, cleared: false });
            return id;
          },
          clearTimeout(id) {
            for (const tm of bTimers) if (tm.id === id) tm.cleared = true;
          },
          Promise,
          Map,
          Set,
          Date,
          Math,
          JSON,
          Error,
          RegExp,
          Array,
          Object,
          Number,
          String,
          Boolean,
          encodeURIComponent,
          decodeURIComponent,
          URL,
          AbortController,
        });
        vm.runInContext(
          fs.readFileSync(path.join(__dirname, "../src/mobile/assets/screens/bots.js"), "utf8"),
          bSandbox,
        );
        const makeEl = (tag, text, cls) => {
          const node = new Element(tag, text, cls);
          node.classList = {
            add: (...cs) => { node.className = [node.className || "", ...cs].filter(Boolean).join(" "); },
            toggle: () => {},
          };
          node.querySelector = (sel) => {
            const clsName = sel.startsWith(".") ? sel.slice(1) : null;
            return node.descendants().find((n) => (clsName ? String(n.className || "").split(/\s+/).includes(clsName) : n.tag === sel)) || null;
          };
          node.querySelectorAll = (sel) => {
            const clsName = sel.startsWith(".") ? sel.slice(1) : null;
            return node.descendants().filter((n) => (clsName ? String(n.className || "").split(/\s+/).includes(clsName) : n.tag === sel));
          };
          node.focus = () => {};
          node.contains = (other) => node === other || node.descendants().includes(other);
          return node;
        };

        // M-01 + M-02 + M-05 + M-07 + M-08 + M-14 on bots hub group chat
        const grpCalls = [];
        const grpToasts = [];
        const grpSheets = [];
        let sendGate = null;
        let readCount = 0;
        let groupFailNext = false;
        let botsRev = "r1";
        let hostPhase = "ready";
        let roomMsgs = [{ message_id: "m0", sender_id: "b1", sender_name: "QA/Dev", body: "Ready", created_at_ms: 1000 }];
        const grpAbort = new AbortController();
        const grpRoot = makeEl("root");
        const grpHost = () => ({
          id: "h1",
          name: "Mac",
          ready: hostPhase === "ready",
          connection: { phase: hostPhase, blocked: false },
          snapshot: { capabilities: { bots: true, bots_bundle: true }, bots: { rev: botsRev }, sessions: [] },
        });
        const grpCtx = {
          el: makeEl,
          button: (label, action, cls) => {
            const b = makeEl("button", label, cls);
            b.action = action;
            b.setAttribute("aria-label", label);
            return b;
          },
          header: (title) => {
            const h = makeEl("header");
            h.append(makeEl("h1", title));
            return h;
          },
          t: (s, ...v) => v.reduce((o, x, i) => o.replaceAll(`{${i}}`, String(x)), s),
          signal: grpAbort.signal,
          route: { groupId: "g-51", groupHostId: "h1" },
          state: {
            connection: { phase: "ready" },
            snapshot: grpHost().snapshot,
            hosts: [grpHost()],
            drafts: new Map(),
            ui: {},
          },
          getConnections: () => [grpHost()],
          filteredConnections: () => [grpHost()],
          go: () => {},
          toast: (m) => grpToasts.push(m),
          act: (fn) => Promise.resolve().then(fn),
          sheet: (title, _a, _d, render) => {
            const body = makeEl("div");
            render(body, new AbortController().signal);
            grpSheets.push({ title, body });
          },
          rpcForHost: async (_hid, req) => {
            grpCalls.push(req);
            if (req.action === "bots.hub") {
              if (req.since === "ehub1") return { unchanged: true };
              // Return 0 groups in hub (simulating >50 groups cap / direct group route)
              return { bots: [], items: [], requests: [], statuses: [], groups: [], sessions: [], etag: "ehub1" };
            }
            if (req.action === "bots.groups.read") {
              readCount++;
              if (groupFailNext) {
                groupFailNext = false;
                throw Error("Transient read error");
              }
              return {
                group: {
                  group: { id: "g-51", name: "Ops Room", bot_ids: ["b1", "b2"] },
                  members: [
                    { id: "b1", name: "QA/Dev", slug: "qa-dev", paused: false },
                    { id: "b2", name: "Release Bot", slug: "release-bot", paused: true },
                  ],
                  reply_audience: { bot: { bot_id: "b1" } },
                  threads: [{ thread_id: "th-1", title: "Main thread" }],
                  active_thread_id: "th-1",
                  messages: roomMsgs,
                  active_turns: [],
                  active_run: false,
                  has_earlier: false,
                },
              };
            }
            if (req.action === "bots.groups.send") {
              let resolveSend;
              const p = new Promise((r) => { resolveSend = r; });
              sendGate = { req, resolve: resolveSend };
              return p;
            }
            if (req.action === "bots.groups.set_audience") {
              return { group_id: req.group_id, reply_audience: req.reply_audience };
            }
            return { models: [], templates: [] };
          },
          rpc: (req) => grpCtx.rpcForHost("h1", req),
        };

        // M-14: initial loadGroup error renders in-room error + Retry card instead of dropping to hub
        groupFailNext = true;
        const hubView = bSandbox.KrillMobile.screens.bots(grpRoot, grpCtx);
        await flush();
        assert(grpRoot.textContent.includes("Transient read error"), "M-14: loadGroup error rendered in-room instead of swallowed");
        const retryGrpBtn = grpRoot.descendants().find((n) => n.tag === "button" && n.textContent === "Retry");
        assert(retryGrpBtn, "M-14: in-room Retry button present");
        await retryGrpBtn.action();
        await flush();

        // M-08: punctuation-unsafe bot name "QA/Dev" uses slug "@qa-dev" chip, and resolves member names even when hub bots=[]
        assert(grpRoot.textContent.includes("QA/Dev, Release Bot"), "M-08: group members resolved from room.members");
        const qaChip = grpRoot.descendants().find((n) => n.tag === "button" && n.textContent === "@qa-dev");
        assert(qaChip, "M-08: punctuation-unsafe name uses slug @qa-dev chip");

        // M-07: reply_audience { bot: { bot_id: "b1" } } synced into groupModeSelect and preserved on send
        const modeSel = grpRoot.descendants().find((n) => n.tag === "select" && n.attrs["aria-label"] === "Reply mode");
        assert.equal(modeSel.value, "bot:b1", "M-07: groupModeSelect syncs persisted single-bot reply_audience");

        // M-01: background load(false) bumping loadSeq during in-flight bots.groups.send MUST NOT abort submitGroup
        const ta = grpRoot.descendants().find((n) => n.tag === "textarea");
        const sendBtn = grpRoot.descendants().find((n) => n.tag === "button" && n.textContent === "Send");
        ta.value = "check deploy";
        const sendPromise = sendBtn.action();
        await flush();
        assert(sendGate, "M-01: bots.groups.send in flight");
        assert.equal(JSON.stringify(sendGate.req.reply_audience), JSON.stringify({ bot: { bot_id: "b1" } }), "M-07: single-bot reply_audience sent");
        // Trigger background snapshot refresh while send is in-flight!
        botsRev = "r2";
        grpCtx.state.snapshot = grpHost().snapshot;
        hubView.update();
        for (const tm of bTimers.slice()) {
          if (!tm.cleared && tm.ms === 300) {
            tm.cleared = true;
            tm.fn();
          }
        }
        await flush();
        roomMsgs = [...roomMsgs, { message_id: "m1", sender_id: "owner", sender_name: "owner", body: "check deploy", created_at_ms: 2000 }];
        sendGate.resolve({ message: { message_id: "m1", mentions: ["b1"] }, dispatched_bots: [] });
        await sendPromise;
        await flush();
        assert.equal(ta.value, "", "M-01: textarea cleared even after background load(false) bumped loadSeq");
        assert(grpToasts.some((m) => m.includes("No bots could reply")), "M-07: paused/failed dispatch shows accurate toast instead of Use @mention");

        // M-02: snapshot.bots.rev change refreshes group room even when bots.hub returns unchanged: true
        const readsBeforeSnap = readCount;
        botsRev = "r3";
        grpCtx.state.snapshot = grpHost().snapshot;
        hubView.update();
        for (const tm of bTimers.slice()) {
          if (!tm.cleared && tm.ms === 300) {
            tm.cleared = true;
            tm.fn();
          }
        }
        await flush();
        assert(readCount > readsBeforeSnap, "M-02: open group refreshed on snapshot rev change even when bots.hub returned unchanged:true");

        // M-05: transient WS disconnect on recoverable paired host keeps group open and reloads on reconnect
        hostPhase = "connecting";
        grpCtx.state.connection = { phase: "connecting" };
        hubView.update();
        await flush();
        assert(grpRoot.descendants().some((n) => String(n.className || "").includes("bot-group-promoted")), "M-05: transient disconnect preserves open group chat");
        hostPhase = "ready";
        grpCtx.state.connection = { phase: "ready" };
        const readsBeforeReconnect = readCount;
        hubView.update();
        await flush();
        assert(readCount > readsBeforeReconnect, "M-05: reconnect refreshes preserved group chat");

        // M-10: openCreateBotSheet restricts agy efforts to protocol-valid set and hides Effort for opencode
        const newBotBtn = grpRoot.descendants().find((n) => n.tag === "button" && n.textContent === "New Bot");
        newBotBtn.action();
        await flush();
        const createBody = grpSheets.at(-1)?.body;
        const agentSel = createBody.descendants().find((n) => n.tag === "select" && n.attrs["aria-label"] === "Agent");
        const effSel = createBody.descendants().find((n) => n.tag === "select" && n.attrs["aria-label"] === "Effort");
        agentSel.value = "agy";
        agentSel.dispatchEvent(new Event("change"));
        const agyOpts = effSel.children.map((o) => o.value);
        assert(!agyOpts.includes("none") && !agyOpts.includes("minimal") && !agyOpts.includes("ultra"), `M-10: agy create effort options must exclude protocol-rejected values (got ${agyOpts.join(",")})`);
        agentSel.value = "opencode";
        agentSel.dispatchEvent(new Event("change"));
        assert.equal(effSel.hidden, true, "M-10: unsupported agent opencode hides Effort select");
        grpAbort.abort();
      }

      console.log("PASS mobile bot audit M-01..M-17 JS regressions");
    }

    // Bot chat scroll regressions (causes 1..4: bottom history retention, botNotes gating/reconcile/anchor/single scrollTop write, short-feed fillHistory, static CSS padding & snapback guard)
    {
      // Cause 1: scrolling to bottom (gap <= 2) & clicking jumpBtn preserve contiguous loaded history and resume live polling/push.
      {
        const allItems = Array.from({ length: 40 }, (_, i) => ({
          id: `b1-${i}`,
          kind: i % 2 === 0 ? "user" : "assistant",
          text: `Turn ${i}`,
          at: new Date(Date.parse("2026-12-13T08:00:00Z") + i * 60_000).toISOString(),
        }));
        let extraPushed = false;
        const f1 = fixture({
          capabilities: { chat_tail: true, chat_push: true },
          handler: async (req) => {
            if (req.action === "chat_subscribe" || req.action === "chat_unsubscribe") return { ok: true };
            if (req.action !== "chat_poll") return {};
            if (req.end_offset !== undefined) {
              const s = Math.max(0, req.end_offset - 15);
              return { generation: "gb1", agent: "agy", bound: true, page_start: s, next_offset: req.end_offset, items: allItems.slice(s, req.end_offset) };
            }
            if (req.latest) {
              return { generation: "gb1", agent: "agy", bound: true, page_start: 30, next_offset: 40, items: allItems.slice(30, 40) };
            }
            if (req.offset === 40 && !extraPushed) {
              extraPushed = true;
              return {
                generation: "gb1",
                agent: "agy",
                bound: true,
                page_start: 40,
                next_offset: 41,
                items: [{ id: "b1-40", kind: "assistant", text: "Live arrived while reading", at: "2026-12-13T09:00:00Z" }],
              };
            }
            return { generation: "gb1", agent: "agy", bound: true, page_start: req.offset, next_offset: req.offset, items: [] };
          },
        });
        await flush();
        const feed1 = f1.find("chat-feed");
        assert.equal(f1.entry.items.length, 10);
        scroll(feed1, 600);
        scroll(feed1, 100);
        await flush();
        assert.equal(f1.entry.items.length, 25, "Cause 1: earlier page prepended to 25 items");
        assert(f1.entry.live, "Cause 1: historical reading holds live snapshot while scrolled up");
        const heightBeforeBottom = feed1.scrollHeight;
        // Scroll back to bottom (gap === 0): must NOT collapse 25 items back down to 10!
        scroll(feed1, feed1.scrollHeight - feed1.clientHeight);
        await flush();
        assert.equal(f1.entry.live, null, "Cause 1: reaching bottom clears entry.live and resumes live mode");
        assert.equal(f1.entry.items[0].id, "b1-15", "Cause 1: reaching bottom keeps all earlier loaded items");
        assert.equal(f1.entry.items.at(-1).id, "b1-40", "Cause 1: live poll seamlessly appends newly arrived item onto preserved history");
        assert.equal(f1.entry.items.length, 26);
        assert(feed1.scrollHeight >= heightBeforeBottom, "Cause 1: scrollHeight does not collapse at bottom");
        // Push delta also appends seamlessly onto preserved history
        f1.M.chat.onPush({
          push: "chat_delta",
          session: 7,
          data: {
            generation: "gb1",
            agent: "agy",
            bound: true,
            page_start: 41,
            next_offset: 42,
            items: [{ id: "b1-41", kind: "assistant", text: "Pushed delta", at: "2026-12-13T09:01:00Z" }],
          },
        });
        await flush();
        assert.equal(f1.entry.items.length, 27, "Cause 1: chat_delta push continues appending after bottom resume");
        assert.equal(f1.entry.items[0].id, "b1-15");
        // Scrolling up again to load oldest page, then clicking floating jumpBtn also preserves contiguous history
        scroll(feed1, 200);
        scroll(feed1, 50);
        await flush();
        assert.equal(f1.entry.items[0].id, "b1-0", "Cause 1: oldest page loaded");
        assert(f1.entry.live);
        f1.find("chat-jump-bottom").action();
        await flush();
        assert.equal(f1.entry.live, null, "Cause 1: jumpBtn resumes live mode");
        assert.equal(f1.entry.items[0].id, "b1-0", "Cause 1: jumpBtn preserves contiguous earlier history");
        assert.equal(f1.entry.items.at(-1).id, "b1-41");
        f1.dispose();
      }

      // Cause 2: botNotes gating for unloaded past turns, unified DOM reconcile (zero thrashing), stable readerAnchor, single scrollTop write in loadEarlier
      {
        const t = (iso) => iso;
        const page0 = [
          { id: "u0", kind: "user", text: "Oldest task", at: t("2026-12-13T08:00:00Z") },
          { id: "a0", kind: "assistant", text: "Oldest reply", at: t("2026-12-13T08:01:00Z") },
        ];
        const page1 = [
          { id: "u1", kind: "user", text: "Mid task", at: t("2026-12-13T09:30:00Z") },
          { id: "a1", kind: "assistant", text: "Mid reply line 1\nMid reply line 2", at: t("2026-12-13T09:32:00Z") },
          { id: "u2", kind: "user", text: "Latest task", at: t("2026-12-13T10:49:55Z") },
        ];
        const page2 = [
          { id: "tc2", kind: "tool_call", call_id: "c2", tool_name: "read_file", file_path: "/work/a.rs", at: t("2026-12-13T10:50:00Z") },
          { id: "tr2", kind: "tool_result", call_id: "c2", text: "ok", at: t("2026-12-13T10:50:02Z") },
        ];
        const notes = [
          { id: "item:old:1", kind: "item", at_ms: Date.parse("2026-12-13T08:00:30Z"), action: "made", title: "Old item", detail: "" },
          { id: "item:mid:1", kind: "item", at_ms: Date.parse("2026-12-13T09:31:00Z"), action: "status", status: "done", title: "Mid item", detail: "" },
          { id: "mem:mid:1", kind: "memory", at_ms: Date.parse("2026-12-13T09:32:01Z"), added: ["Mid fact"], removed: [] },
        ];
        const deferredP1 = deferred();
        const deferredP0 = deferred();
        const f2 = fixture({
          capabilities: { chat_tail: true },
          botSession: true,
          handler: async (req) => {
            if (req.action !== "chat_poll") return {};
            if (req.end_offset === 200) return deferredP1.promise;
            if (req.end_offset === 100) return deferredP0.promise;
            if (req.latest) {
              return { generation: "gb2", agent: "agy", bound: true, page_start: 200, next_offset: 300, items: page2, bot_notes: notes };
            }
            return { generation: "gb2", agent: "agy", bound: true, page_start: req.offset, next_offset: req.offset, items: [], bot_notes: notes };
          },
        });
        const feed2 = f2.find("chat-feed");
        // Room for the time divider and one row, so the short feed still asks for the page above.
        feed2.clientHeight = 200;
        await flush();
        // Initial tail has only collapsed tool_run (10:50Z) and page_start=200 > 0: past notes (08:00, 09:31) must NOT dangle below tool_run!
        const initialNoteCards = feed2.children.filter((c) => String(c.className || "").includes("chat-bot-note"));
        assert.equal(initialNoteCards.length, 0, "Cause 2a: unloaded past botNotes must not attach below latest tool_run");
        assert.deepEqual(feed2.children.map((c) => c.className), ["chat-divider chat-divider-time", "chat-tool-run"]);
        // Resolve page 1 (auto-fill loads page 1): mid notes appear strictly BEFORE a1 and ABOVE tool_run; old 08:00 note stays gated until page 0 loads!
        deferredP1.resolve({ generation: "gb2", agent: "agy", bound: true, page_start: 100, next_offset: 200, items: page1, bot_notes: notes });
        await flush();
        const kidsAfterP1 = feed2.children;
        assert.equal(kidsAfterP1.some((c) => c.dataset?.botNoteId === "item:old:1"), false, "Cause 2a: still-unloaded 08:00 note stays deferred");
        const midItemIdx = kidsAfterP1.findIndex((c) => c.dataset?.botNoteId === "item:mid:1");
        const midMemIdx = kidsAfterP1.findIndex((c) => c.dataset?.botNoteId === "mem:mid:1");
        const a1Idx = kidsAfterP1.findIndex((c) => c._item?.id === "a1");
        const runIdx = kidsAfterP1.findIndex((c) => c.className === "chat-tool-run");
        assert(midItemIdx >= 0 && midMemIdx >= 0 && midItemIdx < a1Idx && midMemIdx < a1Idx && a1Idx < runIdx, "Cause 2a: mid turn notes sit strictly before a1 and above latest tool_run");

        // Cause 2b: repeated full re-renders do ZERO DOM moves when order is already reconciled (including multi-note turns)
        let insertCalls = 0;
        const origInsertBefore = feed2.insertBefore.bind(feed2);
        feed2.insertBefore = (node, next) => {
          insertCalls++;
          return origInsertBefore(node, next);
        };
        // Trigger a poll that changes agent/meta to force a full renderItems() with identical DOM order
        await f2.poll({ generation: "gb2", agent: "agy", bound: true, page_start: 300, next_offset: 300, items: [], bot_notes: notes });
        assert.equal(insertCalls, 0, "Cause 2b: unchanged poll performs zero DOM moves");

        // Cause 2c: readerAnchor skips botNote and picks stable message card, and loadEarlier writes feed.scrollTop at most ONCE
        feed2.insertBefore = origInsertBefore;
        // Position scrollTop right over midItem (botNote at index 1, offsetTop=100) so visible nodes start with botNote followed by a1
        const noteTop = kidsAfterP1[midItemIdx].offsetTop;
        let scrollWrites = 0;
        let rawTop = feed2.scrollTop;
        Object.defineProperty(feed2, "scrollTop", {
          configurable: true,
          get: () => rawTop,
          set: (v) => {
            scrollWrites++;
            rawTop = v;
          },
        });
        // Upward scroll to noteTop triggers automatic loadEarlier for page0 (held on deferredP0)
        rawTop = noteTop;
        feed2.dispatchEvent(new Event("scroll"));
        // Before RPC resolves: ZERO programmatic scrollTop writes!
        assert.equal(scrollWrites, 0, "Cause 2c: loadEarlier does not write feed.scrollTop before RPC settles");
        const a1Node = kidsAfterP1[a1Idx];
        const a1RelBefore = a1Node.offsetTop - feed2.scrollTop;
        deferredP0.resolve({ generation: "gb2", agent: "agy", bound: true, page_start: 0, next_offset: 100, items: page0, bot_notes: notes });
        await flush();
        assert.equal(scrollWrites, 1, `Cause 2c: loadEarlier writes feed.scrollTop exactly once (got ${scrollWrites})`);
        assert.equal(a1Node.offsetTop - feed2.scrollTop, a1RelBefore, "Cause 2c: stable message card stays pixel-anchored when botNote was at top of viewport");
        const oldNoteIdx = feed2.children.findIndex((c) => c.dataset?.botNoteId === "item:old:1");
        const a0Idx = feed2.children.findIndex((c) => c._item?.id === "a0");
        assert(oldNoteIdx >= 0 && oldNoteIdx < a0Idx, "Cause 2a: oldest note appears strictly before a0 once page 0 loads");
        f2.dispose();
      }

      // Cause 3: fillHistory does not stop early when padding-bottom makes scrollHeight barely exceed clientHeight
      {
        let fillScrollHeight = 623;
        const f3 = fixture({
          capabilities: { chat_tail: true },
          getComputedStyle: () => ({ paddingBottom: "64px" }),
          handler: async (req) => {
            if (req.action !== "chat_poll") return {};
            if (req.end_offset === 100) {
              fillScrollHeight = 2400;
              return {
                generation: "gb3",
                agent: "agy",
                bound: true,
                page_start: 0,
                next_offset: 100,
                items: Array.from({ length: 12 }, (_, i) => ({
                  id: `prev-${i}`,
                  kind: i % 2 === 0 ? "user" : "assistant",
                  text: `Earlier conversation ${i}`,
                  at: new Date(Date.parse("2026-12-13T09:00:00Z") + i * 30_000).toISOString(),
                })),
              };
            }
            if (req.latest) {
              return {
                generation: "gb3",
                agent: "agy",
                bound: true,
                page_start: 100,
                next_offset: 110,
                items: [{ id: "t-tail", kind: "tool_call", tool_name: "read_file", file_path: "/a", at: "2026-12-13T10:50:00Z" }],
              };
            }
            return { generation: "gb3", agent: "agy", bound: true, page_start: req.offset, next_offset: req.offset, items: [] };
          },
        });
        const feed3 = f3.find("chat-feed");
        feed3.clientHeight = 577;
        Object.defineProperty(feed3, "scrollHeight", { configurable: true, get: () => fillScrollHeight });
        await flush();
        assert.equal(f3.entry.items[0].id, "prev-0", "Cause 3: fillHistory backfills when scrollHeight(623) - paddingBottom(64) lacks scroll room");
        assert.equal(f3.entry.live ?? null, null, "Cause 3: initial fillHistory keeps live polling active");
        assert.equal(f3.find("chat-jump-bottom").hidden, true, "Cause 3: initial fillHistory stays in following mode at bottom");
        f3.dispose();
      }

      // Cause 4: static CSS bottom padding (no dynamic :has jumpBtn/processToggle padding reflow) and no snapback within 60px band
      {
        const css = fs.readFileSync(path.join(__dirname, "../src/mobile/assets/app.css"), "utf8");
        assert(!css.includes(":has(>.chat-jump-bottom:not([hidden]))>.chat-feed"), "Cause 4: jumpBtn visibility must not dynamically change .chat-feed padding-bottom");
        assert(!css.includes(":has(>.chat-process-toggle:not([hidden]))>.chat-feed"), "Cause 4: processToggle visibility must not dynamically change .chat-feed padding-bottom");
        assert(!css.includes(".chat-card.chat-user{padding-right:52px}"), "Cause 4: floating buttons must not dynamically change .chat-user padding-right");
        assert(css.includes(".chat-view>.chat-feed{padding-bottom:64px}"), "Cause 4: .chat-feed uses static 64px bottom clearance");

        let roCb = null;
        const f4 = fixture({
          capabilities: { chat_tail: true },
          ResizeObserver: class {
            constructor(fn) { roCb = fn; }
            observe() {}
            unobserve() {}
            disconnect() {}
          },
          handler: async (req) =>
            req.action === "chat_poll"
              ? {
                  generation: "gb4",
                  agent: "agy",
                  bound: true,
                  page_start: 0,
                  next_offset: 20,
                  items: Array.from({ length: 20 }, (_, i) => ({ id: `s-${i}`, kind: i % 2 === 0 ? "user" : "assistant", text: `Line ${i}` })),
                }
              : {},
        });
        await flush();
        const feed4 = f4.find("chat-feed");
        const maxTop = feed4.scrollHeight - feed4.clientHeight;
        scroll(feed4, maxTop);
        // Drag up 30px from bottom (within the old 60px snapback trap)
        scroll(feed4, maxTop - 30);
        assert.equal(f4.find("chat-jump-bottom").hidden, false, "Cause 4: 30px upward scroll disengages following");
        // Finger stop / micro-jitter scroll events (top === prevTop, top === prevTop + 0.5) must NOT snap back to following=true
        scroll(feed4, maxTop - 30);
        scroll(feed4, maxTop - 29.5);
        assert.equal(f4.find("chat-jump-bottom").hidden, false, "Cause 4: stopping or micro-jitter at gap=30 must not snap back to following");
        roCb?.([]);
        assert.equal(feed4.scrollTop, maxTop - 29.5, "Cause 4: ResizeObserver must not snap scrollTop back to bottom");
        // Explicit downward scroll into gap <= 24 restores following
        scroll(feed4, maxTop - 18);
        assert.equal(f4.find("chat-jump-bottom").hidden, true, "Cause 4: deliberate downward scroll to gap<=24 restores following");
        f4.dispose();
      }

      console.log("PASS bot chat scroll regressions (causes 1..4)");
    }
    // Inline action cards (decision / completion confirm), Active Jobs Strip, and next-action chips.
    {
      const updatedItems = [];
      let currentItems = [
        {
          uid: "item-dec-1",
          number: 15,
          title: "Deploy release",
          status: "needs_you",
          last_activity_at_ms: 2000,
          events: [
            {
              id: 50,
              kind: "commented",
              actor: { type: "bot", bot_id: "krill" },
              text: "CI passed",
              decisions: [
                {
                  question: "Ship v0.5.9 now?",
                  options: ["Ship now", "Hold"],
                  recommended: 0,
                  multi: false,
                },
              ],
            },
          ],
        },
        {
          uid: "item-work-2",
          number: 16,
          title: "Cache audit",
          status: "working",
          last_activity_at_ms: 1500,
          events: [],
        },
      ];
      const f = fixture({
        botSession: true,
        botId: "krill",
        lang: "ko",
        getBotItems: () => currentItems,
        onBotItemUpdated: (u) => updatedItems.push(u),
        orchestration: {
          runs: [{ id: "run-1", title: "Parallel", status: "active", coordinator_session_id: 7 }],
          tasks: [],
          dispatches: [
            {
              id: "d-1",
              run_id: "run-1",
              worker_name: "fix-auth",
              agent: "claude",
              status: "active",
              started_at_ms: 1000,
            },
          ],
          gates: [],
          questions: [],
        },
        botsUi: {
          waitingQuestion: (item) => {
            const ev = (item.events || []).find((e) => Array.isArray(e.decisions) && e.decisions.length);
            return ev ? { event: ev, decisions: ev.decisions, answered: [] } : null;
          },
          buildDecisionNodes: (c, tr, o) => {
            const ev = (o.item?.events || []).find((e) => Array.isArray(e.decisions) && e.decisions.length);
            if (!ev) return [];
            const box = c.el("div", undefined, "bot-decision-box");
            const b = c.button("Ship now", () => o.onSubmitAnswer({ option_index: 0, answer_text: "Ship now", decision_id: "50:0" }), "primary small bot-opt-btn");
            box.append(b);
            return [box];
          },
        },
        handler: async (req) => {
          if (req.action === "chat_poll") {
            return {
              generation: "g-inline-1",
              agent: "claude",
              bound: true,
              page_start: 0,
              next_offset: 2,
              session_state: "Done",
              items: [
                { id: "0:0", kind: "user", text: "Deploy check" },
                {
                  id: "0:1",
                  kind: "assistant",
                  text: "All green.\n<!-- suggestion: Run live verify -->\n<!-- suggestion: Start v0.5.9 -->",
                },
              ],
            };
          }
          if (req.action === "bots.item.answer") {
            return {
              item: {
                ...currentItems[0],
                status: "working",
              },
            };
          }
          if (req.action === "bots.item.update") {
            const target = currentItems.find((i) => i.uid === req.item_id) || currentItems[0];
            return {
              item: {
                ...target,
                status: req.status || target.status,
                snoozed_until_ms: req.snoozed_until_ms?.set || null,
              },
            };
          }
          return { ok: true };
        },
      });
      await flush();

      // Orca parity: suggestion HTML comments are stripped from bubbles, and no removed chips / jobs drawer / action cards / parallel turns render.
      const assistantCard = f.root.descendants().find((n) => n.className === "chat-card chat-assistant");
      assert(assistantCard && !assistantCard.textContent.includes("suggestion:"), "suggestion HTML comments must be stripped from bubble");
      assert.equal(f.root.descendants().filter((n) => String(n.className).includes("chat-next-chip")).length, 0, "clickable follow-up chips must not render");
      assert(!f.root.descendants().find((n) => String(n.className).includes("chat-jobs-strip")), "right-edge jobs drawer must not render");
      assert(!f.root.descendants().find((n) => String(n.className).includes("chat-action-card")), "inline action cards must not render");
      assert(!f.root.descendants().find((n) => String(n.className).includes("chat-parallel-turns")), "pinned-bottom parallel turns must not render");
      assert(!f.calls.some((c) => c.action === "bots.chat.parallel_turns"), "must not poll removed parallel turns");
      f.dispose();
      console.log("PASS mobile Orca parity: suggestion comments stripped, no follow-up chips / jobs drawer / action cards / parallel turns");
    }

    // Bug 6 + Bug 7 regressions:
    // (a) Send while modelPending queues into queuedPrompts (never dropped, never concurrent) and auto-flushes after set_model resolves + triggers flushOutbox.
    {
      const setModelGate = deferred();
      const events = [];
      let flushOutboxCalls = 0;
      const toasts = [];
      const fQ = fixture({
        capabilities: { chat_composer: true, composer_models: true, model_set: true },
        session: { id: 7, agent: "agy", state: "Done", cwd: "/work" },
        handler: async (req) => {
          if (req.action === "chat_poll") return { bound: true, agent: "agy", generation: "g1", items: [], next_offset: 0 };
          if (req.action === "chat_composer") return { agent: "agy", supported: true, model: "gemini-4-argon", effort: "high", effort_supported: true };
          if (req.action === "composer_models") {
            return {
              supported: true,
              current: "gemini-4-argon",
              items: [
                { id: "gemini-4-argon", label: "Gemini 4 Argon", efforts: ["low", "high"] },
                { id: "gemini-4-neon", label: "Gemini 4 Neon", efforts: ["high"] },
              ],
            };
          }
          if (req.action === "set_model") {
            events.push("set_model:start");
            const res = await setModelGate.promise;
            events.push("set_model:end");
            return res;
          }
          if (req.action === "prompt") {
            events.push(`prompt:${req.text}`);
            return { sent: true };
          }
          return { ok: true };
        },
      });
      fQ.ctx.toast = (msg) => toasts.push(msg);
      fQ.ctx.flushOutbox = () => { flushOutboxCalls++; };
      await flush();

      // Open model picker and trigger set_model (in flight).
      fQ.find("composer-pill").action();
      await flush();
      const neonOpt = fQ
        .find("chat-composer-options")
        .descendants()
        .find((n) => n.attrs?.role === "option" && n.textContent.includes("Gemini 4 Neon"));
      assert(neonOpt, "model option rendered");
      neonOpt.action();
      await flush();
      assert(fQ.entry.modelPending, "modelPending active while set_model in flight");

      // Dismiss picker locally (e.g. remount or user closes after picking) and send a prompt while modelPending.
      fQ.remount();
      await flush();
      fQ.ctx.toast = (msg) => toasts.push(msg);
      fQ.ctx.flushOutbox = () => { flushOutboxCalls++; };
      fQ.input("대표님한테 슬랙 디엠으로 보고해줘");
      assert.equal(fQ.find("primary composer-send").disabled, false, "Send stays tappable during modelPending");
      fQ.submit();
      await flush();

      assert.equal(fQ.find("chat-input").value, "", "input cleared immediately upon queueing");
      assert.equal(fQ.entry.queuedPrompts.length, 1, "prompt queued while modelPending");
      assert.equal(fQ.entry.queuedPrompts[0].text, "대표님한테 슬랙 디엠으로 보고해줘");
      assert.equal(fQ.find("chat-queued-strip").hidden, false, "queued strip shown immediately");
      assert(
        toasts.some((m) => m === "Queued — will send once model change finishes."),
        `expected queued toast, got ${JSON.stringify(toasts)}`,
      );
      assert.deepEqual(events, ["set_model:start"], "prompt MUST NOT run concurrently with set_model");

      // Bare `/model` during modelPending must NOT be queued as a prompt.
      fQ.input("/model");
      fQ.submit();
      await flush();
      assert.equal(fQ.entry.queuedPrompts.length, 1, "bare /model is not queued as a prompt");

      // Verify Korean translation exists in i18n.js.
      const i18nSrc = fs.readFileSync(path.join(__dirname, "../src/mobile/assets/i18n.js"), "utf8");
      assert(
        i18nSrc.includes('"Queued — will send once model change finishes.": "모델 변경이 끝나면 자동으로 전송됩니다."'),
        "Korean i18n translation present for modelPending queued toast",
      );

      // Resolve set_model -> queued prompt auto-flushes strictly AFTER set_model ends and triggers flushOutbox.
      setModelGate.resolve({ applied: true, model: "gemini-4-neon", label: "Gemini 4 Neon", effort: "high" });
      await flush();
      await flush();
      assert.equal(fQ.entry.modelPending, null);
      assert.equal(fQ.entry.queuedPrompts.length, 0, "queued prompt drained automatically");
      assert.deepEqual(
        events,
        ["set_model:start", "set_model:end", "prompt:대표님한테 슬랙 디엠으로 보고해줘"],
        "prompt fires strictly after set_model finishes",
      );
      assert(flushOutboxCalls >= 1, "applyModel finally triggers ctx.flushOutbox");
      fQ.dispose();
    }

    // (b) selectChoice spacing edge cases: no double spaces before leading whitespace, leading space after non-whitespace.
    {
      const fSp = fixture({
        capabilities: { command_catalog: true, mention_files: true },
        session: { id: 7, agent: "agy", state: "Done", cwd: "/work" },
        handler: async (req) => {
          if (req.action === "command_catalog") {
            return { items: [{ name: "help", text: "/help", kind: "Command" }] };
          }
          if (req.action === "mention_files") {
            return { items: [{ path: "src/app.js" }], truncated: false };
          }
          return { bound: true, agent: "agy", items: [], next_offset: 0 };
        },
      });
      await flush();

      // Case 1: inserting before existing leading whitespace must NOT produce double space.
      const ta = fSp.find("chat-input");
      ta.value = "/he world";
      ta.selectionStart = ta.selectionEnd = 3;
      ta.dispatchEvent(new Event("input"));
      await flush();
      const helpOpt = fSp
        .find("chat-composer-options")
        .descendants()
        .find((n) => n.attrs?.role === "option" && n.textContent.includes("/help"));
      assert(helpOpt, "command option present");
      helpOpt.action();
      await flush();
      assert.equal(ta.value, "/help world", "no double space when followed by whitespace");

      const drainSuggestTimers = () => {
        for (const [id, fn] of [...fSp.timers]) {
          if (id === 1) continue;
          fSp.timers.delete(id);
          fn();
        }
      };

      // Case 2: file mention before existing leading whitespace must NOT produce double space.
      ta.value = "check @src next";
      ta.selectionStart = ta.selectionEnd = 10;
      ta.dispatchEvent(new Event("input"));
      drainSuggestTimers();
      await flush();
      const fileOpt = fSp
        .find("chat-composer-options")
        .descendants()
        .find((n) => n.attrs?.role === "option" && n.textContent.includes("src/app.js"));
      assert(fileOpt, "file mention option present");
      fileOpt.action();
      await flush();
      assert.equal(
        ta.value,
        'check "src/app.js" next',
        "inserts file mention without creating double trailing space before whitespace",
      );

      // Case 3: file mention at end of input adds trailing space.
      ta.value = "read @src";
      ta.selectionStart = ta.selectionEnd = 9;
      ta.dispatchEvent(new Event("input"));
      drainSuggestTimers();
      await flush();
      const fileOpt2 = fSp
        .find("chat-composer-options")
        .descendants()
        .find((n) => n.attrs?.role === "option" && n.textContent.includes("src/app.js"));
      assert(fileOpt2, "second file mention option present");
      fileOpt2.action();
      await flush();
      assert.equal(ta.value, 'read "src/app.js" ', "ensures trailing space at EOL");

      // Case 4: file mention right before non-whitespace adds separating trailing space.
      ta.value = "read @srcnext";
      ta.selectionStart = ta.selectionEnd = 9;
      ta.dispatchEvent(new Event("input"));
      drainSuggestTimers();
      await flush();
      const fileOpt3 = fSp
        .find("chat-composer-options")
        .descendants()
        .find((n) => n.attrs?.role === "option" && n.textContent.includes("src/app.js"));
      assert(fileOpt3, "third file mention option present");
      fileOpt3.action();
      await flush();
      assert.equal(
        ta.value,
        'read "src/app.js" next',
        "adds separating space before non-whitespace tail",
      );

      // Also verify chat.js preserves the non-whitespace leading-space guard in selectChoice.
      const chatSrc = fs.readFileSync(path.join(__dirname, "../src/mobile/assets/screens/chat.js"), "utf8");
      assert(
        chatSrc.includes('lead = token.start > 0 && !/\\s$/.test(before) ? " " : ""'),
        "selectChoice guards leading space when token.start > 0 after non-whitespace",
      );
      fSp.dispose();
    }

    // (c) M.outbox drain respects entry.modelPending (defers while modelPending, drains once cleared, does not block other sessions).
    {
      const storageSrc = fs.readFileSync(path.join(__dirname, "../src/mobile/assets/storage.js"), "utf8");
      const appSrc = fs.readFileSync(path.join(__dirname, "../src/mobile/assets/app.js"), "utf8");
      assert(appSrc.includes("flushOutbox:typeof flushActiveOutbox==='function'?flushActiveOutbox:undefined"), "app.js exposes flushOutbox on ctx");
      assert(appSrc.includes("isOutboxSessionModelPending"), "app.js checks modelPending before outbox drain");

      // Exercise storage.js M.createOutbox().nextReady(scopeKey, skip) + flushOutboxEntry contract directly.
      const storeMap = new Map();
      const sandbox = {
        KrillMobile: {},
        localStorage: {
          getItem: (k) => (storeMap.has(k) ? storeMap.get(k) : null),
          setItem: (k, v) => storeMap.set(k, String(v)),
          removeItem: (k) => storeMap.delete(k),
        },
        JSON,
        Date,
        Map,
        Set,
        Array,
        Object,
        Number,
        String,
        Boolean,
        Error,
        TextEncoder,
      };
      sandbox.globalThis = sandbox;
      vm.runInNewContext(storageSrc, sandbox, { filename: "storage.js" });
      const outbox = sandbox.KrillMobile.createOutbox();
      const scopeKey = JSON.stringify(["host-1", "dev-1"]);
      const chatCache = new Map([
        [7, { modelPending: { scope: "s7" } }],
        [8, { modelPending: null }],
      ]);
      outbox.enqueue({
        scopeKey,
        hostId: "host-1",
        deviceId: "dev-1",
        kind: "chat_prompt",
        targetKey: "session:7",
        sessionId: 7,
        text: "held for session 7",
      });
      outbox.enqueue({
        scopeKey,
        hostId: "host-1",
        deviceId: "dev-1",
        kind: "chat_prompt",
        targetKey: "session:8",
        sessionId: 8,
        text: "ready for session 8",
      });

      const sent = [];
      const flushWithModelGuard = async () => {
        while (true) {
          const item = outbox.nextReady(
            scopeKey,
            (e) => e.kind === "chat_prompt" && Boolean(chatCache.get(Number(e.sessionId))?.modelPending),
          );
          if (!item) break;
          outbox.update(item.id, { status: "sending", error: null });
          sent.push({ sessionId: item.sessionId, text: item.text });
          outbox.remove(item.id);
        }
      };

      await flushWithModelGuard();
      assert.deepEqual(
        sent,
        [{ sessionId: 8, text: "ready for session 8" }],
        "session 7 outbox item deferred while modelPending; session 8 still drains",
      );
      assert.equal(outbox.list(scopeKey, "session:7").length, 1, "session 7 item stays queued");

      // Clear modelPending on session 7 and trigger flushOutbox -> drains immediately.
      chatCache.get(7).modelPending = null;
      await flushWithModelGuard();
      assert.deepEqual(sent, [
        { sessionId: 8, text: "ready for session 8" },
        { sessionId: 7, text: "held for session 7" },
      ]);
      assert.equal(outbox.list(scopeKey, "session:7").length, 0, "session 7 outbox drained once modelPending cleared");

      // Claude Opus 5.6 regression: live session on claude-opus-5-5 preserves "Opus 5.6" label and allows switching to Opus 5.6.
      let opus56Current = "claude-opus-5-5";
      const opus56View = fixture({
        capabilities: { chat_composer: true, composer_models: true, model_set: true },
        handler: async (req) => {
          if (req.action === "chat_composer")
            return {
              agent: "claude",
              model: "claude-opus-5-5",
              model_label: "Opus 5.5",
              effort: "xhigh",
              effort_supported: true,
              efforts: ["low", "medium", "high", "xhigh", "max"],
              models: [],
            };
          if (req.action === "composer_models")
            return {
              supported: true,
              current: opus56Current,
              items: [
                { id: "default", label: "Default (recommended)" },
                { id: "opus", label: "Opus 5.6", efforts: ["low", "medium", "high", "xhigh", "max"], default_effort: "medium" },
                { id: "sonnet", label: "Sonnet 5.6", efforts: ["low", "medium", "high", "xhigh", "max"], default_effort: "medium" },
                { id: "claude-opus-5-5", label: "Opus 5.5", efforts: ["low", "medium", "high", "max"] },
              ],
            };
          if (req.action === "set_model") {
            opus56Current = req.model;
            return { applied: true, supported: true, model: req.model, label: "Opus 5.6" };
          }
          return { generation: "g-opus56", agent: "claude", bound: true, items: [], next_offset: 0 };
        },
      });
      await flush();
      opus56View.find("composer-pill").action();
      await flush();
      const opus56Options = opus56View
        .find("chat-composer-suggestions")
        .descendants()
        .filter((n) => n.attrs?.role === "option");
      const opus56Chip = opus56Options.find((n) => n.descendants().some((c) => c.textContent === "Opus 5.6"));
      const opus55Chip = opus56Options.find((n) => n.descendants().some((c) => c.textContent === "Opus 5.5"));
      assert(opus56Chip, "Opus 5.6 option preserved and not overwritten by live claude-opus-5-5");
      assert(opus55Chip, "Running Opus 5.5 option listed alongside Opus 5.6");
      assert.notEqual(opus56Chip.attrs["aria-current"], "true", "Opus 5.6 starts unchecked while Opus 5.5 is active");
      assert.equal(opus55Chip.attrs["aria-current"], "true", "Running Opus 5.5 is marked current");
      opus56Chip.click();
      await flush();
      assert.equal(
        opus56View.calls.findLast((c) => c.action === "set_model")?.model,
        "opus",
        "tapping Opus 5.6 sends set_model with opus",
      );
      // Even when current==="opus" while lagging status.model is still "claude-opus-5-5", versioned "Opus 5.6" label is preserved.
      opus56View.find("composer-pill").action();
      await flush();
      opus56View.find("composer-pill").action();
      await flush();
      const reopenedOpus56 = opus56View
        .find("chat-composer-suggestions")
        .descendants()
        .filter((n) => n.attrs?.role === "option")
        .find((n) => n.descendants().some((c) => c.textContent === "Opus 5.6"));
      assert(reopenedOpus56, "versioned Opus 5.6 label is never overwritten by lagging status.model claude-opus-5-5");
      opus56View.dispose();

      // Restart-required model switch on bot chat renders one-click Restart session button.
      let restartPayload = null;
      const restartView = fixture({
        capabilities: { hybrid_chat: true, chat_composer: true, composer_models: true, model_set: true, bots_session_restart: true },
        botSession: true,
        onRestartBotSession: (info) => {
          restartPayload = info;
        },
        handler: async (req) => {
          if (req.action === "chat_composer")
            return { agent: "claude", model: "claude-opus-5-5", model_label: "Opus 5.5", effort: "high", effort_supported: true, efforts: ["low", "medium", "high", "xhigh", "max"], models: [] };
          if (req.action === "composer_models")
            return {
              supported: true,
              current: "claude-opus-5-5",
              items: [
                { id: "opus", label: "Opus 5.6", efforts: ["low", "medium", "high", "xhigh", "max"] },
                { id: "claude-opus-5-5", label: "Opus 5.5", efforts: ["low", "medium", "high", "max"] },
              ],
            };
          if (req.action === "set_model")
            return {
              applied: false,
              supported: true,
              restart_required: true,
              requested_model: req.model,
              reason: "This running Claude session is still on Opus 5.5. Restart the session to switch to Opus 5.6.",
            };
          return { generation: "g-restart", agent: "claude", bound: true, items: [], next_offset: 0 };
        },
      });
      await flush();
      restartView.find("composer-pill").action();
      await flush();
      const restartOpt = restartView
        .find("chat-composer-suggestions")
        .descendants()
        .find((n) => n.attrs?.role === "option" && n.descendants().some((c) => c.textContent === "Opus 5.6"));
      assert(restartOpt, "Opus 5.6 option present for restart-required test");
      restartOpt.click();
      await flush();
      const restartBtn = restartView
        .find("chat-composer-suggestions")
        .descendants()
        .find((n) => n.dataset?.restartBotSession === "true");
      assert(restartBtn, "restart-required bot model error renders one-click Restart session button");
      restartBtn.click();
      await flush();
      assert.deepEqual({ ...restartPayload }, { requestedModel: "opus" }, "Restart session button forwards requested_model");
      restartView.dispose();

      console.log("PASS Bug 6+7 regressions: modelPending Send queueing/auto-flush, selectChoice spacing, and outbox modelPending deferral");
    }

    // v0.5.20 Structured Bot PWA regressions: dividers, at-rest ready UX, zero-restart model + staged badge,
    // in-place switch_agent, /clear, streaming preview, structured pending_prompt, interrupt, takeover, N-1 fallback.
    {
      // 1. Hairline dividers (context_clear & harness_switch) + turn boundary isolation (not folded into work runs)
      {
        const divView = fixture({
          botSession: true,
          botId: "b-div",
          capabilities: { bots_structured: true, chat_composer: true },
          handler: async (req) => {
            if (req.action === "bots.chat.state")
              return { bot_id: "b-div", session_id: 7, engine_mode: "structured", lifecycle: "live", active_agent_id: "codex", working: false, streaming_text: "", streaming_reasoning: "" };
            if (req.action === "chat_poll")
              return {
                generation: "g-div",
                agent: "codex",
                bound: true,
                page_start: 0,
                next_offset: 5,
                items: [
                  { id: "u1", kind: "user", text: "Check files" },
                  { id: "tc1", kind: "tool_call", tool_name: "Read", file_path: "a.rs" },
                  { id: "d1", kind: "assistant", tool_name: "krill:divider:context_clear", text: "Context cleared" },
                  { id: "d2", kind: "assistant", tool_name: "krill:divider:harness_switch", title: "Switched from Claude Code to Codex", text: "" },
                  { id: "a1", kind: "assistant", text: "Ready with Codex" },
                ],
              };
            return {};
          },
        });
        await flush();
        const feed = divView.find("chat-feed");
        const dividers = feed.descendants().filter((n) => String(n.className || "").includes("chat-divider") && !String(n.className || "").includes("chat-divider-label"));
        assert.equal(dividers.length, 2, "renders both context_clear and harness_switch as hairline dividers");
        assert.equal(dividers[0].attrs.role, "separator");
        assert.equal(dividers[0].dataset.divider, "context_clear");
        assert.equal(dividers[0].textContent, "Context cleared");
        assert(!String(dividers[0].className).includes("chat-assistant"), "divider is not an assistant bubble");
        assert(!dividers[0].descendants().some((n) => n.className === "chat-meta"), "divider has no messageMeta footer");
        assert.equal(dividers[1].dataset.divider, "harness_switch");
        assert.equal(dividers[1].textContent, "Switched from Claude Code to Codex");
        assert.equal(feed.descendants().filter((n) => n.className === "chat-card chat-assistant").length, 1, "only real assistant reply renders as assistant card");
        divView.dispose();
      }

      // 2. At-rest (pid === 0 / lifecycle === 'at_rest') ready UX: composer stays enabled, sends directly via prompt (not onSendExited)
      {
        let sendExitedCalled = 0;
        const atRestView = fixture({
          botSession: true,
          botId: "b-rest",
          session: { id: 7, state: "Done", pid: 0, exited: false, engine_mode: "structured", lifecycle: "at_rest" },
          capabilities: { bots_structured: true, chat_composer: true, composer_models: true },
          getBotSession: () => ({
            session_id: 7,
            bot_id: "b-rest",
            pid: 0,
            live: false,
            working: false,
            engine_mode: "structured",
            lifecycle: "at_rest",
            active_agent_id: "claude",
            staged_agent_id: null,
          }),
          onSendExited: async () => {
            sendExitedCalled++;
            return 99;
          },
          handler: async (req) => {
            if (req.action === "bots.chat.state")
              return { bot_id: "b-rest", session_id: 7, engine_mode: "structured", lifecycle: "at_rest", active_agent_id: "claude", model: "opus", effort: "high", working: false, streaming_text: "", streaming_reasoning: "" };
            if (req.action === "chat_poll")
              return { generation: "g-rest", agent: "claude", bound: true, page_start: 0, next_offset: 0, items: [] };
            if (req.action === "prompt") return { sent: true };
            return {};
          },
        });
        await flush();
        const input = atRestView.find("chat-input");
        const statusLine = atRestView.find("chat-status");
        assert.equal(input.disabled, false, "at-rest composer input is immediately enabled");
        assert.equal(statusLine.hidden, true, "at-rest ready bot chat hides offline/exited status banner");
        assert(!statusLine.textContent.includes("Session ended"), "at-rest bot chat does not say Session ended");
        input.value = "Wake lazily";
        input.dispatchEvent(new Event("input"));
        atRestView.find("chat-composer").dispatchEvent(new Event("submit", { cancelable: true }));
        await flush();
        assert.equal(sendExitedCalled, 0, "at-rest send does not trigger onSendExited");
        assert(atRestView.calls.some((c) => c.action === "prompt" && c.session === 7 && c.text === "Wake lazily"), "at-rest send invokes prompt directly");
        atRestView.dispose();
      }

      // 3. Zero-restart model/effort + staged switch badge + in-place bots.chat.switch_agent + /clear -> bots.chat.clear
      {
        let chatState = {
          bot_id: "b-str",
          session_id: 7,
          engine_mode: "structured",
          lifecycle: "live",
          active_agent_id: "claude",
          model: "sonnet",
          effort: "medium",
          working: false,
          staged_switch: null,
          pending_prompt: null,
          streaming_text: "",
          streaming_reasoning: "",
          runtime_fence: 1,
        };
        let pollItems = [{ id: "u1", kind: "user", text: "Keep this history" }, { id: "a1", kind: "assistant", text: "Existing answer" }];
        const switchedEvents = [];
        const strView = fixture({
          botSession: true,
          botId: "b-str",
          capabilities: { bots_structured: true, chat_composer: true, composer_models: true, model_set: true },
          getBotSession: () => ({
            session_id: 7,
            bot_id: "b-str",
            live: true,
            working: chatState.working,
            engine_mode: "structured",
            lifecycle: chatState.lifecycle,
            active_agent_id: chatState.active_agent_id,
            staged_agent_id: chatState.staged_switch?.agent_id || null,
          }),
          getBotAgents: () => [{ id: "claude", name: "Claude Code" }, { id: "codex", name: "Codex" }],
          onRestartBotSession: () => {
            throw new Error("structured bot must never prompt for restart");
          },
          onBotAgentSwitched: (ev) => switchedEvents.push(ev),
          handler: async (req) => {
            if (req.action === "bots.chat.state") return structuredClone(chatState);
            if (req.action === "chat_composer")
              return { agent: chatState.active_agent_id, engine_mode: "structured", model: chatState.model, model_label: chatState.model, effort: chatState.effort, effort_supported: true, efforts: ["low", "medium", "high"], models: [] };
            if (req.action === "composer_models")
              return { supported: true, current: chatState.model, items: [{ id: "sonnet", label: "Sonnet", efforts: ["low", "medium", "high"] }, { id: "opus", label: "Opus", efforts: ["low", "medium", "high"] }] };
            if (req.action === "set_model") {
              chatState.staged_switch = { agent_id: "claude", model: req.model, model_label: "Opus", effort: "high" };
              return { applied: true, staged: true, model: req.model, label: "Opus", effort: "high", staged_switch: chatState.staged_switch };
            }
            if (req.action === "bots.chat.switch_agent") {
              chatState.active_agent_id = req.target_agent_id;
              chatState.staged_switch = null;
              pollItems = [...pollItems, { id: "div-sw", kind: "assistant", tool_name: "krill:divider:harness_switch", text: "Switched from Claude Code to Codex" }];
              return { ok: true, active_agent_id: req.target_agent_id, engine_mode: "structured", lifecycle: "at_rest" };
            }
            if (req.action === "bots.chat.clear") {
              chatState.lifecycle = "at_rest";
              chatState.staged_switch = null;
              pollItems = [...pollItems, { id: "div-clr", kind: "assistant", tool_name: "krill:divider:context_clear", text: "Context cleared" }];
              return { ok: true };
            }
            if (req.action === "chat_poll")
              return { generation: "g-str", agent: chatState.active_agent_id, bound: true, page_start: 0, next_offset: pollItems.length, items: pollItems };
            return {};
          },
        });
        await flush();

        // Zero-restart live model pick via unified pill -> Chat options -> Model drill-down
        assert(!strView.find("composer-agent-pill"), "structured bot uses single unified pill without separate composer-agent-pill");
        strView.find("composer-pill").action();
        await flush();
        assert.equal(strView.find("chat-composer-suggestions").dataset.kind, "options", "unified pill opens Chat options home on structured bot");
        const modelRow = strView.find("chat-composer-suggestions").descendants().find((n) => n.dataset?.optionRow === "model");
        assert(modelRow, "Chat options lists Model drill-down row");
        modelRow.click();
        await flush();
        assert.equal(strView.find("chat-composer-suggestions").dataset.kind, "models", "tapping Model drills into model picker");
        const opusOpt = strView.find("chat-composer-suggestions").descendants().find((n) => n.attrs?.role === "option" && n.descendants().some((c) => c.textContent === "Opus"));
        assert(opusOpt, "Opus option listed");
        opusOpt.click();
        await flush();
        assert(!strView.find("chat-composer-suggestions").descendants().some((n) => n.dataset?.restartBotSession === "true"), "structured model switch never renders Restart session button");
        const stagedBadge = strView.find("chat-staged-badge");
        assert.equal(stagedBadge.hidden, false, "staged switch badge shown when staged_switch active");
        assert(stagedBadge.textContent.includes("Next turn:"), "staged badge shows Next turn copy");

        // In-place agent switch via Back -> Chat options -> Agent preserves history and calls bots.chat.switch_agent
        const backBtn = strView.find("chat-composer-suggestions").descendants().find((n) => n.dataset?.sheetBack === "true");
        assert(backBtn, "Model drill-down renders Back button to Chat options");
        backBtn.action();
        await flush();
        assert.equal(strView.find("chat-composer-suggestions").dataset.kind, "options", "Back returns in-place to Chat options home");
        const agentRow = strView.find("chat-composer-suggestions").descendants().find((n) => n.dataset?.optionRow === "agent");
        assert(agentRow, "Chat options lists Agent drill-down row");
        agentRow.click();
        await flush();
        assert.equal(strView.find("chat-composer-suggestions").dataset.kind, "agents", "agent picker sheet opens via drill-down");
        const codexOpt = strView.find("chat-composer-suggestions").descendants().find((n) => n.attrs?.role === "option" && n.descendants().some((c) => c.textContent === "Codex"));
        assert(codexOpt, "Codex option present in agent picker");
        codexOpt.click();
        await flush();
        assert(strView.calls.some((c) => c.action === "bots.chat.switch_agent" && c.bot_id === "b-str" && c.session_id === 7 && c.target_agent_id === "codex"), "agent picker invokes bots.chat.switch_agent");
        assert(strView.entry.items.some((it) => it.text === "Keep this history"), "in-place agent switch preserves chat history");
        assert(strView.entry.items.some((it) => it.tool_name === "krill:divider:harness_switch"), "harness_switch divider appended after switch");
        assert.equal(stagedBadge.hidden, true, "staged badge hides once switch committed");
        assert.equal(switchedEvents.length, 1);

        // Typed /clear calls bots.chat.clear and preserves history above context_clear divider
        const input = strView.find("chat-input");
        input.value = "/clear";
        input.dispatchEvent(new Event("input"));
        strView.find("chat-composer").dispatchEvent(new Event("submit", { cancelable: true }));
        await flush();
        assert(strView.calls.some((c) => c.action === "bots.chat.clear" && c.bot_id === "b-str" && c.session_id === 7), "typed /clear calls bots.chat.clear");
        assert(!strView.calls.some((c) => c.action === "prompt" && c.text === "/clear"), "typed /clear does not fall through to legacy prompt when structured clear succeeds");
        assert(strView.entry.items.some((it) => it.text === "Keep this history"), "/clear keeps old history visible above divider");
        assert(strView.entry.items.some((it) => it.tool_name === "krill:divider:context_clear"), "/clear renders context_clear divider");
        assert.equal(input.value, "", "/clear clears composer input");
        strView.dispose();
      }

      // 4. Live streaming preview + structured pending_prompt (Approve/Deny & options) + Interrupt + Takeover
      {
        let stateSnap = {
          bot_id: "b-live",
          session_id: 7,
          engine_mode: "structured",
          lifecycle: "live",
          active_agent_id: "claude",
          working: true,
          streaming_reasoning: "Checking plan",
          streaming_text: "Partial answer...",
          pending_prompt: {
            request_id: "perm-1",
            kind: "permission",
            title: "Bash",
            text: "Allow running git status?",
            tool_name: "Bash",
            options: [],
            multi_select: false,
          },
          staged_switch: null,
        };
        let takeoverCalls = 0;
        const liveView = fixture({
          botSession: true,
          botId: "b-live",
          capabilities: { bots_structured: true, chat_composer: true },
          handler: async (req) => {
            if (req.action === "bots.chat.state") return structuredClone(stateSnap);
            if (req.action === "bots.chat.respond_prompt") {
              stateSnap.pending_prompt = null;
              return { ok: true };
            }
            if (req.action === "bots.chat.interrupt") {
              stateSnap.working = false;
              stateSnap.streaming_text = "";
              stateSnap.streaming_reasoning = "";
              return { ok: true };
            }
            if (req.action === "bots.chat.takeover_terminal") {
              takeoverCalls++;
              if (!req.force) return { busy: true };
              stateSnap.lifecycle = "pty_takeover";
              stateSnap.engine_mode = "pty";
              return { ok: true, session_id: 7, pid: 777 };
            }
            if (req.action === "chat_poll")
              return { generation: "g-live", agent: "claude", bound: true, page_start: 0, next_offset: 1, items: [{ id: "u1", kind: "user", text: "Run check" }] };
            return {};
          },
        });
        await flush();

        // Streaming preview rendered cleanly at bottom
        const preview = liveView.find("chat-card chat-assistant chat-streaming-preview");
        assert(preview, "streaming preview card renders when streaming_text/streaming_reasoning present");
        assert(preview.textContent.includes("Checking plan"), "streaming reasoning shown");
        assert(preview.textContent.includes("Partial answer..."), "streaming text shown");
        assert.equal(liveView.find("chat-streaming-dots").hidden, true, "streaming dots hidden while live streaming preview is visible");
        const liveShell = liveView.find("chat-view");
        assert.equal(liveShell.dataset.work, undefined, "thinking is over once the answer is growing, so its mark stops");
        const liveTitle = () => liveView.find("chat-reasoning-headline").textContent;
        assert.equal(liveTitle(), "Reasoning", "nothing claims to be thinking while the answer is growing");
        const partial = stateSnap.streaming_text;
        stateSnap.streaming_text = "";
        await new Promise((r) => setTimeout(r, 70)); // the preview repaints at most every 60 ms
        await liveView.refreshBotChatState(true);
        await flush();
        assert.equal(liveShell.dataset.work, "thinking", "while only thinking streams, its mark is the one moving sign");
        assert.equal(liveTitle(), "Thinking");
        assert.equal(liveView.find("chat-streaming-dots").hidden, true);
        stateSnap.streaming_text = partial;
        await liveView.refreshBotChatState(true);
        await flush();

        // Structured pending permission prompt renders Approve/Deny and invokes bots.chat.respond_prompt
        const promptCard = liveView.find("chat-card chat-permission chat-structured-prompt");
        assert(promptCard, "structured pending_prompt card renders");
        const approveBtn = promptCard.descendants().find((n) => n.dataset?.promptDecision === "approve");
        assert(approveBtn, "Approve button rendered on structured permission prompt");
        approveBtn.action();
        await flush();
        assert(
          liveView.calls.some((c) => c.action === "bots.chat.respond_prompt" && c.bot_id === "b-live" && c.session_id === 7 && c.request_id === "perm-1" && c.approved === true),
          "Approve calls bots.chat.respond_prompt with approved: true",
        );
        assert(!liveView.find("chat-card chat-permission chat-structured-prompt"), "structured prompt card clears after approval");

        // Question prompt with options calls bots.chat.respond_prompt with selected_options
        stateSnap.pending_prompt = {
          request_id: "q-2",
          kind: "question",
          title: "Target",
          text: "Pick environment",
          tool_name: "",
          options: [{ label: "Staging" }, { label: "Prod" }],
          multi_select: false,
        };
        await liveView.refreshBotChatState(true);
        await flush();
        const qCard = liveView.find("chat-card chat-permission chat-structured-prompt");
        assert(qCard, "structured question prompt renders");
        const stagingBtn = qCard.descendants().find((n) => n.tag === "button" && n.textContent === "Staging");
        assert(stagingBtn, "question option button renders");
        stagingBtn.action();
        await flush();
        assert(
          liveView.calls.some((c) => c.action === "bots.chat.respond_prompt" && c.request_id === "q-2" && c.approved === true && c.selected_options?.[0] === "Staging"),
          "question option sends selected_options to bots.chat.respond_prompt",
        );

        // Interrupt button while working calls bots.chat.interrupt
        const sendBtn = liveView.find("primary composer-send");
        assert.equal(sendBtn.dataset.mode, "stop", "working structured bot switches send button to stop mode");
        sendBtn.dispatchEvent(Object.assign(new Event("click", { cancelable: true }), { detail: 1 }));
        await flush();
        assert(liveView.calls.some((c) => c.action === "bots.chat.interrupt" && c.bot_id === "b-live" && c.session_id === 7), "Stop calls bots.chat.interrupt");
        assert(!liveView.find("chat-card chat-assistant chat-streaming-preview"), "streaming preview clears once stream ends");

        // Hybrid PTY takeover: force: false busy -> confirmation sheet -> force: true -> opens Term on same sessionId
        liveView.switchToTerm();
        await flush();
        assert.equal(takeoverCalls, 1, "takeover first attempts force: false");
        assert.equal(liveView.term, 0, "busy takeover does not switch to Term before confirmation");
        const forceBtn = liveView.sheets.at(-1)?.body?.descendants?.().find((n) => n.dataset?.forceTakeover === "true");
        assert(forceBtn, "busy takeover opens confirmation sheet with Interrupt and open terminal button");
        forceBtn.action();
        await flush();
        assert.equal(takeoverCalls, 2, "confirmed takeover invokes bots.chat.takeover_terminal with force: true");
        assert(liveView.calls.some((c) => c.action === "bots.chat.takeover_terminal" && c.force === true && c.session_id === 7), "force: true takeover sent for same session_id");
        assert.equal(liveView.term, 1, "Term opens after confirmed takeover");
        liveView.dispose();
      }

      // 5. N-1 backward compatibility: older daemon rejecting bots.chat.* gracefully degrades
      {
        const n1View = fixture({
          botSession: true,
          botId: "b-old",
          capabilities: { bots_structured: true, chat_interrupt: true },
          getBotSession: () => ({ session_id: 7, bot_id: "b-old", live: true, working: true, engine_mode: "structured", lifecycle: "live" }),
          handler: async (req) => {
            if (["bots.chat.state", "bots.chat.clear", "bots.chat.interrupt", "bots.chat.switch_agent", "bots.chat.takeover_terminal"].includes(req.action)) {
              throw new Error("invalid mobile authentication or frame");
            }
            if (req.action === "prompt") return { sent: true, cleared: req.text === "/clear" };
            if (req.action === "interrupt") return { interrupted: true };
            if (req.action === "chat_poll") return { generation: "g-old", agent: "claude", bound: true, page_start: 0, next_offset: 0, items: [] };
            return {};
          },
        });
        await flush();
        assert.equal(n1View.errors.length, 0, "N-1 bots.chat.state unsupported degrades silently with zero errors");

        // /clear falls back to legacy prompt
        const input = n1View.find("chat-input");
        input.value = "/clear";
        input.dispatchEvent(new Event("input"));
        n1View.find("chat-composer").dispatchEvent(new Event("submit", { cancelable: true }));
        await flush();
        assert(n1View.calls.some((c) => c.action === "prompt" && c.text === "/clear"), "N-1 /clear falls back to legacy prompt");

        // Interrupt falls back to legacy action: interrupt
        n1View.state.sessions.get(7).state = "Working";
        n1View.update();
        n1View.find("primary composer-send").dispatchEvent(Object.assign(new Event("click", { cancelable: true }), { detail: 1 }));
        await flush();
        assert(n1View.calls.some((c) => c.action === "interrupt" && c.session === 7), "N-1 interrupt falls back to legacy interrupt");

        // Switch agent degrades cleanly and hides unified pill when model picking is also unavailable
        n1View.find("composer-pill").action();
        await flush();
        n1View.find("chat-composer-suggestions").descendants().find((n) => n.dataset?.optionRow === "agent").click();
        await flush();
        const codexOpt = n1View.find("chat-composer-suggestions").descendants().find((n) => n.attrs?.role === "option" && n.descendants().some((c) => c.textContent === "Codex"));
        codexOpt.click();
        await flush();
        assert.equal(n1View.find("composer-pill").hidden, true, "N-1 unsupported switch_agent hides unified pill cleanly when no model picker available");

        // Takeover degrades cleanly and still opens Term
        n1View.switchToTerm();
        await flush();
        assert.equal(n1View.term, 1, "N-1 unsupported takeover_terminal gracefully opens Term");
        n1View.dispose();
      }

      console.log("PASS v0.5.20 structured mobile chat regressions: dividers, at-rest ready UX, zero-restart model/staged badge, switch_agent, /clear, streaming preview, respond_prompt, interrupt, takeover, N-1 fallback");

      // v0.5.22 stabilization regressions (#104 #2, #6, #7, #8, #9 + #102 /new)
      // A) clearBotContext clears queuedPrompts/queuePaused, applies returned BotChatStateSnapshot, and /new routes to bots.chat.clear
      {
        let clearCount = 0;
        const observedStates = [];
        let daemonState = { bot_id: "b-new", session_id: 7, engine_mode: "structured", lifecycle: "live", active_agent_id: "claude", working: false };
        const view = fixture({
          botSession: true,
          botId: "b-new",
          capabilities: { bots_structured: true },
          getBotSession: () => ({ session_id: 7, bot_id: "b-new", live: true, working: false, engine_mode: "structured", lifecycle: daemonState.lifecycle }),
          onBotChatState: (s) => observedStates.push(structuredClone(s)),
          handler: async (req) => {
            if (req.action === "bots.chat.state") return structuredClone(daemonState);
            if (req.action === "bots.chat.clear") {
              clearCount++;
              daemonState = { ok: true, cleared: true, bot_id: "b-new", session_id: 7, engine_mode: "structured", lifecycle: "at_rest", active_agent_id: "codex", working: false, runtime_fence: clearCount };
              return structuredClone(daemonState);
            }
            if (req.action === "chat_poll") return { generation: "g-new", agent: "claude", bound: true, page_start: 0, next_offset: 1, items: [{ id: "m1", kind: "assistant", text: "Old turn" }] };
            return {};
          },
        });
        await flush();
        view.entry.queuedPrompts = [{ id: "q1", text: "stale queued prompt" }];
        view.entry.queuePaused = true;
        const input = view.find("chat-input");
        input.value = "/new";
        input.dispatchEvent(new Event("input"));
        view.find("chat-composer").dispatchEvent(new Event("submit", { cancelable: true }));
        await flush();
        assert.equal(clearCount, 1, "/new on structured bot invokes bots.chat.clear");
        assert(!view.calls.some((c) => c.action === "prompt"), "/new does not fall through to legacy prompt");
        assert.equal(view.entry.queuedPrompts.length, 0, "clearBotContext clears queuedPrompts");
        assert.equal(view.entry.queuePaused, false, "clearBotContext resets queuePaused");
        assert(observedStates.some((s) => s.cleared === true && s.runtime_fence === 1 && s.active_agent_id === "codex"), "clearBotContext directly applies returned BotChatStateSnapshot");
        assert.equal(view.entry.botChatState?.runtime_fence, 1, "entry.botChatState retains runtime_fence");
        assert.equal(view.entry.botChatState?.active_agent_id, "codex", "entry.botChatState retains active_agent_id");
        view.dispose();
      }

      // B) bots.chat.state poll resilience: force=true while in-flight queues immediate follow-up, transient catch reschedules with backoff, pending_prompt keeps polling
      {
        let resolveFirst;
        let stateCall = 0;
        const view = fixture({
          botSession: true,
          botId: "b-poll",
          capabilities: { bots_structured: true },
          getBotSession: () => ({ session_id: 7, bot_id: "b-poll", live: true, working: false, engine_mode: "structured", lifecycle: "at_rest" }),
          handler: async (req) => {
            if (req.action === "bots.chat.state") {
              stateCall++;
              if (stateCall === 1) return new Promise((r) => { resolveFirst = r; });
              if (stateCall === 2) return { bot_id: "b-poll", session_id: 7, engine_mode: "structured", lifecycle: "live", active_agent_id: "claude", working: false, pending_prompt: { request_id: "p1", kind: "permission", title: "Run", text: "Allow?", options: [] } };
              if (stateCall === 3) throw Error("transient network glitch");
              return { bot_id: "b-poll", session_id: 7, engine_mode: "structured", lifecycle: "live", active_agent_id: "claude", working: true };
            }
            if (req.action === "chat_poll") return { generation: "g-p", agent: "claude", bound: true, page_start: 0, next_offset: 0, items: [] };
            return { sent: true };
          },
        });
        await flush();
        assert.equal(stateCall, 1, "initial bots.chat.state in flight");
        // Send a prompt while initial bots.chat.state is still in flight -> force=true must set botStateQueued!
        const input = view.find("chat-input");
        input.value = "wake up";
        input.dispatchEvent(new Event("input"));
        view.find("chat-composer").dispatchEvent(new Event("submit", { cancelable: true }));
        await flush();
        resolveFirst({ bot_id: "b-poll", session_id: 7, engine_mode: "structured", lifecycle: "at_rest", active_agent_id: "claude", working: false });
        await flush();
        assert.equal(stateCall, 2, "botStateQueued triggers immediate follow-up poll once in-flight completes");
        // Call 2 returned working:false WITH pending_prompt -> 300ms poll MUST be scheduled!
        const pollTimer1 = [...view.timers.values()].find((fn) => fn.ms === 300);
        assert(pollTimer1, "pending_prompt keeps 300ms poll loop alive even when working=false");
        pollTimer1();
        await flush();
        assert.equal(stateCall, 3, "timer fired 3rd bots.chat.state which failed transiently");
        // Transient error on call 3 MUST reschedule with backoff (>300ms), NOT permanently halt!
        const backoffTimer = [...view.timers.values()].find((fn) => fn.ms >= 600);
        assert(backoffTimer, "transient bots.chat.state error reschedules with backoff");
        backoffTimer();
        await flush();
        assert.equal(stateCall, 4, "backoff retry recovered poll loop cleanly");
        view.dispose();
      }

      // C) Offline /clear and /new are blocked from M.outbox queueing
      {
        const enqueued = [];
        const fakeOutbox = {
          list: () => [],
          onChange: () => () => {},
          enqueue: (item) => { enqueued.push(item); return item; },
        };
        const view = fixture({
          phase: "disconnected",
          botSession: true,
          botId: "b-off",
          outbox: fakeOutbox,
          extraCtx: { outboxScope: () => "scope-1", activeHostId: () => "h1", activeDeviceId: () => "d1" },
          handler: async () => ({}),
        });
        await flush();
        const input = view.find("chat-input");
        for (const cmd of ["/clear", "/new"]) {
          input.value = cmd;
          input.dispatchEvent(new Event("input"));
          view.find("chat-composer").dispatchEvent(new Event("submit", { cancelable: true }));
          await flush();
        }
        assert.equal(enqueued.length, 0, "offline /clear and /new must never enqueue into M.outbox");
        assert(view.errors.some((e) => /Reconnect/.test(String(e))), "offline /clear surfaces reconnect error");
        view.dispose();
      }

      // D) hydrateEntryFromLocalDb filters malformed legacy [[start, next]] tuples AND PTY /clear deletes M.localDb entry
      {
        const deleted = [];
        const stored = {
          items: [{ id: "0:0", kind: "assistant", text: "old pty message", _pageStart: 0 }],
          offset: 64,
          generation: "g-pty",
          agent: "claude",
          bound: true,
          pages: [[0, 64], { start: 64, next: 128 }],
        };
        const fakeLocalDb = {
          get: () => stored,
          set: () => Promise.resolve(true),
          del: (hostId, scope, kind, id) => { deleted.push([hostId, scope, kind, id]); return Promise.resolve(true); },
        };
        const view = fixture({
          localDb: fakeLocalDb,
          extraCtx: { getConnections: () => [{ id: "h1", active: true, cacheScope: "sc-1" }] },
          handler: async (req) => {
            if (req.action === "chat_poll") return { generation: "g-pty", agent: "claude", bound: true, page_start: 0, next_offset: 64, items: [] };
            if (req.action === "prompt" && req.text === "/clear") return { sent: true, cleared: true, cleared_at_ms: 999999 };
            return {};
          },
        });
        await flush();
        assert.deepEqual(JSON.parse(JSON.stringify(view.entry.pages)), [{ start: 64, next: 128 }], "malformed tuple pages stripped on localDb hydration");
        const input = view.find("chat-input");
        input.value = "/clear";
        input.dispatchEvent(new Event("input"));
        view.find("chat-composer").dispatchEvent(new Event("submit", { cancelable: true }));
        await flush();
        assert.deepEqual(deleted, [["h1", "sc-1", "chat", "7"]], "PTY /clear deletes M.localDb chat cache so cleared messages never resurrect");
        view.dispose();
      }

      console.log("PASS v0.5.22 mobile_chat stabilization regressions: clearBotContext+/new, botState poll resilience, offline /clear block, localDb tuple guard & PTY clear purge");

      // v0.5.22 scroll-teleport regressions (C1..C4)
      // C1: mid-session cwd, cwd: groupKey, empty agent flicker, and late metadata hydration never wipe or teleport scrolled-up chat.
      {
        const items = Array.from({ length: 20 }, (_, i) => ({ id: "c1-" + i, kind: "assistant", text: "Turn " + i }));
        const f = fixture({
          session: { id: 7, state: "Working", agent: "claude", cwd: "/work", groupKey: "cwd:/work" },
          handler: async (req) =>
            req.action === "chat_poll"
              ? { generation: "g-c1", agent: "claude", bound: true, page_start: 0, next_offset: items.length, items }
              : {},
        });
        await flush();
        const feed = f.find("chat-feed");
        feed.scrollTop = 300;
        feed.dispatchEvent(new Event("scroll"));
        assert.equal(f.find("chat-jump-bottom").hidden, false, "C1 setup: user is scrolled up");
        const sess = f.state.sessions.get(7);
        sess.cwd = "/work/subdir";
        sess.groupKey = "cwd:/work/subdir";
        sess.agent = "";
        sess.account_id = "acct-late";
        sess.provider = "anthropic";
        sess.profile_id = "prof-late";
        f.update();
        await flush();
        assert.equal(f.entry.items.length, 20, "C1: mid-session cwd/late metadata must not wipe transcript");
        assert.equal(feed.scrollTop, 300, "C1: scrollTop must not jump on mid-session cwd/metadata update");
        assert.equal(f.find("chat-jump-bottom").hidden, false, "C1: scrolled-up state preserved");
        f.dispose();
      }

      // C2: transient !bound followed by same-generation latest:true recovery preserves scrolled-up reader position.
      {
        const baseItems = Array.from({ length: 20 }, (_, i) => ({ id: "c2-" + i, kind: "assistant", text: "Line " + i }));
        let mode = "init";
        const f = fixture({
          capabilities: { chat_tail: true },
          handler: async (req) => {
            if (req.action !== "chat_poll") return {};
            if (mode === "init") return { generation: "g-c2", agent: "claude", bound: true, page_start: 0, next_offset: 20, items: baseItems };
            if (mode === "recover" && !req.latest) return { generation: "g-c2", agent: "claude", bound: false, reset: true, items: [], next_offset: 0 };
            return {
              generation: "g-c2",
              agent: "claude",
              bound: true,
              page_start: 0,
              next_offset: 21,
              items: [...baseItems, { id: "c2-20", kind: "assistant", text: "New tail reply" }],
            };
          },
        });
        await flush();
        const feed = f.find("chat-feed");
        feed.scrollTop = 250;
        feed.dispatchEvent(new Event("scroll"));
        assert.equal(f.find("chat-jump-bottom").hidden, false, "C2 setup: scrolled up");
        mode = "recover";
        f.update();
        await flush();
        assert.equal(f.entry.items.length, 21, "C2: reconciled tail item on same-generation recovery");
        assert.equal(feed.scrollTop, 250, "C2: same-generation recovery must not teleport scrolled-up reader");
        assert.equal(f.find("chat-jump-bottom").hidden, false, "C2: following stays false after same-generation recovery");
        f.dispose();
      }

      // C3: layout-shrink clamp (streamingCard.remove() shrinking scrollHeight to gap=0 without user scroll) must NOT flip following=true.
      {
        let chatState = {
          bot_id: "b-c3",
          session_id: 7,
          engine_mode: "structured",
          lifecycle: "live",
          active_agent_id: "claude",
          working: true,
          streaming_text: "Long streaming answer...".repeat(10),
        };
        const baseItems = Array.from({ length: 15 }, (_, i) => ({ id: "c3-" + i, kind: "assistant", text: "Msg " + i }));
        let committed = false;
        const f = fixture({
          botSession: true,
          botId: "b-c3",
          capabilities: { bots_structured: true },
          getBotSession: () => ({ session_id: 7, bot_id: "b-c3", live: true, working: chatState.working, engine_mode: "structured", lifecycle: chatState.lifecycle }),
          handler: async (req) => {
            if (req.action === "bots.chat.state") return structuredClone(chatState);
            if (req.action === "chat_poll") {
              const items = committed ? [...baseItems, { id: "c3-final", kind: "assistant", text: "Final reply" }] : baseItems;
              return { generation: "g-c3", agent: "claude", bound: true, page_start: 0, next_offset: items.length, items };
            }
            return {};
          },
        });
        await flush();
        const feed = f.find("chat-feed");
        assert(feed.children.some((c) => String(c.className).includes("chat-streaming-preview")), "C3 setup: streaming card present");
        const initialMax = feed.scrollHeight - feed.clientHeight;
        // User scrolls up near bottom (gap = 40px)
        feed.scrollTop = initialMax - 40;
        feed.dispatchEvent(new Event("scroll"));
        assert.equal(f.find("chat-jump-bottom").hidden, false, "C3 setup: scrolled up near bottom");
        // Turn finishes -> streamingCard removed -> scrollHeight shrinks by 100px and browser clamps scrollTop to new max (gap = 0)
        chatState = { ...chatState, working: false, streaming_text: "" };
        for (const [tid, fn] of [...f.timers]) {
          if (fn.ms === 300) { f.timers.delete(tid); fn(); }
        }
        await flush();
        const clampedTop = feed.scrollHeight - feed.clientHeight;
        feed.scrollTop = clampedTop;
        feed.dispatchEvent(new Event("scroll"));
        assert.equal(f.find("chat-jump-bottom").hidden, false, "C3: shrink-clamp scroll at gap=0 without user intent must NOT re-engage following");
        // Next poll delivers committed reply -> must stay scrolled up, NOT teleport to bottom!
        committed = true;
        f.update();
        await flush();
        assert.equal(feed.scrollTop, clampedTop, "C3: committed reply after shrink-clamp must not teleport scrollTop to bottom");
        assert.equal(f.find("chat-jump-bottom").hidden, false, "C3: following remains false");
        // Genuine user downward scroll to bottom DOES re-engage following!
        feed.scrollTop = feed.scrollHeight - feed.clientHeight;
        feed.dispatchEvent(new Event("scroll"));
        assert.equal(f.find("chat-jump-bottom").hidden, true, "C3: genuine downward scroll to bottom re-engages following");
        f.dispose();
      }

      // C4(a): readerAnchor uses feed-relative coordinates (nodeRect.top - feedRect.top), invariant to above-feed header shift.
      {
        const items = Array.from({ length: 10 }, (_, i) => ({ id: "c4a-" + i, kind: "assistant", text: "Card " + i }));
        let extra = false;
        const f = fixture({
          handler: async (req) => {
            if (req.action !== "chat_poll") return {};
            const list = extra ? [...items, { id: "c4a-10", kind: "assistant", text: "Appended" }] : items;
            return { generation: "g-c4a", agent: "claude", bound: true, page_start: 0, next_offset: list.length, items: list };
          },
        });
        await flush();
        const feed = f.find("chat-feed");
        let feedViewportTop = 80;
        feed.scrollTop = 200;
        feed.dispatchEvent(new Event("scroll"));
        feed.getBoundingClientRect = () => ({ top: feedViewportTop, bottom: feedViewportTop + feed.clientHeight, height: feed.clientHeight });
        feed.children.forEach((child, idx) => {
          child.getBoundingClientRect = () => {
            const relTop = idx * 100 - feed.scrollTop;
            return { top: feedViewportTop + relTop, bottom: feedViewportTop + relTop + 100, height: 100 };
          };
        });
        // Header above feed grows by +44px mid-poll (viewport top shifts 80 -> 124, relative top unchanged!)
        extra = true;
        const origRpc = f.ctx.rpc;
        f.ctx.rpc = async (req) => {
          const r = await origRpc(req);
          feedViewportTop = 124;
          return r;
        };
        f.update();
        await flush();
        assert.equal(feed.scrollTop, 200, "C4a: readerAnchor uses feed-relative top so above-feed header shift causes 0px scroll jump");
        f.dispose();
      }

      // C4(b): >3s visibilityChanged while !following with non-overlapping distant tail stashes into entry.live instead of evicting reader items.
      {
        let fakeNow = 10_000;
        class FakeDate extends Date { static now() { return fakeNow; } }
        const oldItems = Array.from({ length: 10 }, (_, i) => ({ id: "c4b-old-" + i, kind: "assistant", text: "Old " + i }));
        const distantTail = Array.from({ length: 10 }, (_, i) => ({ id: "c4b-new-" + i, kind: "assistant", text: "New " + i }));
        let returnDistant = false;
        const f = fixture({
          Date: FakeDate,
          capabilities: { chat_tail: true },
          handler: async (req) => {
            if (req.action !== "chat_poll") return {};
            if (!returnDistant) return { generation: "g-c4b", agent: "claude", bound: true, page_start: 0, next_offset: 10, items: oldItems };
            return { generation: "g-c4b", agent: "claude", bound: true, page_start: 200, next_offset: 210, items: distantTail };
          },
        });
        await flush();
        const feed = f.find("chat-feed");
        feed.scrollTop = 150;
        feed.dispatchEvent(new Event("scroll"));
        // Hide and return >3s later while !following, with >128 new items (non-overlapping tail)
        returnDistant = true;
        f.doc.hidden = true;
        f.doc.visibilityState = "hidden";
        f.doc.dispatchEvent(new Event("visibilitychange"));
        fakeNow += 6000;
        f.doc.hidden = false;
        f.doc.visibilityState = "visible";
        f.doc.dispatchEvent(new Event("visibilitychange"));
        await flush();
        assert.equal(f.entry.items[0].id, "c4b-old-0", "C4b: >3s visibility resume with non-overlapping tail preserves reader items");
        assert.equal(f.entry.live?.items?.[0]?.id, "c4b-new-0", "C4b: distant tail stashed into entry.live");
        assert.equal(feed.scrollTop, 150, "C4b: reader scrollTop preserved");
        assert.equal(f.find("chat-jump-bottom").hidden, false, "C4b: jump-to-latest stays visible");
        f.dispose();
      }

      // C4(c): user scrolls up during in-flight filling loadEarlier -> trims from end (not start), preserving newly prepended oldest items.
      {
        const initialTail = Array.from({ length: 600 }, (_, i) => ({ id: "c4c-t-" + i, kind: "assistant", text: "Tail " + i }));
        const olderBatch = Array.from({ length: 500 }, (_, i) => ({ id: "c4c-o-" + i, kind: "assistant", text: "Old " + i }));
        let resolveEarlier;
        const f = fixture({
          capabilities: { chat_tail: true },
          handler: async (req) => {
            if (req.action !== "chat_poll") return {};
            if (req.end_offset === 500) {
              return new Promise((r) => { resolveEarlier = r; });
            }
            return { generation: "g-c4c", agent: "claude", bound: true, page_start: 500, next_offset: 1100, items: initialTail };
          },
        });
        // Feed is unscrollable (needsHistoryFill() === true) when mounted -> starts filling loadEarlier
        const feed = f.find("chat-feed");
        feed.clientHeight = 70000;
        await flush();
        assert(resolveEarlier, "C4c setup: filling loadEarlier in flight");
        // User scrolls up BEFORE the filling RPC resolves!
        feed.clientHeight = 400;
        feed.dispatchEvent(new Event("touchstart"));
        feed.scrollTop = 200;
        feed.dispatchEvent(new Event("scroll"));
        assert.equal(f.find("chat-jump-bottom").hidden, false, "C4c setup: user switched to !following mid-fill");
        resolveEarlier({ generation: "g-c4c", agent: "claude", bound: true, page_start: 0, next_offset: 500, items: olderBatch });
        await flush();
        assert.equal(f.entry.items[0].id, "c4c-o-0", "C4c: scroll-up during filling prepend keeps oldest items instead of trimming from start");
        assert(f.entry.live, "C4c: live tail preserved when user scrolled up during filling prepend");
        f.dispose();
      }

      console.log("PASS v0.5.22 mobile_chat scroll-teleport regressions (C1..C4): syncReadScope cwd/meta, same-gen recovery, shrink-clamp scroll, feed-relative readerAnchor, visibilityChanged, filling race");

      // v0.5.23: All 8 BOT_RUNTIMES (claude, codex, agy, opencode, cursor, pi, omp, grok) recognized as structured in chat composer.
      {
        const ALL_8 = ["claude", "codex", "agy", "opencode", "cursor", "pi", "omp", "grok"];
        let activeAgent = "claude";
        const switchedEvents = [];
        const chat8 = fixture({
          botSession: true,
          botId: "b-8chat",
          session: { id: 7, agent: "claude", state: "Done", exited: false },
          capabilities: { bots_structured: true, chat_composer: true, composer_models: true, chat_tail: true },
          getBotSession: () => ({ session_id: 7, bot_id: "b-8chat", pid: 0, live: true, working: false, active_agent_id: activeAgent }),
          onBotAgentSwitched: (ev) => switchedEvents.push(ev),
          handler: async (req) => {
            if (req.action === "chat_poll") return { bound: true, agent: activeAgent, generation: "g8", items: [], next_offset: 0 };
            if (req.action === "bots.chat.state") return { bot_id: "b-8chat", session_id: 7, lifecycle: "at_rest", active_agent_id: activeAgent, working: false };
            if (req.action === "chat_composer") return { agent: activeAgent, supported: false };
            if (req.action === "bots.chat.switch_agent") {
              activeAgent = req.target_agent_id;
              return { ok: true, active_agent_id: activeAgent, lifecycle: "at_rest" };
            }
            return {};
          },
        });
        await flush();
        const unifiedPill = chat8.find("composer-pill");
        assert.equal(unifiedPill.hidden, false, "8-provider structured unified pill visible");
        assert(!chat8.find("composer-agent-pill"), "8-provider structured chat renders no separate composer-agent-pill");
        const openAgentsFromUnified = async () => {
          unifiedPill.action();
          await flush();
          const row = chat8.find("chat-composer-suggestions").descendants().find((n) => n.dataset?.optionRow === "agent");
          assert(row, "Chat options includes Agent row");
          row.click();
          await flush();
        };
        await openAgentsFromUnified();
        const optLabels = chat8
          .find("chat-composer-suggestions")
          .descendants()
          .filter((n) => n.attrs?.role === "option")
          .map((n) => n.textContent);
        for (const expectedLabel of ["Claude Code", "Codex", "Antigravity", "OpenCode", "Cursor CLI", "Pi", "OMP", "Grok"]) {
          assert(optLabels.some((lbl) => lbl.includes(expectedLabel)), `chat composer agent picker includes ${expectedLabel}`);
        }
        // Switch across all remaining 7 providers -> every single one stays structured & controllable with zero bots.chat.open/restart!
        for (const [id, label] of [
          ["codex", "Codex"],
          ["agy", "Antigravity"],
          ["opencode", "OpenCode"],
          ["cursor", "Cursor CLI"],
          ["pi", "Pi"],
          ["omp", "OMP"],
          ["grok", "Grok"],
        ]) {
          if (chat8.find("chat-composer-suggestions").hidden) {
            await openAgentsFromUnified();
          }
          const opt = chat8
            .find("chat-composer-suggestions")
            .descendants()
            .find((n) => n.attrs?.role === "option" && n.textContent.includes(label));
          assert(opt, `agent option present for ${id}`);
          opt.action();
          await flush();
          assert(
            chat8.calls.some((c) => c.action === "bots.chat.switch_agent" && c.target_agent_id === id),
            `composer switched to ${id} via bots.chat.switch_agent`,
          );
          assert.equal(chat8.entry.botChatState.engine_mode, "structured", `${id} preserves structured engine_mode`);
          assert.equal(chat8.find("composer-pill").hidden, false, `${id} remains controllable in chat composer`);
        }
        assert(!chat8.calls.some((c) => c.action === "bots.chat.open" || c.action === "bots.chat.restart"), "chat composer switch never calls bots.chat.open/restart");
        assert.equal(switchedEvents.length, 7);
        assert.equal(ALL_8.length, 8);
        chat8.dispose();
        console.log("PASS v0.5.23 8-provider structured chat composer regressions: claude/codex/agy/opencode/cursor/pi/omp/grok");
      }

      // Orca-parity Mobile Chat UI/UX Audit Regressions (#229-1..20 & #230-1..17)
      {
        // 1. #229-1 + #229-2 + #230-2 + #230-5 + #230-6 + #230-8 + #230-12 + #230-15 + #230-16 + #230-17
        let botStateCalls = 0, botModelsLoaded = 0;
        const fAudit = fixture({
          lang: "ko",
          botSession: true,
          capabilities: { chat_tail: true, composer_models: true, command_catalog: true, bots_structured: true },
          loadBotModels: async () => {
            botModelsLoaded++;
            return {
              supported: true,
              current: "claude-sonnet-4-6",
              currentEffort: "high",
              items: [
                { id: "claude-sonnet-4-6", label: "Sonnet 4.6", efforts: ["low", "medium", "high"] },
                { id: "claude-opus-4-6", label: "Opus 4.6", efforts: ["medium", "high", "max"] },
              ],
            };
          },
          getBotModel: () => ({ agent: "claude", model: "claude-sonnet-4-6", label: "Sonnet 4.6", effort: "high" }),
          onPickBotModel: async () => ({ applied: true }),
        });
        fAudit.handler = async (req) => {
          if (req.action === "bots.chat.state") {
            botStateCalls++;
            return { engine_mode: "structured", lifecycle: "at_rest", working: false };
          }
          if (req.action === "composer_models") {
            return { supported: true, items: [], engine_mode: "structured", lifecycle: "at_rest" };
          }
          if (req.action === "command_catalog") {
            return {
              supported: true,
              items: [
                { name: "clear", text: "/clear", kind: "Command", scope: "Built-in", description: "Clear the conversation and start fresh" },
                { name: "model", text: "/model", kind: "Command", scope: "Built-in", description: "Switch active model" },
                { name: "doctor", text: "/doctor", kind: "Command", scope: "Built-in", description: "Check CLI installation" },
                { name: "init", text: "/init", kind: "Command", scope: "Built-in", description: "Create a CLAUDE.md guide" },
              ],
            };
          }
          return { bound: true, agent: "claude", generation: "ga1", items: [], next_offset: 0 };
        };
        await flush();
        // #229-1 & #229-2: parallel_turns does NOT throw ReferenceError; inline streaming_text + pending_prompt updates botChatState without redundant bots.chat.state RPC.
        const prevStateCalls = botStateCalls;
        await fAudit.poll({
          generation: "ga1",
          bound: true,
          page_start: 0,
          next_offset: 6,
          engine_mode: "structured",
          lifecycle: "at_rest",
          working: true,
          parallel_turns: [{ id: "pt1", text: "ignored legacy field" }],
          streaming_text: "실시간 **볼드**와 `inline_code` 스트리밍",
          streaming_reasoning: "구조 분석 중",
          items: [
            { id: "u1", kind: "user", text: "https://example.com/release/v0.5.23입니다. 그리고 https://example.com/docs/mobile에서 확인" },
            { id: "r1", kind: "reasoning", text: "단일 도구 전 사고" },
            { id: "tc1", kind: "tool_call", tool_id: "t1", tool_name: "Read", file_path: "src/app.rs", text: "src/app.rs" },
            { id: "tr1", kind: "tool_result", tool_id: "t1", text: "fn main() {}" },
            { id: "a_empty", kind: "assistant", text: "   " },
            { id: "p_hist", kind: "permission", text: "과거 권한 `rm -rf /tmp/x` 요청" },
          ],
        });
        await flush();
        assert.equal(botStateCalls, prevStateCalls, "#229-2: inline poll streaming/state skips redundant bots.chat.state RPC");
        const tagOf = (n) => String(n.tag || n.tagName || "").toUpperCase();
        // #229-2: streaming preview renders markdown nodes via renderRichText
        const streamCard = fAudit.root.descendants().find((n) => n.dataset?.chatStreaming === "true");
        assert(streamCard, "#229-2: streaming preview card rendered");
        assert(streamCard.descendants().some((n) => tagOf(n) === "STRONG" && n.textContent === "볼드"), "#229-2: streaming preview renders markdown bold");
        assert(streamCard.descendants().some((n) => tagOf(n) === "CODE" && n.textContent === "inline_code"), "#229-2: streaming preview renders inline code");
        // #230-7 & #229-5: Bare URL excludes trailing Hangul particles
        const userLinks = fAudit.root.descendants().filter((n) => tagOf(n) === "A" && n.className === "chat-link");
        assert.deepEqual(
          userLinks.map((a) => a.attrs.href),
          ["https://example.com/release/v0.5.23", "https://example.com/docs/mobile"],
          "#230-7/#229-5: bare URL regex excludes Hangul particles from href",
        );
        // #229-13: empty assistant card skipped
        assert(!fAudit.root.descendants().some((n) => n.className === "chat-card chat-assistant" && !n.dataset?.chatStreaming), "#229-13: empty assistant card skipped");
        // #230-17: single tool + reasoning collapsed summary includes thinking count
        const runEl = fAudit.root.descendants().find((n) => n.className === "chat-tool-run");
        assert(runEl && runEl.children[0].textContent.includes("생각 1회"), "#230-17: single tool + thought run summary includes thinking count");
        // #230-15: Read-only tool omits Current diff button when work run expands
        runEl.open = true;
        runEl.dispatchEvent(new Event("toggle"));
        const readCard = runEl.descendants().find((n) => n.className === "chat-card chat-tool_call");
        assert(readCard && !readCard.descendants().some((n) => tagOf(n) === "BUTTON" && n.textContent === "현재 변경"), "#230-15: Read tool omits Current diff button");
        runEl.open = false;
        runEl.dispatchEvent(new Event("toggle"));
        // #230-6: Zero-PTY structured bot historical permission card omits Confirm in Term and renders markdown body
        const histPerm = fAudit.root.descendants().find((n) => n.className === "chat-card chat-permission");
        assert(histPerm, "#230-6: historical permission card rendered");
        assert(!histPerm.descendants().some((n) => tagOf(n) === "BUTTON" && /터미널/.test(n.textContent || "")), "#230-6: zero-PTY structured bot historical permission card omits Confirm in Term");
        assert(histPerm.descendants().some((n) => tagOf(n) === "CODE" && n.textContent === "rm -rf /tmp/x"), "#230-8: historical permission card renders inline code via renderRichText");

        // #230-12: scrolled-up live streaming delta sets jumpBtn.dataset.unread = "true"
        const feedEl = fAudit.find("chat-feed");
        Object.defineProperty(feedEl, "scrollHeight", { configurable: true, get: () => 2000 });
        Object.defineProperty(feedEl, "clientHeight", { configurable: true, get: () => 500 });
        feedEl.scrollTop = 1500;
        feedEl.dispatchEvent(new Event("scroll"));
        feedEl.scrollTop = 200;
        feedEl.dispatchEvent(new Event("scroll"));
        await new Promise((r) => setTimeout(r, 70));
        await fAudit.poll({
          generation: "ga1",
          bound: true,
          page_start: 0,
          next_offset: 6,
          engine_mode: "structured",
          lifecycle: "at_rest",
          working: true,
          streaming_text: "실시간 **볼드**와 `inline_code` 스트리밍 추가 델타",
          items: [],
        });
        await flush();
        assert.equal(fAudit.find("chat-jump-bottom").dataset.unread, "true", "#230-12: streaming delta while scrolled up marks jump-bottom unread");

        // #230-8 + #230-5: pending_prompt renders separator, markdown, separated options/footer, option.description, hides streaming dots and hides process-toggle FAB
        feedEl.scrollTop = 1500;
        feedEl.dispatchEvent(new Event("scroll"));
        await fAudit.poll({
          generation: "ga1",
          bound: true,
          page_start: 0,
          next_offset: 6,
          engine_mode: "structured",
          lifecycle: "at_rest",
          working: true,
          streaming_text: "",
          pending_prompt: {
            request_id: "req-1",
            kind: "question",
            title: "수정 범위",
            text: "실행할 `cargo nextest` 범위를 고르세요",
            multi_select: true,
            options: [
              { id: "o1", label: "모바일만", description: "JS 회귀 테스트만 빠르게 실행" },
              { id: "o2", label: "전체", description: "워크스페이스 전체 검증" },
            ],
          },
          items: [],
        });
        await flush();
        const promptCard = fAudit.root.descendants().find((n) => n.dataset?.structuredPromptId === "req-1");
        assert(promptCard, "#230-8: structured pending_prompt card rendered");
        assert(promptCard.textContent.includes("·"), "#230-8: header includes separator");
        assert(promptCard.descendants().some((n) => tagOf(n) === "CODE" && n.textContent === "cargo nextest"), "#230-8: prompt body renders markdown code");
        assert(promptCard.descendants().some((n) => n.className === "chat-perm-options"), "#230-8: option buttons placed in dedicated .chat-perm-options container");
        assert(promptCard.descendants().some((n) => n.className === "chat-perm-footer"), "#230-8: submit/cancel placed in separate .chat-perm-footer row");
        assert(promptCard.textContent.includes("JS 회귀 테스트만 빠르게 실행"), "#230-8: renders option.description");
        assert.equal(fAudit.find("chat-streaming-dots").hidden, true, "#230-8: hides typing dots while pending_prompt waits for user");
        assert.equal(fAudit.find("chat-process-toggle").hidden, true, "#230-5: hides .chat-process-toggle while pending_prompt is visible");

        // Clear pending_prompt and commit final assistant item -> streaming card clears atomically
        await fAudit.poll({
          generation: "ga1",
          bound: true,
          page_start: 6,
          next_offset: 7,
          engine_mode: "structured",
          lifecycle: "at_rest",
          working: false,
          streaming_text: "",
          pending_prompt: null,
          items: [{ id: "a_final", kind: "assistant", text: "최종 응답 테이블 테스트" }],
        });
        await flush();
        assert(!fAudit.root.descendants().some((n) => n.dataset?.chatStreaming === "true"), "#229-2: streaming preview cleared atomically on final assistant item");

        // #230-2: Structured bot model picker falls back to loadBotModels() when composer_models returns empty items
        fAudit.handler = async (req) => {
          if (req.action === "bots.chat.state") {
            botStateCalls++;
            return { engine_mode: "structured", lifecycle: "at_rest", working: false };
          }
          if (req.action === "composer_models") {
            return { supported: true, items: [], engine_mode: "structured", lifecycle: "at_rest" };
          }
          if (req.action === "command_catalog") {
            return {
              supported: true,
              items: [
                { name: "clear", text: "/clear", kind: "Command", scope: "Built-in", description: "Clear the conversation and start fresh" },
                { name: "model", text: "/model", kind: "Command", scope: "Built-in", description: "Switch active model" },
                { name: "doctor", text: "/doctor", kind: "Command", scope: "Built-in", description: "Check CLI installation" },
                { name: "init", text: "/init", kind: "Command", scope: "Built-in", description: "Create a CLAUDE.md guide" },
              ],
            };
          }
          return { bound: true, agent: "claude", generation: "ga1", items: [], next_offset: 0 };
        };
        fAudit.find("composer-pill").action();
        await flush();
        assert(botModelsLoaded >= 1, "#230-2: empty composer_models falls back to loadBotModels()");
        const modelRows = fAudit.find("chat-composer-suggestions").descendants().filter((n) => String(n.className).includes("chat-model-row"));
        assert(modelRows.some((r) => r.textContent.includes("Sonnet 4.6")) && modelRows.some((r) => r.textContent.includes("Opus 4.6")), "#230-2: bot model picker displays fallback models");
        // Close model sheet
        fAudit.find("chat-model-done")?.action?.();
        await flush();

        // #230-10: Slash autocomplete includes /effort & /new, prioritizes command name over English desc (/cl excludes /doctor & /init), auto-closes on 0 matches, localizes Korean descriptions
        fAudit.input("/eff");
        await flush();
        const effOpts = fAudit.find("chat-composer-options").children.map((c) => c.textContent);
        assert(effOpts.some((s) => s.includes("/effort")), "#230-10: /effort present in slash catalog");
        fAudit.input("/cl");
        await flush();
        const clOpts = fAudit.find("chat-composer-options").children.map((c) => c.textContent);
        assert(clOpts.some((s) => s.includes("/clear")) && !clOpts.some((s) => s.includes("/doctor")) && !clOpts.some((s) => s.includes("/init")), "#230-10: /cl prioritizes command name over English description");
        assert(clOpts.some((s) => s.includes("대화를 비우고 새로 시작합니다")), "#230-10: built-in slash description localized in Korean");
        fAudit.input("/zzzz_no_match");
        await flush();
        assert.equal(fAudit.find("chat-composer-suggestions").hidden, true, "#230-10: 0 slash matches auto-closes popup");

        // #230-11 & #229-18: In-chat search bar uses compact icon buttons and wraps matched terms in <mark>
        assert.equal(typeof fAudit.openSearch, "function", "#230-1/#230-11: chat handle exposes openSearch()");
        fAudit.openSearch();
        const searchBar = fAudit.find("chat-search-bar");
        assert.equal(searchBar.hidden, false, "#230-11: openSearch reveals search bar");
        const navBtns = searchBar.descendants().filter((n) => String(n.className).includes("chat-search-nav"));
        assert.equal(navBtns.length, 3, "#230-11/#229-18: search bar has 3 compact icon nav buttons");
        const sInput = fAudit.find("chat-search-input");
        sInput.value = "테이블";
        sInput.dispatchEvent(new Event("input"));
        await flush();
        const sCount = searchBar.descendants().find((n) => String(n.className).includes("chat-search-count"));
        assert.equal(sCount?.textContent, "1 / 1", "#230-11: search matches target card");
        assert(fAudit.root.descendants().some((n) => String(n.className).includes("chat-search-active")), "#230-11: search marks matched card active");
        fAudit.closeSearch();
        assert.equal(searchBar.hidden, true, "#230-11: closeSearch hides search bar");

        // #230-16: Composer error banner is tap-to-expand with dismiss button
        const fErr = fixture({ lang: "ko", session: { id: 7, state: "Done", cwd: "/work" } });
        fErr.handler = async (req) => {
          if (req.action === "prompt") throw Object.assign(Error("Rate limit exceeded (HTTP 429) — please wait 60s before retrying"), { definitive: true });
          return { bound: true, agent: "claude", generation: "ge1", items: [], next_offset: 0 };
        };
        await flush();
        fErr.input("hi");
        fErr.submit();
        await flush();
        const stLine = fErr.find("chat-status");
        assert.equal(stLine.dataset.expandable, "true", "#230-16: error status banner is expandable");
        stLine.dispatchEvent(new Event("click"));
        assert.equal(stLine.dataset.expanded, "true", "#230-16: tapping error banner expands full message");
        const dismissBtn = stLine.descendants().find((n) => String(n.className).includes("chat-status-dismiss"));
        assert(dismissBtn && !dismissBtn.hidden, "#230-16: error banner exposes dismiss button");
        dismissBtn.action();
        assert.equal(stLine.hidden, true, "#230-16: dismiss clears error banner");
        fErr.dispose();

        // #229-11: All 7 markdown parser fixes
        const fMd = fixture({ lang: "en" });
        await flush();
        await fMd.poll({
          generation: "gmd1",
          bound: true,
          page_start: 0,
          next_offset: 1,
          items: [{
            id: "md1",
            kind: "assistant",
            text: [
              "***bold italic*** and a*b*c and [Krill](https://krill.dev)",
              "",
              "not | a | table",
              "still | plain | text",
              "",
              "ColA | ColB",
              "--- | ---",
              "v1 | v2",
              "",
              "> outer",
              "> > nested quote",
              "",
              "- item one",
              "  continued line",
            ].join("\n"),
          }],
        });
        await flush();
        const mdCard = fMd.root.descendants().find((n) => n.className === "chat-card chat-assistant");
        assert(mdCard.descendants().some((n) => tagOf(n) === "STRONG" && n.descendants().some((c) => tagOf(c) === "EM" && c.textContent === "bold italic")), "#229-11: ***bold italic*** renders <strong><em>");
        assert(!mdCard.descendants().some((n) => tagOf(n) === "EM" && n.textContent === "b"), "#229-11: a*b*c does not italicize mid-word asterisks");
        assert(mdCard.descendants().some((n) => tagOf(n) === "A" && n.className === "chat-link" && n.attrs.href === "https://krill.dev"), "#229-11: markdown link carries .chat-link class");
        const mdTables = mdCard.descendants().filter((n) => tagOf(n) === "TABLE");
        assert.equal(mdTables.length, 1, "#229-11: only pipe block with separator row becomes table; outer-pipeless GFM table parses");
        assert(mdTables[0].descendants().some((n) => tagOf(n) === "THEAD") && mdTables[0].descendants().some((n) => tagOf(n) === "TBODY"), "#229-11: table emits semantic <thead>/<tbody>");
        const quotes = mdCard.descendants().filter((n) => tagOf(n) === "BLOCKQUOTE");
        assert(quotes.length >= 2, "#229-11: recursive nested blockquote rendered");
        const listItem = mdCard.descendants().find((n) => tagOf(n) === "LI");
        assert(listItem && listItem.textContent.includes("continued line"), "#229-11: indented list continuation stays inside <li>");
        fMd.dispose();

        // #229-3, #229-4, #229-6, #229-8, #229-14, #229-17, #229-19, #229-20, #230-1, #230-14 CSS contracts
        const cssAudit = fs.readFileSync(path.join(__dirname, "../src/mobile/assets/app.css"), "utf8");
        assert(cssAudit.includes(".chat-composer-suggestions:is([data-kind=models],[data-kind=agents],[data-kind=options])"), "#229-3/v0.5.28: sheet selector matches models, agents, and options");
        assert(cssAudit.includes("#mobile-app .chat-status-row .voice-btn{width:38px;height:38px;min-width:38px;min-height:38px;"), "#230-1/#229-4: voice-btn overridden to 38x38 in composer");
        assert(cssAudit.includes(".screen:has(:not([hidden])>[data-work]) .status-dot.working{animation:none}"), "header and tab dots hold still while the transcript shows its own sign of work");
        assert(cssAudit.includes("[data-work=thinking] .chat-streaming-reasoning>summary .chat-reasoning-icon{animation:"), "the thinking mark moves only while thinking");
        assert(cssAudit.includes("@media(max-width:430px){#mobile-app .composer-leading>.chat-search-toggle{display:none}#mobile-app .composer-pill{max-width:100%;min-width:0}"), "#230-1/v0.5.28: search toggle hidden <=430px and single unified pill uses full available width");
        assert(cssAudit.includes(".voice-ctl[hidden]{display:none}"), "v0.5.28: hidden voice-ctl collapses completely");
        assert(!cssAudit.includes(".status-dot.waiting,.status-dot.blocked{"), "#230-14: .status-dot.blocked no longer inherits .waiting question-mark SVG mask");
        assert(cssAudit.includes(".chat-task-li>span{min-width:0;flex:1;overflow-wrap:anywhere}"), "#229-6: task list span wraps without overflow");
        assert(cssAudit.includes(".chat-table-wrap{width:100%;min-width:0;"), "#229-6: table wrap isolated with width:100%;min-width:0");
        assert(cssAudit.includes(".chat-user-attachments{display:flex;"), "#229-14: user attachments strip styled");
        assert(cssAudit.includes("body:is([data-screen=session],[data-screen=bots])[data-has-composer=true] #notice"), "#229-19: iOS home indicator #notice offset covers data-screen=bots");
        assert(cssAudit.includes("html.keyboard-open .chat-feed{-webkit-mask-image:"), "#229-20: keyboard-open relaxes .chat-feed top fade mask");
        assert(!cssAudit.includes("field-sizing:content"), "#230-13/#229-10: conflicting field-sizing:content removed from .chat-input");

        fAudit.dispose();
        console.log("PASS Orca-parity mobile chat audit regressions (#229-1..20 & #230-1..17)");

        // v0.5.25 chat perf, race, and UX regressions
        // 1) Immediate draft clear on send + hide floating ↕ during Sending… + restore draft on send failure
        {
          const pending = deferred();
          const fx = fixture({
            capabilities: { chat_tail: true },
            handler: async (req) => {
              if (req.action === "prompt") return pending.promise;
              return {
                generation: "g1",
                bound: true,
                agent: "claude",
                items: [
                  { id: "t1", kind: "tool_call", tool_name: "Edit", file_path: "a.js", text: "--- a/a.js\n+++ b/a.js\n@@ -1 +1 @@\n-old\n+new\n" },
                  { id: "r1", kind: "reasoning", text: "Check edit" },
                  { id: "m1", kind: "assistant", text: "Done" },
                ],
                next_offset: 3,
              };
            },
          });
          await flush();
          const summaryTxt = fx.find("chat-tool-run")?.children?.[0]?.textContent || "";
          assert(fx.find("chat-run-diff-summary")?.textContent?.includes("+1 -1"), "Part C #17: real diff summary renders (+1 -1)");
          assert.equal(
            (summaryTxt.match(/Changed 1 file/g) || []).length,
            1,
            "Part C #17: tool run summary does not duplicate Changed 1 file",
          );
          fx.input("hello send");
          fx.submit();
          assert.equal(fx.find("chat-input").value, "", "Part C #5: composer draft clears immediately on send");
          assert.equal(fx.find("chat-process-toggle").hidden, true, "Part C #5: floating ↕ hidden while Sending… is active");
          pending.reject(Error("network drop"));
          await flush();
          assert.equal(fx.find("chat-input").value, "hello send", "Part C #5: failed send restores cleared draft");
          fx.dispose();
        }
        // 2) Streaming preview preserves finalized paragraph DOM node across incremental appends
        {
          const fx = fixture({
            botSession: true,
            botId: "b-stream",
            capabilities: { chat_tail: true, bots_structured: true },
            handler: async (req) => {
              if (req.action === "bots.chat.state")
                return { bot_id: "b-stream", session_id: 7, working: true, streaming_text: "First paragraph.\n\nSecond growing", streaming_reasoning: "" };
              return { generation: "g-st", bound: true, agent: "claude", items: [], next_offset: 0 };
            },
          });
          await flush();
          const body = fx.find("chat-streaming-body");
          const firstP = body?.children?.[0]?.children?.[0] || body?.children?.[0];
          assert(firstP && firstP.textContent.includes("First paragraph."));
          fx.entry.botChatState = { ...fx.entry.botChatState, streaming_text: "First paragraph.\n\nSecond growing more tokens!" };
          fx.update();
          const afterFirstP = body?.children?.[0]?.children?.[0] || body?.children?.[0];
          assert.equal(afterFirstP, firstP, "Perf #4: finalized streaming paragraph DOM node is reused without reparsing");
          fx.dispose();
        }
        // 3) highlightCode emits real Text nodes when document.createTextNode exists
        {
          const fx = fixture();
          fx.doc.createTextNode = (t) => ({ nodeType: 3, textContent: String(t), remove() {}, parentElement: null });
          const pre = fx.ctx.el("code");
          fx.M.chat.highlightCode(fx.ctx.el, pre, "const x = 1; // plain", "js");
          assert(pre.children.some((n) => n.nodeType === 3), "Perf #9: highlightCode emits Text nodes instead of plain-text spans");
          fx.dispose();
        }
        console.log("PASS v0.5.25 chat regressions: immediate send clear + ↕ hide + fail restore, Changed 1 file dedupe, incremental streaming preview, and Text node highlighting");
      }
      // v0.5.27 Bot Item #57: Mobile PWA markdown freeze elimination, per-line code/diff caps, and backdrop text-selection pinning.
      {
        const { performance } = require("node:perf_hooks");
        const maxTagDepth = (node, tag, cur = 0) => {
          const next = node?.tag === tag ? cur + 1 : cur;
          let m = next;
          for (const c of node?.children || []) {
            if (c && typeof c === "object") m = Math.max(m, maxTagDepth(c, tag, next));
          }
          return m;
        };
        // 1) Pathological unclosed delimiters (*, _, [, (, `) x10,000 render linearly (< 200ms each)
        {
          const fx = fixture();
          fx.doc.createTextNode = (t) => ({ nodeType: 3, textContent: String(t), remove() {}, parentElement: null, descendants: () => [] });
          // Warm JIT once before timing assertions
          fx.M.chat.renderRichText(fx.ctx.el, "**warm** _up_ `code` [a](https://example.com)");
          const pathological = [
            ["stars_10k", "*".repeat(10000)],
            ["stars_prose_10k", "a " + "*".repeat(10000)],
            ["stars_unclosed_10k", "*a ".repeat(3334)],
            ["underscores_10k", "_".repeat(10000)],
            ["underscores_unclosed_10k", "_a ".repeat(3334)],
            ["links_unclosed_5k", "[a](".repeat(5000)],
            ["links_parens_10k", "[a](" + "(".repeat(10000)],
            ["brackets_nested_5k", "[".repeat(5000) + "](" + "x".repeat(5000)],
            ["backticks_10k", "`".repeat(10000)],
            ["backticks_prose_10k", "a " + "`".repeat(10000)],
          ];
          for (const [label, input] of pathological) {
            const t0 = performance.now();
            const out = fx.M.chat.renderRichText(fx.ctx.el, input);
            const dt = performance.now() - t0;
            assert(out && out.children.length > 0, `${label}: rendered output present`);
            assert(dt < 200, `${label}: expected < 200ms, got ${dt.toFixed(2)}ms`);
          }
          fx.dispose();
        }
        // 2) 600-row table cap (100 rows + "+500 more rows"), 50-deep blockquote/list cap (<= 8), and 64 KiB markdown input cap
        {
          const fx = fixture();
          const t0 = performance.now();
          const tableMd = "| Col A | Col B |\n| --- | --- |\n" + "| cell1 | cell2 |\n".repeat(600);
          const tableWrap = fx.M.chat.renderRichText(fx.ctx.el, tableMd);
          const tableDt = performance.now() - t0;
          assert(tableDt < 200, `600-row table expected < 200ms, got ${tableDt.toFixed(2)}ms`);
          const tbody = tableWrap.descendants().find((n) => n.tag === "tbody");
          assert(tbody, "600-row table renders tbody");
          assert.equal(tbody.children.length, 101, "600-row table capped at 100 data rows + 1 notice row");
          const noticeRow = tbody.children[100];
          assert.equal(noticeRow.className, "chat-table-truncated");
          assert.equal(noticeRow.children[0].textContent, "+500 more rows");
          assert.equal(noticeRow.children[0].attrs.colspan, "2");

          const quote50 = fx.M.chat.renderRichText(fx.ctx.el, "> ".repeat(50) + "deep quote");
          assert.equal(maxTagDepth(quote50, "blockquote"), 8, "50-deep blockquote capped cleanly at depth 8");
          assert(quote50.textContent.includes("deep quote"), "50-deep blockquote preserves inner text");

          const list50 = fx.M.chat.renderRichText(
            fx.ctx.el,
            Array.from({ length: 50 }, (_, idx) => "  ".repeat(idx) + `- item ${idx}`).join("\n"),
          );
          assert.equal(maxTagDepth(list50, "ul"), 8, "50-deep list capped cleanly at depth 8");
          assert(list50.textContent.includes("item 49"), "50-deep list preserves deepest item text");

          const hugeMd = ("Paragraph **bold** with `code`.\n\n").repeat(3000);
          const hugeWrap = fx.M.chat.renderRichText(fx.ctx.el, hugeMd);
          assert(hugeWrap.descendants().some((n) => String(n.className || "").includes("chat-md-truncated")), "64 KiB+ markdown appends muted truncation notice");
          assert(hugeWrap.descendants().some((n) => String(n.className || "").includes("chat-md-plain-tail")), "64 KiB+ markdown preserves tail as plain text");
          fx.dispose();
        }
        // 3) streamSplitIndex splits a 20 KiB single-paragraph stream without blank lines monotonically & preserves fixed DOM
        {
          const fx = fixture({
            botSession: true,
            botId: "b-long-stream",
            capabilities: { chat_tail: true, bots_structured: true },
            handler: async (req) => {
              if (req.action === "bots.chat.state") {
                return { bot_id: "b-long-stream", session_id: 7, working: true, streaming_text: "word ".repeat(4100), streaming_reasoning: "" };
              }
              return { generation: "g-ls", bound: true, agent: "claude", items: [], next_offset: 0 };
            },
          });
          await flush();
          const p20k = "word ".repeat(4100);
          const split1 = fx.M.chat.streamSplitIndex(p20k);
          assert(split1 > 16000 && split1 < p20k.length, `20 KiB single-paragraph stream splits near tail (got ${split1}/${p20k.length})`);
          assert(p20k.length - split1 <= 4096, "tail after split stays <= 4096 chars");
          const split2 = fx.M.chat.streamSplitIndex(p20k + "extra token");
          assert.equal(split2, split1, "checkpoint split stays monotonic across small streaming appends");

          const list20k = "- list item entry\n".repeat(1200);
          const listSplit = fx.M.chat.streamSplitIndex(list20k);
          assert(listSplit > 16000 && listSplit < list20k.length, "20 KiB single-newline list splits without blank lines");
          assert.equal(list20k[listSplit - 1], "\n", "newline-bearing block splits cleanly on newline boundary");

          const body = fx.find("chat-streaming-body");
          const fixedNode0 = body?.children?.[0]?.children?.[0];
          assert(fixedNode0, "20 KiB single-paragraph stream commits fixed prefix DOM node");
          fx.entry.botChatState = { ...fx.entry.botChatState, streaming_text: p20k + "more tokens" };
          fx.update();
          assert.equal(body?.children?.[0]?.children?.[0], fixedNode0, "subsequent streaming tick reuses finalized prefix DOM node without rebuilding from byte 0");
          fx.dispose();
        }
        // 4) 50 KiB single-line code/diff block + mixed per-line >2048 cap skip regex highlight cleanly (< 20ms)
        {
          const fx = fixture();
          fx.doc.createTextNode = (t) => ({ nodeType: 3, textContent: String(t), remove() {}, parentElement: null, descendants: () => [] });
          const code50k = "const minified = '" + "a".repeat(50 * 1024) + "';";
          const codeEl = fx.ctx.el("code");
          const t0 = performance.now();
          fx.M.chat.highlightCode(fx.ctx.el, codeEl, code50k, "js");
          const dt50 = performance.now() - t0;
          assert(dt50 < 20, `50 KiB single-line highlightCode expected < 20ms, got ${dt50.toFixed(2)}ms`);
          assert.equal(codeEl.children.length, 0, "50 KiB single-line code skips regex span creation");

          const mixedCode = `const ok = 1;\nconst longLine = "${"b".repeat(3000)}";\nreturn ok;`;
          const mixedEl = fx.ctx.el("code");
          const t1 = performance.now();
          fx.M.chat.highlightCode(fx.ctx.el, mixedEl, mixedCode, "js");
          const dtMix = performance.now() - t1;
          assert(dtMix < 20, `mixed >2048-char line highlightCode expected < 20ms, got ${dtMix.toFixed(2)}ms`);
          assert(mixedEl.children.some((n) => n.className === "tok-kw" && n.textContent === "const"), "normal lines before long line stay highlighted");
          assert(mixedEl.children.some((n) => n.className === "tok-kw" && n.textContent === "return"), "normal lines after long line stay highlighted");
          assert(mixedEl.children.some((n) => n.nodeType === 3 && n.textContent.includes("b".repeat(3000))), ">2048-char line bypasses regex tokenizing as plain text");
          assert(!mixedEl.children.some((n) => n.className === "tok-str" && n.textContent.includes("b".repeat(1000))), ">2048-char line creates zero tok-str spans");

          const diffCode = "@@ -1,1 +1,1 @@\n+" + "z".repeat(10000);
          const diffEl = fx.ctx.el("code");
          fx.M.chat.highlightCode(fx.ctx.el, diffEl, diffCode, "diff");
          assert.equal(diffEl.children[1].dataset.truncated, "true", "chat diff block truncates oversized >4096-char diff lines");
          assert(diffEl.children[1].textContent.includes("chars truncated"), "chat diff block appends clean truncation indicator");
          fx.dispose();
        }
        // 5) Backdrop pointerdown inside modelDialog / suggestions / actionsDialog + click on backdrop does NOT dismiss; genuine backdrop click DOES dismiss
        {
          let selectionText = "";
          const mockWindow = { getSelection: () => ({ toString: () => selectionText }) };
          const fireWithTarget = (receiver, type, target) => {
            const ev = new Event(type, { bubbles: true, cancelable: true });
            Object.defineProperty(ev, "target", { value: target });
            receiver.dispatchEvent(ev);
          };
          const fx = fixture({
            window: mockWindow,
            capabilities: { chat_tail: true, chat_composer: true, composer_models: true },
            handler: async (req) => {
              if (req.action === "chat_poll") {
                return {
                  bound: true,
                  generation: "g-bd",
                  agent: "claude",
                  next_offset: 1,
                  items: [{ id: "m1", kind: "assistant", text: "Selectable response text" }],
                };
              }
              if (req.action === "chat_composer") {
                return { agent: "claude", supported: true, model: "sonnet" };
              }
              if (req.action === "composer_models") {
                return {
                  supported: true,
                  current: "sonnet",
                  items: [
                    { id: "sonnet", label: "Sonnet" },
                    { id: "opus", label: "Opus" },
                  ],
                };
              }
              return { ok: true };
            },
          });
          await flush();
          // (a) modelDialog & suggestions backdrop guard
          fx.find("composer-pill").action();
          await flush();
          const suggestions = fx.find("chat-composer-suggestions");
          const modelDialog = suggestions.descendants().find((n) => n.tag === "dialog");
          const innerChoice = modelDialog.descendants().find((n) => n !== modelDialog);
          assert(modelDialog && innerChoice && suggestions.hidden === false, "modelDialog opened for backdrop test");

          // Drag from inside modelDialog onto backdrop -> stays open
          fireWithTarget(modelDialog, "pointerdown", innerChoice);
          fireWithTarget(modelDialog, "click", modelDialog);
          assert.equal(suggestions.hidden, false, "pointerdown inside modelDialog + click on backdrop must NOT dismiss");

          // Drag from inside suggestions onto backdrop -> stays open
          fireWithTarget(suggestions, "pointerdown", innerChoice);
          fireWithTarget(suggestions, "click", suggestions);
          assert.equal(suggestions.hidden, false, "pointerdown inside suggestions + click on backdrop must NOT dismiss");

          // Active text selection change during click on backdrop -> stays open
          selectionText = "";
          fireWithTarget(modelDialog, "pointerdown", modelDialog);
          selectionText = "selected model text";
          fireWithTarget(modelDialog, "click", modelDialog);
          assert.equal(suggestions.hidden, false, "selection created during backdrop gesture must NOT dismiss modelDialog");
          selectionText = "";

          // Genuine pointerdown + click on modelDialog backdrop -> closes
          fireWithTarget(modelDialog, "pointerdown", modelDialog);
          fireWithTarget(modelDialog, "click", modelDialog);
          assert.equal(suggestions.hidden, true, "genuine pointerdown+click on modelDialog backdrop dismisses");

          // Re-open and verify genuine pointerdown + click on suggestions backdrop -> closes
          fx.find("composer-pill").action();
          await flush();
          assert.equal(suggestions.hidden, false);
          fireWithTarget(suggestions, "pointerdown", suggestions);
          fireWithTarget(suggestions, "click", suggestions);
          assert.equal(suggestions.hidden, true, "genuine pointerdown+click on suggestions backdrop dismisses");

          // (b) actionsDialog backdrop guard
          const moreBtn = fx.root.descendants().find((n) => n.className === "icon-button chat-msg-more");
          assert(moreBtn, "message actions trigger present");
          moreBtn.action();
          const actionsDialog = fx.find("chat-actions-sheet");
          const innerAction = actionsDialog.descendants().find((n) => n !== actionsDialog);
          assert.equal(actionsDialog.open, true, "actionsDialog opened");

          // Drag from inside actionsDialog onto backdrop -> stays open
          fireWithTarget(actionsDialog, "pointerdown", innerAction);
          fireWithTarget(actionsDialog, "click", actionsDialog);
          assert.equal(actionsDialog.open, true, "pointerdown inside actionsDialog + click on backdrop must NOT dismiss");

          // Active text selection change -> stays open
          selectionText = "";
          fireWithTarget(actionsDialog, "pointerdown", actionsDialog);
          selectionText = "selected action text";
          fireWithTarget(actionsDialog, "click", actionsDialog);
          assert.equal(actionsDialog.open, true, "selection change during backdrop gesture must NOT dismiss actionsDialog");
          selectionText = "";

          // Genuine pointerdown + click on actionsDialog backdrop -> closes
          fireWithTarget(actionsDialog, "pointerdown", actionsDialog);
          fireWithTarget(actionsDialog, "click", actionsDialog);
          assert.equal(actionsDialog.open, false, "genuine pointerdown+click on actionsDialog backdrop dismisses");
          fx.dispose();
        }
        console.log("PASS v0.5.27 Bot Item #57 mobile chat regressions: linear markdown (<20ms), table/depth/64KB caps, single-paragraph stream split, per-line code/diff caps, backdrop selection pinning");
      }

      // v0.5.28 Bot Item #58: Orca-style single unified composer pill + Chat options drill-down sheet
      {
        // (1) Structured bot: single unified pill (no separate agentBtn), Chat options home (ko i18n), in-place Agent/Model drill-down + Back, inline Effort, staged switch on pill
        let activeAgent = "claude",
          activeModel = "sonnet",
          activeEffort = "medium",
          stagedSwitch = null;
        const makeAgentIcon = (id, helpers) => {
          const iconEl = helpers.el("span", "", `agent-icon ${id || ""}`.trim());
          iconEl.dataset.agent = id || "";
          return iconEl;
        };
        const fxBot = fixture({
          lang: "ko",
          botSession: true,
          botId: "b-unified",
          agentIcon: makeAgentIcon,
          capabilities: { bots_structured: true, chat_composer: true, composer_models: true, chat_tail: true },
          getBotSession: () => ({
            session_id: 7,
            bot_id: "b-unified",
            live: true,
            working: false,
            engine_mode: "structured",
            lifecycle: "live",
            active_agent_id: activeAgent,
          }),
          getBotAgents: () => [
            { id: "claude", name: "Claude Code" },
            { id: "codex", name: "Codex" },
            { id: "agy", name: "Antigravity" },
          ],
          handler: async (req) => {
            if (req.action === "bots.chat.state") {
              return {
                bot_id: "b-unified",
                session_id: 7,
                engine_mode: "structured",
                lifecycle: "live",
                active_agent_id: activeAgent,
                working: false,
                staged_switch: stagedSwitch,
              };
            }
            if (req.action === "chat_composer") {
              return {
                agent: activeAgent,
                supported: true,
                model: activeModel,
                model_label: activeModel === "opus" ? "Opus 4.6" : "Sonnet 4.6",
                effort: activeEffort,
                effort_supported: true,
                efforts: ["low", "medium", "high"],
                models: [
                  { id: "sonnet", label: "Sonnet 4.6", efforts: ["low", "medium", "high"] },
                  { id: "opus", label: "Opus 4.6", efforts: ["low", "medium", "high"] },
                ],
              };
            }
            if (req.action === "composer_models") {
              return {
                supported: true,
                current: activeModel,
                items: [
                  { id: "sonnet", label: "Sonnet 4.6", efforts: ["low", "medium", "high"] },
                  { id: "opus", label: "Opus 4.6", efforts: ["low", "medium", "high"] },
                ],
              };
            }
            if (req.action === "set_model") {
              activeModel = req.model;
              if (req.effort) activeEffort = req.effort;
              return { applied: true, model: activeModel, label: activeModel === "opus" ? "Opus 4.6" : "Sonnet 4.6", effort: activeEffort };
            }
            if (req.action === "set_effort") {
              activeEffort = req.effort;
              return { applied: true, effort: activeEffort };
            }
            if (req.action === "bots.chat.switch_agent") {
              if (req.target_agent_id === "agy") {
                stagedSwitch = { agent_id: "agy", model: null, effort: null };
                return { ok: true, staged: true, staged_switch: stagedSwitch };
              }
              activeAgent = req.target_agent_id;
              stagedSwitch = null;
              return { ok: true, active_agent_id: activeAgent, engine_mode: "structured", lifecycle: "at_rest" };
            }
            if (req.action === "chat_poll") {
              return { generation: "g-u", agent: activeAgent, bound: true, page_start: 0, next_offset: 0, items: [] };
            }
            return {};
          },
        });
        await flush();

        // Only ONE visible model/provider pill in .composer-leading; no separate composer-agent-pill
        const leading = fxBot.find("composer-leading");
        assert(leading, "composer-leading present");
        const visiblePills = leading.children.filter((c) => !c.hidden && String(c.className || "").includes("composer-pill"));
        assert.equal(visiblePills.length, 1, "structured bot leading bar shows ONLY 1 unified pill");
        assert(!fxBot.find("composer-agent-pill"), "separate composer-agent-pill removed from composer bar");
        const pill = visiblePills[0];
        assert.equal(pill.hidden, false);
        assert.equal(fxBot.find("composer-pill-agent-icon").hidden, false, "unified pill renders provider icon for structured bot");
        assert.equal(fxBot.find("composer-pill-agent-icon").children[0]?.dataset?.agent, "claude", "unified pill shows current provider icon");
        assert.equal(fxBot.find("composer-model-name").textContent, "Sonnet 4.6");
        assert.equal(fxBot.find("composer-model-effort").hidden, false);

        // Tapping unified pill opens Chat options home ("채팅 옵션") with Agent, Model, and inline Effort
        pill.action();
        await flush();
        const suggestions = fxBot.find("chat-composer-suggestions");
        const modelDialog = fxBot.find("chat-model-sheet");
        assert.equal(suggestions.hidden, false);
        assert.equal(suggestions.dataset.kind, "options", "structured bot pill opens Chat options home");
        assert(modelDialog && modelDialog.parentElement === suggestions, "modelDialog mounts inside suggestions for Chat options");
        let dialogCloses = 0;
        modelDialog.open = true;
        modelDialog.showModal = () => { modelDialog.open = true; };
        modelDialog.close = () => { dialogCloses++; modelDialog.open = false; };
        assert.equal(fxBot.find("chat-model-title").textContent, "채팅 옵션", "Chat options title localized in Korean");
        const agentNavRow = suggestions.descendants().find((n) => n.dataset?.optionRow === "agent");
        const modelNavRow = suggestions.descendants().find((n) => n.dataset?.optionRow === "model");
        assert(agentNavRow && agentNavRow.textContent.includes("에이전트") && agentNavRow.textContent.includes("Claude Code"), "Agent row displays label + current provider");
        assert(modelNavRow && modelNavRow.textContent.includes("모델") && modelNavRow.textContent.includes("Sonnet 4.6"), "Model row displays label + current model");
        const inlineEffortOpts = suggestions.descendants().filter((n) => String(n.className || "").includes("chat-effort-option"));
        assert.equal(inlineEffortOpts.length, 3, "Chat options home renders inline Effort options when available");

        // Drill down to Agent picker in-place -> verify Back button returns in-place to Chat options without closing dialog
        agentNavRow.click();
        await flush();
        assert.equal(suggestions.dataset.kind, "agents", "tapping Agent row drills down to agents page");
        assert.equal(modelDialog.open, true, "dialog stays open during in-place drill-down");
        assert.equal(dialogCloses, 0, "in-place drill-down does not close/reopen dialog");
        const backFromAgents = suggestions.descendants().find((n) => n.dataset?.sheetBack === "true");
        assert(backFromAgents && backFromAgents.textContent.includes("뒤로"), "agents drill-down shows Back button");
        backFromAgents.action();
        await flush();
        assert.equal(suggestions.dataset.kind, "options", "Back returns in-place to Chat options home");
        assert.equal(modelDialog.open, true, "dialog stays open on Back");
        assert.equal(dialogCloses, 0, "Back returns in-place without closing dialog");

        // Drill down to Model picker in-place -> switch model -> Back returns to Chat options showing updated model
        suggestions.descendants().find((n) => n.dataset?.optionRow === "model").click();
        await flush();
        assert.equal(suggestions.dataset.kind, "models", "tapping Model row drills down to models page");
        assert(suggestions.descendants().some((n) => n.dataset?.sheetBack === "true"), "models drill-down shows Back button");
        const opusRow = suggestions.descendants().find((n) => n.attrs?.role === "option" && n.textContent.includes("Opus 4.6"));
        assert(opusRow, "Opus 4.6 listed in Model drill-down");
        opusRow.click();
        await flush();
        assert(fxBot.calls.some((c) => c.action === "set_model" && c.model === "opus"), "selecting model invokes set_model");
        assert.equal(fxBot.find("composer-model-name").textContent, "Opus 4.6", "unified pill updates to Opus 4.6");
        const backFromModels = suggestions.descendants().find((n) => n.dataset?.sheetBack === "true");
        assert(backFromModels, "Back button stays present after picking model");
        backFromModels.action();
        await flush();
        assert.equal(suggestions.dataset.kind, "options");
        assert(suggestions.descendants().find((n) => n.dataset?.optionRow === "model").textContent.includes("Opus 4.6"), "Chat options home reflects updated model");

        // Change Effort directly inline from Chat options home (ko i18n: "High" -> "높음")
        const highEffortOpt = suggestions.descendants().find((n) => String(n.className || "").includes("chat-effort-option") && n.textContent.includes("높음"));
        assert(highEffortOpt, "High (높음) effort option available inline in Chat options");
        highEffortOpt.click();
        await flush();
        assert(fxBot.calls.some((c) => c.action === "set_effort" && c.effort === "high"), "inline effort selection invokes set_effort");
        assert.equal(suggestions.hidden, true, "inline effort selection closes Chat options sheet");
        assert.equal(fxBot.find("composer-model-effort").dataset.effort, "high", "unified pill reflects high effort");

        // Staged agent switch reflects target agent on unified pill with data-staged="true"
        pill.action();
        await flush();
        suggestions.descendants().find((n) => n.dataset?.optionRow === "agent").click();
        await flush();
        suggestions.descendants().find((n) => n.attrs?.role === "option" && n.textContent.includes("Antigravity")).click();
        await flush();
        assert.equal(pill.dataset.staged, "true", "staged agent switch marks unified pill data-staged=true");
        assert.equal(fxBot.find("composer-pill-agent-icon").children[0]?.dataset?.agent, "agy", "staged agent switch updates unified pill provider icon to target agent");
        assert.equal(fxBot.find("composer-model-name").textContent, "Antigravity", "staged agent switch displays target agent on unified pill");
        assert.equal(fxBot.find("chat-staged-badge").hidden, false, "staged badge also shown for next turn");

        // Immediate agent switch clears staged state and switches cleanly
        pill.action();
        await flush();
        suggestions.descendants().find((n) => n.dataset?.optionRow === "agent").click();
        await flush();
        suggestions.descendants().find((n) => n.attrs?.role === "option" && n.textContent.includes("Codex")).click();
        await flush();
        assert(fxBot.calls.some((c) => c.action === "bots.chat.switch_agent" && c.target_agent_id === "codex"), "agent switch calls bots.chat.switch_agent");
        assert.equal(pill.dataset.staged, undefined, "committed agent switch clears data-staged");
        assert.equal(fxBot.find("composer-pill-agent-icon").children[0]?.dataset?.agent, "codex", "committed agent switch updates unified pill icon to Codex");
        fxBot.dispose();

        // (2) Non-bot ordinary session: unified pill has no provider icon and opens Model sheet directly (zero extra tap, no Back button)
        const fxPlain = fixture({
          agentIcon: makeAgentIcon,
          capabilities: { chat_composer: true, composer_models: true, chat_tail: true },
          handler: async (req) => {
            if (req.action === "chat_composer") {
              return { agent: "claude", supported: true, model: "sonnet", model_label: "Sonnet 4.6", effort: "high", effort_supported: true, efforts: ["low", "high"] };
            }
            if (req.action === "composer_models") {
              return { supported: true, current: "sonnet", items: [{ id: "sonnet", label: "Sonnet 4.6", efforts: ["low", "high"] }] };
            }
            return { generation: "g-p", agent: "claude", bound: true, page_start: 0, next_offset: 0, items: [] };
          },
        });
        await flush();
        assert.equal(fxPlain.find("composer-pill-agent-icon").hidden, true, "non-bot session hides agent icon on composer pill");
        assert(!fxPlain.find("composer-agent-pill"), "non-bot session has no separate composer-agent-pill");
        fxPlain.find("composer-pill").action();
        await flush();
        assert.equal(fxPlain.find("chat-composer-suggestions").dataset.kind, "models", "non-bot session opens Model sheet directly without Chat options hop");
        assert(!fxPlain.find("chat-composer-suggestions").descendants().some((n) => n.dataset?.sheetBack === "true"), "direct Model sheet renders no Back button");
        fxPlain.dispose();

        console.log("PASS v0.5.28 Bot Item #58 mobile chat regressions: single unified pill, Chat options drill-down (Agent/Model/Effort + Back + ko i18n), staged pill state, direct Model sheet for non-bot");
      }

      // v0.5.29 Bot Item #59: Korean thinking translation rendering, "원문 보기 / 번역 보기" toggle, WorkRun thought preview, and live streaming_reasoning_translated
      {
        // (1) Standalone reasoning item with translated_text: Korean headline + body by default, toggle 원문 보기 <-> 번역 보기, plus late translated_text reconciliation
        let pollItems = [
          {
            id: "tr-1",
            kind: "reasoning",
            status: "completed",
            text: "Checking build configuration\nInspecting Cargo.toml and workspace members.",
            translated_text: "빌드 설정을 확인하는 중\nCargo.toml과 워크스페이스 구성을 점검합니다.",
          },
          { id: "tr-a1", kind: "assistant", text: "설정을 확인했습니다." },
          {
            id: "tr-late",
            kind: "reasoning",
            status: "completed",
            text: "Analyzing test failures\nChecking assertion line 42.",
          },
        ];
        const fxTr = fixture({
          lang: "ko",
          handler: async (req) => {
            if (req.action === "chat_poll") {
              return {
                generation: "g-tr",
                agent: "claude",
                bound: true,
                page_start: 0,
                next_offset: pollItems.length,
                items: pollItems,
              };
            }
            return {};
          },
        });
        await flush();

        const feed = fxTr.find("chat-feed");
        const reasonCards = feed.children.filter((c) => c.className === "chat-card chat-reasoning");
        assert.equal(reasonCards.length, 2, "two standalone reasoning cards separated by assistant reply");

        // Card 1: translated_text present -> Korean headline by default, lazy body closed
        const d1 = reasonCards[0].children[0];
        assert.equal(d1.className, "chat-reasoning");
        assert.equal(d1.children.length, 1, "closed reasoning remains lazy");
        const h1 = d1.descendants().find((n) => n.className === "chat-reasoning-headline");
        assert.equal(h1.textContent, "빌드 설정을 확인하는 중", "summary headline shows Korean translated first line by default");

        // Expand card 1 -> Korean body + "원문 보기" button
        d1.open = true;
        d1.dispatchEvent(new Event("toggle"));
        const body1 = d1.descendants().find((n) => n.className === "chat-reasoning-body");
        assert(body1, "expanded reasoning renders body");
        assert(body1.textContent.includes("Cargo.toml과 워크스페이스 구성을 점검합니다."), "expanded body displays Korean translation by default");
        const origBtn1 = body1.descendants().find((n) => n.className === "chat-reasoning-orig-btn");
        assert(origBtn1, "reasoning with translated_text renders chat-reasoning-orig-btn");
        assert.equal(origBtn1.textContent, "원문 보기", "button starts as 원문 보기");
        assert.equal(origBtn1.attrs["aria-pressed"], "false");

        // Click "원문 보기" -> original English headline & body, label becomes "번역 보기"
        origBtn1.click();
        assert.equal(h1.textContent, "Checking build configuration", "toggling to original updates summary headline in-place");
        assert(body1.textContent.includes("Inspecting Cargo.toml and workspace members."), "toggling to original updates body text in-place");
        assert(!body1.textContent.includes("워크스페이스 구성을 점검"), "translated text replaced when showing original");
        assert.equal(origBtn1.textContent, "번역 보기", "button label switches to 번역 보기");
        assert.equal(origBtn1.attrs["aria-pressed"], "true");

        // Click "번역 보기" -> restores Korean headline & body, label returns to "원문 보기"
        origBtn1.click();
        assert.equal(h1.textContent, "빌드 설정을 확인하는 중", "clicking 번역 보기 restores Korean headline");
        assert(body1.textContent.includes("Cargo.toml과 워크스페이스 구성을 점검합니다."), "clicking 번역 보기 restores Korean body");
        assert.equal(origBtn1.textContent, "원문 보기", "button label returns to 원문 보기");
        assert.equal(origBtn1.attrs["aria-pressed"], "false");

        // Card 2: initially untranslated -> fallback headline "생각", no orig button; late poll with translated_text upgrades in-place preserving open state
        const d2 = reasonCards[1].children[0];
        assert.equal(d2.descendants().find((n) => n.className === "chat-reasoning-headline").textContent, "생각");
        d2.open = true;
        d2.dispatchEvent(new Event("toggle"));
        assert(!d2.descendants().some((n) => n.className === "chat-reasoning-orig-btn"), "untranslated reasoning omits orig toggle button");
        assert(d2.textContent.includes("Checking assertion line 42."));

        pollItems = [
          pollItems[0],
          pollItems[1],
          {
            ...pollItems[2],
            translated_text: "테스트 실패 원인 분석 중\n42번 줄 단언문을 확인합니다.",
          },
        ];
        await fxTr.poll({
          generation: "g-tr",
          agent: "claude",
          bound: true,
          page_start: 0,
          next_offset: pollItems.length,
          items: pollItems,
        });
        const d2Up = reasonCards[1].children[0];
        assert.equal(d2Up.open, true, "reconciled translated reasoning preserves expanded state");
        assert.equal(d2Up.descendants().find((n) => n.className === "chat-reasoning-headline").textContent, "테스트 실패 원인 분석 중");
        assert(d2Up.textContent.includes("42번 줄 단언문을 확인합니다."), "late translated_text updates expanded body");
        assert.equal(d2Up.descendants().find((n) => n.className === "chat-reasoning-orig-btn")?.textContent, "원문 보기");
        fxTr.dispose();

        // (2) WorkRun collapsed thought preview uses translated_text and updates when user toggles original
        const fxRun = fixture({ lang: "ko" });
        await flush();
        await fxRun.poll({
          generation: "g-run",
          bound: true,
          page_start: 0,
          next_offset: 2,
          items: [
            {
              id: "wr1",
              kind: "reasoning",
              text: "First hypothesis check\nDetails 1",
              translated_text: "첫 번째 가설 점검\n세부 내용 1",
            },
            {
              id: "wr2",
              kind: "reasoning",
              text: "Second boundary check\nDetails 2",
              translated_text: "두 번째 경계 조건 확인\n세부 내용 2",
            },
          ],
        });
        const runEl = fxRun.find("chat-tool-run");
        assert(runEl, "contiguous translated reasoning items coalesce into a WorkRun");
        assert.equal(runEl.open, false);
        assert.equal(
          runEl.children[0].textContent,
          "생각 2회 · 두 번째 경계 조건 확인",
          "collapsed WorkRun thought summary uses translated_text",
        );
        // Toggle 2nd reasoning inside WorkRun to original -> WorkRun summary updates to English, then back to Korean
        runEl.open = true;
        runEl.dispatchEvent(new Event("toggle"));
        const innerCards = runEl.children[1].children.filter((c) => c.className === "chat-card chat-reasoning");
        assert.equal(innerCards.length, 2);
        const innerD2 = innerCards[1].children[0];
        innerD2.open = true;
        innerD2.dispatchEvent(new Event("toggle"));
        const innerBtn2 = innerD2.descendants().find((n) => n.className === "chat-reasoning-orig-btn");
        assert.equal(innerBtn2?.textContent, "원문 보기");
        innerBtn2.click();
        assert.equal(
          runEl.children[0].textContent,
          "생각 2회 · Second boundary check",
          "WorkRun summary updates to original when inner thought toggled to original",
        );
        innerBtn2.click();
        assert.equal(
          runEl.children[0].textContent,
          "생각 2회 · 두 번째 경계 조건 확인",
          "WorkRun summary restores Korean when toggled back to translation",
        );
        fxRun.dispose();

        // (3) Live streaming_reasoning with streaming_reasoning_translated: Korean by default, toggles 원문 보기 <-> 번역 보기, preserves across inline push updates, resets after turn ends
        let liveState = {
          bot_id: "b-think",
          session_id: 7,
          engine_mode: "structured",
          lifecycle: "live",
          active_agent_id: "claude",
          working: true,
          streaming_reasoning: "Inspecting daemon translator queue",
          streaming_reasoning_translated: "데몬 번역기 큐를 점검하는 중",
          streaming_text: "",
        };
        const fxLive = fixture({
          lang: "ko",
          botSession: true,
          botId: "b-think",
          capabilities: { bots_structured: true, chat_push: true },
          handler: async (req) => {
            if (req.action === "bots.chat.state") return structuredClone(liveState);
            if (req.action === "chat_poll") {
              return {
                generation: "g-live-tr",
                agent: "claude",
                bound: true,
                page_start: 0,
                next_offset: 1,
                items: [{ id: "u1", kind: "user", text: "상태 확인해줘" }],
              };
            }
            return {};
          },
        });
        await flush();

        const preview = fxLive.find("chat-card chat-assistant chat-streaming-preview");
        assert(preview, "live streaming preview card renders");
        const liveReason = preview.descendants().find((n) => String(n.className || "").split(/\s+/).includes("chat-streaming-reasoning"));
        const liveSummary = preview.descendants().find((n) => n.className === "chat-reasoning-summary");
        const liveHeadline = preview.descendants().find((n) => n.className === "chat-reasoning-headline");
        const liveCaret = preview.descendants().find((n) => n.className === "chat-reasoning-caret");
        const liveText = preview.descendants().find((n) => n.className === "chat-streaming-reasoning-text");
        const liveBtn = preview.descendants().find((n) => n.className === "chat-reasoning-orig-btn");
        assert(liveReason && !liveReason.hidden, "streaming reasoning block visible");
        assert.equal(liveReason.tag, "details", "streaming reasoning uses collapsible <details>");
        assert.equal(liveReason.open, false, "streaming reasoning starts collapsed by default");
        assert(liveSummary && liveCaret, "streaming reasoning renders summary and caret");
        assert.equal(liveHeadline?.textContent, "생각하는 중", "streaming reasoning summary shows Korean Thinking label");

        // Expand live streaming reasoning -> reveals Korean translation and 원문 보기 button
        liveReason.open = true;
        liveReason.dispatchEvent(new Event("toggle"));
        assert.equal(liveReason.open, true, "streaming reasoning expands on toggle");
        assert.equal(liveText.textContent, "데몬 번역기 큐를 점검하는 중", "live streaming reasoning shows Korean translation by default");
        assert(liveBtn && !liveBtn.parentElement.hidden, "live streaming reasoning shows toggle button when translated");
        assert.equal(liveBtn.textContent, "원문 보기");
        assert.equal(liveBtn.attrs["aria-pressed"], "false");

        // Toggle live streaming reasoning to original English without collapsing <details>
        let origClickPrevented = false;
        let origClickStopped = false;
        liveBtn.action({
          preventDefault() { origClickPrevented = true; },
          stopPropagation() { origClickStopped = true; },
        });
        assert.equal(origClickPrevented, true, "orig button calls preventDefault to avoid toggling <details>");
        assert.equal(origClickStopped, true, "orig button calls stopPropagation to avoid toggling <details>");
        assert.equal(liveReason.open, true, "clicking orig button keeps streaming reasoning expanded");
        assert.equal(liveText.textContent, "Inspecting daemon translator queue", "live streaming reasoning switches to original English");
        assert.equal(liveBtn.textContent, "번역 보기");
        assert.equal(liveBtn.attrs["aria-pressed"], "true");

        // Inline chat_poll push updates streaming_reasoning + streaming_reasoning_translated while preserving expanded & original state
        const flushStreamThrottle = () => {
          for (const [k, fn] of [...fxLive.timers]) {
            if (fn.ms <= 60) {
              fxLive.timers.delete(k);
              fn();
            }
          }
        };
        await fxLive.poll({
          generation: "g-live-tr",
          agent: "claude",
          bound: true,
          page_start: 1,
          next_offset: 1,
          items: [],
          working: true,
          streaming_reasoning: "Inspecting daemon translator queue\nChecking paragraph flush",
          streaming_reasoning_translated: "데몬 번역기 큐를 점검하는 중\n문단 플러시 로직 확인",
        });
        flushStreamThrottle();
        assert.equal(liveReason.open, true, "inline push preserves expanded state during active stream");
        assert.equal(
          liveText.textContent,
          "Inspecting daemon translator queue\nChecking paragraph flush",
          "inline push preserves user's 원문 보기 selection during active stream",
        );

        // Toggle back to Korean translation -> shows updated translated paragraphs and stays expanded
        liveBtn.click();
        assert.equal(liveReason.open, true, "toggling back to 번역 보기 keeps streaming reasoning expanded");
        assert.equal(
          liveText.textContent,
          "데몬 번역기 큐를 점검하는 중\n문단 플러시 로직 확인",
          "toggling back to 번역 보기 renders updated Korean streaming translation",
        );
        assert.equal(liveBtn.textContent, "원문 보기");

        // Can collapse again mid-stream and stays collapsed across subsequent updates
        liveReason.open = false;
        liveReason.dispatchEvent(new Event("toggle"));
        assert.equal(liveReason.open, false, "streaming reasoning can be collapsed mid-stream");
        await fxLive.poll({
          generation: "g-live-tr",
          agent: "claude",
          bound: true,
          page_start: 1,
          next_offset: 1,
          items: [],
          working: true,
          streaming_reasoning: "Inspecting daemon translator queue\nChecking paragraph flush\nDone scanning",
          streaming_reasoning_translated: "데몬 번역기 큐를 점검하는 중\n문단 플러시 로직 확인\n스캔 완료",
        });
        flushStreamThrottle();
        assert.equal(liveReason.open, false, "inline push preserves collapsed state mid-stream");

        // Re-expand and toggle original, then end turn -> both open and __live__ original state reset
        liveReason.open = true;
        liveReason.dispatchEvent(new Event("toggle"));
        liveBtn.click();
        assert.equal(liveBtn.attrs["aria-pressed"], "true");
        await fxLive.poll({
          generation: "g-live-tr",
          agent: "claude",
          bound: true,
          page_start: 1,
          next_offset: 2,
          items: [{ id: "a-done", kind: "assistant", text: "확인 완료했습니다." }],
          working: false,
        });
        assert(!fxLive.find("chat-card chat-assistant chat-streaming-preview"), "streaming preview clears on committed assistant");

        // Next streaming turn starts collapsed and in Korean by default (open + toggle reset)
        await fxLive.poll({
          generation: "g-live-tr",
          agent: "claude",
          bound: true,
          page_start: 2,
          next_offset: 2,
          items: [],
          working: true,
          streaming_reasoning: "Second turn analysis",
          streaming_reasoning_translated: "두 번째 턴 분석 중",
        });
        flushStreamThrottle();
        const liveReason2 = fxLive.find("chat-card chat-assistant chat-streaming-preview")?.descendants().find((n) => String(n.className || "").split(/\s+/).includes("chat-streaming-reasoning"));
        assert.equal(liveReason2?.open, false, "next turn live streaming starts collapsed after reset");
        assert.equal(
          fxLive.find("chat-streaming-reasoning-text")?.textContent,
          "두 번째 턴 분석 중",
          "next turn live streaming starts in Korean by default after reset",
        );

        // Untranslated live streaming hides toggle button and displays raw streaming_reasoning
        await fxLive.poll({
          generation: "g-live-tr",
          agent: "claude",
          bound: true,
          page_start: 2,
          next_offset: 2,
          items: [],
          working: true,
          streaming_reasoning: "Raw untranslated thought",
          streaming_reasoning_translated: "",
        });
        flushStreamThrottle();
        assert.equal(fxLive.find("chat-streaming-reasoning-text")?.textContent, "Raw untranslated thought");
        assert.equal(fxLive.find("chat-reasoning-orig-btn")?.parentElement?.hidden, true, "toggle hidden when streaming_reasoning_translated is empty");
        fxLive.dispose();

        console.log("PASS v0.5.29 Bot Item #59 mobile chat regressions: translated reasoning headline+body, 원문 보기/번역 보기 toggle, late reconcile, WorkRun translated summary, live streaming_reasoning_translated toggle+merge+reset");
      }

      // s60 Mobile PWA stability regressions: P0-3 chat_stale no-wipe + legacy shifted-ID anchor, P1-2 pushGen no-rewind + refreshBotChatState + runtime_fence, P1-3 localDb _clipped/truncated/lastSuccess, P1-4 syncReadScope bot:<id> <-> worktree groupKey
      {
        // 1. P0-3 (a) Immutable IDs: chat_stale recovers via latest:true WITHOUT clearTranscript wipe, keeping DOM card identity, scrollTop, and patching translated_text in place.
        {
          let stalePhase = 0;
          const f = fixture({
            lang: "ko",
            capabilities: { chat_tail: true, chat_push: true },
            handler: async (req) => {
              if (req.action === "chat_poll") {
                if (stalePhase === 0) {
                  return {
                    generation: "g-s60-p03",
                    agent: "claude",
                    bound: true,
                    page_start: 0,
                    next_offset: 300,
                    items: [
                      { id: "0:0", kind: "user", text: "Check daemon", at: 1000 },
                      { id: "100:0", kind: "reasoning", text: "Inspecting logs", at: 1001 },
                      { id: "200:0", kind: "assistant", text: "Initial reply", at: 1002 },
                    ],
                  };
                }
                return {
                  generation: "g-s60-p03",
                  agent: "claude",
                  bound: true,
                  page_start: 0,
                  next_offset: 400,
                  items: [
                    { id: "0:0", kind: "user", text: "Check daemon", at: 1000 },
                    { id: "100:0", kind: "reasoning", text: "Inspecting logs", translated_text: "로그 점검 중", at: 1001 },
                    { id: "200:0", kind: "assistant", text: "Initial reply", at: 1002 },
                    { id: "300:0", kind: "assistant", text: "Follow-up after stale", at: 1003 },
                  ],
                };
              }
              return { ok: true };
            },
          });
          await flush();
          const feed = f.find("chat-feed");
          const card0Before = feed.children.find((n) => n.dataset?.chatId === "g-s60-p03:0:0");
          const card2Before = feed.children.find((n) => n.dataset?.chatId === "g-s60-p03:200:0");
          assert(card0Before && card2Before, "P0-3a setup: initial cards mounted");
          feed.scrollTop = 120;
          feed.dispatchEvent(new Event("scroll"));
          stalePhase = 1;
          f.M.chat.onPush({ push: "chat_stale", session: 7 });
          await flush();
          assert.equal(feed.children.find((n) => n.dataset?.chatId === "g-s60-p03:0:0"), card0Before, "P0-3a: chat_stale must preserve existing DOM card node (no clearTranscript wipe)");
          assert.equal(feed.children.find((n) => n.dataset?.chatId === "g-s60-p03:200:0"), card2Before, "P0-3a: assistant card node identity preserved across chat_stale");
          assert.equal(f.entry.latestRecovery, false, "P0-3a: chat_stale does not enter latestRecovery error state");
          assert.equal(feed.scrollTop, 120, "P0-3a: scrolled-up scrollTop preserved across chat_stale");
          assert(f.root.textContent.includes("로그 점검 중"), "P0-3a: late Korean translated_text patched in place on chat_stale");
          assert(f.root.textContent.includes("Follow-up after stale"), "P0-3a: new tail item appended on chat_stale");
          f.dispose();
        }

        // 2. P0-3 (b) Legacy daemon shifted page_start:idx IDs: content/kind/timestamp fallback anchor merges overlap without wiping earlier items or card identity!
        {
          let phase = 0;
          const f = fixture({
            capabilities: { chat_tail: true, chat_push: true },
            handler: async (req) => {
              if (req.action === "chat_poll") {
                if (phase === 0) {
                  return {
                    generation: "g-legacy",
                    agent: "claude",
                    bound: true,
                    page_start: 0,
                    next_offset: 300,
                    items: [
                      { id: "0:0", kind: "user", text: "Earlier prompt", at: 2000 },
                      { id: "0:1", kind: "assistant", text: "Shared reply 1", at: 2001 },
                      { id: "0:2", kind: "assistant", text: "Shared reply 2", at: 2002 },
                    ],
                  };
                }
                // Legacy daemon shifts page_start 0 -> 100 so EVERY id shifts!
                return {
                  generation: "g-legacy",
                  agent: "claude",
                  bound: true,
                  page_start: 100,
                  next_offset: 400,
                  items: [
                    { id: "100:0", kind: "assistant", text: "Shared reply 1", at: 2001 },
                    { id: "100:1", kind: "assistant", text: "Shared reply 2", at: 2002 },
                    { id: "100:2", kind: "assistant", text: "Brand new reply 3", at: 2003 },
                  ],
                };
              }
              return { ok: true };
            },
          });
          await flush();
          const feed = f.find("chat-feed");
          const earlierCard = feed.children.find((n) => n.dataset?.chatId === "g-legacy:0:0");
          const sharedCard = feed.children.find((n) => n.dataset?.chatId === "g-legacy:0:1");
          feed.scrollTop = 90;
          feed.dispatchEvent(new Event("scroll"));
          phase = 1;
          f.M.chat.onPush({ push: "chat_stale", session: 7 });
          await flush();
          assert(!f.entry.live, "P0-3b: legacy shifted-ID overlap merges instead of freezing into entry.live");
          assert.equal(f.entry.items.length, 4, "P0-3b: earlier item + overlapping items + new item preserved");
          assert.equal(feed.children.find((n) => n.dataset?.chatId === "g-legacy:0:0"), earlierCard, "P0-3b: earlier page DOM card preserved");
          assert.equal(feed.children.find((n) => n.dataset?.chatId === "g-legacy:0:1"), sharedCard, "P0-3b: matched shifted-ID card preserves DOM identity");
          assert.equal(f.entry.items[3].text, "Brand new reply 3", "P0-3b: new item appended");
          f.dispose();
        }

        // 3. P1-2: pushGen blocks out-of-order pollNow offset rewind & botChatState flicker, refreshBotChatState pushGen race, and runtime_fence regression.
        {
          let pollNum = 0, resolveStalePoll = null, resolveStaleState = null;
          let stateMode = "init";
          const f = fixture({
            botSession: true,
            botId: "b-p12",
            capabilities: { chat_tail: true, chat_push: true, bots_structured: true },
            getBotSession: () => ({ session_id: 7, bot_id: "b-p12", live: true, working: true, engine_mode: "structured", lifecycle: "live" }),
            handler: async (req) => {
              if (req.action === "chat_poll") {
                pollNum++;
                if (pollNum === 1) {
                  return {
                    generation: "g-p12",
                    agent: "claude",
                    bound: true,
                    page_start: 0,
                    next_offset: 100,
                    items: [{ id: "0:0", kind: "assistant", text: "Initial" }],
                    working: false,
                    runtime_fence: 3,
                  };
                }
                return new Promise((r) => { resolveStalePoll = r; });
              }
              if (req.action === "bots.chat.state") {
                if (stateMode === "init") {
                  return { bot_id: "b-p12", session_id: 7, engine_mode: "structured", lifecycle: "live", active_agent_id: "claude", working: false, runtime_fence: 3 };
                }
                if (stateMode === "defer") {
                  return new Promise((r) => { resolveStaleState = r; });
                }
                return { bot_id: "b-p12", session_id: 7, engine_mode: "structured", lifecycle: "live", active_agent_id: "claude", working: false, streaming_text: "old fence", runtime_fence: 2 };
              }
              return { ok: true };
            },
          });
          await flush();
          assert.equal(f.entry.offset, 100);
          // Trigger pollNow #2 (in-flight at offset 100)
          f.update();
          await flush();
          assert(resolveStalePoll, "P1-2a setup: pollNow in-flight");
          // Deliver newer chat_delta push advancing offset -> 200 and working -> true, runtime_fence -> 4
          f.M.chat.onPush({
            push: "chat_delta",
            session: 7,
            data: {
              generation: "g-p12",
              agent: "claude",
              bound: true,
              page_start: 100,
              next_offset: 200,
              items: [{ id: "100:0", kind: "assistant", text: "Pushed reply" }],
              working: true,
              streaming_text: "Live streaming...",
              runtime_fence: 4,
            },
          });
          await flush();
          assert.equal(f.entry.offset, 200);
          assert.equal(f.entry.botChatState.working, true);
          // Now resolve stale pollNow with older next_offset: 100 and working: false!
          resolveStalePoll({
            generation: "g-p12",
            agent: "claude",
            bound: true,
            page_start: 0,
            next_offset: 100,
            items: [{ id: "0:0", kind: "assistant", text: "Initial" }],
            working: false,
            streaming_text: "",
            runtime_fence: 3,
          });
          await flush();
          assert.equal(f.entry.offset, 200, "P1-2a: out-of-order pollNow must NOT rewind entry.offset");
          assert(f.entry.items.some((i) => i.id === "100:0"), "P1-2a: pushed item survives stale pollNow");
          assert.equal(f.entry.botChatState.working, true, "P1-2a: stale pollNow must NOT revert working state");
          assert.equal(f.entry.botChatState.streaming_text, "Live streaming...", "P1-2a: stale pollNow must NOT wipe streaming_text");

          // (b) refreshBotChatState in-flight when push advances pushGen -> stale response rejected!
          stateMode = "defer";
          const stP = f.refreshBotChatState(true);
          await flush();
          assert(resolveStaleState, "P1-2b setup: refreshBotChatState in-flight");
          f.M.chat.onPush({
            push: "chat_delta",
            session: 7,
            data: {
              generation: "g-p12",
              agent: "claude",
              bound: true,
              page_start: 200,
              next_offset: 210,
              items: [],
              working: true,
              streaming_text: "Push v2",
              runtime_fence: 5,
            },
          });
          await flush();
          resolveStaleState({ bot_id: "b-p12", session_id: 7, engine_mode: "structured", lifecycle: "live", active_agent_id: "claude", working: false, streaming_text: "Stale RPC", runtime_fence: 5 });
          await stP;
          await flush();
          assert.equal(f.entry.botChatState.streaming_text, "Push v2", "P1-2b: stale refreshBotChatState rejected when pushGen advanced");
          assert.equal(f.entry.botChatState.working, true, "P1-2b: working stays true after stale refreshBotChatState rejection");

          // (c) Lower runtime_fence (2 < 5) rejected even without concurrent push!
          stateMode = "low-fence";
          await f.refreshBotChatState(true);
          await flush();
          assert.equal(f.entry.botChatState.runtime_fence, 5, "P1-2c: lower runtime_fence response rejected");
          assert.equal(f.entry.botChatState.streaming_text, "Push v2", "P1-2c: state preserved on lower runtime_fence");
          f.dispose();
        }

        // 4. P1-3: localDb flush marks _clipped, truncated:1, lastSuccess; fresh non-truncated hydration polls incrementally, truncated hydration refreshes full text!
        {
          const db = new Map();
          const fakeDb = {
            get: (h, s, k, id) => db.get(`${h}:${s}:${k}:${id}`) || null,
            set: (h, s, k, id, v) => { db.set(`${h}:${s}:${k}:${id}`, v); return Promise.resolve(true); },
            del: (h, s, k, id) => { db.delete(`${h}:${s}:${k}:${id}`); return Promise.resolve(true); },
            ready: async () => {},
          };
          const items45 = Array.from({ length: 45 }, (_, i) => ({
            id: `500:${i}`,
            kind: "assistant",
            text: i === 44 ? "L".repeat(13000) : `Msg ${i}`,
          }));
          const f1 = fixture({
            localDb: fakeDb,
            extraCtx: { getConnections: () => [{ id: "h1", active: true, cacheScope: "sc1" }] },
            capabilities: { chat_tail: true },
            handler: async (req) =>
              req.action === "chat_poll"
                ? { generation: "g-db", agent: "claude", bound: true, page_start: 500, next_offset: 900, items: items45 }
                : {},
          });
          await flush();
          f1.dispose(); // triggers flushEntryToLocalDb()
          const saved = db.get("h1:sc1:chat:7");
          assert(saved, "P1-3 setup: entry persisted to localDb on unmount");
          assert.equal(saved.items.length, 40, "P1-3: tail sliced to 40");
          assert.equal(saved.items[0]._clipped, true, "P1-3: tail[0]._clipped set on >40 slice in same page");
          assert.equal(saved.truncated, 1, "P1-3: >12KB item sets truncated:1");
          assert(typeof saved.lastSuccess === "number" && saved.lastSuccess > 0, "P1-3: lastSuccess persisted");

          // Fresh truncated snapshot -> initial poll requests latest:true to recover full >12KB text & clears entry.truncated
          const truncPolls = [];
          const f2 = fixture({
            localDb: fakeDb,
            extraCtx: { getConnections: () => [{ id: "h1", active: true, cacheScope: "sc1" }] },
            capabilities: { chat_tail: true },
            handler: async (req) => {
              if (req.action === "chat_poll") {
                truncPolls.push(req);
                return { generation: "g-db", agent: "claude", bound: true, page_start: 500, next_offset: 900, items: items45 };
              }
              return {};
            },
          });
          await flush();
          assert.equal(truncPolls[0]?.latest, true, "P1-3: truncated:1 snapshot triggers latest:true refresh to restore full text");
          assert.equal(f2.entry.truncated, undefined, "P1-3: entry.truncated cleared after full latest refresh");
          assert.equal(f2.entry.items.at(-1).text.length, 13000, "P1-3: full 13000-char text recovered");
          f2.dispose();

          // Fresh non-truncated snapshot -> initial poll uses incremental offset (no unnecessary 40->128 latest:true reload!)
          db.set("h1:sc1:chat:7", {
            items: [{ id: "500:40", kind: "assistant", text: "short", _pageStart: 500, _clipped: true }],
            offset: 900,
            generation: "g-db",
            agent: "claude",
            bound: true,
            pages: [{ start: 500, next: 900 }],
            lastSuccess: Date.now(),
            at: Date.now(),
          });
          const incPolls = [];
          const f3 = fixture({
            localDb: fakeDb,
            extraCtx: { getConnections: () => [{ id: "h1", active: true, cacheScope: "sc1" }] },
            capabilities: { chat_tail: true },
            handler: async (req) => {
              if (req.action === "chat_poll") {
                incPolls.push(req);
                return { generation: "g-db", agent: "claude", bound: true, page_start: 900, next_offset: 900, items: [] };
              }
              return {};
            },
          });
          await flush();
          assert.equal(incPolls[0]?.latest, undefined, "P1-3: fresh non-truncated localDb hydration polls incrementally instead of latest:true");
          assert.equal(incPolls[0]?.offset, 900, "P1-3: incremental poll starts at persisted offset");
          f3.dispose();
        }

        // 5. P1-4: syncReadScope allows bidirectional bot:<id> <-> real worktree groupKey on botSession without wiping DOM, while still isolating different bots.
        {
          const f = fixture({
            botSession: true,
            botId: "bot-9",
            session: { id: 7, state: "Done", agent: "agy", cwd: "/work/bot-9", groupKey: "wt:/work/bot-9" },
            capabilities: { chat_tail: true },
            handler: async (req) =>
              req.action === "chat_poll"
                ? { generation: "g-b9", agent: "agy", bound: true, page_start: 0, next_offset: 50, items: [{ id: "0:0", kind: "assistant", text: "Bot 9 reply" }] }
                : {},
          });
          await flush();
          const feed = f.find("chat-feed");
          const cardBefore = feed.children.find((n) => n.dataset?.chatId === "g-b9:0:0");
          assert(cardBefore, "P1-4 setup: initial card rendered");
          // Real worktree -> synthetic-named bot:bot-9 (without _synthetic flag!)
          f.state.sessions.get(7).groupKey = "bot:bot-9";
          f.update();
          await flush();
          assert.equal(f.entry.loaded, true, "P1-4: worktree -> bot:<id> preserves loaded state (no skeleton)");
          assert.equal(feed.children.find((n) => n.dataset?.chatId === "g-b9:0:0"), cardBefore, "P1-4: worktree -> bot:<id> preserves DOM card");
          // bot:bot-9 -> real worktree
          f.state.sessions.get(7).groupKey = "wt:/work/bot-9";
          f.update();
          await flush();
          assert.equal(f.entry.loaded, true, "P1-4: bot:<id> -> worktree preserves loaded state");
          assert.equal(feed.children.find((n) => n.dataset?.chatId === "g-b9:0:0"), cardBefore, "P1-4: bot:<id> -> worktree preserves DOM card");
          // bot:bot-9 -> bot:bot-other MUST still clear scope (different bot isolation!)
          f.state.sessions.get(7).groupKey = "bot:bot-9";
          f.update();
          f.state.sessions.get(7).groupKey = "bot:bot-other";
          f.update();
          assert.equal(f.entry.loaded, false, "P1-4: transition to a DIFFERENT bot:<other> still resets read scope");
          f.dispose();
        }

        console.log("PASS s60MobileChatStabilityRegressions: P0-3 chat_stale no-wipe + legacy shifted-ID anchor, P1-2 pushGen/runtime_fence, P1-3 localDb _clipped/truncated/lastSuccess, P1-4 syncReadScope bot:<id> <-> worktree");
      }
    }
  }
  // Variant A: context_rollover collapsible divider, left-swipe reply (right-swipe & pan-y safe), reply fallback button, banner & [답글: ...] send prefix
  {
    const mkTouch = (type, x, y) => Object.assign(new Event(type), { touches: type === "touchend" ? [] : [{ clientX: x, clientY: y }] });
    // 1. Legacy daemon (no bots_reply_fields capability): omits optional fields, sends [답글: ...] prefix
    {
      const f = fixture({
        botSession: true,
        botId: "b-va",
        capabilities: { chat_tail: true, chat_composer: true },
        handler: async (req) =>
          req.action === "chat_poll"
            ? {
                generation: "g-va",
                agent: "claude",
                bound: true,
                page_start: 0,
                next_offset: 2,
                items: [
                  { id: "r1", kind: "assistant", tool_name: "krill:divider:context_rollover", text: "Carried 2 active items over" },
                  { id: "m1", kind: "assistant", text: "Token refresh patch ready" },
                ],
              }
            : { sent: true },
      });
      await flush();
      const feed = f.find("chat-feed");
      const div = feed.descendants().find((n) => n.dataset?.divider === "context_rollover");
      assert(div, "Variant A: context_rollover divider rendered");
      const det = div.descendants().find((n) => n.tag === "details");
      assert(det && det.textContent.includes("Carried 2 active items over"), "Variant A: context_rollover divider includes expandable summary");
      const msgCard = feed.descendants().find((n) => n.dataset?.chatId === "g-va:m1");
      assert(msgCard, "Variant A: assistant message card rendered");
      // Right swipe (iOS back gesture) must NOT trigger reply
      msgCard.dispatchEvent(mkTouch("touchstart", 40, 20));
      msgCard.dispatchEvent(mkTouch("touchmove", 120, 22));
      msgCard.dispatchEvent(mkTouch("touchend", 120, 22));
      assert.equal(f.find("chat-reply-banner").hidden, true, "Variant A: right swipe does not trigger reply");
      // Vertical scroll must NOT trigger reply
      msgCard.dispatchEvent(mkTouch("touchstart", 200, 20));
      msgCard.dispatchEvent(mkTouch("touchmove", 140, 120));
      msgCard.dispatchEvent(mkTouch("touchend", 140, 120));
      assert.equal(f.find("chat-reply-banner").hidden, true, "Variant A: vertical scroll does not trigger reply");
      // Left swipe <= -48px triggers reply banner
      msgCard.dispatchEvent(mkTouch("touchstart", 200, 20));
      msgCard.dispatchEvent(mkTouch("touchmove", 140, 22));
      msgCard.dispatchEvent(mkTouch("touchend", 140, 22));
      assert.equal(f.find("chat-reply-banner").hidden, false, "Variant A: left swipe opens reply banner");
      assert(f.find("chat-reply-banner").textContent.includes("Token refresh patch ready"), "Variant A: reply banner shows excerpt");
      // Cancel clears banner
      f.find("ghost small chat-reply-cancel").action();
      assert.equal(f.find("chat-reply-banner").hidden, true, "Variant A: cancel button clears reply banner");
      // Fallback ↩ button triggers reply banner
      const replyBtn = msgCard.descendants().find((n) => String(n.className || "").includes("chat-reply-btn"));
      assert(replyBtn, "Variant A: message exposes ↩ reply fallback button");
      replyBtn.action();
      assert.equal(f.find("chat-reply-banner").hidden, false, "Variant A: fallback button opens reply banner");
      // Send with banner -> prepends [답글: ...], omits unknown fields on legacy daemon, clears banner
      const input = f.find("chat-input");
      input.value = "Proceed with 3 retries";
      input.dispatchEvent(new Event("input"));
      f.find("chat-composer").dispatchEvent(new Event("submit", { cancelable: true }));
      await flush();
      const sent = f.calls.find((c) => c.action === "prompt");
      assert(sent && sent.text.startsWith("[답글: Token refresh patch ready]\nProceed with 3 retries"), "Variant A: legacy send prepends [답글: ...] prefix");
      assert.equal(sent.reply_to_item_id, undefined, "Variant A: legacy daemon omits unknown reply_to_item_id");
      assert.equal(f.find("chat-reply-banner").hidden, true, "Variant A: reply banner clears after send");
      f.dispose();
    }
    // 2. Capability-enabled daemon (bots_workroom: true) receives plain text + reply_to_excerpt (NO prefix, NO line number in reply_to_item_id), handles failure retry, slash command, mouse/cancel/pre guards, and readOnly archive blocking
    {
      let shouldFail = true;
      const f = fixture({
        botSession: true,
        botId: "b-va2",
        capabilities: { chat_tail: true, chat_composer: true, bots_workroom: true },
        handler: async (req) => {
          if (req.action === "chat_poll") {
            return {
              generation: "g-v2",
              agent: "claude",
              bound: true,
              page_start: 0,
              next_offset: 1,
              items: [{ id: "42", kind: "assistant", text: "Auth refresh with code\n```js\nconst x = 1;\n```" }],
            };
          }
          if (req.action === "prompt") {
            if (shouldFail) throw Object.assign(Error("network timeout"), { definitive: true });
            return { sent: true };
          }
          return { sent: true };
        },
      });
      await flush();
      const card2 = f.find("chat-feed").descendants().find((n) => n.dataset?.chatId === "g-v2:42");
      // Horizontal scroll area (<pre>) ignores swipe
      const mkEv = (type, props = {}, target = null) => {
        const ev = new Event(type);
        Object.assign(ev, props);
        if (target) Object.defineProperty(ev, "target", { value: target });
        return ev;
      };
      const preNode = card2.descendants().find((n) => n.tag === "pre");
      if (preNode) {
        preNode.dispatchEvent(mkEv("touchstart", { touches: [{ clientX: 200, clientY: 20 }] }, preNode));
        card2.dispatchEvent(mkEv("touchmove", { touches: [{ clientX: 120, clientY: 22 }] }, preNode));
        card2.dispatchEvent(mkEv("touchend", { touches: [] }, preNode));
        assert.equal(f.find("chat-reply-banner").hidden, true, "Must-Fix 3: swipe starting in <pre> is ignored");
      }
      // touchcancel & pointercancel ALWAYS cancel (never commit reply)
      card2.dispatchEvent(mkEv("touchstart", { touches: [{ clientX: 200, clientY: 20 }] }, card2));
      card2.dispatchEvent(mkEv("touchmove", { touches: [{ clientX: 120, clientY: 22 }] }));
      card2.dispatchEvent(mkEv("touchcancel", { touches: [] }));
      assert.equal(f.find("chat-reply-banner").hidden, true, "Must-Fix 3: touchcancel cancels swipe without triggering reply");
      card2.dispatchEvent(mkEv("pointerdown", { pointerType: "pen", clientX: 200, clientY: 20 }, card2));
      card2.dispatchEvent(mkEv("pointermove", { pointerType: "pen", clientX: 120, clientY: 22 }));
      card2.dispatchEvent(mkEv("pointercancel", { pointerType: "pen" }));
      assert.equal(f.find("chat-reply-banner").hidden, true, "Must-Fix 3: pointercancel cancels swipe without triggering reply");
      // Mouse drag MUST be ignored completely
      card2.dispatchEvent(mkEv("pointerdown", { pointerType: "mouse", clientX: 200, clientY: 20 }, card2));
      card2.dispatchEvent(mkEv("pointermove", { pointerType: "mouse", clientX: 120, clientY: 22 }));
      card2.dispatchEvent(mkEv("pointerup", { pointerType: "mouse" }));
      assert.equal(f.find("chat-reply-banner").hidden, true, "Must-Fix 3: mouse drag never triggers swipe reply");
      // Normal chat message reply omits reply_to_item_id (never sends line number "42"!)
      card2.descendants().find((n) => String(n.className || "").includes("chat-reply-btn")).action();
      const input = f.find("chat-input");
      // Slash command sends NO reply metadata
      input.value = "/status";
      input.dispatchEvent(new Event("input"));
      shouldFail = false;
      f.find("chat-composer").dispatchEvent(new Event("submit", { cancelable: true }));
      await flush();
      const slashSent = f.calls.filter((c) => c.action === "prompt").at(-1);
      assert.equal(slashSent?.text, "/status", "Must-Fix 4: slash command has no prefix");
      assert.equal(slashSent?.reply_to_excerpt, undefined, "Must-Fix 4: slash command omits reply_to_excerpt");
      assert.equal(slashSent?.reply_to_item_id, undefined, "Must-Fix 4: slash command omits reply_to_item_id");
      // Failed send KEEPS reply banner for retry
      shouldFail = true;
      input.value = "Ship it";
      input.dispatchEvent(new Event("input"));
      f.find("chat-composer").dispatchEvent(new Event("submit", { cancelable: true }));
      await flush();
      assert.equal(f.find("chat-reply-banner").hidden, false, "Must-Fix 4: failed send keeps reply banner");
      // Retry succeeds -> clears banner, sends plain text + reply_to_excerpt ONLY (NO line number, NO [답글: ...])
      shouldFail = false;
      input.value = "Ship it";
      input.dispatchEvent(new Event("input"));
      f.find("chat-composer").dispatchEvent(new Event("submit", { cancelable: true }));
      await flush();
      const sent = f.calls.filter((c) => c.action === "prompt").at(-1);
      assert.equal(sent?.reply_to_item_id, undefined, "Must-Fix 4: normal chat message never puts line number into reply_to_item_id");
      assert(String(sent?.reply_to_excerpt || "").startsWith("Auth refresh"), "Must-Fix 1/4: sends reply_to_excerpt when bots_workroom enabled");
      assert.equal(sent?.text, "Ship it", "Must-Fix 1: bots_workroom daemon receives plain text without [답글: ...] prefix");
      assert.equal(f.find("chat-reply-banner").hidden, true, "Must-Fix 4: banner clears after successful send");
      // Real BotItem reply sets BOTH reply_to_item_id and reply_to_excerpt
      f.setReplyTarget({ itemId: "item-real-99", isBotItem: true, excerpt: "Real bot item summary" });
      input.value = "Do it now";
      input.dispatchEvent(new Event("input"));
      f.find("chat-composer").dispatchEvent(new Event("submit", { cancelable: true }));
      await flush();
      const itemSent = f.calls.filter((c) => c.action === "prompt").at(-1);
      assert.equal(itemSent?.reply_to_item_id, "item-real-99", "Must-Fix 4: real BotItem reply sets reply_to_item_id");
      assert.equal(itemSent?.reply_to_excerpt, "Real bot item summary", "Must-Fix 4: real BotItem reply sets reply_to_excerpt");
      // Read-only archive mode completely blocks input & submit
      f.setReadOnly(true);
      assert.equal(input.disabled, true, "Must-Fix 5: readOnly disables input");
      assert.equal(input.readOnly, true, "Must-Fix 5: readOnly sets input.readOnly");
      const beforeCount = f.calls.filter((c) => c.action === "prompt").length;
      input.value = "Should be blocked";
      f.find("chat-composer").dispatchEvent(new Event("submit", { cancelable: true }));
      await flush();
      assert.equal(f.calls.filter((c) => c.action === "prompt").length, beforeCount, "Must-Fix 5: readOnly blocks prompt dispatch");
      f.dispose();
    }
    // 3. Offline outbox and model-pending queues preserve reply metadata and clear banner
    {
      const queued = [];
      const f = fixture({
        botSession: true,
        botId: "b-va3",
        capabilities: { chat_tail: true, chat_composer: true, bots_workroom: true },
        extraCtx: { activeHostId: () => "h1", activeDeviceId: () => "d1", outboxScope: () => JSON.stringify(["h1", "d1"]) },
        outbox: {
          enqueue: (item) => { queued.push(item); return item; },
          list: () => [],
          onChange: () => () => {},
        },
        handler: async (req) =>
          req.action === "chat_poll"
            ? { generation: "g-v3", agent: "claude", bound: true, page_start: 0, next_offset: 1, items: [{ id: "1", kind: "assistant", text: "Queued test" }] }
            : { sent: true },
      });
      await flush();
      // modelPending queue preserves reply metadata & clears banner
      f.entry.modelPending = true;
      f.setReplyTarget({ itemId: "it-m1", isBotItem: true, excerpt: "Keep across model switch" });
      assert.equal(f.find("chat-reply-banner").hidden, false, "Must-Fix 4: banner visible before modelPending queue");
      const input = f.find("chat-input");
      input.value = "Model queued reply";
      input.dispatchEvent(new Event("input"));
      f.find("chat-composer").dispatchEvent(new Event("submit", { cancelable: true }));
      await flush();
      assert.equal(f.find("chat-reply-banner").hidden, true, "Must-Fix 4: modelPending queue clears banner immediately");
      assert.equal(f.entry.queuedPrompts?.[0]?.replyTarget?.itemId, "it-m1", "Must-Fix 4: modelPending queue keeps reply itemId");
      assert.equal(f.entry.queuedPrompts?.[0]?.replyTarget?.excerpt, "Keep across model switch", "Must-Fix 4: modelPending queue keeps reply excerpt");
      // Offline outbox queue preserves reply metadata & clears banner
      f.entry.modelPending = false;
      f.setReplyTarget({ itemId: "it-q1", isBotItem: true, excerpt: "Keep me in queue" });
      assert.equal(f.find("chat-reply-banner").hidden, false, "Must-Fix 4: banner visible before offline queue");
      f.state.connection.phase = "disconnected";
      input.value = "Offline reply";
      input.dispatchEvent(new Event("input"));
      f.find("chat-composer").dispatchEvent(new Event("submit", { cancelable: true }));
      await flush();
      assert.equal(queued.length, 1, "Must-Fix 4: offline queue received entry");
      assert.equal(queued[0].replyToItemId, "it-q1", "Must-Fix 4: offline queue keeps replyToItemId");
      assert.equal(queued[0].replyToExcerpt, "Keep me in queue", "Must-Fix 4: offline queue keeps replyToExcerpt");
      assert.equal(f.find("chat-reply-banner").hidden, true, "Must-Fix 4: offline queue clears banner");
      f.dispose();
    }
    console.log("PASS botMobileVariantAChatRegressions: context_rollover divider, swipe guards (<pre>/cancel/mouse), retry-safe banner, slash/line-number guards, readOnly block, #71 bots_workroom prompt contract");
  }
  {
    const singleWake = "[Krill orchestration] Unread worker mail for coordinator:\n- item #64 (봇 재시작 시 이전 대화 이어받기) | worker_done from fix-v060 | run=run-8488 dispatch=disp-8490 msg=msg-123 | summary: Done\nRead with: krill orchestration check --to coordinator --run 'run-8488' --unread --json";
    const multiWake = "[Krill orchestration] Unread worker mail for coordinator:\n- item #64 (첫 작업) | question from w1 | run=r1 dispatch=d1 msg=m1 | summary: Q\n- item #65 (둘째 작업) | escalation from w2 | run=r1 dispatch=d2 msg=m2 | summary: E\nRead with: krill orchestration check --to coordinator --run 'r1' --unread --json";
    const f = fixture({
      botSession: true,
      botId: "b-orch",
      capabilities: { chat_tail: true, chat_composer: true, bots_workroom: true },
      handler: async (req) =>
        req.action === "chat_poll"
          ? {
              generation: "g-orch",
              agent: "claude",
              bound: true,
              page_start: 0,
              next_offset: 2,
              items: [
                { id: "o1", kind: "user", text: singleWake },
                { id: "o2", kind: "user", text: multiWake },
              ],
            }
          : { sent: true },
    });
    await flush();
    const feedNodes = f.find("chat-feed").descendants();
    const orchCards = feedNodes.filter((c) => c.tag === "article" && String(c.className || "").includes("chat-orch-mail"));
    assert.equal(orchCards.length, 2, "both orchestration wake prompts must render as chat-orch-mail rows");
    const userBubbles = feedNodes.filter((c) => String(c.className || "").includes("chat-user-bubble"));
    assert.equal(userBubbles.length, 0, "orchestration wake prompts must never render as user bubbles");
    const [firstDet, secondDet] = orchCards.map((c) => c.descendants().find((ch) => ch.tag === "details"));
    assert(firstDet && !firstDet.open, "single orchestration row must default collapsed");
    assert(secondDet && !secondDet.open, "multi orchestration row must default collapsed");
    const s1 = firstDet.descendants().find((ch) => ch.tag === "summary").textContent;
    const s2 = secondDet.descendants().find((ch) => ch.tag === "summary").textContent;
    assert(s1.includes("#64") && s1.includes("봇 재시작 시 이전 대화 이어받기"), `unexpected single summary: ${s1}`);
    assert(s2.includes("#64") && s2.includes("2"), `unexpected multi summary: ${s2}`);
    for (const forbidden of ["run=", "dispatch=", "msg=", "Read with:", "[Krill orchestration]"]) {
      assert(!s1.includes(forbidden), `single summary leaked ${forbidden}: ${s1}`);
      assert(!s2.includes(forbidden), `multi summary leaked ${forbidden}: ${s2}`);
    }
    const rawPre = firstDet.descendants().find((ch) => ch.tag === "pre");
    assert(rawPre && rawPre.textContent.includes("run-8488"), "expanded details must contain raw prompt text");
    // Swipe reply must not activate on orchestration mail cards.
    const mkEv = (type, props = {}, target = null) => {
      const ev = new Event(type);
      Object.assign(ev, props);
      if (target) Object.defineProperty(ev, "target", { value: target });
      return ev;
    };
    orchCards[0].dispatchEvent(mkEv("touchstart", { touches: [{ clientX: 200, clientY: 100 }] }, orchCards[0]));
    orchCards[0].dispatchEvent(mkEv("touchmove", { touches: [{ clientX: 80, clientY: 100 }] }, orchCards[0]));
    orchCards[0].dispatchEvent(mkEv("touchend", { touches: [] }, orchCards[0]));
    assert.equal(f.find("chat-reply-banner").hidden, true, "swipe on orchestration mail row must not open reply banner");
    f.dispose();
    console.log("PASS orchestrationMailSystemRow: collapsed summary, no user bubble, no machine tokens, no swipe reply");
  }
}
// Bot chat stream: time dividers, item tags, task and output cards, open questions and the answer pill.
async function botChatCards() {
  // Local wall clock, so the labels read the same in every time zone.
  const now = new Date(2026, 11, 28, 9, 30).getTime(),
    at = (h, m, s = 0) => new Date(2026, 11, 28, h, m, s).getTime(),
    iso = (...hms) => new Date(at(...hms)).toISOString();
  class Clock extends Date {
    constructor(...args) {
      if (args.length) super(...args);
      else super(now);
    }
    static now() {
      return now;
    }
  }
  const items = [
      { uid: "i78", number: 78, title: "주간 매출 정리", status: "done", closed_at_ms: at(9, 10) },
      { uid: "i79", number: 79, title: "결제 화면 배포", status: "working", last_activity_at_ms: at(9, 30) },
    ],
    chat = [
      { id: "0:0", kind: "user", text: "매출 정리해 줘", at: iso(8, 50) },
      { id: "0:1", kind: "assistant", text: "#78 로 시작합니다. PR #78, `#78`, a#78, #999 는 그대로 둡니다.", at: iso(8, 51) },
      { id: "0:2", kind: "user", text: "결제 배포는?", at: iso(9, 24) },
      {
        id: "0:3",
        kind: "assistant",
        text: "보고서 /Users/me/reports/weekly.md, 그림 /Users/me/chart.png, 변경 https://github.com/acme/shop/pull/412 입니다.\n\n```\n/tmp/ignored.md\n```",
        at: iso(9, 25),
      },
    ],
    note = (id, uid, ms, action, more) => ({
      id: `item:${uid}:${id}`,
      kind: "item",
      at_ms: ms,
      action,
      item_uid: uid,
      item_number: Number(uid.slice(1)),
      title: "예전 제목",
      status: "working",
      detail: "",
      ...more,
    }),
    notes = [
      note(1, "i78", at(8, 50, 10), "made"),
      note(2, "i78", at(8, 50, 40), "status"),
      note(3, "i79", at(9, 24, 10), "made"),
      note(4, "i78", at(9, 24, 20), "linked", { detail: " /Users/me/extra.pdf" }),
      note(5, "i78", at(9, 24, 30), "linked", { detail: "/Users/me/reports/weekly.md" }),
      note(6, "i79", at(9, 24, 40), "linked", { detail: "disp-101" }),
    ],
    opened = [],
    viewed = [];
  let asks = [];
  const mount = (more) =>
    fixture({
      Date: Clock,
      lang: "ko",
      botSession: true,
      capabilities: { chat_tail: true },
      getBotItems: () => items,
      askCards: () => asks,
      onOpenBotItem: (item) => opened.push(item.uid),
      handler: async (req) =>
        req.action === "chat_poll"
          ? {
              generation: "g1",
              agent: "claude",
              bound: true,
              page_start: req.latest ? 0 : req.offset,
              next_offset: chat.length,
              items: chat.slice(req.latest ? 0 : req.offset),
              bot_notes: notes,
            }
          : {},
      ...more,
    });
  const f = mount();
  // app.js shares these two.
  f.M.openImageViewer = (o) => viewed.push(o.path);
  f.M.writeClipboardText = async (text) => f.copied.push(text);
  await flush();
  const feed = f.find("chat-feed"),
    all = (cls, root = f.root) => root.descendants().filter((n) => String(n.className || "").split(" ").includes(cls)),
    order = () => feed.children.map((n) => n.dataset?.botNoteId || n._item?.id || n.textContent);
  // A quiet stretch opens with its time; notes sit before their turn's reply, one card per item and turn.
  assert.deepEqual(order(), ["오전 8:50", "0:0", "item:i78:2", "0:1", "오전 9:24", "0:2", "item:i78:4", "item:i79:6", "0:3"]);
  assert.deepEqual(all("chat-divider-time").map((n) => n.textContent), ["오전 8:50", "오전 9:24"]);
  const reply = (id) => feed.children.find((n) => n._item?.id === id);
  assert.equal(reply("0:1").className, "chat-card chat-assistant");
  assert.equal(all("chat-md", reply("0:1")).length, 1, "a reply keeps one card surface");

  // A known number is a tag that opens its item. PR numbers, code and unknown numbers stay text.
  const tags = all("chat-item-tag");
  assert.deepEqual(tags.map((n) => n.textContent), ["#78"]);
  assert.equal(tags[0].attrs["aria-label"], "작업 #78");
  tags[0].click();
  // Working and finished work on one compact card, read from the live list and not from the old note.
  const tasks = all("bot-task");
  assert.deepEqual(tasks.map((n) => n.textContent), ["#78 주간 매출 정리완료 · 20분", "#79 결제 화면 배포진행 중 · 방금"]);
  assert.equal(tasks[1].attrs["aria-label"], "#79 결제 화면 배포, 진행 중 · 방금");
  tasks[1].click();
  assert.deepEqual(opened, ["i78", "i79"], "one tap on a tag or card opens the item");

  // Files and PRs get their own card once: not from code blocks, and not again from a note the reply already names.
  const outputs = all("bot-output");
  assert.deepEqual(outputs.map((n) => n.textContent), ["PDFextra.pdfPDF · #78 주간 매출 정리", "MDweekly.mdMD · reports", "PNGchart.pngPNG · me", "PRPR #412PR · acme/shop"]);
  outputs[1].dispatchEvent(new Event("click"));
  outputs[2].dispatchEvent(new Event("click"));
  await flush();
  assert.deepEqual(f.copied, ["/Users/me/reports/weekly.md"], "a document card copies its path");
  assert.deepEqual(viewed, ["/Users/me/chart.png"], "an image card opens the viewer");
  assert.equal(outputs[3].href, "https://github.com/acme/shop/pull/412");
  assert.equal(outputs[3].rel, "noopener noreferrer");

  // An open question follows the reply that asked it and replaces that item's card in the same turn.
  const built = [],
    ask = (sig, picked) => ({
      uid: "i79",
      at: at(9, 24, 50),
      sig,
      picked,
      build: () => {
        const card = new Element("article", undefined, "chat-card chat-bot-note chat-ask");
        card.append(new Element("input"));
        built.push(sig);
        return card;
      },
    });
  asks = [ask("a")];
  f.setBotItems(items);
  assert.equal(order().at(-1), "ask:i79");
  assert.equal(all("bot-task").length, 1, "the question stands in for its own item card");
  // Typing in it survives updates: no rebuild and no DOM move while it holds focus.
  const card = feed.children.at(-1),
    composer = f.find("chat-input");
  composer.value = "조합 중인 한";
  f.doc.activeElement = card.children[0];
  let moved = 0;
  const insertBefore = feed.insertBefore.bind(feed);
  feed.insertBefore = (node, next) => {
    if (node === card) moved++;
    insertBefore(node, next);
  };
  asks = [ask("b")];
  f.setBotItems(items);
  chat.push({ id: "0:4", kind: "user", text: "추가 질문", at: iso(9, 26) });
  f.update();
  await f.entry.pollNow();
  await flush();
  assert(feed.children.includes(card) && !moved && built.length === 1, "a focused question is neither rebuilt nor moved");
  assert(f.find("chat-input") === composer && composer.value === "조합 중인 한", "card updates never touch the composer");
  // Choosing an option shows at once, focused or not; leaving the field lets later updates through.
  asks = [ask("c", "카나리 10%")];
  f.setBotItems(items);
  assert.deepEqual(built, ["a", "c"]);
  f.doc.activeElement = null;

  // The chosen answer shows on the right at once, comes back on failure, and yields to the transcript's own line.
  const pill = () => all("chat-decision-notice").map((n) => n.textContent),
    info = { item_num: 79, title: "결제 화면 배포", text: "카나리 10%" },
    takeBack = f.echoAnswer(info);
  f.setBotItems(items);
  assert.deepEqual(pill(), ["카나리 10%항목 #79 답변됨 · 결제 화면 배포"]);
  assert.equal(all("chat-answer")[0].textContent, "카나리 10%");
  takeBack();
  assert.deepEqual(pill(), [], "a failed answer takes its pill back");
  f.echoAnswer(info);
  asks = [];
  f.setBotItems(items);
  assert.equal(pill().length, 1);
  chat.push({ id: "0:5", kind: "bot_decision_answer", item_num: "79", title: "결제 화면 배포", text: "카나리 10%", at: iso(9, 27) });
  await f.entry.pollNow();
  await flush();
  assert.equal(pill().length, 1, "the transcript line replaces the pill instead of doubling it");
  assert(!order().some((id) => String(id).startsWith("echo:")));
  f.dispose();

  // An archived chat is read-only, and another chat's question stays out of a side chat.
  asks = [ask("d")];
  const side = mount({ isHomeSession: () => false });
  notes.splice(0, notes.length, notes[0]);
  await flush();
  assert(!side.root.descendants().some((n) => String(n.className).includes("chat-ask")));
  side.dispose();
  // Desktop agent chats keep their plain look.
  const plain = mount({ botSession: false });
  await flush();
  for (const cls of ["chat-divider-time", "chat-item-tag", "bot-card"]) assert.equal(all(cls, plain.root).length, 0, `${cls} belongs to bot chats`);
  plain.dispose();
  // Midnight opens a new group even without a pause.
  asks = [];
  chat.splice(0, chat.length, { id: "1:0", kind: "user", text: "자정 전", at: new Date(2026, 11, 27, 23, 58).toISOString() }, { id: "1:1", kind: "user", text: "자정 후", at: iso(0, 2) });
  const night = mount();
  await flush();
  assert.deepEqual(all("chat-divider-time", night.root).map((n) => n.textContent), ["12. 27. 오후 11:58", "오전 12:02"]);
  night.dispose();
  console.log("PASS bot chat cards: time dividers, #79 tags, task and output cards, focus-safe questions and one answer pill");
}
const hasClass = (cls) => (n) => String(n.className || "").split(" ").includes(cls);
// A bot's Home that runs parallel work, in the middle of a turn. `more` changes one thing about it.
function busyHome(more = {}) {
  const { session, ...options } = more;
  let now = new Date(2026, 11, 28, 9, 30).getTime();
  class Clock extends Date {
    constructor(...args) {
      if (args.length) super(...args);
      else super(now);
    }
    static now() {
      return now;
    }
  }
  const chat = [{ id: "1", kind: "user", text: "Start the report", at: new Date(now - 60000).toISOString() }],
    home = { session_id: 7, kind: "home", live: true, working: true, pid: 0, engine_mode: "structured", lifecycle: "live", ...session },
    prompts = [],
    f = fixture({
      Date: Clock,
      botSession: true,
      botId: "b1",
      session: { id: 7, state: "Working", cwd: "/work" },
      capabilities: { chat_tail: true, chat_composer: true, chat_interrupt: true, bots_parallel: true },
      isHomeSession: () => home.kind === "home",
      getBotSession: () => home,
      handler: async (req) => {
        if (req.action === "chat_poll")
          return {
            generation: "g1",
            agent: "claude",
            bound: true,
            page_start: req.latest ? 0 : req.offset,
            next_offset: chat.length,
            items: chat.slice(req.latest ? 0 : req.offset),
          };
        if (req.action !== "prompt") return {};
        const answer = deferred();
        prompts.push({ text: req.text, mode: req.mode, ...answer });
        return answer.promise;
      },
      ...options,
    });
  return Object.assign(f, {
    chat,
    home,
    prompts,
    bubbles: () => f.find("chat-feed").children.filter(hasClass("chat-optimistic")).map((n) => n.children[0].textContent),
    send: async (text) => {
      f.input(text);
      f.submit();
      await flush();
    },
    row: async (...rows) => {
      chat.push(...rows.map((r) => ({ kind: "user", at: new Date(now).toISOString(), ...r })));
      await f.entry.pollNow();
      await flush();
    },
    later: async (ms) => {
      now += ms;
      await f.entry.pollNow();
      await flush();
    },
    turn: async (state) => {
      home.working = state === "Working";
      f.state.sessions.set(7, { id: 7, state, cwd: "/work" });
      f.update();
      await flush();
    },
  });
}
// A Home with parallel work takes every message at once and keeps each bubble until its own row.
async function botParallelSends() {
  {
    const f = busyHome();
    await flush();
    f.input("One");
    const queue = f.find("chat-composer").descendants().find(hasClass("composer-queue")),
      steer = f.find("chat-composer").descendants().find(hasClass("composer-steer"));
    assert.equal(queue.hidden, true, "nothing waits in the app, so there is no queue button");
    assert.equal(steer.hidden, false, "interrupting on purpose stays possible");
    await f.send("One");
    await f.send("Same");
    await f.send("Same");
    assert.deepEqual(f.prompts.map((p) => [p.text, p.mode]), [["One", undefined], ["Same", undefined], ["Same", undefined]], "all three left at once, without steer, before any was answered");
    assert.equal(f.entry.queuedPrompts?.length || 0, 0);
    assert.deepEqual(f.bubbles(), ["One", "Same", "Same"]);
    f.prompts.forEach((p) => p.resolve({ sent: true }));
    await flush();
    assert.deepEqual(f.bubbles(), ["One", "Same", "Same"], "accepted messages without a row stay on screen");
    // Rows arrive in the order the daemon ran them, not in the order they were sent.
    await f.row({ id: "2", text: "Same", tool_name: "krill:item:parallel", tool_id: "i5" });
    assert.deepEqual(f.bubbles(), ["One", "Same"], "one row settles one of two equal messages");
    // The turn ends with one message still in Home's queue: an answer or a pause must not take it away.
    await f.row({ id: "3", kind: "assistant", text: "Report done" });
    await f.turn("Done");
    await f.later(60000);
    assert.deepEqual(f.bubbles(), ["One", "Same"]);
    await f.row({ id: "4", text: "One" });
    assert.deepEqual(f.bubbles(), ["Same"]);
    // A page re-read from the start must not match an old row.
    f.chat.unshift({ id: "0", kind: "user", text: "Same", at: f.chat[0].at });
    f.update();
    await flush();
    assert.deepEqual(f.bubbles(), ["Same"]);
    // Two idle minutes without a row: the daemon has nothing left to run.
    await f.later(61000);
    await f.later(121000);
    assert.deepEqual(f.bubbles(), []);
    assert.deepEqual(f.errors, []);
    f.dispose();
  }
  {
    // A failed message goes back to the composer, or beside a newer draft into the strip. It is never lost.
    const f = busyHome();
    await flush();
    await f.send("First");
    f.prompts[0].reject(Error("connection lost"));
    await flush();
    assert.equal(f.find("chat-input").value, "First");
    assert.deepEqual(f.bubbles(), []);
    await f.send("First");
    f.input("Newer draft");
    f.prompts[1].reject(Error("connection lost"));
    await flush();
    assert.equal(f.find("chat-input").value, "Newer draft");
    assert.deepEqual(Array.from(f.entry.queuedPrompts, (q) => q.text), ["First"]);
    assert.equal(f.entry.queuePaused, true, "a failed message waits for its owner");
    f.dispose();
  }
  {
    // Messages an older session held in the app leave as soon as the Home takes them.
    const f = busyHome();
    await flush();
    f.entry.queuedPrompts = [{ id: 1, text: "Held", attachments: [] }];
    f.update();
    await flush();
    assert.deepEqual(f.prompts.map((p) => [p.text, p.mode]), [["Held", undefined]]);
    f.dispose();
  }
  {
    // A photo's row starts with where the host put it, and a very long message's row is cut short.
    const f = busyHome();
    await flush();
    const long = "가나다라 ".repeat(1500).trim();
    for (const text of ["", "Look at this", long]) {
      if (text !== long) f.entry.attachments = [{ status: "ready", name: "a.png", prepared: { mime: "image/png", data: "AA==" } }];
      await f.send(text);
      f.prompts.at(-1).resolve({ sent: true });
      await flush();
    }
    assert.equal(f.prompts.length, 3);
    assert.equal(f.bubbles().length, 3);
    await f.row({ id: "2", text: "Look elsewhere" }, { id: "3", text: "'/tmp/a b/krill-paste/mobile-0a.png' '/tmp/a b/krill-paste/mobile-0b/O'\"'\"'Brien 1.pdf' Look at this" });
    assert.equal(f.bubbles().length, 2);
    assert.equal(f.bubbles()[0], "Photo", "only its own row settles a photo message");
    await f.row({ id: "4", text: "'/tmp/a b/krill-paste/mobile-0c.png'" });
    assert.equal(f.bubbles().length, 1);
    await f.row({ id: "5", text: long.slice(0, 6000) });
    assert.deepEqual(f.bubbles(), []);
    f.dispose();
  }
  // Everything else keeps its queue: an older daemon, a terminal bot, a bot's other chats and plain agent chats.
  for (const [name, more] of [
    ["an older daemon", { capabilities: { chat_tail: true, chat_composer: true, chat_interrupt: true } }],
    ["a terminal bot", { session: { engine_mode: "pty", pid: 42 } }],
    ["a chat in terminal takeover", { session: { lifecycle: "pty_takeover", pid: 42 } }],
    ["a bot's other chat", { session: { kind: "chat" } }],
    ["a plain agent chat", { botSession: false, getBotSession: undefined, isHomeSession: undefined }],
  ]) {
    const f = busyHome(more);
    await flush();
    f.input("Later");
    const queue = f.find("chat-composer").descendants().find(hasClass("composer-queue"));
    assert.equal(queue.hidden, false, `${name} keeps the queue button`);
    queue.click();
    await flush();
    assert.deepEqual(Array.from(f.entry.queuedPrompts, (q) => q.text), ["Later"], `${name} holds the message`);
    assert.equal(f.prompts.length, 0);
    await f.turn("Done");
    assert.deepEqual(f.prompts.map((p) => p.text), ["Later"], `${name} sends it once the turn ends`);
    f.dispose();
  }
  console.log("PASS bot home parallel sends: instant prompts, one bubble per message until its row, failed text kept, other chats keep their queue");
}
// Messages the daemon sent to a work, and the work's answer, each carry that work's card.
async function botWorkRows() {
  const items = [{ uid: "i5", number: 5, title: "Fix the invoice", status: "working", last_activity_at_ms: 0 }],
    opened = [],
    moves = [];
  let moving = deferred();
  const f = busyHome({
    getBotItems: () => items,
    onOpenBotItem: (item) => opened.push(item.uid),
    onRerouteBotItem: (item, mode) => {
      moves.push([item.uid, mode]);
      return moving.promise;
    },
  });
  await flush();
  await f.row(
    { id: "2", text: "Fix the invoice total", tool_name: "krill:item:parallel", tool_id: "i5", title: "" },
    { id: "3", kind: "tool_call", tool_name: "Bash", tool_id: "t1", text: "ls" },
    { id: "4", text: "Use the new rate", tool_name: "krill:item:steer", tool_id: "i5" },
    { id: "5", text: "And the footer", tool_name: "krill:item:queue", tool_id: "i5" },
    { id: "6", kind: "assistant", text: "**#5 Fix the invoice**\n\nThe total is fixed.", title: "Fix the invoice", tool_name: "krill:item:result", tool_id: "i5" },
    { id: "7", kind: "tool_call", tool_name: "Bash", tool_id: "t2", text: "pwd" },
  );
  const feed = f.find("chat-feed"),
    cards = () => feed.children.filter((n) => n.dataset?.botNoteId?.startsWith("row:")),
    card = (id) => cards().find((n) => n.dataset.botNoteId === `row:${id}`),
    label = (id) => card(id).children.slice(1).map((n) => n.textContent),
    order = () => feed.children.map((n) => n.dataset?.botNoteId || n._item?.id || n.className).filter((id) => !String(id).includes("divider"));
  assert.deepEqual(order(), ["1", "2", "row:2", "chat-tool-run", "4", "row:4", "5", "row:5", "row:6", "6", "chat-tool-run"], "a card follows each routed message and opens each answer");
  const rowOf = (id) => feed.children.find((n) => n._item?.id === id);
  assert(hasClass("chat-user")(rowOf("2")) && rowOf("2").textContent.includes("Fix the invoice total"), "the owner's words stay the owner's bubble");
  assert(rowOf("6").textContent.startsWith("The total is fixed."), "the answer does not repeat its card's title");
  assert(!f.root.textContent.includes("krill:item"), "no internal name reaches the screen");
  assert(card("2").textContent.startsWith("#5 Fix the invoice"));
  card("6").children[0].click();
  assert.deepEqual(opened, ["i5"], "a tap opens the work");

  // A new work can go back to the chat. Of the messages added to a work only the last one can leave.
  assert.deepEqual(["2", "4", "5", "6"].map(label), [["Merge into chat"], [], ["Split into its own work"], []]);
  card("2").children[1].click();
  await flush();
  assert.deepEqual(moves, [["i5", "merge_into"]]);
  assert.deepEqual(label("2"), [], "the button leaves with the tap");
  moving.resolve(false);
  await flush();
  assert.deepEqual(label("2"), ["Merge into chat"], "and comes back when nothing moved");
  moving = deferred();
  card("5").children[1].click();
  await flush();
  assert.deepEqual(moves.at(-1), ["i5", "split_parallel"]);
  moving.resolve(true);
  await flush();
  assert.deepEqual(label("5"), []);

  // The cards follow the work, and a finished one cannot move.
  items[0] = { ...items[0], status: "done", closed_at_ms: 1 };
  f.setBotItems(items);
  assert.deepEqual(["2", "4", "5", "6"].flatMap(label), []);
  assert(["2", "6"].every((id) => card(id).textContent.includes("Done")));
  assert.deepEqual(f.errors, []);
  f.dispose();

  // Without parallel work on the host the cards still read well and offer nothing the host cannot do.
  const old = busyHome({ getBotItems: () => [], capabilities: { chat_tail: true }, onOpenBotItem: (item) => opened.push(item.uid) });
  await flush();
  await old.row({ id: "2", text: "Fix the invoice total", tool_name: "krill:item:parallel", tool_id: "i5" });
  const only = old.find("chat-feed").children.find((n) => n.dataset?.botNoteId === "row:2");
  assert.equal(only.children.length, 1);
  assert(only.textContent.startsWith("Fix the invoice total"), "a work the phone has not loaded is named by its message");
  assert(!/undefined|Unknown/.test(only.textContent), only.textContent);
  only.children[0].click();
  assert.equal(opened.at(-1), "i5");
  old.dispose();
  console.log("PASS bot work rows: owner bubbles, status and answer cards, merge and split on the right rows only");
}
async function delegationAndMentionRegressions() {
  // 1. Missing/failing delegation ID backs off without infinite RPC loops; active polls every 3s;
  //    terminal stops polling; new incoming delegation row resets cooldown.
  {
    let now = 1_700_000_000_000;
    class FakeClock extends Date {
      constructor(...a) {
        if (a.length) super(...a);
        else super(now);
      }
      static now() {
        return now;
      }
    }
    let listCalls = 0;
    let getCalls = 0;
    let failGet = true;
    let delegationStatus = "running";
    let listReturnsRecord = false;
    const f = fixture({
      botSession: true,
      botId: "b-orch",
      getBot: () => ({ id: "b-orch", name: "Orch", can_orchestrate_bots: true }),
      getBots: () => [
        { id: "b-orch", name: "Orch", can_orchestrate_bots: true },
        { id: "b-qa", name: "QABot" },
      ],
      Date: FakeClock,
      capabilities: { chat_tail: true, chat_composer: true, bots_workroom: true },
      handler: async (req) => {
        if (req.action === "chat_poll") {
          return {
            generation: "g-del",
            agent: "claude",
            bound: true,
            page_start: 0,
            next_offset: 1,
            items: [
              {
                id: "d1-created",
                kind: "assistant",
                tool_name: "krill:delegation:created",
                tool_id: "del-1",
                title: "Check build",
                text: "Delegation created: QABot",
              },
            ],
          };
        }
        if (req.action === "bots.delegations.list") {
          listCalls++;
          if (!listReturnsRecord) return { delegations: [] };
          return {
            delegations: [
              {
                delegation_id: "del-1",
                to_bot_id: "b-qa",
                title: "Check build",
                status: delegationStatus,
                updated_at_ms: now,
              },
            ],
          };
        }
        if (req.action === "bots.delegation.get") {
          getCalls++;
          if (failGet) throw Error("not found");
          return {
            delegation: {
              delegation_id: "del-1",
              to_bot_id: "b-qa",
              title: "Check build",
              status: delegationStatus,
              updated_at_ms: now,
            },
          };
        }
        return {};
      },
    });
    const runDueTimers = () => {
      for (const [tid, fn] of [...f.timers.entries()]) {
        if (fn.ms >= 3000) {
          f.timers.delete(tid);
          fn();
        }
      }
    };
    await flush();
    assert.equal(listCalls, 1, "initial render fetches delegations list once");
    assert.equal(getCalls, 1, "missing delegation falls back to get once");

    // Repeated re-render within backoff window must NOT loop RPCs.
    f.update();
    await flush();
    now += 2000;
    runDueTimers();
    await flush();
    assert.equal(listCalls, 1, "missing ID must not re-loop list RPC within backoff");
    assert.equal(getCalls, 1, "failed get must back off instead of retrying every render");

    // Push of a new krill:delegation:* row resets cooldown immediately and reads the active record.
    failGet = false;
    listReturnsRecord = true;
    f.M.chat.onPush({
      push: "chat_delta",
      session: 7,
      data: {
        generation: "g-del",
        bound: true,
        page_start: 1,
        next_offset: 2,
        items: [
          {
            id: "d1-update",
            kind: "assistant",
            tool_name: "krill:delegation:running",
            tool_id: "del-1",
            title: "Check build",
            text: "Delegation running: QABot",
          },
        ],
      },
    });
    await flush();
    assert.equal(listCalls, 2, "new delegation row resets list cooldown");

    // Active delegation refreshes after 3s timer and becomes terminal -> stops polling.
    delegationStatus = "completed";
    now += 3100;
    runDueTimers();
    await flush();
    const listAfterComplete = listCalls;
    const getAfterComplete = getCalls;
    assert(listAfterComplete >= 3, "active delegation refreshes after 3s TTL");

    now += 60000;
    runDueTimers();
    await flush();
    assert.equal(listCalls, listAfterComplete, "completed delegation stops list polling");
    assert.equal(getCalls, getAfterComplete, "completed delegation stops get polling");
    f.dispose();
  }

  // 2. Mention picker preserves choiceIndex across 150ms file results & avoids flicker on unsupported hosts.
  {
    const fileDeferred = deferred();
    const f = fixture({
      botSession: true,
      botId: "b-orch",
      getBot: () => ({ id: "b-orch", name: "Orch", can_orchestrate_bots: true }),
      getBots: () => [
        { id: "b-orch", name: "Orch", can_orchestrate_bots: true },
        { id: "b-alpha", name: "Alpha", slug: "alpha" },
        { id: "b-beta", name: "Beta", slug: "beta" },
      ],
      capabilities: { chat_tail: true, chat_composer: true, mention_files: true },
      handler: async (req) => {
        if (req.action === "chat_poll") {
          return { generation: "g-m", agent: "claude", bound: true, page_start: 0, next_offset: 0, items: [] };
        }
        if (req.action === "mention_files") return fileDeferred.promise;
        return {};
      },
    });
    await flush();
    const input = f.find("chat-input");
    input.value = "@";
    input.selectionStart = 1;
    input.selectionEnd = 1;
    input.dispatchEvent(new Event("input"));
    await flush();
    // Move selection from Alpha (index 0) to Beta (index 1) before 150ms file load resolves.
    input.dispatchEvent(Object.assign(new Event("keydown", { cancelable: true }), { key: "ArrowDown" }));
    const beforeId = input.attrs["aria-activedescendant"] || "";
    assert(beforeId.endsWith("-1"), `expected index 1 selected before file load, got ${beforeId}`);
    for (const [tid, fn] of [...f.timers.entries()]) {
      if (fn.ms === 150) {
        f.timers.delete(tid);
        fn();
      }
    }
    fileDeferred.resolve({ items: [{ path: "src/main.rs" }] });
    await flush();
    const afterId = input.attrs["aria-activedescendant"] || "";
    assert(afterId.endsWith("-1"), `expected Beta selection preserved after file load, got ${afterId}`);
    f.dispose();

    // Unsupported host with 0 bot hits must show No matches immediately without 150ms Searching timer.
    const fNoCap = fixture({
      botSession: true,
      botId: "b-orch",
      getBot: () => ({ id: "b-orch", name: "Orch", can_orchestrate_bots: true }),
      getBots: () => [
        { id: "b-orch", name: "Orch", can_orchestrate_bots: true },
        { id: "b-alpha", name: "Alpha", slug: "alpha" },
      ],
      capabilities: { chat_tail: true, chat_composer: true, mention_files: false },
      handler: async (req) =>
        req.action === "chat_poll"
          ? { generation: "g-m2", agent: "claude", bound: true, page_start: 0, next_offset: 0, items: [] }
          : {},
    });
    await flush();
    const inp2 = fNoCap.find("chat-input");
    inp2.value = "@zzzz_missing";
    inp2.selectionStart = inp2.value.length;
    inp2.selectionEnd = inp2.value.length;
    inp2.dispatchEvent(new Event("input"));
    const has150 = [...fNoCap.timers.values()].some((fn) => fn.ms === 150);
    assert.equal(has150, false, "unsupported host must not schedule 150ms mention_files flicker timer");
    assert(fNoCap.find("chat-composer-suggestions").textContent.includes("No matches"), "unsupported host shows No matches immediately");
    fNoCap.dispose();
  }
  console.log("PASS delegationAndMentionRegressions: backoff, active refresh, terminal stop, push reset, choiceIndex preservation, no unsupported flicker");
}
async function chatStorageHydrateAndDeltaSync() {
  const rpcCalls = [];
  const written = [];
  const stored = {
    key: "scope-test\0" + "7",
    scope: "scope-test",
    host: "h1",
    sessionId: 7,
    at: Date.now() - 1000,
    agent: "claude",
    bound: true,
    offset: 120,
    generation: "gen-1",
    pages: [{ start: 0, next: 120 }],
    items: [{ id: "c1", kind: "assistant", text: "Cached hello" }],
  };
  let nextPollReply = {
    bound: true,
    generation: "gen-1",
    page_start: 120,
    next_offset: 140,
    agent: "claude",
    items: [{ id: "c2", kind: "assistant", text: "Delta world" }],
  };
  const f = fixture({
    capabilities: { chat_tail: true },
    chatStorage: {
      peek: () => null,
      read: async (scope, sid) => (scope === "scope-test" && sid === 7 ? stored : null),
      write: async (rec) => { written.push(rec); return true; },
      remove: async () => true,
    },
    extraCtx: {
      getConnections: () => [{ id: "h1", active: true, cacheScope: "scope-test" }],
    },
    handler: async (req) => {
      rpcCalls.push(req);
      if (req.action === "chat_poll") return nextPollReply;
      return {};
    },
  });
  await flush();
  await flush();
  const findByClass = (node, cls) => {
    if (!node) return null;
    if (String(node.className || "").split(/\s+/).includes(cls)) return node;
    for (const c of node.children || []) {
      const hit = findByClass(c, cls);
      if (hit) return hit;
    }
    return null;
  };
  const firstPoll = rpcCalls.find((r) => r.action === "chat_poll");
  assert(firstPoll, "chat_poll runs after async chatStorage hydration");
  assert.equal(firstPoll.offset, 120, "hydrated chat sends offset delta poll");
  assert.equal(firstPoll.latest, undefined, "hydrated chat omits latest:true on first poll");
  assert.equal(findByClass(f.root, "chat-skeleton").hidden, true, "skeleton stays hidden after IDB hydration");
  assert(findByClass(f.root, "chat-feed").textContent.includes("Cached hello"), "cached message rendered immediately");
  assert(findByClass(f.root, "chat-feed").textContent.includes("Delta world"), "delta message appended");
  // Trigger debounce flush (200ms timer) and verify chatStorage.write received updated transcript.
  for (const [k, fn] of [...f.timers]) { f.timers.delete(k); (typeof fn === "function" ? fn : fn?.fn)?.(); }
  await flush();
  assert(written.length >= 1, "debounced chatStorage.write persists updated transcript");
  assert.equal(written.at(-1).offset, 140, "persisted offset reflects latest delta");
  // Generation mismatch / reset triggers automatic latest:true fallback and refreshes cache.
  rpcCalls.length = 0;
  nextPollReply = { bound: true, generation: "gen-2", reset: true, page_start: 0, next_offset: 10, agent: "claude", items: [{ id: "r1", kind: "assistant", text: "Fresh tail" }] };
  await f.entry.pollNow();
  await flush();
  const polls = rpcCalls.filter((r) => r.action === "chat_poll");
  assert(polls.some((r) => r.latest === true), "generation mismatch falls back to latest:true");
  assert(findByClass(f.root, "chat-feed").textContent.includes("Fresh tail"), "fresh tail replaces stale cache");
  f.dispose();
  console.log("PASS chatStorage instant restore + offset delta poll + generation mismatch fallback");
}
async function chatCacheSafetyRegressions() {
  const findByClass = (node, cls) => {
    if (!node) return null;
    if (String(node.className || "").split(/\s+/).includes(cls)) return node;
    for (const c of node.children || []) {
      const hit = findByClass(c, cls);
      if (hit) return hit;
    }
    return null;
  };
  // 1a. MEDIUM-2: delayed chatStorage.read() cannot restore after clearContext() (clearEpoch guard).
  let resolveRead1;
  const f1 = fixture({
    capabilities: { chat_tail: true },
    chatStorage: {
      peek: () => null,
      read: () => new Promise((r) => { resolveRead1 = r; }),
      write: async () => true,
      remove: async () => true,
    },
    extraCtx: { getConnections: () => [{ id: "h1", active: true, cacheScope: "sc-race" }] },
    handler: async (req) => {
      if (req.action === "chat_poll") return { bound: true, generation: "g1", page_start: 0, next_offset: 0, agent: "claude", items: [] };
      if (req.action === "bots.chat.clear") return { cleared: true, cleared_at_ms: 5000 };
      return {};
    },
  });
  await Promise.resolve();
  assert.equal(typeof resolveRead1, "function", "chatStorage.read started before clearContext");
  await f1.clearContext?.();
  resolveRead1({ scope: "sc-race", host: "h1", sessionId: 7, at: Date.now(), agent: "claude", bound: true, offset: 50, generation: "old", items: [{ id: "stale", kind: "assistant", text: "STALE_AFTER_CLEAR" }] });
  await flush();
  await flush();
  assert(!findByClass(f1.root, "chat-feed").textContent.includes("STALE_AFTER_CLEAR"), "delayed read must not restore cleared cache");
  f1.dispose();
  // 1b. MEDIUM-2: delayed chatStorage.read() cannot restore after chatLocalCache flips false.
  let resolveRead1b;
  const f1b = fixture({
    capabilities: { chat_tail: true },
    chatStorage: {
      peek: () => null,
      read: () => new Promise((r) => { resolveRead1b = r; }),
      write: async () => true,
      remove: async () => true,
    },
    extraCtx: { getConnections: () => [{ id: "h1", active: true, cacheScope: "sc-race2" }] },
    handler: async (req) => {
      if (req.action === "chat_poll") return { bound: true, generation: "g1b", page_start: 0, next_offset: 0, agent: "claude", items: [] };
      return {};
    },
  });
  await Promise.resolve();
  assert.equal(typeof resolveRead1b, "function", "chatStorage.read started before disabling cache");
  (f1b.state.preferences ||= {}).chatLocalCache = false;
  resolveRead1b({ scope: "sc-race2", host: "h1", sessionId: 7, at: Date.now(), agent: "claude", bound: true, offset: 50, generation: "old", items: [{ id: "stale2", kind: "assistant", text: "STALE_AFTER_DISABLE" }] });
  await flush();
  await flush();
  assert(!findByClass(f1b.root, "chat-feed").textContent.includes("STALE_AFTER_DISABLE"), "delayed read must not restore when chatLocalCache=false");
  f1b.dispose();

  // 2. LOW #5: stalled chatStorage.read() does not block startInitialPoll beyond 120ms timer.
  const calls2 = [];
  const f2 = fixture({
    capabilities: { chat_tail: true },
    chatStorage: {
      peek: () => null,
      read: () => new Promise(() => {}), // never resolves
      write: async () => true,
    },
    localDb: { get: () => null, set: () => {}, ready: async () => 0, del: () => {} },
    extraCtx: { getConnections: () => [{ id: "h1", active: true, cacheScope: "sc-stall" }] },
    handler: async (req) => {
      calls2.push(req);
      if (req.action === "chat_poll") return { bound: true, generation: "g2", page_start: 0, next_offset: 5, agent: "claude", items: [{ id: "live", kind: "assistant", text: "Live after timeout" }] };
      return {};
    },
  });
  assert.equal(calls2.filter((r) => r.action === "chat_poll").length, 0, "waits briefly for hydration before timer");
  for (const [k, fn] of [...f2.timers]) { f2.timers.delete(k); (typeof fn === "function" ? fn : fn?.fn)?.(); }
  await flush();
  assert(calls2.some((r) => r.action === "chat_poll"), "120ms hydration timeout triggers initial poll even when IDB hangs");
  assert(findByClass(f2.root, "chat-feed").textContent.includes("Live after timeout"));
  f2.dispose();

  // 3. MEDIUM-3: chatLocalCache=false blocks both localDb and chatStorage reads/writes for chat.
  const dbOps = [];
  const f3 = fixture({
    capabilities: { chat_tail: true },
    localDb: {
      get: () => { dbOps.push("local.get"); return { items: [{ id: "x", kind: "assistant", text: "SHOULD_NOT_LOAD" }], bound: true, offset: 9 }; },
      set: () => { dbOps.push("local.set"); },
      ready: async () => { dbOps.push("local.ready"); return 0; },
      del: () => {},
    },
    chatStorage: {
      peek: () => { dbOps.push("chat.peek"); return null; },
      read: async () => { dbOps.push("chat.read"); return null; },
      write: async () => { dbOps.push("chat.write"); return true; },
    },
    extraCtx: { getConnections: () => [{ id: "h1", active: true, cacheScope: "sc-off" }] },
    handler: async (req) => {
      if (req.action === "chat_poll") return { bound: true, generation: "g3", page_start: 0, next_offset: 3, agent: "claude", items: [{ id: "n1", kind: "assistant", text: "No cache msg" }] };
      return {};
    },
  });
  (f3.state.preferences ||= {}).chatLocalCache = false;
  await f3.entry.pollNow();
  await flush();
  for (const [k, fn] of [...f3.timers]) { f3.timers.delete(k); (typeof fn === "function" ? fn : fn?.fn)?.(); }
  await flush();
  assert(!dbOps.includes("local.set") && !dbOps.includes("chat.write"), "chatLocalCache=false must not write localDb or chatStorage");
  f3.dispose();

  // 4. LOW #10: cleared_at_ms update + non-empty items on delta poll handles page_start:0 and page_start>0 recovery.
  const calls4 = [];
  let pollMode = "init";
  const f4 = fixture({
    capabilities: { chat_tail: true },
    handler: async (req) => {
      if (req.action === "chat_poll") {
        calls4.push(req);
        if (pollMode === "init") return { bound: true, generation: "g4", cleared_at_ms: 1000, page_start: 0, next_offset: 10, agent: "claude", items: [{ id: "i1", kind: "assistant", text: "Before clear" }] };
        if (pollMode === "clear_zero") return { bound: true, generation: "g5", cleared_at_ms: 2000, page_start: 0, next_offset: 5, agent: "claude", items: [{ id: "i2", kind: "assistant", text: "After clear zero" }] };
        if (pollMode === "clear_mid") {
          if (req.latest) return { bound: true, generation: "g6", cleared_at_ms: 3000, page_start: 0, next_offset: 20, agent: "claude", items: [{ id: "i3", kind: "assistant", text: "Recovered after clear" }] };
          return { bound: true, generation: "g6", cleared_at_ms: 3000, page_start: 15, next_offset: 20, agent: "claude", items: [{ id: "partial", kind: "assistant", text: "Partial" }] };
        }
      }
      return {};
    },
  });
  await flush();
  pollMode = "clear_zero";
  await f4.entry.pollNow();
  await flush();
  assert(!findByClass(f4.root, "chat-feed").textContent.includes("Before clear"), "old transcript cleared on cleared_at_ms advance");
  assert(findByClass(f4.root, "chat-feed").textContent.includes("After clear zero"), "new page_start=0 items rendered cleanly");
  calls4.length = 0;
  pollMode = "clear_mid";
  await f4.entry.pollNow();
  await flush();
  assert(calls4.some((r) => r.latest === true), "cleared_at_ms with page_start>0 triggers latest:true recovery");
  assert(findByClass(f4.root, "chat-feed").textContent.includes("Recovered after clear"), "recovered transcript replaces partial slice");
  f4.dispose();
  console.log("PASS chatCacheSafetyRegressions: clearEpoch/pref guards, 120ms timeout, localDb gating, cross-client clear recovery");
}
main().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
