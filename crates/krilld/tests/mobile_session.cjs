// Session screen regressions without a browser or a running app.
"use strict";
const assert = require("node:assert/strict"),
  { getEventListeners } = require("node:events"),
  fs = require("node:fs"),
  path = require("node:path"),
  vm = require("node:vm");
class Element extends EventTarget {
  constructor(tag, text, cls) {
    super();
    this.tag = tag;
    this.textContent = text;
    this.className = cls;
    this.children = [];
    this.dataset = {};
    this.attrs = {};
    this.style = {};
    this.scrollLeft = 0;
    this.scrollTop = 0;
    const classes = new Set((cls || "").split(/\s+/));
    this.classList = {
      toggle: (name, on) => {
        if (on) classes.add(name);
        else classes.delete(name);
      },
      remove: (name) => classes.delete(name),
      contains: (name) => classes.has(name),
    };
  }
  focus() {
    if (this.ownerDocument) this.ownerDocument.activeElement = this;
  }
  append(...nodes) {
    for (const n of nodes) {
      n.parentElement = this;
      this.children.push(n);
    }
  }
  insertBefore(node, before) {
    if (node === before) return;
    node.remove();
    const index = before ? this.children.indexOf(before) : -1;
    node.parentElement = this;
    if (index < 0) this.children.push(node);
    else this.children.splice(index, 0, node);
  }
  prepend(...nodes) {
    for (const n of nodes) n.parentElement = this;
    this.children.unshift(...nodes);
  }
  replaceChildren(...nodes) {
    this.children = [];
    this.append(...nodes);
  }
  setAttribute(k, v) {
    this.attrs[k] = v;
  }
  removeAttribute(k) {
    delete this.attrs[k];
  }
  getAttribute(k) {
    return this.attrs[k];
  }
  get nextSibling() {
    const nodes = this.parentElement?.children || [];
    return nodes[nodes.indexOf(this) + 1] || null;
  }
  querySelector(selector) {
    return this.children
      .flatMap((n) => [n, ...n.descendants()])
      .find((n) =>
        selector === "h1"
          ? n.tag === "h1"
          : selector === "[aria-selected=true]" &&
            n.attrs["aria-selected"] === "true",
      );
  }
  descendants() {
    return this.children.flatMap((n) => [n, ...n.descendants()]);
  }
  contains(node) {
    return node === this || this.descendants().includes(node);
  }
  scrollIntoView() {}
  remove() {
    if (this.parentElement)
      this.parentElement.children = this.parentElement.children.filter(
        (n) => n !== this,
      );
  }
}
const longPressCode = fs
  .readFileSync(path.join(__dirname, "../src/mobile/assets/app.js"), "utf8")
  .split("\n")
  .find((l) => l.includes("function longPress("));
function fixture(
  sessions = [{ id: 7, state: "Working", branch: null }],
  snapshot,
  tablet = false,
  preferences = {},
  options = {},
) {
  const timers = new Map(),
    mounts = [],
    buttons = [],
    sheets = [],
    calls = [],
    routes = [],
    remembered = [],
    created = [],
    abort = new AbortController(),
    wide = new EventTarget(),
    viewport = new EventTarget(),
    windowEvents = new EventTarget();
  wide.matches = tablet;
  const dockSlots = !!options.dockSlot;
  let clock = 0,
    id = 0;
  let resize;
  const docEvents = new EventTarget();
  const doc = {
    activeElement: null,
    hidden: false,
    addEventListener: docEvents.addEventListener.bind(docEvents),
    removeEventListener: docEvents.removeEventListener.bind(docEvents),
    dispatchEvent: docEvents.dispatchEvent.bind(docEvents),
    createElementNS: (_, tag) => new Element(tag),
  };
  const sandbox = {
    addEventListener: windowEvents.addEventListener.bind(windowEvents),
    removeEventListener: windowEvents.removeEventListener.bind(windowEvents),
    dispatchEvent: windowEvents.dispatchEvent.bind(windowEvents),
    visualViewport: viewport,
    ResizeObserver: class {
      constructor(fn) {
        resize = fn;
      }
      observe() {}
      disconnect() {}
    },
    AbortController,
    abort,
    matchMedia: () => wide,
    document: doc,
    setTimeout: (fn, ms) => {
      timers.set(++id, { fn, at: clock + ms });
      return id;
    },
    clearTimeout: (id) => timers.delete(id),
    KrillMobile: {
      terminal: {
        mount(root, options) {
          const port = new Element("div", undefined, "terminal-port"),
            capture = new Element("textarea");
          capture.tagName = "TEXTAREA";
          port.append(capture);
          root.append(port);
          const h = {
            root,
            port,
            capture,
            options,
            focused: 0,
            unmounted: false,
            fitRequests: [],
            fitToPhone(...args) {
              h.fitRequests.push(args);
              return Promise.resolve();
            },
            setInputActive(active) {
              h.inputActive = active;
              if (!active && sandbox.document.activeElement === capture)
                sandbox.document.activeElement = null;
            },
            focus() {
              h.focused++;
              sandbox.document.activeElement = capture;
            },
            unmount() {
              h.unmounted = true;
              options.onStatus({
                phase: "disconnected",
                message: "Disconnected",
              });
            },
          };
          if (dockSlots) {
            h.dockSlot = new Element("div", undefined, "dock-slot");
            root.append(h.dockSlot);
          }
          mounts.push(h);
          options.onStatus({ phase: "connecting" });
          return h;
        },
      },
    },
  };
  vm.createContext(sandbox);
  vm.runInContext(longPressCode, sandbox);
  vm.runInContext(
    fs.readFileSync(
      path.join(__dirname, "../src/mobile/assets/screens/home.js"),
      "utf8",
    ),
    sandbox,
  );
  vm.runInContext(
    fs.readFileSync(
      path.join(__dirname, "../src/mobile/assets/screens/session.js"),
      "utf8",
    ),
    sandbox,
  );
  const group = { key: "g", label: "Workspace", sessions },
    state = {
      groups: new Map([["g", group]]),
      sessions: new Map(sessions.map((s) => [s.id, s])),
      connection: { phase: "ready" },
      preferences,
      drafts: new Map(),
      snapshot,
    };
  const el = (...args) => {
      const n = new Element(...args);
      n.ownerDocument = doc;
      return n;
    },
    ctx = {
      el,
      state,
      route: { groupKey: "g", sessionId: 7 },
      signal: abort.signal,
      button(label, action, cls) {
        const b = el("button", label, cls);
        b.setAttribute("aria-label", label);
        b.action = action;
        buttons.push(b);
        return b;
      },
      header() {
        const h = el("header"),
          copy = el("div");
        copy.append(el("h1"));
        h.append(copy);
        return h;
      },
      icon: () => el("svg"),
      dot: (status) =>
        el("span", undefined, `status-dot ${String(status).toLowerCase()}`),
      longPress: sandbox.longPress,
      groupRoute: (g, id) => {
        if (!g) return "/host/local";
        const s =
          id ?? g.sessions?.find((x) => !x.exited && x.state !== "Exited")?.id;
        return s
          ? `/host/local/group/${g.key}/s/${s}`
          : `/host/local/group/${g.key}`;
      },
      go(r) {
        routes.push(r);
      },
      rerender() {},
      savePreferences(p) {
        Object.assign(state.preferences, p);
      },
      rememberSession: (s, g) => remembered.push([s.id, g.key]),
      error() {},
      photo() {},
      transport: {},
      sheet: (title, entries, description, render) => {
        entries.title = title;
        entries.description = description;
        entries.render = render;
        sheets.push(entries);
      },
      closeSheet() {},
      rpc: async (request) => calls.push(request),
      refresh: async () => {},
      createSession(group, agent, request) {
        calls.push(request);
        created.push([group.key, agent || ""]);
      },
    };
  if (options.chat)
    sandbox.KrillMobile.chat = {
      mount() {
        return { setVisible() {}, update() {}, unmount() {} };
      },
    };
  if (options.sessionKey) ctx.sessionKey = options.sessionKey;
  const root = el("main"),
    view = sandbox.KrillMobile.screens.session(root, ctx);
  function advance(ms) {
    clock += ms;
    for (const [key, t] of [...timers])
      if (t.at <= clock) {
        timers.delete(key);
        t.fn();
      }
  }
  return {
    resize: (width) => resize([{ contentRect: { width } }]),
    view,
    state,
    ctx,
    abort,
    wide,
    root,
    sandbox,
    longPress: sandbox.longPress,
    mounts,
    timers,
    advance,
    buttons,
    sheets,
    calls,
    routes,
    remembered,
    created,
  };
}
async function testDefaultSessionView() {
  const cases = [
    [{}, false, "term"],
    [{}, true, "term"],
    [{ defaultSessionView: "chat" }, true, "chat"],
    [{ defaultSessionView: "term" }, true, "term"],
    [{ defaultSessionView: "invalid" }, true, "term"],
    [{ defaultSessionView: "chat" }, false, "term"],
    [
      { defaultSessionView: "chat", sessionViewModes: { "host:7": "term" } },
      true,
      "term",
    ],
    [
      { defaultSessionView: "term", sessionViewModes: { "host:7": "chat" } },
      true,
      "chat",
    ],
    [
      { defaultSessionView: "chat", sessionViewModes: { "host:7": "invalid" } },
      true,
      "term",
    ],
    [
      { defaultSessionView: "chat", sessionViewModes: { "host:7": null } },
      true,
      "term",
    ],
    [
      {
        defaultSessionView: "term",
        sessionViewModes: { "other-host:7": "chat", 7: "chat" },
      },
      true,
      "term",
    ],
  ];
  for (const [preferences, chat, expected] of cases) {
    const f = fixture(undefined, undefined, false, preferences, {
        chat,
        sessionKey: (id) => "host:" + id,
      }),
      mode = f.buttons.find((b) => b.className === "ghost small mode-toggle");
    assert.equal(
      mode.textContent,
      expected === "chat" ? "Term" : "Chat",
      JSON.stringify(preferences),
    );
    assert.equal(
      f.sandbox.KrillMobile.sessionView(preferences, "host:7", chat),
      expected,
    );
    f.view.cleanup();
  }
  const f = fixture(
    undefined,
    undefined,
    false,
    { defaultSessionView: "chat" },
    { chat: true, sessionKey: (id) => "host:" + id },
  );
  f.buttons.find((b) => b.className === "ghost small mode-toggle").action();
  assert.equal(f.state.preferences.defaultSessionView, "chat");
  assert.equal(f.state.preferences.sessionViewModes["host:7"], "term");
  f.view.cleanup();
  // Restoring an old split must not target a hidden secondary session while the new default opens Chat.
  const split = fixture(
    [
      { id: 7, state: "Working" },
      { id: 8, state: "Working" },
    ],
    undefined,
    true,
    {
      defaultSessionView: "chat",
      tabletSplits: { tabletSplit: { session: 8, active: 1 } },
    },
    { chat: true },
  );
  assert.equal(split.mounts.length, 1);
  assert.equal(split.mounts[0].options.sessionId, 7);
  assert(
    !split.root
      .descendants()
      .some((n) => n.className === "terminal-pane secondary-pane"),
  );
  split.view.cleanup();
  // The existing preference writer persists the field through the existing UI storage key.
  const source = fs
      .readFileSync(path.join(__dirname, "../src/mobile/assets/app.js"), "utf8")
      .split("\n")
      .find((l) => l.includes("function savePreferences(")),
    storage = new Map(),
    context = {
      state: { preferences: {} },
      applyPreferences() {},
      localStorage: {
        getItem: (k) => storage.get(k),
        setItem: (k, v) => storage.set(k, v),
      },
      error(e) {
        throw e;
      },
    };
  vm.createContext(context);
  vm.runInContext(
    source + ';savePreferences({defaultSessionView:"chat"});',
    context,
  );
  assert.equal(
    JSON.parse(storage.get("krill-mobile-ui-v1")).defaultSessionView,
    "chat",
  );
  console.log(
    "PASS device session default storage, scoped per-session precedence, invalid values and unavailable Chat fallback to Term",
  );
}
async function testInstalledQuickActions() {
  const f = fixture(
      [
        { id: 7, agent: "codex", state: "Working", cwd: "/repo" },
        { id: 8, agent: "pi", state: "Waiting", cwd: "/repo" },
      ],
      {
        capabilities: { command_catalog: true },
        quick_commands: [{ name: "Existing", text: "$review " }],
      },
      true,
    ),
    M = f.sandbox.KrillMobile;
  const nodes = (b) => b.descendants(),
    by = (b, label) =>
      nodes(b).find((n) => n.tag === "button" && n.textContent === label),
    flush = async () => {
      for (let i = 0; i < 20; i++) await Promise.resolve();
    },
    body = () => {
      f.buttons.find((b) => b.textContent === "Terminal actions").action();
      f.sheets
        .at(-1)
        .find((e) => e.label === "Quick actions")
        .action();
      const root = f.ctx.el("div");
      f.sheets.at(-1).render(root);
      return root;
    };
  let release;
  f.ctx.rpc = async (request) => {
    f.calls.push(request);
    if (request.action === "save_quick_commands")
      return { quick_commands: request.commands };
    return new Promise((resolve) => {
      release = resolve;
    });
  };
  let b = body();
  by(b, "Find installed skills").action();
  await flush();
  assert.deepEqual(
    f.calls.map((r) => r.session),
    [7],
  );
  const search = nodes(b).find((n) => n.type === "search");
  assert.equal(search.getAttribute("aria-label"), "Search skills and commands");
  assert.equal(f.sandbox.document.activeElement, search);
  assert(!nodes(b).some((n) => n.textContent === "Loading installed skills…"));
  f.advance(1000);
  assert(nodes(b).some((n) => n.textContent === "Loading installed skills…"));
  release({
    supported: true,
    truncated: true,
    items: [
      { name: "Review", text: "$review", description: "Existing command" },
      {
        name: "Deploy <img>",
        text: "$deploy",
        description: "Ship safely <script>",
      },
      { name: "Duplicate", text: "$deploy ", description: "same invocation" },
      { name: "Broken" },
    ],
  });
  await flush();
  assert.equal(
    nodes(b).filter((n) => n.className === "quick-action-card").length,
    2,
  );
  assert(by(b, "Already saved").disabled);
  assert(nodes(b).some((n) => n.textContent === "Ship safely <script>"));
  search.value = "ship safely";
  search.dispatchEvent(new Event("input"));
  assert.equal(
    nodes(b).filter((n) => n.className === "quick-action-card").length,
    1,
  );
  assert.equal(f.calls.length, 1, "filtering reuses catalog");
  await by(b, "Add to quick actions").action();
  assert.equal(f.calls.at(-1).action, "save_quick_commands");
  assert.equal(f.state.snapshot.quick_commands[1].text, "$deploy");
  assert(by(b, "Already saved").disabled);
  assert.equal(f.calls.filter((q) => q.action === "prompt").length, 0);
  search.value = "missing";
  search.dispatchEvent(new Event("input"));
  assert(
    nodes(b).some(
      (n) => n.textContent === "No skills or commands match your search.",
    ),
  );
  const escape = new Event("keydown", { cancelable: true });
  escape.key = "Escape";
  nodes(b)
    .find((n) => n.className === "quick-catalog")
    .dispatchEvent(escape);
  assert(escape.defaultPrevented);
  assert(by(b, "Find installed skills"));
  // A fresh picker loads once, and returning to the saved list invalidates a pending result.
  by(b, "Find installed skills").action();
  await flush();
  by(b, "Back").action();
  release({ supported: true, items: [{ name: "Late", text: "$late" }] });
  await flush();
  assert(!nodes(b).some((n) => n.textContent === "Late"));
  // The actual active split session, rather than the route's primary session, owns the lookup.
  f.buttons.find((n) => n.textContent === "Split terminal").action();
  f.sheets
    .at(-1)
    .find((n) => n.label.endsWith("#8"))
    .action();
  assert.equal(M.activeTerminal.options.sessionId, 8);
  b = body();
  by(b, "Find installed skills").action();
  await flush();
  assert.equal(f.calls.at(-1).session, 8);
  release({
    supported: true,
    items: [
      { name: "Pi skill", text: "/skill:pi-review", description: "Pi only" },
    ],
  });
  await flush();
  await by(b, "Add to quick actions").action();
  assert.equal(f.state.snapshot.quick_commands.at(-1).text, "/skill:pi-review");
  // An active-pane change makes retained catalog rows harmless.
  b = body();
  by(b, "Find installed skills").action();
  await flush();
  const primary = f.root
    .descendants()
    .find(
      (n) =>
        n.className === "ghost pane-title" &&
        n.parentElement.parentElement.dataset.session === 7,
    );
  primary.action();
  release({
    supported: true,
    items: [{ name: "Wrong pane", text: "/skill:wrong" }],
  });
  await flush();
  assert(!nodes(b).some((n) => n.textContent === "Wrong pane"));
  assert(
    nodes(b).some(
      (n) =>
        n.textContent === "Session context changed. Reopen installed skills.",
    ),
  );
  // A same-ID account binding/profile config change is exposed as an opaque server context.
  f.state.sessions.get(7).command_context = "binding-A";
  b = body();
  by(b, "Find installed skills").action();
  await flush();
  release({
    supported: true,
    items: [{ name: "Bound skill", text: "$bound" }],
  });
  await flush();
  const boundAction = by(b, "Add to quick actions"),
    boundCalls = f.calls.length,
    boundTarget = f.state.sessions.get(f.calls.at(-1).session);
  boundTarget.command_context = "binding-B";
  f.view.update();
  assert(!nodes(b).some((n) => n.textContent === "Bound skill"));
  await boundAction.action();
  assert.equal(f.calls.length, boundCalls);
  boundTarget.command_context = "binding-A";
  f.view.update();
  await boundAction.action();
  assert.equal(
    f.calls.length,
    boundCalls,
    "returning to an old opaque context cannot revive the old result",
  );
  for (const [data, message] of [
    [
      { supported: false, items: [] },
      "Installed skills are unavailable for this agent.",
    ],
    [{ supported: true, items: [] }, "No installed skills or commands found."],
  ]) {
    b = body();
    by(b, "Find installed skills").action();
    await flush();
    release(data);
    await flush();
    assert(nodes(b).some((n) => n.textContent === message));
  }
  f.ctx.rpc = async (req) => {
    f.calls.push(req);
    throw Error("private desktop path");
  };
  b = body();
  by(b, "Find installed skills").action();
  await flush();
  assert(
    nodes(b).some(
      (n) =>
        n.textContent ===
        "Could not load installed skills. Reopen to try again.",
    ),
  );
  assert(!nodes(b).some((n) => n.textContent === "private desktop path"));
  // Host scope changes hide late responses and prevent late saves from replacing another desktop's snapshot.
  let host = "A";
  f.ctx.sessionKey = (id) => host + ":" + id;
  f.ctx.rpc = async (req) => {
    f.calls.push(req);
    return new Promise((resolve) => {
      release = resolve;
    });
  };
  b = body();
  by(b, "Find installed skills").action();
  await flush();
  host = "B";
  release({
    supported: true,
    items: [{ name: "Other account", text: "$secret" }],
  });
  await flush();
  assert(!nodes(b).some((n) => n.textContent === "Other account"));
  delete f.state.snapshot.quick_commands;
  assert.equal(
    M.quickCommands.read(f.ctx).length,
    0,
    "legacy/global phone commands never leak into another scoped desktop",
  );
  host = "A";
  assert.equal(
    M.quickCommands.read(f.ctx).length,
    3,
    "own desktop saved cache survives host changes",
  );
  f.state.snapshot.quick_commands = [{ name: "Before save", text: "before" }];
  const saving = M.quickCommands.save(f.ctx, [{ name: "Own", text: "own" }]);
  host = "B";
  f.state.snapshot = {
    quick_commands: [{ name: "Other host", text: "other" }],
  };
  release({ quick_commands: [{ name: "Late normalized", text: "late" }] });
  await saving;
  assert.equal(f.state.snapshot.quick_commands[0].name, "Other host");
  // Route changes and session removal also fence delayed metadata.
  host = "A";
  f.state.snapshot = {
    capabilities: { command_catalog: true },
    quick_commands: [],
  };
  f.sandbox.location = { hash: "#/session" };
  b = body();
  by(b, "Find installed skills").action();
  await flush();
  f.sandbox.location.hash = "#/settings";
  release({ supported: true, items: [{ name: "Old route", text: "$route" }] });
  await flush();
  assert(!nodes(b).some((n) => n.textContent === "Old route"));
  f.sandbox.location.hash = "#/session";
  b = body();
  by(b, "Find installed skills").action();
  await flush();
  f.state.sessions.delete(7);
  release({
    supported: true,
    items: [{ name: "Ended session", text: "$ended" }],
  });
  await flush();
  assert(!nodes(b).some((n) => n.textContent === "Ended session"));
  f.view.cleanup();
  console.log(
    "PASS installed quick actions: active split context, literal CLI invocation, search/cache, dedup, metadata safety, empty/unsupported/error, Escape and stale pane/host/save responses",
  );
}
function testHostViewBudgets() {
  const source = fs
      .readFileSync(path.join(__dirname, "../src/mobile/assets/app.js"), "utf8")
      .split("\n"),
    hostViews = new Map(),
    state = {
      drafts: new Map(),
      chatCache: new Map(),
      titles: new Map(),
      ui: {},
    },
    document = {
      selected: false,
      querySelector(selector) {
        return selector.includes(".chat-opt") && document.selected ? {} : null;
      },
    },
    context = {
      hostViews,
      state,
      document,
      root: { contains: () => true },
      productPending: 0,
      terminalBusy: false,
      activeView: null,
      hostGeneration: 0,
      tabletList: null,
      tabletAbort: null,
      tabletContext: null,
      tabletShell: null,
      screen: { cleanup() {} },
      abort: null,
      transport: null,
      pool: null,
      pendingRecent: null,
      deepLink: null,
      parameters: new URLSearchParams(),
      history: { replaceState() {} },
      location: { pathname: "/", hash: "#/" },
      sessionScope: () => "scope",
      credentials: null,
      endpoint: { selectHost: (id) => ({ device_id: "device-" + id }) },
      group() {},
      M: {
        terminal: { updateBusy: () => context.terminalBusy },
        recentSession: { read: () => null },
      },
    };
  vm.createContext(context);
  vm.runInContext(
    fs.readFileSync(
      path.join(__dirname, "../src/mobile/assets/screens/chat.js"),
      "utf8",
    ),
    context,
  );
  Object.assign(context.M, context.KrillMobile);
  const markers = [
    "const viewKey=",
    "const hostViewPins=",
    "function hostViewPinned(",
    "function hostViewWeight(",
    "function pruneHostViews(",
    "function rememberHostView(",
    "function clearHost(",
    "function activateEntry(",
  ];
  vm.runInContext(
    markers
      .map((marker) => source.find((line) => line.trim().startsWith(marker)))
      .join("\n") +
      "\nglobalThis.H={rememberHostView,pruneHostViews,clearHost,activateEntry};",
    context,
  );
  const H = context.H,
    key = (id, device = "device-" + id) => JSON.stringify([id, device]);
  function put(id, options = {}) {
    Object.assign(state, {
      drafts: new Map(options.draft ? [[7, options.draft]] : []),
      chatCache: new Map([
        [
          7,
          { retainedBytes: options.bytes ?? 4 * 1024 * 1024, ...options.entry },
        ],
      ]),
      titles: new Map(),
      ui: { search: "", filter: "all" },
    });
    document.selected = !!options.selected;
    context.terminalBusy = !!options.history;
    H.rememberHostView(id, "device-" + id);
    document.selected = false;
    context.terminalBusy = false;
  }
  for (let n = 0; n < 40; n++) {
    put("clean-" + n);
    H.pruneHostViews(null);
  }
  assert.equal(hostViews.size, 8, "host count bounded across visits");
  assert(!hostViews.has(key("clean-0")));
  hostViews.clear();
  put("draft", { draft: "unsent" });
  put("photo", { entry: { photo: { status: "ready" } } });
  put("sending", { entry: { sending: true } });
  put("model", { entry: { modelPending: { scope: "same-session" } } });
  put("live", { entry: { live: { items: [] } } });
  put("mounted", { entry: { mounts: 1 } });
  put("selection", { selected: true });
  put("history", { history: true });
  put("question", { entry: { questionDraft: { selected: [1] } } });
  for (let n = 0; n < 20; n++) {
    put("pressure-" + n);
    H.pruneHostViews(key("mounted"));
  }
  for (const id of [
    "draft",
    "photo",
    "sending",
    "model",
    "live",
    "mounted",
    "selection",
    "history",
    "question",
  ])
    assert(hostViews.has(key(id)), id + " pinned");
  assert.equal(hostViews.size, 9);
  hostViews.clear();
  for (let n = 0; n < 6; n++)
    put("heavy-" + n, { bytes: 7 * 1024 * 1024, entry: { mounts: 1 } });
  for (const view of hostViews.values()) view.chatCache.get(7).mounts = 0;
  H.pruneHostViews(null);
  assert.equal(
    hostViews.size,
    4,
    "aggregate weight budget applies below host-count limit",
  );
  hostViews.clear();
  put("same", { draft: "device A" });
  const previous = hostViews.get(key("same")),
    warmActivations = [];
  H.activateEntry({
    id: "same",
    transport: {
      close() {},
      setActive(active) {
        warmActivations.push(active);
      },
    },
    connection: { phase: "ready" },
  });
  assert.deepEqual(warmActivations, [true]);
  assert.equal(state.drafts, previous.drafts);
  assert.equal(state.drafts.get(7), "device A");
  assert.equal(hostViews.keys().next().value, key("same"));
  context.endpoint.selectHost = () => ({ device_id: "other-device" });
  Object.assign(state, {
    drafts: new Map(),
    chatCache: new Map(),
    titles: new Map(),
    ui: {},
  });
  H.activateEntry({
    id: "same",
    transport: { close() {} },
    connection: { phase: "ready" },
  });
  assert.equal(
    state.drafts.size,
    0,
    "device-generation key cannot restore the previous device draft",
  );
  context.activeView = { id: "final", device: "final-device" };
  state.drafts.set(7, "kept by clearHost");
  H.clearHost();
  assert.equal(
    hostViews.get(key("final", "final-device")).drafts.get(7),
    "kept by clearHost",
  );
  assert.equal(state.drafts.size, 0);
  assert.equal(context.transport, null);
  console.log(
    "PASS hostViews count/aggregate LRU budgets, draft/photo/sending/live/mount/selection/history pins, exact device restore and clearHost retention",
  );
}
function testSessionBackSkipsSessionHistory() {
  const source = fs
      .readFileSync(path.join(__dirname, "../src/mobile/assets/app.js"), "utf8")
      .split("\n"),
    entries = ["#/host/mac"],
    context = {
      pendingRecent: null,
      renders: 0,
      endpoint: { profiles: () => [{ id: "mac", active: true }] },
      render() {
        context.renders++;
      },
    };
  let index = 0;
  context.location = { hash: entries[0], pathname: "/", search: "" };
  context.history = {
    replaceState(_, __, url) {
      entries[index] = url.slice(url.indexOf("#"));
    },
    back() {
      index--;
      context.hashchange();
    },
  };
  vm.createContext(context);
  vm.runInContext(
    [
      "let routeStack=",
      "const hostRoute=",
      "const sessionPath=",
      "const go=",
      "function backTo(",
    ]
      .map((marker) => source.find((line) => line.trim().startsWith(marker)))
      .join("\n") +
      `
 globalThis.go=go;globalThis.backTo=backTo;globalThis.stack=()=>routeStack;globalThis.hashchange=()=>{const hash=location.hash||'#/';if(historyBack){routeStack.pop();historyBack=false;routeStack[routeStack.length-1]=hash;}else if(routeStack.at(-2)===hash)routeStack.pop();else if(routeStack.at(-1)!==hash)routeStack.push(hash);render();};`,
    context,
  );
  // A hash assignment pushes a browser entry and fires hashchange.
  Object.defineProperty(context.location, "hash", {
    configurable: true,
    get() {
      return entries[index];
    },
    set(v) {
      if (v === entries[index]) return;
      entries.splice(index + 1, Infinity, v);
      index++;
      context.hashchange();
    },
  });
  const a = "#/host/mac/group/g/s/1",
    b = "#/host/mac/group/g/s/2",
    c = "#/host/mac/group/h/s/3";
  context.go(a.slice(1));
  context.go(b.slice(1));
  context.go(a.slice(1));
  context.go(c.slice(1));
  assert.deepEqual(
    entries,
    ["#/host/mac", c],
    "session-to-session moves replace the session entry instead of stacking",
  );
  context.backTo("/host/local");
  assert.equal(
    entries[index],
    "#/host/mac",
    "Back from a session reached from other sessions lands on the project list",
  );
  assert.equal(index, 0);
  context.go("/git/3");
  context.go(a.slice(1));
  assert.equal(entries.length, 3, "non-session screens still push history");
  console.log(
    "PASS session Back goes straight to the project list even after moving between sessions",
  );
}
function testImeDefersSnapshotUpdates() {
  const source = fs
      .readFileSync(path.join(__dirname, "../src/mobile/assets/app.js"), "utf8")
      .split("\n"),
    document = Object.assign(new EventTarget(), { hidden: false }),
    updates = [],
    context = {
      document,
      routeKey: "#/s",
      location: { hash: "#/s" },
      screen: { update: () => updates.push(document.value) },
      tabletMedia: null,
      state: { preferences: {} },
      tabletList: null,
    };
  vm.createContext(context);
  vm.runInContext(
    ["let imeComposing=", "function update(){"]
      .map((marker) => source.find((line) => line.trim().startsWith(marker)))
      .join("\n") + "\nglobalThis.update=update;",
    context,
  );
  const fire = (type) => document.dispatchEvent(new Event(type));
  document.value = "before";
  context.update();
  fire("compositionstart");
  document.value = "ㅎ";
  context.update();
  document.value = "하";
  context.update();
  assert.deepEqual(
    updates,
    ["before"],
    "no screen update while an IME composition is open",
  );
  fire("compositionend");
  assert.deepEqual(
    updates,
    ["before", "하"],
    "one catch-up update when composition ends",
  );
  fire("compositionend");
  context.update();
  assert.equal(updates.length, 3);
  fire("compositionstart");
  context.update();
  fire("focusout");
  assert.equal(
    updates.length,
    4,
    "blur without compositionend still releases the gate",
  );
  fire("compositionstart");
  fire("compositionend");
  assert.equal(updates.length, 4, "no update when nothing was missed");
  console.log(
    "PASS IME composition defers snapshot screen updates and catches up once",
  );
}
async function testQuickActions() {
  await testQuickActionReconnectAndReorder();
  testSecondarySummaryReconnect();
  const f = fixture(
      [
        { id: 7, state: "Working" },
        { id: 8, state: "Waiting" },
      ],
      {
        quick_commands: [
          { name: "Orchestrate", text: "/krill-orchestration " },
          { name: "Git status", text: "git status" },
        ],
      },
      true,
    ),
    seen = [];
  f.ctx.rpc = async (request) => {
    f.calls.push(request);
    return { quick_commands: request.commands };
  };
  const wire = (h) =>
    (h.insertText = (text) => {
      assert(!text.includes("\r"));
      seen.push([h.options.sessionId, text]);
      return true;
    });
  const first = f.mounts[0];
  wire(first);
  const more = f.buttons.find((b) => b.textContent === "Terminal actions");
  const open = (h) => {
      if (f.mounts.length > 1) {
        const title = f.root
          .descendants()
          .find(
            (n) =>
              n.className === "ghost pane-title" &&
              n.parentElement.parentElement.contains(h.root),
          );
        title?.action();
      }
      more.action();
      f.sheets
        .at(-1)
        .find((e) => e.label === "Quick actions")
        .action();
      const body = new Element("div");
      f.sheets.at(-1).render(body);
      return body;
    },
    all = (body) => body.descendants(),
    by = (body, label) =>
      all(body).find((n) => n.textContent === label && n.tag === "button");
  let body = open(first);
  assert.equal(f.sheets.at(-1).title, "Quick actions");
  assert.equal(
    f.sheets.at(-1).length,
    0,
    "quick actions contain saved commands only",
  );
  let cards = all(body).filter((n) => n.className === "quick-action-insert");
  assert.equal(cards[0].children[0].textContent, "Orchestrate");
  cards[0].action();
  assert.deepEqual(seen, [[7, "/krill-orchestration "]]);
  f.buttons.find((b) => b.textContent === "Split terminal").action();
  f.sheets.at(-1)[0].action();
  const second = f.mounts.at(-1);
  wire(second);
  // A quick-action activation also selects its pane when no pointer event ran first.
  body = open(first);
  all(body)
    .find((n) => n.className === "quick-action-insert")
    .action();
  body = open(second);
  all(body)
    .find((n) => n.className === "quick-action-insert")
    .action();
  assert.deepEqual(seen.slice(-2), [
    [7, "/krill-orchestration "],
    [8, "/krill-orchestration "],
  ]);
  body = open(second);
  by(body, "+ Add").action();
  let fields = all(body),
    name = fields.find((n) => n.tag === "input"),
    text = fields.find((n) => n.tag === "textarea");
  name.value = "Ship";
  text.value = "/ship-dev ";
  await by(body, "Save").action();
  assert.equal(f.calls.at(-1).action, "save_quick_commands");
  assert.equal(f.state.preferences.quickCommands.at(-1).text, "/ship-dev ");
  assert.equal(f.state.snapshot.quick_commands.length, 3);
  by(body, "Edit").action();
  fields = all(body);
  fields.find((n) => n.tag === "input").value = "Prompt";
  fields.find((n) => n.tag === "textarea").value = "Review this\nthen explain";
  await by(body, "Save").action();
  assert.equal(f.state.preferences.quickCommands[0].name, "Prompt");
  assert.equal(f.calls.at(-1).commands[0].text, "Review this\nthen explain");
  await by(body, "Delete").action({ stopPropagation() {} });
  assert.equal(f.state.preferences.quickCommands.length, 2);
  assert.equal(f.calls.at(-1).commands.length, 2);
  let errors = [];
  f.ctx.error = (e) => errors.push(e);
  f.ctx.rpc = async () => {
    throw Error("offline");
  };
  by(body, "+ Add").action();
  fields = all(body);
  fields.find((n) => n.tag === "input").value = "Offline";
  fields.find((n) => n.tag === "textarea").value = "kept locally";
  await by(body, "Save").action();
  assert.equal(errors.length, 1);
  assert.equal(f.state.preferences.quickCommands.at(-1).name, "Offline");
  assert(!f.calls.some((q) => q.action === "prompt"));
  f.view.cleanup();
  // REMOTE-005: delayed save_quick_commands completion or failure from Host A after abort / switch to Host B must never clobber Host B or show a toast on Host B.
  {
    const plain = (v) => JSON.parse(JSON.stringify(v));
    const race = fixture(
        [{ id: 7, state: "Working" }],
        { host: { display_name: "Host A" }, quick_commands: [] },
        false,
      ),
      Q = race.sandbox.KrillMobile.quickCommands;
    let activeHost = "host-a",
      resolveA,
      rejectA2;
    const toastErrors = [];
    race.ctx.sessionKey = (id) => `${activeHost}\n${id}`;
    race.ctx.error = (e) => toastErrors.push(e);
    const cmdA = [{ name: "Host A", text: "echo a" }],
      cmdB = [{ name: "Host B", text: "echo b" }];
    race.ctx.rpc = () =>
      new Promise((r) => {
        resolveA = r;
      });
    const pendingResolve = Q.save(race.ctx, cmdA);
    race.abort.abort();
    activeHost = "host-b";
    race.state.snapshot = {
      host: { display_name: "Host B" },
      quick_commands: cmdB,
    };
    Q.read(race.ctx);
    resolveA({
      quick_commands: [{ name: "Host A normalized", text: "echo a" }],
    });
    await pendingResolve;
    assert.deepEqual(
      plain(race.state.snapshot.quick_commands),
      cmdB,
      "aborted Host A save cannot overwrite Host B snapshot",
    );
    assert.deepEqual(
      plain(race.state.preferences.quickCommands),
      cmdB,
      "aborted Host A save cannot overwrite active quickCommands",
    );
    assert.deepEqual(
      plain(
        race.state.preferences.quickCommandsByHost["host-b\nquickCommands"],
      ),
      cmdB,
    );
    const liveAbort = new AbortController();
    race.ctx.signal = liveAbort.signal;
    activeHost = "host-a";
    race.state.snapshot = {
      host: { display_name: "Host A" },
      quick_commands: cmdA,
    };
    race.ctx.rpc = () =>
      new Promise((_, rej) => {
        rejectA2 = rej;
      });
    const pendingReject = Q.save(race.ctx, cmdA);
    activeHost = "host-b";
    race.state.snapshot = {
      host: { display_name: "Host B" },
      quick_commands: cmdB,
    };
    rejectA2(Error("network down"));
    await pendingReject;
    assert.equal(
      toastErrors.length,
      0,
      "stale Host A failure cannot surface error toast on Host B",
    );
    assert.deepEqual(plain(race.state.snapshot.quick_commands), cmdB);
    // Offline Host C with no snapshot quick_commands does not inherit Host A/B scoped cache.
    activeHost = "host-c";
    race.state.snapshot = { host: { display_name: "Host C" } };
    assert.deepEqual(
      plain(Q.read(race.ctx)),
      [],
      "unvisited offline host does not inherit another host quickCommands",
    );
    // Same-host concurrent snapshot refresh still receives authoritative saved quick_commands.
    activeHost = "host-a";
    race.state.snapshot = {
      host: { display_name: "Host A" },
      quick_commands: [],
    };
    let resolveSame;
    race.ctx.rpc = () =>
      new Promise((r) => {
        resolveSame = r;
      });
    const pendingSame = Q.save(race.ctx, cmdA);
    race.state.snapshot = {
      host: { display_name: "Host A" },
      quick_commands: cmdA,
    };
    resolveSame({ quick_commands: [{ name: "Saved A", text: "echo a" }] });
    await pendingSame;
    assert.deepEqual(plain(race.state.snapshot.quick_commands), [
      { name: "Saved A", text: "echo a" },
    ]);
    race.view.cleanup();
  }
  const fallback = fixture(undefined, {}, false, {
    quickCommands: [{ name: "Fallback", text: "saved prompt" }],
  });
  const fallbackBody = openFallback();
  function openFallback() {
    fallback.buttons.find((b) => b.textContent === "Terminal actions").action();
    fallback.sheets
      .at(-1)
      .find((e) => e.label === "Quick actions")
      .action();
    const b = new Element("div");
    fallback.sheets.at(-1).render(b);
    return b;
  }
  assert(all(fallbackBody).some((n) => n.textContent === "Fallback"));
  fallback.view.cleanup();
  console.log(
    "PASS saved quick actions snapshot/fallback, active split insertion without Enter, add/edit/delete RPC and preferences, offline local retention",
  );
}
async function testQuickActionReconnectAndReorder() {
  const commands = [
      { name: "First", text: "one" },
      { name: "Second", text: "two" },
      { name: "Third", text: "three" },
    ],
    f = fixture(undefined, { quick_commands: commands }),
    Q = f.sandbox.KrillMobile.quickCommands;
  let host = "A";
  f.ctx.sessionKey = (id) => host + ":" + id;
  f.ctx.rpc = async (request) => {
    f.calls.push(request);
    return { quick_commands: request.commands };
  };
  const body = new Element("div"),
    editor = Q.mount(body, f.ctx),
    controls = () =>
      body.descendants().filter((n) => n.className === "quick-action-controls"),
    plain = (v) => JSON.parse(JSON.stringify(v));
  assert.deepEqual(
    controls().map((row) => row.children.map((b) => b.attrs["aria-label"])),
    Array(3).fill(["Move up", "Move down", "Edit", "Delete"]),
  );
  assert.equal(controls()[0].children[0].disabled, true);
  assert.equal(controls()[2].children[1].disabled, true);
  await controls()[0].children[1].action();
  assert.deepEqual(
    plain(Q.read(f.ctx)).map((c) => c.name),
    ["Second", "First", "Third"],
  );
  await controls()[1].children[0].action();
  assert.deepEqual(plain(Q.read(f.ctx)), commands);
  f.ctx.rpc = async () => {
    throw Error("offline");
  };
  await controls()[1].children[1].action();
  const offline = plain(Q.read(f.ctx));
  assert.deepEqual(
    offline.map((c) => c.name),
    ["First", "Third", "Second"],
  );
  f.state.snapshot = { quick_commands: commands };
  editor.update();
  assert.deepEqual(
    plain(Q.read(f.ctx)),
    offline,
    "reconnect snapshot cannot replace unsynced reorder",
  );
  assert.deepEqual(plain(f.state.snapshot.quick_commands), offline);
  host = "B";
  f.state.snapshot = {
    quick_commands: [{ name: "Other desktop", text: "other" }],
  };
  assert.equal(
    Q.read(f.ctx)[0].name,
    "Other desktop",
    "dirty edits stay in their host scope",
  );
  host = "A";
  f.state.snapshot = { quick_commands: commands };
  assert.deepEqual(plain(Q.read(f.ctx)), offline);
  f.ctx.rpc = async (request) => ({ quick_commands: request.commands });
  await Q.save(f.ctx, offline);
  f.state.snapshot = {
    quick_commands: [{ name: "Desktop update", text: "synced" }],
  };
  assert.equal(
    Q.read(f.ctx)[0].name,
    "Desktop update",
    "successful save clears dirty override",
  );
  f.view.cleanup();
  console.log(
    "PASS quick action reorder boundaries, RPC order, offline reorder retained through reconnect and host switches, successful sync clears override",
  );
}
function testSecondarySummaryReconnect() {
  const f = fixture(
      [
        { id: 7, state: "Working" },
        { id: 8, state: "Working" },
      ],
      undefined,
      true,
    ),
    primary = f.mounts[0],
    summary = f.root
      .descendants()
      .find((n) => n.className === "session-summary");
  let transportReconnects = 0;
  f.ctx.transport.reconnect = () => transportReconnects++;
  primary.options.onStatus({ phase: "ready" });
  f.buttons.find((b) => b.textContent === "Split terminal").action();
  f.sheets.at(-1)[0].action();
  const secondary = f.mounts[1];
  assert.equal(
    summary.dataset.reconnectable,
    "true",
    "connecting active secondary overrides ready primary",
  );
  secondary.options.onStatus({
    phase: "error",
    message: "Secondary unavailable",
  });
  assert.equal(summary.children[1].textContent, "Secondary unavailable");
  summary.action();
  assert.equal(
    transportReconnects,
    0,
    "active secondary retry leaves host transport alone",
  );
  assert(secondary.unmounted);
  assert(!primary.unmounted);
  assert.equal(f.mounts.length, 3);
  assert.equal(f.mounts.at(-1).options.sessionId, 8);
  const replacement = f.mounts.at(-1);
  replacement.options.onStatus({ phase: "ready" });
  assert.equal(summary.dataset.reconnectable, undefined);
  primary.options.onStatus({ phase: "error", message: "Primary unavailable" });
  assert.equal(
    summary.dataset.reconnectable,
    undefined,
    "inactive primary cannot mark active ready secondary offline",
  );
  const primaryPane = f.root
    .descendants()
    .find((n) => n.className === "terminal-pane primary-pane");
  primaryPane.dispatchEvent(new Event("pointerdown"));
  assert.equal(summary.children[1].textContent, "Primary unavailable");
  assert.equal(summary.dataset.reconnectable, "true");
  const secondaryPane = f.root
    .descendants()
    .find((n) => n.className === "terminal-pane secondary-pane");
  secondaryPane.dispatchEvent(new Event("pointerdown"));
  assert.equal(summary.dataset.reconnectable, undefined);
  f.state.connection.phase = "disconnected";
  f.view.update();
  summary.action();
  assert.equal(transportReconnects, 1, "host outage retries host transport");
  f.view.cleanup();
  assert.equal(f.timers.size, 0);
  console.log(
    "PASS active split summary status/messages, pane activation and secondary-only reconnect without restarting primary or host",
  );
}
function testSplitContinuity() {
  for (const direction of ["auto", "columns", "rows"])
    for (const active of [0, 1]) {
      const f = fixture(
          [
            { id: 7, state: "Working" },
            { id: 8, state: "Waiting" },
          ],
          undefined,
          true,
        ),
        M = f.sandbox.KrillMobile;
      f.buttons.find((b) => b.textContent === "Split terminal").action();
      f.sheets.at(-1)[0].action();
      const panels = f.root
          .descendants()
          .find((n) => n.className === "session-panels"),
        panes = panels.children,
        control = f.buttons.find(
          (b) => b.className === "ghost split-direction",
        );
      control.action();
      const choices = new Element("div");
      f.sheets.at(-1).render(choices);
      choices
        .descendants()
        .find((n) => n.dataset.direction === direction)
        .action();
      panes[active].dispatchEvent(new Event("pointerdown"));
      const handles = [...f.mounts];
      handles[active].focus();
      handles.forEach((h, i) => {
        h.port.scrollTop = 120 + i * 80;
        h.port.scrollLeft = 15 + i * 10;
      });
      const tabScroll = f.root
        .descendants()
        .find((n) => n.className === "tab-scroll");
      tabScroll.scrollLeft = 73;
      const saved = JSON.stringify(
          f.state.preferences.tabletSplits.tabletSplit,
        ),
        focused = f.sandbox.document.activeElement;
      for (const [width, wide] of [
        [1100, true],
        [390, false],
        [720, false],
        [799, false],
        [800, false],
        [1200, true],
      ]) {
        f.wide.matches = wide;
        f.wide.dispatchEvent(new Event("change"));
        f.resize(width);
        f.sandbox.dispatchEvent(new Event("orientationchange"));
        f.sandbox.dispatchEvent(new Event("resize"));
        f.sandbox.visualViewport.dispatchEvent(new Event("resize"));
        f.view.update();
        assert.equal(
          f.mounts.length,
          2,
          `${direction}/${active}: resize retains both connections`,
        );
        assert(handles.every((h) => !h.unmounted));
        assert.equal(M.activeTerminal, handles[active]);
        assert.equal(f.sandbox.document.activeElement, focused);
        assert.equal(panels.classList.contains("is-split"), true);
        assert(panes.every((p) => p.hidden === false));
        assert.equal(control.parentElement.hidden, false);
        assert.equal(
          panels.dataset.layout,
          direction === "rows" || width < (direction === "columns" ? 721 : 800)
            ? "rows"
            : "columns",
        );
        handles.forEach((h, i) => {
          assert.equal(h.root.children[0], h.port);
          assert.equal(h.port.scrollTop, 120 + i * 80);
          assert.equal(h.port.scrollLeft, 15 + i * 10);
          assert.equal(h.inputActive, i === active);
        });
        assert.equal(tabScroll.scrollLeft, 73);
        assert.equal(
          JSON.stringify(f.state.preferences.tabletSplits.tabletSplit),
          saved,
        );
        assert.equal(f.timers.size, 0);
        assert.equal(f.routes.length, 0);
        assert.equal(f.calls.length, 0);
      }
      f.view.cleanup();
      assert(handles.every((h) => h.unmounted));
      assert.equal(getEventListeners(f.wide, "change").length, 0);
    }
  // A split restored while narrow retains its chosen pane and both mounts too.
  const f = fixture(
    [
      { id: 7, state: "Working" },
      { id: 8, state: "Working" },
    ],
    undefined,
    false,
    {
      tabletSplits: {
        tabletSplit: { session: 8, active: 1, direction: "rows" },
      },
    },
  );
  assert.equal(f.mounts.length, 2);
  assert.equal(f.sandbox.KrillMobile.activeTerminal.options.sessionId, 8);
  f.view.cleanup();
  console.log(
    "PASS auto/columns/rows keep both mounts, focused input, pane selection and scroll across rotation, keyboard and fold widths",
  );
}
function testSplitTabReplacement() {
  for (const active of [0, 1]) {
    const f = fixture(
        [
          { id: 7, state: "Working" },
          { id: 8, state: "Waiting" },
          { id: 9, state: "Done" },
        ],
        undefined,
        true,
      ),
      M = f.sandbox.KrillMobile;
    f.ctx.sessionKey = (id) => "host:" + id; // Replacement preferences use the selected session's scoped key.
    f.buttons.find((b) => b.textContent === "Split terminal").action();
    f.sheets.at(-1)[0].action();
    const panels = f.root
        .descendants()
        .find((n) => n.className === "session-panels"),
      panes = panels.children,
      handles = [...f.mounts],
      inactive = handles[1 - active],
      old = handles[active],
      tabs = () =>
        f.root.descendants().filter((n) => n.className === "session-tab");
    panes[active].dispatchEvent(new Event("pointerdown"));
    inactive.port.scrollTop = 456;
    inactive.port.scrollLeft = 35;
    old.options.onStatus({ phase: "disconnected" });
    tabs()
      .find((n) => n.dataset.session === 9)
      .action();
    const replacement = f.mounts.at(-1);
    assert.equal(f.mounts.length, 3);
    assert.equal(replacement.options.sessionId, 9);
    assert.equal(replacement.options.stateKey, "host:9");
    assert(old.unmounted);
    assert(!inactive.unmounted);
    assert.equal(M.activeTerminal, replacement);
    assert.equal(replacement.inputActive, true);
    assert.equal(inactive.inputActive, false);
    assert.equal(panes[active].dataset.session, 9);
    assert.equal(panes[1 - active].dataset.session, inactive.options.sessionId);
    assert.equal(inactive.root.children[0], inactive.port);
    assert.equal(inactive.port.scrollTop, 456);
    assert.equal(inactive.port.scrollLeft, 35);
    assert.equal(
      tabs().find((n) => n.dataset.session === 9).attrs["aria-selected"],
      "true",
    );
    assert.equal(
      tabs().find((n) => n.dataset.session === inactive.options.sessionId)
        .disabled,
      true,
    );
    const inputChange = replacement.options.onPreferenceChange;
    inputChange({ inputMode: "buffered" });
    assert.equal(f.state.preferences.terminalInputModes["host:9"], "buffered");
    old.options.onTitle("stale title");
    old.options.onStatus({ phase: "disconnected" });
    assert(!f.state.titles.has(9));
    f.advance(65000);
    f.view.update();
    assert.equal(f.mounts.length, 3);
    assert.equal(f.timers.size, 0);
    assert.equal(f.routes.length, 0);
    assert.equal(f.calls.length, 0);
    // The displaced session can be selected again without disturbing the other pane.
    tabs()
      .find((n) => n.dataset.session === old.options.sessionId)
      .action();
    assert(replacement.unmounted);
    assert.equal(M.activeTerminal.options.sessionId, old.options.sessionId);
    assert(!inactive.unmounted);
    assert.equal(f.routes.length, 0);
    f.view.cleanup();
  }
  console.log(
    "PASS third tab replaces either active pane in place, cancels stale retries and preserves the inactive terminal and scroll",
  );
}
async function testSplitChatTabSwitchVisibility() {
  const flush = async () => {
    for (let i = 0; i < 20; i++) await Promise.resolve();
  };
  const chatMounts = [];
  const f = fixture(
    [
      { id: 7, state: "Working", agent: "claude", cwd: "D:\\work\\repo" },
      { id: 8, state: "Waiting", agent: "claude", cwd: "D:\\work\\repo" },
      { id: 9, state: "Done", agent: "claude", cwd: "D:\\work\\repo" },
    ],
    {
      capabilities: { chat_tail: true, chat_composer: true },
    },
    true,
    {},
    { chat: true },
  );
  f.view.cleanup();
  f.buttons.length = 0;
  f.sheets.length = 0;
  f.mounts.length = 0;
  f.routes.length = 0;
  f.sandbox.KrillMobile.chat = {
    mount(mountRoot, opts) {
      const view = new Element("div", undefined, "chat-view"),
        feed = new Element("div", undefined, "chat-feed"),
        composer = new Element("form", undefined, "chat-composer"),
        input = new Element("textarea", undefined, "chat-input"),
        send = new Element("button", "Send", "primary composer-send");
      composer.append(input, send);
      view.append(feed, composer);
      mountRoot.replaceChildren(view);
      const handle = {
        mountRoot,
        sessionId: opts.sessionId,
        visible: !!opts.visible,
        updates: 0,
        unmounted: false,
      };
      chatMounts.push(handle);
      return {
        setVisible(v) {
          handle.visible = !!v;
        },
        setQuestion() {},
        update() {
          handle.updates++;
        },
        unmount() {
          handle.unmounted = true;
        },
      };
    },
  };
  const root = new Element("main");
  const view = f.sandbox.KrillMobile.screens.session(root, f.ctx);
  assert.equal(chatMounts.length, 1);
  assert.equal(chatMounts[0].sessionId, 7);
  assert.equal(chatMounts[0].visible, false);

  // Open split terminal (session 7 in pane 0, session 8 in pane 1), keep activePane === 0.
  f.buttons.find((b) => b.textContent === "Split terminal").action();
  f.sheets.at(-1)[0].action();
  const panels = root
    .descendants()
    .find((n) => n.className === "session-panels");
  panels.children[0].dispatchEvent(new Event("pointerdown"));

  // Switching primary tab in split mode must remount chatHandle via syncViewMode()
  // so chatMount is never left orphaned/empty when switching to Chat later.
  const tabs = () => root.descendants().filter((n) => n.className === "session-tab");
  tabs()
    .find((n) => n.dataset.session === 9)
    .action();
  assert.equal(chatMounts[0].unmounted, true);
  assert.equal(
    chatMounts.length,
    2,
    "selectTab in split mode activePane===0 must remount chatHandle via syncViewMode",
  );
  assert.equal(chatMounts[1].sessionId, 9);
  assert.equal(chatMounts[1].unmounted, false);

  // Toggling to Chat must close split and show .chat-view + .chat-composer for session 9.
  f.buttons.find((b) => b.textContent === "Chat").action();
  const chatMount = chatMounts[1].mountRoot;
  assert.equal(chatMount.hidden, false);
  assert.equal(panels.hidden, true);
  assert.equal(chatMounts[1].visible, true);
  assert(chatMounts[1].updates >= 1);
  assert(chatMount.descendants().some((n) => n.className === "chat-view"));
  assert(chatMount.descendants().some((n) => n.className === "chat-composer"));
  view.cleanup();

  // Integration check with real chat.js: opening split, switching tab 7->9, and switching to Chat renders real composer & view even when unbound.
  const realRoot = new Element("main");
  const realSandbox = f.sandbox;
  realSandbox.Event = Event;
  realSandbox.navigator = { clipboard: { writeText: async () => {} } };
  realSandbox.isSecureContext = true;
  realSandbox.document.body = new Element("body");
  realSandbox.document.hidden = false;
  realSandbox.document.visibilityState = "visible";
  vm.runInContext(
    fs.readFileSync(
      path.join(__dirname, "../src/mobile/assets/screens/chat.js"),
      "utf8",
    ),
    realSandbox,
  );
  f.buttons.length = 0;
  f.sheets.length = 0;
  f.mounts.length = 0;
  f.ctx.route = { groupKey: "g", sessionId: 7 };
  f.ctx.rpc = async (req) =>
    req.action === "chat_poll"
      ? {
          generation: "",
          agent: "claude",
          bound: false,
          items: [],
          next_offset: 0,
          page_start: 0,
          has_more: false,
        }
      : { supported: false };
  f.ctx.act = (fn) => Promise.resolve().then(fn);
  const realView = realSandbox.KrillMobile.screens.session(realRoot, f.ctx);
  f.buttons.find((b) => b.textContent === "Split terminal").action();
  f.sheets.at(-1)[0].action();
  const realPanels = realRoot
    .descendants()
    .find((n) => n.className === "session-panels");
  realPanels.children[0].dispatchEvent(new Event("pointerdown"));
  realRoot
    .descendants()
    .filter((n) => n.className === "session-tab")
    .find((n) => n.dataset.session === 9)
    .action();
  f.buttons.find((b) => b.textContent === "Chat").action();
  await flush();
  const realChatView = realRoot
    .descendants()
    .find((n) => n.className === "chat-view");
  const realComposer = realRoot
    .descendants()
    .find((n) => n.className === "chat-composer");
  assert(realChatView, "real .chat-view must exist after split tab switch + Chat");
  assert(realComposer, "real .chat-composer must exist after split tab switch + Chat");
  assert.equal(realChatView.parentElement.hidden, false);
  assert(!realComposer.hidden);
  assert.equal(
    realRoot.descendants().find((n) => n.className === "primary composer-send").disabled,
    false,
  );
  realView.cleanup();
  console.log(
    "PASS split primary tab switch calls syncViewMode and mounts visible .chat-view + .chat-composer",
  );
}
function testSessionUiUxFixes() {
  // ST-1: park() and syncViewMode() call setVisible(false) BEFORE hiding/detaching mount so scroll anchor can measure rects.
  const order = [];
  const f = fixture(
    [
      { id: 7, state: "Working", title: "A".repeat(90) },
      { id: 8, state: "Working", title: "Second" },
    ],
    undefined,
    false,
    undefined,
    { chat: true },
  );
  f.ctx.setRoute = () => {};
  const m0 = f.mounts[0];
  m0.setVisible = (v) => {
    order.push({ v, hidden: m0.root.hidden, parent: !!m0.root.parentElement });
    return Promise.resolve();
  };
  m0.options.onStatus({ phase: "ready", message: "80 × 24" });
  const modeBtn = f.buttons.find((b) => b.className.includes("mode-toggle"));
  modeBtn.action();
  assert.deepEqual(order.at(-1), { v: false, hidden: false, parent: true }, "ST-1: syncViewMode(chat) calls setVisible(false) while mount is still visible");
  modeBtn.action();
  assert.deepEqual(order.at(-1), { v: true, hidden: false, parent: true }, "ST-1: syncViewMode(term) unhides mount before setVisible(true)");
  const tabsNow = () => f.buttons.filter((b) => b.className === "session-tab");
  tabsNow()[1].action();
  assert.deepEqual(order.at(-1), { v: false, hidden: false, parent: true }, "ST-1: park() calls setVisible(false) before hiding/detaching mount");

  // ST-6: summary exposes button semantics when disconnected and clears them when connected.
  const summary = f.root.descendants().find((n) => n.className === "session-summary");
  assert.equal(summary.dataset.reconnectable, "true");
  assert.equal(summary.attrs.role, "button");
  assert.equal(summary.attrs.tabindex, "0");
  f.mounts.at(-1).options.onStatus({ phase: "ready", message: "80 × 24" });
  assert.equal(summary.dataset.reconnectable, undefined);
  assert.equal(summary.attrs.role, undefined);

  // #11 #13 + ST-3: actions() clamps overly long headings; screenText() sets autofocus=false, uses handle fallback, scrolls to bottom.
  const moreBtn = f.buttons.find((b) => b.textContent === "Terminal actions");
  tabsNow()[0].action();
  moreBtn.action();
  const actSheet = f.sheets.at(-1);
  assert(actSheet.title.length <= 64 && actSheet.title.endsWith("…"), "long actions heading is clamped");
  f.sandbox.KrillMobile.activeTerminal = null;
  m0.text = () => "line1\nline2";
  actSheet.find((e) => e.label === "Select text").action();
  const textBody = new Element("div");
  f.sheets.at(-1).render(textBody);
  const area = textBody.descendants().find((n) => n.className === "screen-text");
  assert.equal(area.dataset.autofocus, "false", "ST-3: screen-text disables sheet autofocus");
  assert.equal(area.value, "line1\nline2", "ST-3: screen-text falls back to handle.text()");

  // ST-7: showTabsSheet sets non-empty aria-label on tab-sheet-main.
  f.buttons.find((b) => b.className.includes("tab-count-btn")).action();
  const tabsBody = new Element("div");
  f.sheets.at(-1).render(tabsBody);
  const mainBtns = tabsBody.descendants().filter((n) => n.className === "tab-sheet-main");
  assert(mainBtns.length === 2 && mainBtns.every((b) => b.attrs["aria-label"]?.includes("·")), "ST-7: tab-sheet-main rows have descriptive aria-label");

  // ST-8: Create Tab button appears dynamically when capabilities.session_create arrives after mount.
  assert(!f.buttons.some((b) => b.className === "tab-add"));
  f.state.snapshot = { capabilities: { session_create: true } };
  f.view.update();
  assert(f.buttons.some((b) => b.className === "tab-add" && !b.hidden), "ST-8: tab-add appears when session_create becomes available");

  // ST-5: draw() early exit on session end cleans up wide listener (no leak).
  f.state.sessions.get(7).exited = true;
  f.view.update();
  assert.equal(getEventListeners(f.wide, "change").length, 0, "ST-5: draw() teardown removes wide media listener");
  f.view.cleanup();
  console.log("PASS ST-1..ST-8 session UI/UX regressions: visibility-before-hide, heading clamp, screen-text autofocus/fallback, summary ARIA, dynamic tab-add, teardown cleanup");
}
function testRexDockTabs() {
  const f = fixture(
    [
      { id: 7, state: "Working", branch: null },
      { id: 8, state: "Waiting", branch: null },
    ],
    undefined,
    false,
    {},
    { dockSlot: true },
  );
  const tabs = f.root
    .descendants()
    .find((n) => String(n.className || "").split(" ").includes("session-tabs"));
  assert.equal(
    tabs.parentElement,
    f.mounts.at(-1).dockSlot,
    "phone tabs sit in the terminal dock, above the key bar",
  );
  assert.equal(tabs.dataset.dock, "true");
  f.buttons
    .filter((b) => b.className === "session-tab")
    .at(-1)
    .action();
  assert.equal(
    tabs.parentElement,
    f.mounts.at(-1).dockSlot,
    "the pill follows the newly shown terminal",
  );
  f.wide.matches = true;
  f.wide.dispatchEvent(new Event("change"));
  assert.notEqual(tabs.parentElement, f.mounts.at(-1).dockSlot);
  assert.equal(tabs.dataset.dock, undefined, "wide screens keep the top tab bar");
  f.wide.matches = false;
  f.wide.dispatchEvent(new Event("change"));
  assert.equal(tabs.parentElement, f.mounts.at(-1).dockSlot);

  // Tablet portrait (820px: >=600px, <1000px) and landscape (1180px: >=1000px) both keep the top tab bar without jumping on rotation.
  {
    const m600 = new EventTarget(),
      m1000 = new EventTarget();
    m600.matches = true;
    m1000.matches = false;
    const f2 = fixture(
      [
        { id: 7, agent: "claude", state: "Working" },
        { id: 8, agent: "codex", state: "Waiting" },
      ],
      undefined,
      false,
      {},
      { dockSlot: true },
    );
    f2.view.cleanup();
    f2.sandbox.matchMedia = (q) => (String(q).includes("600") ? m600 : m1000);
    f2.root.replaceChildren();
    f2.mounts.length = 0;
    const v2 = f2.sandbox.KrillMobile.screens.session(f2.root, f2.ctx);
    const tabs2 = f2.root
      .descendants()
      .find((n) => String(n.className || "").split(" ").includes("session-tabs"));
    assert.equal(tabs2.dataset.dock, undefined, "iPad portrait (>=600px) keeps top tab bar");
    m1000.matches = true;
    m1000.dispatchEvent(new Event("change"));
    assert.equal(tabs2.dataset.dock, undefined, "iPad landscape (>=1000px) keeps top tab bar");
    m600.matches = false;
    m1000.matches = false;
    m600.dispatchEvent(new Event("change"));
    assert.equal(tabs2.dataset.dock, "true", "phone (<600px) uses bottom dock pill");
    v2.cleanup();
  }
  console.log("PASS Rex dock tabs: phone (<600px) pill above key bar, tablet portrait/landscape (>=600px) keep top bar");
}
function testTabSwitchKeepsScreen() {
  const f = fixture([
    { id: 7, state: "Working", branch: null },
    { id: 8, state: "Working", branch: "main" },
  ]);
  const replaced = [],
    tabsNow = () => f.buttons.filter((b) => b.className === "session-tab");
  f.ctx.setRoute = (r) => replaced.push(r);
  const header = f.root.descendants().find((n) => n.tag === "header"),
    git = f.buttons.find((b) =>
      String(b.className || "").includes("session-git-btn"),
    );
  assert.equal(git.hidden, true);
  tabsNow().at(-1).action();
  assert.deepEqual(f.routes, [], "tab switch does not rebuild the screen");
  assert.deepEqual(replaced, ["/host/local/group/g/s/8"]);
  assert.equal(f.mounts.at(-1).options.sessionId, 8);
  assert(f.mounts.at(-2).unmounted, "previous terminal is released");
  assert.equal(
    f.root.descendants().find((n) => n.tag === "header"),
    header,
  );
  assert.equal(git.hidden, false, "header follows the new tab's branch");
  const b = f.mounts.at(-1);
  b.options.onStatus({ phase: "ready", message: "80 × 24" });
  tabsNow()[0].action();
  const a = f.mounts.at(-1);
  assert.equal(a.options.sessionId, 7);
  assert(!b.unmounted, "a ready terminal is parked, not closed");
  assert.equal(b.root.hidden, true);
  assert.equal(b.inputActive, false);
  const pane0Mounts = () =>
    f.root
      .descendants()
      .find((n) => n.className === "terminal-pane primary-pane")
      .descendants()
      .filter((n) => n.className === "terminal-mount");
  assert.deepEqual(
    pane0Mounts(),
    [a.root],
    "parked terminal element is detached from primary pane DOM",
  );
  a.options.onStatus({ phase: "ready", message: "80 × 24" });
  const count = f.mounts.length;
  tabsNow()[1].action();
  assert.equal(
    f.mounts.length,
    count,
    "returning to a parked tab mounts nothing",
  );
  assert.equal(b.root.hidden, false);
  assert.deepEqual(
    pane0Mounts(),
    [b.root],
    "unparking re-attaches the parked terminal to primary pane DOM",
  );
  assert.equal(b.inputActive, true);
  assert.equal(a.root.hidden, true);
  f.advance(119000);
  assert(!a.unmounted, "a recently hidden terminal stays attached");
  tabsNow()[0].action();
  tabsNow()[1].action();
  f.advance(119000);
  assert(!a.unmounted, "returning to a tab restarts its hidden time");
  f.advance(1000);
  assert(a.unmounted, "a terminal hidden for two minutes is released");
  tabsNow()[0].action();
  const fresh = f.mounts.at(-1);
  assert.equal(fresh.options.sessionId, 7, "the released tab reattaches");
  assert.notEqual(fresh, a);
  fresh.options.onStatus({ phase: "ready", message: "80 × 24" });
  tabsNow()[1].action();
  fresh.options.onStatus({ phase: "disconnected", message: "Disconnected" });
  assert(fresh.unmounted, "a parked terminal that drops is released");
  f.view.cleanup();
  assert(b.unmounted, "cleanup releases the visible terminal");

  const chatSwitch = fixture(
    [
      { id: 7, state: "Working", branch: null },
      { id: 8, state: "Working", branch: "main" },
    ],
    undefined,
    false,
    { sessionViewModes: { "host:8": "chat" } },
    { chat: true, sessionKey: (id) => `host:${id}` },
  );
  const chatReplaced = [];
  chatSwitch.ctx.setRoute = (r) => chatReplaced.push(r);
  chatSwitch.buttons
    .filter((b) => b.className === "session-tab")
    .at(-1)
    .action();
  assert.deepEqual(
    chatReplaced,
    [],
    "switching to a tab whose saved viewMode is chat avoids in-place route update",
  );
  assert.deepEqual(
    chatSwitch.routes,
    ["/host/local/group/g/s/8"],
    "switching to a chat-mode tab navigates via go()",
  );
  chatSwitch.view.cleanup();

  // Split mode primary tab switch parks ready primary tab off-DOM so querySelectorAll(".terminal-mount") stays exact length 2.
  const split = fixture([
    { id: 7, state: "Working", branch: null },
    { id: 8, state: "Working", branch: null },
    { id: 9, state: "Working", branch: null },
  ]);
  split.mounts[0].options.onStatus({ phase: "ready", message: "80 × 24" });
  split.buttons.find((b) => b.textContent === "Split terminal").action();
  split.sheets.at(-1)[0].action();
  split.mounts[1].options.onStatus({ phase: "ready", message: "80 × 24" });
  const splitPanels = split.root
    .descendants()
    .find((n) => n.className === "session-panels");
  const allMounts = () =>
    splitPanels.descendants().filter((n) => n.className === "terminal-mount");
  assert.equal(allMounts().length, 2);
  splitPanels.children[0].dispatchEvent(new Event("pointerdown"));
  const tabById = (id) =>
    split.root
      .descendants()
      .filter((n) => n.className === "session-tab")
      .find((n) => n.dataset.session === id);
  tabById(9).action();
  assert.equal(
    allMounts().length,
    2,
    "switching primary tab in split mode must detach the parked mount instead of leaving 3 .terminal-mount nodes",
  );
  split.mounts.at(-1).options.onStatus({ phase: "ready", message: "80 × 24" });
  const beforeReturnMounts = split.mounts.length;
  tabById(7).action();
  assert.equal(
    split.mounts.length,
    beforeReturnMounts,
    "returning to primary tab 7 in split mode unparks without remounting",
  );
  assert.equal(allMounts().length, 2);
  assert.equal(split.mounts[0].root.hidden, false);
  split.view.cleanup();
  console.log(
    "PASS tab switch reattaches in place, parks ready terminals, and navigates normally for chat tabs",
  );
}
async function main() {
  await testQuickActions();
  await testDefaultSessionView();
  await testInstalledQuickActions();
  testSplitContinuity();
  testSplitTabReplacement();
  testHostViewBudgets();
  testImeDefersSnapshotUpdates();
  testSessionBackSkipsSessionHistory();
  testTabSwitchKeepsScreen();
  testRexDockTabs();
  testSessionUiUxFixes();
  {
    const f = fixture([
      { id: 7, state: "Working" },
      { id: 8, state: "Done" },
      { id: 9, state: "Exited" },
      { id: 10, state: "Working", exited: true },
    ]);
    assert.deepEqual(
      f.root
        .descendants()
        .filter((n) => n.className === "session-tab")
        .map((n) => n.dataset.session),
      [7, 8],
    );
    f.mounts[0].options.onStatus({ phase: "disconnected" });
    assert.equal(f.timers.size, 1);
    f.state.sessions.get(7).exited = true;
    f.view.update();
    assert.equal(f.routes.at(-1), "/host/local/group/g/s/8");
    assert.equal(f.timers.size, 0);
    f.advance(60000);
    assert.equal(f.mounts.length, 1);
    f.view.cleanup();
  }
  {
    const f = fixture();
    f.state.sessions.delete(7);
    f.view.update();
    assert.equal(
      f.routes.at(-1),
      "/host/local/group/g",
      "missing last session stays in the workspace empty group view",
    );
    f.view.cleanup();
  }
  {
    const f = fixture();
    f.state.groups.clear();
    f.state.sessions.clear();
    f.view.update();
    assert.equal(
      f.routes.at(-1),
      "/host/local",
      "removed workspace leaves without updating the old summary",
    );
    f.view.cleanup();
  }
  {
    const f = fixture();
    f.state.sessions.get(7).state = "Exited";
    f.view.update();
    assert.equal(
      f.routes.at(-1),
      "/host/local/group/g",
      "exited last session stays in the workspace empty group view",
    );
    f.view.cleanup();
  }
  {
    const f = fixture([
      { id: 7, state: "Exited" },
      { id: 8, state: "Working" },
    ]);
    assert.equal(f.mounts.length, 0);
    assert.equal(
      f.routes.length,
      0,
      "initial redirect waits until the screen has mounted",
    );
    await Promise.resolve();
    assert.equal(f.routes.at(-1), "/host/local/group/g/s/8");
  }
  {
    const f = fixture([{ id: 7, state: "Exited" }]);
    f.abort.abort();
    await Promise.resolve();
    assert.equal(
      f.routes.length,
      0,
      "abandoned initial redirects cannot change the route",
    );
  }
  {
    const f = fixture([
      { id: 7, state: "Working" },
      { id: 8, state: "Working" },
    ]);
    f.mounts[0].options.onStatus({ phase: "ended" });
    assert.equal(
      f.routes.length,
      0,
      "exit navigation waits until snapshot pruning finishes",
    );
    await Promise.resolve();
    assert.equal(f.routes.at(-1), "/host/local/group/g/s/8");
    assert.equal(f.calls.length, 0, "exit cleanup never terminates a PTY");
    f.view.cleanup();
  }
  {
    const f = fixture();
    f.mounts[0].options.onStatus({ phase: "ended" });
    f.view.cleanup();
    await Promise.resolve();
    assert.equal(
      f.routes.length,
      0,
      "stale exit callbacks cannot navigate after cleanup",
    );
  }
  {
    const f = fixture(
      [
        { id: 7, state: "Working" },
        { id: 8, state: "Working" },
      ],
      undefined,
      true,
    );
    f.buttons.find((b) => b.textContent === "Split terminal").action();
    f.sheets.at(-1)[0].action();
    const secondary = f.mounts[1];
    secondary.options.onStatus({ phase: "ended" });
    await Promise.resolve();
    assert(secondary.unmounted);
    assert(!f.mounts[0].unmounted);
    assert.equal(f.state.preferences.tabletSplits.tabletSplit, null);
    assert.equal(f.calls.length, 0);
    f.view.cleanup();
  }
  console.log(
    "PASS exited tabs disappear; selected/missing/stream-ended sessions leave for a live tab or workspaces; split exits preserve the other PTY",
  );

  {
    const sessions = Array.from({ length: 64 }, (_, n) => ({
        id: n + 7,
        agent: "codex",
        state: "Working",
      })),
      f = fixture(sessions);
    const initial = f.buttons.filter((b) => b.className === "session-tab"),
      marks = initial.map((b) => b.children[1]);
    for (let i = 0; i < 100; i++) f.view.update();
    assert.equal(
      f.buttons.filter((b) => b.className === "session-tab").length,
      64,
    );
    assert(initial.every((tab, i) => tab.children[1] === marks[i]));
    const removed = sessions[63],
      down = new Event("pointerdown");
    down.button = 0;
    initial[63].dispatchEvent(down);
    assert.equal(f.timers.size, 1);
    f.state.groups.get("g").sessions = sessions.slice(0, 63);
    f.state.sessions.delete(removed.id);
    f.view.update();
    assert.equal(f.timers.size, 0, "removed tab cancels pending long press");
    f.view.cleanup();
    console.log(
      "PASS 64 keyed tabs x100 updates: new buttons/icons 0, removed-tab handlers cleaned",
    );
  }

  {
    const f = fixture(
        [
          { id: 7, state: "Working" },
          { id: 8, state: "Working" },
        ],
        undefined,
        true,
      ),
      M = f.sandbox.KrillMobile;
    const width = (value) => {
      f.wide.matches = value;
      f.wide.dispatchEvent(new Event("change"));
    };
    const first = f.mounts[0];
    first.options.onStatus({ phase: "ready" });
    f.buttons.find((b) => b.textContent === "Split terminal").action();
    assert.equal(f.sheets.at(-1).length, 1);
    assert(f.sheets.at(-1)[0].label.endsWith("#8"));
    f.sheets.at(-1)[0].action();
    const second = f.mounts[1];
    assert.equal(M.activeTerminal, second);
    assert.equal(second.options.preferences.fitToPhone, true);
    assert.equal(first.inputActive, false);
    assert.equal(second.inputActive, true);
    width(false);
    assert(!first.unmounted);
    assert(!second.unmounted);
    assert.equal(f.timers.size, 0);
    assert.equal(M.activeTerminal, second);
    width(true);
    const restored = f.mounts[0];
    assert.equal(f.mounts.length, 2);
    assert.equal(restored.options.sessionId, 7);
    assert.equal(M.activeTerminal, second);
    f.root
      .descendants()
      .find((n) => n.className === "terminal-pane primary-pane")
      .dispatchEvent(new Event("pointerdown"));
    width(false);
    assert(!restored.unmounted);
    assert(!second.unmounted);
    assert.equal(M.activeTerminal, restored);
    width(true);
    const next = f.mounts.at(-1);
    next.options.onStatus({ phase: "disconnected" });
    assert.equal(f.timers.size, 1);
    f.state.connection.phase = "disconnected";
    f.view.update();
    f.advance(1000);
    const count = f.mounts.length;
    assert(next.unmounted);
    assert.equal(f.timers.size, 0);
    f.state.connection.phase = "ready";
    f.view.update();
    assert.equal(f.mounts.length, count + 1);
    assert.equal(f.mounts.at(-1).options.sessionId, 8);
    f.root
      .descendants()
      .find((n) => n.className === "terminal-pane secondary-pane")
      .descendants()
      .find((n) => n.textContent === "Close pane")
      .action();
    assert(f.mounts.at(-1).unmounted);
    assert(!restored.unmounted);
    assert.equal(f.calls.length, 0);
    assert.equal(f.state.preferences.tabletSplits.tabletSplit, null);
    f.view.cleanup();
    assert(f.mounts.every((h) => h.unmounted));
    assert.equal(f.timers.size, 0);
  }
  {
    const f = fixture(
      [
        { id: 7, state: "Working" },
        { id: 8, state: "Working" },
      ],
      undefined,
      true,
    );
    f.buttons.find((b) => b.textContent === "Split terminal").action();
    f.sheets.at(-1)[0].action();
    const panels = f.root
        .descendants()
        .find((n) => n.className === "session-panels"),
      control = f.buttons.find((b) => b.className === "ghost split-direction");
    const select = (value) => {
      control.action();
      const body = new Element("div");
      f.sheets.at(-1).render(body);
      const choices = body.descendants().filter((n) => n.dataset.direction);
      assert.equal(
        choices.filter((n) => n.attrs["aria-pressed"] === "true").length,
        1,
      );
      choices.find((n) => n.dataset.direction === value).action();
    };
    f.resize(799);
    assert.equal(panels.dataset.layout, "rows");
    f.resize(800);
    assert.equal(panels.dataset.layout, "columns");
    select("rows");
    f.resize(1200);
    assert.equal(panels.dataset.layout, "rows");
    assert.equal(
      f.state.preferences.tabletSplits.tabletSplit.direction,
      "rows",
    );
    select("columns");
    f.resize(720);
    assert.equal(panels.dataset.layout, "rows");
    assert.equal(control.dataset.fallback, "true");
    f.resize(721);
    assert.equal(panels.dataset.layout, "columns");
    assert.equal(control.dataset.fallback, "false");
    select("auto");
    assert.equal(panels.dataset.layout, "rows");
    f.view.cleanup();
  }
  {
    const f = fixture(
      [
        { id: 7, state: "Working" },
        { id: 8, state: "Waiting" },
        { id: 9, state: "Done" },
      ],
      undefined,
      true,
    );
    f.buttons.find((b) => b.textContent === "Split terminal").action();
    f.sheets.at(-1)[0].action();
    const pane = (cls) =>
        f.root
          .descendants()
          .find((n) => n.className === "terminal-pane " + cls),
      tabs = () =>
        f.root.descendants().filter((n) => n.className === "session-tab");
    assert.equal(
      pane("primary-pane")
        .descendants()
        .filter((n) => n.className === "pane-header").length,
      1,
    );
    assert.equal(
      pane("secondary-pane")
        .descendants()
        .filter((n) => n.className === "pane-header").length,
      1,
    );
    assert.equal(
      pane("secondary-pane")
        .descendants()
        .find((n) => n.className === "ghost pane-title").attrs["aria-pressed"],
      "true",
    );
    assert.equal(tabs().find((n) => n.dataset.session === 7).disabled, true);
    tabs()
      .find((n) => n.dataset.session === 9)
      .action();
    assert.equal(f.mounts.at(-1).options.sessionId, 9);
    assert.equal(pane("secondary-pane").dataset.session, 9);
    assert.equal(f.routes.length, 0);
    pane("primary-pane")
      .descendants()
      .find((n) => n.className === "ghost pane-title")
      .action();
    assert.equal(f.sandbox.KrillMobile.activeTerminal.options.sessionId, 7);
    assert.equal(tabs().find((n) => n.dataset.session === 9).disabled, true);
    tabs()
      .find((n) => n.dataset.session === 8)
      .action();
    assert.equal(f.routes.length, 0);
    assert.equal(pane("primary-pane").dataset.session, 8);
    pane("primary-pane")
      .descendants()
      .find((n) => n.textContent === "Close pane")
      .action();
    assert.equal(f.calls.length, 0);
    assert.equal(f.state.preferences.tabletSplits.tabletSplit, null);
    assert.equal(f.routes.length, 1);
    f.view.cleanup();
  }
  {
    const f = fixture(
      [
        { id: 7, state: "Working" },
        { id: 8, state: "Working" },
      ],
      undefined,
      true,
    );
    f.sandbox.KrillMobile.chat = {
      mount() {
        return {};
      },
    };
    f.buttons.find((b) => b.textContent === "Split terminal").action();
    f.sheets.at(-1)[0].action();
    f.buttons.find((b) => b.className === "ghost small mode-toggle").action();
    assert.equal(f.state.preferences.sessionViewModes[8], "chat");
    assert.equal(f.state.preferences.tabletSplits.tabletSplit, null);
    assert.equal(f.routes.length, 1);
    assert.equal(f.calls.length, 0);
    f.view.cleanup();
  }
  {
    const f = fixture(
        [
          { id: 7, state: "Working" },
          { id: 8, state: "Working" },
        ],
        undefined,
        true,
      ),
      primary = f.mounts[0];
    primary.options.onStatus({ phase: "ready" });
    f.buttons.find((b) => b.textContent === "Split terminal").action();
    f.sheets.at(-1)[0].action();
    const requests = primary.fitRequests.length;
    assert.equal(
      requests,
      1,
      "entering a split fits the existing primary once",
    );
    primary.options.onPreferenceChange({ fitToPhone: false });
    for (let i = 0; i < 5; i++) f.view.update();
    assert.equal(
      primary.fitRequests.length,
      requests,
      "snapshot updates must not undo the PC mode selected in the dock",
    );
    const secondary = f.mounts.at(-1),
      mountCount = f.mounts.length;
    f.wide.matches = false;
    f.wide.dispatchEvent(new Event("change"));
    f.wide.matches = true;
    f.wide.dispatchEvent(new Event("change"));
    assert.equal(
      f.mounts.length,
      mountCount,
      "folding retains both connections",
    );
    secondary.options.onStatus({ phase: "disconnected" });
    f.advance(1000);
    assert.equal(
      f.mounts.at(-1).options.preferences.fitToPhone,
      false,
      "secondary reconnect keeps the saved PC mode",
    );
    assert.equal(
      primary.fitRequests.length,
      requests,
      "unfolding respects the explicit PC mode",
    );
    primary.options.onStatus({ phase: "disconnected" });
    f.advance(1000);
    assert.equal(
      f.mounts.at(-1).options.preferences.fitToPhone,
      false,
      "primary reconnect keeps the saved PC mode",
    );
    f.view.cleanup();
  }
  console.log(
    "PASS split snapshots, folding and reconnect preserve the PC mode selected in the dock",
  );
  console.log(
    "PASS symmetric pane headers, active labels and tab replacement, duplicate PTY disabled and primary close preserves PTY",
  );
  console.log(
    "PASS split direction selection, current choice, persisted state, automatic threshold and minimum pane width",
  );
  console.log(
    "PASS tablet split excludes duplicate PTY, preserves active pane on folding, reconnects after main transport and closes only the view",
  );
  let f = fixture();
  let reconnected = 0;
  f.ctx.transport.reconnect = () => reconnected++;
  const summaryNode = f.root
    .descendants()
    .find((n) => n.className === "session-summary");
  assert.equal(summaryNode.dataset.reconnectable, "true");
  summaryNode.dispatchEvent(new Event("click"));
  assert.equal(
    reconnected,
    1,
    "tapping summary while disconnected triggers transport.reconnect",
  );
  assert.deepEqual(f.remembered.at(-1), [7, "g"]);
  assert.equal(f.mounts.length, 1);
  f.mounts[0].options.onStatus({ phase: "ready" });
  assert.equal(summaryNode.dataset.reconnectable, undefined);
  summaryNode.dispatchEvent(new Event("click"));
  assert.equal(
    reconnected,
    1,
    "tapping summary while connected does not reconnect",
  );
  f.mounts[0].options.onStatus({ phase: "disconnected" });
  assert.equal(summaryNode.dataset.reconnectable, "true");
  for (let n = 0; n < 10; n++) f.view.update();
  assert.equal(f.timers.size, 1);
  f.advance(999);
  assert.equal(f.mounts.length, 1);
  f.advance(1);
  assert.equal(f.mounts.length, 2);
  f.mounts[1].options.onStatus({ phase: "disconnected" });
  f.advance(1999);
  assert.equal(f.mounts.length, 2);
  f.advance(1);
  assert.equal(f.mounts.length, 3);
  f.mounts[2].options.onStatus({ phase: "disconnected" });
  f.view.cleanup();
  f.advance(60000);
  assert.equal(f.mounts.length, 3);
  f.mounts[0].options.onStatus({ phase: "disconnected" });
  assert.equal(f.timers.size, 0);
  f = fixture();
  f.mounts[0].options.onStatus({ phase: "disconnected" });
  f.state.connection.phase = "disconnected";
  f.view.update();
  f.advance(60000);
  assert.equal(f.mounts.length, 1);
  f.state.connection.phase = "ready";
  f.view.update();
  assert.equal(f.mounts.length, 2);
  f.view.cleanup();
  console.log(
    "PASS terminal-only reconnect backoff, generation/cleanup and main connection cancellation",
  );
  // When Terminal handle exposes reconnect(), retry and transport recovery reconnect in-place without unmounting.
  {
    const rc = fixture();
    let reconnects = 0;
    rc.mounts[0].reconnect = () => {
      reconnects++;
    };
    const mountCountBefore = rc.mounts.length;
    rc.mounts[0].options.onStatus({ phase: "disconnected" });
    rc.advance(1000);
    assert.equal(rc.mounts.length, mountCountBefore, "retry reconnects in-place without remounting");
    assert.equal(reconnects, 1, "retry invokes handle.reconnect() once");
    assert.equal(rc.mounts[0].unmounted, false, "in-place retry never unmounts existing Terminal");
    rc.mounts[0].options.onStatus({ phase: "disconnected" });
    rc.state.connection.phase = "disconnected";
    rc.view.update();
    rc.state.connection.phase = "ready";
    rc.view.update();
    assert.equal(rc.mounts.length, mountCountBefore, "transport recovery reconnects in-place without remounting");
    assert.equal(reconnects, 2, "transport recovery invokes handle.reconnect()");
    assert.equal(rc.mounts[0].unmounted, false, "in-place transport recovery preserves Terminal instance");
    rc.view.cleanup();
    console.log("PASS session retry and transport recovery reconnect in-place when Terminal handle exposes reconnect()");
  }
  // Retry backoff caps at 15s and visibilitychange / online immediately reconnect a disconnected terminal.
  {
    const rc = fixture();
    let reconnects = 0;
    rc.mounts[0].reconnect = () => {
      reconnects++;
    };
    // Back off 1s -> 2s -> 4s -> 8s -> 15s (capped, never 16s..65s).
    for (const delay of [1000, 2000, 4000, 8000, 15000, 15000]) {
      rc.mounts[0].options.onStatus({ phase: "disconnected" });
      const before = reconnects;
      rc.advance(delay - 1);
      assert.equal(reconnects, before, `must wait full ${delay}ms backoff`);
      rc.advance(1);
      assert.equal(reconnects, before + 1, `retry must fire at capped ${delay}ms`);
    }
    // Online event cancels pending 15s timer and reconnects immediately.
    rc.mounts[0].options.onStatus({ phase: "disconnected" });
    const beforeOnline = reconnects;
    rc.sandbox.dispatchEvent(new Event("online"));
    assert.equal(reconnects, beforeOnline + 1, "online triggers immediate terminal reconnect");
    // Visibility return cancels pending timer and reconnects immediately (ignored while hidden).
    rc.mounts[0].options.onStatus({ phase: "disconnected" });
    const beforeVis = reconnects;
    rc.sandbox.document.hidden = true;
    rc.sandbox.document.dispatchEvent(new Event("visibilitychange"));
    assert.equal(reconnects, beforeVis, "hidden visibilitychange must not reconnect");
    rc.sandbox.document.hidden = false;
    rc.sandbox.document.dispatchEvent(new Event("visibilitychange"));
    assert.equal(reconnects, beforeVis + 1, "visible return triggers immediate terminal reconnect");
    rc.view.cleanup();
    console.log("PASS session terminal retry caps at 15s and reconnects immediately on online/visibilitychange");
  }
  f = fixture();
  const actions = f.buttons.find((b) => b.textContent === "Terminal actions");
  const replace = (state, branch = null) => {
    const session = { id: 7, state, branch };
    f.state.sessions.set(7, session);
    f.state.groups.set("g", {
      key: "g",
      label: "Latest workspace",
      sessions: [session],
    });
  };
  replace("Waiting", "main");
  actions.action();
  assert.deepEqual(
    Array.from(f.sheets.at(-1), (e) => e.label),
    ["Quick actions", "Select text"],
  );
  f.state.snapshot = { capabilities: { session_close: true } };
  actions.action();
  assert.deepEqual(
    Array.from(f.sheets.at(-1), (e) => e.label),
    ["Quick actions", "Select text", "Close terminal"],
  );
  assert.equal(f.sheets.at(-1).at(-1).danger, true);
  f.view.cleanup();
  console.log(
    "PASS simplified Terminal actions menu keeps Quick actions, Select text and capability-gated danger Close terminal",
  );
  f = fixture([
    {
      id: 7,
      state: "Waiting",
      branch: null,
      lines: ["Do you want to proceed?", "❯ 1. Yes"],
    },
  ]);
  {
    let inserted;
    f.buttons.find((b) => b.textContent === "Terminal actions").action();
    const sheet = f.sheets.at(-1);
    sheet.render({
      querySelector: (s) =>
        s === "h2"
          ? {
              after: (n) => {
                inserted = n;
              },
            }
          : null,
    });
    assert.equal(inserted.className, "sheet-context");
    assert.equal(inserted.textContent, "Do you want to proceed?\n❯ 1. Yes");
    f.state.sessions.get(7).state = "Working";
    f.buttons.find((b) => b.textContent === "Terminal actions").action();
    assert.equal(f.sheets.at(-1).render, undefined);
    f.view.cleanup();
  }
  console.log("PASS approval sheet shows latest lines above actions");
  f = fixture(undefined, { capabilities: { session_create: true } });
  f.ctx.rpc = async (r) => {
    f.calls.push(r);
    return { session: 42 };
  };
  f.ctx.groupRoute = (_, id) => `/s/${id}`;
  const add = f.buttons.find((b) => b.textContent === "Create Tab");
  await add.action();
  let sheet = f.sheets.at(-1),
    body = new Element("div");
  assert.equal(sheet.title, "New session");
  assert.equal(sheet.length, 0);
  sheet.render(body);
  assert.deepEqual(
    body.children.map((b) => b.className),
    [
      "segmented new-tab-mode",
      "new-tab-grid",
      "sheet-group new-tab-terminal-group",
    ],
  );
  assert.equal(
    body.children[0].children.find((b) => b.dataset.mode === "term").getAttribute("aria-pressed"),
    "true",
    "newSession defaults to CLI/term when defaultSessionView is unset",
  );
  const tiles = body.children[1].children;
  assert.deepEqual(
    tiles.map((b) => [
      b.children[1].textContent,
      b.className,
      b.children[0].attrs.class,
    ]),
    [
      ["Claude Code", "new-tab-tile", "agent-icon claude"],
      ["Codex", "new-tab-tile", "agent-icon codex"],
    ],
  );
  const cliBtn = body.children[0].children.find((b) => b.dataset.mode === "term");
  cliBtn.action();
  assert.equal(cliBtn.getAttribute("aria-pressed"), "true");
  await tiles[0].action();
  assert.equal(f.state.ui.newTabMode, "term");
  assert.equal(
    JSON.stringify(f.calls.at(-1)),
    '{"action":"create_terminal","cwd_session":7,"agent":"claude"}',
  );
  assert.deepEqual(f.created.at(-1), ["g", "claude"]);
  await add.action();
  body = new Element("div");
  f.sheets.at(-1).render(body);
  await body.children[2].children[0].action();
  assert.equal(
    JSON.stringify(f.calls.at(-1)),
    '{"action":"create_terminal","cwd_session":7}',
  );
  assert.deepEqual(f.created.at(-1), ["g", ""]);
  const tabRow = f.root
    .descendants()
    .find((n) => n.className === "session-tabs");
  assert(!tabRow.hidden, "a single session keeps the tab row and its + button");
  f.buttons.find((b) => b.textContent === "Terminal actions").action();
  assert(!f.sheets.at(-1).some((e) => /^New .* session$/.test(e.label)));
  assert(!f.sheets.at(-1).some((e) => e.label === "Create Tab"));
  f.view.cleanup();
  console.log(
    "PASS + opens Orca New Tab sheet (Chat/CLI toggle + agent tiles + Terminal) and hands the picked agent to the shared instant create flow",
  );
  // Header Git shortcut (routes to /git/<id> before :last-child More) and Safari-style .tab-count-btn + Tabs Sheet
  const hdrFx = fixture(undefined, {
    capabilities: { session_create: true, session_close: true },
  });
  const s7 = hdrFx.state.sessions.get(7);
  s7.branch = null;
  hdrFx.view.update();
  const gitBtn = hdrFx.buttons.find((b) =>
    b.className.includes("session-git-btn"),
  );
  assert.equal(gitBtn.hidden, true, "Git header shortcut hides without branch");
  s7.branch = "main";
  const hdrGroup = hdrFx.state.groups.get("g");
  const bgWait = {
    id: 8,
    agent: "codex",
    title: "Background",
    state: "Waiting",
    exited: false,
    cwd: "/repo",
    groupKey: "g",
    branch: "main",
  };
  const bgDone = {
    id: 9,
    agent: "claude",
    title: "Done tab",
    state: "Done",
    exited: false,
    cwd: "/repo",
    groupKey: "g",
    branch: "main",
  };
  hdrFx.state.sessions.set(8, bgWait);
  hdrFx.state.sessions.set(9, bgDone);
  hdrGroup.sessions.push(bgWait, bgDone);
  hdrFx.view.update();
  assert.equal(gitBtn.hidden, false, "Git header shortcut shows with branch");
  const hdrIcons = gitBtn.parentElement.children.filter((n) =>
    String(n.className || "").includes("icon-button"),
  );
  assert.equal(
    hdrIcons.at(-1).textContent,
    "Terminal actions",
    "More button remains :last-child icon-button in session header",
  );
  gitBtn.action();
  assert.equal(hdrFx.routes.at(-1), "/git/7");
  const tabCountBtn = hdrFx.buttons.find((b) =>
    b.className.includes("tab-count-btn"),
  );
  assert.equal(
    tabCountBtn.children[0].textContent,
    "3",
    "tab count shows live tab count",
  );
  assert.equal(
    tabCountBtn.children[1].hidden,
    false,
    "background Waiting tab reveals tab-count alert dot",
  );
  tabCountBtn.action();
  const tabsBody = new Element("div");
  hdrFx.sheets.at(-1).render(tabsBody);
  const headings = tabsBody
    .descendants()
    .filter((n) => String(n.className || "").includes("sheet-section-label"))
    .map((n) => n.textContent);
  assert.deepEqual(headings, ["Needs you", "Working", "Everything else"]);
  assert(
    tabsBody
      .descendants()
      .some((n) => String(n.className || "").includes("tab-sheet-close")),
    "Tabs sheet shows close action when session_close is capable",
  );
  // Closing a background tab via Tabs sheet must ask confirmation and stay on the active tab.
  const closeBtns = tabsBody
    .descendants()
    .filter((n) => String(n.className || "").includes("tab-sheet-close"));
  closeBtns[0].action();
  const confirmSheet = hdrFx.sheets.at(-1);
  assert.equal(confirmSheet.title, "Close terminal?");
  assert.equal(hdrFx.calls.length, 0, "close_terminal waits for confirmation");
  const closingId = confirmSheet.description.match(/#(\d+)/)[1];
  assert.notEqual(closingId, "7", "needs-you bucket puts background tab 8 first");
  hdrFx.ctx.refresh = async () => {
    hdrFx.state.sessions.delete(Number(closingId));
    hdrGroup.sessions = hdrGroup.sessions.filter(
      (s) => s.id !== Number(closingId),
    );
  };
  await confirmSheet.find((e) => e.label === "Close terminal").action();
  assert.deepEqual({ ...hdrFx.calls.at(-1) }, {
    action: "close_terminal",
    session: Number(closingId),
  });
  assert.equal(
    hdrFx.routes.at(-1),
    "/git/7",
    "closing a background tab must not kick user off active session 7",
  );
  hdrFx.view.cleanup();
  f = fixture(undefined, {
    capabilities: { session_create: true },
    agents: [
      { id: "claude", name: "Claude Code" },
      { id: "opencode", name: "OpenCode" },
      { id: "my-bot", name: "My Bot" },
    ],
  });
  f.ctx.rpc = async (r) => {
    f.calls.push(r);
    return { session: 43 };
  };
  await f.buttons.find((b) => b.textContent === "Create Tab").action();
  body = new Element("div");
  f.sheets.at(-1).render(body);
  assert.deepEqual(
    body.children[1].children.map((b) => [
      b.children[1].textContent,
      b.children[0].attrs.class || b.children[0].className,
    ]),
    [
      ["Claude Code", "agent-icon claude"],
      ["OpenCode", "agent-icon opencode"],
      ["My Bot", "agent-icon custom"],
    ],
  );
  assert.equal(body.children[2].children[0].textContent, "Terminal");
  await body.children[1].children[2].action();
  assert.equal(
    JSON.stringify(f.calls.at(-1)),
    '{"action":"create_terminal","cwd_session":7,"agent":"my-bot"}',
  );
  f.view.cleanup();
  f = fixture(undefined, {
    capabilities: { session_create: true },
    agents: [],
  });
  await f.buttons.find((b) => b.textContent === "Create Tab").action();
  body = new Element("div");
  f.sheets.at(-1).render(body);
  assert.deepEqual(
    body.children.map((b) => b.className),
    ["segmented new-tab-mode", "sheet-group new-tab-terminal-group"],
  );
  assert.equal(body.children[1].children[0].textContent, "Terminal");
  f.view.cleanup();
  console.log(
    "PASS + sheet lists snapshot agents (custom profiles included) then Terminal; empty list leaves Terminal only",
  );
  await testTransportAuthRetries();
  console.log(
    "PASS stage-2 transport retry cooldown vs explicit 1008 auth rejection",
  );
  await testPipelinedHandshakeAndPolling();
  console.log(
    "PASS pipelined ClientHello+snapshot before auth reply, hidden-tab skip and live-terminal poll interval",
  );
  f = fixture();
  for (let i = 0; i < 100; i++) f.view.update();
  assert.equal(getEventListeners(f.abort.signal, "abort").length, 0);
  const tab = f.buttons.filter((b) => b.className === "session-tab").at(-1),
    down = new Event("pointerdown");
  down.button = 0;
  tab.dispatchEvent(down);
  assert.equal(f.timers.size, 1);
  f.view.update();
  assert.equal(
    f.timers.size,
    1,
    "keyed redraw preserves an ongoing long press",
  );
  f.advance(500);
  assert.equal(f.sheets.length, 1);
  assert.equal(
    f.buttons.filter((b) => b.className === "session-tab").length,
    1,
    "100 unchanged updates allocate no new tab buttons",
  );
  let stop;
  for (let i = 0; i < 100; i++) {
    stop?.();
    stop = f.longPress(new Element("button"), () => {});
    assert.equal(getEventListeners(f.abort.signal, "abort").length, 1);
  }
  stop();
  assert.equal(getEventListeners(f.abort.signal, "abort").length, 0);
  f.view.cleanup();
  console.log("PASS longPress abort listener cleanup across 100 redraws");
  f = fixture([
    { id: 7, agent: "claude", state: "Waiting" },
    { id: 8, agent: "claude", state: "Working" },
    { id: 9, agent: null, state: "Unknown" },
    { id: 10, agent: "antigravity", state: "Done" },
    { id: 11, agent: "my-bot", state: "Working" },
    { id: 12, state: "Working", exited: true },
    { id: 13, state: "Exited" },
  ]);
  const tabs = () =>
      f.buttons.filter((b) => b.className === "session-tab").slice(-5),
    summary = () =>
      tabs().map((t) => [
        t.children[0].className,
        t.children[1].attrs.class || t.children[1].className,
        t.children[2].textContent,
        t.attrs["aria-label"],
      ]);
  assert.deepEqual(summary(), [
    [
      "status-dot waiting",
      "agent-icon claude",
      "Claude Code",
      "Claude Code · Waiting · Terminal #7",
    ],
    [
      "status-dot working",
      "agent-icon claude",
      "Claude Code 2",
      "Claude Code 2 · Working · Terminal #8",
    ],
    [
      "status-dot unknown",
      "agent-icon",
      "Shell",
      "Shell · Unknown · Terminal #9",
    ],
    [
      "status-dot done",
      "agent-icon agy",
      "Antigravity",
      "Antigravity · Done · Terminal #10",
    ],
    [
      "status-dot working",
      "agent-icon custom",
      "my-bot",
      "my-bot · Working · Terminal #11",
    ],
  ]);
  assert.equal(tabs()[0].children[1].children.length, 1);
  assert.equal(tabs()[3].children[1].children.at(-1).attrs.class, "layer");
  assert.equal(tabs()[4].children[1].textContent, "M");
  assert.deepEqual(
    tabs().map((t) => t.tabIndex),
    [0, -1, -1, -1, -1],
  );
  const strip = tabs()[0].parentElement;
  tabs()[0].focus();
  const key = (k) => {
    const e = new Event("keydown", { cancelable: true });
    e.key = k;
    strip.dispatchEvent(e);
    return e;
  };
  assert(key("ArrowRight").defaultPrevented);
  assert.equal(f.sandbox.document.activeElement, tabs()[1]);
  assert.deepEqual(
    tabs().map((t) => t.tabIndex),
    [-1, 0, -1, -1, -1],
  );
  assert(key("End").defaultPrevented);
  assert.equal(f.sandbox.document.activeElement, tabs()[4]);
  assert.deepEqual(
    tabs().map((t) => t.tabIndex),
    [-1, -1, -1, -1, 0],
  );
  assert(key("ArrowRight").defaultPrevented);
  assert.equal(f.sandbox.document.activeElement, tabs()[0]);
  assert.deepEqual(
    tabs().map((t) => t.tabIndex),
    [0, -1, -1, -1, -1],
  );
  assert(key("ArrowLeft").defaultPrevented);
  assert.equal(f.sandbox.document.activeElement, tabs()[4]);
  assert(key("Home").defaultPrevented);
  assert.equal(f.sandbox.document.activeElement, tabs()[0]);
  strip.scrollLeft = 300;
  f.state.sessions.get(8).state = "Waiting";
  f.view.update();
  assert.equal(tabs()[1].children[0].className, "status-dot waiting");
  assert.equal(tabs()[0].parentElement.scrollLeft, 300);
  f.buttons.find((b) => b.textContent === "Terminal actions").action();
  assert(f.sheets.at(-1).some((e) => e.label === "Select text"));
  f.view.cleanup();
  f = fixture([
    { id: 7, agent: null, state: "Unknown" },
    { id: 8, agent: "codex", state: "Working" },
  ]);
  f.mounts[0].options.onStatus({ phase: "ready" });
  f.mounts[0].options.onTitle("✳ vim notes.md");
  assert.deepEqual(
    tabs()
      .slice(-2)
      .map((t) => t.children[2].textContent),
    ["vim notes.md", "Codex"],
  );
  f.mounts[0].options.onStatus({ phase: "disconnected", typing: true });
  f.advance(1000);
  assert.equal(f.mounts.length, 2);
  assert.equal(f.mounts[1].focused, 0);
  f.mounts[1].options.onStatus({ phase: "ready" });
  assert.equal(f.mounts[1].focused, 1);
  f.mounts[1].options.onStatus({ phase: "ready" });
  assert.equal(f.mounts[1].focused, 1);
  f.view.cleanup();
  f = fixture([
    {
      id: 7,
      agent: "",
      foreground: "/opt/bin/Codex",
      title: "모바일 탭 전환 수정",
      state: "Working",
    },
    { id: 8, agent: "claude", title: "✳ 로그인 오류 수정", state: "Waiting" },
    {
      id: 9,
      agent: "my-bot",
      foreground: "codex",
      title: "Custom task",
      state: "Working",
    },
  ]);
  let identityTabs = f.buttons
    .filter((b) => b.className === "session-tab")
    .slice(-3);
  assert.deepEqual(
    identityTabs.map((t) => [
      t.children[1].attrs.class || t.children[1].className,
      t.children[2].textContent,
    ]),
    [
      ["agent-icon codex", "모바일 탭 전환 수정"],
      ["agent-icon claude", "로그인 오류 수정"],
      ["agent-icon custom", "Custom task"],
    ],
  );
  f.mounts[0].options.onTitle("Codex");
  assert.equal(
    f.buttons.filter((b) => b.className === "session-tab").slice(-3)[0]
      .children[2].textContent,
    "모바일 탭 전환 수정",
  );
  f.state.sessions.get(7).title = "새 작업 제목";
  f.view.update();
  identityTabs = f.buttons
    .filter((b) => b.className === "session-tab")
    .slice(-3);
  assert.equal(identityTabs[0].children[2].textContent, "새 작업 제목");
  f.buttons.find((b) => b.textContent === "Terminal actions").action();
  assert.equal(f.sheets.at(-1).title, "새 작업 제목");
  f.view.cleanup();
  f = fixture([{ id: 7, agent: "zsh", title: "Codex task", state: "Working" }]);
  assert.equal(
    f.buttons.find((b) => b.className === "session-tab").children[1].attrs
      .class,
    "agent-icon codex",
  );
  f.view.cleanup();
  console.log(
    "PASS snapshot titles before visiting tabs, foreground provider fallback, hook/custom identity precedence and title updates",
  );
  console.log(
    "PASS OSC title labels agentless tabs, input refocus after reconnect only when typing",
  );
  console.log(
    "PASS tab provider mark/name, state dot, duplicate numbering and tab-strip scroll kept across updates",
  );
  await testPromptDraftAndInactiveMenu();
  await testHybridChatToggleAndQuestionCards();
  await testInstantCreate();
  await testSplitChatTabSwitchVisibility();
  await testSplitPickerProjectScopeIconsAndNewTerminal();
  await testEmptyWorkspaceGroupAndSplitClosePromotion();
  await require("./mobile_quick_commands.cjs").main(fixture);
  console.log(
    "PASS Hybrid Chat visibility, chat_poll cards, historical answers remain notes until Terminal review, and current diff modal",
  );
}
// 새 세션은 누르는 즉시 /s/new로 옮기고, 응답이 오면 그 자리를 새 세션으로 바꾼다. 스냅샷을 기다리지 않고, 아직 스냅샷에 없는 새 세션 때문에 다른 세션으로 튀지 않는다.
async function testInstantCreate() {
  const anchored = fixture([
      { id: 7, title: "First", state: "Working" },
      { id: 8, title: "Second", state: "Working" },
    ]),
    tabStrip = anchored.root
      .descendants()
      .find((n) => n.className === "tab-scroll");
  tabStrip.clientWidth = 100;
  tabStrip.scrollLeft = 120;
  tabStrip.getBoundingClientRect = () => ({ left: 0, right: 100 });
  for (const [i, tab] of tabStrip.children.entries())
    tab.getBoundingClientRect = () => {
      const grow =
        tabStrip.children[0].children.at(-1).textContent ===
        "A much longer first title"
          ? 40
          : 0;
      const left = (i ? 120 + grow : 0) - tabStrip.scrollLeft;
      return { left, right: left + 120 };
    };
  const visible = tabStrip.children[1],
    oldX = visible.getBoundingClientRect().left;
  anchored.state.sessions.get(7).title = "A much longer first title";
  anchored.view.update();
  assert.equal(visible.getBoundingClientRect().left, oldX);
  assert.equal(tabStrip.scrollLeft, 160);
  anchored.view.cleanup();
  Element.prototype.clientWidth = 1200;
  const wide = fixture(
    [
      { id: 7, state: "Working" },
      { id: 8, state: "Working" },
    ],
    undefined,
    true,
    {
      tabletSplits: {
        tabletSplit: { session: 8, active: 0, direction: "auto" },
      },
    },
  );
  assert.equal(
    wide.root.descendants().find((n) => n.className === "session-panels")
      .dataset.layout,
    "columns",
    "restored wide split starts in columns before ResizeObserver fires",
  );
  wide.view.cleanup();
  delete Element.prototype.clientWidth;

  const lines = fs
      .readFileSync(path.join(__dirname, "../src/mobile/assets/app.js"), "utf8")
      .split("\n"),
    pick = (marker) => {
      const i = lines.findIndex((l) => l.trim().startsWith(marker));
      assert(i >= 0, marker);
      return lines[i];
    };
  const create = lines.findIndex((l) =>
    l.trim().startsWith("function createSession("),
  );
  const source =
    [
      pick("function parseRoute("),
      pick("const groupRoute="),
      pick("function group(data)"),
      pick("let creating=null;"),
      lines[create],
      lines[create + 1],
    ].join("\n") + "\nglobalThis.A={createSession,group,current:()=>creating};";
  const routes = [],
    errors = [],
    backs = [],
    updates = [],
    refreshes = [],
    prewarms = [];
  let reply;
  const location = { hash: "#/host/local/group/g/s/7" },
    sandbox = {
      location,
      M: {},
      hostGeneration: 0,
      state: { expected: new Map() },
      hostRoute: () => "/host/local",
      update: () => updates.push(location.hash),
      error: (e) => errors.push(e.message),
      back: (fallback) => {
        backs.push(fallback);
        location.hash = "#" + fallback;
      },
      go: (path, replace = false) => {
        routes.push([path, replace]);
        location.hash = "#" + path;
      },
      transport: {
        rpc: (request) =>
          new Promise((resolve, reject) => {
            reply = { request, resolve, reject };
          }),
        refresh: () => {
          refreshes.push(1);
          return Promise.resolve();
        },
        prewarmTerminal: () => prewarms.push(1),
      },
    };
  vm.createContext(sandbox);
  vm.runInContext(source, sandbox);
  const A = sandbox.A,
    flush = async () => {
      for (let i = 0; i < 20; i++) await Promise.resolve();
    };
  const snapshot = {
    workspaces: [{ key: "g", label: "Workspace", path: "/repo" }],
    sessions: [{ id: 7, worktree_key: "g", cwd: "/repo", branch: "main" }],
  };
  A.group(snapshot);
  A.createSession(sandbox.state.groups.get("g"), "claude", {
    action: "create_terminal",
    cwd_session: 7,
    agent: "claude",
  });
  assert.deepEqual(routes.at(-1), ["/host/local/group/g/s/new", false]);
  assert.equal(A.current().agent, "claude");
  assert.equal(reply.request.agent, "claude");
  assert.equal(
    prewarms.length,
    1,
    "the terminal socket opens alongside the create request",
  );
  reply.resolve({ session: 42 });
  await flush();
  assert.deepEqual(
    routes.at(-1),
    ["/host/local/group/g/s/42", true],
    "the pending route is replaced in place, not pushed",
  );
  assert.equal(A.current(), null);
  assert.equal(
    refreshes.length,
    1,
    "the snapshot refresh runs after navigation",
  );
  const fresh = sandbox.state.sessions.get(42);
  assert.equal(fresh.agent, "claude");
  assert.equal(fresh.groupKey, "g");
  assert.equal(fresh.branch, "main");
  assert.deepEqual(
    [...sandbox.state.groups.get("g").sessions.map((s) => s.id)],
    [7, 42],
  );
  A.group(snapshot);
  assert(
    sandbox.state.sessions.has(42),
    "a snapshot without the new session keeps it",
  );
  A.group({
    ...snapshot,
    sessions: [
      ...snapshot.sessions,
      {
        id: 42,
        worktree_key: "g",
        cwd: "/repo",
        agent: "claude",
        state: "Working",
      },
    ],
  });
  assert.equal(sandbox.state.sessions.get(42).state, "Working");
  assert.equal(sandbox.state.expected.size, 0);
  // 응답 전에 다른 화면으로 가면 그 화면을 빼앗지 않는다.
  A.createSession(sandbox.state.groups.get("g"), "", {
    action: "create_terminal",
    cwd_session: 7,
  });
  location.hash = "#/host/local";
  reply.resolve({ session: 43 });
  await flush();
  assert.deepEqual(routes.at(-1), ["/host/local/group/g/s/new", false]);
  assert.equal(updates.at(-1), "#/host/local");
  assert(sandbox.state.sessions.has(43));
  // 실패하면 이유를 보이고 이전 화면으로 돌아간다.
  A.createSession(sandbox.state.groups.get("g"), "codex", {
    action: "create_terminal",
    cwd_session: 7,
    agent: "codex",
  });
  reply.reject(Error("Unknown agent"));
  await flush();
  assert.deepEqual(errors, ["Unknown agent"]);
  assert.equal(backs.at(-1), "/host/local/group/g/s/7");
  assert.equal(A.current(), null);
  console.log(
    "PASS new session: instant pending route, in-place replace without waiting for the snapshot, no jump to another session, failure returns",
  );
  // /s/new 화면: 선택된 새 탭과 빈 터미널 면을 바로 그리고, 생성이 끝나면(작업 없음) 작업 공간으로 돌린다.
  const f = fixture();
  f.view.cleanup();
  const job = { group: f.state.groups.get("g"), agent: "codex" };
  let current = job;
  f.ctx.creating = () => current;
  f.ctx.route = { groupKey: "g", sessionId: "new" };
  f.ctx.groupRoute = (g, id) => `/g/${g?.key}/${id ?? ""}`;
  const root = new Element("main"),
    view = f.sandbox.KrillMobile.screens.session(root, f.ctx);
  const tabs = root.descendants().filter((n) => n.className === "session-tab");
  assert.deepEqual(
    tabs.map((n) => [n.attrs["aria-label"], n.attrs["aria-selected"]]),
    [
      ["Shell", "false"],
      ["Codex", "true"],
    ],
  );
  const again = new Element("main");
  f.sandbox.KrillMobile.screens
    .session(again, { ...f.ctx, creating: () => ({ ...job, agent: "" }) })
    .cleanup();
  assert.deepEqual(
    again
      .descendants()
      .filter((n) => n.className === "session-tab")
      .map((n) => n.attrs["aria-label"]),
    ["Shell", "Shell 2"],
    "pending tab uses the real tab numbering",
  );
  assert(root.descendants().some((n) => n.className === "terminal-mount"));
  const dock = root.descendants().find((n) => n.className === "command-dock");
  assert(dock, "pending session reserves the dock before mounting a Terminal");
  assert.equal(dock.attrs["aria-hidden"], "true");
  assert(!root.descendants().some((n) => n.className === "terminal-canvas"));
  assert.equal(
    f.mounts.length,
    1,
    "no terminal attaches before the session exists",
  );
  const summary = root
    .descendants()
    .find((n) => n.className === "session-summary").children[1];
  assert.equal(
    root.descendants().find((n) => n.className === "live-dot").dataset.live,
    "false",
  );
  assert.equal(
    summary.textContent,
    "\u00a0",
    "the summary line keeps its height without wording",
  );
  f.advance(1000);
  assert.equal(summary.textContent, "Connecting…");
  current = null;
  view.update();
  assert.equal(f.routes.at(-1), "/g/g/");
  view.cleanup();
  const chatPendingRoot = new Element("main");
  f.state.preferences = { defaultSessionView: "chat" };
  f.sandbox.KrillMobile.chat = { mount: () => ({ update() {}, unmount() {} }) };
  current = job;
  const chatPendingView = f.sandbox.KrillMobile.screens.session(
    chatPendingRoot,
    f.ctx,
  );
  assert(
    chatPendingRoot
      .descendants()
      .some((n) => n.className === "chat-view pending-chat"),
    "pending session in chat preference renders pending-chat shell instead of terminal",
  );
  assert(
    !chatPendingRoot.descendants().some((n) => n.className === "terminal-mount"),
  );
  assert.equal(
    chatPendingRoot
      .descendants()
      .find((n) => n.className?.includes("mode-toggle"))?.textContent,
    "Term",
  );
  assert.equal(
    chatPendingRoot
      .descendants()
      .find((n) => n.className === "chat-composer")?.attrs["aria-hidden"],
    "true",
  );
  chatPendingView.cleanup();
  console.log(
    "PASS pending session screen: selected new tab and blank terminal/chat surface at once, wording only after 1s",
  );
}
async function testPromptDraftAndInactiveMenu() {
  const event = (el, type, props = {}) => {
    const e = new Event(type, { cancelable: true });
    Object.assign(e, props);
    el.dispatchEvent(e);
    return e;
  };
  const f = fixture(
    [
      { id: 7, state: "Working" },
      { id: 8, state: "Waiting" },
    ],
    { capabilities: { session_close: true } },
  );
  f.sandbox.KrillMobile.chat = {
    mount() {
      return {};
    },
  };
  f.ctx.groupRoute = (_, id) => `/s/${id}`;
  f.buttons.find((b) => b.textContent === "Terminal actions").action();
  assert.deepEqual(
    Array.from(f.sheets.at(-1), (e) => e.label),
    ["Quick actions", "Select text", "Close terminal"],
  );
  const tab = f.buttons.filter((b) => b.className === "session-tab").at(-1);
  event(tab, "contextmenu");
  assert.deepEqual(
    Array.from(f.sheets.at(-1), (e) => e.label),
    ["Close terminal"],
  );
  assert.equal(f.calls.length, 0);
  f.view.cleanup();
  console.log(
    "PASS inactive tab menu restricts actions to Close terminal without view or active-session entries",
  );
}
async function testHybridChatToggleAndQuestionCards() {
  const timers = new Map(),
    mounts = [],
    unmounts = [],
    buttons = [],
    sheets = [],
    calls = [],
    abort = new AbortController();
  let clock = 0,
    id = 0;
  const sandbox = {
    AbortController,
    abort,
    document: { createElementNS: (_, tag) => new Element(tag) },
    setTimeout: (fn, ms) => {
      timers.set(++id, { fn, at: clock + ms });
      return id;
    },
    clearTimeout: (id) => timers.delete(id),
    KrillMobile: {
      terminal: {
        mount(root, options) {
          const h = {
            options,
            visible: options.visible,
            setQuestionActive(v) {
              h.questionActive = v;
            },
            getQuestion() {
              return h.question || null;
            },
            async replyQuestion(token, selected) {
              h.reply = { token, selected: Array.from(selected) };
              h.question = null;
              options.onQuestion(null);
            },
            setVisible(v) {
              h.visible = v;
            },
            unmount() {
              unmounts.push(options.sessionId);
            },
          };
          mounts.push(h);
          options.onStatus({ phase: "ready" });
          return h;
        },
      },
    },
  };
  vm.createContext(sandbox);
  vm.runInContext(longPressCode, sandbox);
  vm.runInContext(
    fs.readFileSync(
      path.join(__dirname, "../src/mobile/assets/screens/chat.js"),
      "utf8",
    ),
    sandbox,
  );
  vm.runInContext(
    fs.readFileSync(
      path.join(__dirname, "../src/mobile/assets/screens/home.js"),
      "utf8",
    ),
    sandbox,
  );
  vm.runInContext(
    fs.readFileSync(
      path.join(__dirname, "../src/mobile/assets/screens/session.js"),
      "utf8",
    ),
    sandbox,
  );
  const session = {
      id: 7,
      state: "Working",
      agent: "claude",
      branch: "main",
      lines: ["● Editing src/lib.rs"],
    },
    shellSession = {
      id: 8,
      state: "Idle",
      agent: "",
      branch: "main",
      lines: ["$"],
    },
    group = { key: "g", label: "Workspace", sessions: [session, shellSession] },
    state = {
      groups: new Map([["g", group]]),
      sessions: new Map([
        [7, session],
        [8, shellSession],
      ]),
      connection: { phase: "ready" },
      preferences: {},
      drafts: new Map(),
    };
  const el = (...args) => new Element(...args);
  const ctx = {
    el,
    state,
    route: { groupKey: "g", sessionId: 7 },
    signal: abort.signal,
    button(label, action, cls) {
      const b = el("button", label, cls);
      b.action = action;
      buttons.push(b);
      return b;
    },
    header() {
      const h = el("header"),
        copy = el("div");
      copy.append(el("h1"));
      h.append(copy);
      return h;
    },
    icon: () => el("svg"),
    dot: (status) =>
      el("span", undefined, `status-dot ${String(status).toLowerCase()}`),
    longPress: sandbox.longPress,
    groupRoute: (g, id) => {
      if (!g) return "/host/local";
      const s =
        id ?? g.sessions?.find((x) => !x.exited && x.state !== "Exited")?.id;
      return s
        ? `/host/local/group/${g.key}/s/${s}`
        : `/host/local/group/${g.key}`;
    },
    go() {},
    rerender() {},
    savePreferences(p) {
      Object.assign(state.preferences, p);
    },
    error() {},
    photo() {},
    transport: {},
    closeSheet() {},
    sheet: (title, entries, _, render) =>
      sheets.push({ title, entries, render }),
    act: (fn) => fn(),
    rpc: async (req) => {
      calls.push(req);
      if (req.action === "chat_poll")
        return {
          agent: "claude",
          bound: true,
          next_offset: 128,
          reset: false,
          items: [
            { kind: "user", text: "Fix bug" },
            {
              kind: "tool_call",
              tool_name: "Edit",
              title: "Update lib",
              file_path: "src/lib.rs",
              text: "src/lib.rs",
            },
            {
              kind: "question",
              title: "Mode",
              text: "Pick one",
              multi_select: false,
              options: [
                { label: "Fast", description: "Quick" },
                { label: "Safe", description: "Thorough" },
              ],
            },
          ],
        };
      if (req.action === "git") return { patch: "+added line" };
      return { sent: true };
    },
    refresh: async () => {},
  };
  const root = el("main");
  const view = sandbox.KrillMobile.screens.session(root, ctx);
  assert.equal(mounts.length, 1);
  const flush = async () => {
    for (let i = 0; i < 10; i++) await Promise.resolve();
  };
  const toggleBtn = buttons.find((b) => b.className?.includes("mode-toggle"));
  // 기본 보기는 에이전트 세션(claude)도 터미널이다. Chat은 사용자가 고르면 열리고 세션별로 저장된다.
  assert.equal(toggleBtn.textContent, "Chat");
  await flush();
  assert(
    calls.some((c) => c.action === "chat_poll" && c.latest === true),
    "prepare the latest chat window while Term is visible",
  );
  const preparedFeed = root
    .descendants()
    .find((n) => n.className === "chat-feed");
  const preparedQuestion = root
    .descendants()
    .find((n) => n.className === "chat-card chat-question");
  buttons.find((b) => b.textContent === "Terminal actions").action();
  assert.deepEqual(
    Array.from(sheets.at(-1).entries, (e) => e.label),
    ["Quick actions", "Select text"],
  );
  toggleBtn.action();
  assert.equal(toggleBtn.textContent, "Term");
  assert.equal(toggleBtn.getAttribute("aria-label"), "Term");
  assert.equal(state.preferences.sessionViewModes[7], "chat");
  assert.equal(mounts[0].visible, false);
  state.snapshot ||= {};
  state.snapshot.quick_commands = [{ name: "Chat skill", text: "/ship-dev " }];
  buttons.find((b) => b.textContent === "Terminal actions").action();
  sheets
    .at(-1)
    .entries.find((e) => e.label === "Quick actions")
    .action();
  assert.equal(
    sheets.at(-1).entries.length,
    0,
    "terminal-only controls stay out of chat",
  );
  const quickBody = el("div");
  sheets.at(-1).render(quickBody);
  const quick = quickBody
      .descendants()
      .find((n) => n.className === "quick-action-insert"),
    beforeQuick = calls.filter((c) => c.action === "prompt").length;
  quick.action();
  assert.equal(
    root.descendants().find((n) => n.className === "chat-input").value,
    "/ship-dev ",
  );
  assert.equal(state.drafts.get(7), "/ship-dev ");
  assert.equal(calls.filter((c) => c.action === "prompt").length, beforeQuick);

  await flush();
  assert(calls.some((c) => c.action === "chat_poll" && c.session === 7));
  const fastOpt = buttons.find((b) => b.textContent?.startsWith("Fast"));
  assert(fastOpt);
  fastOpt.action();
  await flush();
  assert(
    !calls.some(
      (c) => c.action === "answer_question" || c.action === "approve",
    ),
  );
  const diffBtn = buttons.find((b) => b.textContent === "Current diff");
  assert(diffBtn);
  diffBtn.action();
  await flush();
  assert(calls.some((c) => c.action === "git" && c.path === "src/lib.rs"));
  buttons.find((b) => b.textContent === "Terminal actions").action();
  assert.deepEqual(
    Array.from(sheets.at(-1).entries, (e) => e.label),
    ["Quick actions"],
  );
  toggleBtn.action();
  assert.equal(toggleBtn.textContent, "Chat");
  assert.equal(mounts[0].visible, true);
  // [Chat | Term] 전환 시 TerminalAdapter를 언마운트하지 않고 그대로 유지해야 한다(0ms 전환).
  assert.equal(mounts.length, 1);
  assert.equal(unmounts.length, 0);
  toggleBtn.action();
  assert.equal(toggleBtn.textContent, "Term");
  assert.equal(
    root.descendants().find((n) => n.className === "chat-feed"),
    preparedFeed,
    "mode changes retain the prepared DOM",
  );
  assert.equal(
    root.descendants().find((n) => n.className === "chat-card chat-question"),
    preparedQuestion,
  );
  toggleBtn.action();
  assert.equal(toggleBtn.textContent, "Chat");
  toggleBtn.action();
  assert.equal(
    mounts[0].questionActive,
    true,
    "Chat activates only the guarded live-question input path",
  );
  const live = {
    identity: "current",
    token: "current-token",
    title: "Current live question",
    enabled: true,
    multiple: false,
    choices: [{ label: "Live first" }, { label: "Live second" }],
  };
  mounts[0].question = live;
  mounts[0].options.onQuestion(live);
  assert.equal(
    root.descendants().find((n) => n.className === "chat-live-question").hidden,
    false,
  );
  buttons.find((b) => b.className === "secondary live-question-open").action();
  const replyBody = el("div");
  sheets.at(-1).render(replyBody);
  replyBody
    .descendants()
    .filter((n) => n.className === "question-reply-choice")[1]
    .action();
  assert.equal(mounts[0].reply, undefined);
  await replyBody
    .descendants()
    .find((n) => n.className === "primary question-reply-send")
    .action();
  assert.deepEqual(mounts[0].reply, { token: "current-token", selected: [1] });
  assert(
    !calls.some((c) => c.action === "answer_question"),
    "Chat uses the live native target instead of historical JSON answers",
  );
  toggleBtn.action();
  assert.equal(mounts[0].questionActive, false);
  toggleBtn.action();
  console.log(
    "PASS session A+B wiring: guarded live target in Chat, local panel selection, one native reply, question stream cleared on completion",
  );
  assert.equal(mounts.length, 1);
  assert.equal(unmounts.length, 0);
  view.cleanup();
  assert.equal(unmounts.length, 1);
  buttons.length = 0;
  const savedView = sandbox.KrillMobile.screens.session(el("main"), ctx);
  assert.equal(
    buttons.find((b) => b.className?.includes("mode-toggle")).textContent,
    "Term",
  );
  savedView.cleanup();
  // 일반 셸 세션(agent === '')은 기본값이 Term 뷰다.
  buttons.length = 0;
  const shellRoot = el("main"),
    shellView = sandbox.KrillMobile.screens.session(shellRoot, {
      ...ctx,
      route: { groupKey: "g", sessionId: 8 },
    });
  const shellToggle = buttons.find((b) => b.className?.includes("mode-toggle"));
  assert.equal(shellToggle.textContent, "Chat");
  const tabs = shellRoot
    .descendants()
    .find((n) => n.className === "session-tabs");
  assert(
    !tabs
      .descendants()
      .some(
        (n) =>
          n.className === "tab-quick" || n.className === "tab-action-divider",
      ),
  );
  shellView.cleanup();
}
async function testTransportAuthRetries() {
  let now = 1000,
    nextId = 0;
  const timers = new Map(),
    sockets = [],
    statuses = [],
    errors = [];
  class FakeSocket extends EventTarget {
    constructor() {
      super();
      this.sent = [];
      sockets.push(this);
      queueMicrotask(() => this.dispatchEvent(new Event("open")));
    }
    send(data) {
      this.sent.push(data);
    }
    close(code = 1006) {
      if (this.closed) return;
      this.closed = true;
      const e = new Event("close");
      e.code = code;
      this.dispatchEvent(e);
    }
    message(data) {
      const e = new Event("message");
      e.data = data;
      this.dispatchEvent(e);
    }
  }
  const sandbox = {
    URL,
    AbortController,
    Event,
    EventTarget,
    TextEncoder,
    TextDecoder,
    Uint8Array,
    DataView,
    BigInt,
    Promise,
    Math,
    Error,
    JSON,
    Date: { now: () => now },
    crypto: { getRandomValues: (b) => b.fill(1) },
    setTimeout: (fn, ms) => {
      const id = ++nextId;
      timers.set(id, { fn, at: now + Math.max(0, ms) });
      return id;
    },
    clearTimeout: (id) => timers.delete(id),
    WebSocket: FakeSocket,
    MkCrypto: {
      enc: new TextEncoder(),
      concat: (...a) => {
        const out = new Uint8Array(a.reduce((n, x) => n + x.length, 0));
        let i = 0;
        for (const x of a) {
          out.set(x, i);
          i += x.length;
        }
        return out;
      },
      unhex: () => new Uint8Array(32),
      hex: () => "00".repeat(32),
      sha256: (a) => a,
      unbase64: () => new Uint8Array(32),
      Channel: class {
        seal(a) {
          return a;
        }
        open(a) {
          return a;
        }
      },
    },
    KrillMobile: {},
  };
  vm.createContext(sandbox);
  vm.runInContext(
    fs.readFileSync(
      path.join(__dirname, "../src/mobile/assets/client.js"),
      "utf8",
    ),
    sandbox,
  );
  const flush = async () => {
    for (let i = 0; i < 10; i++) await Promise.resolve();
  };
  const advance = async (ms) => {
    now += ms;
    for (const [id, t] of [...timers])
      if (t.at <= now) {
        timers.delete(id);
        t.fn();
        await flush();
      }
  };
  const t = sandbox.KrillMobile.transport.create({
    url: "ws://localhost/ws",
    credentials: { device_id: "dev1", credential: "aa".repeat(32) },
    onStatus: (s) => statuses.push(s.phase),
    onError: (e) => errors.push(e.message),
  });
  t.connect();
  await flush();
  assert.equal(sockets.length, 1);
  sockets[0].message(
    JSON.stringify({ version: 2, challenge: "bb".repeat(32) }),
  );
  await flush();
  // An interrupted handshake is a transport failure: the daemon spends its failure budget only on bad
  // proofs and answers repeats with 1013, so the phone retries on its normal backoff, never 65s.
  sockets[0].close(1006);
  await flush();
  assert.equal(timers.size, 1);
  assert.equal(t.blocked, false);
  assert.ok(t.state.retryAt - now <= 1000);
  await advance(1000);
  assert.equal(sockets.length, 2);
  sockets[1].message(
    JSON.stringify({ version: 2, challenge: "bb".repeat(32) }),
  );
  await flush();
  sockets[1].close(1006);
  await flush();
  assert.equal(timers.size, 1);
  assert.equal(t.blocked, false);
  assert.ok(t.state.retryAt - now <= 2000);
  t.resume();
  await flush();
  assert.equal(sockets.length, 3, "a foreground resume retries at once");
  sockets[2].message(
    JSON.stringify({ version: 2, challenge: "bb".repeat(32) }),
  );
  await flush();
  sockets[2].close(1006);
  await flush();
  assert.equal(timers.size, 1);
  assert.equal(t.blocked, false, "repeated interruptions never block");
  await advance(t.state.retryAt - now);
  assert.equal(sockets.length, 4);
  sockets[3].message(
    JSON.stringify({ version: 2, challenge: "bb".repeat(32) }),
  );
  await flush();
  sockets[3].close(1008);
  await flush();
  assert.equal(timers.size, 0);
  assert.match(errors.at(-1), /Desktop rejected authentication/);
  await advance(200000);
  t.resume();
  await flush();
  assert.equal(sockets.length, 4);
  t.close();
}
async function testPipelinedHandshakeAndPolling() {
  let now = 0,
    nextId = 0;
  const timers = new Map(),
    sockets = [],
    snapshots = [],
    statuses = [];
  class FakeSocket extends EventTarget {
    constructor() {
      super();
      this.readyState = 1;
      this.sent = [];
      sockets.push(this);
      queueMicrotask(() => this.dispatchEvent(new Event("open")));
    }
    send(data) {
      this.sent.push(data);
    }
    close() {
      this.closed = true;
      this.readyState = 3;
      this.dispatchEvent(new Event("close"));
    }
    message(data) {
      const e = new Event("message");
      e.data = data;
      this.dispatchEvent(e);
    }
  }
  const document = { hidden: false },
    enc = new TextEncoder(),
    concat = (...a) => {
      const out = new Uint8Array(a.reduce((n, x) => n + x.length, 0));
      let i = 0;
      for (const x of a) {
        out.set(x, i);
        i += x.length;
      }
      return out;
    };
  const sandbox = {
    URL,
    AbortController,
    Event,
    EventTarget,
    TextEncoder,
    TextDecoder,
    Uint8Array,
    DataView,
    BigInt,
    Promise,
    Math,
    Error,
    JSON,
    Number,
    document,
    Date: { now: () => now },
    crypto: { getRandomValues: (b) => b.fill(1) },
    setTimeout: (fn, ms) => {
      const id = ++nextId;
      timers.set(id, { fn, at: now + Math.max(0, ms) });
      return id;
    },
    clearTimeout: (id) => timers.delete(id),
    WebSocket: FakeSocket,
    MkCrypto: {
      enc,
      concat,
      unhex: () => new Uint8Array(32),
      hex: () => "00".repeat(32),
      sha256: (a) => a,
      unbase64: () => new Uint8Array(32),
      Channel: class {
        seal(a) {
          return a;
        }
        open(a) {
          return new Uint8Array(a);
        }
      },
    },
    KrillMobile: {},
  };
  vm.createContext(sandbox);
  vm.runInContext(
    fs.readFileSync(
      path.join(__dirname, "../src/mobile/assets/client.js"),
      "utf8",
    ),
    sandbox,
  );
  const flush = () => new Promise((r) => setImmediate(r));
  const frame = (kind, body) => {
    const h = new Uint8Array(5);
    new DataView(h.buffer).setUint32(0, body.length + 1, true);
    h[4] = kind;
    return concat(h, body);
  };
  const text = (s) => {
    const b = enc.encode(s);
    return concat(Uint8Array.of(b.length), b);
  };
  const errors = [];
  const t = sandbox.KrillMobile.transport.create({
    url: "ws://localhost/ws",
    credentials: { device_id: "dev1", credential: "aa".repeat(32) },
    onSnapshot: (d) => snapshots.push(d),
    onStatus: (s) => statuses.push(s.phase),
    onError: (e) => errors.push(e.message),
  });
  t.connect();
  await flush();
  const socket = sockets[0];
  socket.message(JSON.stringify({ version: 2, challenge: "bb".repeat(32) }));
  await flush();
  // 인증 응답 전에 auth hello·proof·ClientHello·snapshot 요청이 모두 나가야 한다.
  assert.equal(socket.sent.length, 4);
  assert.equal(socket.sent[2][4], 2);
  assert.equal(socket.sent[3][4], 0x45);
  const reply = (data = { sessions: [] }) =>
    socket.message(
      frame(
        0x65,
        concat(Uint8Array.of(6), text(JSON.stringify({ ok: true, data }))),
      ),
    );
  socket.message(enc.encode('{"device_id":"dev1"}'));
  socket.message(frame(1, Uint8Array.of(1, 1, 0, 0, 1)));
  reply({ sessions: [], etag: "e1" });
  await flush();
  assert.equal(snapshots.length, 1);
  assert.equal(statuses.at(-1), "ready");
  assert.equal(socket.sent.length, 4);
  // 컨트롤 소켓 ready 직후 백그라운드 터미널 WebSocket 1개가 프리워밍되며 challenge 수신 시 즉시 인증·ClientHello까지 마친다.
  assert.equal(sockets.length, 2);
  const warmSocket = sockets[1];
  warmSocket.message(
    JSON.stringify({ version: 2, challenge: "cc".repeat(32) }),
  );
  assert.equal(warmSocket.sent.length, 3);
  assert.equal(warmSocket.sent[2][4], 2);
  const warmHello = warmSocket.sent[2].slice(5);
  let warmFeatures = 0n,
    warmShift = 0n;
  for (let at = 2; at < warmHello.length; at++) {
    const byte = warmHello[at];
    warmFeatures |= BigInt(byte & 127) << warmShift;
    if (!(byte & 128)) break;
    warmShift += 7n;
  }
  assert(warmFeatures & 8192n);
  warmSocket.message(enc.encode('{"device_id":"dev1"}'));
  warmSocket.message(frame(1, Uint8Array.of(1, 1, 0, 0, 1)));
  const claimed = t.terminalConnect();
  assert.equal(claimed.socket, warmSocket);
  assert(claimed.channel);
  assert.equal(claimed.messages.length, 2);
  // 꺼내 쓰면 바로 하나를 다시 채워 다음 탭 전환도 미리 인증된 소켓을 쓴다.
  assert.equal(sockets.length, 3);
  const fresh = t.terminalConnect();
  assert.equal(fresh.socket, sockets[2]);
  assert.notEqual(fresh.socket, warmSocket);
  assert.equal(sockets.length, 4);
  const [[, poll]] = [...timers];
  assert.equal(poll.at, 2500);
  document.hidden = true;
  now = 2500;
  timers.clear();
  poll.fn();
  await flush();
  assert.equal(socket.sent.length, 4);
  sandbox.KrillMobile.activeTerminal = {};
  document.hidden = false;
  const [[, next]] = [...timers];
  timers.clear();
  next.fn();
  await flush();
  assert.equal(socket.sent.length, 5);
  // 폴링은 직전 etag를 since로 보내고, unchanged 응답이면 화면을 다시 그리지 않는다.
  assert.deepEqual(
    JSON.parse(new TextDecoder().decode(socket.sent[4].slice(7))),
    { action: "snapshot", since: "e1" },
  );
  reply({ unchanged: true, etag: "e1" });
  await flush();
  assert.equal(snapshots.length, 1);
  const [[, slow]] = [...timers];
  assert.equal(slow.at - now, 10000);
  // A healthy snapshot slower than 1.5s retains the existing authenticated socket.
  t.resume();
  await flush();
  assert.equal(sockets.length, 4);
  assert.equal(socket.sent.length, 6);
  for (const [id, tm] of [...timers])
    if (tm.at <= now + 2000) {
      timers.delete(id);
      tm.fn();
    }
  await flush();
  assert.equal(socket.closed, undefined);
  reply();
  await flush();
  assert.equal(snapshots.length, 2);
  assert.equal(sockets.length, 4);
  // The normal RPC deadline still closes a genuinely stalled socket and retries.
  t.resume();
  await flush();
  assert.equal(socket.sent.length, 7);
  const rpcDeadline = [...timers.values()].find((tm) => tm.at === now + 15000);
  assert(rpcDeadline);
  now = rpcDeadline.at;
  rpcDeadline.fn();
  await flush();
  assert.equal(socket.closed, true);
  for (const [id, tm] of [...timers])
    if (tm.at <= now) {
      timers.delete(id);
      tm.fn();
    }
  await flush();
  assert.equal(socket.closed, true);
  assert.equal(sockets.length, 5);
  assert.deepEqual(errors, []);
  t.close();
}
if (require.main === module)
  main().catch((e) => {
    console.error(e);
    process.exitCode = 1;
  });

async function testSplitPickerProjectScopeIconsAndNewTerminal() {
  // 1) Project-scoped filtering: includes same-workspace first, sibling worktree in same repo second,
  //    excludes other repos and unrelated standalone folders, and carries provider icon + status metadata.
  {
    const sPrimary = {
        id: 7,
        agent: "claude",
        title: "Primary Claude",
        state: "Working",
        groupKey: "wt-main",
        repo_key: "repo-krill",
      },
      sSibling = {
        id: 9,
        agent: "codex",
        title: "Sibling Codex",
        state: "Waiting",
        groupKey: "wt-feat",
        repo_key: "repo-krill",
      },
      sSameWs = {
        id: 8,
        agent: "agy",
        title: "Same WS Agy",
        state: "Done",
        groupKey: "wt-main",
        repo_key: "repo-krill",
      },
      sOtherRepo = {
        id: 10,
        agent: "claude",
        title: "Other Repo",
        state: "Working",
        groupKey: "wt-api",
        repo_key: "repo-api",
      },
      sOutside = {
        id: 11,
        agent: "",
        title: "Notes Shell",
        state: "Unknown",
        groupKey: "dir-notes",
      };
    const f = fixture(
      [sPrimary],
      {
        capabilities: { session_create: true },
        repositories: [
          { key: "repo-krill", label: "krill" },
          { key: "repo-api", label: "api" },
        ],
      },
      true,
    );
    f.state.groups.clear();
    f.state.groups.set("wt-main", {
      key: "wt-main",
      label: "main",
      repoKey: "repo-krill",
      sessions: [sPrimary, sSameWs],
    });
    f.state.groups.set("wt-feat", {
      key: "wt-feat",
      label: "fix-error-2",
      repoKey: "repo-krill",
      sessions: [sSibling],
    });
    f.state.groups.set("wt-api", {
      key: "wt-api",
      label: "api",
      repoKey: "repo-api",
      sessions: [sOtherRepo],
    });
    f.state.groups.set("dir-notes", {
      key: "dir-notes",
      label: "notes",
      sessions: [sOutside],
    });
    f.state.sessions.clear();
    // Deliberately insert sibling before same-workspace to verify same-workspace sorting comes first.
    for (const s of [sPrimary, sSibling, sSameWs, sOtherRepo, sOutside])
      f.state.sessions.set(s.id, s);
    f.view.update();
    f.buttons.find((b) => b.textContent === "Split terminal").action();
    const sheet = f.sheets.at(-1);
    assert.equal(sheet.description, "krill");
    assert.equal(sheet.length, 2, "only sessions in the selected project appear");
    assert.equal(sheet[0].title, "Same WS Agy");
    assert.equal(sheet[0].agent, "agy");
    assert.equal(sheet[0].status, "done");
    assert.equal(sheet[0].meta, "main · Antigravity · #8");
    assert(sheet[0].label.endsWith("#8"));
    assert.equal(sheet[1].title, "Sibling Codex");
    assert.equal(sheet[1].agent, "codex");
    assert.equal(sheet[1].status, "waiting");
    assert.equal(sheet[1].meta, "fix-error-2 · Codex · #9");
    assert(sheet[1].label.endsWith("#9"));
    assert(!sheet.some((item) => item.label.includes("#10") || item.label.includes("#11")));
    f.view.cleanup();
  }

  // 2) Standalone folder (no repoKey): only shows sessions in the same workspace group.
  {
    const sHere = { id: 7, agent: "", state: "Working", groupKey: "dir-notes" },
      sHere2 = { id: 8, agent: "opencode", state: "Blocked", groupKey: "dir-notes" },
      sOtherDir = { id: 9, agent: "claude", state: "Working", groupKey: "dir-other" };
    const f = fixture([sHere], { capabilities: { session_create: true } }, true);
    f.state.groups.clear();
    f.state.groups.set("dir-notes", { key: "dir-notes", label: "notes", sessions: [sHere, sHere2] });
    f.state.groups.set("dir-other", { key: "dir-other", label: "other", sessions: [sOtherDir] });
    f.state.sessions.clear();
    for (const s of [sHere, sHere2, sOtherDir]) f.state.sessions.set(s.id, s);
    f.view.update();
    f.buttons.find((b) => b.textContent === "Split terminal").action();
    const sheet = f.sheets.at(-1);
    assert.equal(sheet.length, 1);
    assert.equal(sheet[0].agent, "opencode");
    assert.equal(sheet[0].status, "blocked");
    assert(sheet[0].meta.endsWith("#8"));
    f.view.cleanup();
  }

  // 3) New terminal in side pane works even when there are 0 other sessions in the project,
  //    stays on the current session route, mounts the new PTY in secondary-pane, and persists split state.
  {
    let refreshes = 0;
    const f = fixture(
      [{ id: 7, agent: "claude", title: "Solo Claude", state: "Working", groupKey: "g", repo_key: "repo-solo" }],
      { capabilities: { session_create: true }, repositories: [{ key: "repo-solo", label: "solo-proj" }] },
      true,
    );
    f.state.groups.get("g").repoKey = "repo-solo";
    f.ctx.rpc = async (req) => {
      f.calls.push(req);
      if (req.action === "create_terminal") return { session: 42 };
      return {};
    };
    f.ctx.refresh = async () => {
      refreshes++;
    };
    f.buttons.find((b) => b.textContent === "Split terminal").action();
    const sheet = f.sheets.at(-1);
    assert.equal(sheet.length, 0);
    assert.equal(sheet.description, "solo-proj");
    const body = new Element("div");
    sheet.render(body);
    const newBtn = body
      .descendants()
      .find((n) => String(n.className || "").includes("split-new-terminal"));
    assert(newBtn, "New terminal button must be rendered in split sheet");
    assert.equal(newBtn.getAttribute("aria-label"), "New terminal");
    assert.equal(newBtn.disabled, false);
    assert(
      body
        .descendants()
        .some((n) => String(n.className || "").includes("split-empty-note")),
      "empty project sessions hint shown below New terminal",
    );
    await newBtn.action();
    assert.deepEqual(JSON.parse(JSON.stringify(f.calls)), [
      { action: "create_terminal", cwd_session: 7 },
    ]);
    assert.equal(f.routes.length, 0, "creating a split terminal stays on the session screen");
    assert.equal(f.state.sessions.has(42), true);
    assert.equal(f.state.expected.has(42), true);
    assert.equal(f.mounts.length, 2);
    assert.equal(f.mounts[1].options.sessionId, 42);
    assert.equal(f.sandbox.KrillMobile.activeTerminal, f.mounts[1]);
    assert.equal(f.state.preferences.tabletSplits.tabletSplit.session, 42);
    assert.equal(f.state.preferences.tabletSplits.tabletSplit.active, 1);
    assert.equal(refreshes, 1);

    // Offline disables New terminal button.
    f.state.connection.phase = "disconnected";
    f.buttons.find((b) => b.textContent === "Split terminal").action();
    const offBody = new Element("div");
    f.sheets.at(-1).render(offBody);
    const offNewBtn = offBody
      .descendants()
      .find((n) => String(n.className || "").includes("split-new-terminal"));
    assert.equal(offNewBtn.disabled, true);
    f.view.cleanup();
  }

  console.log(
    "PASS split picker: project-scoped sessions, Agents-tab provider icon/status metadata, and New terminal side-pane launch",
  );
}

async function testEmptyWorkspaceGroupAndSplitClosePromotion() {
  // 1) Dedicated Empty Workspace Group view renders when route.sessionId is undefined and 0 live sessions exist,
  //    with header + /projects back, empty tab bar + '+', centered message, and working '+ New session' picker.
  {
    const f = fixture([], {
      capabilities: { workspace_create: true, session_create: true },
      agents: [
        { id: "claude", name: "Claude Code" },
        { id: "codex", name: "Codex" },
      ],
    });
    f.view.cleanup?.();
    const emptyRoot = new Element("main");
    const backs = [];
    const emptyCtx = {
      ...f.ctx,
      route: { groupKey: "g", sessionId: undefined },
      backTo: (p) => backs.push(p),
      header(title, fallback, onBack) {
        const h = new Element("header");
        h.append(
          f.ctx.button("Back", onBack, "icon-button"),
          (() => {
            const c = new Element("div");
            c.append(new Element("h1", title));
            return c;
          })(),
        );
        return h;
      },
    };
    const emptyView = f.sandbox.KrillMobile.screens.session(emptyRoot, emptyCtx);
    assert.equal(f.routes.length, 0, "empty group mounts in place without redirect");
    assert(
      emptyRoot.descendants().some((n) => n.classList.contains("session-empty-screen")),
      "empty workspace screen mounted",
    );
    assert.equal(emptyRoot.querySelector("h1").textContent, "Workspace");
    assert(
      emptyRoot
        .descendants()
        .some((n) => String(n.textContent || "").includes("No open terminals in Workspace")),
      "centered empty state names the workspace",
    );
    const tabBar = emptyRoot
      .descendants()
      .find((n) => n.classList.contains("session-tabs"));
    assert(
      !tabBar,
      "empty workspace omits redundant empty tab strip above New session CTA",
    );
    const newBtn = emptyRoot
      .descendants()
      .find((n) => n.tag === "button" && n.textContent === "New session");
    assert(newBtn && newBtn.className.includes("primary"), "primary New session CTA present");
    emptyRoot
      .descendants()
      .find((n) => n.tag === "button" && n.textContent === "Back")
      .action();
    assert.deepEqual(backs, ["/projects"], "empty workspace header back returns to /projects");
    newBtn.action();
    assert.equal(f.sheets.at(-1).title, "New session");
    const sheetBody = new Element("div");
    f.sheets.at(-1).render(sheetBody);
    await sheetBody
      .descendants()
      .find((n) => n.dataset.agent === "codex")
      .action();
    assert.deepEqual(JSON.parse(JSON.stringify(f.calls.at(-1))), {
      action: "create_terminal",
      workspace: "g",
      agent: "codex",
    });
    // Live session arriving on update transitions from empty view into that session.
    const arrived = { id: 55, state: "Working", exited: false, groupKey: "g" };
    f.state.sessions.set(55, arrived);
    f.state.groups.get("g").sessions.push(arrived);
    emptyView.update();
    assert.equal(f.routes.at(-1), "/host/local/group/g/s/55");
    // Removing the workspace itself redirects to hostRoute (/host/local).
    f.state.groups.clear();
    f.state.sessions.clear();
    emptyView.update();
    assert.equal(f.routes.at(-1), "/host/local");
    f.abort.abort();
  }

  // 2) Closing the LAST session in Group A via confirmCloseSession stays on /host/local/group/g (never /host/local).
  {
    const f = fixture([{ id: 7, state: "Working" }], {
      capabilities: { session_close: true, workspace_create: true },
    });
    f.buttons.find((b) => b.textContent === "Terminal actions").action();
    f.sheets.at(-1).find((e) => e.label === "Close terminal").action();
    const confirmSheet = f.sheets.at(-1);
    assert.equal(confirmSheet.title, "Close terminal?");
    f.ctx.refresh = async () => {
      f.state.sessions.delete(7);
      f.state.groups.get("g").sessions = [];
    };
    await confirmSheet.find((e) => e.label === "Close terminal").action();
    assert.equal(
      f.routes.at(-1),
      "/host/local/group/g",
      "confirmCloseSession on last session stays in group empty view",
    );
    f.view.cleanup();
  }

  // 3) Daemon exit (ended) on the LAST session in Group A stays on /host/local/group/g (never /host/local).
  {
    const f = fixture([{ id: 7, state: "Working" }]);
    f.mounts[0].options.onStatus({ phase: "ended" });
    await Promise.resolve();
    assert.equal(
      f.routes.at(-1),
      "/host/local/group/g",
      "last session daemon exit stays in group empty view",
    );
    f.view.cleanup();
  }

  // 4) Tablet Split View close promotion:
  //    (a) Closing active secondary pane promotes surviving primary pane (stays on 7, never jumps to unrelated 6).
  {
    const f = fixture(
      [
        { id: 6, state: "Done" },
        { id: 7, state: "Working" },
        { id: 8, state: "Working" },
      ],
      { capabilities: { session_close: true } },
      true,
    );
    f.buttons.find((b) => b.textContent === "Split terminal").action();
    f.sheets.at(-1).find((e) => e.label.includes("#8")).action();
    // Active pane is now secondary (8). Close secondary via Terminal actions -> Close terminal.
    f.buttons.find((b) => b.textContent === "Terminal actions").action();
    f.sheets.at(-1).find((e) => e.label === "Close terminal").action();
    const confirmSheet = f.sheets.at(-1);
    assert(confirmSheet.description.includes("#8"));
    f.ctx.refresh = async () => {
      f.state.sessions.delete(8);
      f.state.groups.get("g").sessions = f.state.groups
        .get("g")
        .sessions.filter((s) => s.id !== 8);
      // Simulate real snapshot update triggering draw()->syncSplit()->closeSplit() before .then() runs!
      f.view.update();
    };
    await confirmSheet.find((e) => e.label === "Close terminal").action();
    assert.equal(
      f.routes.length,
      0,
      "closing secondary split pane keeps primary session 7 without jumping to session 6",
    );
    assert.equal(f.state.preferences.tabletSplits.tabletSplit, null);
    assert.equal(f.sandbox.KrillMobile.activeTerminal.options.sessionId, 7);
    f.view.cleanup();
  }

  //    (b) Closing active primary pane promotes surviving split pane 8 (never jumps to unrelated 6 or /host/local).
  {
    const f = fixture(
      [
        { id: 6, state: "Done" },
        { id: 7, state: "Working" },
        { id: 8, state: "Working" },
      ],
      { capabilities: { session_close: true } },
      true,
    );
    f.buttons.find((b) => b.textContent === "Split terminal").action();
    f.sheets.at(-1).find((e) => e.label.includes("#8")).action();
    // Switch active focus back to primary pane 7.
    f.root
      .descendants()
      .find((n) => n.className === "terminal-pane primary-pane")
      .descendants()
      .find((n) => n.className === "ghost pane-title")
      .action();
    f.buttons.find((b) => b.textContent === "Terminal actions").action();
    f.sheets.at(-1).find((e) => e.label === "Close terminal").action();
    const confirmSheet = f.sheets.at(-1);
    assert(confirmSheet.description.includes("#7"));
    f.ctx.refresh = async () => {
      f.state.sessions.delete(7);
      f.state.groups.get("g").sessions = f.state.groups
        .get("g")
        .sessions.filter((s) => s.id !== 7);
    };
    await confirmSheet.find((e) => e.label === "Close terminal").action();
    assert.equal(
      f.routes.at(-1),
      "/host/local/group/g/s/8",
      "closing primary split pane promotes surviving split pane 8",
    );
    assert.equal(f.state.preferences.tabletSplits.tabletSplit, null);
    f.view.cleanup();
  }

  //    (c) Daemon exit on primary pane while split pane 8 is live promotes surviving split pane 8 (not unrelated 6).
  {
    const f = fixture(
      [
        { id: 6, state: "Done" },
        { id: 7, state: "Working" },
        { id: 8, state: "Working" },
      ],
      undefined,
      true,
    );
    f.buttons.find((b) => b.textContent === "Split terminal").action();
    f.sheets.at(-1).find((e) => e.label.includes("#8")).action();
    f.state.sessions.get(7).exited = true;
    f.view.update();
    assert.equal(
      f.routes.at(-1),
      "/host/local/group/g/s/8",
      "daemon exit on primary split pane promotes surviving split pane 8",
    );
    assert.equal(f.state.preferences.tabletSplits.tabletSplit, null);
    f.view.cleanup();
  }

  console.log(
    "PASS v0.5.23 focus-UX: empty workspace group view, safe last-session close/exit, and Tablet Split View close promotion",
  );

  // Narrow viewport (<= 430px) chat actions menu exposes Search messages (#230-1/#229-4)
  {
    const srcSession = fs.readFileSync(
      path.join(__dirname, "../src/mobile/assets/screens/session.js"),
      "utf8",
    );
    assert(
      srcSession.includes("max-width: 430px") &&
        srcSession.includes('t("Search messages")') &&
        srcSession.includes("chatHandle.openSearch"),
      "#230-1/#229-4: session.js exposes Search messages in actions sheet on narrow viewports <=430px",
    );
    console.log("PASS mobile_session narrow-viewport Search messages menu contract (#230-1/#229-4)");
  }

  // Perf #8 + Part B #8 + Part C #6/#17: readCommands no-write, sheetSignal forwarding, Term label, no Unknown enum, landscape Automatic columns split
  {
    const srcSession = fs.readFileSync(
      path.join(__dirname, "../src/mobile/assets/screens/session.js"),
      "utf8",
    );
    assert(
      srcSession.includes("signal: sheetSignal || ctx.signal"),
      "Part B #8: quickActions forwards sheetSignal to commandEditor",
    );
    const f = fixture(
      [
        { id: 7, title: "Main", cwd: "/repo", state: "Unknown", agent: "claude", exited: false },
        { id: 8, title: "Side", cwd: "/repo", state: "Done", agent: "", exited: false },
      ],
      { chat_tail: true, session_create: true },
      false,
    );
    f.state.snapshot.agents = [{ id: "claude", name: "Claude Code", installed: true }];
    let prefSaves = 0;
    const origSavePref = f.ctx.savePreferences;
    f.ctx.savePreferences = (patch) => {
      prefSaves++;
      return origSavePref?.(patch);
    };
    f.view.update();
    assert.equal(prefSaves, 0, "Perf #8: readCommands / update never calls savePreferences()");
    // Actions sheet omits raw Unknown status enum
    f.buttons.find((b) => b.getAttribute("aria-label") === "Terminal actions")?.action?.();
    const actSheet = f.sheets.at(-1);
    assert(actSheet && !String(actSheet.subtitle || "").includes("Unknown"), "Part C #17: Terminal actions omits raw Unknown enum");
    // New session sheet uses Term label (not CLI)
    const addBtn = f.buttons.find((b) => b.getAttribute("aria-label") === "New session");
    if (addBtn) {
      addBtn.action();
      const nsSheet = f.sheets.at(-1);
      const nsBody = f.ctx.el("div");
      nsSheet.build?.(nsBody, new AbortController().signal);
      const labels = nsBody.descendants().filter((n) => n.tagName === "BUTTON").map((b) => b.textContent);
      assert(labels.includes("Term"), "Part C #17: New session picker uses Term label");
      assert(!labels.includes("CLI"), "Part C #17: New session picker drops mismatched CLI label");
    }
    f.view.cleanup();
    console.log("PASS v0.5.25 session regressions: readCommands no-write, sheetSignal, Term label, no raw Unknown");
  }

  // P0-5: Guarded null derefs in session.js (onAnswerQuestion with null handle, pendingSession with header lacking h1)
  {
    let capturedChatOpts = null;
    const f = fixture(
      [{ id: 7, title: "Main", cwd: "/repo", state: "Working", agent: "claude", exited: false }],
      { capabilities: { chat_tail: true } },
      false,
    );
    f.view.cleanup();
    f.sandbox.KrillMobile.chat = {
      mount(_node, opts) {
        capturedChatOpts = opts;
        return {
          setVisible() {},
          setQuestion() {},
          update() {},
          unmount() {},
        };
      },
    };
    const chatKey = f.ctx.sessionKey?.(7) ?? 7;
    const chatView = f.sandbox.KrillMobile.screens.session(f.ctx.el("div"), {
      ...f.ctx,
      state: { ...f.state, preferences: { sessionViewModes: { [chatKey]: "chat" } } },
    });
    assert(capturedChatOpts, "P0-5: chat mounted in chat mode without attached terminal handle");
    assert.doesNotThrow(
      () => capturedChatOpts.onAnswerQuestion("tok-1", [0]),
      "P0-5: onAnswerQuestion with null handle must not throw TypeError",
    );
    chatView?.cleanup?.();

    // pendingSession with header missing <h1> must not throw TypeError
    const fPend = fixture(
      [{ id: 7, title: "Main", cwd: "/repo", state: "Working", agent: "claude", exited: false }],
      { capabilities: { chat_tail: true } },
      false,
    );
    const bareHeader = fPend.ctx.el("header");
    assert.doesNotThrow(() => {
      const pendView = fPend.sandbox.KrillMobile.screens.session(fPend.ctx.el("div"), {
        ...fPend.ctx,
        route: { groupKey: "g", sessionId: "new" },
        creating: () => ({ group: fPend.state.groups.get("g"), viewMode: "chat" }),
        header: () => bareHeader,
      });
      pendView?.cleanup?.();
    }, "P0-5: pendingSession tolerates header without h1 without throwing TypeError");
    fPend.view.cleanup();
    console.log("PASS P0-5 session.js null-deref guards: onAnswerQuestion with null handle & pendingSession header h1");
  }
}
module.exports = { fixture, main };
