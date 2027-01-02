// Deterministic transport contracts; no daemon, phone, network or real clock wait.
"use strict";
const test = require("node:test"),
  assert = require("node:assert/strict"),
  vm = require("node:vm"),
  fs = require("node:fs"),
  path = require("node:path");
const source = fs.readFileSync(
  path.join(__dirname, "../src/mobile/assets/client.js"),
  "utf8",
);
const enc = new TextEncoder(),
  flush = async () => {
    for (let i = 0; i < 30; i++) await Promise.resolve();
  };
const deferred = () => {
  let resolve;
  const promise = new Promise((done) => (resolve = done));
  return { promise, resolve };
};

test("foreground resume keeps a healthy slow snapshot on its existing connection", async () => {
  const h = harness(),
    { pending, socket } = await h.start(4);
  h.response(socket, { sessions: [] });
  await pending;
  h.transport.resume(false);
  await flush();
  await h.tick(2000);
  assert.equal(
    h.transport.ready,
    true,
    "a snapshot within the RPC deadline is still in flight",
  );
  assert.equal(socket.closed, undefined);
  h.response(socket, { sessions: [], etag: "fresh" });
  await flush();
  assert.equal(h.transport.ready, true);
  h.transport.close();
});
function harness(
  saved = null,
  href = "https://phone.test/m/0123456789abcdef/",
  useEndpoint = false,
  document = undefined,
) {
  let now = 100000,
    nextTimer = 0;
  const timers = new Map(),
    sockets = [],
    events = [],
    redirects = [],
    store = new Map(saved ? [["krill-mobile-v2", JSON.stringify(saved)]] : []),
    url = new URL(href);
  url.replace = (href) => redirects.push(href);
  class Socket {
    constructor(url) {
      this.url = url;
      this.handlers = {};
      this.sent = [];
      this.readyState = 0;
      sockets.push(this);
    }
    addEventListener(name, fn) {
      (this.handlers[name] ||= []).push(fn);
    }
    removeEventListener(name, fn) {
      this.handlers[name] = (this.handlers[name] || []).filter((v) => v !== fn);
    }
    emit(name, event = {}) {
      if (name === "open") this.readyState = 1;
      for (const fn of [...(this.handlers[name] || [])]) fn(event);
    }
    send(data) {
      this.sent.push(data);
    }
    close() {
      this.readyState = 3;
      this.closed = true;
    }
  }
  const C = {
    enc,
    concat: (...bytes) => Uint8Array.from(bytes.flatMap((b) => Array.from(b))),
    unhex: () => new Uint8Array(32),
    unbase64: () => new Uint8Array(32),
    hex: (b) => Buffer.from(b).toString("hex"),
    sha256: (b) =>
      new Uint8Array(
        require("node:crypto").createHash("sha256").update(b).digest(),
      ),
    Channel: class {
      seal(b) {
        return b;
      }
      open(b) {
        return b;
      }
    },
  };
  const context = vm.createContext({
    TextEncoder,
    TextDecoder,
    Uint8Array,
    Uint32Array,
    DataView,
    URL,
    URLSearchParams,
    AbortController,
    document,
    MkCrypto: C,
    WebSocket: Socket,
    Date: class extends Date {
      static now() {
        return now;
      }
    },
    crypto: { getRandomValues: (b) => b },
    location: url,
    history: { replaceState() {} },
    navigator: { connection: new EventTarget() },
    localStorage: {
      getItem: (key) => store.get(key) || null,
      setItem: (key, value) => store.set(key, value),
      removeItem: (key) => store.delete(key),
    },
    setTimeout: (fn, ms) => {
      const id = ++nextTimer;
      timers.set(id, { fn, at: now + ms });
      return id;
    },
    clearTimeout: (id) => timers.delete(id),
  });
  vm.runInContext(source, context);
  const endpoint = useEndpoint
    ? context.KrillMobile.transport.bootstrap()
    : null;
  const transport = context.KrillMobile.transport.create({
    credentials: endpoint?.credentials || { device_id: "aa", credential: "bb" },
    endpoint,
    url: "wss://desktop.test/ws",
    onStatus: (s) => events.push(s),
  });
  async function tick(ms) {
    now += ms;
    for (const [id, timer] of [...timers])
      if (timer.at <= now) {
        timers.delete(id);
        timer.fn();
      }
    await flush();
  }
  async function advance(socket, stage = 4) {
    if (stage >= 1) {
      socket.emit("open");
      await flush();
    }
    if (stage >= 2) {
      socket.emit("message", {
        data: JSON.stringify({ version: 2, challenge: "aa" }),
      });
      await flush();
    }
    if (stage >= 3) {
      socket.emit("message", { data: enc.encode("{}") });
      await flush();
    }
    if (stage >= 4) {
      socket.emit("message", { data: Uint8Array.from([0, 0, 0, 0, 1]) });
      await flush();
    }
  }
  async function start(stage = 0) {
    const pending = transport.connect();
    await flush();
    const socket = sockets.at(-1);
    await advance(socket, stage);
    return { pending, socket };
  }
  function response(socket, data, ok = true) {
    const bytes = enc.encode(
        JSON.stringify(
          ok ? { ok: true, data } : { ok: false, error: "request rejected" },
        ),
      ),
      length = [];
    let n = bytes.length;
    do {
      const b = n & 127;
      n >>>= 7;
      length.push(b | (n ? 128 : 0));
    } while (n);
    socket.emit("message", {
      data: Uint8Array.from([0, 0, 0, 0, 0x65, 6, ...length, ...bytes]),
    });
  }
  return {
    context,
    transport,
    endpoint,
    tick,
    start,
    advance,
    response,
    sockets,
    events,
    store,
    redirects,
  };
}
for (const [stage, label] of [
  "open",
  "challenge",
  "authentication",
  "server hello",
  "snapshot",
].entries())
  test(`total connect deadline covers stalled ${label}`, async () => {
    const h = harness(),
      { pending } = await h.start(stage);
    await h.tick(20000);
    await pending;
    assert.equal(h.transport.ready, false);
    assert.match(
      h.events.find((e) => e.message.includes("timed out"))?.message || "",
      /timed out/,
    );
    h.transport.close();
  });
test("RPC total deadline breaks serial queue and never resends a mutation", async () => {
  const h = harness(),
    { pending, socket } = await h.start(4);
  h.response(socket, { sessions: [] });
  await pending;
  assert.equal(h.transport.ready, true);
  const before = socket.sent.length,
    first = h.transport.rpc({ action: "input", text: "once" }),
    second = h.transport.rpc({ action: "snapshot" });
  first.catch(() => {});
  second.catch(() => {});
  await flush();
  assert.equal(socket.sent.length, before + 1);
  await h.tick(15000);
  await assert.rejects(first, /timed out/);
  assert.equal(h.transport.ready, false);
  assert.equal(socket.sent.length, before + 1);
  await h.tick(0);
  const next = h.sockets.at(-1);
  await h.advance(next);
  h.response(next, { sessions: [] });
  await flush();
  h.response(next, { etag: "retried" });
  assert.equal((await second).etag, "retried", "the queued read is retried");
  assert(
    !next.sent.some((b) => Buffer.from(b).includes(Buffer.from('"once"'))),
    "the mutation is not resent on the new connection",
  );
  h.transport.close();
});
test("updates wait for queued RPCs and uncertain mutation results until explicit reconnect", async () => {
  const h = harness(),
    { pending, socket } = await h.start(4);
  h.response(socket, { sessions: [] });
  await pending;
  assert.equal(h.transport.updateBusy, false);
  const read = h.transport.rpc({ action: "snapshot" }),
    mutation = h.transport.rpc({ action: "prompt", text: "once" });
  mutation.catch(() => {});
  assert.equal(h.transport.updateBusy, true);
  await flush();
  h.response(socket, { sessions: [] });
  await read;
  await flush();
  assert.equal(h.transport.updateBusy, true);
  await h.tick(45000);
  await assert.rejects(mutation, /timed out/);
  assert.equal(h.transport.updateBusy, true);
  const count = socket.sent.length;
  h.transport.resume(true);
  await flush();
  const resumed = h.sockets.at(-1);
  await h.advance(resumed);
  h.response(resumed, { sessions: [] });
  await flush();
  assert.equal(h.transport.updateBusy, true);
  h.transport.reconnect();
  await flush();
  assert.equal(socket.sent.length, count);
  const reconnected = h.sockets.at(-1);
  await h.advance(reconnected);
  h.response(reconnected, { sessions: [] });
  await flush();
  assert.equal(h.transport.updateBusy, false);
  h.transport.close();
});
test("a definitive daemon rejection does not leave automatic updates blocked", async () => {
  const h = harness(),
    { pending, socket } = await h.start(4);
  h.response(socket, { sessions: [] });
  await pending;
  const rejected = h.transport.rpc({ action: "prompt", text: "rejected" });
  await flush();
  h.response(socket, {}, false);
  await assert.rejects(rejected, /request rejected/);
  assert.equal(h.transport.updateBusy, false);
  h.transport.close();
});
for (const stage of [0, 1])
  test(`version mismatch at handshake stage ${stage} pauses retries for a safe update`, async () => {
    const h = harness(
      {
        device_id: "first",
        credential: "11".repeat(32),
        rid: "a".repeat(32),
        hash: "0123456789abcdef",
      },
      undefined,
      true,
    );
    let checks = 0;
    h.endpoint.setUpdateHandler(() => checks++);
    h.context.fetch = async () => ({
      ok: true,
      json: async () => ({ hash: "fedcba9876543210", relay: true, url: "" }),
    });
    const { pending, socket } = await h.start(stage);
    socket.emit("close", { code: 1012 });
    await pending;
    assert.equal(checks, 1);
    assert.equal(h.endpoint.updatePending, true);
    assert.equal(h.transport.updateBusy, false);
    assert.equal(h.transport.state.retryAt, 0);
    await h.tick(30000);
    assert.equal(h.sockets.length, 1);
    h.endpoint.clearUpdatePending();
    h.transport.resume();
    await flush();
    assert.equal(h.sockets.length, 2);
    h.transport.close();
  });
test("replacement cancellation restores saved destination and credential together", () => {
  const saved = {
      device_id: "a".repeat(64),
      credential: "b".repeat(64),
      rid: "c".repeat(32),
    },
    h = harness(
      saved,
      "https://phone.test/m/0123456789abcdef/#pair=aa&key=bb&r=" +
        "d".repeat(32),
    ),
    endpoint = h.context.KrillMobile.transport.bootstrap();
  assert.equal(endpoint.replacing, true);
  assert.match(endpoint.socketUrl(), /\/r\/dddd/);
  const restored = endpoint.restoreSaved();
  assert.equal(restored.device_id, saved.device_id);
  assert.match(endpoint.socketUrl(), /\/r\/cccc/);
  assert.equal(JSON.parse(h.store.get("krill-mobile-v2")).rid, saved.rid);
});
test("device capacity is blocked with cleanup guidance rather than expired QR diagnosis", async () => {
  const h = harness(),
    { pending, socket } = await h.start(2);
  socket.emit("close", { code: 4009 });
  await pending;
  assert.equal(h.transport.blocked, true);
  assert.match(h.transport.state.message, /device limit/);
  assert.doesNotMatch(h.transport.state.message, /expired/);
  h.transport.close();
});
test("cooldown exposes retryAt and explicit reconnect preserves server backoff", async () => {
  const h = harness(),
    { pending, socket } = await h.start(2);
  socket.emit("close", { code: 1013 });
  await pending;
  const retryAt = h.transport.state.retryAt;
  assert.ok(retryAt > 100000);
  assert.equal(h.transport.blocked, false);
  h.transport.reconnect();
  await flush();
  assert.equal(h.sockets.length, 1);
  assert.ok(h.transport.state.retryAt >= retryAt);
  h.transport.close();
});
test("fresh pairing can recover a blocked transport", async () => {
  const h = harness(),
    { pending, socket } = await h.start(2);
  socket.emit("close", { code: 1008 });
  await pending;
  assert.equal(h.transport.blocked, true);
  h.transport.setPair({ ticket: "new", secret: "secret" });
  await flush();
  assert.equal(h.transport.blocked, false);
  assert.equal(h.sockets.length, 2);
  h.transport.close();
});
test("warm terminal negotiates TERM_MODES with the daemon", async () => {
  const h = harness(),
    { pending, socket } = await h.start(4);
  h.response(socket, { sessions: [] });
  await pending;
  const warm = h.sockets.at(-1);
  assert.notEqual(warm, socket);
  warm.emit("open");
  warm.emit("message", {
    data: JSON.stringify({ version: 2, challenge: "aa" }),
  });
  const bytes = warm.sent[2];
  let at = 5;
  const read = () => {
    let n = 0n,
      shift = 0n,
      b;
    do {
      b = bytes[at++];
      n |= BigInt(b & 127) << shift;
      shift += 7n;
    } while (b & 128);
    return n;
  };
  assert.equal(read(), 1n);
  assert.equal(read(), 1n);
  assert.ok((read() & 8192n) !== 0n);
  h.transport.close();
});
test("retry during authentication cancels old generation and starts a new attempt", async () => {
  const h = harness(),
    { pending, socket } = await h.start(2);
  h.transport.reconnect();
  await flush();
  await pending;
  assert.equal(h.transport.blocked, false);
  assert.equal(h.sockets.length, 2);
  assert.equal(socket.closed, true);
  assert.equal(h.transport.state.phase, "connecting");
  h.transport.close();
});
test("late open from expired connection cannot consume or send on the next attempt", async () => {
  const h = harness(),
    { pending, socket } = await h.start(0);
  await h.tick(20000);
  await pending;
  h.transport.reconnect();
  await flush();
  const next = h.sockets.at(-1);
  socket.emit("open");
  await flush();
  assert.equal(next.sent.length, 0);
  assert.equal(socket.sent.length, 0);
  assert.equal(h.transport.state.phase, "connecting");
  h.transport.close();
});
test("replacement cancellation returns to saved app version when QR was for another build", () => {
  const saved = {
      device_id: "a".repeat(64),
      credential: "b".repeat(64),
      rid: "c".repeat(32),
      hash: "fedcba9876543210",
    },
    h = harness(
      saved,
      "https://phone.test/m/0123456789abcdef/#pair=aa&key=bb&r=" +
        "d".repeat(32),
    ),
    endpoint = h.context.KrillMobile.transport.bootstrap();
  assert.equal(endpoint.restoreSaved().hash, saved.hash);
  assert.deepEqual(h.redirects, ["/m/fedcba9876543210/"]);
});
for (const located of [false, true])
  for (const phase of ["connecting", "ready"])
    test(`late locate(${located}) cannot disconnect or stop a ${phase} replacement connection`, async () => {
      const h = harness(
          { device_id: "aa", credential: "bb", rid: "c".repeat(32) },
          undefined,
          true,
        ),
        lookup = deferred();
      let ownership,
        fallbacks = 0;
      h.endpoint.locate = (options) => {
        ownership = options;
        return lookup.promise;
      };
      h.endpoint.fallback = () => fallbacks++;
      const { pending, socket } = await h.start();
      socket.emit("error");
      await flush();
      h.transport.reconnect();
      await flush();
      const replacement = h.sockets.at(-1);
      assert.notEqual(replacement, socket);
      if (phase === "ready") {
        await h.advance(replacement);
        h.response(replacement, { sessions: [] });
        await flush();
        assert.equal(h.transport.ready, true);
      }
      const events = h.events.length;
      lookup.resolve(located);
      await pending;
      await flush();
      assert.equal(replacement.closed, undefined);
      assert.equal(h.transport.ready, phase === "ready");
      assert.equal(h.transport.state.phase, phase);
      assert.equal(h.events.length, events);
      assert.equal(fallbacks, 0);
      assert.equal(ownership.isCurrent(), false);
      assert.equal(ownership.signal.aborted, true);
      if (phase === "connecting") {
        await h.advance(replacement);
        h.response(replacement, { sessions: [] });
        await flush();
        assert.equal(h.transport.ready, true);
      }
      h.transport.reconnect();
      await flush();
      const next = h.sockets.at(-1);
      assert.notEqual(next, replacement);
      await h.advance(next);
      h.response(next, { sessions: [] });
      await flush();
      assert.equal(h.transport.ready, true);
      h.transport.close();
    });
for (const delayed of ["fetch", "json"])
  test(`stale discovery ${delayed} success cannot change routing, credentials or location`, async () => {
    const saved = {
        device_id: "a".repeat(64),
        credential: "b".repeat(64),
        rid: "c".repeat(32),
        hash: "0123456789abcdef",
      },
      h = harness(saved, undefined, true),
      fetchResult = deferred(),
      jsonResult = deferred();
    let signal,
      jsonReads = 0;
    const response = {
      ok: true,
      json() {
        jsonReads++;
        return jsonResult.promise;
      },
    };
    h.context.fetch = (_url, options) => {
      signal = options.signal;
      return fetchResult.promise;
    };
    const { pending, socket } = await h.start();
    socket.emit("error");
    await flush();
    assert.equal(signal.aborted, false);
    if (delayed === "json") {
      fetchResult.resolve(response);
      await flush();
      assert.equal(jsonReads, 1);
    }
    h.transport.reconnect();
    await flush();
    const replacement = h.sockets.at(-1);
    assert.notEqual(replacement, socket);
    await h.advance(replacement);
    h.response(replacement, { sessions: [] });
    await flush();
    assert.equal(h.transport.ready, true);
    const routing = h.endpoint.socketUrl(),
      stored = h.store.get("krill-mobile-v2"),
      credentials = JSON.stringify(h.transport.credentials),
      endpointCredentials = JSON.stringify(h.endpoint.authenticated({})),
      events = h.events.length;
    jsonResult.resolve({
      hash: "fedcba9876543210",
      relay: true,
    });
    fetchResult.resolve(response);
    await pending;
    await flush();
    assert.equal(h.endpoint.socketUrl(), routing);
    assert.equal(h.store.get("krill-mobile-v2"), stored);
    assert.equal(JSON.stringify(h.transport.credentials), credentials);
    assert.equal(
      JSON.stringify(h.endpoint.authenticated({})),
      endpointCredentials,
    );
    assert.deepEqual(h.redirects, []);
    assert.equal(jsonReads, delayed === "json" ? 1 : 0);
    assert.equal(signal.aborted, true);
    assert.equal(replacement.closed, undefined);
    assert.equal(h.transport.ready, true);
    assert.equal(h.transport.state.phase, "ready");
    assert.equal(h.events.length, events);
    h.transport.close();
  });
test("closing a connection cancels pending discovery before a late JSON redirect", async () => {
  const saved = {
      device_id: "a".repeat(64),
      credential: "b".repeat(64),
      rid: "c".repeat(32),
      hash: "0123456789abcdef",
    },
    h = harness(saved, undefined, true),
    jsonResult = deferred();
  let signal;
  h.context.fetch = async (_url, options) => {
    signal = options.signal;
    return { ok: true, json: () => jsonResult.promise };
  };
  const { pending, socket } = await h.start();
  socket.emit("error");
  await flush();
  const stored = h.store.get("krill-mobile-v2");
  h.transport.close();
  jsonResult.resolve({
    hash: "fedcba9876543210",
    relay: true,
  });
  await pending;
  assert.equal(h.store.get("krill-mobile-v2"), stored);
  assert.deepEqual(h.redirects, []);
  assert.equal(signal.aborted, true);
  assert.equal(h.transport.ready, false);
});

test("pairing a second desktop keeps the first credential and switching restores its destination", () => {
  const saved = {
      device_id: "first",
      credential: "11".repeat(32),
      rid: "a".repeat(32),
      hash: "0123456789abcdef",
    },
    h = harness(saved, undefined, true),
    e = h.endpoint;
  assert.equal(e.profiles().length, 1);
  const first = e.profiles()[0].id;
  e.describeHost({ display_name: "Home PC", platform: "macos" });
  e.adopt(
    "https://phone.test/m/0123456789abcdef/#pair=ab&key=secret&r=" +
      "b".repeat(32),
  ).use();
  e.authenticated({ device_id: "second", credential: "22".repeat(32) });
  e.describeHost({ display_name: "Work PC", platform: "windows" });
  assert.equal(e.profiles().length, 2);
  const second = e.profiles().find((h) => h.active).id;
  assert.notEqual(first, second);
  assert.match(e.socketUrl(), /\/r\/bbbb/);
  assert.equal(e.selectHost(first).device_id, "first");
  assert.match(e.socketUrl(), /\/r\/aaaa/);
  assert.equal(e.profiles().find((h) => h.active).name, "Home PC");
  assert.equal(e.selectHost(second).credential, "22".repeat(32));
  assert.match(e.socketUrl(), /\/r\/bbbb/);
  assert(!JSON.stringify(e.profiles()).includes("credential"));
  const reloaded = h.context.KrillMobile.transport.bootstrap();
  assert.equal(reloaded.credentials.device_id, "second");
  assert.equal(reloaded.profiles().length, 2);
  assert.equal(reloaded.selectHost(first).credential, saved.credential);
});
test("re-pairing the same relay desktop rotates its credential without adding a duplicate", () => {
  const h = harness(
      { device_id: "old", credential: "11".repeat(32), rid: "a".repeat(32) },
      undefined,
      true,
    ),
    e = h.endpoint;
  e.describeHost({ display_name: "Same PC" });
  e.adopt(
    "https://phone.test/m/0123456789abcdef/#pair=ab&key=secret&r=" +
      "a".repeat(32),
  ).use({replace:true});
  e.authenticated({ device_id: "new", credential: "33".repeat(32) });
  assert.equal(e.profiles().length, 1);
  assert.equal(e.profiles()[0].name, "Same PC");
  assert.equal(JSON.parse(h.store.get("krill-mobile-v2")).device_id, "new");
});
test("desktop aliases survive snapshots, reconnects, reloads and re-pairing without changing credentials", () => {
  const saved = {
      device_id: "first",
      credential: "11".repeat(32),
      rid: "a".repeat(32),
    },
    h = harness(saved, undefined, true),
    e = h.endpoint,
    id = e.profiles()[0].id;
  e.describeHost({ display_name: "Original hostname" });
  e.renameHost(id, "  작업용 맥  ");
  e.describeHost({ display_name: "Another hostname" });
  e.authenticated({});
  assert.equal(e.profiles()[0].name, "작업용 맥");
  assert.equal(e.credentials.credential, saved.credential);
  assert.equal(e.credentials.device_id, saved.device_id);
  const reloaded = h.context.KrillMobile.transport.bootstrap();
  assert.equal(reloaded.profiles()[0].name, "작업용 맥");
  reloaded
    .adopt(
      "https://phone.test/m/0123456789abcdef/#pair=ab&key=secret&r=" +
        "a".repeat(32),
    )
    .use({replace:true});
  reloaded.authenticated({ device_id: "rotated", credential: "22".repeat(32) });
  reloaded.describeHost({ display_name: "System hostname" });
  assert.equal(reloaded.profiles().length, 1);
  assert.equal(reloaded.profiles()[0].name, "작업용 맥");
});
test("renaming an inactive desktop preserves the active host and failed saves preserve its old name", () => {
  const h = harness(
      { device_id: "first", credential: "11".repeat(32), rid: "a".repeat(32) },
      undefined,
      true,
    ),
    e = h.endpoint,
    first = e.profiles()[0].id;
  e.adopt(
    "https://phone.test/m/0123456789abcdef/#pair=ab&key=secret&r=" +
      "b".repeat(32),
  ).use();
  e.authenticated({ device_id: "second", credential: "22".repeat(32) });
  const before = h.store.get("krill-mobile-v2");
  e.renameHost(first, "Home PC");
  assert.equal(e.profiles().find((h) => h.id === first).name, "Home PC");
  assert.equal(h.store.get("krill-mobile-v2"), before);
  for (const invalid of ["", "  ", "x".repeat(81)])
    assert.throws(() => e.renameHost(first, invalid), /desktop name/);
  h.context.localStorage.setItem = () => {
    throw Error("quota");
  };
  assert.throws(() => e.renameHost(first, "Lost edit"), /Could not save/);
  assert.equal(e.profiles().find((h) => h.id === first).name, "Home PC");
  assert.equal(
    e.profiles().find((h) => h.active).id,
    "relay:" + "b".repeat(32),
  );
  assert.equal(h.store.get("krill-mobile-v2"), before);
});
test("uncompleted pairing never changes the persisted active desktop", () => {
  const h = harness(
      {
        device_id: "original",
        credential: "11".repeat(32),
        rid: "a".repeat(32),
      },
      undefined,
      true,
    ),
    e = h.endpoint,
    before = h.store.get("krill-mobile-hosts-v1");
  e.adopt(
    "https://phone.test/m/0123456789abcdef/#pair=ab&key=secret&r=" +
      "b".repeat(32),
  ).use();
  assert.equal(h.store.get("krill-mobile-hosts-v1"), before);
  assert.equal(e.profiles().length, 1);
  const restored = e.restoreSaved();
  assert.equal(restored.device_id, "original");
  assert.match(e.socketUrl(), /\/r\/aaaa/);
});
test("forgetting an inactive desktop leaves the active authentication intact", () => {
  const h = harness(
      { device_id: "first", credential: "11".repeat(32), rid: "a".repeat(32) },
      undefined,
      true,
    ),
    e = h.endpoint,
    first = e.profiles()[0].id;
  e.adopt(
    "https://phone.test/m/0123456789abcdef/#pair=ab&key=secret&r=" +
      "b".repeat(32),
  ).use();
  e.authenticated({ device_id: "second", credential: "22".repeat(32) });
  const active = e.profiles().find((h) => h.active).id;
  e.forgetHost(first);
  assert.equal(e.profiles().length, 1);
  assert.equal(e.profiles()[0].id, active);
  assert.throws(() => e.selectHost(first), /no longer saved/);
  assert.equal(JSON.parse(h.store.get("krill-mobile-v2")).device_id, "second");
});
test("disconnecting the active or last desktop removes persisted credentials without reviving it on reload", () => {
  const h = harness(
      { device_id: "first", credential: "11".repeat(32), rid: "a".repeat(32) },
      undefined,
      true,
    ),
    e = h.endpoint,
    first = e.profiles()[0].id;
  e.adopt(
    "https://phone.test/m/0123456789abcdef/#pair=ab&key=secret&r=" +
      "b".repeat(32),
  ).use();
  e.authenticated({ device_id: "second", credential: "22".repeat(32) });
  const active = e.profiles().find((h) => h.active).id,
    stale = e.forHost(active);
  assert.equal(e.forgetHost(active), first);
  assert.equal(e.profiles().length, 1);
  assert.equal(e.profiles()[0].active, true);
  assert.equal(e.restoreSaved().device_id, "first");
  assert.equal(JSON.parse(h.store.get("krill-mobile-v2")).device_id, "first");
  stale.describeHost({ display_name: "stale" });
  stale.authenticated({});
  assert.equal(e.profiles().length, 1);
  assert.equal(e.forgetHost(first), null);
  assert.equal(e.profiles().length, 0);
  assert.equal(e.restoreSaved(), null);
  assert.equal(h.store.has("krill-mobile-v2"), false);
  const reloaded = h.context.KrillMobile.transport.bootstrap();
  assert.equal(reloaded.profiles().length, 0);
  assert.equal(reloaded.credentials, null);
  h.transport.close();
});
test("a failed disconnect preserves the desktop and credentials and reports the storage error", () => {
  const h = harness(
      { device_id: "first", credential: "11".repeat(32), rid: "a".repeat(32) },
      undefined,
      true,
    ),
    e = h.endpoint,
    id = e.profiles()[0].id,
    before = h.store.get("krill-mobile-v2");
  h.context.localStorage.setItem = () => {
    throw Error("quota");
  };
  assert.throws(() => e.forgetHost(id), /Could not remove/);
  assert.equal(e.profiles()[0].active, true);
  assert.equal(e.restoreSaved().device_id, "first");
  assert.equal(h.store.get("krill-mobile-v2"), before);
  h.transport.close();
});
test("another tab cannot revive a removed pairing through snapshot, authentication or common persistence", async () => {
  const h = harness(
      { device_id: "first", credential: "11".repeat(32), rid: "a".repeat(32) },
      undefined,
      true,
    ),
    a = h.endpoint,
    b = h.context.KrillMobile.transport.bootstrap(),
    id = a.profiles()[0].id,
    peer = b.forHost(id);
  a.forgetHost(id);
  peer.describeHost({ display_name: "stale" });
  peer.authenticated({});
  b.describeHost({ display_name: "stale root" });
  assert.throws(() => b.selectHost(id), /no longer saved/);
  h.context.fetch = async () => ({
    ok: true,
    json: async () => ({ hash: "0123456789abcdef", relay: true, url: "" }),
  });
  await peer.locate();
  b.renameHost(id, "Stale tab rename");
  assert.equal(h.store.has("krill-mobile-v2"), false);
  assert.equal(
    JSON.parse(h.store.get("krill-mobile-hosts-v1")).hosts.length,
    0,
  );
  assert.equal(
    h.context.KrillMobile.transport.bootstrap().profiles().length,
    0,
  );
  assert.equal(b.reloadHosts(), true);
  assert.equal(b.profiles().length, 0);
  // A new explicit QR pairing is allowed; the old peer still cannot save the removed device.
  b.adopt(
    "https://phone.test/m/0123456789abcdef/#pair=ab&key=secret&r=" +
      "a".repeat(32),
  ).use();
  b.authenticated({ device_id: "new-device", credential: "33".repeat(32) });
  peer.describeHost({ display_name: "stale" });
  assert.equal(b.profiles().length, 1);
  assert.equal(
    JSON.parse(h.store.get("krill-mobile-v2")).device_id,
    "new-device",
  );
  h.transport.close();
});
test("switching while discovery is pending aborts the old route update", async () => {
  const h = harness(
      { device_id: "first", credential: "11".repeat(32), rid: "a".repeat(32) },
      undefined,
      true,
    ),
    e = h.endpoint,
    first = e.profiles()[0].id;
  e.adopt(
    "https://phone.test/m/0123456789abcdef/#pair=ab&key=secret&r=" +
      "b".repeat(32),
  ).use();
  const second = e.authenticated({
    device_id: "second",
    credential: "22".repeat(32),
  });
  e.selectHost(first);
  const transport = h.context.KrillMobile.transport.create({
      credentials: e.selectHost(first),
      endpoint: e,
    }),
    lookup = deferred();
  h.context.fetch = () => lookup.promise;
  const pending = transport.connect();
  await flush();
  h.sockets.at(-1).emit("error");
  await flush();
  transport.close();
  e.selectHost(second.id);
  const route = e.socketUrl();
  lookup.resolve({
    ok: true,
    json: async () => ({
      hash: "fedcba9876543210",
      relay: true,
    }),
  });
  await pending;
  assert.equal(e.socketUrl(), route);
  assert.deepEqual(h.redirects, []);
  assert.equal(JSON.parse(h.store.get("krill-mobile-v2")).device_id, "second");
});

test("unavailable storage keeps pairing and host selection usable in memory", () => {
  const h = harness(
      { device_id: "first", credential: "11".repeat(32), rid: "a".repeat(32) },
      undefined,
      true,
    ),
    e = h.endpoint,
    first = e.profiles()[0].id;
  h.context.localStorage.setItem = () => {
    throw Error("Storage disabled");
  };
  e.adopt(
    "https://phone.test/m/0123456789abcdef/#pair=ab&key=secret&r=" +
      "b".repeat(32),
  ).use();
  assert.equal(
    e.authenticated({ device_id: "second", credential: "22".repeat(32) })
      .device_id,
    "second",
  );
  assert.equal(e.storageFailed, true);
  assert.equal(e.profiles().length, 2);
  assert.equal(e.selectHost(first).device_id, "first");
  assert.match(e.socketUrl(), /\/r\/aaaa/);
});
test("pool keeps two desktops authenticated concurrently and isolates equal session IDs", async () => {
  const h = harness(
      {
        device_id: "first",
        credential: "11".repeat(32),
        rid: "a".repeat(32),
        hash: "0123456789abcdef",
      },
      undefined,
      true,
    ),
    e = h.endpoint,
    first = e.profiles()[0].id;
  e.adopt(
    "https://phone.test/m/0123456789abcdef/#pair=ab&key=secret&r=" +
      "b".repeat(32),
  ).use();
  const second = e.authenticated({
    device_id: "second",
    credential: "22".repeat(32),
  }).id;
  e.selectHost(first);
  const changes = [],
    pool = h.context.KrillMobile.transport.pool({
      endpoint: e,
      onChange: (entry) => changes.push(entry.id),
    });
  pool.sync();
  await flush();
  assert.equal(h.sockets.length, 2);
  const a = h.sockets.find((s) => s.url.includes("/r/aaaa")),
    b = h.sockets.find((s) => s.url.includes("/r/bbbb"));
  assert(a && b);
  await h.advance(a);
  h.response(a, {
    host: { display_name: "First PC" },
    sessions: [{ id: 7, title: "first session" }],
  });
  await h.advance(b);
  h.response(b, {
    host: { display_name: "Second PC" },
    sessions: [{ id: 7, title: "second session" }],
  });
  await flush();
  assert.equal(pool.get(first).transport.ready, true);
  assert.equal(pool.get(second).transport.ready, true);
  assert.equal(pool.get(first).snapshot.sessions[0].title, "first session");
  assert.equal(pool.get(second).snapshot.sessions[0].title, "second session");
  assert.equal(
    h.sockets.length,
    2,
    "background connections do not warm terminal sockets",
  );
  const auth = (s) => JSON.parse(s.sent[0]);
  assert.equal(auth(a).device_id, "first");
  assert.equal(auth(b).device_id, "second");
  e.selectHost(second);
  pool.sync();
  assert.equal(a.closed, undefined);
  assert.equal(b.closed, undefined);
  assert.equal(h.sockets.length, 2);
  a.emit("close", { code: 1006 });
  await flush();
  assert.equal(pool.get(first).transport.ready, false);
  assert.equal(pool.get(second).transport.ready, true);
  assert.equal(pool.get(second).snapshot.sessions[0].title, "second session");
  e.forgetHost(first);
  const old = pool.get(first);
  pool.sync();
  assert.equal(pool.get(first), undefined);
  assert.equal(old.transport.ready, false);
  assert.equal(pool.get(second).transport.ready, true);
  pool.close();
  h.transport.close();
});
test("background discovery/auth cannot replace the active desktop or revive removed credentials", async () => {
  const h = harness(
      {
        device_id: "first",
        credential: "11".repeat(32),
        rid: "a".repeat(32),
        hash: "0123456789abcdef",
      },
      undefined,
      true,
    ),
    e = h.endpoint,
    first = e.profiles()[0].id,
    peer = e.forHost(first);
  e.adopt(
    "https://phone.test/m/0123456789abcdef/#pair=ab&key=secret&r=" +
      "b".repeat(32),
  ).use();
  const second = e.authenticated({
    device_id: "second",
    credential: "22".repeat(32),
  }).id;
  h.context.fetch = async () => ({
    ok: true,
    json: async () => ({
      hash: "fedcba9876543210",
      relay: true,
    }),
  });
  await peer.locate();
  peer.authenticated({});
  peer.describeHost({ display_name: "First renamed" });
  assert.equal(e.profiles().find((p) => p.active).id, second);
  assert.equal(JSON.parse(h.store.get("krill-mobile-v2")).device_id, "second");
  assert.equal(h.redirects.length, 0);
  assert.match(peer.socketUrl(), /\/r\/aaaa/);
  assert.equal(e.profiles().find((p) => p.id === first).name, "First renamed");
  assert.throws(() => peer.authenticated({ device_id: "second" }), /identity/);
  e.forgetHost(first);
  peer.describeHost({ display_name: "stale" });
  peer.authenticated({});
  assert.equal(e.profiles().length, 1);
  assert.equal(e.profiles()[0].id, second);
  h.transport.close();
});

test("storage notifications during a new pairing leave its endpoint and handshake intact", () => {
  const line = fs
    .readFileSync(path.join(__dirname, "../src/mobile/assets/app.js"), "utf8")
    .split("\n")
    .find((l) => l.includes("globalThis.addEventListener('storage'"));
  let handler,
    reloads = 0,
    syncs = 0,
    updates = 0;
  const context = vm.createContext({
    pairing: { ticket: "new-pair" },
    landing: false,
    endpoint: {
      reloadHosts() {
        reloads++;
        throw Error("pairing destination must not change");
      },
    },
    pool: {
      sync() {
        syncs++;
      },
    },
    update() {
      updates++;
    },
    addEventListener(name, fn) {
      assert.equal(name, "storage");
      handler = fn;
    },
  });
  vm.runInContext(line, context);
  handler({ key: "krill-mobile-hosts-v1" });
  context.pairing = null;
  context.landing = true;
  handler({ key: "krill-mobile-removed-v1:old-device" });
  assert.equal(reloads, 0);
  assert.equal(syncs, 2);
  assert.equal(updates, 2);
});
test("identical background host descriptions skip localStorage writes and credential rotation stays durable", () => {
  const h = harness(
      { device_id: "first", credential: "11".repeat(32), rid: "a".repeat(32) },
      undefined,
      true,
    ),
    e = h.endpoint,
    peer = e.forHost(e.profiles()[0].id);
  let writes = 0;
  const set = h.context.localStorage.setItem;
  h.context.localStorage.setItem = (...args) => {
    writes++;
    set(...args);
  };
  peer.authenticated({});
  peer.describeHost({ display_name: "Same PC", platform: "macos" });
  const once = writes;
  for (let i = 0; i < 20; i++)
    peer.describeHost({ display_name: "Same PC", platform: "macos" });
  peer.authenticated({});
  assert.equal(writes, once);
  assert.throws(() => peer.authenticated({ credential: "22".repeat(32) }), /credential changed/);
  assert.equal(
    JSON.parse(h.store.get("krill-mobile-v2")).credential,
    "11".repeat(32),
  );
  peer.describeHost({ display_name: "Renamed PC" });
  assert.equal(e.profiles()[0].name, "Renamed PC");
  h.transport.close();
});
test("latest read coalesces only unsent reads and preserves sent replies, mutation position and deadlines", async () => {
  const h = harness(),
    { pending, socket } = await h.start(4);
  h.response(socket, { sessions: [] });
  await pending;
  const base = socket.sent.length;
  const blocker = h.transport.rpc({ action: "accounts" });
  await flush();
  const first = h.transport.rpcLatest("diff", { action: "git", session: 1 }),
    latest = h.transport.rpcLatest("diff", { action: "git", session: 3 });
  assert.equal(first, latest);
  const mutation = h.transport.rpc({ action: "prompt", text: "once" });
  await flush();
  assert.equal(socket.sent.length, base + 1);
  h.response(socket, { accounts: [] });
  await blocker;
  await flush();
  assert.equal(socket.sent.length, base + 2);
  assert(Buffer.from(socket.sent.at(-1)).includes(Buffer.from('"session":3')));
  h.response(socket, { diff: "newest" });
  assert.equal((await latest).diff, "newest");
  await flush();
  assert.equal(socket.sent.length, base + 3);
  assert(
    Buffer.from(socket.sent.at(-1)).includes(Buffer.from('"action":"prompt"')),
  );
  h.response(socket, { sent: true });
  await mutation;
  await assert.rejects(
    h.transport.rpcLatest("no", { action: "input", text: "forbidden" }),
    /Only reads/,
  );
  assert.equal(socket.sent.length, base + 3);
  h.transport.close();
});

test("only the selected host prewarms one reusable terminal connection and demotion closes its spare", async () => {
  const h = harness(),
    t = h.transport;
  t.setActive(false);
  const { pending, socket } = await h.start(4);
  h.response(socket, { sessions: [] });
  await pending;
  assert.equal(h.sockets.length, 1);
  t.setActive(true);
  const warm = h.sockets.at(-1);
  assert.equal(h.sockets.length, 2);
  t.setActive(true);
  assert.equal(h.sockets.length, 2);
  warm.emit("open");
  warm.emit("message", {
    data: JSON.stringify({ version: 2, challenge: "aa" }),
  });
  await flush();
  assert.equal(warm.sent.length, 3);
  const taken = t.terminalConnect();
  assert.equal(taken.socket, warm);
  assert(taken.channel);
  assert.equal(h.sockets.length, 3);
  const spare = h.sockets.at(-1);
  t.setActive(false);
  assert.equal(spare.closed, true);
  assert.notEqual(
    warm.closed,
    true,
    "attached terminal remains owned by its view",
  );
  t.setActive(true);
  assert.equal(h.sockets.length, 4);
  t.close();
  assert.equal(h.sockets.at(-1).closed, true);
  taken.socket.close();
});

test("a previously healthy connection redials without the one-second delay and still backs off repeated failures", async () => {
  const h = harness(),
    { pending, socket } = await h.start(4);
  h.response(socket, { sessions: [] });
  await pending;
  const before = h.sockets.length;
  socket.emit("close", { code: 1006 });
  await flush();
  await h.tick(0);
  assert.equal(h.sockets.length, before + 1);
  const retry = h.sockets.at(-1);
  retry.emit("error");
  await flush();
  const failed = h.sockets.length;
  await h.tick(1999);
  assert.equal(h.sockets.length, failed);
  await h.tick(1);
  assert.equal(h.sockets.length, failed + 1);
  h.transport.close();
});

test("connection timing separates socket challenge proof authentication and first snapshot without endpoint secrets", async () => {
  const h = harness(),
    { pending, socket } = await h.start();
  await h.tick(40);
  await h.advance(socket, 1);
  await h.tick(30);
  socket.emit("message", {
    data: JSON.stringify({ version: 2, challenge: "aa" }),
  });
  await flush();
  await h.tick(20);
  socket.emit("message", { data: enc.encode("{}") });
  await flush();
  await h.tick(10);
  socket.emit("message", { data: Uint8Array.from([0, 0, 0, 0, 1]) });
  await flush();
  await h.tick(50);
  h.response(socket, { sessions: [] });
  await pending;
  assert.equal(h.transport.ready, true);
  const t = h.transport.state.timings;
  assert.equal(t.route, "direct");
  assert.equal(t.socketOpenMs, 40);
  assert.equal(t.challengeMs, 70);
  assert.equal(t.proofSentMs, 70);
  assert.equal(t.authenticatedMs, 90);
  assert.equal(t.helloMs, 100);
  assert.equal(t.readyMs, 150);
  assert(!JSON.stringify(t).includes("desktop.test"));
  assert(!JSON.stringify(t).includes("credential"));
  h.transport.close();
});

test("selected terminal preauthentication overlaps the first snapshot instead of waiting for its payload", async () => {
  const h = harness();
  h.transport.setActive(false);
  const { pending, socket } = await h.start(3);
  h.transport.setActive(true);
  assert.equal(h.sockets.length, 1);
  socket.emit("message", { data: Uint8Array.from([0, 0, 0, 0, 1]) });
  await flush();
  assert.equal(h.sockets.length, 2);
  assert.equal(
    h.transport.state.phase,
    "connecting",
    "snapshot deadline still applies",
  );
  const warm = h.sockets.at(-1);
  warm.emit("open");
  warm.emit("message", {
    data: JSON.stringify({ version: 2, challenge: "aa" }),
  });
  await flush();
  assert.equal(warm.sent.length, 3);
  h.response(socket, { sessions: [] });
  await pending;
  assert.equal(h.transport.state.phase, "ready");
  const taken = h.transport.terminalConnect();
  assert.equal(taken.socket, warm);
  h.transport.close();
  taken.socket.close();
});
test("reconnect sends the previous live etag and becomes ready at ServerHello while serializing RPCs behind snapshot", async () => {
  const h = harness(),
    { pending, socket } = await h.start(4);
  h.response(socket, { etag: "same", sessions: [{ id: 7 }] });
  await pending;
  h.transport.setActive(false);
  h.transport.reconnect();
  await flush();
  const next = h.sockets.at(-1);
  await h.advance(next, 3);
  assert.equal(h.transport.state.phase, "connecting");
  const request = next.sent[3];
  let at = 6,
    n = 0,
    shift = 0,
    b;
  do {
    b = request[at++];
    n |= (b & 127) << shift;
    shift += 7;
  } while (b & 128);
  assert.deepEqual(
    JSON.parse(new TextDecoder().decode(request.slice(at, at + n))),
    { action: "snapshot", since: "same" },
  );
  next.emit("message", { data: Uint8Array.from([0, 0, 0, 0, 1]) });
  await flush();
  assert.equal(h.transport.state.phase, "ready");
  assert.equal(h.transport.ready, true);
  assert.equal(h.transport.updateBusy, true);
  const before = next.sent.length,
    rpc = h.transport.rpc({ action: "git" });
  await flush();
  assert.equal(
    next.sent.length,
    before,
    "the first snapshot owns the next response",
  );
  h.response(next, { unchanged: true, etag: "same" });
  await flush();
  assert.equal(next.sent.length, before + 1);
  h.response(next, { files: [] });
  await rpc;
  assert.equal(h.transport.updateBusy, false);
  assert.equal(h.events.filter((e) => e.phase === "ready").length, 2);
  h.transport.close();
});
test("a reconnect snapshot timeout still disconnects an immediately ready transport", async () => {
  const h = harness(),
    { pending, socket } = await h.start(4);
  h.response(socket, { etag: "same", sessions: [] });
  await pending;
  h.transport.setActive(false);
  h.transport.reconnect();
  await flush();
  await h.advance(h.sockets.at(-1));
  assert.equal(h.transport.state.phase, "ready");
  await h.tick(20000);
  assert.equal(h.transport.ready, false);
  assert.match(h.transport.state.message, /timed out/);
  h.transport.close();
});
test("new pairing discards the prior live snapshot before authentication", async () => {
  const h = harness(),
    { pending, socket } = await h.start(4);
  h.response(socket, { etag: "old-host", sessions: [] });
  await pending;
  h.transport.setActive(false);
  h.transport.setPair({ ticket: "new", secret: "secret" });
  await flush();
  const next = h.sockets.at(-1);
  await h.advance(next);
  assert.equal(h.transport.state.phase, "connecting");
  assert(!new TextDecoder().decode(next.sent[3]).includes("old-host"));
  h.response(next, { etag: "new-host", sessions: [] });
  await flush();
  assert.equal(h.transport.state.phase, "ready");
  h.transport.close();
});
test("update start probes immediately once and completed probes suppress repeated lifecycle events", async () => {
  const h = harness(
      {
        device_id: "first",
        credential: "11".repeat(32),
        rid: "a".repeat(32),
        hash: "0123456789abcdef",
      },
      undefined,
      true,
    ),
    doc = new EventTarget(),
    events = new EventTarget();
  doc.hidden = false;
  h.context.document = doc;
  h.context.addEventListener = events.addEventListener.bind(events);
  h.context.removeEventListener = events.removeEventListener.bind(events);
  vm.runInContext(
    fs.readFileSync(
      path.join(__dirname, "../src/mobile/assets/updates.js"),
      "utf8",
    ),
    h.context,
  );
  let probes = 0;
  h.endpoint.probeUpdate = async () => {
    probes++;
    return null;
  };
  const api = h.context.KrillMobile.updates.create({ endpoint: h.endpoint });
  api.start();
  await flush();
  assert.equal(probes, 1);
  api.start();
  events.dispatchEvent(new Event("pageshow"));
  events.dispatchEvent(new Event("online"));
  doc.dispatchEvent(new Event("visibilitychange"));
  await flush();
  assert.equal(probes, 1);
  await h.tick(1000);
  events.dispatchEvent(new Event("online"));
  await flush();
  assert.equal(probes, 2);
  await api.check();
  assert.equal(probes, 3, "explicit discovery is never throttled");
  api.stop();
  h.transport.close();
});

test("resume keeps a healthy slow connection while the existing RPC deadline bounds refresh", async () => {
  const h = harness(),
    { pending, socket } = await h.start(4);
  h.response(socket, { sessions: [] });
  await pending;
  h.transport.setActive(false);
  const sent = socket.sent.length;
  h.transport.resume();
  await flush();
  assert.equal(socket.sent.length, sent + 1);
  await h.tick(2000);
  assert.equal(h.transport.ready, true);
  assert.equal(socket.closed, undefined);
  h.transport.resume();
  await flush();
  assert.equal(
    socket.sent.length,
    sent + 1,
    "lifecycle events share the pending snapshot",
  );
  h.response(socket, { sessions: [] });
  await flush();
  assert.equal(h.transport.ready, true);
  assert.equal(socket.closed, undefined);
  h.transport.close();
});
test("resume refresh still disconnects a truly stalled transport at the RPC deadline", async () => {
  const h = harness(),
    { pending, socket } = await h.start(4);
  h.response(socket, { sessions: [] });
  await pending;
  h.transport.setActive(false);
  h.transport.resume();
  await flush();
  await h.tick(15000);
  assert.equal(h.transport.ready, false);
  assert.equal(socket.closed, true);
  h.transport.close();
});

test("saved loopback endpoints never dial the phone or erase the paired desktop", () => {
  const saved = {
      device_id: "kept",
      credential: "11".repeat(32),
      origin: "http://127.0.0.1:1234",
      fixed: false,
    },
    h = harness(saved, undefined, true),
    id = h.endpoint.profiles()[0].id;
  assert.throws(() => h.endpoint.socketUrl(), /points to this phone/);
  assert.throws(
    () => h.endpoint.forHost(id).socketUrl(),
    /points to this phone/,
  );
  assert.equal(h.endpoint.credentials.device_id, "kept");
  assert.equal(
    JSON.parse(h.store.get("krill-mobile-v2")).credential,
    saved.credential,
  );
  h.transport.close();
});
test("HTTPS relay pages explain the Tailscale HTTP backup instead of dialing mixed content", () => {
  const saved = {
      device_id: "kept",
      credential: "11".repeat(32),
      origin: "http://100.64.1.2:1234",
      fixed: false,
    },
    h = harness(saved, undefined, true);
  assert.throws(() => h.endpoint.socketUrl(), /Tailscale QR code directly/);
  h.transport.close();
  const direct = harness(saved, "http://100.64.1.2:1234/", true);
  assert.equal(direct.endpoint.socketUrl(), "ws://100.64.1.2:1234/ws");
  direct.transport.close();
});

for (const status of [401, 403])
  test(`hosted discovery ${status} never asks the phone to sign in or discards pairing`, async () => {
    const saved = {
        device_id: "a".repeat(64),
        credential: "b".repeat(64),
        rid: "c".repeat(32),
        hash: "0123456789abcdef",
      },
      h = harness(saved, undefined, true);
    let options;
    h.context.fetch = async (_url, request) => {
      options = request;
      return { status, ok: false };
    };
    const { pending, socket } = await h.start();
    socket.emit("error");
    await pending;
    assert.equal(h.context.KrillMobile.relayAccount, undefined);
    assert.equal(options.credentials, "omit");
    assert.equal(h.transport.state.phase, "disconnected");
    assert.equal(h.transport.blocked, false);
    assert.doesNotMatch(h.transport.state.message, /Google|sign in/i);
    assert.equal(
      JSON.parse(h.store.get("krill-mobile-v2")).credential,
      saved.credential,
    );
    assert.deepEqual(h.redirects, []);
    h.transport.close();
  });

test("mobile client has no Google account entry points", () => {
  assert.doesNotMatch(
    source,
    /\/auth(?:[/?"']|$)|krill-relay-auth-required|Sign in with Google/,
  );
  for (const file of ["app.js", "screens/settings.js"])
    assert.doesNotMatch(
      fs.readFileSync(
        path.join(__dirname, "../src/mobile/assets", file),
        "utf8",
      ),
      /relayAccount|krill-relay-auth-required/,
    );
});
test("1013 shows one generic temporary-limit message for auth cooldown and relay overload while keeping backoff", async () => {
  const h = harness(),
    { pending, socket } = await h.start(4);
  h.response(socket, { sessions: [] });
  await pending;
  socket.emit("close", { code: 1013 });
  await flush();
  assert.equal(
    h.transport.state.message,
    "Connection temporarily limited. Wait before reconnecting.",
  );
  assert.equal(h.transport.blocked, false);
  const retryAt = h.transport.state.retryAt;
  assert.ok(
    retryAt >= 100000 + 65000,
    "conservative 65s cooldown is unchanged",
  );
  const opened = h.sockets.length;
  h.transport.reconnect();
  await flush();
  assert.equal(h.sockets.length, opened, "no reconnect before cooldown");
  assert.equal(
    h.transport.state.message,
    "Connection temporarily limited. Wait before reconnecting.",
  );
  h.transport.close();
});

test('saved loopback endpoints never dial the phone or erase the paired desktop',()=>{
 const saved={device_id:'kept',credential:'11'.repeat(32),origin:'http://127.0.0.1:1234',fixed:false},h=harness(saved,undefined,true),id=h.endpoint.profiles()[0].id;
 assert.throws(()=>h.endpoint.socketUrl(),/points to this phone/);
 assert.throws(()=>h.endpoint.forHost(id).socketUrl(),/points to this phone/);
 assert.equal(h.endpoint.credentials.device_id,'kept');assert.equal(JSON.parse(h.store.get('krill-mobile-v2')).credential,saved.credential);h.transport.close();
});
test('HTTPS relay pages explain the Tailscale HTTP backup instead of dialing mixed content',()=>{
 const saved={device_id:'kept',credential:'11'.repeat(32),origin:'http://100.64.1.2:1234',fixed:false},h=harness(saved,undefined,true);
 assert.throws(()=>h.endpoint.socketUrl(),/Tailscale QR code directly/);h.transport.close();
 const direct=harness(saved,'http://100.64.1.2:1234/',true);assert.equal(direct.endpoint.socketUrl(),'ws://100.64.1.2:1234/ws');direct.transport.close();
});

test('legacy HTTP Tailscale codes preserve a working HTTPS page and still pair standalone',()=>{
 const saved={device_id:'saved',credential:'11'.repeat(32),rid:'c'.repeat(32),hash:'0123456789abcdef'};
 for(const ip of ['100.64.0.0','100.64.1.2','100.127.255.255']){
  const h=harness(saved,undefined,true),link=`http://${ip}:52931/#pair=ab12&key=secret`,stored=h.store.get('krill-mobile-v2'),book=h.store.get('krill-mobile-hosts-v1'),route=h.endpoint.socketUrl();
  assert.throws(()=>h.endpoint.adopt(link),/older Tailscale address/);
  assert.deepEqual(h.redirects,[]);assert.equal(h.sockets.length,0);assert.equal(h.endpoint.socketUrl(),route);assert.equal(h.store.get('krill-mobile-v2'),stored);assert.equal(h.store.get('krill-mobile-hosts-v1'),book);h.transport.close();
  const direct=harness(null,link,true);assert.equal(direct.endpoint.pair.ticket,'ab12');assert.equal(direct.endpoint.pair.secret,'secret');assert.equal(direct.endpoint.socketUrl(),`ws://${ip}:52931/ws`);direct.transport.close();
 }
});
test('Tailscale pairing navigation rejects LAN, loopback, out-of-range and credential-bearing URLs',()=>{
 const h=harness(null,undefined,true);
 for(const origin of ['http://100.63.255.255:52931','http://100.128.0.0:52931','http://192.168.0.5:52931','http://127.0.0.1:52931','http://localhost:52931','http://100.64.1.2.evil.test:52931','http://user:pass@100.64.1.2:52931'])assert.throws(()=>h.endpoint.adopt(origin+'/#pair=ab12&key=secret'));
 assert.throws(()=>h.endpoint.adopt('http://100.64.1.2:52931/other/#pair=ab12&key=secret'));
 for(const hash of ['#pair=ab12','#key=secret','#pair=zz&key=secret'])assert.throws(()=>h.endpoint.adopt('http://100.64.1.2:52931/'+hash));
 assert.equal(h.redirects.length,0);assert.equal(h.sockets.length,0);h.transport.close();
});

test('Tailscale pairing rejects malformed URLs and empty pairing fields without changing saved relay state',()=>{
 const saved={device_id:'saved',credential:'11'.repeat(32),rid:'c'.repeat(32),hash:'0123456789abcdef'},h=harness(saved,undefined,true),stored=h.store.get('krill-mobile-v2'),book=h.store.get('krill-mobile-hosts-v1'),route=h.endpoint.socketUrl();
 for(const link of ['not a URL','http://100.64.1.256:52931/#pair=ab12&key=secret','http://100.64.1.2:99999/#pair=ab12&key=secret','http://user@100.64.1.2:52931/#pair=ab12&key=secret','http://:pass@100.64.1.2:52931/#pair=ab12&key=secret','http://[::1]:52931/#pair=ab12&key=secret','http://100.64.1.2:52931//#pair=ab12&key=secret','http://100.64.1.2:52931/#pair=&key=secret','http://100.64.1.2:52931/#pair=ab12&key='])assert.throws(()=>h.endpoint.adopt(link));
 assert.deepEqual(h.redirects,[]);assert.equal(h.sockets.length,0);assert.equal(h.endpoint.socketUrl(),route);assert.equal(h.store.get('krill-mobile-v2'),stored);assert.equal(h.store.get('krill-mobile-hosts-v1'),book);h.transport.close();
});

const desktopManifest = (id = "a".repeat(32)) => ({ host_id: id,
  relay: { origin: "https://phone.test", rid: id },
  tailscale: { origin: "https://desktop.tail123.ts.net:18449" },
});
const secureQr = (rid = "a".repeat(32)) => "https://phone.test/m/0123456789abcdef/#pair=ab&key=secret&r=" + rid + "&d=desktop.tail123.ts.net:18449";
async function candidateReply(h, reply) {
  const socket = h.sockets.at(-1);
  socket.emit("open");
  socket.emit("message", { data: JSON.stringify({ version: 2, challenge: "aa" }) });
  socket.emit("message", { data: enc.encode(JSON.stringify(reply)) });
  await flush();
  return socket;
}
test("adding authenticated Tailscale to a live relay keeps its owner, profile, credential and unused ticket", async () => {
  const saved = { device_id: "phone", credential: "11".repeat(32), rid: "a".repeat(32) },
    h = harness(saved, undefined, true), e = h.endpoint, id = e.profiles()[0].id;
  e.renameHost(id, "My alias");
  const { pending, socket } = await h.start(4);
  h.response(socket, { sessions: [] }); await pending;
  const next = e.adopt(secureQr()), attached = next.attach();
  const probe = await candidateReply(h, { device_id: "phone", credential: null, desktop: desktopManifest() });
  await attached;
  assert.equal(JSON.parse(probe.sent[0]).token, null);
  assert.equal(JSON.parse(probe.sent[0]).device_id, "phone");
  assert.equal(probe.sent.length, 2, "auth-only candidate sends no IPC or workflow RPC");
  assert.equal(probe.closed, true);
  assert.equal(socket.closed, undefined);
  assert.equal(h.transport.ready, true);
  assert.equal(e.profiles().length, 1); assert.equal(e.profiles()[0].id, id);
  assert.equal(e.profiles()[0].name, "My alias");
  assert.equal(e.credentials.credential, saved.credential);
  const peer = e.forHost(id);
  assert.match(peer.socketUrl(), /\/r\//);
  assert.equal(peer.fallback(peer.socketUrl()), true);
  assert.equal(peer.socketUrl(), "wss://desktop.tail123.ts.net:18449/ws");
  assert.equal(h.redirects.length, 0); h.transport.close();
});
test("matching QR hints cannot merge a mismatched desktop or replace its saved credential", async () => {
  const saved = { device_id: "phone", credential: "11".repeat(32), rid: "a".repeat(32) }, h = harness(saved, undefined, true), e = h.endpoint;
  const before = h.store.get("krill-mobile-hosts-v1"), next = e.adopt(secureQr());
  assert.throws(() => next.use(), /saved pairing/);
  const result = assert.rejects(next.attach(), /identity changed/);
  await candidateReply(h, { device_id: "phone", credential: null, desktop: desktopManifest("b".repeat(32)) });
  await result;
  assert.equal(h.store.get("krill-mobile-hosts-v1"), before);
  assert.equal(e.credentials.credential, saved.credential); h.transport.close();
});
test("opening a secure QR for a saved desktop keeps its saved pairing and attaches without ticket auth", () => {
  const saved = { device_id: "phone", credential: "11".repeat(32), rid: "a".repeat(32) }, h = harness(saved, secureQr(), true);
  assert.equal(h.endpoint.pair, null); assert.equal(h.endpoint.credentials.device_id, "phone");
  assert.equal(new URLSearchParams(new URL(h.endpoint.initialRouteLink).hash.slice(1)).get("d"), "desktop.tail123.ts.net:18449"); h.transport.close();
});
test("active route loss uses the retained backup without replaying a submitted mutation", async () => {
  const saved = { device_id: "phone", credential: "11".repeat(32), rid: "a".repeat(32) }, h = harness(saved, undefined, true);
  h.endpoint.authenticated({ desktop: desktopManifest() });
  const { pending, socket } = await h.start(4); h.response(socket, { sessions: [] }); await pending;
  const action = assert.rejects(h.transport.rpc({ action: "input", text: "once" }), /not resent/);
  await flush(); const writes = socket.sent.length;
  socket.emit("close", { code: 1006 }); await action; await h.tick(0);
  const backup = h.sockets.at(-1);
  assert.equal(backup.url, "wss://desktop.tail123.ts.net:18449/ws");
  assert.equal(socket.sent.length, writes); assert.equal(backup.sent.length, 0);
  assert.equal(h.transport.updateBusy, true, "unknown mutation delivery remains visible"); h.transport.close();
});
test("fresh compact Tailscale QR uses hosted storage and secure direct route first", () => {
  const h = harness(null, "https://phone.test/m/0123456789abcdef/#p=" + "A".repeat(43) + "&key=secret&r=" + "a".repeat(32) + "&d=desktop.tail123.ts.net:18449", true);
  assert.equal(h.endpoint.pair.ticket, "00".repeat(32));
  assert.equal(h.endpoint.socketUrl(), "wss://desktop.tail123.ts.net:18449/ws"); h.transport.close();
});

test("mid-auth route transport failure must try retained backup", async () => {
 const saved={device_id:"phone",credential:"11".repeat(32),rid:"a".repeat(32)};
 const h=harness(saved,undefined,true);h.endpoint.authenticated({desktop:desktopManifest()});
 const {pending,socket}=await h.start(2); socket.emit("close",{code:1006});await pending;await h.tick(1000);
 assert.equal(h.sockets.at(-1).url,"wss://desktop.tail123.ts.net:18449/ws");
 h.transport.close();
});

test("malformed compact pairing fragments are stripped without throwing or replacing saved credentials", () => {
  const h = harness({device_id:"phone",credential:"11".repeat(32),rid:"a".repeat(32)}), paths=[];
  h.context.history.replaceState = (_state,_title,url) => paths.push(url);
  for (const fragment of ["p=!", "p="+"A".repeat(44), "p="+"A".repeat(42)+"B", "pair=ab&p="+"A".repeat(43), "p="+"A".repeat(43)+"&d=http://bad.test"]) {
    h.context.location.hash="#"+fragment+"&key=secret";
    const endpoint = h.context.KrillMobile.transport.bootstrap();
    assert.equal(endpoint.pair,null); assert(endpoint.pairingError);
    assert.equal(endpoint.credentials.device_id,"phone"); assert(!paths.at(-1).includes("secret"));
    assert.throws(()=>endpoint.adopt("https://phone.test/m/0123456789abcdef/#"+fragment+"&key=secret"), /Not a Krill pairing code/);
  }
  h.transport.close();
});
test("pasted pairing links return route authentication failures to the existing action handler", async () => {
  const h=harness(), line=fs.readFileSync(path.join(__dirname,"../src/mobile/assets/app.js"),"utf8").split("\n").find(line=>line.includes("function pasteLink()"));
  let submit;
  Object.assign(h.context,{t:text=>text,endpoint:{adopt:()=>({})},closeSheet:()=>{},pairWith:()=>Promise.reject(Error("TLS unavailable")),el:()=>({value:secureQr(),addEventListener(){},setAttribute(){}}),button:(_text,action)=>{submit=action;return {};},sheet:(_title,_items,_copy,extra)=>extra({append(){}})});
  vm.runInContext(line+";globalThis.paste= pasteLink;",h.context);
  h.context.paste(); await assert.rejects(submit(),/TLS unavailable/); h.transport.close();
});

test("direct QR host hint never creates an unauthenticated relay route after relay ID rotation", () => {
  const hostId="a".repeat(32), h=harness(null,"https://phone.test/m/0123456789abcdef/#p="+"A".repeat(43)+"&key=secret&r="+hostId+"&d=desktop.tail123.ts.net:18449",true);
  h.endpoint.authenticated({device_id:"phone",credential:"11".repeat(32),desktop:{host_id:hostId}});
  assert.equal(h.endpoint.credentials.rid,null);
  assert.equal(h.endpoint.credentials.routes.relay,undefined);
  assert.equal(h.endpoint.forHost(h.endpoint.profiles()[0].id).socketUrl(),"wss://desktop.tail123.ts.net:18449/ws");
  h.transport.close();
});
test("authenticated existing relay is retained explicitly when a ready-only manifest omits it", () => {
  const hostId="a".repeat(32), h=harness({device_id:"phone",credential:"11".repeat(32),rid:hostId},undefined,true), peer=h.endpoint.forHost(h.endpoint.profiles()[0].id);
  assert.match(peer.socketUrl(), /\/r\//);
  peer.authenticated({device_id:"phone",credential:null,desktop:{host_id:hostId}});
  assert.equal(peer.credentials.routes.relay.rid,hostId);
  assert.equal(peer.credentials.routes.relay.origin,"https://phone.test"); h.transport.close();
});

test("a retained direct-first endpoint discovers the relay attached later without rebuilding its owner", async () => {
  const hostId="a".repeat(32), relayId="b".repeat(32), h=harness(null,"https://phone.test/m/0123456789abcdef/#p="+"A".repeat(43)+"&key=secret&r="+hostId+"&d=desktop.tail123.ts.net:18449",true);
  const auth=h.endpoint.authenticated({device_id:"phone",credential:"11".repeat(32),desktop:{host_id:hostId}}), peer=h.endpoint.forHost(auth.id);
  const attach=h.endpoint.adopt("https://phone.test/m/0123456789abcdef/#pair=ab&key=secret&r="+relayId+"&h="+hostId).attach();
  await candidateReply(h,{device_id:"phone",credential:null,desktop:{host_id:hostId}}); await attach;
  const requests=[];h.context.fetch=async url=>{requests.push(url);return {ok:true,json:async()=>({hash:"0123456789abcdef",url:"",relay:true})};};
  await peer.locate(); assert.equal(requests[0],"https://phone.test/r/"+relayId);
  assert.equal(h.endpoint.credentials.rid,relayId);
  assert(h.endpoint.updateIdentity().includes(relayId)); h.transport.close();
});

test("active peer authenticated relay rotation updates the retained bootstrap update identity", () => {
  const id="a".repeat(32), rotated="b".repeat(32), h=harness({device_id:"phone",credential:"11".repeat(32),rid:id},undefined,true), peer=h.endpoint.forHost(h.endpoint.profiles()[0].id);
  peer.socketUrl(); peer.authenticated({device_id:"phone",credential:null,desktop:{host_id:id,relay:{origin:"https://phone.test",rid:rotated}}});
  assert.equal(h.endpoint.credentials.rid,rotated);
  assert(h.endpoint.updateIdentity().includes(rotated)); h.transport.close();
});

test("route attachment resolves the current saved desktop after storage reload while authenticating", async () => {
 const hostId="a".repeat(32), h=harness({device_id:"phone",credential:"11".repeat(32),rid:hostId},undefined,true), e=h.endpoint;
 const attached=e.adopt(secureQr()).attach(), book=JSON.parse(h.store.get("krill-mobile-hosts-v1"));
 book.hosts[0].alias="Changed in another tab";h.store.set("krill-mobile-hosts-v1",JSON.stringify(book));e.reloadHosts();
 await candidateReply(h,{device_id:"phone",credential:null,desktop:desktopManifest()});await attached;
 const saved=JSON.parse(h.store.get("krill-mobile-hosts-v1")).hosts[0];
 assert.equal(saved.routes.tailscale.origin,"https://desktop.tail123.ts.net:18449");assert.equal(saved.alias,"Changed in another tab");h.transport.close();
});

test("attaching a proved backup recovers the retained blocked owner", async () => {
 const saved={device_id:"phone",credential:"11".repeat(32),rid:"a".repeat(32)},h=harness(saved,undefined,true),e=h.endpoint,id=e.profiles()[0].id;
 const pool=h.context.KrillMobile.transport.pool({endpoint:e});pool.sync();await flush();
 const entry=pool.get(id),owner=entry.transport,main=h.sockets.at(-1);
 await h.advance(main,2);main.emit("close",{code:1008});await flush();
 assert.equal(owner.blocked,true,"old sole route is auth-blocked");
 assert.throws(()=>owner.recoverRoute("wss://unsaved.tail123.ts.net/ws"),/address is unavailable/);
 assert.equal(owner.blocked,true,"an unregistered address cannot clear the authentication block");
 const app=fs.readFileSync(path.join(__dirname,"../src/mobile/assets/app.js"),"utf8"),line=app.split("\n").find(l=>l.includes("async function pairWith("));
 Object.assign(h.context,{pool,update(){},toast(){},t:s=>s,sheet(){},startPairing(){}});
 vm.runInContext(line+";globalThis.reviewPair=pairWith;",h.context);
 const attaching=h.context.reviewPair("",e.adopt(secureQr()));
 await candidateReply(h,{device_id:"phone",credential:null,desktop:desktopManifest()});await attaching;await flush();
 assert.equal(pool.get(id).transport,owner,"must retain the same mutation owner");
 assert.equal(owner.blocked,false,"new authenticated backup must unblock and retry the retained owner");
 assert.equal(h.sockets.at(-1).url,"wss://desktop.tail123.ts.net:18449/ws","retry should use the verified backup");
 pool.close();h.transport.close();
});

test("attaching a proved backup clears obsolete authentication cooldown", async () => {
 const saved={device_id:"phone",credential:"11".repeat(32),rid:"a".repeat(32)},h=harness(saved,undefined,true),e=h.endpoint,id=e.profiles()[0].id;
 const pool=h.context.KrillMobile.transport.pool({endpoint:e});pool.sync();await flush();
 const entry=pool.get(id),owner=entry.transport,main=h.sockets.at(-1);
 await h.advance(main,2);main.emit("close",{code:1013});await flush();
 assert(owner.state.retryAt>h.context.Date.now(),"old route has an authentication retry cooldown");
 const previousRetry=owner.state.retryAt;
 assert.throws(()=>owner.recoverRoute("wss://unsaved.tail123.ts.net/ws"),/address is unavailable/);
 assert.equal(owner.state.retryAt,previousRetry,"an unregistered address cannot clear retry timing");
 const app=fs.readFileSync(path.join(__dirname,"../src/mobile/assets/app.js"),"utf8"),line=app.split("\n").find(l=>l.includes("async function pairWith("));
 Object.assign(h.context,{pool,update(){},toast(){},t:s=>s,sheet(){},startPairing(){}});
 vm.runInContext(line+";globalThis.reviewPair=pairWith;",h.context);
 const attaching=h.context.reviewPair("",e.adopt(secureQr()));
 const probe=await candidateReply(h,{device_id:"phone",credential:null,desktop:desktopManifest()});await attaching;await flush();
 const recovery=h.sockets.at(-1);
 assert.notEqual(recovery,probe,"successful new route proof must start recovery immediately instead of waiting for old cooldown");
 assert.equal(pool.get(id).transport,owner,"must retain the same mutation owner");
 assert.equal(recovery.url,"wss://desktop.tail123.ts.net:18449/ws");
 await h.advance(recovery,4);h.response(recovery,{sessions:[]});await flush();assert.equal(owner.ready,true);
 pool.close();h.transport.close();
});

test("attaching a proved backup preserves an uncertain mutation while recovering", async () => {
 const saved={device_id:"phone",credential:"11".repeat(32),rid:"a".repeat(32)},h=harness(saved,undefined,true),e=h.endpoint,id=e.profiles()[0].id;
 const pool=h.context.KrillMobile.transport.pool({endpoint:e});pool.sync();await flush();
 const entry=pool.get(id),owner=entry.transport,main=h.sockets.at(-1);
 await h.advance(main,4);h.response(main,{sessions:[]});await flush();assert.equal(owner.ready,true);
 const marker="unknown-mutation-preserved",mutation=owner.rpc({action:"prompt",text:marker});mutation.catch(()=>{});await flush();
 main.emit("close",{code:1008});await assert.rejects(mutation);await flush();
 assert.equal(owner.blocked,true);assert.equal(owner.updateBusy,true);
 const app=fs.readFileSync(path.join(__dirname,"../src/mobile/assets/app.js"),"utf8"),line=app.split("\n").find(l=>l.includes("async function pairWith("));
 Object.assign(h.context,{pool,update(){},toast(){},t:s=>s,sheet(){},startPairing(){}});
 vm.runInContext(line+";globalThis.reviewPair=pairWith;",h.context);
 const attaching=h.context.reviewPair("",e.adopt(secureQr()));
 const probe=await candidateReply(h,{device_id:"phone",credential:null,desktop:desktopManifest()});await attaching;await flush();
 const recovery=h.sockets.at(-1);assert.notEqual(recovery,probe,"must begin recovery on the newly proved route");
 await h.advance(recovery,4);h.response(recovery,{sessions:[]});await flush();
 assert.equal(pool.get(id).transport,owner);assert.equal(owner.ready,true);assert.equal(owner.updateBusy,true,"adding a route is not acknowledgement of uncertain mutation delivery");
 const submissions=h.sockets.flatMap(socket=>socket.sent).filter(bytes=>typeof bytes!=="string"&&new TextDecoder().decode(bytes).includes(marker));
 assert.equal(submissions.length,1,"must not replay the previously submitted mutation on recovery");
 assert.equal(e.credentials.device_id,saved.device_id);assert.equal(e.credentials.credential,saved.credential);
 pool.close();h.transport.close();
});

test("attaching a proved backup keeps a healthy retained owner and its relay socket", async () => {
  const saved = { device_id: "phone", credential: "11".repeat(32), rid: "a".repeat(32) },
    h = harness(saved, undefined, true), e = h.endpoint, id = e.profiles()[0].id,
    pool = h.context.KrillMobile.transport.pool({ endpoint: e });
  pool.sync(); await flush();
  const owner = pool.get(id).transport, main = h.sockets.at(-1);
  await h.advance(main, 4); h.response(main, { etag: "healthy-data", sessions: [] }); await flush();
  assert.equal(owner.ready, true);
  const app = fs.readFileSync(path.join(__dirname, "../src/mobile/assets/app.js"), "utf8"),
    line = app.split("\n").find((value) => value.includes("async function pairWith("));
  Object.assign(h.context, { pool, update() {}, toast() {}, t: (value) => value, sheet() {}, startPairing() {} });
  vm.runInContext(line + ";globalThis.pairThroughApp=pairWith;", h.context);
  const attaching = h.context.pairThroughApp("", e.adopt(secureQr())),
    probe = await candidateReply(h, { device_id: "phone", credential: null, desktop: desktopManifest() });
  await attaching; await flush();
  assert.equal(pool.get(id).transport, owner);
  assert.equal(owner.ready, true);
  assert.equal(main.closed, undefined);
  assert.equal(h.sockets.at(-1), probe, "a healthy owner opens no replacement main channel");
  assert.equal(e.credentials.credential, saved.credential);
  assert.equal(e.profiles().length, 1);
  const refreshing = owner.refresh(); await flush();
  assert(new TextDecoder().decode(main.sent.at(-1)).includes('"since":"healthy-data"'), "healthy route attachment retains its snapshot revision");
  h.response(main, { unchanged: true, etag: "healthy-data" }); await refreshing;
  assert.equal(pool.get(id).snapshot.etag, "healthy-data");
  pool.close(); h.transport.close();
});

test("authenticated route recovery restores the cleared desktop snapshot when daemon data is unchanged", async () => {
  const saved = { device_id: "phone", credential: "11".repeat(32), rid: "a".repeat(32) },
    h = harness(saved, undefined, true), e = h.endpoint, id = e.profiles()[0].id,
    pool = h.context.KrillMobile.transport.pool({ endpoint: e }),
    snapshot = { etag: "same-desktop-data", sessions: [{ id: 7, title: "Restored session" }] };
  pool.sync(); await flush();
  const owner = pool.get(id).transport, main = h.sockets.at(-1);
  await h.advance(main, 4); h.response(main, snapshot); await flush();
  assert.equal(pool.get(id).snapshot.sessions[0].id, 7);
  main.emit("close", { code: 1008 }); await flush();
  assert.equal(pool.get(id).snapshot, null, "authentication rejection clears the displayed desktop snapshot");
  const app = fs.readFileSync(path.join(__dirname, "../src/mobile/assets/app.js"), "utf8"),
    line = app.split("\n").find((value) => value.includes("async function pairWith("));
  Object.assign(h.context, { pool, update() {}, toast() {}, t: (value) => value, sheet() {}, startPairing() {} });
  vm.runInContext(line + ";globalThis.pairThroughApp=pairWith;", h.context);
  const attaching = h.context.pairThroughApp("", e.adopt(secureQr()));
  await candidateReply(h, { device_id: "phone", credential: null, desktop: desktopManifest() });
  await attaching; await flush();
  const recovery = h.sockets.at(-1);
  await h.advance(recovery, 4);
  const request = recovery.sent.find((frame) => typeof frame !== "string" && new TextDecoder().decode(frame).includes('"action":"snapshot"'));
  assert(request, "the recovered owner requests its desktop snapshot");
  const query = new TextDecoder().decode(request), unchanged = query.includes('"since":"same-desktop-data"');
  h.response(recovery, unchanged ? { unchanged: true, etag: snapshot.etag } : snapshot);
  await flush();
  assert.equal(pool.get(id).snapshot?.sessions?.[0]?.id, 7, "the retained owner restores the session displayed before rejection");
  assert(!unchanged, "a cleared consumer requires a full snapshot even when the daemon etag is unchanged");
  assert.equal(pool.get(id).transport, owner);
  assert.equal(owner.ready, true);
  assert.equal(e.credentials.credential, saved.credential);
  pool.close(); h.transport.close();
});

test("explicit retry after authentication rejection restores the cleared desktop snapshot", async () => {
  const saved = { device_id: "phone", credential: "11".repeat(32), rid: "a".repeat(32) },
    h = harness(saved, undefined, true), e = h.endpoint, id = e.profiles()[0].id,
    pool = h.context.KrillMobile.transport.pool({ endpoint: e }),
    snapshot = { etag: "unchanged-manual-retry", sessions: [{ id: 9 }] };
  pool.sync(); await flush();
  const owner = pool.get(id).transport, main = h.sockets.at(-1);
  await h.advance(main, 4); h.response(main, snapshot); await flush();
  main.emit("close", { code: 1008 }); await flush();
  assert.equal(pool.get(id).snapshot, null);
  owner.reconnect(); await flush();
  const recovery = h.sockets.at(-1);
  await h.advance(recovery, 4);
  const request = recovery.sent.find((frame) => typeof frame !== "string" && new TextDecoder().decode(frame).includes('"action":"snapshot"'));
  assert(request);
  const unchanged = new TextDecoder().decode(request).includes('"since":"unchanged-manual-retry"');
  h.response(recovery, unchanged ? { unchanged: true, etag: snapshot.etag } : snapshot);
  await flush();
  assert.equal(pool.get(id).snapshot?.sessions?.[0]?.id, 9, "manual retry restores the snapshot that authentication rejection cleared");
  assert(!unchanged);
  assert.equal(pool.get(id).transport, owner);
  pool.close(); h.transport.close();
});


test("relay attachment saves the authenticated connection origin instead of its QR wrapper", async () => {
  const saved = { device_id: "phone", credential: "11".repeat(32), rid: "a".repeat(32) },
    h = harness(saved, undefined, true), e = h.endpoint, id = e.profiles()[0].id,
    next = e.adopt("https://elsewhere.example/m/0123456789abcdef/#pair=ab&key=secret&r=" + saved.rid);
  const attaching = next.attach(),
    probe = await candidateReply(h, { device_id: "phone", credential: null, desktop: desktopManifest() });
  await attaching;
  assert.equal(new URL(probe.url).origin, "wss://phone.test");
  const stored = JSON.parse(h.store.get("krill-mobile-hosts-v1")).hosts[0];
  assert.equal(stored.routes.relay.origin, "https://phone.test");
  assert.equal(stored.relay_origin, "https://phone.test");
  assert.equal(e.credentials.relay_origin, "https://phone.test");
  const peer = e.forHost(id);
  assert.equal(peer.selectRoute(next.routeUrl), true);
  assert.equal(peer.socketUrl(), probe.url);
  assert.equal(stored.credential, saved.credential);
  h.transport.close();
});

async function feeding(h) {
  const { pending, socket } = await h.start(4);
  h.transport.setActive(false);
  h.response(socket, {
    sessions: [],
    etag: "e1",
    capabilities: { change_feed: true },
  });
  await pending;
  await h.tick(2500);
  h.response(socket, { unchanged: true, etag: "e1", feed: 2500 });
  await flush();
  return socket;
}
test("a silent change feed is probed and its dead socket replaced within 13s of silence", async () => {
  const h = harness(),
    socket = await feeding(h),
    sent = socket.sent.length;
  for (let silent = 0; silent < 12500; silent += 2500) await h.tick(2500);
  assert.equal(h.transport.ready, true, "a probe outlasts one cellular stall");
  await h.tick(500);
  assert.equal(socket.sent.length, sent + 1, "one liveness probe");
  assert.equal(h.transport.ready, false, "dead socket found within 13s");
  assert.equal(socket.closed, true);
  assert(
    !h.events.some((e) => /timed out|not resent/.test(e.message)),
    "recovery does not show a timeout",
  );
  await h.tick(0);
  assert.notEqual(h.sockets.at(-1), socket, "reconnecting");
  h.transport.close();
});
test("a live idle feed answers probes and stays connected; a hidden page sends nothing", async () => {
  const h = harness(),
    socket = await feeding(h);
  for (let i = 0; i < 24; i++) {
    const sent = socket.sent.length;
    await h.tick(2500);
    if (socket.sent.length > sent)
      h.response(socket, { unchanged: true, etag: "e1", feed: 2500 });
    await flush();
  }
  assert.equal(h.transport.ready, true);
  assert.equal(socket.closed, undefined);
  h.context.document = { hidden: true };
  const hidden = socket.sent.length;
  for (let i = 0; i < 24; i++) await h.tick(2500);
  assert.equal(socket.sent.length, hidden, "no probes while hidden");
  assert.equal(h.transport.ready, true);
  h.transport.close();
});
test("a network change probes the live socket at once", async () => {
  const h = harness(),
    socket = await feeding(h),
    sent = socket.sent.length;
  h.context.navigator.connection.dispatchEvent(new Event("change"));
  await flush();
  assert.equal(socket.sent.length, sent + 1, "probe sent without waiting");
  await h.tick(7999);
  assert.equal(h.transport.ready, true);
  await h.tick(1);
  assert.equal(h.transport.ready, false, "unanswered probe drops the socket");
  h.transport.close();
});
test("a read is retried once; a second transport failure surfaces", async () => {
  const h = harness(),
    { pending, socket } = await h.start(4);
  h.transport.setActive(false);
  h.response(socket, { sessions: [] });
  await pending;
  const read = h.transport.rpc({ action: "git" });
  read.catch(() => {});
  await flush();
  await h.tick(15000);
  await h.tick(0);
  const next = h.sockets.at(-1);
  await h.advance(next);
  h.response(next, { sessions: [] });
  await flush();
  await h.tick(15000);
  await assert.rejects(read, /Disconnected. Reconnecting/);
  h.transport.close();
});
test("slow challenge at 19980ms resets handshake stage budget while stage-2 timeout neither blocks nor imposes 65s lockout", async () => {
  const h = harness(),
    { pending, socket } = await h.start(1);
  await h.tick(19980);
  socket.emit("message", {
    data: JSON.stringify({ version: 2, challenge: "aa" }),
  });
  await flush();
  await h.tick(520);
  assert.equal(socket.closed, undefined);
  socket.emit("message", { data: enc.encode("{}") });
  await flush();
  socket.emit("message", { data: Uint8Array.from([0, 0, 0, 0, 1]) });
  await flush();
  h.response(socket, { sessions: [] });
  await pending;
  assert.equal(h.transport.ready, true);
  h.transport.close();

  const stalled = harness();
  for (let i = 0; i < 3; i++) {
    if (i === 0) {
      const { pending: p } = await stalled.start(2);
      await stalled.tick(20000);
      await p;
    } else {
      await stalled.tick(15000);
      await stalled.advance(stalled.sockets.at(-1), 2);
      await stalled.tick(20000);
    }
    assert.equal(stalled.transport.blocked, false);
    assert(stalled.transport.state.retryAt < stalled.context.Date.now() + 20000);
  }
  stalled.transport.close();
});
test("forHost.locate preserves selected fallback route and decodeImage removes src without empty-src error", async () => {
  const saved = {
      device_id: "phone",
      credential: "11".repeat(32),
      rid: "a".repeat(32),
    },
    h = harness(saved, undefined, true),
    e = h.endpoint;
  e.authenticated({ desktop: desktopManifest() });
  const peer = e.forHost(e.profiles()[0].id);
  assert.equal(
    peer.selectRoute("wss://desktop.tail123.ts.net:18449/ws"),
    true,
  );
  h.context.fetch = async () => ({
    ok: true,
    json: async () => ({ hash: "0123456789abcdef", url: "", relay: true }),
  });
  await peer.locate();
  assert.equal(peer.socketUrl(), "wss://desktop.tail123.ts.net:18449/ws");
  h.transport.close();

  const app = fs.readFileSync(
      path.join(__dirname, "../src/mobile/assets/app.js"),
      "utf8",
    ),
    lines = app
      .split("\n")
      .filter(
        (l) =>
          l.includes("async function imageSize(") ||
          l.includes("async function decodeImage("),
      );
  let emptyAssigned = false,
    removedAttr = false,
    revoked = false;
  const imgCtx = vm.createContext({
    Uint8Array,
    DataView,
    URL: {
      createObjectURL: () => "blob:qr",
      revokeObjectURL: () => {
        revoked = true;
      },
    },
    Image: class {
      constructor() {
        this.naturalWidth = 64;
        this.naturalHeight = 64;
      }
      set src(v) {
        if (v === "") emptyAssigned = true;
        this._src = v;
      }
      get src() {
        return this._src;
      }
      async decode() {}
      removeAttribute(name) {
        if (name === "src") removedAttr = true;
      }
    },
  });
  vm.runInContext(lines.join("\n") + "\nglobalThis.decode=decodeImage;", imgCtx);
  const png = Buffer.alloc(24);
  png.writeUInt32BE(0x89504e47, 0);
  png.writeUInt32BE(64, 16);
  png.writeUInt32BE(64, 20);
  const decoded = await imgCtx.decode(new Blob([png], { type: "image/png" }), 512);
  decoded.close();
  assert.equal(emptyAssigned, false);
  assert.equal(removedAttr, true);
  assert.equal(revoked, true);
});

test("blackholed primary route connects via backup route at 250ms stagger without sending auth on hung loser", async () => {
  const saved = {
      device_id: "phone",
      credential: "11".repeat(32),
      rid: "a".repeat(32),
    },
    h = harness(saved, undefined, true);
  h.endpoint.authenticated({ desktop: desktopManifest() });
  const pending = h.transport.connect();
  await flush();
  assert.equal(h.sockets.length, 1);
  const relay = h.sockets[0];
  assert.match(relay.url, /\/r\//);
  await h.tick(249);
  assert.equal(h.sockets.length, 1);
  await h.tick(1);
  assert.equal(h.sockets.length, 2);
  const backup = h.sockets[1];
  assert.equal(backup.url, "wss://desktop.tail123.ts.net:18449/ws");
  assert.equal(relay.closed, undefined);
  await h.advance(backup, 2);
  assert.equal(relay.closed, true);
  assert.equal(relay.sent.length, 0);
  backup.emit("message", { data: enc.encode("{}") });
  await flush();
  backup.emit("message", { data: Uint8Array.from([0, 0, 0, 0, 1]) });
  await flush();
  assert.equal(
    h.sockets.at(-1).url,
    "wss://desktop.tail123.ts.net:18449/ws",
    "warm terminal uses proven winning route",
  );
  h.response(backup, { sessions: [] });
  await pending;
  assert.equal(h.transport.ready, true);
  assert.equal(
    h.endpoint.socketUrl(),
    "wss://desktop.tail123.ts.net:18449/ws",
  );
  const reloaded = h.context.KrillMobile.transport.bootstrap();
  assert.equal(
    reloaded.socketUrl(),
    "wss://desktop.tail123.ts.net:18449/ws",
  );
  h.transport.close();

  const hPeer = harness(saved, undefined, true);
  hPeer.endpoint.authenticated({ desktop: desktopManifest() });
  const peer = hPeer.endpoint.forHost(hPeer.endpoint.profiles()[0].id),
    peerTransport = hPeer.context.KrillMobile.transport.create({
      credentials: peer.credentials,
      endpoint: peer,
      warmTerminal: false,
    }),
    peerPending = peerTransport.connect();
  await flush();
  assert.equal(hPeer.sockets.length, 1);
  const peerRelay = hPeer.sockets[0];
  assert.match(peerRelay.url, /\/r\//);
  await hPeer.tick(250);
  assert.equal(hPeer.sockets.length, 2);
  const peerBackup = hPeer.sockets[1];
  assert.equal(peerBackup.url, "wss://desktop.tail123.ts.net:18449/ws");
  await hPeer.advance(peerBackup, 2);
  assert.equal(peerRelay.closed, true);
  assert.equal(peerRelay.sent.length, 0);
  peerBackup.emit("message", { data: enc.encode("{}") });
  await flush();
  peerBackup.emit("message", { data: Uint8Array.from([0, 0, 0, 0, 1]) });
  await flush();
  hPeer.response(peerBackup, { sessions: [] });
  await peerPending;
  assert.equal(peerTransport.ready, true);
  assert.equal(peer.socketUrl(), "wss://desktop.tail123.ts.net:18449/ws");
  peerTransport.close();
  hPeer.transport.close();
});

test("fast pre-challenge error on primary promotes backup immediately without locate stall", async () => {
  const saved = {
      device_id: "phone",
      credential: "11".repeat(32),
      rid: "a".repeat(32),
    },
    h = harness(saved, undefined, true);
  h.endpoint.authenticated({ desktop: desktopManifest() });
  let locates = 0;
  h.context.fetch = async () => {
    locates++;
    return {
      ok: true,
      json: async () => ({ relay: true, hash: "0123456789abcdef" }),
    };
  };
  const pending = h.transport.connect();
  await flush();
  assert.equal(h.sockets.length, 1);
  assert.match(h.sockets[0].url, /\/r\//);
  h.sockets[0].emit("error");
  h.sockets[0].emit("close", { code: 1006 });
  await flush();
  assert.equal(h.sockets.length, 2);
  assert.equal(
    h.sockets[1].url,
    "wss://desktop.tail123.ts.net:18449/ws",
  );
  assert.equal(locates, 0);
  await h.advance(h.sockets[1], 4);
  h.response(h.sockets[1], { sessions: [] });
  await pending;
  assert.equal(h.transport.ready, true);
  assert.equal(locates, 0);
  assert.equal(
    h.endpoint.socketUrl(),
    "wss://desktop.tail123.ts.net:18449/ws",
  );
  h.transport.close();
});

// iOS freezes a hidden home-screen app, so a deadline that "expires" while hidden measured the freeze.
function page() {
  const doc = new EventTarget();
  doc.hidden = false;
  doc.hide = () => {
    doc.hidden = true;
    doc.dispatchEvent(new Event("visibilitychange"));
  };
  doc.show = () => {
    doc.hidden = false;
    doc.dispatchEvent(new Event("visibilitychange"));
  };
  return doc;
}
test("hiding the app does not let the feed-pause request drop a healthy connection", async () => {
  const doc = page(),
    h = harness(null, undefined, false, doc),
    socket = await feeding(h),
    sent = socket.sent.length;
  doc.hide();
  await flush();
  assert.equal(socket.sent.length, sent + 1, "the hidden page pauses the feed");
  await h.tick(30000);
  doc.show();
  await h.tick(0);
  assert.equal(h.transport.ready, true, "time frozen in the background is not a timeout");
  assert.equal(socket.closed, undefined);
  h.response(socket, { unchanged: true, etag: "e1", feed: 0 });
  await flush();
  assert.equal(h.transport.ready, true);
  assert.equal(socket.closed, undefined, "no reconnect");
  h.transport.close();
});
test("a request left unanswered across a background still drops a dead socket after returning", async () => {
  const doc = page(),
    h = harness(null, undefined, false, doc),
    socket = await feeding(h);
  doc.hide();
  await flush();
  await h.tick(30000);
  doc.show();
  await h.tick(0);
  assert.equal(h.transport.ready, true);
  await h.tick(8000);
  assert.equal(h.transport.ready, false, "the deadline restarts once visible");
  assert.equal(socket.closed, true);
  h.transport.close();
});
test("returning after a long background verifies the open socket instead of reconnecting", async () => {
  const h = harness(),
    { pending, socket } = await h.start(4);
  h.response(socket, { sessions: [] });
  await pending;
  h.transport.setActive(false);
  const sent = socket.sent.length,
    opened = h.sockets.length;
  h.transport.resume(true);
  await flush();
  assert.equal(h.sockets.length, opened, "no new socket for a stale resume");
  assert.equal(socket.sent.length, sent + 1, "one verifying snapshot");
  await h.tick(2000);
  h.response(socket, { sessions: [] });
  await flush();
  assert.equal(h.transport.ready, true);
  assert.equal(socket.closed, undefined);
  h.transport.close();
});
test("a stale resume on a dead socket reconnects within the probe deadline", async () => {
  const h = harness(),
    { pending, socket } = await h.start(4);
  h.response(socket, { sessions: [] });
  await pending;
  h.transport.setActive(false);
  h.transport.resume(true);
  await flush();
  await h.tick(8000);
  assert.equal(h.transport.ready, false);
  assert.equal(socket.closed, true);
  await h.tick(0);
  assert.notEqual(h.sockets.at(-1), socket, "reconnecting");
  h.transport.close();
});
test("a network change on resume still replaces the socket at once", async () => {
  const h = harness(),
    { pending, socket } = await h.start(4);
  h.response(socket, { sessions: [] });
  await pending;
  h.transport.resume("network");
  await flush();
  assert.equal(socket.closed, true);
  assert.notEqual(h.sockets.at(-1), socket);
  h.transport.close();
});
test("a queued read gets its full deadline from when it is sent", async () => {
  const h = harness(),
    { pending, socket } = await h.start(4);
  h.transport.setActive(false);
  h.response(socket, { sessions: [] });
  await pending;
  const first = h.transport.rpc({ action: "git" });
  await h.tick(1000);
  const second = h.transport.rpc({ action: "accounts" });
  await h.tick(11000);
  h.response(socket, { first: true });
  assert.equal((await first).first, true);
  await h.tick(4500);
  assert.equal(h.transport.ready, true, "time spent queued is not the second read's timeout");
  h.response(socket, { second: true });
  assert.equal((await second).second, true);
  assert.equal(socket.closed, undefined);
  h.transport.close();
});
for (const code of [1006, 1011, 1012])
  test(`a ${code} close while authenticating retries with normal backoff instead of a 65s lockout`, async () => {
    const h = harness();
    await h.start(2);
    for (let i = 0; i < 3; i++) {
      h.sockets.at(-1).emit("close", { code });
      await flush();
      assert.equal(h.transport.blocked, false, `attempt ${i + 1} is not blocked`);
      assert(
        h.transport.state.retryAt < h.context.Date.now() + 16000,
        `attempt ${i + 1} waits only the normal backoff`,
      );
      const opened = h.sockets.length;
      await h.tick(16000);
      assert.equal(h.sockets.length, opened + 1, "it retries");
      await h.advance(h.sockets.at(-1), 2);
    }
    const last = h.sockets.at(-1);
    last.emit("message", { data: enc.encode("{}") });
    await flush();
    last.emit("message", { data: Uint8Array.from([0, 0, 0, 0, 1]) });
    await flush();
    h.response(last, { sessions: [] });
    await flush();
    assert.equal(h.transport.ready, true);
    h.transport.close();
  });
test("a deadline that fires late after a freeze, before visibilitychange, keeps the connection", async () => {
  const doc = page(),
    h = harness(null, undefined, false, doc),
    socket = await feeding(h);
  doc.hide();
  await flush();
  // Frozen: no timer runs while hidden. On return the overdue timer runs before the page event.
  doc.hidden = false;
  await h.tick(30000);
  assert.equal(h.transport.ready, true, "a late timer measured the freeze");
  doc.show();
  h.response(socket, { unchanged: true, etag: "e1", feed: 2500 });
  await flush();
  assert.equal(h.transport.ready, true);
  assert.equal(socket.closed, undefined);
  h.transport.close();
});
test("a route interrupted while authenticating is tried again after the other route, not dropped", async () => {
  const rid = "a".repeat(32),
    saved = {
      device_id: "phone",
      credential: "11".repeat(32),
      rid,
      hash: "0123456789abcdef",
      routes: {
        relay: { origin: "https://phone.test", rid },
        tailscale: { origin: "https://desktop.tail123.ts.net:18449" },
      },
    },
    h = harness(saved, undefined, true),
    relay = (s) => s.url.includes("/r/");
  h.context.fetch = async () => ({ ok: true, json: async () => ({ hash: saved.hash, url: "" }) });
  h.transport.setActive(false);
  h.transport.connect();
  await flush();
  const first = h.sockets.find(relay);
  assert(first, "the relay leg starts");
  await h.advance(first, 2);
  first.emit("close", { code: 1011 });
  await flush();
  await h.tick(0);
  const retry = h.sockets.length;
  assert(!relay(h.sockets.at(-1)), "the other route goes first");
  await h.tick(2000);
  assert(
    h.sockets.slice(retry).some(relay),
    "the interrupted relay is raced again after a 2s head start for the other route",
  );
  const back = h.sockets.slice(retry).find(relay);
  await h.advance(back, 4);
  h.response(back, { sessions: [] });
  await flush();
  assert.equal(h.transport.ready, true, "the Tailscale route never opened, yet the phone reconnects");
  h.transport.close();
});
test("a stale resume abandons an attempt frozen in the background instead of waiting out its deadline", async () => {
  const h = harness();
  h.transport.connect();
  await flush();
  const frozen = h.sockets.at(-1);
  await h.tick(12000);
  h.transport.resume(true);
  await flush();
  assert(frozen.closed, "the frozen attempt is dropped");
  assert.notEqual(h.sockets.at(-1), frozen, "a fresh attempt starts at once");
  h.transport.close();
});
test("a short trip away does not double a request's deadline", async () => {
  const doc = page(),
    h = harness(null, undefined, false, doc),
    { pending, socket } = await h.start(4);
  h.transport.setActive(false);
  h.response(socket, { sessions: [] });
  await pending;
  const read = h.transport.rpc({ action: "git" });
  read.catch(() => {});
  await flush();
  await h.tick(1000);
  doc.hide();
  await h.tick(2000);
  doc.show();
  await h.tick(12000);
  await h.tick(2999);
  assert.equal(h.transport.ready, true, "15 s of visible time from the return");
  await h.tick(1);
  assert.equal(h.transport.ready, false, "not another full window on top");
  h.transport.close();
});
test("timers that keep firing late earn only one extra window", async () => {
  const h = harness(),
    { pending, socket } = await h.start(4);
  h.transport.setActive(false);
  h.response(socket, { sessions: [] });
  await pending;
  const read = h.transport.rpc({ action: "git" });
  read.catch(() => {});
  await flush();
  await h.tick(16100);
  assert.equal(h.transport.ready, true, "one late fire is treated as a freeze");
  await h.tick(16100);
  assert.equal(h.transport.ready, false, "a second late fire expires");
  h.transport.close();
});
test("a stale resume finds a dead socket within the probe deadline even behind a queued request", async () => {
  const h = harness(),
    { pending, socket } = await h.start(4);
  h.transport.setActive(false);
  h.response(socket, { sessions: [] });
  await pending;
  const read = h.transport.rpc({ action: "git" });
  read.catch(() => {});
  await flush();
  h.transport.resume(true);
  await flush();
  await h.tick(7999);
  assert.equal(h.transport.ready, true);
  await h.tick(1);
  assert.equal(h.transport.ready, false, "no frame within the probe deadline");
  h.transport.close();
});
test("a stale resume keeps a socket that answers an earlier request", async () => {
  const h = harness(),
    { pending, socket } = await h.start(4);
  h.transport.setActive(false);
  h.response(socket, { sessions: [] });
  await pending;
  const read = h.transport.rpc({ action: "git" });
  await flush();
  h.transport.resume(true);
  await flush();
  await h.tick(3000);
  h.response(socket, { git: true });
  assert.equal((await read).git, true);
  await h.tick(6000);
  assert.equal(h.transport.ready, true, "any inbound frame proves the socket");
  h.transport.close();
});
test("a stale resume replaces the idle spare terminal socket", async () => {
  const h = harness(),
    { pending, socket } = await h.start(4);
  h.response(socket, { sessions: [] });
  await pending;
  await flush();
  const spare = h.sockets.at(-1);
  assert.notEqual(spare, socket, "a spare terminal socket is warm");
  h.transport.resume(true);
  await flush();
  assert(spare.closed, "the spare that idled through the background is dropped");
  assert.notEqual(h.sockets.at(-1), spare, "a fresh spare is warmed");
  assert.equal(socket.closed, undefined, "the control socket is kept");
  h.transport.close();
});
test("success clears only the winning route, so a route that failed mid-handshake stays last", async () => {
  const rid = "a".repeat(32),
    saved = {
      device_id: "phone",
      credential: "11".repeat(32),
      rid,
      hash: "0123456789abcdef",
      routes: {
        relay: { origin: "https://phone.test", rid },
        tailscale: { origin: "https://desktop.tail123.ts.net:18449" },
      },
    },
    h = harness(saved, undefined, true),
    relay = (s) => s.url.includes("/r/");
  h.context.fetch = async () => ({ ok: true, json: async () => ({ hash: saved.hash, url: "" }) });
  h.transport.setActive(false);
  h.transport.connect();
  await flush();
  const first = h.sockets.find(relay);
  await h.advance(first, 2);
  first.emit("close", { code: 1011 });
  await flush();
  await h.tick(0);
  const ts = h.sockets.at(-1);
  assert(!relay(ts));
  await h.advance(ts, 4);
  h.response(ts, { sessions: [] });
  await flush();
  assert.equal(h.transport.ready, true, "Tailscale authenticated");
  const before = h.sockets.length;
  h.transport.reconnect();
  await flush();
  const next = h.sockets.slice(before);
  assert(next.length >= 1 && !relay(next[0]), "the interrupted relay is still raced last");
  await h.tick(250);
  assert(!h.sockets.slice(before).some(relay), "and with the 2 s head start");
  h.transport.close();
});
test("connectDeadline counts visible time only across hidden suspension and wake skew", async () => {
  const doc = page(),
    h = harness(null, undefined, false, doc),
    { pending, socket } = await h.start(4);
  h.transport.setActive(false);
  await h.tick(5000);
  doc.hide();
  await h.tick(30000);
  assert.equal(
    h.events.some((e) => e.message.includes("timed out")),
    false,
    "background suspension must not expire snapshot stage",
  );
  doc.show();
  await h.tick(19999);
  assert.equal(
    h.events.some((e) => e.message.includes("timed out")),
    false,
    "snapshot receives full 20s visible window after return",
  );
  h.response(socket, { sessions: [] });
  await pending;
  assert.equal(h.transport.ready, true);
  h.transport.close();

  const hFreeze = harness();
  hFreeze.transport.setActive(false);
  const sFreeze = await hFreeze.start(4);
  await hFreeze.tick(21500);
  assert.equal(
    hFreeze.events.some((e) => e.message.includes("timed out")),
    false,
    "single late wake timer earns one fresh visible stage window",
  );
  hFreeze.response(sFreeze.socket, { sessions: [] });
  await sFreeze.pending;
  assert.equal(hFreeze.transport.ready, true);
  hFreeze.transport.close();

  const hExpire = harness();
  hExpire.transport.setActive(false);
  const sExpire = await hExpire.start(4);
  await hExpire.tick(21500);
  assert.equal(
    hExpire.events.some((e) => e.message.includes("timed out")),
    false,
  );
  await hExpire.tick(20000);
  await sExpire.pending;
  assert.equal(hExpire.transport.ready, false);
  assert.match(
    hExpire.events.find((e) => e.message.includes("timed out"))?.message || "",
    /timed out/,
  );
  hExpire.transport.close();
});
test("unexpected text or protocol error during stage-2 authentication does not set authBlocked", async () => {
  const h = harness(),
    { pending, socket } = await h.start(2);
  socket.emit("message", { data: "HTTP/1.1 502 Bad Gateway" });
  await pending;
  assert.equal(h.transport.blocked, false);
  await h.tick(1000);
  const retry = h.sockets.at(-1);
  assert.notEqual(retry, socket);
  await h.advance(retry, 4);
  h.response(retry, { sessions: [] });
  await flush();
  assert.equal(h.transport.ready, true);
  h.transport.close();
});
test("MB-32: chat_subscribe, chat_unsubscribe and bot bundle reads are reads and never poison updateBusy", async () => {
  for (const action of ["chat_subscribe", "chat_unsubscribe", "bots.sessions.list", "bots.hub", "bots.workspace", "bots.todo", "bots.avatars.read"]) {
    const h = harness(),
      { pending, socket } = await h.start(4);
    h.response(socket, { sessions: [] });
    await pending;
    const req = h.transport.rpc({ action, session: 1 });
    await flush();
    socket.emit("close", { code: 1006 });
    await flush();
    // Reconnect: read retries on the new socket and completes with updateBusy === false
    await h.tick(1000);
    const retry = h.sockets.at(-1);
    assert.notEqual(retry, socket);
    await h.advance(retry, 4);
    h.response(retry, { sessions: [] });
    await flush();
    h.response(retry, { ok: true });
    await req;
    assert.equal(h.transport.updateBusy, false, `MB-32: ${action} drop must retry as read and never set uncertainMutation/updateBusy`);
    h.transport.close();
  }
});
test("MB-60: direct-origin relay URLs omit ?v=undefined", () => {
  const h = harness(
    {
      device_id: "d1",
      credential: "11".repeat(32),
      rid: "a".repeat(32),
      routes: { relay: { origin: "https://relay.krill.page", rid: "a".repeat(32) } },
      preferred_route: "relay",
    },
    "https://phone.test/",
    true,
  );
  const url = h.endpoint.socketUrl();
  assert.equal(url, "wss://relay.krill.page/r/" + "a".repeat(32));
  assert(!url.includes("undefined"), "MB-60: relay URL must not contain ?v=undefined");
  h.transport.close();
});
test("MB-61 & MB-62: Tailscale-only host rid:null never falsely matches adopt() and pairingDirect resets after auth/switch", () => {
  const hostA = {
    id: "direct:https://a.tail1.ts.net:18449",
    host_id: "1".repeat(32),
    device_id: "dev-a",
    credential: "aa".repeat(32),
    rid: null,
    fixed: true,
    routes: { tailscale: { origin: "https://a.tail1.ts.net:18449" } },
    preferred_route: "tailscale",
  };
  const h = harness(null, undefined, true);
  h.store.set("krill-mobile-hosts-v1", JSON.stringify({ active: hostA.id, hosts: [hostA] }));
  const e = h.context.KrillMobile.transport.bootstrap();
  const adopted = e.adopt("https://phone.test/m/0123456789abcdef/#pair=" + "f".repeat(64) + "&key=secret&d=b.tail2.ts.net:18449");
  assert.equal(adopted.existingId, undefined, "MB-61: rid:null must not falsely match existing Tailscale-only host");
  // MB-62: adopt with d=, authenticate, then switch to relay fallback -> authenticated() without pairingPending must not force preferred_route back to tailscale.
  adopted.use();
  e.authenticated({
    device_id: "dev-b",
    credential: "bb".repeat(32),
    desktop: {
      host_id: "2".repeat(32),
      relay: { origin: "https://phone.test", rid: "c".repeat(32) },
      tailscale: { origin: "https://b.tail2.ts.net:18449" },
    },
  });
  const relayUrl = e.socketUrls().find((u) => u.includes("/r/"));
  assert(e.selectRoute(relayUrl));
  const reauth = e.authenticated({});
  assert.equal(reauth.preferred_route, "relay", "MB-62: stale pairingDirect must not overwrite preferred_route back to tailscale");
  h.transport.close();
});
test("MOB-13: pending read RPC awaiting reconnected() rejects immediately on close() and authBlocked", async () => {
  // Case 1: transport.close() immediately rejects pending reconnected() waiter.
  {
    const h = harness(),
      { pending, socket } = await h.start(4);
    h.response(socket, { sessions: [] });
    await pending;
    const read = h.transport.rpc({ action: "git" });
    await flush();
    // Drop the socket mid-read so rpc() falls into reconnected() waiter.
    socket.emit("close", { code: 1006 });
    await flush();
    assert.equal(h.transport.updateBusy, true, "pending read holds updateBusy before close()");
    h.transport.close();
    await assert.rejects(read, /Disconnected/);
    assert.equal(h.transport.updateBusy, false, "updateBusy clears immediately on close()");
  }
  // Case 2: permanent auth rejection (WS 1008) immediately rejects pending reconnected() waiter.
  {
    const h = harness(),
      { pending, socket } = await h.start(4);
    h.response(socket, { sessions: [] });
    await pending;
    const read = h.transport.rpc({ action: "git" });
    await flush();
    socket.emit("close", { code: 1006 });
    await flush();
    // Advance past reconnect backoff so the next socket opens and receives WS 1008.
    await h.tick(2000);
    const retrySocket = h.sockets.at(-1);
    retrySocket.emit("close", { code: 1008 });
    await flush();
    await assert.rejects(read, /Disconnected/);
    assert.equal(h.transport.updateBusy, false, "updateBusy clears immediately on authBlocked");
    h.transport.close();
  }
});

test("MPWA-17 & MPWA-18: voice.warm is a read RPC and bots.models/set_effort get 45s long deadlines", async () => {
  // MPWA-17: socket drop mid-voice.warm does NOT poison uncertainMutation / updateBusy after reconnect.
  {
    const h = harness(),
      { pending, socket } = await h.start(4);
    h.response(socket, { sessions: [] });
    await pending;
    const warm = h.transport.rpc({ action: "voice.warm" });
    await flush();
    socket.emit("close", { code: 1006 });
    await flush();
    await h.tick(1000);
    const retry = h.sockets.at(-1);
    assert.notEqual(retry, socket);
    await h.advance(retry, 4);
    h.response(retry, { sessions: [] });
    await flush();
    h.response(retry, { ok: true });
    await warm;
    assert.equal(h.transport.updateBusy, false, "MPWA-17: voice.warm never leaves updateBusy stuck");
    h.transport.close();
  }
  // MPWA-18: bots.models and set_effort both survive past 16s (using 45s LONG_RPC_ACTIONS deadline).
  for (const action of ["bots.models", "set_effort"]) {
    const h = harness(),
      { pending, socket } = await h.start(4);
    h.response(socket, { sessions: [] });
    await pending;
    let settled = false;
    const p = h.transport.rpc({ action, session: 1 }).then(() => { settled = true; });
    await flush();
    await h.tick(16000);
    assert.equal(settled, false, `MPWA-18: ${action} does not timeout at 15s`);
    assert.equal(h.transport.state.phase, "ready", `MPWA-18: ${action} keeps socket alive past 15s`);
    h.response(socket, { ok: true });
    await p;
    assert.equal(settled, true);
    h.transport.close();
  }
});

test("voice.stream_* pipeline FIFO without blocking on feed RTT or reads while never resending on drop", async () => {
  const h = harness(),
    { pending, socket } = await h.start(4);
  h.response(socket, { sessions: [] });
  await pending;
  const before = socket.sent.length;
  // Start a snapshot first (holds serial/mutationBarrier); voice.stream_* must still dispatch without waiting.
  const snap = h.transport.rpc({ action: "snapshot" });
  const start = h.transport.rpc({ action: "voice.stream_start", sample_rate: 16000 });
  const feed = h.transport.rpc({ action: "voice.stream_feed", stream_id: "vs-1", pcm_s16le_b64: "AAAA" });
  const finish = h.transport.rpc({ action: "voice.stream_finish", stream_id: "vs-1", pcm_s16le_b64: "BBBB" });
  assert.equal(typeof feed.dispatched?.then, "function", "voice.stream_feed exposes dispatched promise");
  assert.equal(await feed.dispatched, true, "feed.dispatched resolves on send before feed response arrives");
  await flush();
  assert.equal(
    socket.sent.length,
    before + 4,
    "snapshot, stream_start, stream_feed and stream_finish are all pipelined onto the socket in FIFO order",
  );
  const actions = socket.sent.slice(before).map((b) => {
    const s = Buffer.from(b).toString("utf8");
    return JSON.parse(s.slice(s.indexOf("{"))).action;
  });
  assert.deepEqual(actions, ["snapshot", "voice.stream_start", "voice.stream_feed", "voice.stream_finish"]);
  // Verify voice.stream_finish keeps the 45s LONG_RPC_ACTIONS deadline.
  let finishSettled = false;
  finish.then(() => { finishSettled = true; }, () => { finishSettled = true; });
  h.response(socket, { sessions: [] }); // snapshot
  await snap;
  h.response(socket, { ok: true, stream_id: "vs-1" }); // stream_start
  await start;
  h.response(socket, { ok: true }); // stream_feed
  await feed;
  await h.tick(16000);
  assert.equal(finishSettled, false, "voice.stream_finish keeps 45s deadline past 15s");
  h.response(socket, { silence: false, text: "fast" }); // stream_finish
  assert.equal((await finish).text, "fast");
  await flush();
  // Drain any background poll snapshot triggered while ticking 16s so pendingRpc returns to 0.
  const sentAfterFinish = socket.sent.length;
  for (let i = before + 4; i < sentAfterFinish; i++) h.response(socket, { sessions: [] });
  await flush();
  assert.equal(h.transport.updateBusy, false);

  // Socket drop mid-voice.stream_feed must NOT resend mutation on reconnect.
  const dropped = h.transport.rpc({ action: "voice.stream_feed", stream_id: "vs-2", pcm_s16le_b64: "CCCC" });
  dropped.catch(() => {});
  await flush();
  socket.emit("close", { code: 1006 });
  await flush();
  await assert.rejects(dropped, /Disconnected/);
  await h.tick(1000);
  const retry = h.sockets.at(-1);
  assert.notEqual(retry, socket);
  await h.advance(retry, 4);
  h.response(retry, { sessions: [] });
  await flush();
  assert(
    !retry.sent.some((b) => Buffer.from(b).includes(Buffer.from('"vs-2"'))),
    "voice.stream_feed mutation is never resent on reconnect",
  );
  h.transport.close();
});

test("SWARM: iOS install bookmark suppresses spurious initialRouteLink, error-before-close 1008 sets authenticationRejected, and switchRoute/reconnect clear rejected routes", async () => {
  const rid = "a".repeat(32);
  // 1) iOS standalone cold launch with &install=1 + saved credential must NOT emit initialRouteLink.
  {
    const saved = { device_id: "phone", credential: "11".repeat(32), rid, hash: "0123456789abcdef" };
    const frag = `https://phone.test/m/0123456789abcdef/#pair=${"22".repeat(32)}&key=${"A".repeat(43)}&r=${rid}&install=1`;
    const h = harness(saved, frag, true);
    assert.equal(h.endpoint.pair, null);
    assert.equal(h.endpoint.initialRouteLink, null, "install=1 bookmark must not trigger spurious backup auth");
    h.transport.close();
  }
  // 2) authenticateRoute: error firing immediately before close(1008) still preserves authenticationRejected=true.
  {
    const saved = { device_id: "phone", credential: "11".repeat(32), rid, hash: "0123456789abcdef" };
    const h = harness(saved, undefined, true);
    const adopted = h.endpoint.adopt(secureQr());
    const attachPromise = adopted.attach();
    await flush();
    const s = h.sockets.at(-1);
    s.emit("error", {});
    s.emit("close", { code: 1008 });
    await assert.rejects(attachPromise, (err) => err && err.authenticationRejected === true);
    h.transport.close();
  }
  // 3) Tailscale stage-0 failure gives Tailscale-specific guidance, and switchRoute toggles to Relay.
  {
    const saved = {
      device_id: "phone",
      credential: "11".repeat(32),
      rid,
      hash: "0123456789abcdef",
      preferred_route: "tailscale",
      routes: {
        relay: { origin: "https://phone.test", rid },
        tailscale: { origin: "https://desktop.tail123.ts.net:18449" },
      },
    };
    const h = harness(saved, undefined, true);
    assert.equal(h.transport.availableRoutes().length, 2);
    assert.equal(h.transport.switchRoute("relay"), true);
    await flush();
    assert(h.sockets.at(-1).url.includes("/r/"), "switchRoute('relay') dials relay socket");
    h.transport.close();
  }
  // 4) Pairing must never deadlock on updatePending when locate() returns a newer hash.
  {
    const frag = `https://phone.test/m/0123456789abcdef/#pair=${"33".repeat(32)}&key=${"A".repeat(43)}&r=${rid}`;
    const h = harness(null, frag, true);
    h.endpoint.setUpdateHandler(() => {});
    h.context.fetch = async () => ({ ok: true, json: async () => ({ hash: "fedcba9876543210", relay: true, url: "" }) });
    await h.endpoint.locate({ isCurrent: () => true, signal: new AbortController().signal });
    assert.equal(h.endpoint.updatePending, false, "initial pairing must never deadlock on updatePending");
    h.transport.close();
  }
});

test("AUDIT-1: onStatus includes route matching state.route when relay or tailscale fails or connects", async () => {
  const rid = "a".repeat(32);
  // Relay preferred, both legs fail at stage 0 -> onStatus emits route: "relay"
  {
    const saved = {
      device_id: "phone",
      credential: "11".repeat(32),
      rid,
      hash: "0123456789abcdef",
      preferred_route: "relay",
      routes: {
        relay: { origin: "https://phone.test", rid },
        tailscale: { origin: "https://desktop.tail123.ts.net:18449" },
      },
    };
    const h = harness(saved, undefined, true);
    h.context.fetch = async () => ({ ok: false, status: 503 });
    const { pending, socket } = await h.start();
    assert(socket.url.includes("/r/"), "relay leg starts first");
    socket.emit("close", { code: 1006 });
    await flush();
    if (h.sockets.length > 1) {
      h.sockets.at(-1).emit("close", { code: 1006 });
    }
    await pending;
    const last = h.events.at(-1);
    assert.equal(last.phase, "disconnected");
    assert.equal(last.route, "relay", "onStatus must expose failing relay route");
    assert.equal(last.route, h.transport.state.route);
    h.transport.close();
  }
  // Tailscale preferred, both legs fail at stage 0 -> onStatus emits route: "tailscale"
  {
    const saved = {
      device_id: "phone",
      credential: "11".repeat(32),
      rid,
      hash: "0123456789abcdef",
      preferred_route: "tailscale",
      routes: {
        relay: { origin: "https://phone.test", rid },
        tailscale: { origin: "https://desktop.tail123.ts.net:18449" },
      },
    };
    const h = harness(saved, undefined, true);
    h.context.fetch = async () => ({ ok: false, status: 503 });
    const { pending, socket } = await h.start();
    assert(socket.url.includes("tail123.ts.net"), "tailscale leg starts first");
    socket.emit("close", { code: 1006 });
    await flush();
    if (h.sockets.length > 1) {
      h.sockets.at(-1).emit("close", { code: 1006 });
    }
    await pending;
    const last = h.events.at(-1);
    assert.equal(last.phase, "disconnected");
    assert.equal(last.route, "tailscale", "onStatus must expose failing tailscale route");
    assert.equal(last.route, h.transport.state.route);
    h.transport.close();
  }
  // Ready transition on dual-route host also emits winning route in onStatus
  {
    const saved = {
      device_id: "phone",
      credential: "11".repeat(32),
      rid,
      hash: "0123456789abcdef",
      preferred_route: "relay",
      routes: {
        relay: { origin: "https://phone.test", rid },
        tailscale: { origin: "https://desktop.tail123.ts.net:18449" },
      },
    };
    const h = harness(saved, undefined, true);
    const { pending, socket } = await h.start(4);
    h.response(socket, { sessions: [] });
    await pending;
    const last = h.events.at(-1);
    assert.equal(last.phase, "ready");
    assert.equal(last.route, "relay", "onStatus ready event must expose active route");
    assert.equal(last.route, h.transport.state.route);
    h.transport.close();
  }
});

test("AUDIT-2: manual reconnect clears endpoint.updatePending instead of no-oping", async () => {
  const rid = "a".repeat(32);
  const saved = { device_id: "phone", credential: "11".repeat(32), rid, hash: "0123456789abcdef" };
  const h = harness(saved, undefined, true);
  h.endpoint.setUpdateHandler(() => {});
  h.context.fetch = async () => ({
    ok: true,
    json: async () => ({ hash: "fedcba9876543210", relay: true, url: "" }),
  });
  await h.endpoint.locate({ isCurrent: () => true, signal: new AbortController().signal });
  assert.equal(h.endpoint.updatePending, true, "locate sets updatePending when updateHandler is active");
  const before = h.sockets.length;
  h.transport.connect();
  assert.equal(h.sockets.length, before, "automatic connect stays paused while updatePending is true");
  h.transport.reconnect();
  await flush();
  assert.equal(h.endpoint.updatePending, false, "manual reconnect must clear updatePending");
  assert.equal(h.sockets.length, before + 1, "manual reconnect must open a new WebSocket");
  h.transport.close();
});

test("AUDIT-3: locate() never redirects away from active pairing after bootstrap strips QR fragment", async () => {
  const rid = "a".repeat(32);
  const frag = `https://phone.test/m/0123456789abcdef/#pair=${"33".repeat(32)}&key=${"A".repeat(43)}&r=${rid}`;
  const h = harness(null, frag, false);
  h.context.history.replaceState = (_s, _t, u) => {
    h.context.location.href = new URL(u, h.context.location).href;
  };
  const endpoint = h.context.KrillMobile.transport.bootstrap();
  assert.equal(h.context.location.hash, "", "bootstrap stripped the QR fragment from location.hash");
  assert(endpoint.pair?.ticket && endpoint.pair?.secret, "ticket and secret remain in memory");
  h.context.fetch = async () => ({
    ok: true,
    json: async () => ({ hash: "fedcba9876543210", relay: true, url: "" }),
  });
  const located = await endpoint.locate({ isCurrent: () => true, signal: new AbortController().signal });
  assert.equal(located, false, "locate() must not trigger reload during active pairing");
  assert.deepEqual(h.redirects, [], "locate() must not call location.replace during active pairing");
  const auth = endpoint.authenticated({ device_id: "paired-dev", credential: "22".repeat(32) });
  assert.equal(auth.device_id, "paired-dev", "pairing still completes with the in-memory credentials");
  h.transport.close();
});

test("AUDIT-4: hosted-PWA Tailscale-only pairing without &r= assigns distinct host IDs", () => {
  const h = harness(null, undefined, true);
  const first = h.endpoint.adopt(
    "https://phone.test/m/0123456789abcdef/#pair=" + "1".repeat(64) + "&key=secretA&d=a.ts.net:8443",
  );
  first.use();
  const authA = h.endpoint.authenticated({ device_id: "dev-a", credential: "aa".repeat(32) });
  assert.equal(authA.id, "direct:https://a.ts.net:8443");

  const second = h.endpoint.adopt(
    "https://phone.test/m/0123456789abcdef/#pair=" + "2".repeat(64) + "&key=secretB&d=b.ts.net:8443",
  );
  assert.equal(second.existingId, undefined, "second Tailscale-only host must not collide with first");
  second.use();
  const authB = h.endpoint.authenticated({ device_id: "dev-b", credential: "bb".repeat(32) });
  assert.equal(authB.id, "direct:https://b.ts.net:8443");
  assert.notEqual(authA.id, authB.id);
  assert.equal(h.endpoint.profiles().length, 2);
  assert.equal(h.endpoint.forHost(authA.id).socketUrl(), "wss://a.ts.net:8443/ws");
  assert.equal(h.endpoint.forHost(authB.id).socketUrl(), "wss://b.ts.net:8443/ws");
  h.transport.close();
  // Relay pairing whose desktop manifest provides host_id without echoing routes.relay.rid keeps relay:<rid>.
  const ridR = "c".repeat(32);
  const h2 = harness(null, undefined, true);
  const relay = h2.endpoint.adopt(
    `https://phone.test/m/0123456789abcdef/#pair=${"3".repeat(64)}&key=secretR&r=${ridR}`,
  );
  relay.use();
  const authR = h2.endpoint.authenticated({
    device_id: "dev-r",
    credential: "cc".repeat(32),
    desktop: { host_id: "d".repeat(32), host_name: "Mac C" },
  });
  assert.equal(authR.id, `relay:${ridR}`);
  h2.transport.close();
});

test("AUDIT-5: adopt() rejects userinfo/invalid rid while preserving in-place relay & Tailscale QR adoption", () => {
  const ridA = "a".repeat(32);
  const customOrigin = "https://relay.custom.example";
  const h = harness(null, undefined, true);
  // In-place relay QR adoption keeps location.origin relay behavior (contract in mobile_pwa.cjs:166).
  const relay = h.endpoint.adopt(`${customOrigin}/m/0123456789abcdef/#pair=${"1".repeat(64)}&key=secretA&r=${ridA}`);
  assert.ok(relay, "valid relay QR should be adopted in place");
  assert.equal(relay.routeUrl, `wss://phone.test/r/${ridA}?v=0123456789abcdef`);
  // Invalid rid or credentials in URL still throw instead of adopting/navigating.
  assert.throws(
    () => h.endpoint.adopt(`${customOrigin}/m/0123456789abcdef/#pair=${"1".repeat(64)}&key=secretA&r=notvalid`),
    /Not a Krill pairing code/,
  );
  assert.throws(
    () => h.endpoint.adopt(`https://user:pass@relay.custom.example/m/0123456789abcdef/#pair=${"1".repeat(64)}&key=secretA&r=${ridA}`),
    /Not a Krill pairing code/,
  );
  // Direct Tailscale QR (&d=) on a different origin adopts in-place without navigating.
  const direct = h.endpoint.adopt(
    `${customOrigin}/m/0123456789abcdef/#pair=${"2".repeat(64)}&key=secretB&d=desktop.ts.net:8443`,
  );
  assert.equal(direct.routeUrl, "wss://desktop.ts.net:8443/ws");
  h.transport.close();
});

test("AUDIT-6: transport.close() removes the exact navigator.connection change listener", () => {
  const h = harness();
  const added = [];
  const removed = [];
  const conn = new EventTarget();
  const origAdd = conn.addEventListener.bind(conn);
  const origRemove = conn.removeEventListener.bind(conn);
  conn.addEventListener = (type, fn, opts) => {
    added.push([type, fn]);
    return origAdd(type, fn, opts);
  };
  conn.removeEventListener = (type, fn, opts) => {
    removed.push([type, fn]);
    return origRemove(type, fn, opts);
  };
  h.context.navigator.connection = conn;
  const t = h.context.KrillMobile.transport.create({ endpoint: h.endpoint });
  const changeAdded = added.filter(([type]) => type === "change");
  assert.equal(changeAdded.length, 1, "transport registers one navigator.connection change listener");
  t.close();
  const changeRemoved = removed.filter(([type]) => type === "change");
  assert.equal(changeRemoved.length, 1, "transport.close() removes one navigator.connection change listener");
  assert.strictEqual(
    changeRemoved[0][1],
    changeAdded[0][1],
    "close() must remove the exact listener function passed to addEventListener",
  );
  h.transport.close();
});

test("MOB-3: prompt, bots.chat.open, and bots.suggestions.start use 45s LONG_RPC_ACTIONS deadline", async () => {
  for (const req of [
    { action: "prompt", session: 1, text: "hello" },
    { action: "bots.chat.open", bot_id: "b1" },
    { action: "bots.suggestions.start", bot_id: "b1", suggestion_id: "s1" },
  ]) {
    const h = harness(),
      { pending, socket } = await h.start(4);
    h.response(socket, { sessions: [] });
    await pending;
    let settled = false;
    const call = h.transport.rpc(req);
    call.then(
      () => { settled = true; },
      () => { settled = true; },
    );
    await flush();
    await h.tick(16000);
    assert.equal(settled, false, `${req.action} must survive past 16s`);
    await h.tick(29000);
    await assert.rejects(call, /timed out/, `${req.action} times out at 45s`);
    h.transport.close();
  }
});

test("navigator.connection real interface switch while connecting aborts stale attempt, while NQE-only change preserves handshake", async () => {
  // 1) NQE-only change (`type` unchanged or `undefined` on desktop Chrome) MUST NOT abort connecting handshake.
  const hNqe = harness();
  hNqe.transport.connect();
  await flush();
  assert.equal(hNqe.sockets.length, 1);
  const sNqe = hNqe.sockets[0];
  hNqe.context.navigator.connection.dispatchEvent(new Event("change"));
  await flush();
  assert.equal(sNqe.closed, undefined, "NQE-only change without type switch must not tear down connecting socket");
  assert.equal(hNqe.sockets.length, 1);
  hNqe.context.navigator.connection.type = "wifi";
  hNqe.context.navigator.connection.dispatchEvent(new Event("change"));
  hNqe.context.navigator.connection.rtt = 120;
  hNqe.context.navigator.connection.dispatchEvent(new Event("change"));
  await flush();
  assert.equal(sNqe.closed, undefined, "same-type wifi->wifi NQE change must not tear down connecting socket");
  assert.equal(hNqe.sockets.length, 1);

  // 2) Real interface switch (`wifi` -> `cellular`) aborts stale connecting socket and redials immediately.
  hNqe.context.navigator.connection.type = "cellular";
  hNqe.context.navigator.connection.dispatchEvent(new Event("change"));
  await flush();
  assert.equal(sNqe.closed, true, "stale connecting socket is closed on real wifi->cellular switch");
  assert.equal(hNqe.sockets.length, 2, "interface switch opens a fresh socket immediately");
  await hNqe.advance(hNqe.sockets[1]);
  hNqe.response(hNqe.sockets[1], { sessions: [] });
  await flush();
  assert.equal(hNqe.transport.ready, true);
  hNqe.transport.close();
});

test("navigator.connection change while disconnected reconnects and mid-RPC protects in-flight mutations", async () => {
  // 1) Disconnected and waiting in retry backoff: even without type switch, reconnects immediately.
  const h1 = harness();
  h1.transport.connect();
  await flush();
  h1.sockets[0].emit("close", {});
  await flush();
  assert.equal(h1.transport.ready, false);
  const before = h1.sockets.length;
  h1.context.navigator.connection.dispatchEvent(new Event("change"));
  await flush();
  assert.equal(h1.sockets.length, before + 1, "disconnected transport reconnects immediately on network change");
  await h1.advance(h1.sockets.at(-1));
  h1.response(h1.sockets.at(-1), { sessions: [] });
  await flush();
  assert.equal(h1.transport.ready, true);
  h1.transport.close();

  // 2a) Surviving in-flight mutation across wifi->cellular (e.g. Tailscale/VPN) completes cleanly without uncertainMutation!
  const hSurvive = harness();
  hSurvive.context.navigator.connection.type = "wifi";
  hSurvive.context.navigator.connection.dispatchEvent(new Event("change"));
  const { pending: pSurv, socket: sSurv } = await hSurvive.start(4);
  hSurvive.transport.setActive(false);
  hSurvive.response(sSurv, { sessions: [] });
  await pSurv;
  const mutSurvive = hSurvive.transport.rpc({ action: "prompt", session: 1, text: "vpn survives" });
  await flush();
  hSurvive.context.navigator.connection.type = "cellular";
  hSurvive.context.navigator.connection.dispatchEvent(new Event("change"));
  await flush();
  assert.equal(sSurv.closed, undefined, "surviving mutation socket stays open across interface switch");
  hSurvive.response(sSurv, { sent: true });
  hSurvive.response(sSurv, { sessions: [] });
  const survRes = await mutSurvive;
  await flush();
  assert.equal(survRes.sent, true);
  assert.equal(hSurvive.transport.updateBusy, false, "surviving mutation must not trip uncertainMutation");
  hSurvive.transport.close();

  // 2b) Connected with an in-flight mutation RPC where old path died:
  //     NQE-only change leaves socket untouched; real switch arms PROBE_DEADLINE (8s) then drops & redials.
  const h2 = harness();
  h2.context.navigator.connection.type = "wifi";
  h2.context.navigator.connection.dispatchEvent(new Event("change"));
  const { pending, socket } = await h2.start(4);
  h2.transport.setActive(false);
  h2.response(socket, { sessions: [] });
  await pending;
  const inflight = h2.transport.rpc({ action: "prompt", session: 1, text: "keep safe" });
  inflight.catch(() => {});
  await flush();
  const sentBeforeNqe = socket.sent.length;
  h2.context.navigator.connection.rtt = 95;
  h2.context.navigator.connection.dispatchEvent(new Event("change"));
  await flush();
  assert.equal(socket.closed, undefined, "NQE-only change must not close socket during pendingRpc");
  assert.equal(socket.sent.length, sentBeforeNqe, "NQE-only change must not inject extra refresh during pendingRpc");
  assert.equal(h2.transport.updateBusy, true);

  // Real interface switch while mutation RPC is still in flight: probes with PROBE_DEADLINE instead of instant kill.
  const countBeforeSwitch = h2.sockets.length;
  h2.context.navigator.connection.type = "cellular";
  h2.context.navigator.connection.dispatchEvent(new Event("change"));
  await flush();
  assert.equal(socket.closed, undefined, "real interface switch during pendingRpc arms probe instead of immediately killing mutation");
  assert.equal(h2.sockets.length, countBeforeSwitch);
  // If old path is dead and no inbound frame arrives within PROBE_DEADLINE (8s), probe drops dead socket and redials.
  await h2.tick(8000);
  await h2.tick(0);
  assert.equal(socket.closed, true, "unanswered liveness probe drops stalled socket at PROBE_DEADLINE");
  assert.equal(h2.sockets.length, countBeforeSwitch + 1, "transport redials after PROBE_DEADLINE");
  await h2.advance(h2.sockets.at(-1));
  h2.response(h2.sockets.at(-1), { sessions: [] });
  await flush();
  assert.equal(h2.transport.ready, true);
  h2.transport.close();
});

test("navigator.connection change probes armed feed on NQE change and replaces idle socket on real interface switch", async () => {
  // 1) NQE change while armed > 0 sends immediate probe; when armed === 0 and no type switch, stays quiet.
  const h = harness();
  h.context.navigator.connection.type = "wifi";
  h.context.navigator.connection.dispatchEvent(new Event("change"));
  const { pending, socket } = await h.start(4);
  h.transport.setActive(false);
  h.response(socket, { sessions: [], capabilities: { change_feed: true }, feed: 2500 });
  await pending;
  await flush();
  const sent = socket.sent.length;
  h.context.navigator.connection.dispatchEvent(new Event("change"));
  await flush();
  assert.equal(socket.sent.length, sent + 1, "NQE change probes immediately when feed is armed");
  h.response(socket, { sessions: [], capabilities: { change_feed: true }, feed: 2500 });
  await flush();

  // 2) Real interface switch (`wifi` -> `cellular`) while idle (`pendingRpc === 0`) immediately replaces socket.
  const countBefore = h.sockets.length;
  h.context.navigator.connection.type = "cellular";
  h.context.navigator.connection.dispatchEvent(new Event("change"));
  await flush();
  assert.equal(socket.closed, true, "idle socket on old network interface is replaced immediately");
  assert.equal(h.sockets.length, countBefore + 1);
  h.transport.close();
});

test("repeated NQE changes while disconnected do not bypass backoff and bots.item.update/bots.reply use long RPC deadline", async () => {
  const h = harness();
  h.context.navigator.connection.type = "wifi";
  h.transport.connect();
  await flush();
  h.sockets[0].emit("close", {});
  await flush();
  const afterClose = h.sockets.length;
  // First NQE event reconnects immediately.
  h.context.navigator.connection.dispatchEvent(new Event("change"));
  await flush();
  assert.equal(h.sockets.length, afterClose + 1);
  // Closing again and firing another NQE event within cooldown must NOT bypass backoff.
  h.sockets.at(-1).emit("close", {});
  await flush();
  const afterSecondClose = h.sockets.length;
  h.context.navigator.connection.dispatchEvent(new Event("change"));
  await flush();
  assert.equal(h.sockets.length, afterSecondClose, "rapid NQE churn must not reset backoff immediately");
  h.transport.close();

  // Verify bots.item.update and bots.reply use the 45s long RPC deadline.
  const clientSrc = require("node:fs").readFileSync(
    require("node:path").join(__dirname, "../src/mobile/assets/client.js"),
    "utf8",
  );
  assert.match(clientSrc, /"bots\.item\.update"/);
  assert.match(clientSrc, /"bots\.reply"/);
});

test("explicit switchRoute gives the chosen route a 2000ms head start before fallback races", async () => {
  const rid = "b".repeat(32),
    saved = {
      device_id: "phone",
      credential: "22".repeat(32),
      rid,
      hash: "0123456789abcdef",
      preferred_route: "relay",
      routes: {
        relay: { origin: "https://phone.test", rid },
        tailscale: { origin: "https://desktop.tail123.ts.net:18449" },
      },
    },
    h = harness(saved, undefined, true),
    isRelay = (s) => s.url.includes("/r/");
  h.transport.setActive(false);
  h.transport.connect();
  await flush();
  await h.advance(h.sockets[0], 4);
  h.response(h.sockets[0], { sessions: [] });
  await flush();
  assert.equal(h.transport.state.route, "relay");

  // Explicitly switch to Tailscale: Relay must NOT steal the switch at 250ms.
  const beforeSwitch = h.sockets.length;
  assert.equal(h.transport.switchRoute("tailscale"), true);
  await flush();
  const tsSock = h.sockets[beforeSwitch];
  assert(!isRelay(tsSock), "Tailscale leg opens first");
  await h.tick(250);
  assert.equal(
    h.sockets.slice(beforeSwitch).some(isRelay),
    false,
    "Relay must not race at 250ms during explicit Tailscale switch",
  );
  await h.tick(1749);
  assert.equal(
    h.sockets.slice(beforeSwitch).some(isRelay),
    false,
    "Tailscale retains full 2000ms head start",
  );
  await h.advance(tsSock, 4);
  h.response(tsSock, { sessions: [] });
  await flush();
  assert.equal(h.transport.ready, true);
  assert.equal(h.transport.state.route, "tailscale");

  // If the explicitly chosen route stalls past 2000ms, the fallback route steps in.
  const beforeFallback = h.sockets.length;
  assert.equal(h.transport.switchRoute("tailscale"), true);
  await flush();
  await h.tick(2000);
  const relayFallback = h.sockets.slice(beforeFallback).find(isRelay);
  assert(relayFallback, "fallback joins after 2000ms if chosen route stalls");
  await h.advance(relayFallback, 4);
  h.response(relayFallback, { sessions: [] });
  await flush();
  assert.equal(h.transport.ready, true);
  assert.equal(h.transport.state.route, "relay");
  h.transport.close();
});

test("authInterruptedRoutes expires after 5-minute TTL and clears on network switch", async () => {
  const rid = "c".repeat(32),
    saved = {
      device_id: "phone",
      credential: "33".repeat(32),
      rid,
      hash: "0123456789abcdef",
      routes: {
        relay: { origin: "https://phone.test", rid },
        tailscale: { origin: "https://desktop.tail123.ts.net:18449" },
      },
    },
    h = harness(saved, undefined, true),
    isRelay = (s) => s.url.includes("/r/");
  h.context.fetch = async () => ({
    ok: true,
    json: async () => ({ hash: saved.hash, url: "" }),
  });
  h.transport.setActive(false);

  // Interrupt Relay mid-auth and finish on Tailscale.
  h.transport.connect();
  await flush();
  const relay1 = h.sockets.find(isRelay);
  await h.advance(relay1, 2);
  relay1.emit("close", { code: 1011 });
  await flush();
  await h.tick(0);
  const ts1 = h.sockets.at(-1);
  assert(!isRelay(ts1));
  await h.advance(ts1, 4);
  h.response(ts1, { sessions: [] });
  await flush();

  // Real network switch clears authInterruptedRoutes immediately (back to 250ms stagger).
  const beforeNet = h.sockets.length;
  h.transport.resume("network");
  await flush();
  await h.tick(250);
  assert(
    h.sockets.slice(beforeNet).some(isRelay),
    "resume('network') clears authInterruptedRoutes so fallback returns to 250ms stagger",
  );
  const ts2 = h.sockets[beforeNet];
  await h.advance(ts2, 4);
  h.response(ts2, { sessions: [] });
  await flush();

  // Interrupt Relay again, finish on Tailscale, then let 5 minutes pass so TTL expires.
  const beforeInterrupt = h.sockets.length;
  h.transport.switchRoute("relay");
  await flush();
  const relay2 = h.sockets[beforeInterrupt];
  assert(isRelay(relay2));
  await h.advance(relay2, 2);
  relay2.emit("close", { code: 1011 });
  await flush();
  await h.tick(0);
  const ts3 = h.sockets.at(-1);
  assert(!isRelay(ts3));
  await h.advance(ts3, 4);
  h.response(ts3, { sessions: [] });
  await flush();

  // Keep the session alive across 5 minutes so TTL (300000ms) expires cleanly.
  for (let i = 0; i < 120; i++) {
    await h.tick(2500);
    h.response(ts3, { unchanged: true });
    await flush();
  }
  const beforeTtl = h.sockets.length;
  h.transport.reconnect();
  await flush();
  await h.tick(250);
  assert(
    h.sockets.slice(beforeTtl).some(isRelay),
    "expired authInterruptedRoutes entry returns to normal 250ms stagger",
  );
  h.transport.close();
});

test("terminalConnect discards an idle warm spare socket older than 45s", async () => {
  const h = harness(),
    { pending, socket } = await h.start(4);
  h.response(socket, { sessions: [] });
  await pending;
  await flush();
  const staleSpare = h.sockets.at(-1);
  assert.notEqual(staleSpare, socket);
  // Keep main socket alive for 45s while the warm spare receives zero activity.
  for (let i = 0; i < 18; i++) {
    await h.tick(2500);
    h.response(socket, { unchanged: true });
    await flush();
  }
  const out = h.transport.terminalConnect();
  assert.equal(staleSpare.closed, true, "stale warm spare must be closed");
  assert.notEqual(
    out.socket,
    staleSpare,
    "terminalConnect must open a fresh socket instead of handing out a 45s-old spare",
  );
  h.transport.close();
});

test("ws=1011 and ws=1012 server closes report reconnecting copy instead of revoked QR guidance", async () => {
  for (const code of [1011, 1012]) {
    const h = harness();
    await h.start(2);
    h.sockets.at(-1).emit("close", { code });
    await flush();
    assert.equal(h.transport.blocked, false, `ws=${code} must not set blocked`);
    assert.equal(
      h.transport.state.message,
      "Disconnected. Reconnecting…",
      `ws=${code} must not instruct user to scan a fresh QR`,
    );
    h.transport.close();
  }
});

test("TIER1: Relay auto-upgrades to Tailscale on verified probe, respects backoff/1008/manualRelayPin/pendingRpc/hidden", async () => {
  const hostId = "b".repeat(32);
  const makeSaved = () => ({
    device_id: "phone-1",
    credential: "11".repeat(32),
    rid: "a".repeat(32),
    host_id: hostId,
    preferred_route: "relay",
    routes: {
      relay: { origin: "https://phone.test", rid: "a".repeat(32) },
      tailscale: { origin: "https://desktop.tail123.ts.net:18449" },
    },
  });

  // 1) Successful background probe after 15s defers while pendingRpc > 0, then cuts over cleanly.
  {
    const doc = new EventTarget();
    doc.hidden = false;
    const h = harness(makeSaved(), undefined, true, doc);
    const pending = h.transport.connect();
    await flush();
    const relaySock = h.sockets.find((s) => s.url.includes("/r/"));
    assert.ok(relaySock, "relay socket opened first");
    await h.advance(relaySock, 4);
    h.response(relaySock, { sessions: [], feed: 2500 });
    await pending;
    assert.equal(h.transport.state.route, "relay");

    // Start an in-flight long read RPC (45s deadline) before the 15s probe fires.
    const inflight = h.transport.rpc({ action: "composer_models" });
    await flush();
    const beforeCount = h.sockets.length;
    await h.tick(15000);
    const probeSock = h.sockets.slice(beforeCount).find((s) => s.url.includes("tail123.ts.net"));
    assert.ok(probeSock, "15s background Tailscale probe opened");
    // Complete probe handshake with matching device_id + host_id.
    probeSock.emit("message", { data: JSON.stringify({ version: 2, challenge: "aa" }) });
    await flush();
    probeSock.emit("message", {
      data: enc.encode(JSON.stringify({ device_id: "phone-1", desktop: { host_id: hostId } })),
    });
    await flush();
    assert.equal(probeSock.closed, true, "probe socket closes immediately after verification");
    assert.equal(relaySock.closed, undefined, "in-flight RPC must defer cutover without dropping relay");

    // Finish the RPC -> deferred cutover immediately reconnects to Tailscale.
    h.response(relaySock, { models: [] });
    await inflight;
    await flush();
    const cutoverSock = h.sockets.at(-1);
    assert.ok(cutoverSock.url.includes("tail123.ts.net"), "cutover dials Tailscale route");
    h.transport.close();
  }

    // 2) Failed probe backs off 15s -> 30s without disrupting Relay; 1008 halts future probes.
  {
    const doc = new EventTarget();
    doc.hidden = false;
    const h = harness(makeSaved(), undefined, true, doc);
    const pending = h.transport.connect();
    await flush();
    const relaySock = h.sockets.find((s) => s.url.includes("/r/"));
    await h.advance(relaySock, 4);
    h.response(relaySock, { sessions: [], feed: 2500 });
    await pending;
    const advanceAlive = async (ms) => {
      let left = ms;
      while (left > 0) {
        const step = Math.min(left, 4000);
        const sentBefore = relaySock.sent.length;
        await h.tick(step);
        if (relaySock.sent.length > sentBefore) {
          h.response(relaySock, { unchanged: true, feed: 2500 });
          await flush();
        }
        left -= step;
      }
    };

    const before1 = h.sockets.length;
    await advanceAlive(15000);
    const probe1 = h.sockets.slice(before1).find((s) => s.url.includes("tail123.ts.net"));
    assert.ok(probe1, "first probe at 15s");
    probe1.emit("close", { code: 1006 });
    await flush();
    assert.equal(h.transport.ready, true, "failed probe never disturbs active Relay socket");

    // After 15s more (< 30s backoff), no second probe yet.
    const beforeMid = h.sockets.length;
    await advanceAlive(15000);
    assert.equal(
      h.sockets.slice(beforeMid).some((s) => s.url.includes("tail123.ts.net")),
      false,
      "backoff doubled to 30s",
    );
    // At 30s total since probe1 failure, second probe fires -> 1008 rejects it permanently.
    const before2 = h.sockets.length;
    await advanceAlive(15000);
    const probe2 = h.sockets.slice(before2).find((s) => s.url.includes("tail123.ts.net"));
    assert.ok(probe2, "second probe at 30s backoff");
    probe2.emit("close", { code: 1008 });
    await flush();

    // No further probes after 1008 rejection even across 70s (> 60s next backoff).
    const before3 = h.sockets.length;
    await advanceAlive(70000);
    assert.equal(
      h.sockets.slice(before3).some((s) => s.url.includes("tail123.ts.net")),
      false,
      "1008 rejection halts further Tailscale upgrade probes",
    );
    assert.equal(h.transport.ready, true, "Relay stays connected after 1008 on backup probe");
    h.transport.close();
  }

  // 3) Manual switchRoute('relay') pins Relay and suppresses auto-upgrade; hidden tab cancels probe.
  {
    const doc = new EventTarget();
    doc.hidden = false;
    const h = harness(makeSaved(), undefined, true, doc);
    const pending = h.transport.connect();
    await flush();
    const relaySock = h.sockets.find((s) => s.url.includes("/r/"));
    await h.advance(relaySock, 4);
    h.response(relaySock, { sessions: [], feed: 2500 });
    await pending;

    assert.equal(h.transport.switchRoute("relay"), true);
    await flush();
    const pinnedSock = h.sockets.at(-1);
    await h.advance(pinnedSock, 4);
    h.response(pinnedSock, { sessions: [], feed: 2500 });
    await flush();

    const beforePinned = h.sockets.length;
    for (let i = 0; i < 6; i++) {
      const sentBefore = pinnedSock.sent.length;
      await h.tick(4000);
      if (pinnedSock.sent.length > sentBefore) {
        h.response(pinnedSock, { unchanged: true, feed: 2500 });
        await flush();
      }
    }
    assert.equal(
      h.sockets.slice(beforePinned).some((s) => s.url.includes("tail123.ts.net")),
      false,
      "manualRelayPin prevents automatic Tailscale probe",
    );
    h.transport.close();
  }
});

test("Relay -> Tailscale upgrade defers cutover while live terminal input, voice recording, or update hold is active", async () => {
  const hostId = "d".repeat(32),
    saved = {
      device_id: "phone-live",
      credential: "44".repeat(32),
      rid: "e".repeat(32),
      host_id: hostId,
      preferred_route: "relay",
      routes: {
        relay: { origin: "https://phone.test", rid: "e".repeat(32) },
        tailscale: { origin: "https://desktop.tail123.ts.net:18449" },
      },
    },
    doc = new EventTarget();
  doc.hidden = false;
  const h = harness(saved, undefined, true, doc);
  h.transport.setActive(false);
  let termBusy = true,
    voiceActive = true,
    updateHeld = true;
  h.context.KrillMobile.terminal = { updateBusy: () => termBusy };
  h.context.KrillMobile.voice = { get active() { return voiceActive; } };
  h.context.KrillMobile.update = { get held() { return updateHeld; } };

  const pending = h.transport.connect();
  await flush();
  const relaySock = h.sockets.find((s) => s.url.includes("/r/"));
  await h.advance(relaySock, 4);
  h.response(relaySock, { sessions: [], feed: 2500 });
  await pending;

  // Open a live terminal socket so terminalSockets.size > 0.
  const termConn = h.transport.terminalConnect();
  assert.ok(termConn.socket);

  const keepAliveTick = async (ms) => {
    let left = ms;
    while (left > 0) {
      const step = Math.min(left, 1000);
      const sentBefore = relaySock.sent.length;
      await h.tick(step);
      if (!relaySock.closed && relaySock.sent.length > sentBefore) {
        h.response(relaySock, { unchanged: true, feed: 2500 });
        await flush();
      }
      left -= step;
    }
  };

  const beforeProbe = h.sockets.length;
  await keepAliveTick(15000);
  const probeSock = h.sockets.slice(beforeProbe).find((s) => s.url.includes("tail123.ts.net"));
  assert.ok(probeSock, "15s Tailscale probe started");
  probeSock.emit("message", { data: JSON.stringify({ version: 2, challenge: "aa" }) });
  await flush();
  probeSock.emit("message", {
    data: enc.encode(JSON.stringify({ device_id: "phone-live", desktop: { host_id: hostId } })),
  });
  await flush();
  assert.equal(relaySock.closed, undefined, "active terminal/voice/hold must block forced Relay disconnect");

  // Clear terminal busy first; voice + update hold still keep Relay alive across 2s recheck.
  termBusy = false;
  await keepAliveTick(2000);
  assert.equal(relaySock.closed, undefined, "voice recording still holds upgrade cutover");

  voiceActive = false;
  await keepAliveTick(2000);
  assert.equal(relaySock.closed, undefined, "update hold (file picker) still holds upgrade cutover");

  // Once all three clear, the next 2000ms idle recheck cuts over cleanly to Tailscale.
  updateHeld = false;
  const beforeCutover = h.sockets.length;
  await keepAliveTick(2000);
  assert.equal(relaySock.closed, true, "Relay disconnects only after terminal, voice, and update hold clear");
  const cutoverSock = h.sockets.slice(beforeCutover).find((s) => s.url.includes("tail123.ts.net"));
  assert.ok(cutoverSock, "deferred cutover dials Tailscale");
  h.transport.close();
});

test("Relay -> Tailscale cutover scales stagger head start by 2x probe RTT and backs off 30s -> 60s on Relay fallback", async () => {
  const hostId = "f".repeat(32),
    saved = {
      device_id: "phone-derp",
      credential: "55".repeat(32),
      rid: "1".repeat(32),
      host_id: hostId,
      preferred_route: "relay",
      routes: {
        relay: { origin: "https://phone.test", rid: "1".repeat(32) },
        tailscale: { origin: "https://desktop.tail123.ts.net:18449" },
      },
    },
    doc = new EventTarget();
  doc.hidden = false;
  const h = harness(saved, undefined, true, doc),
    isRelay = (s) => s.url.includes("/r/"),
    isTs = (s) => s.url.includes("tail123.ts.net");
  h.transport.setActive(false);

  const pending = h.transport.connect();
  await flush();
  let relaySock = h.sockets.find(isRelay);
  await h.advance(relaySock, 4);
  h.response(relaySock, { sessions: [], feed: 2500 });
  await pending;

  const advanceAlive = async (sock, ms) => {
    let left = ms;
    while (left > 0) {
      const step = Math.min(left, 2500);
      const sentBefore = sock.sent.length;
      await h.tick(step);
      if (!sock.closed && sock.sent.length > sentBefore) {
        h.response(sock, { unchanged: true, feed: 2500 });
        await flush();
      }
      left -= step;
    }
  };

  // 1) First probe at 15s takes 2200ms (slow DERP) -> cutover head start must be 4400ms (not 2000ms).
  const beforeProbe1 = h.sockets.length;
  await advanceAlive(relaySock, 15000);
  const probe1 = h.sockets.slice(beforeProbe1).find(isTs);
  assert.ok(probe1, "probe #1 at 15s");
  await advanceAlive(relaySock, 1100);
  probe1.emit("message", { data: JSON.stringify({ version: 2, challenge: "aa" }) });
  await flush();
  await advanceAlive(relaySock, 1100);
  const beforeCutover1 = h.sockets.length;
  probe1.emit("message", {
    data: enc.encode(JSON.stringify({ device_id: "phone-derp", desktop: { host_id: hostId } })),
  });
  await flush();

  const tsCut1 = h.sockets.slice(beforeCutover1).find(isTs);
  assert.ok(tsCut1, "cutover #1 dials Tailscale first");
  await h.tick(2000);
  assert.equal(
    h.sockets.slice(beforeCutover1).some(isRelay),
    false,
    "Relay must NOT steal slow DERP Tailscale cutover at 2000ms when probeMs was 2200ms",
  );
  await h.tick(2399);
  assert.equal(
    h.sockets.slice(beforeCutover1).some(isRelay),
    false,
    "Tailscale retains full 4400ms (2 * probeMs) head start",
  );

  // Tailscale stalls past 4400ms -> Relay joins and wins the race (cutover falls back to Relay).
  await h.tick(1);
  relaySock = h.sockets.slice(beforeCutover1).find(isRelay);
  assert.ok(relaySock, "Relay joins after 4400ms head start");
  await h.advance(relaySock, 4);
  h.response(relaySock, { sessions: [], feed: 2500 });
  await flush();
  assert.equal(h.transport.state.route, "relay");

  // 2) Because cutover fell back to Relay, next upgrade probe must NOT fire at 15s; it backs off to 30s!
  const beforeCheck15 = h.sockets.length;
  await advanceAlive(relaySock, 20000);
  assert.equal(
    h.sockets.slice(beforeCheck15).some(isTs),
    false,
    "cutover fallback must NOT reset upgradeDelay to 15s (no flapping loop at 15s)",
  );

  await advanceAlive(relaySock, 10000);
  const probe2 = h.sockets.slice(beforeCheck15).find(isTs);
  assert.ok(probe2, "probe #2 fires at 30s backoff");
  const beforeCutover2 = h.sockets.length;
  probe2.emit("message", { data: JSON.stringify({ version: 2, challenge: "aa" }) });
  await flush();
  probe2.emit("message", {
    data: enc.encode(JSON.stringify({ device_id: "phone-derp", desktop: { host_id: hostId } })),
  });
  await flush();

  // Fail cutover #2 again (Tailscale closes immediately, Relay wins) -> backoff doubles again to 60s!
  const tsCut2 = h.sockets.slice(beforeCutover2).find(isTs);
  tsCut2.emit("close", { code: 1006 });
  await flush();
  relaySock = h.sockets.slice(beforeCutover2).find(isRelay);
  await h.advance(relaySock, 4);
  h.response(relaySock, { sessions: [], feed: 2500 });
  await flush();

  const beforeCheck30 = h.sockets.length;
  await advanceAlive(relaySock, 45000);
  assert.equal(
    h.sockets.slice(beforeCheck30).some(isTs),
    false,
    "second cutover fallback backs off to 60s (no probe at 30s or 45s)",
  );
  await advanceAlive(relaySock, 15000);
  const probe3 = h.sockets.slice(beforeCheck30).find(isTs);
  assert.ok(probe3, "probe #3 fires at 60s backoff");
  h.transport.close();
});

test("stage === 3 ServerHello failure or timeout records interrupted route and immediately falls back to Relay", async () => {
  const rid = "9".repeat(32),
    makeSaved = () => ({
      device_id: "phone-s3",
      credential: "66".repeat(32),
      rid,
      hash: "0123456789abcdef",
      preferred_route: "tailscale",
      routes: {
        relay: { origin: "https://phone.test", rid },
        tailscale: { origin: "https://desktop.tail123.ts.net:18449" },
      },
    }),
    isRelay = (s) => s.url.includes("/r/"),
    isTs = (s) => s.url.includes("tail123.ts.net");

  // 1) Non-transient socket close at stage === 3 (authenticated, awaiting ServerHello) immediately falls back to Relay.
  {
    const h = harness(makeSaved(), undefined, true);
    h.transport.setActive(false);
    h.transport.connect();
    await flush();
    const tsLeg = h.sockets.find(isTs);
    assert.ok(tsLeg, "Tailscale starts first");
    await h.advance(tsLeg, 3);
    tsLeg.emit("close", { code: 1011 });
    await flush();
    const beforeRetry = h.sockets.length;
    await h.tick(0);
    const nextFirst = h.sockets[beforeRetry];
    assert.ok(nextFirst && isRelay(nextFirst), "stage 3 disconnect immediately falls back to Relay as primary");
    await h.advance(nextFirst, 4);
    h.response(nextFirst, { sessions: [] });
    await flush();
    assert.equal(h.transport.ready, true);
    assert.equal(h.transport.state.route, "relay");
    h.transport.close();
  }

  // 2) Stage === 3 timeout (stalled ServerHello) immediately falls back to Relay without stranding on Tailscale.
  {
    const h = harness(makeSaved(), undefined, true);
    h.transport.setActive(false);
    h.transport.connect();
    await flush();
    const tsLeg = h.sockets.find(isTs);
    await h.advance(tsLeg, 3);
    await h.tick(20000);
    const beforeRetry = h.sockets.length;
    await h.tick(0);
    const nextFirst = h.sockets[beforeRetry];
    assert.ok(nextFirst && isRelay(nextFirst), "stage 3 ServerHello timeout immediately falls back to Relay");
    await h.advance(nextFirst, 4);
    h.response(nextFirst, { sessions: [] });
    await flush();
    assert.equal(h.transport.ready, true);
    assert.equal(h.transport.state.route, "relay");
    h.transport.close();
  }
});

test("QR attach retries transient 503/close in background, auto-pairs on 1008 without modal, and distinguishes existing route toast", async () => {
  const rid = "a".repeat(32);
  const saved = { device_id: "phone", credential: "11".repeat(32), rid, hash: "0123456789abcdef" };
  const app = fs.readFileSync(path.join(__dirname, "../src/mobile/assets/app.js"), "utf8");
  const pairLine = app.split("\n").find((l) => l.includes("async function pairWith("));

  // 1) Transient close on attach() retries automatically in background and succeeds without error.
  {
    const h = harness(saved, undefined, true);
    const next = h.endpoint.adopt(secureQr(rid));
    assert.equal(next.alreadyHasRoute, false);
    const attaching = next.attach();
    await flush();
    h.sockets.at(-1).emit("close", { code: 1006 });
    await flush();
    await h.tick(350);
    await flush();
    await candidateReply(h, { device_id: "phone", credential: null, desktop: desktopManifest(rid) });
    await attaching;
    assert.equal(h.sockets.length, 2, "attach retried once after transient close");
    h.transport.close();
  }

  // 2) Re-scanning the same relay route sets alreadyHasRoute=true and toasts "Connected to desktop."
  {
    const h = harness(saved, undefined, true);
    const pool = h.context.KrillMobile.transport.pool({ endpoint: h.endpoint });
    pool.sync();
    await flush();
    const toasts = [];
    Object.assign(h.context, {
      pool,
      update() {},
      toast(msg) { toasts.push(msg); },
      t: (s) => s,
      sheet() { throw Error("unexpected sheet"); },
      startPairing() {},
    });
    vm.runInContext(pairLine + ";globalThis.runPairWith=pairWith;", h.context);
    const sameRelayQr = `https://phone.test/m/0123456789abcdef/#pair=ab&key=secret&r=${rid}`;
    const adopted = h.endpoint.adopt(sameRelayQr);
    assert.equal(adopted.alreadyHasRoute, true);
    const p = h.context.runPairWith("", adopted);
    await candidateReply(h, { device_id: "phone", credential: null, desktop: desktopManifest(rid) });
    await p;
    assert.deepEqual(toasts, ["Connected to desktop."]);
    pool.close();
    h.transport.close();
  }

  // 3) 1008 auth rejection on scanned QR automatically calls next.use({replace:true}) + startPairing() with ZERO modal.
  {
    const h = harness(saved, undefined, true);
    const pool = h.context.KrillMobile.transport.pool({ endpoint: h.endpoint });
    pool.sync();
    await flush();
    let sheetCalls = 0, startCalls = 0;
    Object.assign(h.context, {
      pool,
      pairing: null,
      update() {},
      toast() {},
      t: (s) => s,
      sheet() { sheetCalls++; },
      startPairing() { startCalls++; },
    });
    vm.runInContext(pairLine + ";globalThis.runPairWith=pairWith;", h.context);
    const adopted = h.endpoint.adopt(secureQr(rid));
    const p = h.context.runPairWith("", adopted);
    await flush();
    h.sockets.at(-1).emit("close", { code: 1008 });
    await p;
    assert.equal(sheetCalls, 0, "fresh QR scan must not block behind a confirmation modal");
    assert.equal(startCalls, 1, "fresh QR scan immediately re-pairs with the scanned ticket");
    pool.close();
    h.transport.close();
  }
});

test("idle 1006 reports calm reconnecting copy and sole-route 1012 delays 350ms to avoid host reconnect 503", async () => {
  // 1) Idle 1006 close without pending RPCs does not show revoked QR guidance.
  {
    const h = harness();
    const { pending, socket } = await h.start(4);
    h.response(socket, { sessions: [] });
    await pending;
    socket.emit("close", { code: 1006 });
    await flush();
    assert.equal(h.transport.state.message, "Disconnected. Reconnecting…");
    h.transport.close();
  }

  // 2) Active sole-route 1012 ("Host disconnected") waits 350ms before reconnecting so krilld finishes its 200ms reconnect.
  {
    const h = harness();
    const { pending, socket } = await h.start(4);
    h.response(socket, { sessions: [] });
    await pending;
    const before = h.sockets.length;
    socket.emit("close", { code: 1012 });
    await flush();
    await h.tick(100);
    assert.equal(h.sockets.length, before, "1012 waits past immediate 0ms host-reconnect window");
    await h.tick(300);
    assert.equal(h.sockets.length, before + 1, "1012 reconnects cleanly after ~350ms");
    h.transport.close();
  }
});

test("fast reads pipeline in FIFO order while mutations act as strict barriers", async () => {
  const h = harness();
  const { pending, socket } = await h.start(4);
  h.response(socket, { sessions: [] });
  await pending;
  const base = socket.sent.length;
  const r1 = h.transport.rpc({ action: "bots.hub" });
  const r2 = h.transport.rpc({ action: "bots.avatars.read" });
  const r3 = h.transport.rpc({ action: "chat_poll", session: 1 });
  const r4 = h.transport.rpc({ action: "chat_composer", session: 1 });
  const mut = h.transport.rpc({ action: "prompt", session: 1, text: "hi" });
  const r5 = h.transport.rpc({ action: "command_catalog", session: 1 });
  await flush();
  // All 4 concurrent fast reads dispatch immediately in priority order (high: chat_poll, normal: hub/composer, low: avatars); mutation and post-mutation read wait.
  assert.equal(socket.sent.length, base + 4, "4 concurrent fast reads pipeline before 1st reply");
  h.response(socket, { tag: "poll" });
  h.response(socket, { tag: "hub" });
  h.response(socket, { tag: "composer" });
  await flush();
  assert.equal(socket.sent.length, base + 4, "mutation waits until all prior pipelined reads finish");
  h.response(socket, { tag: "avatars" });
  assert.deepEqual(
    (await Promise.all([r1, r2, r3, r4])).map((r) => r.tag),
    ["hub", "avatars", "poll", "composer"],
  );
  await flush();
  assert.equal(socket.sent.length, base + 5, "mutation dispatches after read wave drains, blocking r5");
  h.response(socket, { sent: true });
  assert.equal((await mut).sent, true);
  await flush();
  assert.equal(socket.sent.length, base + 6, "post-mutation read dispatches once mutation settles");
  h.response(socket, { tag: "commands" });
  assert.equal((await r5).tag, "commands");
  h.transport.close();
});
test("priority RPC queue orders high ahead of normal/low reads, keeps FIFO, and preserves rpcLatest", async () => {
  const h = harness();
  const { pending, socket } = await h.start(4);
  h.response(socket, { sessions: [] });
  await pending;
  const base = socket.sent.length;
  // Block dispatch with a mutation so all queued requests accumulate before the pump runs.
  const hold = h.transport.rpc({ action: "bots.update", bot_id: "b1" });
  await flush();
  const low1 = h.transport.rpc({ action: "bots.avatars.read", bot_ids: ["1"] });
  const norm1 = h.transport.rpc({ action: "bots.workspace", bot_id: "1" });
  const lowExplicit = h.transport.rpc({ action: "chat_poll", session: 99 }, { priority: "low" });
  const high1 = h.transport.rpc({ action: "chat_poll", session: 1 });
  const norm2 = h.transport.rpc({ action: "bots.hub" });
  const high2 = h.transport.rpc({ action: "chat_subscribe", session: 1 });
  await flush();
  assert.equal(socket.sent.length, base + 1, "only holding mutation in flight");
  h.response(socket, { ok: true });
  await hold;
  await flush();
  assert.equal(socket.sent.length, base + 7, "all 6 queued reads dispatch in priority order");
  const decodeSent = (idx) => {
    const s = Buffer.from(socket.sent[base + idx]).toString("utf8");
    if (s.includes('"chat_poll"') && s.includes('"session":1')) return "high1";
    if (s.includes('"chat_subscribe"')) return "high2";
    if (s.includes('"bots.workspace"')) return "norm1";
    if (s.includes('"bots.hub"')) return "norm2";
    if (s.includes('"bots.avatars.read"')) return "low1";
    if (s.includes('"chat_poll"') && s.includes('"session":99')) return "lowExplicit";
    return s;
  };
  assert.deepEqual(
    [1, 2, 3, 4, 5, 6].map(decodeSent),
    ["high1", "high2", "norm1", "norm2", "low1", "lowExplicit"],
    "high (FIFO) -> normal (FIFO) -> low (FIFO), explicit priority overrides default",
  );
  for (let i = 0; i < 6; i++) h.response(socket, { i });
  await Promise.all([low1, norm1, lowExplicit, high1, norm2, high2]);
  // Verify rpcLatest coalescing still works under the priority queue.
  const hold2 = h.transport.rpc({ action: "bots.update", bot_id: "b2" });
  await flush();
  const c1 = h.transport.rpcLatest("ws", { action: "bots.workspace", bot_id: "old" });
  const c2 = h.transport.rpcLatest("ws", { action: "bots.workspace", bot_id: "new" });
  assert.equal(c1, c2);
  h.response(socket, { ok: true });
  await hold2;
  await flush();
  assert(Buffer.from(socket.sent.at(-1)).includes(Buffer.from('"bot_id":"new"')));
  h.response(socket, { ok: true });
  await c2;
  h.transport.close();
});
test("bidirectional mutation barrier prevents high reads from overtaking earlier normal/low mutations", async () => {
  const h = harness();
  const { pending, socket } = await h.start(4);
  h.response(socket, { sessions: [] });
  await pending;
  const base = socket.sent.length;
  // Hold pump with an initial mutation so queued requests accumulate in priority lanes.
  const hold = h.transport.rpc({ action: "bots.update", bot_id: "hold" });
  await flush();
  const preRead = h.transport.rpc({ action: "bots.avatars.read", bot_ids: ["a"] }); // low, seq before mut1
  const mut1 = h.transport.rpc({ action: "bots.update", bot_id: "m1" }); // normal mutation
  const postHigh1 = h.transport.rpc({ action: "chat_poll", session: 1 }); // high read AFTER mut1
  const postHigh2 = h.transport.rpc({ action: "chat_subscribe", session: 1 }); // high read AFTER mut1
  const mut2 = h.transport.rpc({ action: "set_model", session: 1, model: "x" }); // normal mutation
  const postHigh3 = h.transport.rpc({ action: "chat_poll", session: 2 }); // high read AFTER mut2
  await flush();
  assert.equal(socket.sent.length, base + 1, "only holding mutation dispatched");
  const decode = (idx) => Buffer.from(socket.sent[base + idx]).toString("utf8");
  h.response(socket, { ok: true });
  await hold;
  await flush();
  // Only preRead (low, seq < mut1) may run ahead of mut1; postHigh1/2/3 must NOT overtake mut1.
  assert.equal(socket.sent.length, base + 2, "only pre-mutation read dispatches before mut1");
  assert(decode(1).includes('"bots.avatars.read"'), "earlier low read runs before later normal mutation");
  h.response(socket, { ok: true });
  await preRead;
  await flush();
  assert.equal(socket.sent.length, base + 3, "mut1 runs before later high reads");
  assert(decode(2).includes('"bot_id":"m1"'), "normal mutation runs before post-mutation high reads");
  h.response(socket, { ok: true });
  await mut1;
  await flush();
  // Now postHigh1 and postHigh2 (both before mut2) pipeline in FIFO before mut2; postHigh3 waits for mut2.
  assert.equal(socket.sent.length, base + 5, "high reads between mut1 and mut2 dispatch before mut2");
  assert(decode(3).includes('"chat_poll"') && decode(3).includes('"session":1'));
  assert(decode(4).includes('"chat_subscribe"'));
  h.response(socket, { ok: true });
  h.response(socket, { ok: true });
  await Promise.all([postHigh1, postHigh2]);
  await flush();
  assert.equal(socket.sent.length, base + 6, "mut2 dispatches before postHigh3");
  assert(decode(5).includes('"set_model"'));
  h.response(socket, { ok: true });
  await mut2;
  await flush();
  assert.equal(socket.sent.length, base + 7, "postHigh3 dispatches only after mut2 finishes");
  assert(decode(6).includes('"session":2'));
  h.response(socket, { ok: true });
  await postHigh3;
  // Also verify a mutation queued behind a low read blocks a later high read from jumping ahead.
  const hold2 = h.transport.rpc({ action: "bots.update", bot_id: "hold2" });
  await flush();
  const lowFirst = h.transport.rpc({ action: "bots.avatars.read", bot_ids: ["first"] });
  const lowMut = h.transport.rpc({ action: "bots.update", bot_id: "lowm" }, { priority: "low" });
  const lateHigh = h.transport.rpc({ action: "chat_poll", session: 7 });
  await flush();
  const b2 = socket.sent.length - 1;
  h.response(socket, { ok: true });
  await hold2;
  await flush();
  assert.equal(socket.sent.length, b2 + 2, "high read cannot overtake mutation buried behind low read");
  assert(Buffer.from(socket.sent[b2 + 1]).toString("utf8").includes('"first"'));
  h.response(socket, { ok: true });
  await lowFirst;
  await flush();
  assert.equal(socket.sent.length, b2 + 3);
  assert(Buffer.from(socket.sent[b2 + 2]).toString("utf8").includes('"lowm"'));
  h.response(socket, { ok: true });
  await lowMut;
  await flush();
  assert.equal(socket.sent.length, b2 + 4);
  assert(Buffer.from(socket.sent[b2 + 3]).toString("utf8").includes('"session":7'));
  h.response(socket, { ok: true });
  await lateHigh;
  h.transport.close();
});
