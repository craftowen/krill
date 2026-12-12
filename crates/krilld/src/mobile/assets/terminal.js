// Orca mobile interaction/theme reference: MIT, Copyright (c) 2026 Lovecast Inc.
// See docs/research/orca-mobile-ui-spec.md §5.1 for the MIT notice.
// Icons: Lucide (ISC), Copyright (c) Lucide Contributors, from gpui-kit-assets.

(() => {
  const doc = globalThis.document,
    options = { capture: true, passive: false },
    lockedViewport =
      "width=device-width,initial-scale=1,minimum-scale=1,maximum-scale=1,user-scalable=no,viewport-fit=cover,interactive-widget=resizes-visual",
    zoomed = () => (globalThis.visualViewport?.scale ?? 1) > 1.01,
    inTerminal = (target) => !!target?.closest?.(".terminal-scroll"),
    touchSpan = (touches) =>
      touches?.length >= 2 &&
      Number.isFinite(touches[0]?.clientX) &&
      Number.isFinite(touches[0]?.clientY) &&
      Number.isFinite(touches[1]?.clientX) &&
      Number.isFinite(touches[1]?.clientY)
        ? Math.hypot(
            touches[0].clientX - touches[1].clientX,
            touches[0].clientY - touches[1].clientY,
          )
        : 0;
  let activeTouches = 0,
    pinchStartSpan = 0,
    resetTimer = 0,
    lastResetAt = -Infinity;

  const resetZoom = () => {
    resetTimer = 0;
    if (activeTouches > 0 || !zoomed()) return;
    const now = Date.now();
    if (now - lastResetAt < 400) return;
    lastResetAt = now;
    const meta = doc?.querySelector?.('meta[name="viewport"]');
    if (meta) {
      meta.setAttribute(
        "content",
        lockedViewport.replace("maximum-scale=1,", "maximum-scale=1.0001,"),
      );
      meta.setAttribute("content", lockedViewport);
    }
    globalThis.scrollTo?.(0, 0);
  };
  const scheduleReset = () => {
    if (!zoomed()) {
      lastResetAt = -Infinity;
      if (resetTimer) {
        clearTimeout(resetTimer);
        resetTimer = 0;
      }
      return;
    }
    if (activeTouches > 0 || resetTimer) return;
    resetTimer = setTimeout(resetZoom, 60);
  };

  doc?.addEventListener?.(
    "touchstart",
    (e) => {
      activeTouches = e.touches?.length || 0;
      if (activeTouches > 1) {
        if (zoomed() && !inTerminal(e.target)) {
          pinchStartSpan = activeTouches === 2 ? touchSpan(e.touches) : 0;
          return;
        }
        pinchStartSpan = 0;
        if (e.cancelable) e.preventDefault();
      }
    },
    options,
  );
  doc?.addEventListener?.(
    "touchmove",
    (e) => {
      const count = e.touches?.length || 0;
      if (count > 1) {
        if (zoomed() && !inTerminal(e.target) && count === 2) {
          const span = touchSpan(e.touches);
          if (pinchStartSpan > 0 && span > 0 && span < pinchStartSpan) return;
        }
        if (e.cancelable) e.preventDefault();
      }
    },
    options,
  );
  for (const type of ["touchend", "touchcancel"])
    doc?.addEventListener?.(
      type,
      (e) => {
        activeTouches = e.touches?.length || 0;
        if (activeTouches < 2) pinchStartSpan = 0;
        if (activeTouches === 0) scheduleReset();
      },
      { capture: true, passive: true },
    );

  doc?.addEventListener?.(
    "gesturestart",
    (e) => {
      if (zoomed() && !inTerminal(e.target)) return;
      if (e.cancelable) e.preventDefault();
    },
    options,
  );
  doc?.addEventListener?.(
    "gesturechange",
    (e) => {
      if (
        zoomed() &&
        !inTerminal(e.target) &&
        typeof e.scale === "number" &&
        e.scale < 1
      )
        return;
      if (e.cancelable) e.preventDefault();
    },
    options,
  );
  doc?.addEventListener?.(
    "gestureend",
    (e) => {
      if (!(zoomed() && !inTerminal(e.target)) && e.cancelable) e.preventDefault();
      scheduleReset();
    },
    options,
  );
  doc?.addEventListener?.(
    "wheel",
    (e) => {
      if (!e.ctrlKey) return;
      if (zoomed() && e.deltaY > 0) return;
      if (e.cancelable) e.preventDefault();
    },
    options,
  );
  doc?.addEventListener?.("focusout", scheduleReset, true);
  globalThis.visualViewport?.addEventListener?.("resize", scheduleReset);
})();

globalThis.MkKeyboard = (() => {
  const vv = globalThis.visualViewport,
    doc = globalThis.document,
    raf =
      globalThis.requestAnimationFrame?.bind(globalThis) ||
      ((fn) => setTimeout(fn, 16)),
    listeners = new Set(),
    field = (n) =>
      !!n?.matches?.(
        "input,textarea,[contenteditable]:not([contenteditable=false])",
      ),
    FOCUS_SETTLE_MS = [60, 180, 350, 550],
    RESET_SETTLE_MS = [32, 120];
  let inset = 0,
    top = 0,
    frame = 0,
    resized = false,
    windowResized = false,
    appPinned = false,
    unpinnedHeight = 0,
    unpinnedWidth = 0,
    lastResetKey = "",
    settleTimers = [];

  const appNode = () => doc?.querySelector?.("#mobile-app") || null,
    viewportWidth = () =>
      Math.round(vv?.width || globalThis.innerWidth || 0),
    unpinApp = (app) => {
      if (!app?.style || !appPinned) return;
      app.style.top = "";
      app.style.bottom = "";
      app.style.height = "";
      app.style.paddingBottom = "";
      appPinned = false;
    },
    layoutHeight = () => {
      const app = appNode(),
        w = viewportWidth();
      if (
        windowResized ||
        !app ||
        (w && unpinnedWidth && Math.abs(w - unpinnedWidth) > 2)
      ) {
        windowResized = false;
        unpinApp(app);
        unpinnedHeight = 0;
        unpinnedWidth = 0;
      }
      let appH = 0;
      if (app) {
        if (!appPinned) {
          if (app.offsetHeight > 0) {
            appH = Math.round(app.offsetHeight) + top;
            unpinnedHeight = appH;
            unpinnedWidth = w;
          } else {
            unpinnedHeight = 0;
            unpinnedWidth = 0;
          }
        } else {
          appH = unpinnedHeight;
        }
      }
      return Math.max(
        globalThis.innerHeight || 0,
        doc?.documentElement?.clientHeight || 0,
        appH,
      );
    },
    unzoomed = () => !!vv && Math.abs((vv.scale ?? 1) - 1) <= 0.01,
    shrunk = (base = layoutHeight()) =>
      !unzoomed() ? 0 : Math.max(0, Math.round(base - vv.height)),
    occlusion = (base = layoutHeight()) =>
      !unzoomed()
        ? 0
        : Math.max(
            0,
            Math.round(base - vv.height - Math.max(0, vv.offsetTop || 0)),
          );
  const clearSettle = () => {
    for (const id of settleTimers) clearTimeout(id);
    settleTimers = [];
  };
  const settle = (delays) => {
    if (typeof setTimeout !== "function") return;
    clearSettle();
    for (const ms of delays) {
      settleTimers.push(
        setTimeout(() => {
          schedule();
        }, ms),
      );
    }
  };
  const measure = () => {
    frame = 0;
    let base = layoutHeight(),
      next = occlusion(base),
      height = shrunk(base);
    const pannedX =
        (globalThis.scrollX || 0) !== 0 || (vv?.offsetLeft || 0) !== 0,
      pannedY = (globalThis.scrollY || 0) > 0 || (vv?.offsetTop || 0) > 0,
      resetKey = `${globalThis.scrollX || 0}:${globalThis.scrollY || 0}:${Math.round(vv?.offsetLeft || 0)}:${Math.round(vv?.offsetTop || 0)}`;

    if (
      unzoomed() &&
      ((height > 0 &&
        doc?.activeElement?.closest?.(
          ".command-dock,.chat-composer,.sheet,.workspace-search,.agents-search-bar,.gate-card,.bot-group-panel,.bot-item-form,.bot-first-chat-form,.bots-redeem-form,.voice-add-row,.chat-search-bar",
        ) &&
        (pannedY || pannedX)) ||
        (height === 0 && (pannedX || (globalThis.scrollY || 0) !== 0)))
    ) {
      if (resetKey !== lastResetKey) {
        lastResetKey = resetKey;
        globalThis.scrollTo?.(0, 0);
        base = layoutHeight();
        next = occlusion(base);
        height = shrunk(base);
        if ((vv?.offsetTop || 0) > 0 || (globalThis.scrollY || 0) > 0)
          settle(RESET_SETTLE_MS);
      }
    } else if (!pannedY && !pannedX) {
      lastResetKey = "";
    }
    // iOS can keep the page panned above the keyboard, so the app follows the visual viewport.
    // Ignore <=80px viewport deltas (e.g. WebKit Bug 254868 standalone safe-area mismatch or Safari chrome)
    // so non-keyboard deltas never poison --keyboard-inset or eat bottom safe-area padding.
    const rawTop = height > 0 ? Math.max(0, Math.round(vv.offsetTop || 0)) : 0,
      keyboardOpen = next + rawTop > 80,
      effectiveNext = keyboardOpen ? next : 0,
      nextTop = keyboardOpen ? rawTop : 0,
      topChanged = nextTop !== top;
    if (topChanged) {
      top = nextTop;
      doc?.documentElement?.style.setProperty("--viewport-top", `${top}px`);
    }
    const changed = effectiveNext !== inset,
      notify = changed || topChanged || resized;
    resized = false;
    if (changed) {
      inset = effectiveNext;
      doc?.documentElement?.style.setProperty("--keyboard-inset", `${inset}px`);
    }
    if (changed || topChanged || height > 0)
      doc?.documentElement?.classList?.toggle?.(
        "keyboard-open",
        inset + top > 80,
      );
    const app = appNode();
    if (app?.style) {
      if (keyboardOpen && height > 0 && unzoomed() && vv.height > 0) {
        const vh = `${Math.max(120, Math.round(vv.height))}px`,
          vt = `${nextTop}px`;
        if (
          !appPinned ||
          app.style.height !== vh ||
          app.style.top !== vt ||
          app.style.bottom !== "auto" ||
          app.style.paddingBottom !== "0px"
        ) {
          app.style.top = vt;
          app.style.bottom = "auto";
          app.style.height = vh;
          app.style.paddingBottom = "0px";
          appPinned = true;
          void app.offsetHeight;
        }
      } else if (appPinned) {
        unpinApp(app);
        void app.offsetHeight;
      } else if (changed || topChanged) {
        void app.offsetHeight;
      }
    }

    if (notify) for (const fn of listeners) fn(inset, inset + top);
  };
  const schedule = (e) => {
    if (e?.type === "resize" || e?.type === "orientationchange") {
      resized = true;
      lastResetKey = "";
    }
    if (!frame) frame = raf(measure);
  };
  const sync = () => {
    lastResetKey = "";
    schedule();
    settle(FOCUS_SETTLE_MS);
  };
  if (vv) {
    vv.addEventListener("resize", schedule);
    vv.addEventListener("scroll", schedule);
  }
  for (const type of ["resize", "orientationchange"])
    globalThis.addEventListener?.(type, (e) => {
      windowResized = true;
      schedule(e);
      if (type === "orientationchange") settle(FOCUS_SETTLE_MS);
    });
  globalThis.addEventListener?.("scroll", schedule, { passive: true });
  for (const type of ["focusin", "focusout"])
    doc?.addEventListener?.(type, (e) => {
      lastResetKey = "";
      schedule(e);
      if (field(e?.target)) settle(FOCUS_SETTLE_MS);
    });
  for (const type of ["click", "touchend"])
    doc?.addEventListener?.(
      type,
      (e) => {
        if (
          field(e?.target) ||
          (field(doc?.activeElement) &&
            e?.target?.closest?.(".chat-composer,.command-dock"))
        )
          sync();
      },
      { passive: true },
    );
  doc?.addEventListener?.("visibilitychange", () => {
    if (doc.visibilityState === "visible") sync();
  });
  globalThis.addEventListener?.("pageshow", sync);
  if (
    shrunk() > 0 ||
    (globalThis.scrollX || 0) !== 0 ||
    (globalThis.scrollY || 0) !== 0
  )
    schedule();
  return Object.freeze({
    inset: () => inset,
    height: () => inset + top,
    sync,
    subscribe(fn) {
      listeners.add(fn);
      return () => listeners.delete(fn);
    },

    keepFocus(container, signal) {
      container?.addEventListener?.(
        "mousedown",
        (e) => {
          const b = e.target?.closest?.("button");
          if (
            b &&
            container.contains(b) &&
            field(doc?.activeElement) &&
            !field(e.target)
          )
            e.preventDefault();
        },
        { capture: true, signal },
      );
    },
  });
})();

globalThis.MkTerminalCodec = (() => {
  const C = MkCrypto,
    decoder = new TextDecoder("utf-8", { fatal: true });
  const v = (value) => {
    let n = BigInt(value),
      out = [];
    do {
      const b = Number(n & 127n);
      n >>= 7n;
      out.push(b | (n ? 128 : 0));
    } while (n);
    return Uint8Array.from(out);
  };
  const text = (s) => {
    const b = C.enc.encode(s);
    return C.concat(v(b.length), b);
  };
  const frame = (kind, body = new Uint8Array()) => {
    const h = new Uint8Array(5);
    new DataView(h.buffer).setUint32(0, body.length + 1, true);
    h[4] = kind;
    return C.concat(h, body);
  };
  function reader(bytes) {
    let at = 0;
    return {
      u() {
        let n = 0n,
          shift = 0n;
        for (let i = 0; i < 10; i++) {
          if (at >= bytes.length) throw Error("Truncated screen");
          const b = bytes[at++];
          n |= BigInt(b & 127) << shift;
          if (!(b & 128)) return n;
          shift += 7n;
        }
        throw Error("Invalid screen integer");
      },
      n(max = Number.MAX_SAFE_INTEGER) {
        if (at < bytes.length && bytes[at] < 128) {
          const n = bytes[at++];
          if (n > max) throw Error("Screen limit");
          return n;
        }
        const n = Number(this.u());
        if (!Number.isSafeInteger(n) || n > max) throw Error("Screen limit");
        return n;
      },
      byte() {
        if (at >= bytes.length) throw Error("Truncated screen");
        return bytes[at++];
      },
      bool() {
        const n = this.byte();
        if (n > 1) throw Error("Invalid boolean");
        return !!n;
      },
      text(max = 4096) {
        const n = this.n(max);
        if (at + n > bytes.length) throw Error("Truncated screen text");
        const s =
          n === 0
            ? ""
            : n === 1 && bytes[at] < 128
              ? String.fromCharCode(bytes[at])
              : decoder.decode(bytes.subarray(at, at + n));
        at += n;
        return s;
      },
      end() {
        if (at !== bytes.length) throw Error("Trailing screen data");
      },
      more() {
        return at < bytes.length;
      },
    };
  }
  function color(r) {
    switch (r.n(2)) {
      case 0:
        return null;
      case 1:
        return { index: r.byte() };
      case 2:
        return `rgb(${r.byte()},${r.byte()},${r.byte()})`;
    }
  }

  function cells(r) {
    return Array.from({ length: r.n(2048) }, () => {
      const ch = r.text(4),
        zero = Array.from({ length: r.n(8) }, () => r.text(4)).join("");
      return {
        ch,
        zero,
        text: zero ? (ch + zero).normalize("NFC") : ch,
        fg: color(r),
        bg: color(r),
        underline: color(r),
        flags: r.n(65535),
      };
    });
  }
  function update(bytes, model) {
    const r = reader(bytes);
    model.revision = r.u();
    model.seq = r.u();
    const done = r.bool(),
      dirty = new Set();
    for (let count = r.n(100000); count--; ) {
      switch (r.n(7)) {
        case 0: {
          const cols = r.n(2048),
            lines = r.n(1024);
          if (!cols || !lines) throw Error("Invalid size");
          Object.assign(model, {
            cols,
            lines,
            rows: Array.from({ length: lines }, () => []),
            cursor: { line: 0, column: 0, visible: true },
            title: "",
            cursorStyle: null,
          });
          for (let i = 0; i < lines; i++) dirty.add(i);
          break;
        }
        case 1: {
          const z = r.n(65535),
            n = (z >>> 1) ^ -(z & 1),
            k = Math.abs(n);
          if (k >= model.lines) throw Error("Invalid scroll");
          if (n > 0)
            model.rows = [
              ...model.rows.slice(k),
              ...Array.from({ length: k }, () => []),
            ];
          else
            model.rows = [
              ...Array.from({ length: k }, () => []),
              ...model.rows.slice(0, model.lines - k),
            ];
          for (let i = 0; i < model.lines; i++) dirty.add(i);
          break;
        }
        case 2: {
          const line = r.n(1023),
            row = cells(r);
          if (line >= model.lines || row.length > model.cols)
            throw Error("Invalid dirty row");
          model.rows[line] = row;
          dirty.add(line);
          break;
        }
        case 3: {
          const cursor = {
            line: r.n(1023),
            column: r.n(2047),
            visible: r.bool(),
          };
          if (cursor.line >= model.lines || cursor.column >= model.cols)
            throw Error("Invalid cursor");
          model.cursor = cursor;
          break;
        }
        case 4:
          model.title = r.text(1024);
          break;
        case 5:
          break;
        case 6:
          model.cursorStyle = { shape: r.n(2), blink: r.bool() };
          break;
        case 7:
          r.n(1023);
          for (let n = r.n(2048); n--; ) {
            r.n(2047);
            r.n(2048);
            r.text(2048);
          }
          break;
      }
    }
    if (r.more()) model.cursorExplicit = r.bool();
    return { done, dirty };
  }
  function history(bytes) {
    const r = reader(bytes),
      reply = {
        req: r.n(0xffffffff),
        total: r.n(0xffffffff),
        pages: r.n(0xffffffff),
        skip: r.n(0xffffffff),
      };
    reply.rows = Array.from({ length: r.n(1000) }, () => cells(r));
    r.end();
    return reply;
  }
  function historyView(bytes) {
    const r = reader(bytes),
      req = r.n(0xffffffff),
      view = r.u(),
      session = r.u(),
      epoch = [r.u(), r.u(), r.u()],
      status = r.n(3);
    if (r.bool()) {
      r.u();
      if (r.n(1) === 1) r.n(0xffffffff);
      r.u();
      r.u();
      for (let i = 0; i < 32; i++) r.byte();
    }
    const skip = Number(r.u()),
      total = Number(r.u()),
      complete = r.bool(),
      rows = Array.from({ length: r.n(1000) }, () => cells(r));
    return { req, view, session, epoch, status, skip, total, complete, rows };
  }
  return { v, text, frame, reader, update, history, historyView };
})();

(() => {
  "use strict";
  const T = MkTerminalCodec,
    C = MkCrypto,
    UI_KEY = "krill-mobile-ui-v1";
  const SCALES = Object.freeze([0.5, 0.75, 1, 1.25, 1.5, 2]),
    drafts = new Map(),
    modes = new Map(),
    instances = new Set(),
    uncertainInputs = new Set();
  const KEYS = Object.freeze(
    [
      ["escape", "Esc", "\x1b"],
      ["tab", "Tab", "\t"],
      ["enter", "Enter", "\r"],
      ["shiftTab", "Shift+Tab", "\x1b[Z"],
      ["space", "Space", " "],
      ["backspace", "⌫", "\x7f", true],
      ["delete", "Del", "\x1b[3~", true],
      ["arrowUp", "↑", "\x1b[A", true],
      ["arrowDown", "↓", "\x1b[B", true],
      ["arrowLeft", "←", "\x1b[D", true],
      ["arrowRight", "→", "\x1b[C", true],
      ["ctrlC", "Ctrl+C", "\x03"],
      ["ctrlD", "Ctrl+D", "\x04"],
      ["ctrlL", "Ctrl+L", "\x0c"],
      ["ctrlZ", "Ctrl+Z", "\x1a"],
      ["ctrlR", "Ctrl+R", "\x12"],
      ["ctrlA", "Ctrl+A", "\x01"],
      ["ctrlE", "Ctrl+E", "\x05"],
      ["ctrlW", "Ctrl+W", "\x17"],
      ["ctrlU", "Ctrl+U", "\x15"],
      ["home", "Home", "\x1b[H"],
      ["end", "End", "\x1b[F"],
      ["pageUp", "PgUp", "\x1b[5~", true],
      ["pageDown", "PgDn", "\x1b[6~", true],
    ].map(([id, label, bytes, repeatable = false]) =>
      Object.freeze({ id, label, bytes, repeatable }),
    ),
  );

  const DEFAULT_KEY_ORDER = Object.freeze(KEYS.map((k) => k.id));
  // Rex-style key bar: symbols on the keys, arrows live on the joystick.
  const KEY_GLYPHS = Object.freeze({
      escape: "esc",
      tab: "⇥",
      enter: "⏎",
      shiftTab: "⇤",
      space: "␣",
      delete: "⌦",
    }),
    ARROW_KEYS = new Set(["arrowUp", "arrowDown", "arrowLeft", "arrowRight"]),
    RECENT_MAX = 20,
    // Memory only: composed text can be a password typed at a prompt.
    recentInputs = [];
  let hapticSwitch = null;
  function haptic() {
    try {
      if (globalThis.navigator?.vibrate?.(8)) return;
      // iOS Safari has no vibrate API; toggling a native switch gives the system tap.
      if (!hapticSwitch && globalThis.document?.body) {
        hapticSwitch = document.createElement("label");
        hapticSwitch.className = "haptic-switch";
        hapticSwitch.setAttribute("aria-hidden", "true");
        const input = document.createElement("input");
        input.type = "checkbox";
        input.tabIndex = -1;
        input.setAttribute("switch", "");
        hapticSwitch.append(input);
        document.body.append(hapticSwitch);
      }
      hapticSwitch?.click?.();
    } catch {
      // demock: allow haptics are best-effort and must never block a key press
    }
  }

  function encodeKey(bytes, mods = false, app = false) {
    const {
      shift = false,
      alt = false,
      ctrl = false,
    } = typeof mods === "boolean" ? { shift: mods } : mods;
    const letter = /^\x1b\[([ABCDHF])$/.exec(bytes);
    if (!shift && !alt && !ctrl)
      return app && letter ? `\x1bO${letter[1]}` : bytes;
    const n = 1 + (shift ? 1 : 0) + (alt ? 2 : 0) + (ctrl ? 4 : 0),
      tilde = /^\x1b\[(\d+)~$/.exec(bytes);
    if (letter) return `\x1b[1;${n}${letter[1]}`;
    if (tilde) return `\x1b[${tilde[1]};${n}~`;
    if (bytes === "\t" && shift) return (alt ? "\x1b" : "") + "\x1b[Z";
    if (bytes === "\r" && shift) return `\x1b[13;${n}u`;
    if (bytes === "\x7f" && ctrl) return (alt ? "\x1b" : "") + "\x08";
    if (bytes === " " && ctrl) return (alt ? "\x1b" : "") + "\x00";
    return (alt ? "\x1b" : "") + bytes;
  }

  function controlChar(ch) {
    if (ch === " " || ch === "@" || ch === "2") return "\x00";
    if (ch === "?") return "\x7f";
    const code = ch.toUpperCase().charCodeAt(0);
    return ch.length === 1 && code >= 64 && code <= 95
      ? String.fromCharCode(code - 64)
      : ch;
  }
  const icons = {
    monitor: [
      ["rect", { width: "20", height: "14", x: "2", y: "3", rx: "2" }],
      ["line", { x1: "8", x2: "16", y1: "21", y2: "21" }],
      ["line", { x1: "12", x2: "12", y1: "17", y2: "21" }],
    ],
    smartphone: [
      ["rect", { width: "14", height: "20", x: "5", y: "2", rx: "2", ry: "2" }],
      ["path", { d: "M12 18h.01" }],
    ],
    keyboard: [
      ["path", { d: "M10 8h.01" }],
      ["path", { d: "M12 12h.01" }],
      ["path", { d: "M14 8h.01" }],
      ["path", { d: "M16 12h.01" }],
      ["path", { d: "M18 8h.01" }],
      ["path", { d: "M6 8h.01" }],
      ["path", { d: "M7 16h10" }],
      ["path", { d: "M8 12h.01" }],
      ["rect", { width: "20", height: "16", x: "2", y: "4", rx: "2" }],
    ],
    dismiss: [
      ["path", { d: "M 20 4 A2 2 0 0 1 22 6" }],
      ["path", { d: "M 22 6 L 22 16.41" }],
      ["path", { d: "M 7 16 L 16 16" }],
      ["path", { d: "M 9.69 4 L 20 4" }],
      ["path", { d: "M14 8h.01" }],
      ["path", { d: "M18 8h.01" }],
      ["path", { d: "m2 2 20 20" }],
      ["path", { d: "M20 20H4a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2" }],
      ["path", { d: "M6 8h.01" }],
      ["path", { d: "M8 12h.01" }],
    ],
    send: [
      ["path", { d: "m5 12 7-7 7 7" }],
      ["path", { d: "M12 19V5" }],
    ],
    photo: [
      ["rect", { width: "18", height: "18", x: "3", y: "3", rx: "2", ry: "2" }],
      ["circle", { cx: "9", cy: "9", r: "2" }],
      ["path", { d: "m21 15-3.086-3.086a2 2 0 0 0-2.828 0L6 21" }],
    ],
  };
  icons.edit = [
    [
      "path",
      {
        d: "M10 5H3M12 19H3M14 3v4M16 17v4M21 12h-9M21 19h-5M21 5h-7M8 10v4M8 12H3",
      },
    ],
  ];
  icons.paste = [
    ["path", { d: "M11 14h10" }],
    ["path", { d: "M16 4h2a2 2 0 0 1 2 2v1.344" }],
    ["path", { d: "m17 18 4-4-4-4" }],
    [
      "path",
      { d: "M8 4H6a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h12a2 2 0 0 0 1.793-1.113" },
    ],
    ["rect", { x: "8", y: "2", width: "8", height: "4", rx: "1" }],
  ];
  icons.zap = [
    [
      "path",
      {
        d: "M4 14a1 1 0 0 1-.78-1.63l9.9-10.2a.5.5 0 0 1 .86.46l-1.9 6A1 1 0 0 0 14 10h6a1 1 0 0 1 .78 1.63l-9.9 10.2a.5.5 0 0 1-.86-.46l1.9-6A1 1 0 0 0 10 14z",
      },
    ],
  ];
  icons.command = [
    [
      "path",
      {
        d: "M15 6v12a3 3 0 1 0 3-3H6a3 3 0 1 0 3 3V6a3 3 0 1 0-3 3h12a3 3 0 1 0-3-3",
      },
    ],
  ];
  icons.compose = [
    ["path", { d: "M12 3H5a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h14a2 2 0 0 0 2-2v-7" }],
    [
      "path",
      {
        d: "M18.375 2.625a1 1 0 0 1 3 3l-9.013 9.014a2 2 0 0 1-.853.505l-2.873.84a.5.5 0 0 1-.62-.62l.84-2.873a2 2 0 0 1 .506-.852z",
      },
    ],
  ];
  icons.history = [
    ["path", { d: "M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8" }],
    ["path", { d: "M3 3v5h5" }],
    ["path", { d: "M12 7v5l4 2" }],
  ];
  icons.joystick = [
    ["circle", { cx: "12", cy: "12", r: "10" }],
    ["circle", { cx: "12", cy: "12", r: "3" }],
    ["path", { d: "m10 6.5 2-2 2 2" }],
    ["path", { d: "m10 17.5 2 2 2-2" }],
    ["path", { d: "m6.5 10-2 2 2 2" }],
    ["path", { d: "m17.5 10 2 2-2 2" }],
  ];
  icons.file = [
    [
      "path",
      {
        d: "M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z",
      },
    ],
    ["path", { d: "M14 2v4a2 2 0 0 0 2 2h4" }],
  ];
  icons.direct = [
    ["path", { d: "m6 17 5-5-5-5" }],
    ["path", { d: "m13 17 5-5-5-5" }],
  ];
  const make = (tag, cls, text) => {
    const el = document.createElement(tag);
    if (cls) el.className = cls;
    if (text !== undefined) el.textContent = text;
    return el;
  };
  function icon(name) {
    const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
    for (const [k, v] of Object.entries({
      viewBox: "0 0 24 24",
      width: "16",
      height: "16",
      fill: "none",
      stroke: "currentColor",
      "stroke-width": "2",
      "stroke-linecap": "round",
      "stroke-linejoin": "round",
      "aria-hidden": "true",
    }))
      svg.setAttribute(k, v);
    for (const [tag, attrs] of icons[name]) {
      const shape = document.createElementNS(svg.namespaceURI, tag);
      for (const [key, value] of Object.entries(attrs))
        shape.setAttribute(key, value);
      svg.append(shape);
    }
    return svg;
  }
  const translate = (s) => globalThis.KrillMobile?.i18n?.t(s) || s;
  function button(cls, label, svg) {
    label = translate(label);
    const el = make("button", cls, svg ? undefined : label);
    el.type = "button";
    el.setAttribute("aria-label", label);
    el.title = label;
    if (svg) el.append(icon(svg));
    return el;
  }
  function settings() {
    try {
      const value = JSON.parse(localStorage.getItem(UI_KEY) || "{}");
      return value && typeof value === "object" && !Array.isArray(value)
        ? value
        : {};
    } catch {
      // demock: allow corrupted or inaccessible localStorage falls back to empty UI preferences
      return {};
    }
  }
  const FAMILY =
    'ui-monospace, "SF Mono", Menlo, Monaco, "Cascadia Mono", Consolas, "DejaVu Sans Mono", "Liberation Mono", "Symbols Nerd Font Mono", monospace';
  // Rex-like dark terminal (GitHub Dark ANSI on a slate base).
  const BG = "#161a22",
    FG = "#e6ecf3";
  const PALETTE = [
    "#484f58",
    "#ff7b72",
    "#3fb950",
    "#d29922",
    "#58a6ff",
    "#bc8cff",
    "#39c5cf",
    "#b1bac4",
    "#6e7681",
    "#ffa198",
    "#56d364",
    "#e3b341",
    "#79c0ff",
    "#d2a8ff",
    "#56d4dd",
    "#ffffff",
  ];
  const color = (c, fallback) => {
    if (c == null) return fallback;
    if (typeof c === "string") return c;
    const n = c.index;
    if (n < 16) return PALETTE[n];
    if (n >= 232) {
      const g = 8 + (n - 232) * 10;
      return `rgb(${g},${g},${g})`;
    }
    const k = n - 16,
      levels = [0, 95, 135, 175, 215, 255];
    return `rgb(${levels[Math.floor(k / 36)]},${levels[Math.floor(k / 6) % 6]},${levels[k % 6]})`;
  };

  const phoneLike = () =>
    !!globalThis.matchMedia?.("(pointer: coarse)")?.matches ||
    (globalThis.innerWidth || Infinity) < 600;
  const snap = (value) =>
    SCALES.reduce(
      (best, n) => (Math.abs(n - value) < Math.abs(best - value) ? n : best),
      1,
    );

  function questionMenu(rows) {
    const lines = rows.map((row) =>
        row
          .filter((c) => !(c.flags & 16))
          .map((c) => (c.flags & 256 ? " " : c.text))
          .join("")
          .replace(/^\s*[│┃]\s?/, "")
          .replace(/\s*[│┃]\s*$/, "")
          .trimEnd(),
      ),
      items = [];
    for (let y = 0; y < lines.length; y++) {
      const m =
        /^(\s*)([❯›>→])?\s*(?:(\d{1,2})[.)]\s+(\S.*)|(\[[ xX✓✔]\]|[☐☑☒])\s+(\S.*))$/.exec(
          lines[y],
        );
      if (!m) continue;
      let label = m[4] || m[6],
        box = m[5];
      const check = /^(\[[ xX✓✔]\]|[☐☑☒])\s+(\S.*)$/.exec(label);
      if (check) {
        box = check[1];
        label = check[2];
      }
      items.push({
        label,
        number: m[3] ? Number(m[3]) : null,
        focused: !!m[2],
        checked: box ? /[xX✓✔☑☒]/.test(box) : null,
        line: y,
        indent: lines[y].indexOf(label),
      });
    }

    const rule = /^[\s─━╭╮╰╯┌┐└┘┴┬┼+\-]+$/;
    const first = items.findLastIndex((item) => item.number === 1);
    if (first > 0) items.splice(0, first);
    if (
      items.length < 2 ||
      items.length > 12 ||
      items.filter((i) => i.focused).length !== 1
    )
      return null;
    const endItem = items.at(-1);
    if (items.length > 2 && items[0].checked !== null) {
      const split = items.findIndex((item) => item.checked === null);
      if (
        split >= 2 &&
        items.slice(split).every((i) => i.checked === null && !i.focused) &&
        lines
          .slice(items[split - 1].line + 1, items[split].line)
          .some((l) => l.trim() && rule.test(l))
      )
        items.splice(split);
    }
    const multiple = items.every((i) => i.checked !== null);
    if (!multiple && items.some((i) => i.checked !== null)) return null;
    if (items.some((item, i) => item.number !== null && item.number !== i + 1))
      return null;
    const hint = /(?:enter|return|↵|엔터)/i,
      action = /(?:select|confirm|submit|continue|선택|확인|제출|계속)/i;
    const last = items.at(-1),
      after = lines.slice(endItem.line + 1);
    while (
      after.length &&
      (!after[0].trim() ||
        (!rule.test(after[0]) &&
          !hint.test(after[0]) &&
          after[0].search(/\S/) >= endItem.indent))
    ) {
      const line = after.shift();
      if (line.trim() && endItem === last) last.label += " " + line.trim();
    }
    const tail = after.filter((line) => line.trim() && !rule.test(line)),
      tailText = tail.join(" ");
    if (!hint.test(tailText) || !action.test(tailText)) return null;
    if (
      tail.some(
        (line) =>
          /^\s*[$%#]\s+\S/.test(line) ||
          !/(?:enter|return|esc|escape|cancel|navigate|confirm|submit|select|continue|tab|arrow|space|ctrl\+|auto-continue|↑|↓|←|→|↵|엔터|선택|확인|제출|계속|취소|이동)/i.test(
            line,
          ),
      )
    )
      return null;
    if (!multiple && /space.*select|스페이스.*선택/i.test(tailText))
      return null;
    for (let i = 0; i < items.length - 1; i++)
      for (const line of lines.slice(items[i].line + 1, items[i + 1].line)) {
        if (!line.trim() || rule.test(line)) continue;
        if (line.search(/\S/) < items[i].indent) return null;
        items[i].label += " " + line.trim();
      }
    let contextStart = Math.max(0, items[0].line - 4);
    for (let y = items[0].line - 1; y >= Math.max(0, items[0].line - 12); y--) {
      if (lines[y].trim() && rule.test(lines[y])) {
        contextStart = y + 1;
        break;
      }
    }
    const active = items.findIndex((i) => i.focused),
      choices = items.map(({ label, checked }) => ({ label, checked })),
      context = lines.slice(contextStart, items[0].line);
    const title = context
      .map((line) => line.trim())
      .filter(
        (line) =>
          line &&
          !rule.test(line) &&
          !(contextStart < items[0].line - 4 && /^[☐☑☒✓✔]\s+\S/.test(line)),
      )
      .join("\n");
    return {
      choices,
      active,
      multiple,
      title,
      identity: JSON.stringify([context, choices.map((c) => c.label)]),
      key: JSON.stringify([context, choices, active]),
    };
  }
  // iOS freezes a hidden home-screen app, so a reply timer that ran while hidden measured the freeze,
  // not the desktop. A frozen page also fires timers late, possibly before visibilitychange on return:
  // that earns one fresh window. The callback runs only after a full window of visible, on-time waiting.
  const patient = (fn, ms) => {
    const handle = { id: 0, clear: () => clearTimeout(handle.id) };
    let late = false;
    const arm = (wait) => {
      const due = Date.now() + wait;
      handle.id = setTimeout(() => {
        if (globalThis.document?.hidden) return arm(ms);
        if (Date.now() - due > 1000 && !late) return ((late = true), arm(ms));
        fn();
      }, wait);
    };
    arm(ms);
    return handle;
  };
  class Terminal {
    constructor(root, options) {
      if (
        !root ||
        !Number.isSafeInteger(options.sessionId) ||
        options.sessionId <= 0 ||
        typeof options.connect !== "function"
      )
        throw Error("Invalid terminal mount");
      this.root = root;
      this.options = options;
      this.session = options.sessionId;
      this.stateKey = options.stateKey ?? this.session;
      this.generation = 1;
      this.inputGeneration = 1;
      this.disposed = false;
      this.visible = options.visible !== false;
      this.questionActive = !!options.questionActive;
      this.questionListeners = new Set();
      this.abort = new AbortController();
      this.model = {
        cols: 80,
        lines: 24,
        rows: [],
        cursor: { visible: false },
      };
      this.fit = false;
      this.ready = false;
      this.stick = true;
      this.autoFit = options.preferences?.fitToPhone ?? phoneLike();
      this.fontScale = snap(Number(options.preferences?.textScale) || 1);
      this.dirty = new Set();
      this.full = true;
      this.inputId = 0;
      this.historyId = 0;
      this.historyVersion = 0;
      this.historyViewSupported = false;
      this.resyncErrors = 0;
      this.lastScrollTop = 0;
      this.programmaticScroll = false;
      this.programmaticScrollTarget = null;
      this.programmaticScrollUntil = 0;
      this.pan = null;
      this.pinch = null;
      this.pinchTimer = null;
      this.pendingInputs = new Map();
      this.pendingRoles = [];
      this.deferredKeys = [];
      this.phase = "connecting";
      this.held = "";
      this.compositionTimer = null;
      this.previewPending = false;
      this.alt = false;
      this.modeEpoch = 0;
      this.root.dataset.alt = "false";
      this.contextBlocked = uncertainInputs.has(this.stateKey);
      const stored = settings().terminalInputModes?.[this.stateKey],
        initial =
          options.preferences?.inputMode || modes.get(this.stateKey) || stored;
      this.inputMode = initial === "buffered" ? "buffered" : "direct";
      modes.set(this.stateKey, this.inputMode);
      this.build();
      this.resetHistory();
      this.bindInput();
      this.bindViewport();
      this.setFontScale(this.fontScale, false);
      this.updateMode();
      this.status("connecting", "Connecting…");
      this.routeUnsubscribe = options.onRouteChange?.(() => {
        this.reconnect();
      });
      this.open();
    }
    listen(el, event, fn, extra = {}) {
      el.addEventListener(event, fn, { ...extra, signal: this.abort.signal });
    }
    guard(action) {
      const generation = this.generation;
      const fail = (e) => {
        if (this.disposed || generation !== this.generation) return;
        if (e?.disconnected) {
          if (!["disconnected", "ended", "denied"].includes(this.phase))
            this.disconnect("disconnected", "Disconnected");
          return;
        }
        this.error(e);
      };
      try {
        Promise.resolve(action()).catch(fail);
      } catch (e) {
        fail(e);
      }
    }
    status(phase, message, error) {
      if (this.disposed) return;
      const waiting = phase === "ready" && this.inputWaiting;
      message = translate(
        waiting ? "Waiting for input confirmation…" : message,
      );
      this.phase = phase;
      this.root.dataset.phase = waiting ? "input-pending" : phase;
      this.root.dataset.contextBlocked = String(!!this.contextBlocked);
      this.updateLiveInput();
      this.syncQuestion();
      if (
        this.lastStatusPhase === phase &&
        this.lastStatusMessage === message &&
        !error
      )
        return;
      this.lastStatusPhase = error ? null : phase;
      this.lastStatusMessage = error ? null : message;
      this.statusEl.textContent = message;
      this.statusEl.setAttribute("role", error ? "alert" : "status");
      this.options.onStatus?.({
        phase,
        message,
        error,
        fit: this.fit,
        inputMode: this.inputMode,
        fontScale: this.fontScale,
        typing: !!this.wasTyping,
      });
    }
    error(e) {
      this.status("error", e.message || String(e), e);
    }
    build() {
      this.root.classList.add("terminal-mount");
      this.frame = make("div", "terminal-frame");
      this.port = make("div", "terminal-scroll");
      this.port.tabIndex = 0;
      this.historyElement = make("pre", "terminal-history");
      this.canvas = make("canvas", "terminal-grid");
      this.canvas.setAttribute("role", "img");

      this.textLayer = make("pre", "terminal-text");
      this.textLayer.setAttribute("aria-hidden", "true");
      this.ctx = this.canvas.getContext("2d");
      this.statusElement = this.statusEl = make("div", "terminal-status");
      this.statusEl.dataset.testid = "terminal-status";
      this.recoverButton = button("ghost small", "Resume input");
      this.recoverButton.hidden = true;
      this.listen(this.recoverButton, "click", () => {
        if (!this.ready || !this.isVisible()) return;
        this.contextBlocked = false;
        uncertainInputs.delete(this.stateKey);
        this.recoverButton.hidden = true;
        this.status("ready", `${this.model.cols} × ${this.model.lines}`);
        this.focus();
      });

      const controls = (this.historyControls = make(
        "div",
        "terminal-history-controls",
      ));
      this.historyButton = button("load-history", "Load earlier output");
      this.historyStatus = make("span", "history-status");
      this.historyStatus.setAttribute("role", "status");
      controls.append(this.historyButton, this.historyStatus);
      this.port.append(
        controls,
        this.historyElement,
        this.canvas,
        this.textLayer,
      );
      this.listen(globalThis.document || globalThis, "selectionchange", () => {
        if (this.textStale || this.textRows?.size) this.syncText(new Set());
      });
      this.latestButton = button("terminal-latest", "Latest output");
      this.latestButton.hidden = true;
      this.listen(this.latestButton, "pointerdown", (e) => e.preventDefault());
      this.listen(this.latestButton, "click", () => this.returnToLive());
      this.preedit = make("span", "terminal-preedit");
      this.preedit.hidden = true;
      this.preedit.setAttribute("aria-hidden", "true");
      this.frame.append(
        this.port,
        this.latestButton,
        this.statusEl,
        this.recoverButton,
        this.preedit,
      );
      this.dock = make("footer", "command-dock");
      // session.js parks the tab pill here on phones, right above the key bar.
      this.dockSlot = make("div", "dock-slot");
      const accessory = (this.accessory = make("div", "accessory-row"));
      const lead = make("div", "key-group key-lead"),
        trail = make("div", "key-group key-trail");
      const keybar = make("div", "keybar key-group");
      keybar.setAttribute("role", "toolbar");
      keybar.setAttribute("aria-label", translate("Terminal keys"));
      this.menu = make("div", "key-menu");
      this.menu.setAttribute("role", "menu");
      this.menu.hidden = true;
      this.menuButton = button(
        "accessory-key menu-toggle",
        "Terminal menu",
        "command",
      );
      this.directButton = button(
        "accessory-key direct-toggle",
        "Compose input",
        "compose",
      );
      this.recentButton = button(
        "accessory-key recent-input",
        "Recent input",
        "history",
      );
      for (const b of [this.menuButton, this.recentButton]) {
        b.setAttribute("aria-haspopup", "menu");
        b.setAttribute("aria-expanded", "false");
      }
      lead.append(this.menuButton, this.directButton);
      this.shiftButton = button("accessory-key shift-toggle", "Shift");
      this.shiftButton.textContent = "⇧";
      this.shiftButton.dataset.keyId = "shift";
      this.shiftButton.dataset.testid = "terminal-key-shift";
      this.shiftButton.setAttribute("aria-pressed", "false");

      this.modifierButtons = { shift: this.shiftButton };
      for (const [name, label, glyph] of [
        ["ctrl", "Ctrl", "⌃"],
        ["alt", "Alt", "⌥"],
      ]) {
        const b = (this.modifierButtons[name] = button(
          `accessory-key ${name}-toggle`,
          label,
        ));
        b.textContent = glyph;
        b.dataset.keyId = name;
        b.dataset.testid = `terminal-key-${name}`;
        b.setAttribute("aria-pressed", "false");
        this.listen(b, "pointerdown", (e) => {
          e.preventDefault();
          haptic();
        });
        this.listen(b, "click", () => this.toggleModifier(name));
      }

      const ordered = this.options.preferences?.orderedKeyIds || [],
        visible = this.options.preferences?.visibleKeyIds;
      const ids = [...new Set([...ordered, ...DEFAULT_KEY_ORDER])],
        keys = [];
      for (const id of ids) {
        const key = KEYS.find((k) => k.id === id);
        if (!key || (visible && !visible.includes(id))) continue;
        // The joystick sends arrows; keep them on the bar only when chosen explicitly.
        if (!visible && ARROW_KEYS.has(id)) continue;
        const b = button("accessory-key", key.label);
        if (KEY_GLYPHS[id]) b.textContent = KEY_GLYPHS[id];
        b.dataset.keyId = id;
        b.dataset.testid = `terminal-key-${id}`;
        keys.push(b);
        this.bindKey(b, key);
      }

      const menuItem = (cls, label, svg) => {
        const b = button(`key-menu-item ${cls}`, label);
        b.prepend(icon(svg));
        b.setAttribute("role", "menuitem");
        return b;
      };
      this.pasteButton = menuItem("paste-key", "Paste", "paste");
      this.pasteButton.dataset.testid = "terminal-paste";
      this.fitButton = menuItem("display-mode", "Fit to Phone", "monitor");
      this.fitButton.dataset.testid = "terminal-display-mode";
      this.fitButton.setAttribute("aria-pressed", "false");
      this.menuItems = [this.pasteButton, this.fitButton];
      keybar.append(
        this.recentButton,
        this.modifierButtons.ctrl,
        this.modifierButtons.alt,
        this.shiftButton,
        ...keys,
      );
      this.joystick = button("accessory-key joystick", "Arrow keys", "joystick");
      this.joystick.dataset.testid = "terminal-joystick";
      this.bindJoystick(this.joystick);

      this.live = button(
        "accessory-key show-keyboard live-focus-target",
        "Show keyboard",
        "keyboard",
      );
      this.live.append(icon("dismiss"));
      const liveCopy = make("span", "live-input-copy");
      this.liveTitle = make("strong", undefined, translate("Live input"));
      this.liveSubtitle = make(
        "small",
        undefined,
        translate("Tap to show keyboard"),
      );
      this.liveSubtitle.setAttribute("aria-live", "polite");
      liveCopy.append(this.liveTitle, this.liveSubtitle);
      this.live.append(liveCopy);
      trail.append(this.joystick, this.live);
      accessory.append(lead, keybar, trail);
      const inputRow = (this.inputRow = make("div", "input-row"));
      this.capture = make("textarea", "live-capture");
      this.capture.rows = 1;
      this.capture.tabIndex = -1;
      this.capture.setAttribute(
        "aria-label",
        translate("Terminal direct input"),
      );
      this.capture.setAttribute("autocapitalize", "none");
      this.capture.setAttribute("autocorrect", "off");
      this.capture.setAttribute("autocomplete", "off");
      this.capture.spellcheck = false;
      this.form = make("form", "buffered-command");
      this.command = make("textarea", "command-input");
      this.command.rows = 1;
      this.command.placeholder = translate("Type a command…");
      this.command.setAttribute("aria-label", translate("Command"));
      this.command.setAttribute("enterkeyhint", "enter");
      this.command.autocomplete = "off";
      this.command.setAttribute("autocapitalize", "none");
      this.command.spellcheck = false;
      this.command.value = drafts.get(this.stateKey) || "";
      this.sendButton = button("command-send", "Send command", "send");
      this.sendButton.type = "submit";
      this.form.append(this.command, this.sendButton);
      inputRow.append(this.form);
      if (this.options.onPhoto || this.options.onFile) {
        const hasFile = typeof this.options.onFile === "function";
        const photo = (this.photo = button(
            "photo-attach",
            hasFile ? "Attach photo or file" : "Attach photo",
            "photo",
          )),
          images = make("input", "photo-picker"),
          files = make("input", "file-picker");
        images.type = files.type = "file";
        images.accept = "image/*";
        files.accept = hasFile ? "" : "image/*";
        images.setAttribute("aria-label", translate("Choose photo"));
        files.setAttribute(
          "aria-label",
          translate(hasFile ? "Choose file" : "Choose image file"),
        );
        images.hidden = files.hidden = true;
        accessory.append(images, files);
        const pick = (picker) => {
          picker.value = "";
          (globalThis.KrillMobile?.updates?.pickFile || ((p) => p.click()))(
            picker,
          );
        };
        const insertPhoto = menuItem("insert-photo", "Insert photo", "photo");
        this.listen(insertPhoto, "click", () => pick(images));
        this.menuItems.push(insertPhoto);
        if (hasFile) {
          const insertFile = menuItem("insert-file", "Insert file", "file");
          this.listen(insertFile, "click", () => pick(files));
          this.menuItems.push(insertFile);
        }
        let held = false,
          timer;
        this.listen(photo, "pointerdown", () => {
          held = false;
          clearTimeout(timer);
          timer = setTimeout(() => {
            held = true;
          }, 350);
        });
        this.listen(photo, "pointerup", () => clearTimeout(timer));
        for (const event of ["pointercancel", "pointerleave"])
          this.listen(photo, event, () => {
            clearTimeout(timer);
            held = false;
          });
        this.listen(photo, "contextmenu", (e) => {
          if (held) e.preventDefault();
        });
        this.listen(photo, "click", () => {
          clearTimeout(timer);
          const picker = held ? files : images;
          held = false;
          pick(picker);
        });
        this.listen(this.abort.signal, "abort", () => clearTimeout(timer));
        const isImageFile = (file) => {
          const type = String(file?.type || "").toLowerCase(),
            name = String(file?.name || "");
          return Boolean(
            type.startsWith("image/") ||
              ((!type || type === "application/octet-stream") &&
                (!name ||
                  /\.(?:jpe?g|png|gif|webp|heic|heif|avif|bmp)$/i.test(name))),
          );
        };
        for (const picker of [images, files])
          this.listen(picker, "change", () => {
            const file = picker.files?.[0];
            if (file) {
              this.guard(() =>
                hasFile && !isImageFile(file)
                  ? this.options.onFile(file)
                  : this.options.onPhoto
                  ? this.options.onPhoto(file)
                  : this.options.onFile(file),
              );
            }
            picker.value = "";
          });
      }
      if (this.options.onEditKeys) {
        const edit = menuItem("edit-keys", "Edit terminal keys", "edit");
        this.menuItems.push(edit);
        this.listen(edit, "click", () => this.options.onEditKeys());
      }
      this.question = make("section", "terminal-question");
      this.question.hidden = true;
      this.question.setAttribute("aria-label", translate("Choose an answer"));
      this.question.dataset.testid = "terminal-question";
      accessory.append(this.capture);
      // Closed, the menu still holds the ⌘ items so their state stays current.
      this.menu.append(...this.menuItems);
      this.dock.append(
        this.question,
        this.menu,
        this.dockSlot,
        accessory,
        inputRow,
      );
      this.listen(this.menuButton, "click", () =>
        this.openMenu(this.menuButton, this.menuItems),
      );
      this.listen(this.recentButton, "click", () =>
        this.openMenu(this.recentButton, this.recentItems()),
      );
      this.listen(this.menu, "click", (e) => {
        if (e.target?.closest?.(".key-menu-item") !== null) this.closeMenu();
      });
      this.listen(globalThis.document || globalThis, "pointerdown", (e) => {
        if (
          !this.menu.hidden &&
          !e.target?.closest?.(".key-menu,.menu-toggle,.recent-input")
        )
          this.closeMenu();
      });
      this.root.append(this.frame, this.dock);
      this.listen(this.historyButton, "click", () =>
        this.guard(() => this.loadHistory()),
      );
      this.listen(
        this.port,
        "scroll",
        () => {
          if (!this.isVisible()) return;
          // 맨 아래에서는 화면 위 틈으로 스크롤백 끝줄이 비친다. 그 줄은 위로 스크롤해야 갱신되어 옛 내용이 남는다.
          const bottom = this.atBottom(2);
          const top = this.port.scrollTop;
          this.lastScrollLeft = this.port.scrollLeft || 0;
          if (
            this.programmaticScroll ||
            (this.programmaticScrollTarget !== null &&
              this.now() <= this.programmaticScrollUntil &&
              Math.abs(top - this.programmaticScrollTarget) <= 2)
          ) {
            this.programmaticScrollTarget = null;
            this.programmaticScrollUntil = 0;
            this.lastScrollTop = top;
            this.root.dataset.liveBottom = String(this.stick && bottom);
            return;
          }
          if (this.programmaticScrollTarget !== null) {
            this.programmaticScrollTarget = null;
            this.programmaticScrollUntil = 0;
          }
          const delta = top - this.lastScrollTop,
            up = delta < -0.5 && !this.alt,
            down = delta > 0.5,
            refresh =
              up &&
              this.stick &&
              this.historyLoadedVersion !== this.historyVersion;
          if (down && !this.alt && this.historyWindowed) {
            this.lastScrollTop = top;
            this.root.dataset.liveBottom = "false";
            if (this.historyViewActive || this.historyViewSupported) {
              if (
                this.port.scrollHeight - top - this.port.clientHeight <
                this.historyThreshold()
              )
                this.guard(() => this.loadNewerHistory());
              this.syncLatest();
              this.syncQuestion();
              return;
            }
            if (this.nearWindowBottom()) {
              this.returnToLive();
              return;
            }
          }
          const now = this.now(),
            elapsed = now - (this.historyScrollAt ?? now);
          this.historyVelocity =
            up && elapsed > 0 ? -delta / elapsed : 0;
          this.historyScrollAt = now;
          this.lastScrollTop = top;
          if (this.stick || down) this.stick = bottom;
          this.root.dataset.liveBottom = String(this.stick && bottom);
          this.syncLatest();
          this.syncQuestion();
          if (refresh || (up && top < this.historyThreshold()))
            this.guard(() => this.loadHistory(false, refresh));
        },
        { passive: true },
      );
      for (const b of [
        this.live,
        this.directButton,
        this.menuButton,
        this.recentButton,
        this.joystick,
        this.pasteButton,
        this.fitButton,
        this.shiftButton,
        this.historyButton,
      ])
        this.listen(b, "pointerdown", (e) => e.preventDefault());
      this.listen(this.pasteButton, "click", () => this.pasteClipboard());
      this.listen(this.fitButton, "click", () =>
        this.guard(() => this.fitToPhone()),
      );
      this.listen(this.shiftButton, "pointerdown", haptic);
      this.listen(this.shiftButton, "click", () => this.toggleShift());
      this.listen(this.directButton, "click", () =>
        this.setInputMode(this.inputMode === "direct" ? "buffered" : "direct"),
      );
      this.listen(this.live, "click", () => {
        if (this.hasKeyboardFocus()) {
          this.capture.blur();
          this.command.blur();
        } else this.focus();
      });

      this.listen(
        this.port,
        "wheel",
        (e) => {
          if (
            Math.abs(e.deltaY) >= Math.abs(e.deltaX) &&
            e.deltaY &&
            this.wheelRemote(e)
          ) {
            e.preventDefault();
            return;
          }
          if (e.deltaY > 0 && this.historyWindowed) {
            if (this.historyViewActive || this.historyViewSupported) {
              if (
                this.port.scrollHeight -
                  this.port.scrollTop -
                  this.port.clientHeight <
                this.historyThreshold()
              )
                this.guard(() => this.loadNewerHistory());
              return;
            }
            if (this.nearWindowBottom()) {
              this.returnToLive();
              return;
            }
          }
          if (
            !this.alt &&
            e.deltaY < 0 &&
            ((this.atBottom() &&
              this.historyLoadedVersion !== this.historyVersion) ||
              this.port.scrollTop < this.historyThreshold())
          )
            this.guard(() =>
              this.loadHistory(
                false,
                this.atBottom() &&
                  this.historyLoadedVersion !== this.historyVersion,
              ),
            );
          if (!this.fit && Math.abs(e.deltaX) > Math.abs(e.deltaY)) {
            e.preventDefault();
            this.port.scrollLeft += e.deltaX;
            this.lastScrollLeft = this.port.scrollLeft || 0;
          }
        },
        { passive: false },
      );
      // Touch taps keep the software keyboard closed; a mouse click is a PC
      // user who expects to type right away.
      let mouseDown = false;
      this.listen(this.port, "pointerdown", (e) => {
        mouseDown = e.pointerType === "mouse" && e.button === 0;
      });
      this.listen(this.port, "click", (e) => {
        if (
          mouseDown &&
          !e.target.closest?.("button") &&
          globalThis.getSelection?.()?.isCollapsed !== false
        )
          this.focus();
      });
      const distance = (touches) =>
        Math.hypot(
          (touches[0].clientX ?? touches[0].x ?? 0) -
            (touches[1].clientX ?? touches[1].x ?? 0),
          (touches[0].clientY ?? touches[0].y ?? 0) -
            (touches[1].clientY ?? touches[1].y ?? 0),
        );
      const midpoint = (touches) => {
        const r = this.port.getBoundingClientRect?.() || { left: 0, top: 0 };
        return {
          x:
            ((touches[0].clientX ?? touches[0].x ?? 0) +
              (touches[1].clientX ?? touches[1].x ?? 0)) /
              2 -
            (r.left || 0),
          y:
            ((touches[0].clientY ?? touches[0].y ?? 0) +
              (touches[1].clientY ?? touches[1].y ?? 0)) /
              2 -
            (r.top || 0),
        };
      };
      this.listen(
        this.port,
        "touchstart",
        (e) => {
          this.stopMomentum();
          const t = e.touches[0];
          if (this.pinch && e.touches.length === 1) this.clearPinch();
          this.pan =
            e.touches.length === 1
              ? {
                  x: t.clientX,
                  y: t.clientY,
                  left: this.port.scrollLeft,
                  axis: null,
                  touch: true,
                  live: this.atBottom(),
                  tui: this.canReport() && this.ownsLive(t),
                  unscrollable:
                    this.port.scrollHeight > 0 &&
                    this.port.clientHeight > 0 &&
                    this.port.scrollHeight <= this.port.clientHeight,
                  lastY: t.clientY,
                  rem: 0,
                  dir: 0,
                  samples: [{ t: this.now(), x: t.clientX, y: t.clientY }],
                }
              : null;
          this.touching = !!this.pan;
          if (e.touches.length === 2) {
            this.clearPinch();
            const mid = midpoint(e.touches);
            this.pinch = {
              distance: distance(e.touches),
              scale: this.fontScale,
              midX: mid.x,
              midY: mid.y,
            };
            this.previewScale = this.fontScale;
            this.pinching = true;
          }
        },
        { passive: true },
      );
      this.listen(
        this.port,
        "touchmove",
        (e) => {
          const pan = this.pan,
            pinch = this.pinch;
          if (pinch && e.touches.length === 2) {
            if (e.cancelable) e.preventDefault();
            const d = distance(e.touches);
            if (!(pinch.distance > 0)) {
              if (d > 0) pinch.distance = d;
              return;
            }
            if (!(d > 0)) return;
            const mid = midpoint(e.touches);
            pinch.midX = mid.x;
            pinch.midY = mid.y;
            this.previewScale = Math.max(
              0.5,
              Math.min(2, (pinch.scale * d) / pinch.distance),
            );
            for (const el of [this.canvas, this.textLayer]) {
              el.style.transformOrigin = "top left";
              el.style.transform = `scale(${this.previewScale / this.fontScale})`;
            }
            return;
          }
          if (!pan || e.touches.length !== 1) return;
          const p = e.touches[0],
            dx = p.clientX - pan.x,
            dy = p.clientY - pan.y,
            stepY = p.clientY - pan.lastY,
            now = this.now();
          pan.samples.push({ t: now, x: p.clientX, y: p.clientY });
          pan.samples = pan.samples.filter((s) => now - s.t <= 80);

          if (
            !pan.axis &&
            pan.tui &&
            this.canReport() &&
            this.remoteRoute() &&
            e.cancelable
          )
            e.preventDefault();

          if (!pan.axis && Math.hypot(dx, dy) > 6) {
            pan.axis = this.lockAxis(dx, dy);
            if (pan.axis === "y" && pan.tui && this.canReport()) {
              pan.route = this.claimRoute();
              pan.epoch = this.modeEpoch;
            }
          }
          if (pan.route && pan.epoch !== this.modeEpoch) pan.axis = "done";
          if (pan.axis === "x") {
            if (e.cancelable) e.preventDefault();
            this.port.scrollLeft = pan.left - dx;
            this.lastScrollLeft = this.port.scrollLeft || 0;
          } else if (pan.axis === "y" && pan.route) {
            const d = p.clientY - pan.lastY;
            pan.lastY = p.clientY;
            pan.point = p;
            pan.reported = this.remoteScroll(d, p, pan) === true;
            if (pan.reported && e.cancelable) e.preventDefault();
          } else if (pan.axis === "y") {
            pan.lastY = p.clientY;
            if (
              ((pan.unscrollable && !this.alt) ||
                (this.alt && this.fit && this.historyElement.hidden)) &&
              this.port.scrollHeight > this.port.clientHeight
            ) {
              if (e.cancelable) e.preventDefault();
              this.setScrollTop(
                Math.max(
                  0,
                  Math.min(
                    this.port.scrollHeight - this.port.clientHeight,
                    (this.port.scrollTop || 0) - stepY,
                  ),
                ),
              );
            }
            if (dy < -6 && !pan.pulled && this.historyWindowed) {
              if (this.historyViewActive || this.historyViewSupported) {
                if (
                  this.port.scrollHeight -
                    this.port.scrollTop -
                    this.port.clientHeight <
                  this.historyThreshold()
                ) {
                  pan.pulled = true;
                  this.guard(() => this.loadNewerHistory());
                }
              } else if (this.nearWindowBottom()) {
                pan.pulled = true;
                this.returnToLive();
              }
            } else if (
              dy > 6 &&
              !pan.pulled &&
              this.canScrollHistory(pan.live)
            ) {
              const stale =
                  pan.live &&
                  this.historyLoadedVersion !== this.historyVersion,
                needInitial = !this.historyRows.length && !this.historyEnd,
                nearTop = this.port.scrollTop < this.historyThreshold();
              if (stale || needInitial || nearTop) {
                pan.pulled = true;
                this.stick = false;
                this.root.dataset.liveBottom = "false";
                this.latestButton.hidden = false;
                this.guard(() => this.loadHistory(false, stale));
              }
            }
          }
        },
        { passive: false },
      );
      const finish = (e) => {
        const g = this.pan,
          pinch = this.pinch;
        this.pan = null;
        this.touching = (e?.touches?.length || 0) > 0;
        if (g && e?.type === "touchend") this.fling(g);
        this.flushText();
        if (!pinch) return;
        if (e?.type !== "touchend") {
          this.clearPinch();
          return;
        }
        const { scale: prevScale, midX, midY } = pinch,
          left = this.port.scrollLeft,
          top = this.port.scrollTop;
        this.pinch = null;
        this.canvas.style.transform = this.textLayer.style.transform = "";
        this.setFontScale(this.previewScale || this.fontScale);
        const ratio = prevScale > 0 ? this.fontScale / prevScale : 1;
        if (Number.isFinite(ratio) && ratio > 0 && ratio !== 1) {
          if (!this.fit) {
            this.port.scrollLeft = Math.max(0, (left + midX) * ratio - midX);
            this.lastScrollLeft = this.port.scrollLeft || 0;
          } else this.port.scrollLeft = this.lastScrollLeft = 0;
          this.setScrollTop(Math.max(0, (top + midY) * ratio - midY));
          this.stick = false;
          this.root.dataset.liveBottom = "false";
          this.syncLatest();
        }
        clearTimeout(this.pinchTimer);
        this.pinchTimer = setTimeout(() => {
          this.pinchTimer = null;
          this.pinching = false;
        }, 0);
      };
      this.listen(this.port, "touchend", finish);
      this.listen(this.port, "touchcancel", finish);
    }
    questionEnabled(external = false) {
      return (
        this.ready &&
        this.screenComplete &&
        !this.disposed &&
        !this.retired &&
        this.inputActive !== false &&
        (external
          ? (this.questionActive || this.isVisible()) &&
            globalThis.document?.visibilityState !== "hidden"
          : this.isVisible()) &&
        !this.contextBlocked &&
        !this.pasteReview &&
        !this.composing &&
        !this.bufferedComposing &&
        !this.pendingInputs.size &&
        !this.questionPending &&
        (external || (!this.historyWindowed && this.stick))
      );
    }
    syncQuestion() {
      if (!this.question) return;
      const menu =
        this.ready && this.screenComplete
          ? questionMenu(this.model.rows)
          : null;
      this.liveQuestion = menu;
      this.publishQuestion();
      if (!menu) {
        if (this.screenComplete) this.questionSentKey = null;
        this.question.hidden = true;
        return;
      }
      if (this.options.onQuestionOpen) {
        this.question.hidden =
          !this.isVisible() ||
          this.inputActive === false ||
          !this.ready ||
          !!this.pasteReview;
        if (!this.questionSummary) {
          const card = make("div", "terminal-question-summary"),
            title = make("strong", "question-label"),
            hint = make("small", "muted"),
            open = button("secondary question-open", "Answer question");
          open.addEventListener("click", () => this.options.onQuestionOpen());
          card.append(title, hint, open);
          this.question.replaceChildren(card);
          this.questionSummary = { title, hint, open };
        }
        const { title, hint, open } = this.questionSummary;
        title.textContent = menu.title || translate("Choose an answer");
        hint.textContent = translate(
          menu.multiple ? "Select answers, then submit" : "Choose an answer",
        );
        open.disabled =
          !this.questionEnabled(true) ||
          this.questionSentKey === menu.key ||
          !!this.replyPending;
        return;
      }
      const hidden =
          !this.isVisible() ||
          this.inputActive === false ||
          this.historyWindowed ||
          !this.stick ||
          this.contextBlocked ||
          !!this.pasteReview ||
          !this.ready,
        visibilityChanged = this.question.hidden !== hidden;
      this.question.hidden = hidden;
      const renderKey = JSON.stringify([
        menu.key,
        this.inputGeneration,
        this.modeEpoch,
      ]);
      const layoutChanged =
        visibilityChanged || renderKey !== this.questionRenderKey;
      if (renderKey !== this.questionRenderKey) {
        this.questionRenderKey = renderKey;
        const generation = this.inputGeneration,
          epoch = this.modeEpoch,
          nodes = [
            make(
              "small",
              "question-label",
              translate(
                menu.multiple
                  ? "Select answers, then submit"
                  : "Choose an answer",
              ),
            ),
          ];
        const add = (label, index, checked) => {
          const b = make("button", "question-choice", label);
          b.type = "button";
          b.setAttribute("aria-label", label);
          b.title = label;
          b.dataset.testid =
            index === null ? "question-submit" : `question-choice-${index + 1}`;
          if (checked !== null) {
            b.setAttribute("role", "checkbox");
            b.setAttribute("aria-checked", String(checked));
            b.prepend(make("span", "question-check", checked ? "☑" : "☐"));
          }
          b.addEventListener("pointerdown", (e) => e.preventDefault());
          b.addEventListener("click", () =>
            this.guard(() =>
              this.answerQuestion(menu.key, index, generation, epoch),
            ),
          );
          nodes.push(b);
        };
        menu.choices.forEach((choice, index) =>
          add(choice.label, index, choice.checked),
        );
        if (menu.multiple) add(translate("Submit answers"), null, null);
        this.question.replaceChildren(...nodes);
      }
      const disabled =
        !this.questionEnabled() || this.questionSentKey === menu.key;
      for (const b of this.question.children)
        if (b.tagName.toLowerCase() === "button") b.disabled = disabled;

      if (layoutChanged && this.stick)
        this.setScrollTop(this.port.scrollHeight);
    }
    getQuestion() {
      const menu =
        this.ready && this.screenComplete && !this.disposed && !this.retired
          ? questionMenu(this.model.rows)
          : null;
      if (!menu) return null;
      return {
        ...menu,
        token: JSON.stringify([
          this.generation,
          this.inputGeneration,
          this.modeEpoch,
          menu.key,
        ]),
        enabled:
          this.questionEnabled(true) &&
          this.questionSentKey !== menu.key &&
          !this.replyPending,
      };
    }
    publishQuestion() {
      let snapshot = this.getQuestion();
      if (!this.screenComplete && this.ready && this.lastQuestion)
        snapshot = { ...this.lastQuestion, enabled: false };
      else this.lastQuestion = snapshot;
      const settled = !!(this.ready && this.screenComplete && !snapshot),
        key = JSON.stringify([snapshot, settled]);
      if (key === this.publishedQuestion) return;
      this.publishedQuestion = key;
      this.options.onQuestion?.(snapshot, { settled });
      for (const listener of this.questionListeners) listener(snapshot);
    }
    setQuestionActive(active) {
      if (this.questionActive === !!active) return;
      this.questionActive = !!active;
      this.invalidateInput();
    }
    async replyQuestion(token, selected) {
      const initial = this.getQuestion();
      if (!initial?.enabled || initial.token !== token || this.replyPending)
        throw Error(
          translate(
            "The question changed. Review the current question before sending.",
          ),
        );
      if (
        !Array.isArray(selected) ||
        (!initial.multiple && !selected.length) ||
        new Set(selected).size !== selected.length ||
        selected.some((i) => !Number.isInteger(i) || !initial.choices[i]) ||
        (!initial.multiple && selected.length !== 1)
      )
        throw Error(translate("Choose an answer"));
      const generation = this.inputGeneration,
        epoch = this.modeEpoch,
        identity = initial.identity;
      this.replyPending = true;
      this.syncQuestion();
      const current = () => {
        const menu = this.getQuestion();
        if (
          !menu ||
          menu.identity !== identity ||
          generation !== this.inputGeneration ||
          epoch !== this.modeEpoch ||
          !this.questionEnabled(true)
        )
          throw Error(
            translate(
              "The question changed. Review the current question before sending.",
            ),
          );
        return menu;
      };
      try {
        if (!initial.multiple) {
          const menu = current();
          await this.answerQuestion(
            menu.key,
            selected[0],
            generation,
            epoch,
            true,
          );
          return;
        }
        // Each checkbox change is acknowledged AND observed in a complete screen before the next key.
        for (let count = 0; count < initial.choices.length; count++) {
          const menu = current(),
            index = menu.choices.findIndex(
              (choice, i) => choice.checked !== selected.includes(i),
            );
          if (index < 0) break;
          let timer, listener;
          const changed = new Promise((resolve, reject) => {
            listener = (next) => {
              if (
                !this.screenComplete &&
                this.ready &&
                generation === this.inputGeneration &&
                epoch === this.modeEpoch
              )
                return;
              if (
                !next ||
                next.identity !== identity ||
                generation !== this.inputGeneration ||
                epoch !== this.modeEpoch
              ) {
                reject(
                  Error(
                    translate(
                      "The question changed. Review the current question before sending.",
                    ),
                  ),
                );
                return;
              }
              if (
                next.key !== menu.key &&
                next.choices[index]?.checked === selected.includes(index)
              )
                resolve();
            };
            this.questionListeners.add(listener);
            timer = setTimeout(
              () =>
                reject(
                  Error(
                    translate(
                      "Could not confirm the selection. Check the current question in Term.",
                    ),
                  ),
                ),
              3000,
            );
          });
          // Attach rejection handling before sending: the frame or disconnect can arrive before the input ACK.
          const observed = changed.then(
            () => null,
            (error) => error,
          );
          try {
            await this.answerQuestion(menu.key, index, generation, epoch, true);
            const error = await observed;
            if (error) throw error;
          } finally {
            clearTimeout(timer);
            this.questionListeners.delete(listener);
          }
        }
        const menu = current();
        if (
          menu.choices.some(
            (choice, i) => choice.checked !== selected.includes(i),
          )
        )
          throw Error(
            translate(
              "Could not confirm the selection. Check the current question in Term.",
            ),
          );
        await this.answerQuestion(menu.key, null, generation, epoch, true);
      } finally {
        this.replyPending = false;
        this.syncQuestion();
      }
    }
    async answerQuestion(key, index, generation, epoch, external = false) {
      const current = this.screenComplete
        ? questionMenu(this.model.rows)
        : null;
      if (
        !this.questionEnabled(external) ||
        generation !== this.inputGeneration ||
        epoch !== this.modeEpoch ||
        current?.key !== key ||
        this.questionSentKey === key
      ) {
        if (external)
          throw Error(
            translate(
              "The question changed. Review the current question before sending.",
            ),
          );
        return;
      }
      if (
        index !== null &&
        (!Number.isInteger(index) || !current.choices[index])
      )
        return;
      this.questionSentKey = key;
      this.questionPending = true;
      this.syncQuestion();

      const delta = index === null ? 0 : index - current.active,
        prefix = this.termModes?.flags & 1 ? "\x1bO" : "\x1b[",
        bytes =
          (prefix + (delta < 0 ? "A" : "B")).repeat(Math.abs(delta)) +
          (current.multiple && index !== null ? " " : "\r");
      for (const name of ["shift", "ctrl", "alt"])
        this.toggleModifier(name, false);
      this.resetCapture();
      try {
        await this.input(bytes, { reveal: false, question: external });
      } finally {
        this.questionPending = false;
        this.syncQuestion();
      }
    }
    now() {
      return globalThis.performance?.now?.() ?? Date.now();
    }

    modeRoute() {
      const f = this.modesSupported ? this.termModes?.flags || 0 : 0;
      return f & 14 && f & 16
        ? "sgr"
        : !(f & 14) && (f & 192) === 192
          ? "arrows"
          : null;
    }
    remoteRoute() {
      return this.modifiers?.shift ? null : this.modeRoute();
    }

    claimRoute() {
      if (this.modifiers?.shift && this.modeRoute()) {
        this.toggleModifier("shift", false);
        return null;
      }
      return this.remoteRoute();
    }

    canvasEdges() {
      const p = this.port,
        max = Math.max(0, (p.scrollHeight || 0) - (p.clientHeight || 0)),
        top = this.historyElement.hidden ? 0 : this.canvas.offsetTop || 0,
        raw =
          top +
          this.model.lines * (this.cellHeight || 18) -
          (p.clientHeight || 0),
        lo = Math.max(0, Math.min(top, raw, max));
      return { lo, hi: Math.max(lo, Math.min(Math.max(top, raw), max)) };
    }

    canScrollHistory(allowRefresh = true) {
      return (
        !this.alt &&
        (!this.historyEnd ||
          (this.port.scrollHeight || 0) > (this.port.clientHeight || 0) + 1 ||
          (allowRefresh && this.historyLoadedVersion !== this.historyVersion))
      );
    }

    canReport() {
      return !(
        this.disposed ||
        this.retired ||
        !this.ready ||
        this.inputActive === false ||
        !this.isVisible() ||
        this.contextBlocked ||
        this.pasteReview
      );
    }

    clearPinch() {
      if (this.pinch) {
        this.pinch = null;
        this.canvas.style.transform = this.textLayer.style.transform = "";
      }
      clearTimeout(this.pinchTimer);
      this.pinchTimer = null;
      this.pinching = false;
    }

    resetGestures() {
      this.pan = null;
      this.touching = false;
      this.clearPinch();
      this.wheelGesture = null;
      this.stopMomentum();
      this.flushText();
    }

    ownsLive(point) {
      if (this.canvas.hidden) return false;
      if (this.historyElement.hidden) return true;
      if ((this.port.scrollTop || 0) < this.canvasEdges().lo - 1) return false;
      const rect = this.canvas.getBoundingClientRect?.();
      return (
        !rect || !Number.isFinite(point?.clientY) || point.clientY >= rect.top
      );
    }
    nearWindowBottom() {
      const p = this.port;
      return (
        !!this.historyWindowed &&
        !this.alt &&
        p.scrollHeight - p.scrollTop - p.clientHeight <
          (this.cellHeight || 18) * 2
      );
    }
    wheelStep() {
      return Math.max(8, (this.cellHeight || 18) / 1.25);
    }

    lockAxis(dx, dy) {
      if (this.fit) return "y";
      const p = this.port,
        wide =
          p.scrollWidth === undefined
            ? true
            : p.scrollWidth > p.clientWidth + 1;
      return wide && Math.abs(dx) > 1.25 * Math.abs(dy) ? "x" : "y";
    }

    remoteScroll(d, point, g, max = 100) {
      if (!d) return true;
      const dir = Math.sign(d);
      if (dir !== g.dir) {
        g.rem = 0;
        g.dir = dir;
      }
      const { lo, hi } = this.canvasEdges(),
        s = this.port.scrollTop || 0;
      if (dir > 0 ? s > lo + 0.5 : s < hi - 0.5) {
        if (g.touch || (this.alt && this.fit && this.historyElement.hidden)) {
          this.setScrollTop(Math.max(lo, Math.min(hi, s - d)));
          d -= s - this.port.scrollTop;
          if (Math.abs(d) < 0.5) return true;
        } else return null;
      }
      if (s < lo - 0.5) this.setScrollTop(lo);
      const step = this.wheelStep();
      g.rem += d;
      let n = Math.trunc(g.rem / step);
      g.rem -= n * step;
      if (Math.abs(n) > max) {
        n = dir * max;
        g.rem = 0;
      }
      return !n || this.report(this.wheelBytes(g.route, n, point));
    }
    wheelBytes(route, n, point) {
      const k = Math.min(Math.abs(n), 100),
        up = n > 0;
      if (route === "arrows")
        return (
          (this.termModes?.flags & 1 ? "\x1bO" : "\x1b[") + (up ? "A" : "B")
        ).repeat(k);
      const r = this.canvas.getBoundingClientRect?.() || { left: 0, top: 0 },
        m = this.model,
        at = (v, max) => Math.max(1, Math.min(max, Math.floor(v) + 1));
      return `\x1b[<${up ? 64 : 65};${at(((point?.clientX ?? 0) - r.left) / (this.cellWidth || 8), m.cols)};${at(((point?.clientY ?? 0) - r.top) / (this.cellHeight || 18), m.lines)}M`.repeat(
        k,
      );
    }

    wheelRemote(e) {
      const now = this.now();
      let g = this.wheelGesture;
      if (!g || now > g.until)
        g = this.wheelGesture = {
          route: this.ownsLive(e) ? this.claimRoute() : null,
          rem: 0,
          dir: 0,
          epoch: this.modeEpoch,
        };
      g.until = now + 200;
      if (!g.route || g.epoch !== this.modeEpoch) return false;
      const unit =
        e.deltaMode === 1
          ? this.cellHeight || 18
          : e.deltaMode === 2
            ? this.port.clientHeight || 0
            : 1;
      return this.remoteScroll(-e.deltaY * unit, e, g) === true;
    }

    report(text) {
      if (!this.canReport()) return false;
      if (this.historyWindowed) this.returnToLive();
      const bytes = C.enc.encode(text);
      if (!bytes.length || bytes.length > 65536) return false;
      try {
        this.send(
          0x13,
          C.concat(T.v(++this.inputId), T.v(bytes.length), bytes),
        );
      } catch (e) {
        if (e?.disconnected) {
          if (!["disconnected", "ended", "denied"].includes(this.phase))
            this.disconnect("disconnected", "Disconnected");
        } else this.error(e);
        return false;
      }
      return true;
    }

    fling(g) {
      const axis =
          g.axis === "x"
            ? "x"
            : g.axis === "y" && g.route && g.reported
              ? "y"
              : null,
        s = g.samples,
        last = s?.at(-1);
      if (!axis || !last || this.now() - last.t > 80) return;
      let i = s.length - 1,
        dir = 0;
      while (i > 0) {
        const d = s[i][axis] - s[i - 1][axis],
          sg = Math.sign(d);
        if (sg && dir && sg !== dir) break;
        if (sg) dir = sg;
        i--;
      }
      const first = s[i],
        dt = last.t - first.t;
      if (!dir || !(dt > 0)) return;
      const v = Math.max(-6, Math.min(6, (last[axis] - first[axis]) / dt));
      if (Math.abs(v) >= 0.25) this.startMomentum(axis, v, g);
    }
    startMomentum(axis, v, g) {
      this.stopMomentum();
      const raf =
          globalThis.requestAnimationFrame || ((fn) => setTimeout(fn, 16)),
        start = this.now(),
        m = (this.momentum = {
          v,
          last: start,
          left: this.port.scrollLeft || 0,
          id: 0,
        });
      const tick = () => {
        if (this.momentum !== m || this.disposed) return;
        const now = this.now(),
          decay = Math.exp(-Math.min(50, Math.max(0, now - m.last)) / 320),
          delta = m.v * 320 * (1 - decay);
        m.last = now;
        m.v *= decay;
        let ok;
        if (axis === "x") {
          if (this.fit) {
            this.stopMomentum();
            return;
          }
          m.left -= delta;
          this.port.scrollLeft = m.left;
          this.lastScrollLeft = this.port.scrollLeft || 0;
          ok = Math.abs((this.port.scrollLeft || 0) - m.left) < 2;
        } else ok = this.remoteScroll(delta, g.point, g, 8) === true;
        if (!ok || Math.abs(m.v) < 0.02 || now - start > 1800)
          this.stopMomentum();
        else m.id = raf(tick);
      };
      m.id = raf(tick);
    }
    stopMomentum() {
      const m = this.momentum;
      if (!m) return;
      this.momentum = null;
      (globalThis.cancelAnimationFrame || clearTimeout)(m.id);
      this.flushText();
    }

    applyModes() {
      const key = this.modesSupported
        ? (this.termModes?.flags ?? 0) & 0xdf
        : -1;
      if (key === this.modeKey) return;
      this.modeKey = key;
      this.modeEpoch = (this.modeEpoch || 0) + 1;
      this.stopMomentum();
      this.wheelGesture = null;
      const alt = key >= 0 && !!(key & 64),
        was = this.alt;
      this.alt = alt;
      this.root.dataset.alt = String(alt);
      if (alt !== was) this.screenComplete = false;
      this.syncQuestion();
      if (alt === was) return;
      if (alt) {
        clearTimeout(this.historyWarmTimer);
        this.historyWarmTimer = null;
        if (this.historyPending && !this.historyPending.reveal) {
          this.historyPending = null;
          this.historyReplacing = false;
          this.historyButton.disabled = this.historyEnd;
          this.historyStatus.textContent = translate(
            this.historyEnd
              ? "Beginning of saved output"
              : "Scroll up for earlier output",
          );
        }
        this.historyElement.hidden = this.historyControls.hidden = true;
        this.canvas.hidden = this.textLayer.hidden = false;
        this.setScrollTop(0);
        this.stick = true;
        this.latestButton.hidden = true;
        return;
      }

      this.historyElement.hidden = false;
      if (this.historyWindowed) {
        this.returnToLive();
        return;
      }
      this.historyControls.hidden = !this.historyRows.length;
      this.canvas.hidden = this.textLayer.hidden = false;
      if (this.stick) this.scrollBottom();
      this.maybeLoadInitialHistory();
    }
    stopRepeat() {
      clearTimeout(this.repeatTimer);
      this.repeatToken = (this.repeatToken || 0) + 1;
      this.heldPointer = null;
    }
    openMenu(anchor, items) {
      const reopen = this.menu.hidden || this.menuAnchor !== anchor;
      this.closeMenu();
      if (!reopen) return;
      this.menu.replaceChildren(...items);
      this.menu.dataset.anchor = anchor === this.menuButton ? "lead" : "keys";
      this.menuAnchor = anchor;
      anchor.setAttribute("aria-expanded", "true");
      this.menu.hidden = false;
    }
    closeMenu() {
      if (this.menu.hidden) return;
      this.menu.hidden = true;
      if (this.menuAnchor !== this.menuButton)
        this.menu.replaceChildren(...this.menuItems);
      this.menuAnchor?.setAttribute("aria-expanded", "false");
      this.menuAnchor = null;
    }
    recentItems() {
      const recent = recentInputs;
      if (!recent.length) {
        const empty = button("key-menu-item recent-empty", "No recent input");
        empty.disabled = true;
        return [empty];
      }
      return recent.map((text) => {
        const b = button("key-menu-item recent-item", text);
        b.setAttribute("role", "menuitem");
        // Recent input comes back into the composer, never straight to the PTY.
        this.listen(b, "click", () => {
          this.closeMenu();
          this.setInputMode("buffered");
          this.bufferedVersion = (this.bufferedVersion || 0) + 1;
          this.command.value = text;
          drafts.set(this.stateKey, text);
          this.sizeCommand();
          this.focus();
        });
        return b;
      });
    }
    rememberRecent(text) {
      const at = recentInputs.indexOf(text);
      if (at >= 0) recentInputs.splice(at, 1);
      recentInputs.unshift(text);
      recentInputs.length = Math.min(recentInputs.length, RECENT_MAX);
    }
    bindJoystick(el) {
      const ARROWS = {
        up: "arrowUp",
        down: "arrowDown",
        left: "arrowLeft",
        right: "arrowRight",
      };
      let origin = null,
        dir = null,
        timer = 0;
      const stop = () => {
        clearTimeout(timer);
        timer = 0;
        origin = dir = null;
        el.style.setProperty("--jx", "0px");
        el.style.setProperty("--jy", "0px");
        delete el.dataset.dir;
      };
      const step = (d) => {
        haptic();
        this.guard(() => this.sendKey(ARROWS[d]));
      };
      const repeat = (d, delay) => {
        clearTimeout(timer);
        timer = setTimeout(() => {
          if (dir !== d || this.disposed) return;
          step(d);
          repeat(d, 70);
        }, delay);
      };
      this.listen(el, "pointerdown", (e) => {
        e.preventDefault();
        if (e.button !== 0) return;
        origin = { x: e.clientX ?? 0, y: e.clientY ?? 0 };
        el.setPointerCapture?.(e.pointerId);
      });
      this.listen(el, "pointermove", (e) => {
        if (!origin) return;
        const dx = (e.clientX ?? 0) - origin.x,
          dy = (e.clientY ?? 0) - origin.y,
          r = Math.hypot(dx, dy),
          k = r ? Math.min(r, 8) / r : 0;
        el.style.setProperty("--jx", `${dx * k}px`);
        el.style.setProperty("--jy", `${dy * k}px`);
        const d =
          r < 12
            ? null
            : Math.abs(dx) > Math.abs(dy)
              ? dx > 0
                ? "right"
                : "left"
              : dy > 0
                ? "down"
                : "up";
        if (d === dir) return;
        dir = d;
        clearTimeout(timer);
        if (!d) {
          delete el.dataset.dir;
          return;
        }
        el.dataset.dir = d;
        step(d);
        repeat(d, 350);
      });
      for (const event of ["pointerup", "pointercancel", "lostpointercapture"])
        this.listen(el, event, stop);
      this.listen(this.abort.signal, "abort", stop);
    }
    bindKey(el, key) {
      this.listen(el, "pointerdown", (e) => {
        e.preventDefault();
        if (e.button !== 0) return;
        haptic();
        this.stopRepeat();
        if (!key.repeatable) return;
        this.heldPointer = e.pointerId;
        el.setPointerCapture?.(e.pointerId);
        const token = this.repeatToken,
          generation = this.generation;
        const handleKeyError = (e) => {
          if (this.disposed || generation !== this.generation) return;
          const activeRepeat = token === this.repeatToken;
          if (activeRepeat) this.stopRepeat();
          if (e?.disconnected) {
            if (!["disconnected", "ended", "denied"].includes(this.phase))
              this.disconnect("disconnected", "Disconnected");
            return;
          }
          if (activeRepeat) this.error(e);
        };
        const tick = async () => {
          try {
            await this.sendKey(key.id);
            if (token === this.repeatToken && !this.disposed)
              this.repeatTimer = setTimeout(tick, 45);
          } catch (e) {
            handleKeyError(e);
          }
        };
        const initial = this.sendKey(key.id);
        initial.catch(handleKeyError);
        this.repeatTimer = setTimeout(() => {
          initial.then(
            () => {
              if (token === this.repeatToken && !this.disposed) tick();
            },
            () => {},
          );
        }, 400);
      });
      this.listen(el, "click", (e) => {
        if (!key.repeatable || e.detail === 0)
          this.guard(() => this.sendKey(key.id));
      });
      for (const event of [
        "pointerup",
        "pointercancel",
        "lostpointercapture",
        "pointerleave",
      ])
        this.listen(el, event, () => this.stopRepeat());
    }
    bindInput() {
      for (const input of [this.capture, this.command]) {
        this.listen(input, "focus", () => {
          this.keyboardFocused = true;
          this.updateLiveInput(true);
        });
        this.listen(input, "blur", () => {
          this.keyboardFocused = false;
          this.updateLiveInput(false);
        });
      }
      this.listen(this.capture, "focus", () => {
        if (
          this.composing ||
          this.compositionEnding ||
          this.deferredKeys.length
        ) {
          this.inputGeneration++;
          this.composing = false;
          this.deferredKeys
            .splice(0)
            .forEach((p) => p.reject(Error("Input target changed")));
        }
        this.resetCapture();
        this.armDirectInput();
      });
      this.listen(this.capture, "blur", () => {
        if (
          this.inputArmed &&
          this.inputActive !== false &&
          !this.disposed &&
          this.inputMode === "direct" &&
          !this.composing &&
          !this.compositionEnding
        )
          this.flushHeld();
      });
      this.listen(this.capture, "paste", (e) => {
        if (!this.inputArmed || this.inputMode !== "direct") return;
        const text = e.clipboardData?.getData("text/plain");
        if (typeof text !== "string") return;
        e.preventDefault();
        if (this.composing || this.compositionEnding) {
          this.paste(text);
          return;
        }
        this.flushHeld();
        const value = this.capture.value,
          start = this.capture.selectionStart ?? value.length,
          end = this.capture.selectionEnd ?? start;
        this.capture.value = value.slice(0, start) + text + value.slice(end);
        this.syncCapture(true);
      });
      this.listen(this.capture, "compositionstart", () => {
        if (
          this.inputActive === false ||
          this.inputMode !== "direct" ||
          this.disposed
        )
          return;
        this.inactiveComposition = null;
        this.finishComposition();
        this.held = "";
        this.composing = true;
        this.compositionGeneration = this.inputGeneration;
        this.compositionConnection = this.generation;
      });
      this.listen(this.capture, "compositionend", (e) => {
        const valid =
          this.inputArmed &&
          this.composing &&
          this.compositionGeneration === this.inputGeneration &&
          this.compositionConnection === this.generation &&
          this.inputMode === "direct";
        this.composing = false;
        if (!valid) {
          const saved = this.inactiveComposition;
          this.inactiveComposition = null;
          if (saved && saved.version === this.bufferedVersion) {
            this.command.value = saved.prefix + (e.data || saved.text);
            this.command.value
              ? drafts.set(this.stateKey, this.command.value)
              : drafts.delete(this.stateKey);
            this.sizeCommand();
          }
          this.resetCapture();
          this.deferredKeys
            .splice(0)
            .forEach((p) => p.reject(Error("Input target changed")));
          return;
        }
        // Let the native edit finish before reading the textarea (not event.data).
        this.compositionEnding = true;
        this.compositionTimer = setTimeout(() => this.finishComposition(), 0);
      });
      this.listen(this.capture, "input", (e) => {
        if (this.disposed || !this.inputArmed || this.inputMode !== "direct") {
          this.resetCapture();
          return;
        }
        if (this.compositionEnding) {
          if (
            ["insertLineBreak", "insertParagraph"].includes(e.inputType) &&
            this.capture.value.endsWith("\n")
          )
            this.capture.value = this.capture.value.slice(0, -1);
          this.finishComposition();
          return;
        }
        if (this.composing || e.isComposing) {
          this.updatePreview();
          return;
        }
        if (
          ["insertLineBreak", "insertParagraph"].includes(e.inputType) &&
          this.capture.value.endsWith("\n") &&
          !this.capture.value.slice(0, -1).includes("\n")
        ) {
          this.capture.value = this.capture.value.slice(0, -1);
          const bytes = this.consumeShift("\r", true);
          this.syncCapture();
          this.guard(() => this.controlInput(bytes));
          return;
        }
        this.syncCapture(e.inputType === "insertFromPaste", true);
      });

      this.listen(this.capture, "beforeinput", (e) => {
        if (!this.inputArmed || this.inputMode !== "direct") return;
        if (this.compositionEnding) {
          if (
            e.cancelable &&
            ["insertLineBreak", "insertParagraph"].includes(e.inputType)
          )
            e.preventDefault();
          return;
        }
        if (this.composing || e.isComposing || !e.cancelable) return;
        if (
          e.inputType === "deleteContentBackward" &&
          this.capture.value &&
          !this.modifiers?.ctrl &&
          !this.modifiers?.alt
        )
          return;
        const bytes = {
          deleteContentBackward: "\x7f",
          deleteContentForward: "\x1b[3~",
          insertLineBreak: "\r",
          insertParagraph: "\r",
        }[e.inputType];
        if (bytes) {
          e.preventDefault();
          this.guard(() => this.controlInput(this.consumeShift(bytes, true)));
        }
      });
      this.listen(this.capture, "keydown", (e) => {
        if (
          !this.inputArmed ||
          this.inputMode !== "direct" ||
          e.keyCode === 229 ||
          e.metaKey
        )
          return;
        if (this.compositionEnding) {
          if (e.key === "Enter" || e.key === "Tab") e.preventDefault();
          return;
        }
        if (this.composing || e.isComposing) return;
        if (
          e.key === "Backspace" &&
          this.capture.value &&
          !e.ctrlKey &&
          !e.altKey &&
          !this.modifiers?.ctrl &&
          !this.modifiers?.alt
        )
          return;
        let bytes;
        const special = {
            Escape: "escape",
            Tab: "tab",
            Enter: "enter",
            Backspace: "backspace",
            Delete: "delete",
            ArrowUp: "arrowUp",
            ArrowDown: "arrowDown",
            ArrowLeft: "arrowLeft",
            ArrowRight: "arrowRight",
            Home: "home",
            End: "end",
            PageUp: "pageUp",
            PageDown: "pageDown",
          }[e.key],
          mods = {
            shift: !!(e.shiftKey || this.modifiers?.shift),
            ctrl: !!(e.ctrlKey || this.modifiers?.ctrl),
            alt: !!(e.altKey || this.modifiers?.alt),
          };
        if (special)
          bytes = encodeKey(
            KEYS.find((k) => k.id === special).bytes,
            mods,
            !!(this.modesSupported && this.termModes?.flags & 1),
          );
        else if ((mods.ctrl || mods.alt) && [...e.key].length === 1) {
          const ch = mods.shift ? e.key.toUpperCase() : e.key;
          bytes = (mods.alt ? "\x1b" : "") + (mods.ctrl ? controlChar(ch) : ch);
        }
        if (bytes !== undefined) {
          e.preventDefault();
          for (const name of ["shift", "ctrl", "alt"])
            if (this.modifiers?.[name]) this.toggleModifier(name, false);
          this.guard(() => this.controlInput(bytes));
        }
      });
      this.listen(this.command, "focus", () => {
        this.bufferedComposing = false;
      });
      this.listen(this.command, "compositionstart", () => {
        this.bufferedComposing = true;
      });
      this.listen(this.command, "compositionend", () => {
        this.bufferedComposing = false;
      });

      this.listen(this.command, "input", () => {
        this.bufferedVersion = (this.bufferedVersion || 0) + 1;
        this.command.value
          ? drafts.set(this.stateKey, this.command.value)
          : drafts.delete(this.stateKey);
        this.sizeCommand();
      });
      this.listen(this.form, "submit", (e) => {
        e.preventDefault();
        if (
          this.inputActive === false ||
          e.isComposing ||
          this.bufferedComposing ||
          this.bufferedPending
        )
          return;
        const value = this.command.value;
        if (!value) return;
        const generation = this.generation,
          version = this.bufferedVersion;
        this.bufferedPending = true;
        this.sendButton.disabled = true;
        const clean = value
            .replace(/\r\n?/g, "\n")
            .replace(/[\x00-\x08\x0b-\x1f\x7f]/g, ""),
          bytes =
            this.termModes?.flags & 32
              ? "\x1b[200~" + clean + "\x1b[201~"
              : clean.replace(/\n/g, "\r");
        this.guard(async () => {
          try {
            await this.input(bytes + "\r");
            this.rememberRecent(value);
            if (
              !this.disposed &&
              generation === this.generation &&
              version === this.bufferedVersion &&
              this.command.value === value
            ) {
              this.command.value = "";
              drafts.delete(this.stateKey);
              this.sizeCommand();
            }
          } finally {
            this.bufferedPending = false;
            this.sendButton.disabled = false;
          }
        });
      });
    }

    sizeCommand() {
      if (this.sizeFrame) return;
      this.sizeFrame = (globalThis.requestAnimationFrame || setTimeout)(() => {
        this.sizeFrame = 0;
        if (this.disposed) return;
        this.command.style.height = "auto";
        this.command.style.height = `${this.command.scrollHeight || 34}px`;
      });
    }
    updateMode() {
      const direct = this.inputMode === "direct";
      this.root.dataset.inputMode = this.inputMode;
      this.capture.hidden = !direct;
      this.live.hidden = false;
      this.form.hidden = direct;
      this.inputRow.hidden = direct;
      // Direct typing goes straight to the PTY; the composer is where photos attach.
      if (this.photo) {
        this.photo.remove();
        if (!direct) {
          this.sendButton.remove();
          this.form.append(this.photo, this.sendButton);
        }
      }
      this.directButton.setAttribute("aria-pressed", String(!direct));
      this.updateLiveInput();
      if (!direct) this.sizeCommand();
    }
    setInputMode(mode, persist = true) {
      if (
        this.disposed ||
        !["direct", "buffered"].includes(mode) ||
        mode === this.inputMode
      )
        return;
      const typing = [this.capture, this.command].includes(
        globalThis.document?.activeElement,
      );
      this.invalidateInput();
      this.inputMode = mode;
      if (persist) {
        this.inactiveInputMode = null;
        modes.set(this.stateKey, mode);
        const value = settings();
        value.terminalInputModes = {
          ...value.terminalInputModes,
          [this.stateKey]: mode,
        };
        try {
          localStorage.setItem(UI_KEY, JSON.stringify(value));
        } catch {
          // demock: allow private browsing or quota errors must not abort input mode switching
        }
        this.options.onPreferenceChange?.({
          inputMode: mode,
          sessionId: this.session,
        });
      }
      this.updateMode();
      if (typing) this.focus();
    }
    getInputMode() {
      return this.inputMode;
    }

    updateLiveInput(focusedOverride) {
      if (!this.liveSubtitle) return;
      const open =
        typeof focusedOverride === "boolean"
          ? focusedOverride
          : this.hasKeyboardFocus();
      this.live.title = translate(open ? "Hide keyboard" : "Show keyboard");
      this.live.setAttribute("aria-label", this.live.title);
      this.live.setAttribute("aria-pressed", String(open));
      const value = this.capture.value;
      this.liveSubtitle.textContent =
        value ||
        translate(
          open && this.root.dataset.keyboardOpen === "true"
            ? "Keystrokes send immediately"
            : "Tap to show keyboard",
        );
      this.liveSubtitle.dataset.preview = String(!!value);
      this.liveSubtitle.scrollLeft = value
        ? this.liveSubtitle.scrollWidth || 0
        : 0;
      this.liveTitle.textContent = translate(
        this.inputWaiting ? "Waiting for input confirmation…" : "Live input",
      );
    }
    updatePreview() {
      this.updateLiveInput();
      if (!this.preedit) return;
      const before = [...(this.sent || "")],
        after = [...this.capture.value];
      let same = 0;
      while (
        same < before.length &&
        same < after.length &&
        before[same] === after[same]
      )
        same++;
      const text =
        this.composing || this.compositionEnding
          ? after.slice(same).join("")
          : this.held;
      this.preedit.textContent = text;
      this.preedit.hidden =
        !text ||
        this.inputMode !== "direct" ||
        !this.isVisible() ||
        this.inputActive === false;
      this.preedit.scrollLeft = this.preedit.scrollWidth || 0;
    }
    resetCapture() {
      clearTimeout(this.compositionTimer);
      this.compositionTimer = null;
      this.compositionEnding = false;
      this.held = "";
      this.capture.value = "";
      this.sent = "";
      this.previewPending = false;
      this.updatePreview();
    }
    finishComposition() {
      if (!this.compositionEnding) return;
      clearTimeout(this.compositionTimer);
      this.compositionTimer = null;
      this.compositionEnding = false;
      if (
        !this.inputArmed ||
        this.inputActive === false ||
        !this.isVisible() ||
        this.compositionGeneration !== this.inputGeneration ||
        this.compositionConnection !== this.generation ||
        this.inputMode !== "direct"
      ) {
        this.resetCapture();
        return;
      }
      this.syncCapture();
      const keys = this.deferredKeys.splice(0);
      if (keys.length) {
        this.resetCapture();
        this.inputArmed = false;
      }
      for (const pending of keys) {
        try {
          Promise.resolve(
            pending.action ? pending.action() : this.input(pending.bytes),
          ).then(pending.resolve, pending.reject);
        } catch (error) {
          pending.reject(error);
        }
      }
    }
    flushHeld() {
      if (this.compositionEnding) this.finishComposition();
      if (!this.composing && this.held) this.syncCapture();
    }
    sendCapture(bytes) {
      if (!bytes) return;
      if (!this.ready) {
        this.invalidateInput();
        this.error(Error("Wait for the live terminal to connect"));
        return;
      }
      const generation = this.inputGeneration;
      this.previewPending = true;
      const p = this.input(bytes);
      this.updatePreview();
      this.guard(async () => {
        try {
          await p;
        } catch (error) {
          if (generation === this.inputGeneration) {
            const blocked = this.contextBlocked;
            this.invalidateInput();
            if (blocked) this.recoverButton.hidden = false;
          }
          throw error;
        }
      });
    }
    syncCapture(pasted = false, holdHangul = false) {
      const now = this.capture.value,
        before = [...(this.sent || "")];
      let target = now;
      // WebKit Korean can replace the tail without composition events. Idle time
      // does not commit it. Keep native textarea context and never re-hold a prefix
      // already sent when iOS deletes the pending tail before inserting its replacement.
      let tail =
        holdHangul && !pasted && !/[\r\n]/.test(now)
          ? /[\u1100-\u11ff\u3130-\u318f\u00b7\u2022]+$|[\uac00-\ud7a3][\u302e\u302f]*$/u.exec(
              now,
            )?.[0]
          : null;
      // Ten-key vowel dots may still move the previous syllable's final consonant.
      if (tail && /[\u318d\u119e\u00b7\u2022]/u.test(tail)) {
        const at = now.length - tail.length,
          previous = now.codePointAt(at - 1);
        if (
          previous >= 0xac00 &&
          previous <= 0xd7a3 &&
          (previous - 0xac00) % 28
        )
          tail = now[at - 1] + tail;
      }
      if (tail && !(this.sent || "").startsWith(now)) {
        target = now.slice(0, -tail.length);
        if (
          (this.sent || "").startsWith(target) &&
          now.startsWith(this.sent || "")
        )
          target = this.sent || "";
      }
      this.held = now.startsWith(target) ? now.slice(target.length) : "";
      const after = [...target];
      let same = 0;
      while (
        same < before.length &&
        same < after.length &&
        before[same] === after[same]
      )
        same++;
      const added = after.slice(same).join(""),
        removed = "\x7f".repeat(before.length - same);
      if (pasted || /[\r\n]/.test(added)) {
        this.resetCapture();
        this.paste(added, removed);
        return;
      }
      if (added && (this.modifiers?.ctrl || this.modifiers?.alt)) {
        this.resetCapture();
        const bytes = removed + this.consumeShift(added, false);
        this.guard(() => this.input(bytes));
        return;
      }
      this.sent = target;
      const bytes = removed + (added ? this.consumeShift(added, false) : "");
      if (bytes) this.sendCapture(bytes);
      else this.updatePreview();
    }
    insertText(text) {
      const clean = String(text ?? "")
        .replace(/\r\n?/g, "\n")
        .replace(/[\x00-\x08\x0b-\x1f\x7f]/g, "")
        .replace(/^\n+|\n+$/g, "");
      if (!clean) return false;
      if (this.inputMode === "buffered") {
        const value = this.command.value,
          start =
            typeof this.command.selectionStart === "number"
              ? this.command.selectionStart
              : value.length,
          end =
            typeof this.command.selectionEnd === "number"
              ? this.command.selectionEnd
              : start;
        this.command.value = value.slice(0, start) + clean + value.slice(end);
        this.command.selectionStart = this.command.selectionEnd =
          start + clean.length;
        this.bufferedVersion = (this.bufferedVersion || 0) + 1;
        drafts.set(this.stateKey, this.command.value);
        this.sizeCommand();
        this.command.focus?.();
      } else {
        const composing = this.composing || this.compositionEnding;
        this.paste(clean);
        if (!composing) this.capture?.focus?.();
      }
      return true;
    }
    paste(text, prefix = "") {
      if (this.composing || this.compositionEnding) {
        this.guard(() => this.deferComposition(() => this.paste(text, prefix)));
        return;
      }

      const clean = text
        .replace(/\r\n?/g, "\n")
        .replace(/[\x00-\x08\x0b-\x1f\x7f]/g, "");
      if (!clean && !prefix) return;
      if (this.termModes && this.termModes.flags & 32) {
        this.guard(() =>
          this.controlInput(prefix + "\x1b[200~" + clean + "\x1b[201~"),
        );
        return;
      }
      if (!/[\n\t]/.test(clean)) {
        this.guard(() => this.controlInput(prefix + clean));
        return;
      }

      this.reviewPaste(clean, prefix);
    }
    reviewPaste(clean, prefix = "") {
      this.cancelPaste();
      const generation = this.generation,
        inputGeneration = this.inputGeneration,
        review = (this.pasteReview = make("form", "buffered-command")),
        label = make(
          "label",
          null,
          translate("Review paste — sending may run commands"),
        ),
        editor = make("textarea", "command-input"),
        send = button("primary", "Send paste"),
        cancel = button("ghost", "Cancel");
      editor.value = clean;
      editor.setAttribute("aria-label", translate("Review multiline paste"));
      review.classList.add("paste-review");
      send.type = "submit";
      label.append(editor);
      review.append(label, send, cancel);
      this.dock.append(review);
      this.syncQuestion();
      this.capture.blur();
      this.stopRepeat();
      let composing = false;
      this.listen(editor, "compositionstart", () => (composing = true));
      this.listen(editor, "compositionend", () => (composing = false));
      this.listen(cancel, "click", () => {
        this.cancelPaste();
        this.focus();
      });
      this.listen(review, "submit", (e) => {
        e.preventDefault();
        if (
          composing ||
          e.isComposing ||
          send.disabled ||
          review !== this.pasteReview
        )
          return;
        send.disabled = true;
        const value = editor.value
          .replace(/\r\n?/g, "\n")
          .replace(/[\x00-\x08\x0b-\x1f\x7f]/g, "");
        if (
          (!value && !prefix) ||
          generation !== this.generation ||
          inputGeneration !== this.inputGeneration ||
          !this.isVisible()
        ) {
          this.cancelPaste();
          return;
        }
        const bytes =
          this.termModes && this.termModes.flags & 32
            ? "\x1b[200~" + value + "\x1b[201~"
            : value.replace(/\n/g, "\r");
        this.cancelPaste();
        this.guard(() => this.controlInput(prefix + bytes));
      });
      editor.focus({ preventScroll: true });
    }

    pasteClipboard() {
      if (
        this.disposed ||
        this.inputActive === false ||
        this.contextBlocked ||
        this.pasteReview ||
        !this.isVisible()
      )
        return;
      const generation = this.generation,
        inputGeneration = this.inputGeneration,
        clipboard = globalThis.navigator?.clipboard;
      const manual = () => {
        if (this.inputMode === "buffered")
          this.command.focus({ preventScroll: true });
        else this.reviewPaste("");
      };
      if (typeof clipboard?.readText !== "function") {
        manual();
        return;
      }
      this.guard(async () => {
        let text;
        try {
          text = await clipboard.readText();
        } catch {
          text = null;
        }
        if (
          this.disposed ||
          generation !== this.generation ||
          inputGeneration !== this.inputGeneration ||
          this.pasteReview ||
          !this.isVisible()
        )
          return;
        if (text === null) {
          manual();
          return;
        }
        if (!text) return;
        if (this.inputMode === "direct") {
          this.paste(text);
          return;
        }
        const value = this.command.value,
          start = this.command.selectionStart ?? value.length,
          end = this.command.selectionEnd ?? start;
        this.command.value = value.slice(0, start) + text + value.slice(end);
        this.command.selectionStart = this.command.selectionEnd =
          start + text.length;
        this.bufferedVersion = (this.bufferedVersion || 0) + 1;
        drafts.set(this.stateKey, this.command.value);
        this.sizeCommand();
        this.command.focus({ preventScroll: true });
      });
    }
    cancelPaste() {
      const had = !!this.pasteReview;
      this.pasteReview?.remove();
      this.pasteReview = null;
      if (had) this.syncQuestion();
    }

    deferComposition(action) {
      return new Promise((resolve, reject) => {
        this.deferredKeys.push({ action, resolve, reject });
        const ending = this.compositionEnding;
        this.capture.blur();
        if (ending) this.finishComposition();
      });
    }
    controlInput(bytes) {
      if (this.composing || this.compositionEnding)
        return this.deferComposition(() => this.controlInput(bytes));
      this.flushHeld();
      this.resetCapture();
      return this.input(bytes);
    }
    hasKeyboardFocus() {
      const active = globalThis.document?.activeElement;
      return active
        ? active === this.capture || active === this.command
        : !!this.keyboardFocused;
    }
    armDirectInput() {
      this.inputArmed =
        !this.disposed &&
        this.inputMode === "direct" &&
        this.inputActive !== false &&
        !this.contextBlocked &&
        !this.pasteReview &&
        this.isVisible();
      return this.inputArmed;
    }
    syncFocusedInput() {
      if (!this.hasKeyboardFocus()) return;
      this.keyboardFocused = true;
      if (this.inputMode === "direct") this.armDirectInput();
      this.updateLiveInput(true);
    }
    focus() {
      if (!this.disposed && this.inputActive !== false) {
        (this.inputMode === "direct" ? this.capture : this.command).focus({
          preventScroll: true,
        });
        this.syncFocusedInput();
      }
    }

    setInputActive(active) {
      active = !!active;
      if (this.inputActive === active) return;
      if (!active) {
        const preedit = this.composing || this.compositionEnding || !!this.held;
        this.inputActive = false;
        if (preedit) {
          const before = [...(this.sent || "")],
            after = [...this.capture.value];
          let same = 0;
          while (
            same < before.length &&
            same < after.length &&
            before[same] === after[same]
          )
            same++;
          const text = after.slice(same).join(""),
            prefix = this.command.value;
          this.bufferedVersion = (this.bufferedVersion || 0) + 1;
          this.inactiveComposition = {
            prefix,
            text,
            version: this.bufferedVersion,
          };
          this.command.value = prefix + text;
          this.command.value
            ? drafts.set(this.stateKey, this.command.value)
            : drafts.delete(this.stateKey);
          this.inactiveInputMode = this.inputMode;
          this.setInputMode("buffered", false);
        } else this.invalidateInput();
        this.bufferedComposing = false;
      }
      this.inputActive = active;
      if (active) {
        this.inactiveComposition = null;
        if (this.inactiveInputMode) {
          const mode = this.inactiveInputMode;
          this.inactiveInputMode = null;
          this.setInputMode(mode, false);
        }
        this.syncFocusedInput();
      }
      this.syncQuestion();
    }
    invalidateInput() {
      this.inputGeneration++;
      this.inputArmed = false;
      this.keyboardFocused = false;
      this.composing = false;
      this.bufferedComposing = false;
      this.cancelPaste();
      this.resetCapture();
      this.capture.blur();
      this.command.blur();
      this.updateLiveInput(false);
      this.stopRepeat();
      this.stopMomentum();
      this.deferredKeys
        .splice(0)
        .forEach((p) => p.reject(Error("Input target changed")));
      this.syncQuestion();
    }

    toggleModifier(name, force) {
      const mods = (this.modifiers ||= {}),
        next = typeof force === "boolean" ? force : !mods[name];
      if (name !== "shift" && next) this.flushHeld();
      mods[name] = next;
      if (name === "shift") this.shiftArmed = mods.shift;
      this.modifierButtons?.[name]?.setAttribute(
        "aria-pressed",
        String(!!mods[name]),
      );
      return !!mods[name];
    }
    toggleShift(force) {
      return this.toggleModifier("shift", force);
    }
    consumeShift(bytes, isKey = false) {
      const mods = { ...this.modifiers },
        app = !!(this.modesSupported && this.termModes?.flags & 1);
      if (!mods.shift && !mods.ctrl && !mods.alt)
        return isKey ? encodeKey(bytes, false, app) : bytes;
      for (const name of ["shift", "ctrl", "alt"])
        if (mods[name]) this.toggleModifier(name, false);
      if (isKey) return encodeKey(bytes, mods, app);
      const [first = "", ...rest] = [...bytes];
      let head = mods.shift ? first.toUpperCase() : first;
      if (mods.ctrl) head = controlChar(head);
      return (mods.alt ? "\x1b" : "") + head + rest.join("");
    }
    sendKey(id) {
      const key = KEYS.find((k) => k.id === id);
      if (!key) return Promise.reject(Error("Unknown terminal key"));
      if (this.disposed) return Promise.reject(Error("Input target changed"));
      const bytes = this.consumeShift(key.bytes, true);
      return this.controlInput(bytes);
    }
    bindViewport() {
      const viewport = (inset, total = inset) => {
        if (this.disposed) return;
        this.keyboardInset = total;
        const open = total > 80;
        const prevOpen = this.root.dataset.keyboardOpen === "true";
        if (
          open &&
          !prevOpen &&
          (this.stick || this.hasKeyboardFocus())
        )
          (globalThis.requestAnimationFrame || setTimeout)(() => {
            if (this.stick || this.hasKeyboardFocus()) this.revealCursor();
          });
        this.root.dataset.keyboardOpen = String(open);
        if (open !== prevOpen) this.syncLatest();
        this.updateLiveInput();
        this.queueFit();
      };
      this.listen(this.abort.signal, "abort", MkKeyboard.subscribe(viewport));
      MkKeyboard.keepFocus(this.dock, this.abort.signal);
      this.listen(globalThis, "pagehide", () => this.disconnect());

      this.listen(globalThis.document || globalThis, "visibilitychange", () =>
        this.guard(() => this.syncVisibility()),
      );
      this.listen(globalThis, "blur", () => {
        this.stopRepeat();
        this.resetGestures();
      });
      viewport(MkKeyboard.inset(), MkKeyboard.height?.());
      if (globalThis.ResizeObserver) {
        this.observer = new ResizeObserver(() => {
          if (this.stick) {
            if (
              this.root.dataset.keyboardOpen === "true" &&
              this.model.cursor?.visible
            )
              this.revealCursor();
            else this.scrollBottom();
          }
          if (this.capture?.value)
            this.liveSubtitle.scrollLeft = this.liveSubtitle.scrollWidth || 0;
          this.maybeLoadInitialHistory();
          this.queueFit();
        });
        this.observer.observe(this.port);
      }
    }
    setFontScale(scale, notify = true) {
      if (this.disposed) return;
      this.fontScale = snap(Number(scale) || 1);
      this.fontSize = Math.max(6, Math.round(13 * this.fontScale));
      this.cellWidth = (8 * this.fontSize) / 13;
      this.cellHeight = (18 * this.fontSize) / 13;

      this.ctx.font = `400 ${this.fontSize}px ${FAMILY}`;
      this.font = null;
      const glyph = this.ctx.measureText?.("M")?.width,
        wide = this.ctx.measureText?.("한")?.width;
      for (const el of [this.historyElement, this.textLayer]) {
        const st = el.style;
        st.fontSize = `${this.fontSize}px`;
        st.lineHeight = `${this.cellHeight}px`;
        st.fontFamily = FAMILY;
        st.fontWeight = "400";
        if (glyph > 0) st.letterSpacing = `${this.cellWidth - glyph}px`;
        if (wide > 0)
          st.setProperty("--wide-spacing", `${2 * this.cellWidth - wide}px`);
      }
      this.schedule(true);
      if (notify)
        this.options.onPreferenceChange?.({ textScale: this.fontScale });
      this.queueFit();
    }

    isVisible() {
      return this.visible && globalThis.document?.visibilityState !== "hidden";
    }
    setVisible(visible) {
      if (this.disposed) return Promise.resolve();
      this.visible = !!visible;
      return this.syncVisibility();
    }
    async syncVisibility() {
      const visible = this.isVisible(),
        version = (this.visibilityVersion = (this.visibilityVersion || 0) + 1);
      clearTimeout(this.fitTimer);
      if (!visible) {
        this.stopKeepalive();
        this.savedScroll = this.stick
          ? null
          : {
              top: this.lastScrollTop || 0,
              left: this.lastScrollLeft ?? (this.port.scrollLeft || 0),
              anchor: this.captureHistoryAnchor(),
            };
        this.resetGestures();
        this.invalidateInput();
        clearTimeout(this.labelTimer);
        this.labelTimer = null;
        if (this.rafId)
          (globalThis.cancelAnimationFrame || clearTimeout)(this.rafId);
        this.rafId = 0;
        this.full = true;
      } else {
        this.schedule(true);
        if (this.stick) this.scrollBottom();
        else this.restoreScroll();
        this.expireStaleHistory();
        this.maybeLoadInitialHistory();
        this.syncFocusedInput();
      }
      if (!this.ready) return;
      if (this.resizePending)
        await this.resizePending.catch(() => {
          // demock: allow caller handles resize errors; visibility sync only waits for settlement
        });
      if (this.disposed || !this.ready || version !== this.visibilityVersion)
        return;
      if (!visible) {
        await this.role(Uint8Array.from([0, 2, 0]));
        return;
      }
      // Every branch asks the daemon something with a reply deadline, so a socket that died while the app
      // was in the background is found within one role window after returning.
      if (this.autoFit && !this.fit) await this.fitToPhone(true, false);
      else if (this.fit) await this.resize(true);
      else this.guard(() => this.role(Uint8Array.from([0, 2, 0])));
      this.maybeLoadInitialHistory();
      this.scheduleKeepalive();
    }
    stopKeepalive() {
      clearTimeout(this.keepaliveTimer);
      this.keepaliveTimer = null;
      this.keepaliveDeadTimer?.clear();
      this.keepaliveDeadTimer = null;
    }
    scheduleKeepalive() {
      this.stopKeepalive();
      if (this.disposed || !this.ready || !this.isVisible()) return;
      const generation = this.generation;
      this.keepaliveTimer = setTimeout(() => {
        this.keepaliveTimer = null;
        if (this.disposed || generation !== this.generation || !this.ready || !this.isVisible())
          return;
        if (
          this.pendingInputs.size ||
          this.pendingRoles.length ||
          this.historyPending
        ) {
          this.scheduleKeepalive();
          return;
        }
        try {
          this.send(0x11);
        } catch {
          return;
        }
        this.keepaliveDeadTimer = patient(() => {
          if (generation === this.generation && this.ready && this.isVisible())
            this.disconnect("disconnected", "Disconnected");
        }, 8000);
      }, 25000);
    }
    queueFit() {
      clearTimeout(this.fitTimer);
      if (!this.isVisible() || !this.fit || !this.ready || this.fitPending)
        return;
      this.fitTimer = setTimeout(() => {
        if (this.resizePending) return this.queueFit();
        if (
          this.isVisible() &&
          this.fit &&
          this.ready &&
          !this.fitPending &&
          !this.disposed
        ) {
          const generation = this.generation;
          Promise.resolve(this.resize()).catch((e) => {
            if (
              this.disposed ||
              generation !== this.generation ||
              e?.disconnected ||
              e?.message === "Terminal resize rejected"
            )
              return;
            this.error(e);
          });
        }
      }, 150);
    }

    atBottom(slack = this.cellHeight || 18) {
      const p = this.port;
      return (
        (!this.historyWindowed || this.alt) &&
        p.scrollHeight - p.scrollTop - p.clientHeight < slack
      );
    }
    // 키보드가 열려도 화면 행 수는 그대로라 맨 아래로 내려갈 수 없다. 이때는 커서가 보이면 라이브를 보는 중이다.
    syncLatest() {
      const c = this.model.cursor,
        p = this.port,
        top = (this.canvas.offsetTop || 0) + (c?.line ?? 0) * this.cellHeight;
      this.latestButton.hidden =
        !this.historyWindowed &&
        (this.stick ||
          (this.root.dataset.keyboardOpen === "true" &&
            !!c?.visible &&
            top >= p.scrollTop &&
            top + this.cellHeight <= p.scrollTop + p.clientHeight));
    }
    setScrollTop(next) {
      if (!Number.isFinite(next)) return;
      const prev = this.port.scrollTop || 0;
      this.programmaticScroll = true;
      try {
        this.port.scrollTop = next;
        const applied = this.port.scrollTop || 0;
        this.lastScrollTop = applied;
        if (Math.abs(applied - prev) > 0.01) {
          this.programmaticScrollTarget = applied;
          this.programmaticScrollUntil = this.now() + 120;
        }
      } finally {
        this.programmaticScroll = false;
      }
    }
    captureHistoryAnchor() {
      const children = this.historyElement?.children;
      if (!children?.length || typeof this.port.getBoundingClientRect !== "function")
        return null;
      const pr = this.port.getBoundingClientRect();
      if (!Number.isFinite(pr?.top)) return null;
      if (pr.height === 0 && !this.port.clientHeight) return null;
      let lo = 0,
        hi = children.length - 1,
        best = 0;
      while (lo <= hi) {
        const mid = (lo + hi) >> 1,
          r = children[mid]?.getBoundingClientRect?.();
        if (!r || !Number.isFinite(r.bottom)) break;
        if (r.bottom > pr.top + 1) {
          best = mid;
          hi = mid - 1;
        } else lo = mid + 1;
      }
      const node = children[best],
        rect = node?.getBoundingClientRect?.();
      if (!node || !rect || !Number.isFinite(rect.top)) return null;
      let lastVisibleIndex = best;
      const portBottom = Number.isFinite(pr.bottom)
        ? pr.bottom
        : pr.top + (this.port.clientHeight || 0);
      if (Number.isFinite(portBottom) && portBottom > pr.top) {
        let vlo = best,
          vhi = children.length - 1;
        while (vlo <= vhi) {
          const mid = (vlo + vhi) >> 1,
            r = children[mid]?.getBoundingClientRect?.();
          if (!r || !Number.isFinite(r.top)) break;
          if (r.top < portBottom - 1) {
            lastVisibleIndex = mid;
            vlo = mid + 1;
          } else vhi = mid - 1;
        }
      }
      return {
        node,
        top: rect.top,
        offset: rect.top - pr.top,
        index: best,
        lastVisibleIndex,
      };
    }
    restoreHistoryAnchor(anchor, fallbackDelta = 0) {
      let delta = null;
      if (
        anchor?.node &&
        anchor.node.isConnected !== false &&
        typeof anchor.node.getBoundingClientRect === "function"
      ) {
        const after = anchor.node.getBoundingClientRect()?.top;
        if (Number.isFinite(after)) {
          const afterPr = this.port.getBoundingClientRect?.();
          if (
            Number.isFinite(anchor.offset) &&
            afterPr &&
            Number.isFinite(afterPr.top) &&
            !(afterPr.height === 0 && !this.port.clientHeight)
          ) {
            delta = after - afterPr.top - anchor.offset;
          } else if (Number.isFinite(anchor.top)) {
            delta = after - anchor.top;
          }
        }
      }
      if (delta === null && Number.isFinite(fallbackDelta)) delta = fallbackDelta;
      if (delta) this.setScrollTop((this.port.scrollTop || 0) + delta);
    }
    returnToLive() {
      if (this.historyWindowed) {
        this.resetHistory();
        this.guard(() => this.loadHistory());
      }
      this.scrollBottom();
    }
    restoreScroll() {
      if (!this.savedScroll || this.stick || !this.isVisible()) return;
      if (this.port.scrollHeight === 0 && this.port.clientHeight === 0) return;
      const saved = this.savedScroll;
      this.savedScroll = null;
      const pr = this.port.getBoundingClientRect?.();
      if (
        saved.anchor?.node &&
        saved.anchor.node.isConnected !== false &&
        typeof saved.anchor.node.getBoundingClientRect === "function" &&
        pr &&
        Number.isFinite(pr.top) &&
        !(pr.height === 0 && !this.port.clientHeight)
      ) {
        this.restoreHistoryAnchor(saved.anchor, 0);
      } else {
        this.setScrollTop(saved.top);
      }
      if (!this.fit && saved.left) {
        this.port.scrollLeft = saved.left;
        this.lastScrollLeft = this.port.scrollLeft || 0;
      }
      this.syncLatest();
    }
    scrollBottom() {
      this.savedScroll = null;
      this.setScrollTop(this.port.scrollHeight);
      this.stick = true;
      this.root.dataset.liveBottom = "true";
      this.latestButton.hidden = true;
      this.syncQuestion();
    }
    async open() {
      const generation = this.generation;
      let result;
      try {
        result = await this.options.connect({ sessionId: this.session });
      } catch (e) {
        if (generation === this.generation)
          this.disconnect("disconnected", e.message);
        return;
      }
      const {
        socket,
        credentials,
        channel: warmChannel,
        messages,
      } = result || {};
      if (this.disposed || generation !== this.generation) {
        socket?.close();
        return;
      }
      if (!socket || !credentials) {
        this.error(Error("Invalid terminal connection factory"));
        return;
      }
      if (socket.readyState === 2 || socket.readyState === 3 || socket.closed) {
        this.disconnect("disconnected", "Disconnected");
        return;
      }
      this.socket = socket;
      this.lastRx = Date.now();
      this.connectionTimer = patient(() => {
        if (generation === this.generation)
          this.disconnect("disconnected", "Terminal connection timed out");
      }, 15000);
      socket.binaryType = "arraybuffer";
      let phase = warmChannel ? 1 : 0,
        channel = warmChannel;

      const onMessage = (e) => {
        if (generation !== this.generation || this.disposed) return;
        this.lastRx = Date.now();
        if (this.keepaliveDeadTimer) {
          this.keepaliveDeadTimer.clear();
          this.keepaliveDeadTimer = null;
        }
        if (this.ready && this.isVisible()) this.scheduleKeepalive();
        try {
          if (phase === 0) {
            const challenge = JSON.parse(e.data),
              nonce = crypto.getRandomValues(new Uint8Array(32));
            if (challenge.version !== 2)
              throw Error("Unsupported terminal protocol");
            channel = new C.Channel(
              C.sha256(C.unhex(credentials.credential)),
              C.concat(C.unhex(challenge.challenge), nonce),
            );
            this.channel = channel;
            socket.send(
              JSON.stringify({
                device_id: credentials.device_id,
                token: null,
                client_nonce: C.hex(nonce),
              }),
            );
            socket.send(
              channel.seal(C.enc.encode('{"label":"Live terminal"}')),
            );

            this.send(
              2,
              C.concat(
                T.v(1),
                T.v(1),
                T.v((1n << 56n) | (1n << 24n) | 1n | 4n | 512n | 4096n | 8192n),
                T.v(0),
                T.text("krill-mobile-grid"),
              ),
            );
            this.guard(() => this.role(Uint8Array.from([0, 2, 0])));
            this.send(
              0x10,
              C.concat(T.v(this.session), Uint8Array.from([0, 0])),
            );
            this.prefit();
            phase = 1;
            return;
          }
          const bytes = channel.open(e.data);
          if (phase === 1) {
            JSON.parse(new TextDecoder().decode(bytes));
            phase = 2;
            return;
          }
          if (phase === 2) {
            if (bytes[4] !== 1) throw Error("Unexpected terminal handshake");
            const hello = T.reader(bytes.slice(5));
            hello.n();
            hello.n();
            const feats = hello.u();
            this.modesSupported = !!(feats & 8192n);
            this.historyViewSupported = !!(feats & (1n << 24n));
            phase = 3;
            return;
          }
          if (
            bytes.length < 5 ||
            new DataView(bytes.buffer, bytes.byteOffset).getUint32(0, true) !==
              bytes.length - 4
          )
            throw Error("Invalid screen frame");
          const body = bytes.slice(5),
            r = T.reader(body);
          switch (bytes[4]) {
            case 0x20:
              this.attached = { seq: r.u(), revision: r.u() };
              break;
            case 0x21: {
              try {
                this.screenComplete = false;
                const result = T.update(body, this.model);
                if (!result.done) this.syncQuestion();
                for (const y of result.dirty) this.dirty.add(y);
                if (result.done) {
                  this.resyncErrors = 0;
                  this.screenComplete = true;
                  this.historyVersion = (this.historyVersion || 0) + 1;
                  this.connectionTimer?.clear();
                  this.connectionTimer = null;
                  const first = !this.ready;
                  this.ready = true;
                  this.scheduleKeepalive();
                  this.previewPending = false;
                  this.updatePreview();
                  this.syncFocusedInput();
                  this.maybeLoadInitialHistory();
                  if (first && this.autoFit && !this.fit && this.isVisible())
                    this.guard(() => this.fitToPhone(true, false));
                  this.schedule();
                  if (uncertainInputs.has(this.stateKey)) {
                    this.recoverButton.hidden = false;
                    this.status(
                      "ready",
                      "Input delivery is uncertain; input will not be resent.",
                    );
                  } else if (!this.contextBlocked)
                    this.status(
                      "ready",
                      `${this.model.cols} × ${this.model.lines}`,
                    );
                  if (this.model.title !== this.title) {
                    this.title = this.model.title;
                    this.options.onTitle?.(this.title || "");
                  }
                  this.syncQuestion();
                }
              } catch (error) {
                try {
                  this.send(0x11);
                } catch {}
                if (this.ready && (this.resyncErrors = (this.resyncErrors || 0) + 1) <= 3)
                  break;
                throw error;
              }
              break;
            }
            case 0x26:
              this.receiveHistory(T.history(body));
              break;
            case 0x2d:
              this.receiveHistoryView(T.historyView(body));
              break;
            case 0x27: {
              const id = r.n(),
                result = r.n(2),
                pending = this.pendingInputs.get(id);
              if (!pending) break;
              this.pendingInputs.delete(id);
              pending.timer.clear();
              clearTimeout(pending.slowTimer);
              if (result) {
                this.inputWaiting = false;
                const error = Error(
                  "Terminal input rejected. Resume input, then re-enter rejected text; it will not be resent.",
                );
                this.contextBlocked = true;
                this.invalidateInput();
                this.recoverButton.hidden = false;
                pending.reject(error);
                this.error(error);
              } else {
                pending.resolve();
                if (!this.pendingInputs.size) {
                  this.inputWaiting = false;
                  this.previewPending = false;
                  this.updatePreview();
                  if (!this.contextBlocked)
                    this.status(
                      "ready",
                      `${this.model.cols} × ${this.model.lines}`,
                    );
                }
              }
              break;
            }
            case 0x2b: {
              if (!this.modesSupported) break;
              this.termModes = { kitty: r.byte(), flags: r.n(65535) };
              r.end();
              this.applyModes();
              break;
            }
            case 0x2c: {
              const result = r.n(3),
                pending = this.pendingRoles.shift();
              if (pending) {
                pending.timer.clear();
                if (result) pending.reject(Error("Terminal resize rejected"));
                else pending.resolve();
              } else if (result) throw Error("Terminal role rejected");
              break;
            }
            case 0x24:
              this.disconnect("ended", "Session ended");
              break;
            case 0x25:
              this.disconnect("error", "Session unavailable");
              break;
          }
        } catch (error) {
          this.error(error);
          if (phase < 3) socket.close();
        }
      };
      this.listen(socket, "message", onMessage);
      this.listen(socket, "close", (e) => {
        if (generation === this.generation)
          this.disconnect(
            e.code === 1008 ? "denied" : "disconnected",
            e.code === 1008
              ? "Terminal authentication rejected"
              : "Disconnected",
          );
      });
      this.listen(socket, "error", () => {
        if (generation === this.generation)
          this.disconnect("disconnected", "Live terminal connection failed");
      });
      try {
        if (warmChannel) {
          this.channel = warmChannel;
          this.guard(() => this.role(Uint8Array.from([0, 2, 0])));
          this.send(0x10, C.concat(T.v(this.session), Uint8Array.from([0, 0])));
          this.prefit();
        }
        if (Array.isArray(messages))
          for (const data of messages.splice(0)) onMessage({ data });
      } catch (error) {
        this.error(error);
        if (phase < 3) socket.close();
      }
    }
    send(kind, body) {
      if (!this.socket || this.socket.readyState !== 1 || !this.channel) {
        const err = Error("Terminal disconnected");
        err.disconnected = true;
        throw err;
      }
      this.socket.send(this.channel.seal(T.frame(kind, body)));
    }

    revealCursor() {
      const c = this.model.cursor,
        p = this.port;
      if (this.disposed || !c?.visible) return;
      // 커서 아래의 입력창 테두리·상태줄까지 보여 주되 커서는 가리지 않는다.
      let last = this.model.lines - 1;
      while (
        last > c.line &&
        !this.model.rows[last]?.some((cell) => cell.text.trim())
      )
        last--;
      const origin = this.canvas.offsetTop || 0,
        top = origin + c.line * this.cellHeight,
        bottom = origin + (last + 1) * this.cellHeight;
      if (top < p.scrollTop || bottom > p.scrollTop + p.clientHeight)
        this.setScrollTop(Math.max(origin, Math.min(top, bottom - p.clientHeight)));
    }
    input(text, { reveal = true, question = false } = {}) {
      if (this.disposed || this.retired || !this.ready)
        return Promise.reject(Error("Wait for the live terminal to connect"));
      if (
        this.inputActive === false ||
        !(
          this.isVisible() ||
          (question &&
            this.questionActive &&
            globalThis.document?.visibilityState !== "hidden")
        ) ||
        this.contextBlocked ||
        this.pasteReview
      )
        return Promise.reject(Error("Resume terminal input before sending"));
      if (this.historyWindowed) this.returnToLive();
      if (reveal) this.revealCursor();
      const bytes = C.enc.encode(text),
        id = ++this.inputId;
      if (bytes.length > 65536)
        return Promise.reject(Error("Input is too large (maximum 64 KiB)"));
      return new Promise((resolve, reject) => {
        const pending = {
          resolve,
          reject,
          slowTimer: setTimeout(() => {
            if (this.pendingInputs.has(id) && !this.contextBlocked) {
              this.inputWaiting = true;
              this.status("ready", "Waiting for input confirmation…");
            }
          }, 1000),
          timer: patient(() => {
            if (this.pendingInputs.has(id))
              this.disconnect("disconnected", "Input confirmation timed out");
          }, 10000),
        };
        this.pendingInputs.set(id, pending);
        if (this.liveQuestion) this.questionSentKey = this.liveQuestion.key;
        this.syncQuestion();
        try {
          this.send(0x13, C.concat(T.v(id), T.v(bytes.length), bytes));
        } catch (e) {
          this.pendingInputs.delete(id);
          pending.timer.clear();
          clearTimeout(pending.slowTimer);
          this.contextBlocked = true;
          this.invalidateInput();
          this.recoverButton.hidden = false;
          reject(e);
        }
      });
    }
    role(body) {
      return new Promise((resolve, reject) => {
        const pending = {
          resolve,
          reject,
          timer: patient(() => {
            this.socket?.close();
            this.disconnect("disconnected", "Terminal resize timed out");
          }, 5000),
        };
        this.pendingRoles.push(pending);
        try {
          this.send(0x17, body);
        } catch (e) {
          this.pendingRoles.pop();
          pending.timer.clear();
          reject(e);
        }
      });
    }
    syncDisplayMode() {
      this.fitButton.title = translate(
        this.fit ? "Match Desktop" : "Fit to Phone",
      );
      this.fitButton.setAttribute("aria-label", this.fitButton.title);
      this.fitButton.setAttribute("aria-pressed", String(this.fit));
      this.fitButton.replaceChildren(
        icon(this.fit ? "smartphone" : "monitor"),
        this.fitButton.title,
      );
    }
    async fitToPhone(enabled = !this.fit, save = true) {
      if (!this.ready) throw Error("Wait for the live terminal to connect");
      if (this.fitPending || enabled === this.fit) return;
      const generation = this.generation;
      this.fitPending = true;
      this.fitButton.disabled = true;
      try {
        if (enabled) await this.resize(true);
        else await this.role(Uint8Array.from([0, 2, 0]));
        if (this.disposed || generation !== this.generation) return;
        const nextFit = String(enabled),
          fitChanged = this.root.dataset.fit !== nextFit,
          anchor = !this.stick && fitChanged ? this.captureHistoryAnchor() : null;
        this.fit = enabled;
        this.root.dataset.fit = nextFit;
        this.syncDisplayMode();
        if (enabled) {
          this.stopMomentum();
          this.port.scrollLeft = this.lastScrollLeft = 0;
        }
        if (!this.stick && anchor) this.restoreHistoryAnchor(anchor, 0);
        if (save) {
          this.autoFit = enabled;
          this.options.onPreferenceChange?.({ fitToPhone: enabled });
        }
        if (!this.contextBlocked)
          this.status("ready", `${this.model.cols} × ${this.model.lines}`);
      } finally {
        this.fitPending = false;
        this.fitButton.disabled = false;
        this.queueFit();
      }
    }

    fitSize() {
      const p = this.port;
      if (!p.clientWidth) return null;
      const keyboard = this.root.dataset.keyboardOpen === "true",
        rowsFor = (n) =>
          Math.max(10, Math.min(200, Math.floor(n / this.cellHeight))),
        cols = Math.max(
          10,
          Math.min(2048, Math.floor((p.clientWidth - 2) / this.cellWidth)),
        ),
        fullH = p.clientHeight + (this.keyboardInset || 0),
        rows = !p.clientHeight
          ? this.model.lines
          : keyboard
            ? rowsFor(
                this.fitHeight != null && Math.abs(fullH - this.fitHeight) <= 60
                  ? this.fitHeight
                  : fullH,
              )
            : rowsFor((this.fitHeight = p.clientHeight));
      return { cols, rows };
    }
    async resize(force = false) {
      if (!this.isVisible()) return;
      const size = this.fitSize();
      if (!size) return;
      const { cols, rows } = size;
      if (this.resizePending) return this.resizePending;
      if (!force && cols === this.model.cols && rows === this.model.lines)
        return;
      const pending = (this.resizePending = this.role(
        C.concat(T.v(1), T.v(cols), T.v(rows)),
      ));
      try {
        await pending;
      } finally {
        if (this.resizePending === pending) this.resizePending = null;
      }
    }

    prefit() {
      if (
        !this.isVisible() ||
        !this.autoFit ||
        this.fit ||
        this.resizePending ||
        !this.port.clientHeight
      )
        return;
      const size = this.fitSize();
      if (!size) return;
      const pending = this.role(
          C.concat(T.v(1), T.v(size.cols), T.v(size.rows)),
        ),
        clear = () => {
          if (this.resizePending === pending) this.resizePending = null;
        };
      pending.then(clear, clear);
      this.resizePending = pending;
    }
    historyThreshold() {
      return Math.max(
        this.cellHeight * 6,
        (this.port.clientHeight || 0) * 3,
        Math.min(
          (this.port.clientHeight || this.cellHeight) * 6,
          (this.historyVelocity || 0) *
            Math.max(250, (this.historyRtt || 0) * 2),
        ),
      );
    }
    clearPendingHistory() {
      const pending = this.historyPending;
      this.historyPending = null;
      this.historyReplacing = false;
      this.historyQueued = null;
      if (
        pending &&
        !this.historyRows.length &&
        !this.historyEnd &&
        this.historyLoadedVersion < 0
      )
        this.historyNeedsInitialLoad = true;
      if (this.historyButton) this.historyButton.disabled = this.historyEnd;
      if (this.historyStatus)
        this.historyStatus.textContent = translate(
          this.historyEnd
            ? "Beginning of saved output"
            : "Scroll up for earlier output",
        );
    }
    expireStaleHistory() {
      if (
        this.historyPending &&
        this.now() - this.historyPending.started >= 10000
      )
        this.clearPendingHistory();
    }
    maybeLoadInitialHistory() {
      this.expireStaleHistory();
      if (
        this.historyNeedsInitialLoad &&
        this.ready &&
        this.isVisible() &&
        this.port.clientHeight &&
        !this.alt &&
        !this.historyPending
      )
        this.guard(() => this.loadHistory());
    }
    warmHistory() {
      if (
        this.alt ||
        this.historyWarmTimer ||
        !this.isVisible() ||
        !this.port.clientHeight ||
        !this.stick ||
        this.historyEnd ||
        this.historyWindowed ||
        this.historyRows.length >= 900
      )
        return;
      this.historyWarmTimer = setTimeout(() => {
        this.historyWarmTimer = null;
        if (
          this.stick &&
          !this.alt &&
          this.isVisible() &&
          !this.historyWindowed &&
          this.historyRows.length < 900
        )
          this.guard(() =>
            this.loadHistory(
              false,
              false,
              Math.min(300, 900 - this.historyRows.length),
            ),
          );
      }, 0);
    }
    resetHistory() {
      clearTimeout(this.historyWarmTimer);
      this.historyWarmTimer = null;
      this.historySource = null;
      this.historySkip = 0;
      this.historyTotal = null;
      this.historyHotTotal = null;
      this.historyViewActive = false;
      this.historyViewToken = 0n;
      this.historyWindowStart = 0;
      this.historyWindowEnd = 0;
      this.historySeam = null;
      this.historyPending = null;
      this.historyQueued = null;
      this.historyNeedsInitialLoad = true;
      this.historyRows = [];
      this.historyEnd = false;
      this.historyWindowed = false;
      this.historyReplacing = false;
      this.historyLoadedVersion = -1;
      this.canvas.hidden = this.textLayer.hidden = false;
      this.historyElement.textContent = "";
      this.historyElement.hidden = !!this.alt;
      this.historyControls.hidden = true;
    }

    loadHistory(reveal = false, refresh = false, count = 300) {
      if (!this.ready || this.disposed || (this.alt && reveal !== true)) return;
      this.expireStaleHistory();
      if (this.historyPending) {
        if (reveal === true || refresh)
          this.historyQueued = {
            reveal: !!(this.historyQueued?.reveal || reveal === true),
            refresh: !!(this.historyQueued?.refresh || refresh),
          };
        return;
      }
      refresh =
        refresh ||
        (this.historyEnd &&
          !this.historyRows.length &&
          this.historyLoadedVersion !== (this.historyVersion || 0));
      if (this.historyEnd && !refresh) return;
      this.historyNeedsInitialLoad = false;

      this.historyReveal = reveal === true;
      if (this.historyReveal || this.historyRows.length)
        this.historyControls.hidden = false;

      if (refresh) {
        this.historyReplacing = true;
        this.historyViewActive = false;
        this.historyViewToken = 0n;
        this.historyWindowStart = 0;
        this.historyWindowEnd = 0;
        this.historySeam = null;
        count = Math.min(1000, Math.max(count, this.historyRows.length));
      }
      const req = ++this.historyId;
      this.historyButton.disabled = true;
      this.historyStatus.textContent = translate("Loading earlier output…");
      // Keep idle/live-bottom warming on stateless 0x12 reads (0 daemon RAM retained);
      // lazily upgrade to frozen deduplicated 0x18 HistoryView once the user actually scrolls up into cold pages.
      const useView =
        this.historyViewSupported &&
        !refresh &&
        !this.historyReplacing &&
        (!this.stick || reveal === true) &&
        (this.historyViewActive ||
          this.historySource !== null ||
          this.historyWindowed ||
          this.historyWindowEnd > 0);
      if (useView) {
        const opening = !this.historyViewActive,
          view = opening ? 0n : this.historyViewToken || 0n,
          skip = opening
            ? Math.max(this.historyRows.length, this.historyWindowEnd || 0)
            : this.historyWindowEnd || 0;
        this.historyPending = {
          req,
          view,
          skip,
          count,
          opening,
          direction: "older",
          refresh: false,
          reveal: this.historyReveal,
          replace: this.historyReplacing,
          started: this.now(),
          version: this.historyVersion || 0,
        };
        try {
          this.send(
            0x18,
            C.concat(T.v(req), T.v(view), T.v(skip), T.v(count)),
          );
        } catch (e) {
          this.clearPendingHistory();
          throw e;
        }
        return;
      }
      const source = refresh ? null : this.historySource,
        skip = refresh ? 0 : this.historySkip;
      this.historyPending = {
        req,
        source,
        skip,
        refresh,
        reveal: this.historyReveal,
        replace: this.historyReplacing,
        started: this.now(),
        version: this.historyVersion || 0,
      };
      try {
        this.send(
          0x12,
          C.concat(
            T.v(req),
            source === null ? T.v(0) : C.concat(T.v(1), T.v(source)),
            T.v(skip),
            T.v(count),
          ),
        );
      } catch (e) {
        this.clearPendingHistory();
        throw e;
      }
    }

    loadNewerHistory(count = 300) {
      if (
        !(this.historyViewActive || (this.historyWindowed && this.historyViewSupported)) ||
        !this.ready ||
        this.disposed ||
        this.alt ||
        !(this.historyWindowStart > 0)
      )
        return;
      this.expireStaleHistory();
      if (this.historyPending) return;
      const opening = !this.historyViewActive,
        seam = this.historySeam,
        base =
          seam &&
          seam.coldStart > seam.hotEnd &&
          this.historyWindowStart === seam.coldStart
            ? seam.hotEnd
            : this.historyWindowStart,
        floor =
          seam &&
          seam.coldStart > seam.hotEnd &&
          this.historyWindowStart > seam.coldStart
            ? seam.coldStart
            : 0,
        want = Math.min(count, base - floor),
        skip = base - want,
        req = ++this.historyId,
        view = opening ? 0n : this.historyViewToken || 0n;
      this.historyPending = {
        req,
        view,
        skip,
        count: want,
        opening,
        targetEnd: base,
        direction: "newer",
        refresh: false,
        reveal: false,
        replace: false,
        started: this.now(),
        version: this.historyLoadedVersion,
      };
      try {
        this.send(0x18, C.concat(T.v(req), T.v(view), T.v(skip), T.v(want)));
      } catch (e) {
        this.clearPendingHistory();
        throw e;
      }
    }

    logicalLines(rows) {
      const textOf = (row) =>
        row
          .map((c) => (c.flags & 16 ? "" : c.flags & 256 ? " " : c.text))
          .join("");
      const out = [];
      for (let i = 0; i < rows.length; ) {
        const start = i;
        let text = textOf(rows[i]);
        while (
          i + 1 < rows.length &&
          rows[i].length > 0 &&
          (rows[i][rows[i].length - 1].flags & 1024) !== 0
        ) {
          i++;
          text += textOf(rows[i]);
        }
        const tailWrapped =
          rows[i].length > 0 && (rows[i][rows[i].length - 1].flags & 1024) !== 0;
        out.push({ text: text.trimEnd(), start, end: i + 1, tailWrapped });
        i++;
      }
      return out;
    }

    stripReflowedSeam(olderChron, replySkip, replyLen) {
      const seam = this.historySeam;
      if (!seam || seam.resolved || !olderChron.length || !seam.hotLines.length)
        return olderChron;
      const cold = this.logicalLines(olderChron),
        hot = seam.hotLines,
        limit = seam.cursor;
      if (!cold.length || limit <= 0) {
        seam.resolved = true;
        return olderChron;
      }
      const lineMatch = (hotLine, coldLine, ci, hi) =>
        hotLine.text === coldLine.text ||
        (coldLine.tailWrapped &&
          ci === cold.length - 1 &&
          hotLine.text.startsWith(coldLine.text)) ||
        (ci === 0 &&
          coldLine.text.length >= 4 &&
          (hotLine.text.endsWith(coldLine.text) ||
            hotLine.text.startsWith(coldLine.text))) ||
        (hi === 0 &&
          hotLine.text.length >= 4 &&
          coldLine.text.endsWith(hotLine.text));
      let anchorH = -1,
        anchorC = -1;
      const maxProbe = seam.matched ? 1 : Math.min(cold.length, 64);
      for (let off = 0; off < maxProbe && anchorH < 0; off++) {
        const startC = cold.length - 1 - off,
          probe = cold[startC];
        if (!probe.text && cold.length > 1) continue;
        for (let h = limit - 1; h >= 0; h--) {
          if (!lineMatch(hot[h], probe, startC, h)) continue;
          let ok = true,
            checked = 1;
          for (let k = 1; k < Math.min(6, startC + 1, h + 1); k++) {
            const ci = startC - k,
              hi = h - k;
            if (!lineMatch(hot[hi], cold[ci], ci, hi)) {
              ok = false;
              break;
            }
            checked++;
          }
          if (ok && (checked >= 2 || probe.text.length >= 12 || startC === 0)) {
            anchorH = h;
            anchorC = startC;
            break;
          }
        }
      }
      if (anchorH < 0) {
        seam.resolved = true;
        return olderChron;
      }
      seam.matched = true;
      let c = anchorC,
        h = anchorH;
      while (c >= 0 && h >= 0) {
        if (!lineMatch(hot[h], cold[c], c, h)) break;
        c--;
        h--;
      }
      const firstMatchedIdx = c + 1;
      if (firstMatchedIdx >= cold.length) {
        seam.resolved = true;
        return olderChron;
      }
      const cutRow = cold[firstMatchedIdx].start;
      seam.coldStart = replySkip + (replyLen - cutRow);
      seam.cursor =
        c < 0 && h + 1 >= 0 && hot[h + 1] && cold[0].text !== hot[h + 1].text
          ? h + 2
          : Math.max(0, h + 1);
      if (cutRow > 0 || seam.cursor === 0) seam.resolved = true;
      return olderChron.slice(0, cutRow);
    }

    historyRow(row, styled = true) {
      const out = [];
      let run = "",
        cur = null;
      const flush = () => {
        if (!run) return;
        if (!cur.w && !cur.fg && !cur.bg && !cur.st) out.push(run);
        else {
          const s = make("span", null, run),
            st = cur.st;
          if (cur.w) s.style.letterSpacing = "var(--wide-spacing)";
          if (cur.fg) s.style.color = cur.fg;
          if (cur.bg) s.style.backgroundColor = cur.bg;
          if (st & 1) s.style.fontWeight = "600";
          if (st & 2) s.style.fontStyle = "italic";
          if (st & 128) s.style.opacity = ".65";
          if (st & 96) {
            s.style.textDecoration =
              `${st & 32 ? "underline " : ""}${st & 64 ? "line-through" : ""}`.trim();
            if (cur.ul) s.style.textDecorationColor = cur.ul;
          }
          out.push(s);
        }
        run = "";
      };
      for (const c of row) {
        if (c.flags & 16) continue;
        const f = c.flags,
          w = !!(f & 8) && !(f & 256),
          st = !styled || f & 256 ? 0 : (f & 227) | (f & 512 ? 32 : 0),
          fg =
            !styled || f & 256
              ? null
              : f & 4
                ? color(c.bg, BG)
                : color(c.fg, null),
          bg = !styled
            ? null
            : f & 4
              ? color(c.fg, FG)
              : color(c.bg, null),
          ul = st & 32 ? color(c.underline, null) : null,
          k = `${w ? 1 : 0}|${fg || ""}|${bg || ""}|${ul || ""}|${st}`;
        if (!cur || cur.k !== k) {
          flush();
          cur = { k, w, fg, bg, ul, st };
        }
        run += f & 256 ? " " : c.text;
      }
      flush();
      return out;
    }

    receiveHistoryView(reply) {
      const pending = this.historyPending;
      if (!pending || reply.req !== pending.req) return;
      if (this.alt && !pending.reveal) {
        this.historyPending = null;
        this.historyReplacing = false;
        return;
      }
      this.historyPending = null;
      this.historyRtt = this.now() - pending.started;
      this.historyReplacing = false;
      if (reply.status !== 0) {
        if (reply.status === 2) {
          if (!this.stick && this.historyRows.length && !pending.reveal) {
            this.historyViewActive = false;
            this.historyViewToken = 0n;
            if (pending.direction === "older" && !pending.opening) {
              this.guard(() => this.loadHistory(false));
            } else if (pending.direction === "newer" && !pending.opening) {
              this.guard(() => this.loadNewerHistory(pending.count));
            } else {
              this.historyButton.disabled = this.historyEnd;
              this.historyStatus.textContent = translate(
                this.historyEnd
                  ? "Beginning of saved output"
                  : "Scroll up for earlier output",
              );
              this.syncLatest();
            }
            return;
          }
          this.resetHistory();
          if (!this.alt) this.guard(() => this.loadHistory(pending.reveal));
          return;
        }
        if (pending.direction === "older") this.historyEnd = true;
        this.historyButton.disabled = this.historyEnd;
        this.historyStatus.textContent = translate(
          this.historyEnd
            ? "Beginning of saved output"
            : "Scroll up for earlier output",
        );
        this.syncLatest();
        return;
      }
      this.historyViewActive = true;
      this.historyViewToken = reply.view;
      if (pending.opening && pending.direction !== "newer") {
        if (!this.historyWindowed) {
          this.historyWindowStart = 0;
          this.historyWindowEnd = pending.skip;
        }
        if (!this.historySeam) {
          const hotLines = [
            ...this.logicalLines(this.historyRows),
            ...this.logicalLines(this.model.rows || []),
          ];
          this.historySeam = {
            hotEnd: pending.skip,
            coldStart: pending.skip,
            resolved: hotLines.length === 0,
            matched: false,
            hotLines,
            cursor: hotLines.length,
          };
        }
      }
      const reveal = this.historyReveal,
        following = this.stick,
        makeLine = (row) => {
          const line = make("span", "terminal-history-row");
          line.append(...this.historyRow(row), "\n");
          return line;
        };
      if (pending.direction === "newer") {
        const targetEnd = pending.targetEnd ?? this.historyWindowStart,
          replyEnd = reply.skip + reply.rows.length;
        if (reply.rows.length > 0 && replyEnd < targetEnd) {
          const gapCount = Math.min(300, targetEnd - replyEnd),
            req = ++this.historyId;
          this.historyPending = {
            req,
            view: this.historyViewToken,
            skip: replyEnd,
            count: gapCount,
            targetEnd,
            direction: "newer",
            refresh: false,
            reveal: false,
            replace: false,
            started: this.now(),
            version: this.historyLoadedVersion,
          };
          this.guard(() =>
            this.send(
              0x18,
              C.concat(
                T.v(req),
                T.v(this.historyViewToken),
                T.v(replyEnd),
                T.v(gapCount),
              ),
            ),
          );
          return;
        }
        const take = Math.min(
          reply.rows.length,
          Math.max(0, targetEnd - reply.skip),
        );
        if (take > 0) {
          const newerChron = reply.rows.slice(0, take).reverse(),
            anchor = this.captureHistoryAnchor(),
            combined = [...this.historyRows, ...newerChron],
            rawOverflow = Math.max(0, combined.length - 1000),
            overflow =
              !following && anchor
                ? Math.min(rawOverflow, Math.max(0, anchor.index))
                : rawOverflow,
            keepNode =
              overflow > 0 ? this.historyElement.children[overflow] : null,
            beforeKeepTop = keepNode?.getBoundingClientRect?.()?.top;
          this.historyRows = combined.slice(overflow);
          this.historyWindowStart = reply.skip;
          const seam = this.historySeam;
          let nextEnd = this.historyWindowEnd - overflow;
          if (
            seam &&
            seam.coldStart > seam.hotEnd &&
            this.historyWindowEnd > seam.coldStart &&
            nextEnd < seam.coldStart
          ) {
            nextEnd = seam.hotEnd - (seam.coldStart - nextEnd);
          }
          this.historyWindowEnd = Math.max(this.historyWindowStart, nextEnd);
          if (overflow > 0) this.historyEnd = false;
          this.historyWindowed = this.historyWindowStart > 0;
          this.canvas.hidden = this.textLayer.hidden = this.historyWindowed;
          for (let i = 0; i < overflow; i++)
            this.historyElement.children[0]?.remove();
          this.historyElement.append(...newerChron.map(makeLine));
          const afterKeepTop = keepNode?.getBoundingClientRect?.()?.top,
            measuredDelta =
              Number.isFinite(beforeKeepTop) && Number.isFinite(afterKeepTop)
                ? afterKeepTop - beforeKeepTop
                : null;
          this.restoreHistoryAnchor(
            anchor,
            measuredDelta ?? -overflow * (this.cellHeight || 18),
          );
        }
        this.historyButton.disabled = this.historyEnd;
        this.historyStatus.textContent = translate(
          this.historyEnd
            ? "Beginning of saved output"
            : "Scroll up for earlier output",
        );
        this.syncLatest();
        if (
          take > 0 &&
          this.historyWindowStart > 0 &&
          this.port.scrollHeight - this.port.scrollTop - this.port.clientHeight <
            this.historyThreshold()
        )
          this.guard(() => this.loadNewerHistory());
        return;
      }

      this.historyLoadedVersion = pending.version;
      if (reveal && this.alt) this.historyElement.hidden = false;
      if (pending.replace) {
        const freshChron = reply.rows.slice().reverse(),
          prev = {
            source: null,
            skip: this.historyWindowEnd,
            end: this.historyEnd,
            total: this.historyTotal,
            viewMode: true,
          };
        this.historyTotal = reply.total;
        if (
          !reveal &&
          this.mergeRefresh({ ...reply, rows: freshChron }, following, prev)
        ) {
          this.historyWindowStart = 0;
          this.historyWindowEnd = this.historyRows.length;
          this.historyEnd =
            reply.complete && this.historyWindowEnd >= reply.total;
        } else {
          const prevCanvasTop = this.canvas.offsetTop ?? this.port.scrollHeight,
            prevTop = this.port.scrollTop || 0,
            distFromCanvas = prevCanvasTop - prevTop;
          this.historyWindowStart = 0;
          this.historyWindowEnd = freshChron.length;
          this.historyWindowed = false;
          this.historyEnd =
            reply.complete && this.historyWindowEnd >= reply.total;
          this.historyRows = freshChron.slice(0, 1000);
          this.historyElement.hidden = this.alt && !reveal;
          this.historyControls.hidden =
            (this.alt && !reveal) || !this.historyRows.length;
          this.canvas.hidden = this.textLayer.hidden = false;
          this.historyElement.replaceChildren(...this.historyRows.map(makeLine));
          if (following && !reveal) this.scrollBottom();
          else {
            const delta =
              (this.canvas.offsetTop ?? this.port.scrollHeight) - prevCanvasTop;
            if (delta) {
              const maxTop = Math.max(
                0,
                (this.port.scrollHeight || 0) - (this.port.clientHeight || 0),
              );
              this.setScrollTop(Math.max(0, Math.min(maxTop, prevTop + delta)));
            }
          }
        }
      } else {
        const overlap = Math.max(0, pending.skip - reply.skip),
          freshNewestFirst =
            overlap < reply.rows.length ? reply.rows.slice(overlap) : [];
        let olderChron = freshNewestFirst.reverse();
        if (olderChron.length && this.historySeam && !this.historySeam.resolved) {
          olderChron = this.stripReflowedSeam(
            olderChron,
            reply.skip,
            reply.rows.length,
          );
        }
        if (reply.skip === 0) this.historyTotal = reply.total;
        this.historyWindowEnd = Math.max(
          this.historyWindowEnd,
          reply.skip + reply.rows.length,
        );
        this.historyEnd =
          (reply.complete && this.historyWindowEnd >= reply.total) ||
          (!olderChron.length &&
            (!this.historySeam || this.historySeam.resolved) &&
            (reply.complete || !reply.rows.length));
        if (!olderChron.length && !this.historyEnd && reply.rows.length > 0) {
          this.guard(() => this.loadHistory(reveal));
          return;
        }
        if (olderChron.length) {
          const before = this.canvas.offsetTop ?? this.port.scrollHeight,
            beforeScrollHeight = this.port.scrollHeight,
            firstChild = this.historyElement.children[0],
            firstChildTop = firstChild?.getBoundingClientRect?.()?.top,
            anchor = this.captureHistoryAnchor(),
            combined = [...olderChron, ...this.historyRows],
            keep =
              !following && !reveal && anchor
                ? Math.max(
                    1000,
                    olderChron.length +
                      (anchor.lastVisibleIndex ?? anchor.index) +
                      1,
                  )
                : 1000,
            overflow = Math.max(0, combined.length - keep);
          this.historyRows = combined.slice(0, combined.length - overflow);
          const prevStart = this.historyWindowStart;
          let nextStart = prevStart + overflow;
          const seam = this.historySeam;
          if (
            seam &&
            seam.coldStart > seam.hotEnd &&
            prevStart <= seam.hotEnd &&
            nextStart > seam.hotEnd
          ) {
            nextStart = seam.coldStart + (nextStart - seam.hotEnd);
          }
          this.historyWindowStart = nextStart;
          this.historyWindowed = this.historyWindowStart > 0;
          this.historyElement.hidden = this.alt && !reveal;
          this.historyControls.hidden =
            (this.alt && !reveal) || !this.historyRows.length;
          this.canvas.hidden = this.textLayer.hidden = this.historyWindowed;
          if (this.historyWindowed) {
            this.stick = false;
            this.root.dataset.liveBottom = "false";
          }
          this.historyElement.prepend(...olderChron.map(makeLine));
          let measuredPrependDelta = null;
          if (firstChild && Number.isFinite(firstChildTop)) {
            const afterFirstTop = firstChild.getBoundingClientRect?.()?.top;
            if (Number.isFinite(afterFirstTop))
              measuredPrependDelta = afterFirstTop - firstChildTop;
          }
          if (
            measuredPrependDelta === null &&
            Number.isFinite(beforeScrollHeight) &&
            Number.isFinite(this.port.scrollHeight) &&
            this.port.scrollHeight > beforeScrollHeight
          ) {
            measuredPrependDelta = this.port.scrollHeight - beforeScrollHeight;
          }
          for (let i = 0; i < overflow; i++)
            this.historyElement.children[
              this.historyElement.children.length - 1
            ]?.remove();
          if (following && !reveal && !this.historyWindowed) this.scrollBottom();
          else {
            const fallback =
              measuredPrependDelta ??
              (this.historyWindowed
                ? olderChron.length * (this.cellHeight || 18)
                : (this.canvas.offsetTop ?? this.port.scrollHeight) - before);
            this.restoreHistoryAnchor(anchor, fallback);
          }
        }
      }
      this.historyButton.disabled = this.historyEnd;
      this.historyStatus.textContent = translate(
        this.historyEnd
          ? "Beginning of saved output"
          : "Scroll up for earlier output",
      );
      if (this.historyReveal) {
        this.historyReveal = false;
        this.setScrollTop(0);
        this.stick = false;
        this.root.dataset.liveBottom = "false";
      }
      this.syncLatest();

      const queued = this.historyQueued;
      this.historyQueued = null;
      const postAnchor =
        !reveal && !this.stick && !this.historyEnd && this.historyRows.length >= 1000
          ? this.captureHistoryAnchor()
          : null;
      const viewportNearBottomOfHistory =
        !!postAnchor &&
        (postAnchor.lastVisibleIndex ?? postAnchor.index) >=
          this.historyRows.length - 300;
      if (
        queued &&
        (queued.reveal ||
          (queued.refresh &&
            this.historyLoadedVersion !== (this.historyVersion || 0)))
      )
        this.guard(() =>
          this.loadHistory(
            queued.reveal,
            queued.refresh &&
              this.historyLoadedVersion !== (this.historyVersion || 0),
          ),
        );
      else if (
        !reveal &&
        !this.stick &&
        !this.historyEnd &&
        !viewportNearBottomOfHistory &&
        this.port.scrollTop < this.historyThreshold()
      )
        this.guard(() => this.loadHistory());
      else this.warmHistory();
    }

    receiveHistory(reply) {
      const pending = this.historyPending;
      if (!pending || reply.req !== pending.req) return;

      if (this.alt && !pending.reveal) {
        this.historyPending = null;
        this.historyReplacing = false;
        return;
      }
      const prev = {
        source: this.historySource,
        skip: this.historySkip,
        end: this.historyEnd,
        total: this.historyTotal,
      };
      this.historyPending = null;
      this.historyRtt = this.now() - pending.started;
      this.historyLoadedVersion = pending.version;
      if (pending.source === null && !reply.skip)
        this.historyTotal = reply.total;
      this.historySkip = reply.skip + reply.rows.length;
      if (this.historySkip >= reply.total || !reply.rows.length) {
        this.historySource =
          pending.source === null ? reply.pages - 1 : pending.source - 1;
        this.historySkip = 0;
        this.historyEnd = this.historySource < 0;
      } else {
        this.historySource = pending.source;
        this.historyEnd = false;
      }

      if (!reply.rows.length && !this.historyEnd)
        return this.guard(() => this.loadHistory(this.historyReveal));

      let rows = reply.rows;
      if (
        !pending.replace &&
        this.historyRows.length &&
        ((pending.source === null && pending.skip > 0) ||
          (pending.source !== null && prev.source === null))
      ) {
        const incoming = rows.map((row) => JSON.stringify(row)),
          existing = this.historyRows
            .slice(0, rows.length)
            .map((row) => JSON.stringify(row)),
          growth =
            pending.source === null
              ? Math.max(0, reply.total - (this.historyHotTotal ?? reply.total))
              : 0;
        for (
          let overlap = Math.min(rows.length, existing.length);
          overlap > 0;
          overlap--
        ) {
          const start = rows.length - overlap;
          if (
            incoming[start] !== existing[0] ||
            !existing
              .slice(0, overlap)
              .every((row, index) => row === incoming[start + index])
          )
            continue;
          if (
            growth >= overlap ||
            new Set(existing.slice(0, overlap)).size > 1
          ) {
            rows = rows.slice(0, start);
            break;
          }
        }
      }
      if (pending.source === null) this.historyHotTotal = reply.total;
      this.historyReplacing = false;
      const reveal = this.historyReveal,
        following = this.stick;
      if (reveal && this.alt) this.historyElement.hidden = false;
      if (
        !pending.replace ||
        reveal ||
        !this.mergeRefresh({ ...reply, rows }, following, prev)
      ) {
        const before = this.canvas.offsetTop ?? this.port.scrollHeight,
          beforeScrollHeight = this.port.scrollHeight,
          prevTop = this.port.scrollTop || 0,
          firstChild = !pending.replace ? this.historyElement.children[0] : null,
          firstChildTop = firstChild?.getBoundingClientRect?.()?.top,
          anchor = !pending.replace ? this.captureHistoryAnchor() : null,
          oldRows = pending.replace ? [] : this.historyRows,
          combined = [...rows, ...oldRows],
          keep =
            !pending.replace && !following && !reveal && anchor
              ? Math.max(
                  1000,
                  rows.length + (anchor.lastVisibleIndex ?? anchor.index) + 1,
                )
              : 1000,
          overflow = Math.max(0, combined.length - keep);

        this.historyWindowed =
          (!pending.replace && this.historyWindowed) || overflow > 0;
        this.historyRows = combined.slice(0, combined.length - overflow);
        this.historyElement.hidden = this.alt && !reveal;
        this.historyControls.hidden =
          (this.alt && !reveal) || !this.historyRows.length;
        this.canvas.hidden = this.textLayer.hidden = this.historyWindowed;
        if (this.historyWindowed) this.stick = false;
        const added = rows.map((row) => {
          const line = make("span", "terminal-history-row");
          line.append(...this.historyRow(row), "\n");
          return line;
        });

        if (pending.replace) this.historyElement.replaceChildren(...added);
        else this.historyElement.prepend(...added);
        let measuredPrependDelta = null;
        if (!pending.replace) {
          if (firstChild && Number.isFinite(firstChildTop)) {
            const afterFirstTop = firstChild.getBoundingClientRect?.()?.top;
            if (Number.isFinite(afterFirstTop))
              measuredPrependDelta = afterFirstTop - firstChildTop;
          }
          if (
            measuredPrependDelta === null &&
            Number.isFinite(beforeScrollHeight) &&
            Number.isFinite(this.port.scrollHeight) &&
            this.port.scrollHeight > beforeScrollHeight
          ) {
            measuredPrependDelta = this.port.scrollHeight - beforeScrollHeight;
          }
        }
        for (let i = 0; i < overflow; i++)
          this.historyElement.children[
            this.historyElement.children.length - 1
          ]?.remove();
        if (following && !this.historyReveal && !this.historyWindowed)
          this.scrollBottom();
        else if (pending.replace && !this.historyWindowed) {
          const delta =
            (this.canvas.offsetTop ?? this.port.scrollHeight) - before;
          if (delta) {
            const maxTop = Math.max(
              0,
              (this.port.scrollHeight || 0) - (this.port.clientHeight || 0),
            );
            this.setScrollTop(Math.max(0, Math.min(maxTop, prevTop + delta)));
          }
        } else {
          const fallback =
            measuredPrependDelta ??
            (this.historyWindowed
              ? rows.length * (this.cellHeight || 18)
              : (this.canvas.offsetTop ?? this.port.scrollHeight) - before);
          this.restoreHistoryAnchor(anchor, fallback);
        }
      }
      this.historyButton.disabled = this.historyEnd;
      this.historyStatus.textContent = translate(
        this.historyEnd
          ? "Beginning of saved output"
          : "Scroll up for earlier output",
      );
      if (this.historyReveal) {
        this.historyReveal = false;
        this.setScrollTop(0);
        this.stick = false;
        this.root.dataset.liveBottom = "false";
      }
      this.syncLatest();

      const queued = this.historyQueued;
      this.historyQueued = null;
      const postAnchor =
        !reveal && !this.stick && !this.historyEnd && this.historyRows.length >= 1000
          ? this.captureHistoryAnchor()
          : null;
      const viewportNearBottomOfHistory =
        !!postAnchor &&
        (postAnchor.lastVisibleIndex ?? postAnchor.index) >=
          this.historyRows.length - 300;
      if (
        queued &&
        (queued.reveal ||
          (queued.refresh &&
            this.historyLoadedVersion !== (this.historyVersion || 0)))
      )
        this.guard(() =>
          this.loadHistory(
            queued.reveal,
            queued.refresh &&
              this.historyLoadedVersion !== (this.historyVersion || 0),
          ),
        );
      else if (
        !reveal &&
        !this.stick &&
        !this.historyEnd &&
        !viewportNearBottomOfHistory &&
        this.port.scrollTop < this.historyThreshold()
      )
        this.guard(() => this.loadHistory());
      else this.warmHistory();
    }

    mergeRefresh(reply, following, prev) {
      const old = this.historyRows,
        fresh = reply.rows,
        el = this.historyElement;
      if (
        !old.length ||
        !fresh.length ||
        this.historyWindowed ||
        el.children.length !== old.length
      )
        return false;
      const key = (row) =>
          row
            .map((c) =>
              c.flags & 16
                ? ""
                : c.flags & 256
                  ? " "
                  : c.flags & 8
                    ? c.text + "\u0001"
                    : c.text,
            )
            .join(""),
        a = old.map(key),
        b = fresh.map(key),
        K = Math.min(8, a.length),
        maxJ =
          prev.total != null && reply.total >= prev.total
            ? b.length - (reply.total - prev.total)
            : b.length;
      let ov = -1;
      for (let j = Math.min(b.length, maxJ); j >= K && ov < 0; j--) {
        let i = 1;
        while (i <= K && b[j - i] === a[a.length - i]) i++;
        if (i <= K) continue;
        const m = Math.min(a.length, j);
        while (i <= m && b[j - i] === a[a.length - i]) i++;
        if (i > m) ov = j;
      }
      if (ov < 0) return false;
      const added = fresh.slice(ov),
        missing = Math.max(0, ov - a.length),
        extra = Math.max(0, a.length - ov),
        drop = Math.max(0, a.length + missing + added.length - 1000),
        keepsOld = extra > drop;

      if (keepsOld && drop && !prev.viewMode && prev.source !== null)
        return false;
      if (keepsOld && !prev.viewMode) {
        this.historySource = prev.source;
        this.historySkip =
          prev.source === null ? prev.skip + added.length - drop : prev.skip;
        this.historyEnd = prev.end;
      }
      if (!missing && !added.length && !drop) return true;
      const h = this.cellHeight || 18,
        mark = el.children[drop],
        a0 = mark?.offsetTop,
        before = this.canvas.offsetTop,
        top = this.port.scrollTop || 0,
        live =
          before == null || top + (this.port.clientHeight || 0) > before - 1;
      const line = (row) => {
        const span = make("span", "terminal-history-row");
        span.append(...this.historyRow(row), "\n");
        return span;
      };
      for (let i = 0; i < drop; i++) el.children[0].remove();
      if (missing) el.prepend(...fresh.slice(0, missing).map(line));
      if (added.length) el.append(...added.map(line));
      this.historyRows = [
        ...fresh.slice(0, missing),
        ...old.slice(drop),
        ...added,
      ];
      this.historyControls.hidden = false;
      if (following) this.scrollBottom();
      else {
        const after = this.canvas.offsetTop,
          delta = live
            ? after != null && before != null
              ? after - before
              : (missing - drop + added.length) * h
            : mark?.offsetTop != null && a0 != null
              ? mark.offsetTop - a0
              : (missing - drop) * h;
        if (delta) this.setScrollTop(top + delta);
      }
      return true;
    }

    schedule(full = false) {
      if (full) this.full = true;
      if (this.rafId || this.disposed || !this.isVisible()) return;
      const raf =
        globalThis.requestAnimationFrame || ((fn) => setTimeout(fn, 16));
      this.rafId = raf(() => {
        this.rafId = 0;
        if (!this.disposed) this.draw();
      });
    }
    draw() {
      if (this.disposed || !this.isVisible()) {
        this.full = true;
        return;
      }
      const m = this.model,
        ctx = this.ctx,
        w = this.cellWidth || 8,
        h = this.cellHeight || 18,
        font = this.fontSize || 13,
        cssW = m.cols * w,
        cssH = m.lines * h;

      const scale = Math.min(
          globalThis.devicePixelRatio || 1,
          Math.sqrt(16e6 / (cssW * cssH)),
        ),
        width = Math.round(cssW * scale),
        height = Math.round(cssH * scale);
      let full =
        this.full ||
        this.canvas.width !== width ||
        this.canvas.height !== height;
      this.full = false;
      if (this.canvas.width !== width || this.canvas.height !== height) {
        this.canvas.width = width;
        this.canvas.height = height;
        this.font = null;
      }
      if (this.cssSize !== `${cssW}x${cssH}`) {
        this.cssSize = `${cssW}x${cssH}`;
        this.canvas.style.width = this.textLayer.style.width = `${cssW}px`;
        this.canvas.style.height = this.textLayer.style.height = `${cssH}px`;
        this.textLayer.style.marginTop = `${-cssH}px`;
        if (this.stick) this.scrollBottom();
      }
      this.restoreScroll();
      ctx.setTransform(scale, 0, 0, scale, 0, 0);
      ctx.textBaseline = "top";
      const cursor = m.cursor?.visible
          ? {
              line: m.cursor.line,
              column: m.cursor.column,
              shape: m.cursorStyle?.shape ?? 2,
            }
          : null,
        cursorKey = JSON.stringify(cursor),
        dirty = this.dirty;
      this.dirty = new Set();
      if (cursorKey !== this.cursorKey) {
        if (this.cursorLine != null) dirty.add(this.cursorLine);
        if (cursor) dirty.add(cursor.line);
      }
      const moved = cursorKey !== this.cursorKey;
      this.cursorKey = cursorKey;
      this.cursorLine = cursor?.line;
      if (moved) this.syncLatest();
      ctx.fillStyle = BG;
      if (full) ctx.fillRect(0, 0, cssW, cssH);
      else
        for (const y of dirty) if (y < m.lines) ctx.fillRect(0, y * h, cssW, h);
      for (let y = 0; y < m.lines; y++) {
        if (!full && !dirty.has(y)) continue;
        let runText = "",
          runX = 0,
          runLen = 0,
          runFg = "",
          runFlags = 0,
          runUl = "",
          runKey = "";
        const flushRun = () => {
          if (!runText) return;
          ctx.fillStyle = runFg;
          ctx.globalAlpha = runFlags & 128 ? 0.65 : 1;
          const face = `${runFlags & 2 ? "italic " : ""}${runFlags & 1 ? "600" : "400"} ${font}px ${FAMILY}`;
          if (face !== this.font) {
            ctx.font = face;
            this.font = face;
          }
          ctx.fillText(runText, runX * w, y * h + font / 13);
          if (runFlags & 32) {
            ctx.fillStyle = runUl;
            ctx.fillRect(
              runX * w,
              y * h + h - (3 * font) / 13,
              runLen * w,
              font / 13,
            );
          }
          if (runFlags & 64) {
            ctx.fillStyle = runFg;
            ctx.fillRect(runX * w, y * h + h / 2, runLen * w, font / 13);
          }
          ctx.globalAlpha = 1;
          runText = "";
        };
        for (let x = 0; x < (m.rows[y]?.length || 0); x++) {
          const c = m.rows[y][x],
            f = c.flags;
          if (f & 16) continue;
          const width = f & 8 ? w * 2 : w;
          let fg = color(c.fg, FG),
            bg = color(c.bg, BG);
          if (f & 4) [fg, bg] = [bg, fg];
          if (bg !== BG) {
            ctx.fillStyle = bg;
            ctx.fillRect(x * w, y * h, width, h);
          }
          if (f & 256) {
            flushRun();
            continue;
          }
          if (f & 8) {
            flushRun();
            ctx.fillStyle = fg;
            ctx.globalAlpha = f & 128 ? 0.65 : 1;
            const face = `${f & 2 ? "italic " : ""}${f & 1 ? "600" : "400"} ${font}px ${FAMILY}`;
            if (face !== this.font) {
              ctx.font = face;
              this.font = face;
            }
            ctx.fillText(c.text, x * w, y * h + font / 13, width);
            if (f & 544) {
              ctx.fillStyle = color(c.underline, fg);
              ctx.fillRect(
                x * w,
                y * h + h - (3 * font) / 13,
                width,
                font / 13,
              );
            }
            if (f & 64) {
              ctx.fillStyle = fg;
              ctx.fillRect(x * w, y * h + h / 2, width, font / 13);
            }
            ctx.globalAlpha = 1;
            continue;
          }
          const sf = (f & 231) | (f & 512 ? 32 : 0),
            ul = sf & 32 ? color(c.underline, fg) : "",
            key = `${fg}\0${bg}\0${sf}\0${ul}`;
          if (runText && x === runX + runLen && key === runKey) {
            runText += c.text;
            runLen++;
          } else {
            flushRun();
            runText = c.text;
            runX = x;
            runLen = 1;
            runFg = fg;
            runFlags = sf;
            runUl = ul;
            runKey = key;
          }
        }
        flushRun();
      }
      if (cursor && (full || dirty.has(cursor.line))) {
        ctx.fillStyle = FG;
        const x = cursor.column * w,
          y = cursor.line * h,
          cw = m.rows[cursor.line]?.[cursor.column]?.flags & 8 ? w * 2 : w;
        if (cursor.shape === 2) ctx.fillRect(x, y, Math.max(1, font / 13), h);
        else if (cursor.shape === 1) ctx.fillRect(x, y + h - 2, cw, 2);
        else {
          ctx.strokeStyle = FG;
          ctx.strokeRect(x + 0.5, y + 0.5, cw - 1, h - 1);
        }
      }
      this.syncText(full ? null : dirty);

      this.labelTimer ??= setTimeout(() => {
        this.labelTimer = null;
        if (!this.disposed && this.isVisible())
          this.canvas.setAttribute("aria-label", this.screenText());
      }, 500);
    }

    syncText(rows) {
      const layer = this.textLayer,
        m = this.model;
      if (!rows || layer.children.length !== m.lines) this.textStale = true;
      else
        for (const y of rows)
          if (y < m.lines) (this.textRows ||= new Set()).add(y);
      if (this.touching || this.momentum) return;
      const s = globalThis.getSelection?.();
      if (
        s &&
        !s.isCollapsed &&
        (s.containsNode?.(layer, true) ||
          (s.rangeCount && s.getRangeAt?.(0)?.intersectsNode?.(layer)))
      )
        return;
      const line = (y) => {
        const el = make("span", "terminal-text-row");
        el.append(...this.historyRow(m.rows[y] || [], false), "\n");
        return el;
      };
      if (this.textStale)
        layer.replaceChildren(
          ...Array.from({ length: m.lines }, (_, y) => line(y)),
        );
      else
        for (const y of this.textRows || [])
          layer.children[y]?.replaceWith(line(y));
      this.textStale = false;
      this.textRows = null;
    }
    flushText() {
      if (this.textStale || this.textRows?.size) this.syncText(new Set());
    }
    screenText() {
      return this.model.rows
        .map((row) =>
          row
            .filter((c) => !(c.flags & 16))
            .map((c) => (c.flags & 256 ? " " : c.text))
            .join(""),
        )
        .join("\n");
    }
    text() {
      return (this.historyElement.textContent + this.screenText())
        .replace(/[ \t]+$/gm, "")
        .replace(/\n+$/, "");
    }
    reconnect() {
      if (this.disposed || this.retired || this.phase === "ended") return;
      this.disconnect("connecting", "Reconnecting…");
      this.open();
    }
    disconnect(phase = "disconnected", message = "Disconnected") {
      this.connectionTimer?.clear();
      this.connectionTimer = null;
      this.stopKeepalive();
      clearTimeout(this.fitTimer);
      clearTimeout(this.historyWarmTimer);
      this.historyWarmTimer = null;
      this.programmaticScrollTarget = null;
      this.programmaticScrollUntil = 0;
      if (!this.stick && !this.savedScroll && !this.disposed) {
        this.savedScroll = {
          top: this.port.scrollTop || this.lastScrollTop || 0,
          left: this.port.scrollLeft ?? this.lastScrollLeft ?? 0,
          anchor: this.captureHistoryAnchor(),
        };
      }
      const keepFitLayout =
        !this.disposed &&
        phase !== "ended" &&
        (this.fit || this.autoFit || this.root.dataset.fit === "true");
      this.resetGestures();
      this.clearPendingHistory();
      this.generation++;
      this.ready = false;
      this.inputWaiting = false;
      this.fit = false;
      this.resizePending = null;
      this.termModes = null;
      this.modesSupported = false;
      this.historyViewSupported = false;
      this.historyViewActive = false;
      this.historyViewToken = 0n;
      this.resyncErrors = 0;
      this.applyModes();
      this.recoverButton.hidden = true;
      if (keepFitLayout) this.root.dataset.fit = "true";
      else delete this.root.dataset.fit;
      this.wasTyping = [this.capture, this.command].includes(
        globalThis.document?.activeElement,
      );
      this.invalidateInput();
      const uncertain = this.pendingInputs.size,
        error = Error("Input delivery is uncertain; input will not be resent.");
      if (uncertain) {
        uncertainInputs.add(this.stateKey);
        this.contextBlocked = true;
      }
      for (const pending of this.pendingInputs.values()) {
        pending.timer.clear();
        clearTimeout(pending.slowTimer);
        pending.reject(error);
      }
      this.pendingInputs.clear();
      for (const pending of this.pendingRoles.splice(0)) {
        pending.timer.clear();
        const err = Error("Terminal disconnected");
        err.disconnected = true;
        pending.reject(err);
      }
      this.channel = null;
      this.socket?.close();
      this.socket = null;
      this.syncDisplayMode();
      this.status(
        phase,
        uncertain ? error.message : message,
        uncertain ? error : undefined,
      );
    }
    unmount() {
      if (this.disposed) return;
      instances.delete(this);
      this.routeUnsubscribe?.();
      this.command.value
        ? drafts.set(this.stateKey, this.command.value)
        : drafts.delete(this.stateKey);
      this.disconnect();
      this.disposed = true;
      this.abort.abort();
      this.observer?.disconnect();
      clearTimeout(this.labelTimer);
      if (this.rafId)
        (globalThis.cancelAnimationFrame || clearTimeout)(this.rafId);
      if (this.sizeFrame) {
        (globalThis.cancelAnimationFrame || clearTimeout)(this.sizeFrame);
        this.sizeFrame = 0;
      }
      this.frame.remove();
      this.dock.remove();
      this.root.classList.remove("terminal-mount");
      this.root.style.removeProperty("--keyboard-inset");
      delete this.root.dataset.keyboardOpen;
      delete this.root.dataset.inputMode;
      delete this.root.dataset.phase;
      delete this.root.dataset.fit;
      delete this.root.dataset.alt;
      delete this.root.dataset.liveBottom;
      delete this.root.dataset.contextBlocked;
    }
  }
  const mobile = globalThis.KrillMobile || (globalThis.KrillMobile = {});
  mobile.terminal = Object.freeze({
    keys: KEYS,
    defaultKeyOrder: DEFAULT_KEY_ORDER,
    fontScales: SCALES,
    pruneSessions(liveSessionsMap, scopePrefix = "") {
      const alive = (key) => {
        const text = String(key);
        if (!text.startsWith(scopePrefix)) return true;
        const id = text.slice(scopePrefix.length),
          session = liveSessionsMap.get(Number(id)) || liveSessionsMap.get(id);
        return !!session && !session.exited && session.state !== "Exited";
      };
      for (const i of instances)
        if (!alive(i.stateKey) && !i.retired) {
          i.retired = true;
          i.disconnect("ended", "Session ended");
          i.contextBlocked = false;
        }
      for (const key of uncertainInputs)
        if (!alive(key)) uncertainInputs.delete(key);
    },
    updateBusy(scope = "") {
      return (
        [...uncertainInputs].some((key) => String(key).startsWith(scope)) ||
        [...instances].some(
          (i) =>
            String(i.stateKey).startsWith(scope) &&
            !i.retired &&
            (i.replyPending ||
              i.composing || i.compositionEnding ||
              i.bufferedComposing ||
              i.bufferedPending ||
              i.pendingInputs.size ||
              i.pendingRoles.length ||
              i.deferredKeys.length ||
              i.heldPointer != null ||
              i.pasteReview ||
              i.contextBlocked ||
              i.sent ||
              i.held ||
              (i.historyRows.length && !i.atBottom())),
        )
      );
    },
    snapshotDrafts() {
      const saved = new Map(drafts);
      for (const i of instances) {
        if (i.command.value) saved.set(i.stateKey, i.command.value);
        else saved.delete(i.stateKey);
      }
      return [...saved];
    },
    restoreDrafts(entries) {
      for (const [key, value] of entries)
        if (typeof key === "string" && typeof value === "string" && value)
          drafts.set(key, value);
    },
    mount(root, options) {
      const instance = new Terminal(root, options);
      instances.add(instance);
      return Object.freeze({
        // Slot above the key bar where the session screen may park its tab pill.
        dockSlot: instance.dockSlot,
        ...Object.fromEntries(
          [
            "unmount",
            "reconnect",
            "focus",
            "setInputActive",
            "setVisible",
            "setQuestionActive",
            "getQuestion",
            "replyQuestion",
            "setFontScale",
            "setInputMode",
            "getInputMode",
            "insertText",
            "sendKey",
            "toggleShift",
            "fitToPhone",
            "loadHistory",
            "text",
          ].map((name) => [name, instance[name].bind(instance)]),
        ),
      });
    },
  });
})();
